// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! [`ArchiveBackend`]: one mounted archive as a [`VfsBackend`] (ADR-0017 D2).
//!
//! Paths are `sovera://archive/<oid>[/<inner>]`; the oid must equal this
//! mount's id or the operation is [`VfsError::Unsupported`]. Directories are
//! synthesised from entry prefixes, so containers without explicit directory
//! records (most tars) list naturally. Reads buffer the whole entry in the
//! blocking pool and hand back a cursor — a deliberate M5 tradeoff documented
//! in the crate docs. Writes, removals, renames and copies are journaled
//! repacks (see [`crate::write`]); read-only formats refuse them all.
//! Symlinks surface as metadata only and are never followed: opening one for
//! reading or writing is unsupported.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use sovera_vfs::{
    BackendCaps, ConflictPolicy, Entry, EntryKind, RemoveMode, VfsBackend, VfsError, VfsPath,
    WatchLevel,
};
use tokio::io::{AsyncRead, AsyncWrite};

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

    /// Runs a repack on the blocking pool and installs the rebuilt index.
    async fn apply_repack(
        &self,
        upserts: Vec<WriteEntry>,
        removals: &HashSet<String>,
    ) -> Result<(), VfsError> {
        let mount = Arc::clone(&self.mount);
        let removals = removals.clone();
        let index = tokio::task::spawn_blocking(move || repack(&mount, upserts, &removals))
            .await
            .map_err(|error| VfsError::Io(format!("repack task failed: {error}")))?
            .map_err(VfsError::from)?;
        self.mount.replace_index(index);
        Ok(())
    }

    /// Reads one indexed file entry fully, on the blocking pool.
    async fn read_entry_bytes(&self, entry: &ArchiveEntry) -> Result<Vec<u8>, VfsError> {
        let entry = entry.clone();
        let expected = entry.size;
        let inner_name = entry.inner.clone();
        let source = self.mount.source_path().to_path_buf();
        let format = self.mount.format();
        let bytes =
            tokio::task::spawn_blocking(move || driver_for(format).read_entry(&source, &entry))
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
            // Materialise every missing ancestor as an explicit dir entry.
            let mut chain: Vec<String> = Vec::new();
            let mut current = parent.clone();
            while !current.is_empty() && !index.is_dir_path(&current) {
                chain.push(current.clone());
                current = parent_of(&current);
            }
            for dir in chain.iter().rev() {
                upserts.push(WriteEntry {
                    name: dir.clone(),
                    data: Vec::new(),
                    is_dir: true,
                });
            }
        }
        upserts.push(WriteEntry {
            name: inner,
            data: Vec::new(),
            is_dir: true,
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
        let mut removals = HashSet::new();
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
                }),
                _ => {
                    let data = self.read_entry_bytes(entry).await?;
                    upserts.push(WriteEntry {
                        name: new_name,
                        data,
                        is_dir: false,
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
        if index.is_dir_path(&to_inner) && existing.is_none() {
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

        let data = self.read_entry_bytes(&source).await?;
        let copied = data.len() as u64;
        self.apply_repack(
            vec![WriteEntry {
                name: target_inner,
                data,
                is_dir: false,
            }],
            &HashSet::new(),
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
        let bytes = self.read_entry_bytes(entry).await?;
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
}
