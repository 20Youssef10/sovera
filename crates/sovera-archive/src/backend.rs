// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! [`ArchiveBackend`]: one mounted archive as a [`VfsBackend`] (ADR-0017 D2).
//!
//! Paths are `sovera://archive/<oid>[/<inner>]`; the oid must equal this
//! mount's id or the operation is [`VfsError::Unsupported`]. Directories are
//! synthesised from entry prefixes, so containers without explicit directory
//! records (most tars) list naturally. `open_read` streams where the driver
//! can (zip/tar/iso) via a bounded producer channel fed from the blocking
//! pool; drivers that only expose whole-entry reads (7z/rar) and the
//! internal copy/rename paths buffer under the mount's buffered-read cap
//! and refuse larger entries with a typed limit error (audit H3/M-8).
//! Writes, removals, renames and copies are journaled repacks (see
//! [`crate::write`]); read-only formats refuse them all. Symlinks surface
//! as metadata only and are never followed: opening one for reading or
//! writing is unsupported.

use std::collections::HashSet;
use std::io::{self, Read};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use sovera_vfs::{
    BackendCaps, ConflictPolicy, Entry, EntryKind, RemoveMode, VfsBackend, VfsError, VfsPath,
    WatchLevel,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::guard::{normalize_entry_name, validate_entry_name};
use crate::index::{ArchiveEntry, ArchiveEntryKind};
use crate::write::{PendingWrite, WriteEntry, repack};
use crate::{ArchiveMount, driver_for};

/// Serves one [`ArchiveMount`] under the `archive` scheme.
pub struct ArchiveBackend {
    mount: Arc<ArchiveMount>,
}

impl ArchiveBackend {
    /// Builds the backend for `mount`.
    pub fn new(mount: Arc<ArchiveMount>) -> Self {
        Self { mount }
    }

    /// The mount this backend serves.
    pub fn mount(&self) -> &Arc<ArchiveMount> {
        &self.mount
    }

    /// Resolves `path` to its normalised inner entry name, refusing paths
    /// for other mounts or other schemes.
    fn inner_path(&self, path: &VfsPath) -> Result<String, VfsError> {
        let (oid, inner) = path
            .archive_parts()
            .ok_or_else(|| VfsError::Unsupported(format!("{path}: not an archive path")))?;
        if oid != self.mount.oid() {
            return Err(VfsError::Unsupported(format!(
                "{path}: archive mount {oid} is not served by this backend"
            )));
        }
        Ok(inner.to_owned())
    }

    fn ensure_writable(&self) -> Result<(), VfsError> {
        if self.mount.writable() {
            Ok(())
        } else {
            Err(VfsError::Unsupported(format!(
                "{} archives are read-only",
                self.mount.format().as_str()
            )))
        }
    }

    /// Runs a repack on the blocking pool. `repack` installs the rebuilt
    /// index itself while holding the mount write lock, so there is no
    /// window between swap and install for a concurrent writer to race
    /// (audit H-5); installing again here would reopen it.
    async fn apply_repack(
        &self,
        upserts: Vec<WriteEntry>,
        removals: &HashSet<String>,
    ) -> Result<(), VfsError> {
        let mount = Arc::clone(&self.mount);
        let removals = removals.clone();
        tokio::task::spawn_blocking(move || repack(&mount, upserts, &removals))
            .await
            .map_err(|error| VfsError::Io(format!("repack task failed: {error}")))?
            .map_err(VfsError::from)?;
        Ok(())
    }

    /// Reads one indexed file entry fully, on the blocking pool, refusing
    /// entries over `max_bytes` before buffering (the copy/rename paths
    /// must materialise entries for the repack write API).
    async fn read_entry_bytes(
        &self,
        entry: &ArchiveEntry,
        max_bytes: u64,
    ) -> Result<Vec<u8>, VfsError> {
        self.mount
            .verify_source_unchanged()
            .map_err(VfsError::from)?;
        let entry = entry.clone();
        let expected = entry.size;
        let inner_name = entry.inner.clone();
        let source = self.mount.source_path().to_path_buf();
        let format = self.mount.format();
        let bytes = tokio::task::spawn_blocking(move || {
            driver_for(format).read_entry(&source, &entry, max_bytes)
        })
        .await
        .map_err(|error| VfsError::Io(format!("read task failed: {error}")))?
        .map_err(VfsError::from)?;
        if bytes.len() as u64 != expected {
            return Err(VfsError::Io(format!(
                "{inner_name}: entry size mismatch (indexed {expected}, read {})",
                bytes.len()
            )));
        }
        Ok(bytes)
    }
}

/// AsyncRead over a blocking entry stream: a producer task reads
/// 32 KiB chunks on the blocking pool and forwards them through a
/// bounded channel (4 chunks), so streamed entries are never buffered
/// whole in memory. Dropping the reader fails the producer's next send
/// and ends it.
struct EntryStreamReader {
    receiver: tokio::sync::mpsc::Receiver<io::Result<Vec<u8>>>,
    current: Vec<u8>,
    position: usize,
    errored: bool,
}

impl EntryStreamReader {
    fn new(stream: Box<dyn Read + Send>) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel::<io::Result<Vec<u8>>>(4);
        tokio::spawn(async move {
            let mut stream = stream;
            loop {
                let step = tokio::task::spawn_blocking(move || {
                    let mut buf = vec![0u8; 32 * 1024];
                    let item = match stream.read(&mut buf) {
                        Ok(0) => None,
                        Ok(n) => {
                            buf.truncate(n);
                            Some(Ok(buf))
                        }
                        Err(error) => Some(Err(error)),
                    };
                    (stream, item)
                })
                .await;
                match step {
                    Ok((_returned, None)) => {
                        break;
                    }
                    Ok((returned, Some(Ok(chunk)))) => {
                        stream = returned;
                        if tx.send(Ok(chunk)).await.is_err() {
                            break; // consumer dropped the reader
                        }
                    }
                    Ok((_returned, Some(Err(error)))) => {
                        let _ = tx.send(Err(error)).await;
                        break;
                    }
                    Err(join_error) => {
                        let _ = tx
                            .send(Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("entry stream task failed: {join_error}"),
                            )))
                            .await;
                        break;
                    }
                }
            }
        });
        Self {
            receiver: rx,
            current: Vec::new(),
            position: 0,
            errored: false,
        }
    }
}

impl AsyncRead for EntryStreamReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if self.position < self.current.len() {
                let available = &self.current[self.position..];
                let n = buf.remaining().min(available.len());
                let copied: Vec<u8> = available[..n].to_vec();
                buf.put_slice(&copied);
                self.position += n;
                if self.position >= self.current.len() {
                    self.current.clear();
                    self.position = 0;
                }
                return Poll::Ready(Ok(()));
            }
            if self.errored {
                return Poll::Ready(Ok(()));
            }
            match self.receiver.poll_recv(cx) {
                Poll::Ready(Some(Ok(chunk))) if !chunk.is_empty() => {
                    self.current = chunk;
                    self.position = 0;
                }
                // The producer never sends empty chunks; if one arrives,
                // poll again (which may register the waker and pend).
                Poll::Ready(Some(Ok(_))) => continue,
                Poll::Ready(Some(Err(error))) => {
                    self.errored = true;
                    return Poll::Ready(Err(error));
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[async_trait::async_trait]
impl VfsBackend for ArchiveBackend {
    fn scheme(&self) -> &'static str {
        "archive"
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            watch: WatchLevel::None,
            random_write: false,
            atomic_rename: false,
            symlink: false,
            hardlink: false,
        }
    }

    async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError> {
        let inner = self.inner_path(path)?;
        let index = self.mount.snapshot();
        if !index.is_dir_path(&inner) {
            if index.lookup(&inner).is_some() {
                return Err(VfsError::Io(format!("{path}: not a directory")));
            }
            return Err(VfsError::NotFound(path.to_string()));
        }
        Ok(index
            .children(&inner)
            .into_iter()
            .map(|child| match child.entry {
                Some(entry) => entry_to_vfs(&entry, &child.name),
                None => synthesised_dir(&child.name),
            })
            .collect())
    }

    async fn metadata(&self, path: &VfsPath) -> Result<Entry, VfsError> {
        let inner = self.inner_path(path)?;
        let index = self.mount.snapshot();
        if inner.is_empty() {
            let name = self
                .mount
                .source_path()
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.mount.oid().to_owned());
            return Ok(Entry {
                name,
                kind: EntryKind::Dir,
                size: 0,
                modified: None,
                read_only: !self.mount.writable(),
                hidden: false,
                extension: None,
            });
        }
        if let Some(entry) = index.lookup(&inner) {
            let name = entry
                .inner
                .rsplit('/')
                .next()
                .unwrap_or(&entry.inner)
                .to_owned();
            return Ok(entry_to_vfs(entry, &name));
        }
        if index.is_dir_path(&inner) {
            let name = inner.rsplit('/').next().unwrap_or(&inner).to_owned();
            return Ok(synthesised_dir(&name));
        }
        Err(VfsError::NotFound(path.to_string()))
    }

    async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<(), VfsError> {
        self.ensure_writable()?;
        let inner = self.inner_path(path)?;
        let inner = normalize_entry_name(&inner);
        validate_entry_name(&inner).map_err(VfsError::from)?;
        if inner.is_empty() {
            return Err(VfsError::InvalidPath(format!("{path}: archive root")));
        }
        let index = self.mount.snapshot();
        if let Some(existing) = index.lookup(&inner) {
            if existing.kind == ArchiveEntryKind::Dir {
                return Ok(());
            }
            return Err(VfsError::Io(format!("{path}: entry exists")));
        }
        let parent = parent_of(&inner);
        if !recursive && !index.is_dir_path(&parent) {
            return Err(VfsError::NotFound(format!("parent of {path}")));
        }
        let mut upserts = Vec::new();
        if recursive {
            // Materialise every missing ancestor as an explicit dir entry,
            // refusing to replace a file ancestor with a directory
            // (audit M-3: the walk must stop at a non-directory entry).
            let mut chain: Vec<String> = Vec::new();
            let mut current = parent.clone();
            while !current.is_empty() && !index.is_dir_path(&current) {
                if let Some(ancestor) = index.lookup(&current)
                    && ancestor.kind != ArchiveEntryKind::Dir
                {
                    return Err(VfsError::Io(format!(
                        "{path}: ancestor {current} is not a directory"
                    )));
                }
                chain.push(current.clone());
                current = parent_of(&current);
            }
            for dir in chain.iter().rev() {
                upserts.push(WriteEntry {
                    name: dir.clone(),
                    data: Vec::new(),
                    is_dir: true,
                    modified: None,
                    mode: None,
                    link_target: None,
                    link_is_hard: false,
                });
            }
        }
        upserts.push(WriteEntry {
            name: inner,
            data: Vec::new(),
            is_dir: true,
            modified: None,
            mode: None,
            link_target: None,
            link_is_hard: false,
        });
        self.apply_repack(upserts, &HashSet::new()).await
    }

    async fn remove(&self, path: &VfsPath, _mode: RemoveMode) -> Result<(), VfsError> {
        // Trash and Permanent both repack-exclude: archives have no bin.
        self.ensure_writable()?;
        let inner = self.inner_path(path)?;
        if inner.is_empty() {
            return Err(VfsError::InvalidPath(format!(
                "{path}: cannot remove the archive root"
            )));
        }
        let index = self.mount.snapshot();
        let removals = subtree_names(&index, &inner);
        if removals.is_empty() {
            return Err(VfsError::NotFound(path.to_string()));
        }
        self.apply_repack(Vec::new(), &removals).await
    }

    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<(), VfsError> {
        self.ensure_writable()?;
        let from_inner = normalize_entry_name(&self.inner_path(from)?);
        let to_inner = normalize_entry_name(&self.inner_path(to)?);
        if from_inner.is_empty() || to_inner.is_empty() {
            return Err(VfsError::InvalidPath(format!(
                "{from} -> {to}: archive root"
            )));
        }
        validate_entry_name(&to_inner).map_err(VfsError::from)?;
        if to_inner.starts_with(&format!("{from_inner}/")) {
            return Err(VfsError::InvalidPath(format!(
                "{from} -> {to}: cannot rename into its own descendant"
            )));
        }
        let index = self.mount.snapshot();
        if !index.is_dir_path(&parent_of(&to_inner)) {
            return Err(VfsError::NotFound(format!("parent of {to}")));
        }
        let affected: Vec<ArchiveEntry> = index
            .entries
            .iter()
            .filter(|e| e.inner == from_inner || e.inner.starts_with(&format!("{from_inner}/")))
            .cloned()
            .collect();
        if affected.is_empty() && !index.is_dir_path(&from_inner) {
            return Err(VfsError::NotFound(from.to_string()));
        }
        // The destination must not end up as both a file and a directory
        // prefix (audit M-2): file<->directory renames are refused, and
        // a same-kind destination subtree is cleared by the repack.
        let source_is_dir = index.is_dir_path(&from_inner)
            && !matches!(
                index.lookup(&from_inner).map(|e| e.kind),
                Some(ArchiveEntryKind::File)
            );
        let dest_is_dir = index.is_dir_path(&to_inner);
        let dest_is_file = matches!(
            index.lookup(&to_inner).map(|e| e.kind),
            Some(ArchiveEntryKind::File)
        );
        if source_is_dir && dest_is_file {
            return Err(VfsError::Io(format!("{to}: destination is a file")));
        }
        if !source_is_dir && dest_is_dir {
            return Err(VfsError::Io(format!("{to}: is a directory")));
        }
        let mut removals = subtree_names(&index, &to_inner);
        let mut upserts = Vec::new();
        for entry in &affected {
            removals.insert(entry.inner.clone());
            let suffix = entry.inner.strip_prefix(&from_inner).unwrap_or("");
            let new_name = format!("{to_inner}{suffix}");
            match entry.kind {
                ArchiveEntryKind::Dir => upserts.push(WriteEntry {
                    name: new_name,
                    data: Vec::new(),
                    is_dir: true,
                    modified: entry.modified,
                    mode: entry.mode,
                    link_target: None,
                    link_is_hard: false,
                }),
                ArchiveEntryKind::Symlink if entry.link_target.is_some() => {
                    upserts.push(WriteEntry {
                        name: new_name,
                        data: Vec::new(),
                        is_dir: false,
                        modified: entry.modified,
                        mode: entry.mode,
                        link_target: entry.link_target.clone(),
                        link_is_hard: entry.link_is_hard,
                    });
                }
                _ => {
                    let data = self
                        .read_entry_bytes(entry, self.mount.limits().max_buffered_entry_bytes)
                        .await?;
                    // Zip symlinks record their target as entry bytes:
                    // preserve the link when the bytes convert (audit
                    // M-23); other entries move as regular files carrying
                    // their recorded mtime/mode.
                    let (data, link_target) = if entry.kind == ArchiveEntryKind::Symlink {
                        match crate::write::link_target_from_bytes(&data) {
                            Some(target) => (Vec::new(), Some(target)),
                            None => (data, None),
                        }
                    } else {
                        (data, None)
                    };
                    upserts.push(WriteEntry {
                        name: new_name,
                        data,
                        is_dir: false,
                        modified: entry.modified,
                        mode: entry.mode,
                        link_target,
                        link_is_hard: false,
                    });
                }
            }
        }
        self.apply_repack(upserts, &removals).await
    }

    async fn copy_file(
        &self,
        from: &VfsPath,
        to: &VfsPath,
        policy: ConflictPolicy,
    ) -> Result<u64, VfsError> {
        self.ensure_writable()?;
        let from_inner = normalize_entry_name(&self.inner_path(from)?);
        let to_inner = normalize_entry_name(&self.inner_path(to)?);
        validate_entry_name(&to_inner).map_err(VfsError::from)?;
        let index = self.mount.snapshot();
        let source = index
            .lookup(&from_inner)
            .ok_or_else(|| VfsError::NotFound(from.to_string()))?;
        if source.kind != ArchiveEntryKind::File {
            return Err(VfsError::Io(format!("{from}: not a regular file")));
        }
        let source = source.clone();
        if !index.is_dir_path(&parent_of(&to_inner)) {
            return Err(VfsError::NotFound(format!("parent of {to}")));
        }

        let existing = index.lookup(&to_inner).cloned();
        // Any directory destination (explicit or synthesised, with or
        // without children) is refused: copying a file onto it must not
        // leave a file and a directory coexisting at one path (audit M-2).
        if index.is_dir_path(&to_inner) {
            return Err(VfsError::Io(format!("{to}: is a directory")));
        }
        let target_inner = match (existing, policy) {
            (None, _) => to_inner.clone(),
            (Some(_), ConflictPolicy::Skip) => return Ok(0),
            (Some(_), ConflictPolicy::Overwrite) => to_inner.clone(),
            (Some(existing), ConflictPolicy::Compare) => {
                if existing.size == source.size && existing.modified == source.modified {
                    return Ok(0);
                }
                to_inner.clone()
            }
            (Some(_), ConflictPolicy::Rename) => {
                let mut chosen = None;
                for number in 2..=10_000u32 {
                    let candidate = numbered_inner(&to_inner, number);
                    if !index.exists(&candidate) {
                        chosen = Some(candidate);
                        break;
                    }
                }
                chosen.ok_or_else(|| VfsError::Io(format!("{to}: no free numbered copy target")))?
            }
        };

        // Refuse a copy that would breach the total cap before reading
        // or repacking anything.
        let replaced_size = index
            .lookup(&target_inner)
            .map(|entry| entry.size)
            .unwrap_or(0);
        let projected_total = index
            .total_uncompressed()
            .saturating_sub(replaced_size)
            .saturating_add(source.size);
        self.mount
            .limits()
            .check_total_uncompressed(projected_total)
            .map_err(VfsError::from)?;
        let removals = subtree_names(&index, &target_inner);
        let data = self
            .read_entry_bytes(&source, self.mount.limits().max_buffered_entry_bytes)
            .await?;
        let copied = data.len() as u64;
        self.apply_repack(
            vec![WriteEntry {
                name: target_inner,
                data,
                is_dir: false,
                // A copy carries the source entry's mtime/mode (audit M-23).
                modified: source.modified,
                mode: source.mode,
                link_target: None,
                link_is_hard: false,
            }],
            &removals,
        )
        .await?;
        Ok(copied)
    }

    async fn open_read(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError> {
        let inner = self.inner_path(path)?;
        let index = self.mount.snapshot();
        let entry = index
            .lookup(&inner)
            .ok_or_else(|| VfsError::NotFound(path.to_string()))?;
        match entry.kind {
            ArchiveEntryKind::File => {}
            ArchiveEntryKind::Dir => {
                return Err(VfsError::Io(format!("{path}: is a directory")));
            }
            ArchiveEntryKind::Symlink => {
                return Err(VfsError::Unsupported(format!(
                    "{path}: archive symlinks are not followed"
                )));
            }
        }
        let limits = self.mount.limits().clone();
        limits
            .check_entry_size(entry.size)
            .map_err(VfsError::from)?;
        self.mount
            .verify_source_unchanged()
            .map_err(VfsError::from)?;
        let format = self.mount.format();
        if driver_for(format).supports_streaming_read() {
            // Stream: a blocking producer thread feeds 32 KiB chunks
            // through the driver channel reader; the async producer
            // task forwards them over a bounded channel. The whole
            // entry is never buffered (audit H3).
            let entry = entry.clone();
            let source = self.mount.source_path().to_path_buf();
            let stream = tokio::task::spawn_blocking(move || {
                driver_for(format).open_entry_read(&source, &entry)
            })
            .await
            .map_err(|error| VfsError::Io(format!("open task failed: {error}")))?
            .map_err(VfsError::from)?;
            return Ok(Box::new(EntryStreamReader::new(stream)));
        }
        // The driver only exposes whole-entry reads (7z/rar): buffer
        // under the buffered cap, refused before buffering past it.
        let bytes = self
            .read_entry_bytes(entry, limits.max_buffered_entry_bytes)
            .await?;
        // std::io::Cursor<Vec<u8>> implements tokio's AsyncRead under the
        // workspace tokio `io-util` feature.
        Ok(Box::new(std::io::Cursor::new(bytes)))
    }

    async fn open_write(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError> {
        self.ensure_writable()?;
        let inner = normalize_entry_name(&self.inner_path(path)?);
        validate_entry_name(&inner).map_err(VfsError::from)?;
        if inner.is_empty() {
            return Err(VfsError::InvalidPath(format!("{path}: archive root")));
        }
        let index = self.mount.snapshot();
        if let Some(existing) = index.lookup(&inner) {
            match existing.kind {
                ArchiveEntryKind::Dir => {
                    return Err(VfsError::Io(format!("{path}: is a directory")));
                }
                ArchiveEntryKind::Symlink => {
                    return Err(VfsError::Unsupported(format!(
                        "{path}: archive symlinks are not followed"
                    )));
                }
                ArchiveEntryKind::File => {}
            }
        }
        let parent = parent_of(&inner);
        if !index.is_dir_path(&parent) {
            return Err(VfsError::NotFound(format!("parent of {path}")));
        }
        let writer = PendingWrite::create(Arc::clone(&self.mount), inner)
            .await
            .map_err(VfsError::from)?;
        Ok(Box::new(writer))
    }
}

/// Converts an indexed entry into the shared VFS [`Entry`] shape.
fn entry_to_vfs(entry: &ArchiveEntry, name: &str) -> Entry {
    let kind = match entry.kind {
        ArchiveEntryKind::File => EntryKind::File,
        ArchiveEntryKind::Dir => EntryKind::Dir,
        ArchiveEntryKind::Symlink => EntryKind::Symlink { target: None },
    };
    Entry {
        name: name.to_owned(),
        kind,
        size: entry.size,
        modified: entry.modified,
        read_only: entry.read_only,
        hidden: name.starts_with('.'),
        extension: Path::new(name)
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_owned),
    }
}

fn synthesised_dir(name: &str) -> Entry {
    Entry {
        name: name.to_owned(),
        kind: EntryKind::Dir,
        size: 0,
        modified: None,
        read_only: false,
        hidden: name.starts_with('.'),
        extension: None,
    }
}

/// Parent inner path (`""` for top-level entries).
fn parent_of(inner: &str) -> String {
    match inner.rsplit_once('/') {
        Some((parent, _)) => parent.to_owned(),
        None => String::new(),
    }
}

/// All indexed names at or below `inner` (subtree removal set).
fn subtree_names(index: &crate::ArchiveIndex, inner: &str) -> HashSet<String> {
    let prefix = format!("{inner}/");
    index
        .entries
        .iter()
        .filter(|e| e.inner == inner || e.inner.starts_with(&prefix))
        .map(|e| e.inner.clone())
        .collect()
}

/// `file (2).ext` numbering for [`ConflictPolicy::Rename`] copies.
fn numbered_inner(inner: &str, number: u32) -> String {
    let (dir, name) = match inner.rsplit_once('/') {
        Some((dir, name)) => (format!("{dir}/"), name),
        None => (String::new(), inner),
    };
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            (stem.to_owned(), format!(".{ext}"))
        }
        _ => (name.to_owned(), String::new()),
    };
    format!("{dir}{stem} ({number}){ext}")
}

#[cfg(test)]
mod tests {
    use crate::ArchiveRegistry;
    use crate::FormatDriver;
    use crate::write::WriteEntry;
    use crate::zip_backend::ZipDriver;
    use sovera_vfs::{ConflictPolicy, EntryKind, RemoveMode, VfsBackend, VfsError, VfsPath};
    use std::path::Path;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let write_entries: Vec<WriteEntry> = entries
            .iter()
            .map(|(name, data)| WriteEntry {
                name: (*name).to_owned(),
                data: (*data).to_vec(),
                is_dir: false,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            })
            .collect();
        ZipDriver
            .write_archive(path, &write_entries)
            .expect("write zip fixture");
    }

    async fn mounted_zip() -> (tempfile::TempDir, ArchiveRegistry, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pack.zip");
        write_zip(
            &path,
            &[
                ("a.txt", b"alpha"),
                ("dir/b.txt", b"beta-content"),
                ("dir/sub/c.md", b"# c"),
            ],
        );
        let registry = ArchiveRegistry::new();
        let mount = registry
            .mount(&path.to_string_lossy())
            .await
            .expect("mount zip");
        (dir, registry, mount.oid().to_owned())
    }

    #[tokio::test]
    async fn backend_lists_reads_and_reports_metadata() {
        let (_dir, registry, oid) = mounted_zip().await;
        let backend = registry.backend_for(&oid).expect("backend");
        assert_eq!(backend.scheme(), "archive");
        let caps = backend.capabilities();
        assert!(!caps.random_write && !caps.atomic_rename && !caps.symlink && !caps.hardlink);

        let root = VfsPath::archive(&oid, "");
        let children = backend.read_dir(&root).await.expect("list root");
        let names: Vec<&str> = children.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a.txt", "dir"]);
        let dir_entry = children.iter().find(|e| e.name == "dir").expect("dir");
        assert_eq!(dir_entry.kind, EntryKind::Dir);

        let file = VfsPath::archive(&oid, "dir/b.txt");
        let meta = backend.metadata(&file).await.expect("metadata");
        assert_eq!(meta.size, 12);
        assert_eq!(meta.extension.as_deref(), Some("txt"));

        let mut bytes = Vec::new();
        backend
            .open_read(&file)
            .await
            .expect("open_read")
            .read_to_end(&mut bytes)
            .await
            .expect("read");
        assert_eq!(bytes, b"beta-content");

        // Wrong mount id is refused by this backend instance.
        let foreign = VfsPath::archive("ffffffffffffffffffffffffffffffff", "a.txt");
        assert!(matches!(
            backend.metadata(&foreign).await,
            Err(VfsError::Unsupported(_))
        ));
        let missing = VfsPath::archive(&oid, "nope.txt");
        assert!(matches!(
            backend.metadata(&missing).await,
            Err(VfsError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn backend_writes_remove_rename_and_copy_via_repack() {
        let (_dir, registry, oid) = mounted_zip().await;
        let backend = registry.backend_for(&oid).expect("backend");
        let new_file = VfsPath::archive(&oid, "dir/new.txt");
        {
            let mut writer = backend.open_write(&new_file).await.expect("open_write");
            writer.write_all(b"fresh").await.expect("write");
            writer.shutdown().await.expect("shutdown commits");
        }
        let mut bytes = Vec::new();
        backend
            .open_read(&new_file)
            .await
            .expect("read new")
            .read_to_end(&mut bytes)
            .await
            .expect("read");
        assert_eq!(bytes, b"fresh");

        // Rename the directory subtree.
        backend
            .rename(
                &VfsPath::archive(&oid, "dir"),
                &VfsPath::archive(&oid, "moved"),
            )
            .await
            .expect("rename dir");
        assert!(
            backend
                .metadata(&VfsPath::archive(&oid, "moved/sub/c.md"))
                .await
                .is_ok()
        );
        assert!(matches!(
            backend.metadata(&VfsPath::archive(&oid, "dir")).await,
            Err(VfsError::NotFound(_))
        ));

        // Copy with overwrite, then remove the original (both modes repack).
        let copied = backend
            .copy_file(
                &VfsPath::archive(&oid, "a.txt"),
                &VfsPath::archive(&oid, "copy.txt"),
                ConflictPolicy::Overwrite,
            )
            .await
            .expect("copy");
        assert_eq!(copied, 5);
        backend
            .remove(&VfsPath::archive(&oid, "a.txt"), RemoveMode::Trash)
            .await
            .expect("remove");
        assert!(matches!(
            backend.metadata(&VfsPath::archive(&oid, "a.txt")).await,
            Err(VfsError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn iso_mount_is_read_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("disc.iso");
        std::fs::write(
            &path,
            sovera_testkit::build_minimal_iso(&[("hello.txt", b"hello iso\n")]),
        )
        .expect("write iso");
        let registry = ArchiveRegistry::new();
        let mount = registry
            .mount(&path.to_string_lossy())
            .await
            .expect("mount iso");
        assert!(!mount.writable());
        let backend = mount.backend();
        let oid = mount.oid().to_owned();

        let mut bytes = Vec::new();
        backend
            .open_read(&VfsPath::archive(&oid, "hello.txt"))
            .await
            .expect("open_read")
            .read_to_end(&mut bytes)
            .await
            .expect("read");
        assert_eq!(bytes, b"hello iso\n");

        assert!(matches!(
            backend
                .open_write(&VfsPath::archive(&oid, "hello.txt"))
                .await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend
                .create_dir(&VfsPath::archive(&oid, "newdir"), false)
                .await,
            Err(VfsError::Unsupported(_))
        ));
    }

    #[tokio::test]
    async fn tar_repack_preserves_mode_mtime_and_links() {
        use crate::index::ArchiveEntryKind;
        use crate::tar_backend::TarDriver;
        use crate::{ArchiveFormat, guard::Limits};

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pack.tar");
        let entries = vec![
            WriteEntry {
                name: "run.sh".into(),
                data: b"#!/bin/sh\n".to_vec(),
                is_dir: false,
                modified: Some(1_700_000_000),
                mode: Some(0o755),
                link_target: None,
                link_is_hard: false,
            },
            WriteEntry {
                name: "sym".into(),
                data: Vec::new(),
                is_dir: false,
                modified: Some(1_700_000_000),
                mode: Some(0o777),
                link_target: Some("run.sh".to_owned()),
                link_is_hard: false,
            },
            WriteEntry {
                name: "other.txt".into(),
                data: b"other".to_vec(),
                is_dir: false,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
        ];
        TarDriver::for_format(ArchiveFormat::Tar)
            .write_archive(&path, &entries)
            .expect("write tar fixture");

        let registry = ArchiveRegistry::new();
        let mount = registry
            .mount(&path.to_string_lossy())
            .await
            .expect("mount tar");
        let oid = mount.oid().to_owned();
        let backend = mount.backend();

        // Renaming one file repacks the whole archive; untouched entries
        // (and the renamed entry) must keep recorded metadata (audit M-23).
        backend
            .rename(
                &VfsPath::archive(&oid, "run.sh"),
                &VfsPath::archive(&oid, "moved.sh"),
            )
            .await
            .expect("rename triggers repack");

        let meta = backend
            .metadata(&VfsPath::archive(&oid, "moved.sh"))
            .await
            .expect("moved metadata");
        assert_eq!(meta.modified, Some(1_700_000_000));

        let snapshot = mount.snapshot();
        let sym = snapshot.lookup("sym").expect("symlink survives repack");
        assert_eq!(sym.kind, ArchiveEntryKind::Symlink);
        assert_eq!(sym.link_target.as_deref(), Some("run.sh"));
        assert_eq!(sym.mode, Some(0o777));

        let driver = TarDriver::for_format(ArchiveFormat::Tar);
        let index = driver
            .index(&path, &Limits::default())
            .expect("reindex rewritten tar");
        let moved = index.lookup("moved.sh").expect("moved entry");
        assert_eq!(moved.mode, Some(0o755));
        assert_eq!(moved.modified, Some(1_700_000_000));
    }

    #[tokio::test]
    async fn failed_commit_surfaces_error_and_creates_nothing() {
        // The journal is removed externally before shutdown, so the
        // commit on the blocking pool fails: shutdown must surface the
        // error (not report success) and no entry may appear (audit H-8).
        let (dir, registry, oid) = mounted_zip().await;
        let backend = registry.backend_for(&oid).expect("backend");
        let new_file = VfsPath::archive(&oid, "dir/new.txt");
        let mut writer = backend.open_write(&new_file).await.expect("open_write");
        writer.write_all(b"fresh").await.expect("write");
        writer.flush().await.expect("flush");

        let journals: Vec<std::path::PathBuf> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().contains(".sovera-tmp-"))
            })
            .collect();
        assert_eq!(journals.len(), 1, "exactly one journal temp expected");
        std::fs::remove_file(&journals[0]).expect("remove journal");

        assert!(writer.shutdown().await.is_err(), "commit must fail");
        assert!(matches!(
            backend.metadata(&new_file).await,
            Err(VfsError::NotFound(_))
        ));
    }
}
