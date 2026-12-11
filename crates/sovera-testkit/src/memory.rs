// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! An in-memory [`VfsBackend`] for tests, fixtures and deterministic listings.
//!
//! Paths are canonical absolute strings (`/`, `/alpha.txt`,
//! `/nested/gamma.md`). The root directory always exists; every other path
//! must be inserted or created before it can be listed. Entries, file bytes
//! and directory paths live in `RwLock`-guarded collections, so operations
//! work through `&self`. Listings are returned in insertion order, not
//! name order: like `LocalBackend`'s raw `readdir` order, the sequence is
//! unspecified by the trait contract, so a caller that forgets to sort
//! fails here just as it would against a real directory listing.
//!
//! File writers mirror a buffered writer over a real file: `open_write`
//! truncates or creates the entry immediately, written bytes stay in the
//! writer's buffer until `flush` or `shutdown` publishes them, and dropping
//! a writer with unflushed bytes discards those bytes (the truncation
//! remains). A caller bug that forgets to flush therefore loses data here
//! exactly as it would against `LocalBackend`.
//!
//! Entries created or written through this backend carry a real
//! modification time (Unix seconds), matching `LocalBackend`'s reported
//! mtimes instead of masking time-based logic behind `None`. Tests that
//! need a specific timestamp can set one explicitly with
//! [`MemoryVfs::set_modified`].

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Cursor};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use sovera_vfs::{
    BackendCaps, ConflictPolicy, Entry, EntryKind, RemoveMode, VfsBackend, VfsError, VfsPath,
    WatchLevel,
};
use tokio::io::{AsyncRead, AsyncWrite};

/// Upper bound on numbered destinations tried by [`ConflictPolicy::Rename`].
const MAX_RENAME_CANDIDATES: u32 = 10_000;

/// An in-memory filesystem backend.
///
/// The backend owns no OS resources and is cheap to build, which makes it the
/// default fake for unit tests. It advertises `"memory"` as its scheme and
/// deliberately supports neither symlinks nor hard links. There is no host
/// recycle bin, so [`RemoveMode::Trash`] degrades to a permanent removal —
/// documented here as the trait contract allows for backends without a
/// recycle bin. Listings follow insertion order rather than name order (see
/// the module docs), and entries carry real modification times that tests
/// can override with [`Self::set_modified`].
#[derive(Debug)]
pub struct MemoryVfs {
    entries: Arc<RwLock<BTreeMap<String, Entry>>>,
    files: Arc<RwLock<BTreeMap<String, Vec<u8>>>>,
    dirs: Arc<RwLock<BTreeSet<String>>>,
    /// Insertion sequence per canonical path, backing the listing order.
    order: Arc<RwLock<BTreeMap<String, u64>>>,
    next_order: Arc<AtomicU64>,
}

impl MemoryVfs {
    /// Creates an empty backend. The root directory exists implicitly.
    pub fn new() -> Self {
        let mut dirs = BTreeSet::new();
        dirs.insert("/".to_owned());
        Self {
            entries: Arc::new(RwLock::new(BTreeMap::new())),
            files: Arc::new(RwLock::new(BTreeMap::new())),
            dirs: Arc::new(RwLock::new(dirs)),
            order: Arc::new(RwLock::new(BTreeMap::new())),
            next_order: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Builds a backend from `(path, entry)` pairs.
    ///
    /// Later pairs overwrite earlier ones with the same canonical path. Added
    /// files start with empty content; use [`Self::insert_file`] or
    /// [`Self::write_file`] to supply bytes.
    pub fn with_entries<I, S>(entries: I) -> Self
    where
        I: IntoIterator<Item = (S, Entry)>,
        S: AsRef<str>,
    {
        let mut backend = Self::new();
        for (path, entry) in entries {
            backend.insert(path.as_ref(), entry);
        }
        backend
    }

    /// Inserts `entry` at `path`, replacing any existing entry.
    ///
    /// The derived fields (`name`, `hidden`, `extension`) are recomputed from
    /// the path. Empty or malformed paths and the root itself are ignored.
    pub fn insert(&mut self, path: &str, entry: Entry) {
        self.write_entry(path, entry);
    }

    /// Inserts a directory at `path`, replacing any existing entry.
    pub fn insert_dir(&mut self, path: &str) {
        self.write_dir(path);
    }

    /// Inserts a file at `path` containing `content`, deriving its size.
    pub fn insert_file(&mut self, path: &str, content: &[u8]) {
        self.write_file(path, content);
    }

    /// Sets the modification time reported for `path` (Unix seconds).
    ///
    /// Entries otherwise carry the real clock time at creation or write,
    /// like `LocalBackend` does. Tests for time-sensitive policies (for
    /// example [`ConflictPolicy::Compare`]) set explicit timestamps here so
    /// the expected outcome is seeded by the test rather than derived from
    /// whatever the backend happens to report.
    ///
    /// Returns `false` when no entry exists at `path`.
    pub fn set_modified(&self, path: &str, modified: Option<i64>) -> bool {
        let Some(key) = canonical_key(path) else {
            return false;
        };
        let Ok(mut entries) = self.entries.write() else {
            return false;
        };
        match entries.get_mut(&key) {
            Some(entry) => {
                entry.modified = modified;
                true
            }
            None => false,
        }
    }

    /// Records the insertion sequence of `key` unless it already has one.
    ///
    /// Overwriting an existing entry keeps its original position, matching
    /// how a real directory entry keeps its slot when its content changes.
    fn assign_order(&self, key: &str) {
        if let Ok(mut order) = self.order.write()
            && !order.contains_key(key)
        {
            let sequence = self.next_order.fetch_add(1, Ordering::SeqCst);
            order.insert(key.to_owned(), sequence);
        }
    }

    /// Shared insertion path for the public `&mut self` API and for the
    /// conformance [`FixtureWriter`](crate::conformance::FixtureWriter) impl,
    /// which inserts through `&self`.
    pub(crate) fn write_entry(&self, path: &str, entry: Entry) {
        let Some(key) = canonical_key(path) else {
            return;
        };
        if final_component(&key).is_none() {
            return;
        }

        let entry = derive_entry(&key, entry);
        let kind = entry.kind.clone();
        if let Ok(mut entries) = self.entries.write() {
            entries.insert(key.clone(), entry);
        }
        self.assign_order(&key);
        match kind {
            EntryKind::Dir => {
                if let Ok(mut dirs) = self.dirs.write() {
                    dirs.insert(key);
                }
            }
            EntryKind::File => {
                if let Ok(mut files) = self.files.write() {
                    files.entry(key).or_default();
                }
            }
            EntryKind::Symlink { .. } | EntryKind::Other => {}
        }
    }

    /// Inserts a directory through `&self`.
    pub(crate) fn write_dir(&self, path: &str) {
        self.write_entry(path, dir_entry());
    }

    /// Inserts a file through `&self`, replacing any existing bytes.
    pub(crate) fn write_file(&self, path: &str, content: &[u8]) {
        self.write_entry(path, file_entry(content));
        let Some(key) = canonical_key(path) else {
            return;
        };
        if final_component(&key).is_none() {
            return;
        }
        if let Ok(mut files) = self.files.write() {
            files.insert(key, content.to_vec());
        }
    }

    /// Returns the entry for `key`, including a synthetic root directory.
    fn entry(&self, key: &str) -> Result<Entry, VfsError> {
        if key == "/" {
            return Ok(derive_entry("/", dir_entry()));
        }
        let entries = self
            .entries
            .read()
            .map_err(|_| VfsError::Io("memory backend lock poisoned".to_owned()))?;
        entries
            .get(key)
            .cloned()
            .ok_or_else(|| VfsError::NotFound(key.to_owned()))
    }

    /// Returns the bytes stored for `key`, if any.
    fn content(&self, key: &str) -> Option<Vec<u8>> {
        self.files
            .read()
            .ok()
            .and_then(|files| files.get(key).cloned())
    }

    /// Whether `key` is a directory (the root always is).
    fn is_dir(&self, key: &str) -> bool {
        if key == "/" {
            return true;
        }
        self.entries.read().is_ok_and(|entries| {
            entries
                .get(key)
                .is_some_and(|entry| entry.kind == EntryKind::Dir)
        })
    }

    /// Whether an entry exists at `key`.
    fn exists(&self, key: &str) -> bool {
        key == "/"
            || self
                .entries
                .read()
                .is_ok_and(|entries| entries.contains_key(key))
    }

    /// Finds the first free numbered sibling for `to`.
    async fn free_copy_target(&self, to: &VfsPath) -> Result<VfsPath, VfsError> {
        for number in 2..=MAX_RENAME_CANDIDATES {
            let candidate =
                numbered_path(to, number).ok_or_else(|| VfsError::InvalidPath(to.to_string()))?;
            match self.metadata(&candidate).await {
                Err(VfsError::NotFound(_)) => return Ok(candidate),
                Ok(_) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(VfsError::Io(format!("{to}: no free numbered copy target")))
    }
}

impl Default for MemoryVfs {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl VfsBackend for MemoryVfs {
    fn scheme(&self) -> &'static str {
        "memory"
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            watch: WatchLevel::None,
            random_write: true,
            atomic_rename: true,
            symlink: false,
            hardlink: false,
        }
    }

    async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError> {
        let key = path.as_str();
        let children: Vec<(String, Entry)> = {
            let Ok(entries) = self.entries.read() else {
                return Err(VfsError::Io("memory backend lock poisoned".to_owned()));
            };
            let is_directory = key == "/"
                || entries
                    .get(key)
                    .is_some_and(|entry| entry.kind == EntryKind::Dir);
            if !is_directory {
                return Err(VfsError::NotFound(key.to_owned()));
            }

            entries
                .iter()
                .filter(|&(child, _)| parent_of(child) == Some(key))
                .map(|(child, entry)| (child.clone(), entry.clone()))
                .collect()
        };

        // Insertion order, deliberately not name order: the trait leaves
        // ordering unspecified, and a name-sorted fake would mask callers
        // that forget to sort. Entries without a sequence (only possible
        // for the synthetic root, which is never a child) sort last by name.
        let sequences: BTreeMap<String, u64> = self
            .order
            .read()
            .map_err(|_| VfsError::Io("memory backend lock poisoned".to_owned()))?
            .clone();
        let mut children: Vec<(u64, Entry)> = children
            .into_iter()
            .map(|(child, entry)| (sequences.get(&child).copied().unwrap_or(u64::MAX), entry))
            .collect();
        children.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.name.cmp(&right.1.name))
        });
        Ok(children.into_iter().map(|(_, entry)| entry).collect())
    }

    async fn metadata(&self, path: &VfsPath) -> Result<Entry, VfsError> {
        self.entry(path.as_str())
    }

    async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<(), VfsError> {
        let key = path.as_str();
        if key == "/" {
            return Ok(());
        }
        if let Ok(entry) = self.entry(key) {
            return if entry.kind == EntryKind::Dir {
                Ok(())
            } else {
                Err(VfsError::Io(format!("{path}: is a file")))
            };
        }

        let parent = parent_of(key).ok_or_else(|| VfsError::InvalidPath(key.to_owned()))?;
        if !self.is_dir(parent) {
            if !recursive {
                return Err(VfsError::NotFound(parent.to_owned()));
            }
            self.create_dir(&VfsPath::local(parent), true).await?;
        }
        self.write_dir(key);
        Ok(())
    }

    async fn remove(&self, path: &VfsPath, mode: RemoveMode) -> Result<(), VfsError> {
        // There is no host recycle bin behind an in-memory backend, so both
        // modes dispose of the entry immediately.
        let _ = mode;
        let key = path.as_str();
        if key == "/" {
            return Err(VfsError::Io("the memory root cannot be removed".to_owned()));
        }
        if !self.exists(key) {
            return Err(VfsError::NotFound(key.to_owned()));
        }

        let prefix = format!("{key}/");
        let keep = |candidate: &str| candidate != key && !candidate.starts_with(&prefix);
        if let Ok(mut entries) = self.entries.write() {
            entries.retain(|candidate, _| keep(candidate));
        }
        if let Ok(mut files) = self.files.write() {
            files.retain(|candidate, _| keep(candidate));
        }
        if let Ok(mut dirs) = self.dirs.write() {
            dirs.retain(|candidate| keep(candidate));
        }
        if let Ok(mut order) = self.order.write() {
            order.retain(|candidate, _| keep(candidate));
        }
        Ok(())
    }

    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<(), VfsError> {
        let source = from.as_str();
        let target = to.as_str();
        if source == "/" || target == "/" {
            return Err(VfsError::Io("the memory root cannot be renamed".to_owned()));
        }
        if !self.exists(source) {
            return Err(VfsError::NotFound(source.to_owned()));
        }
        let parent = parent_of(target).ok_or_else(|| VfsError::InvalidPath(target.to_owned()))?;
        if !self.is_dir(parent) {
            return Err(VfsError::NotFound(parent.to_owned()));
        }
        if target.starts_with(&format!("{source}/")) {
            return Err(VfsError::Io(format!(
                "{from}: cannot move an entry into itself"
            )));
        }

        // Capture the subtree before removing anything, then reinsert it under
        // the new prefix. A destination that already exists is replaced.
        let prefix = format!("{source}/");
        let translated = |key: &str| -> String {
            if key == source {
                target.to_owned()
            } else {
                format!("{target}{}", &key[source.len()..])
            }
        };
        let (moved_entries, moved_files): (Vec<(String, Entry)>, Vec<(String, Vec<u8>)>) = {
            let entry_guard = self.entries.read().map_err(lock_error)?;
            let file_guard = self.files.read().map_err(lock_error)?;
            let entries = entry_guard
                .iter()
                .filter(|(key, _)| key.as_str() == source || key.starts_with(&prefix))
                .map(|(key, entry)| (translated(key), entry.clone()))
                .collect();
            let files = file_guard
                .iter()
                .filter(|(key, _)| key.as_str() == source || key.starts_with(&prefix))
                .map(|(key, content)| (translated(key), content.clone()))
                .collect();
            (entries, files)
        };

        self.remove(from, RemoveMode::Permanent).await?;
        if self.exists(target) {
            self.remove(to, RemoveMode::Permanent).await?;
        }

        let moved_keys: Vec<String> = {
            let mut entry_guard = self.entries.write().map_err(lock_error)?;
            let mut file_guard = self.files.write().map_err(lock_error)?;
            let mut dir_guard = self.dirs.write().map_err(lock_error)?;
            let mut keys = Vec::with_capacity(moved_entries.len());
            for (key, entry) in moved_entries {
                let entry = derive_entry(&key, entry);
                if entry.kind == EntryKind::Dir {
                    dir_guard.insert(key.clone());
                } else {
                    dir_guard.remove(&key);
                }
                entry_guard.insert(key.clone(), entry);
                keys.push(key);
            }
            for (key, content) in moved_files {
                file_guard.insert(key, content);
            }
            keys
        };
        // The removals above cleared the old sequences, so each moved entry
        // takes a fresh position at the end of its new parent's listing.
        for key in &moved_keys {
            self.assign_order(key);
        }
        Ok(())
    }

    async fn copy_file(
        &self,
        from: &VfsPath,
        to: &VfsPath,
        policy: ConflictPolicy,
    ) -> Result<u64, VfsError> {
        let source = self.entry(from.as_str())?;
        if source.kind != EntryKind::File {
            return Err(VfsError::Io(format!("{from}: not a regular file")));
        }

        let existing = match self.entry(to.as_str()) {
            Ok(entry) => Some(entry),
            Err(VfsError::NotFound(_)) => None,
            Err(error) => return Err(error),
        };

        let target = match (existing, policy) {
            (None, _) => to.clone(),
            (Some(_), ConflictPolicy::Skip) => return Ok(0),
            (Some(_), ConflictPolicy::Overwrite) => to.clone(),
            (Some(existing), ConflictPolicy::Compare) => {
                if existing.size == source.size && existing.modified == source.modified {
                    return Ok(0);
                }
                to.clone()
            }
            (Some(_), ConflictPolicy::Rename) => self.free_copy_target(to).await?,
        };

        let parent =
            parent_of(target.as_str()).ok_or_else(|| VfsError::InvalidPath(target.to_string()))?;
        if !self.is_dir(parent) {
            return Err(VfsError::NotFound(parent.to_owned()));
        }

        let content = self.content(from.as_str()).unwrap_or_default();
        self.write_file(target.as_str(), &content);
        Ok(content.len() as u64)
    }

    async fn open_read(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError> {
        let entry = self.entry(path.as_str())?;
        if entry.kind != EntryKind::File {
            return Err(VfsError::Io(format!("{path}: not a regular file")));
        }
        let content = self.content(path.as_str()).unwrap_or_default();
        Ok(Box::new(Cursor::new(content)))
    }

    async fn open_write(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError> {
        let key = path.as_str();
        if key == "/" {
            return Err(VfsError::Io("cannot write the memory root".to_owned()));
        }
        let parent = parent_of(key).ok_or_else(|| VfsError::InvalidPath(key.to_owned()))?;
        if !self.is_dir(parent) {
            return Err(VfsError::NotFound(parent.to_owned()));
        }
        if let Ok(entry) = self.entry(key)
            && entry.kind == EntryKind::Dir
        {
            return Err(VfsError::Io(format!("{path}: is a directory")));
        }
        // `File::create` semantics: the entry appears (or is truncated)
        // immediately, before any bytes are written. The writer's buffer
        // then holds unflushed bytes that only `flush`/`shutdown` publish.
        self.write_file(key, &[]);
        Ok(Box::new(MemoryFileWriter {
            key: key.to_owned(),
            entries: Arc::clone(&self.entries),
            files: Arc::clone(&self.files),
            dirs: Arc::clone(&self.dirs),
            buffer: Vec::new(),
        }))
    }
}

/// A buffered [`AsyncWrite`] over a [`MemoryVfs`] entry.
///
/// Bytes accumulate in `buffer`; only `flush` and `shutdown` publish them.
/// Dropping the writer discards whatever remains unflushed — the entry
/// itself was already created or truncated by `open_write`, exactly as
/// `File::create` truncates before a buffered writer loses its buffer.
#[derive(Debug)]
struct MemoryFileWriter {
    key: String,
    entries: Arc<RwLock<BTreeMap<String, Entry>>>,
    files: Arc<RwLock<BTreeMap<String, Vec<u8>>>>,
    dirs: Arc<RwLock<BTreeSet<String>>>,
    buffer: Vec<u8>,
}

impl MemoryFileWriter {
    /// Publishes the buffered bytes through all three views of the backend.
    fn commit(&mut self) {
        if let (Ok(mut entries), Ok(mut files), Ok(mut dirs)) =
            (self.entries.write(), self.files.write(), self.dirs.write())
        {
            let content = self.buffer.clone();
            entries.insert(
                self.key.clone(),
                derive_entry(&self.key, file_entry(&content)),
            );
            files.insert(self.key.clone(), content);
            dirs.remove(&self.key);
        }
    }
}

impl AsyncWrite for MemoryFileWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.buffer.extend_from_slice(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().commit();
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().commit();
        Poll::Ready(Ok(()))
    }
}

// Deliberately no `Drop` commit: unflushed bytes are lost on drop, matching
// a buffered writer over a real file. Previously flushed bytes stay.

/// Normalises a path string through [`VfsPath::parse`].
fn canonical_key(path: &str) -> Option<String> {
    VfsPath::parse(path)
        .ok()
        .map(|parsed| parsed.as_str().to_owned())
}

/// Recomputes the fields derived from a path after a move or rename.
fn derive_entry(key: &str, entry: Entry) -> Entry {
    let name = final_component(key).unwrap_or(key);
    Entry {
        name: name.to_owned(),
        hidden: name.starts_with('.'),
        extension: Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_owned),
        ..entry
    }
}

/// Current Unix time in seconds, for entry `modified` stamps.
fn now_secs() -> Option<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
}

/// Builds a directory entry with no derived metadata yet.
fn dir_entry() -> Entry {
    Entry {
        name: String::new(),
        kind: EntryKind::Dir,
        size: 0,
        modified: now_secs(),
        read_only: false,
        hidden: false,
        extension: None,
    }
}

/// Builds a file entry whose size is the length of `content`.
fn file_entry(content: &[u8]) -> Entry {
    Entry {
        name: String::new(),
        kind: EntryKind::File,
        size: content.len() as u64,
        modified: now_secs(),
        read_only: false,
        hidden: false,
        extension: None,
    }
}

/// Maps a poisoned lock onto the typed VFS error surface.
fn lock_error<T>(_: PoisonError<T>) -> VfsError {
    VfsError::Io("memory backend lock poisoned".to_owned())
}

/// Builds the `file (2).ext` sibling for a numbered copy.
///
/// The in-memory backend keys paths as canonical `/`-separated strings, so the
/// sibling is assembled textually rather than through `std::path::Path::join`
/// (which would emit `\` separators on Windows).
fn numbered_path(path: &VfsPath, number: u32) -> Option<VfsPath> {
    let target = Path::new(path.as_str());
    let name = target.file_name()?.to_str()?;
    let stem = target.file_stem()?.to_str()?;
    let extension = match target.extension().and_then(|extension| extension.to_str()) {
        Some(extension) if !extension.is_empty() => format!(".{extension}"),
        _ => String::new(),
    };
    let base = if stem.is_empty() { name } else { stem };
    let numbered = format!("{base} ({number}){extension}");
    let parent = path
        .as_str()
        .rsplit_once('/')
        .map_or("", |(parent, _)| parent);
    let full = match parent {
        "" | "/" => format!("/{numbered}"),
        _ => format!("{parent}/{numbered}"),
    };
    VfsPath::parse(&full).ok()
}

/// Returns the final component of a canonical path, or `None` for the root.
fn final_component(path: &str) -> Option<&str> {
    if path == "/" {
        return None;
    }
    match path.rfind('/') {
        Some(index) => Some(&path[index + 1..]),
        None => Some(path),
    }
}

/// Returns the parent of a canonical path, or `None` for the root.
fn parent_of(path: &str) -> Option<&str> {
    if path == "/" || path.is_empty() {
        return None;
    }
    match path.rfind('/') {
        Some(0) => Some("/"),
        Some(index) => Some(&path[..index]),
        None => Some(""),
    }
}

#[cfg(test)]
mod tests {
    use super::{MemoryVfs, final_component, parent_of};
    use sovera_vfs::{Entry, EntryKind, VfsBackend, VfsError, VfsPath, WatchLevel};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn root() -> VfsPath {
        VfsPath::parse("/").expect("root path")
    }

    #[test]
    fn declares_memory_capabilities() {
        let backend = MemoryVfs::new();
        assert_eq!(backend.scheme(), "memory");
        let caps = backend.capabilities();
        assert_eq!(caps.watch, WatchLevel::None);
        assert!(caps.random_write);
        assert!(caps.atomic_rename);
        assert!(!caps.symlink);
        assert!(!caps.hardlink);
    }

    #[test]
    fn computes_path_components() {
        assert_eq!(parent_of("/alpha.txt"), Some("/"));
        assert_eq!(parent_of("/nested/gamma.md"), Some("/nested"));
        assert_eq!(parent_of("/"), None);
        assert_eq!(final_component("/alpha.txt"), Some("alpha.txt"));
        assert_eq!(final_component("/nested/gamma.md"), Some("gamma.md"));
        assert_eq!(final_component("/"), None);
    }

    #[tokio::test]
    async fn lists_root_in_insertion_order_and_derives_metadata() {
        let mut backend = MemoryVfs::new();
        backend.insert_file("/beta.rs", b"fn main() {}");
        backend.insert_file("/alpha.txt", b"alpha");
        backend.insert_dir("/nested");
        backend.insert_file("/.hidden", b"hidden");

        let entries = backend.read_dir(&root()).await.expect("read root");
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        // Insertion order, not name order: the trait leaves ordering
        // unspecified, so the fake must not guarantee a sorted listing.
        assert_eq!(names, ["beta.rs", "alpha.txt", "nested", ".hidden"]);
        assert!(
            entries.iter().all(|entry| entry.modified.is_some()),
            "inserted entries carry a real modification time: {entries:?}"
        );

        let hidden = entries
            .iter()
            .find(|entry| entry.name == ".hidden")
            .expect("hidden entry");
        assert!(hidden.hidden);
        assert!(hidden.extension.is_none());

        let alpha = entries
            .iter()
            .find(|entry| entry.name == "alpha.txt")
            .expect("alpha entry");
        assert_eq!(alpha.kind, EntryKind::File);
        assert_eq!(alpha.size, 5);
        assert_eq!(alpha.extension.as_deref(), Some("txt"));

        let nested = entries
            .iter()
            .find(|entry| entry.name == "nested")
            .expect("nested entry");
        assert_eq!(nested.kind, EntryKind::Dir);
        assert!(!nested.hidden);
        assert!(nested.extension.is_none());
    }

    #[tokio::test]
    async fn lists_only_direct_children() {
        let mut backend = MemoryVfs::new();
        backend.insert_dir("/nested");
        backend.insert_file("/nested/gamma.md", b"# gamma");
        backend.insert_file("/alpha.txt", b"alpha");

        let nested = VfsPath::parse("/nested").expect("nested path");
        let entries = backend.read_dir(&nested).await.expect("read nested");
        let gamma = entries.first().expect("one child");
        assert_eq!(entries.len(), 1);
        assert_eq!(gamma.name, "gamma.md");
        assert_eq!(gamma.size, 7);
    }

    #[tokio::test]
    async fn unknown_and_file_paths_are_not_found() {
        let mut backend = MemoryVfs::new();
        backend.insert_file("/alpha.txt", b"alpha");

        let missing = VfsPath::parse("/missing").expect("missing path");
        let error = backend
            .read_dir(&missing)
            .await
            .expect_err("missing path must fail");
        assert!(matches!(error, VfsError::NotFound(_)));

        let file = VfsPath::parse("/alpha.txt").expect("file path");
        let error = backend
            .read_dir(&file)
            .await
            .expect_err("a file is not a directory");
        assert!(matches!(error, VfsError::NotFound(_)));
    }

    #[tokio::test]
    async fn builds_from_entries() {
        let entry = Entry {
            name: String::new(),
            kind: EntryKind::File,
            size: 3,
            modified: None,
            read_only: false,
            hidden: false,
            extension: None,
        };
        let backend = MemoryVfs::with_entries([("/sample.dat", entry)]);
        let entries = backend.read_dir(&root()).await.expect("read root");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "sample.dat");
        assert_eq!(entries[0].size, 3);
        assert_eq!(entries[0].extension.as_deref(), Some("dat"));
    }

    #[tokio::test]
    async fn flushed_writes_are_visible_to_readers() {
        let backend = MemoryVfs::new();
        let path = VfsPath::parse("/flushed.txt").expect("file path");
        {
            let mut writer = backend.open_write(&path).await.expect("open writer");
            writer
                .write_all(b"committed on flush")
                .await
                .expect("write");
            writer.flush().await.expect("flush");
        }

        let mut reader = backend.open_read(&path).await.expect("open reader");
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.expect("read bytes");
        assert_eq!(bytes, b"committed on flush".to_vec());
    }

    #[tokio::test]
    async fn unflushed_writes_are_lost_when_the_writer_is_dropped() {
        let mut backend = MemoryVfs::new();
        backend.insert_file("/existing.txt", b"previous content");
        let path = VfsPath::parse("/existing.txt").expect("file path");
        let created = VfsPath::parse("/created.txt").expect("file path");
        {
            let mut writer = backend.open_write(&path).await.expect("open writer");
            writer
                .write_all(b"never flushed")
                .await
                .expect("write bytes");
            // No flush or shutdown: dropping loses the buffered bytes, but
            // the truncation from `open_write` remains (File::create).
            let entry = backend.metadata(&path).await.expect("truncated entry");
            assert_eq!(entry.size, 0, "open_write truncates immediately");
        }
        {
            let mut writer = backend.open_write(&created).await.expect("open writer");
            writer.write_all(b"also lost").await.expect("write bytes");
        }

        let mut reader = backend.open_read(&path).await.expect("open reader");
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.expect("read bytes");
        assert!(bytes.is_empty(), "unflushed bytes must not survive drop");

        let created_entry = backend
            .metadata(&created)
            .await
            .expect("created entry exists after open_write");
        assert_eq!(created_entry.size, 0);
    }

    #[tokio::test]
    async fn compare_uses_settable_modified_times() {
        use sovera_vfs::ConflictPolicy;

        let mut backend = MemoryVfs::new();
        backend.insert_file("/source.txt", b"compare-me");
        backend.insert_file("/dest.txt", b"XXXXXXXXXX");
        let source = VfsPath::parse("/source.txt").expect("source path");
        let dest = VfsPath::parse("/dest.txt").expect("dest path");

        assert!(!backend.set_modified("/nope.txt", Some(1)));
        assert!(backend.set_modified("/source.txt", Some(1_700_000_000)));
        assert!(backend.set_modified("/dest.txt", Some(1_700_000_000)));

        // Same size and same seeded mtime: Compare skips even though the
        // contents differ, because the policy is a cheap change detector.
        let copied = backend
            .copy_file(&source, &dest, ConflictPolicy::Compare)
            .await
            .expect("compare copy");
        assert_eq!(copied, 0);
        let mut reader = backend.open_read(&dest).await.expect("open dest");
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.expect("read dest");
        assert_eq!(bytes, b"XXXXXXXXXX".to_vec());

        // A newer destination mtime flips the same comparison to a copy.
        assert!(backend.set_modified("/source.txt", Some(1_700_000_100)));
        let copied = backend
            .copy_file(&source, &dest, ConflictPolicy::Compare)
            .await
            .expect("compare copy after mtime bump");
        assert_eq!(copied, 10);
        let mut reader = backend.open_read(&dest).await.expect("open dest again");
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .await
            .expect("read dest again");
        assert_eq!(bytes, b"compare-me".to_vec());
    }
}
