// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! An in-memory [`VfsBackend`] for tests, fixtures and deterministic listings.
//!
//! Paths are canonical absolute strings (`/`, `/alpha.txt`,
//! `/nested/gamma.md`). The root directory always exists; every other path
//! must be inserted or created before it can be listed. Entries, file bytes
//! and directory paths live in `RwLock`-guarded collections, so operations
//! work through `&self` and children are returned sorted by name.
//!
//! File writers commit their buffered bytes on flush, shutdown or drop, so a
//! caller that writes and then opens the same path for reading sees the new
//! content without any extra plumbing.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Cursor};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};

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
/// recycle bin, so [`RemoveMode::Trash`] behaves like a permanent removal.
#[derive(Debug)]
pub struct MemoryVfs {
    entries: Arc<RwLock<BTreeMap<String, Entry>>>,
    files: Arc<RwLock<BTreeMap<String, Vec<u8>>>>,
    dirs: Arc<RwLock<BTreeSet<String>>>,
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

        let mut children: Vec<Entry> = entries
            .iter()
            .filter(|&(child, _)| parent_of(child) == Some(key))
            .map(|(_, entry)| entry.clone())
            .collect();
        children.sort_by_key(|entry| entry.name.clone());
        Ok(children)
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

        let mut entry_guard = self.entries.write().map_err(lock_error)?;
        let mut file_guard = self.files.write().map_err(lock_error)?;
        let mut dir_guard = self.dirs.write().map_err(lock_error)?;
        for (key, entry) in moved_entries {
            let entry = derive_entry(&key, entry);
            if entry.kind == EntryKind::Dir {
                dir_guard.insert(key.clone());
            } else {
                dir_guard.remove(&key);
            }
            entry_guard.insert(key, entry);
        }
        for (key, content) in moved_files {
            file_guard.insert(key, content);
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
        Ok(Box::new(MemoryFileWriter {
            key: key.to_owned(),
            entries: Arc::clone(&self.entries),
            files: Arc::clone(&self.files),
            dirs: Arc::clone(&self.dirs),
            buffer: Vec::new(),
            committed: false,
        }))
    }
}

/// An [`AsyncWrite`] that commits buffered bytes into a [`MemoryVfs`].
#[derive(Debug)]
struct MemoryFileWriter {
    key: String,
    entries: Arc<RwLock<BTreeMap<String, Entry>>>,
    files: Arc<RwLock<BTreeMap<String, Vec<u8>>>>,
    dirs: Arc<RwLock<BTreeSet<String>>>,
    buffer: Vec<u8>,
    committed: bool,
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
            self.committed = true;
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
        this.committed = false;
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

impl Drop for MemoryFileWriter {
    fn drop(&mut self) {
        if !self.committed {
            self.commit();
        }
    }
}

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

/// Builds a directory entry with no derived metadata yet.
fn dir_entry() -> Entry {
    Entry {
        name: String::new(),
        kind: EntryKind::Dir,
        size: 0,
        modified: None,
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
        modified: None,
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
    async fn lists_root_sorted_and_derives_metadata() {
        let mut backend = MemoryVfs::new();
        backend.insert_file("/beta.rs", b"fn main() {}");
        backend.insert_file("/alpha.txt", b"alpha");
        backend.insert_dir("/nested");
        backend.insert_file("/.hidden", b"hidden");

        let entries = backend.read_dir(&root()).await.expect("read root");
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, [".hidden", "alpha.txt", "beta.rs", "nested"]);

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
    async fn writes_are_visible_when_the_writer_is_dropped() {
        let backend = MemoryVfs::new();
        let path = VfsPath::parse("/dropped.txt").expect("file path");
        {
            let mut writer = backend.open_write(&path).await.expect("open writer");
            writer
                .write_all(b"committed on drop")
                .await
                .expect("write bytes");
        }

        let mut reader = backend.open_read(&path).await.expect("open reader");
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.expect("read bytes");
        assert_eq!(bytes, b"committed on drop".to_vec());
    }
}
