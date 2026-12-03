// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! An in-memory [`VfsBackend`] for tests, fixtures and deterministic listings.
//!
//! Paths are canonical absolute strings (`/`, `/alpha.txt`,
//! `/nested/gamma.md`). The root directory always exists; every other path
//! must be inserted before it can be listed. Entries live in a [`BTreeMap`]
//! behind an [`RwLock`], so [`MemoryVfs::read_dir`] works through `&self` and
//! children are returned sorted by name.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::RwLock;

use sovera_vfs::{BackendCaps, Entry, EntryKind, VfsBackend, VfsError, VfsPath, WatchLevel};

/// An in-memory filesystem backend.
///
/// The backend owns no OS resources and is cheap to build, which makes it the
/// default fake for unit tests. It advertises `"memory"` as its scheme and
/// deliberately supports neither symlinks nor hard links.
#[derive(Debug)]
pub struct MemoryVfs {
    entries: RwLock<BTreeMap<String, Entry>>,
}

impl MemoryVfs {
    /// Creates an empty backend. The root directory exists implicitly.
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(BTreeMap::new()),
        }
    }

    /// Builds a backend from `(path, entry)` pairs.
    ///
    /// Later pairs overwrite earlier ones with the same canonical path.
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
        self.write_entry(path, dir_entry());
    }

    /// Inserts a file at `path` containing `content`, deriving its size.
    pub fn insert_file(&mut self, path: &str, content: &[u8]) {
        self.write_entry(path, file_entry(content));
    }

    /// Shared insertion path for the public `&mut self` API and for the
    /// conformance [`FixtureWriter`](crate::conformance::FixtureWriter) impl,
    /// which inserts through `&self`.
    pub(crate) fn write_entry(&self, path: &str, entry: Entry) {
        let Ok(path) = VfsPath::parse(path) else {
            return;
        };
        let key = path.as_str();
        let Some(name) = final_component(key) else {
            return;
        };
        let entry = Entry {
            name: name.to_owned(),
            hidden: name.starts_with('.'),
            extension: Path::new(name)
                .extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_owned),
            ..entry
        };
        if let Ok(mut entries) = self.entries.write() {
            entries.insert(key.to_owned(), entry);
        }
    }

    /// Inserts a directory through `&self`.
    pub(crate) fn write_dir(&self, path: &str) {
        self.write_entry(path, dir_entry());
    }

    /// Inserts a file through `&self`.
    pub(crate) fn write_file(&self, path: &str, content: &[u8]) {
        self.write_entry(path, file_entry(content));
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
}
