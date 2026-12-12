// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Shared fixtures and fakes for SOVERA's test suites.
//!
//! This crate provides three VFS fakes and two contract suites:
//!
//! - [`MemoryVfs`] — an in-memory [`VfsBackend`](sovera_vfs::VfsBackend) with
//!   an implicit root, insertion-ordered listings and real modification
//!   times. Use it for tests that must not touch the disk.
//! - [`ScriptedVfs`] — wraps any backend and replays a [`Script`] of
//!   outcomes per operation, so a test can inject a typed failure or a
//!   small delay into the next `metadata` / `open_read` / `copy_file` / …
//!   call without a mock framework.
//! - [`sample_tree`] — a real directory tree in a [`tempfile::TempDir`] for
//!   tests that need the local backend.
//!
//! [`conformance`] contains the backend conformance suite v1 and
//! [`write_conformance`] the write-contract suite v2.
//! [`assert_read_dir_contract`] returns human-readable failures instead of
//! panicking, so callers can attach backend-specific context to whichever
//! assertion eventually fails. The suite is written once and inherited by
//! every backend: a new backend is only considered supported once it passes
//! the same checks as [`LocalBackend`](sovera_vfs::LocalBackend).

#![forbid(unsafe_code)]

pub mod conformance;
pub mod iso;
mod memory;
mod scripted;
pub mod write_conformance;

pub use iso::build_minimal_iso;

pub use conformance::{
    FixtureWriter, assert_read_dir_contract, assert_read_only_contract, memory_fixture,
};
pub use memory::MemoryVfs;
pub use scripted::{OperationScripts, Script, ScriptedVfs};
pub use write_conformance::{
    WriteContractOptions, assert_trash_contract, assert_trash_degradation_contract,
    assert_write_contract, assert_write_contract_with_options,
};

/// SAF conformance fixtures, available only with the `saf` feature.
///
/// [`SafFixtureWriter`] is the alias used by `assert_read_dir_contract` and
/// `assert_write_contract` when a `SafBackend` is the backend under test.
/// The [`MemoryJni`] fake lives here (duplicated from the SAF unit tests in
/// `sovera-vfs`, with the temp-file syncback those tests never needed) so
/// the shared suites can run against a SAF backend in `sovera-testkit`'s
/// own test targets — which is where the CI `saf` step runs them.
#[cfg(all(feature = "saf", unix))]
pub mod saf_fixture {
    use std::collections::BTreeMap;
    use std::os::fd::IntoRawFd;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use sovera_vfs::VfsBackend;
    use sovera_vfs::saf::{SafBackend, SafCaps, SafChild, SafJni, SafKind, SafMode};
    use sovera_vfs::{
        ConflictPolicy, Entry, RemoveMode, TrashCaps, TrashEntry, TrashId, VfsError, VfsPath,
    };
    use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

    use crate::FixtureWriter;

    /// Root URI of the [`MemoryJni`] fake tree.
    pub const SAF_FAKE_ROOT: &str = "content://fake/tree/root";

    /// Base timestamp for fake document `modified` values.
    const FAKE_EPOCH: i64 = 1_700_000_000;

    /// The SAF backend used as a conformance fixture.
    ///
    /// `SafBackend` implements [`VfsBackend`] in `sovera-vfs`; this module adds
    /// the small seeding surface the v1 read suite expects, so the same
    /// contract checks run against SAF, local and in-memory backends.
    pub type SafFixtureWriter = SafBackend;

    #[async_trait::async_trait]
    impl FixtureWriter for SafBackend {
        async fn create_dir(&self, parent: &VfsPath, name: &str) -> Result<(), VfsError> {
            let path = parent.join(name)?;
            VfsBackend::create_dir(self, &path, true).await
        }

        async fn write_file(
            &self,
            parent: &VfsPath,
            name: &str,
            content: &[u8],
        ) -> Result<(), VfsError> {
            let path = parent.join(name)?;
            // SAF cannot open an absent document for writing; create it first.
            if matches!(
                VfsBackend::metadata(self, &path).await,
                Err(VfsError::NotFound(_))
            ) {
                self.create_file(&path).await?;
            }
            let mut file = VfsBackend::open_write(self, &path).await?;
            file.write_all(content)
                .await
                .map_err(|error| VfsError::Io(error.to_string()))?;
            file.shutdown()
                .await
                .map_err(|error| VfsError::Io(error.to_string()))?;
            Ok(())
        }
    }

    /// Builds a [`SafFixtureWriter`] over a fresh [`MemoryJni`] seeded with
    /// the standard fixture tree (the same names as `memory_fixture`).
    pub fn saf_conformance_backend() -> SafFixtureWriter {
        let backend = SafBackend::new(Arc::new(MemoryJni::new()), SafCaps::all());
        backend
            .register_root(SAF_FAKE_ROOT)
            .expect("register fake SAF root");
        backend
    }

    /// The root path of the fake SAF tree.
    pub fn saf_root() -> VfsPath {
        VfsPath::saf(SAF_FAKE_ROOT)
    }

    /// A [`VfsBackend`] adapter composing create-on-`open_write` over SAF.
    ///
    /// SAF has no open-and-create mode: a document must exist before
    /// `openFileDescriptor(uri, "w")` succeeds, so [`SafBackend::create_file`]
    /// (the documented fixture seam) creates an absent target first and the
    /// call then delegates. Every other operation delegates unchanged —
    /// including `rename`, whose refusal to replace an occupied destination
    /// is a documented SAF divergence handled through
    /// `WriteContractOptions`, not adapted away here.
    #[derive(Clone)]
    pub struct SafConformanceBackend {
        inner: SafBackend,
    }

    impl SafConformanceBackend {
        /// Wraps `inner`.
        pub fn new(inner: SafBackend) -> Self {
            Self { inner }
        }

        /// The wrapped SAF backend.
        pub fn inner(&self) -> &SafBackend {
            &self.inner
        }
    }

    #[async_trait::async_trait]
    impl VfsBackend for SafConformanceBackend {
        fn scheme(&self) -> &'static str {
            VfsBackend::scheme(&self.inner)
        }

        fn capabilities(&self) -> sovera_vfs::BackendCaps {
            VfsBackend::capabilities(&self.inner)
        }

        async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError> {
            self.inner.read_dir(path).await
        }

        async fn metadata(&self, path: &VfsPath) -> Result<Entry, VfsError> {
            self.inner.metadata(path).await
        }

        async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<(), VfsError> {
            VfsBackend::create_dir(&self.inner, path, recursive).await
        }

        async fn remove(&self, path: &VfsPath, mode: RemoveMode) -> Result<(), VfsError> {
            self.inner.remove(path, mode).await
        }

        async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<(), VfsError> {
            self.inner.rename(from, to).await
        }

        async fn copy_file(
            &self,
            from: &VfsPath,
            to: &VfsPath,
            policy: ConflictPolicy,
        ) -> Result<u64, VfsError> {
            self.inner.copy_file(from, to, policy).await
        }

        async fn open_read(
            &self,
            path: &VfsPath,
        ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError> {
            self.inner.open_read(path).await
        }

        async fn open_write(
            &self,
            path: &VfsPath,
        ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError> {
            // Create-on-first-write: SAF cannot open an absent document.
            // A missing parent surfaces here as NotFound from create_file,
            // which is the same error the trait contract expects.
            if matches!(self.inner.metadata(path).await, Err(VfsError::NotFound(_))) {
                self.inner.create_file(path).await?;
            }
            self.inner.open_write(path).await
        }

        fn trash_caps(&self) -> TrashCaps {
            VfsBackend::trash_caps(&self.inner)
        }

        async fn list_trash(&self) -> Result<Vec<TrashEntry>, VfsError> {
            VfsBackend::list_trash(&self.inner).await
        }

        async fn restore_trash(&self, id: &TrashId) -> Result<(), VfsError> {
            VfsBackend::restore_trash(&self.inner, id).await
        }

        async fn discard_trash(&self, ids: &[TrashId]) -> Result<(), VfsError> {
            VfsBackend::discard_trash(&self.inner, ids).await
        }

        async fn empty_trash(&self) -> Result<(), VfsError> {
            VfsBackend::empty_trash(&self.inner).await
        }
    }

    /// One fake SAF document.
    struct Node {
        name: String,
        kind: SafKind,
        size: u64,
        modified: Option<i64>,
        writable: bool,
        deletable: bool,
        content: Vec<u8>,
    }

    /// Fake provider state: documents, directory child lists, counters.
    #[derive(Default)]
    struct State {
        nodes: BTreeMap<String, Node>,
        children: BTreeMap<String, Vec<String>>,
        next_id: u64,
        next_modified: i64,
        /// Staged recycle-bin entries by stage id. This is the fake's
        /// model of SafBridge's on-disk `.sovera-trash` staging dir:
        /// payload bytes plus the origin URI/name sidecar.
        staged: BTreeMap<String, Staged>,
        next_stage: u64,
        /// Documents opened for writing whose temp bytes are not yet synced
        /// back. Tracking them keeps `list` from re-reading every child's
        /// temp file on every listing (the bulk conformance seed lists a
        /// directory that grows to a thousand entries).
        written: std::collections::BTreeSet<String>,
    }

    /// In-memory [`SafJni`] fake: no Android headers, no device, no JNI.
    ///
    /// `open` returns a real descriptor over a per-document temp file. Bytes
    /// written through that descriptor are synced back into the document
    /// (content, size, modified) on the next `list`/`open` of the document,
    /// modelling a provider whose writes become visible once written — the
    /// `sovera-vfs` unit-test fake never syncs, because its tests never list
    /// a document after writing it through `open_write`; the shared
    /// conformance suites do.
    pub struct MemoryJni {
        state: Mutex<State>,
        temp: tempfile::TempDir,
    }

    fn io_error(error: std::io::Error) -> VfsError {
        VfsError::Io(error.to_string())
    }

    /// One staged document in the fake's staging bin (payload bytes
    /// plus the origin sidecar fields restore needs).
    #[derive(Clone)]
    struct Staged {
        name: String,
        origin_uri: String,
        deleted_at: Option<i64>,
        content: Vec<u8>,
    }

    fn json_escape(value: &str) -> String {
        let mut out = String::new();
        for c in value.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                }
                c => out.push(c),
            }
        }
        out
    }

    /// Fake parent derivation: child URIs are `<parent>/doc/<n>`.
    fn fake_parent_uri(uri: &str) -> Option<String> {
        uri.rsplit_once("/doc/")
            .map(|(parent, _)| parent.to_owned())
    }

    fn safe_file_name(uri: &str) -> String {
        uri.chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                    character
                } else {
                    '_'
                }
            })
            .collect()
    }

    impl MemoryJni {
        /// Creates the fake seeded with the standard fixture tree.
        pub fn new() -> Self {
            let jni = Self {
                state: Mutex::new(State::default()),
                temp: tempfile::tempdir().expect("temp directory"),
            };
            // The tree root is a document in its own right, not a child row
            // of itself, with an initially empty child list.
            {
                let mut state = jni.state.lock().expect("state lock");
                state.nodes.insert(
                    SAF_FAKE_ROOT.to_owned(),
                    Node {
                        name: "root".to_owned(),
                        kind: SafKind::Dir,
                        size: 0,
                        modified: Some(FAKE_EPOCH),
                        writable: true,
                        deletable: false,
                        content: Vec::new(),
                    },
                );
                state.children.insert(SAF_FAKE_ROOT.to_owned(), Vec::new());
            }
            jni.insert(
                SAF_FAKE_ROOT,
                "alpha.txt",
                SafKind::File,
                b"alpha",
                true,
                true,
            );
            jni.insert(
                SAF_FAKE_ROOT,
                "beta.rs",
                SafKind::File,
                b"fn main() {}",
                true,
                true,
            );
            jni.insert(
                SAF_FAKE_ROOT,
                ".hidden",
                SafKind::File,
                b"hidden",
                true,
                true,
            );
            let nested = jni.insert(SAF_FAKE_ROOT, "nested", SafKind::Dir, b"", true, true);
            jni.insert(&nested, "gamma.md", SafKind::File, b"# gamma", true, true);
            jni.insert(SAF_FAKE_ROOT, "empty", SafKind::Dir, b"", true, true);
            jni.insert(
                SAF_FAKE_ROOT,
                "café-α.txt",
                SafKind::File,
                b"unicode",
                true,
                true,
            );
            jni
        }

        fn temp_path(&self, uri: &str) -> PathBuf {
            self.temp
                .path()
                .join(format!("{}.bin", safe_file_name(uri)))
        }

        /// Publishes temp-file bytes written through an `open` descriptor
        /// back into the document record, for documents still tracked in
        /// `written`.
        fn sync_node(&self, state: &mut State, uri: &str) {
            if !state.written.remove(uri) {
                return;
            }
            let Ok(bytes) = std::fs::read(self.temp_path(uri)) else {
                return;
            };
            let changed = matches!(
                state.nodes.get(uri),
                Some(node) if node.kind == SafKind::File && node.content != bytes
            );
            if changed {
                state.next_modified += 1;
                let modified = FAKE_EPOCH + state.next_modified;
                if let Some(node) = state.nodes.get_mut(uri) {
                    node.size = bytes.len() as u64;
                    node.content = bytes;
                    node.modified = Some(modified);
                }
            }
        }

        fn insert(
            &self,
            parent: &str,
            name: &str,
            kind: SafKind,
            content: &[u8],
            writable: bool,
            deletable: bool,
        ) -> String {
            let mut state = self.state.lock().expect("state lock");
            state.next_id += 1;
            state.next_modified += 1;
            let modified = FAKE_EPOCH + state.next_modified;
            // Child URIs stay under their parent so the fake models real SAF
            // subtree scoping (authority + document-id prefix).
            let uri = format!("{parent}/doc/{}", state.next_id);
            state.nodes.insert(
                uri.clone(),
                Node {
                    name: name.to_owned(),
                    kind,
                    size: content.len() as u64,
                    modified: Some(modified),
                    writable,
                    deletable,
                    content: content.to_vec(),
                },
            );
            // Only directories are listable: a file's `list` must fail so
            // `read_dir` on a file reports NotFound, as a provider would.
            if kind == SafKind::Dir {
                state.children.entry(uri.clone()).or_default();
            }
            state
                .children
                .entry(parent.to_owned())
                .or_default()
                .push(uri.clone());
            uri
        }
    }

    impl Default for MemoryJni {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SafJni for MemoryJni {
        fn open(&self, uri: &str, mode: SafMode) -> Result<i32, VfsError> {
            let content = {
                let mut state = self.state.lock().expect("state lock");
                let node = state
                    .nodes
                    .get(uri)
                    .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?;
                match node.kind {
                    SafKind::Virtual => {
                        return Err(VfsError::Unsupported(format!(
                            "{uri}: virtual documents cannot be opened"
                        )));
                    }
                    SafKind::Dir => {
                        return Err(VfsError::Io(format!("{uri}: is a directory")));
                    }
                    SafKind::File => {}
                }
                if mode == SafMode::Write && !node.writable {
                    return Err(VfsError::PermissionDenied(format!(
                        "{uri}: FLAG_SUPPORTS_WRITE is absent"
                    )));
                }
                if mode == SafMode::Write {
                    state.written.insert(uri.to_owned());
                }
                if mode == SafMode::Read {
                    self.sync_node(&mut state, uri);
                    state
                        .nodes
                        .get(uri)
                        .map(|node| node.content.clone())
                        .unwrap_or_default()
                } else {
                    Vec::new()
                }
            };
            let path = self.temp_path(uri);
            let file = match mode {
                SafMode::Read => {
                    std::fs::write(&path, &content).map_err(io_error)?;
                    std::fs::OpenOptions::new().read(true).open(&path)
                }
                SafMode::Write => std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&path),
            }
            .map_err(io_error)?;
            Ok(file.into_raw_fd())
        }

        fn list(&self, uri: &str) -> Result<Vec<SafChild>, VfsError> {
            let mut state = self.state.lock().expect("state lock");
            let children = state
                .children
                .get(uri)
                .cloned()
                .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?;
            for child_uri in &children {
                self.sync_node(&mut state, child_uri);
            }
            let mut result = Vec::with_capacity(children.len());
            for child_uri in &children {
                let node = state
                    .nodes
                    .get(child_uri)
                    .ok_or_else(|| VfsError::Io(format!("{child_uri}: dangling SAF child")))?;
                result.push(SafChild {
                    name: node.name.clone(),
                    uri: child_uri.clone(),
                    kind: node.kind,
                    size: node.size,
                    modified: node.modified,
                    writable: node.writable,
                    deletable: node.deletable,
                });
            }
            Ok(result)
        }

        fn persist(&self, _uri: &str) -> Result<(), VfsError> {
            Ok(())
        }

        fn delete(&self, uri: &str) -> Result<(), VfsError> {
            let mut state = self.state.lock().expect("state lock");
            let deletable = state
                .nodes
                .get(uri)
                .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?
                .deletable;
            if !deletable {
                return Err(VfsError::Unsupported(format!(
                    "{uri}: FLAG_SUPPORTS_DELETE is absent"
                )));
            }
            let mut victims = vec![uri.to_owned()];
            let mut index = 0;
            while index < victims.len() {
                if let Some(children) = state.children.get(&victims[index]) {
                    victims.extend(children.iter().cloned());
                }
                index += 1;
            }
            for victim in &victims {
                state.nodes.remove(victim);
                state.children.remove(victim);
                state.written.remove(victim);
            }
            for siblings in state.children.values_mut() {
                siblings.retain(|sibling| !victims.contains(sibling));
            }
            Ok(())
        }

        fn create(&self, parent: &str, name: &str, kind: SafKind) -> Result<String, VfsError> {
            {
                let state = self.state.lock().expect("state lock");
                let node = state
                    .nodes
                    .get(parent)
                    .ok_or_else(|| VfsError::NotFound(parent.to_owned()))?;
                if node.kind != SafKind::Dir || !node.writable {
                    return Err(VfsError::PermissionDenied(format!(
                        "{parent}: directory is not writable"
                    )));
                }
            }
            Ok(self.insert(parent, name, kind, b"", true, true))
        }

        fn rename(&self, uri: &str, name: &str) -> Result<String, VfsError> {
            let mut state = self.state.lock().expect("state lock");
            let node = state
                .nodes
                .get_mut(uri)
                .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?;
            if !node.writable {
                return Err(VfsError::PermissionDenied(format!(
                    "{uri}: FLAG_SUPPORTS_WRITE is absent"
                )));
            }
            node.name = name.to_owned();
            Ok(uri.to_owned())
        }

        fn copy(&self, source: &str, target_parent: &str, name: &str) -> Result<String, VfsError> {
            let content = {
                let mut state = self.state.lock().expect("state lock");
                self.sync_node(&mut state, source);
                let node = state
                    .nodes
                    .get(source)
                    .ok_or_else(|| VfsError::NotFound(source.to_owned()))?;
                node.content.clone()
            };
            Ok(self.insert(target_parent, name, SafKind::File, &content, true, true))
        }

        fn staging_available(&self) -> bool {
            true
        }

        fn stage_for_trash(&self, uri: &str) -> Result<String, VfsError> {
            let mut state = self.state.lock().expect("state lock");
            self.sync_node(&mut state, uri);
            let node = state
                .nodes
                .get(uri)
                .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?;
            if node.kind != SafKind::File {
                return Err(VfsError::Unsupported(format!(
                    "{uri}: only regular files can be staged"
                )));
            }
            let staged = Staged {
                name: node.name.clone(),
                origin_uri: uri.to_owned(),
                deleted_at: node.modified,
                content: node.content.clone(),
            };
            state.next_stage += 1;
            let stage_id = format!("stage-{}", state.next_stage);
            state.staged.insert(stage_id.clone(), staged);
            Ok(stage_id)
        }

        fn list_staging(&self) -> Result<String, VfsError> {
            let state = self.state.lock().expect("state lock");
            let parts: Vec<String> = state
                .staged
                .iter()
                .map(|(stage_id, entry)| {
                    let deleted_at = entry
                        .deleted_at
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "null".to_owned());
                    format!(
                        "{{\"stageId\":\"{}\",\"name\":\"{}\",\"originUri\":\"{}\",\"deletedAt\":{},\"size\":{}}}",
                        json_escape(stage_id),
                        json_escape(&entry.name),
                        json_escape(&entry.origin_uri),
                        deleted_at,
                        entry.content.len(),
                    )
                })
                .collect();
            Ok(format!("[{}]", parts.join(",")))
        }

        fn restore_staging(&self, stage_id: &str) -> Result<(), VfsError> {
            let staged = {
                let state = self.state.lock().expect("state lock");
                state
                    .staged
                    .get(stage_id)
                    .cloned()
                    .ok_or_else(|| VfsError::NotFound(stage_id.to_owned()))?
            };
            let parent = fake_parent_uri(&staged.origin_uri).ok_or_else(|| {
                VfsError::Io(format!("{stage_id}: cannot derive the origin parent"))
            })?;
            {
                let state = self.state.lock().expect("state lock");
                if let Some(children) = state.children.get(&parent) {
                    for child_uri in children {
                        if let Some(node) = state.nodes.get(child_uri)
                            && node.name == staged.name
                        {
                            return Err(VfsError::Io(format!(
                                "{stage_id}: name collision in the origin parent"
                            )));
                        }
                    }
                }
            }
            self.insert(
                &parent,
                &staged.name,
                SafKind::File,
                &staged.content,
                true,
                true,
            );
            self.state
                .lock()
                .expect("state lock")
                .staged
                .remove(stage_id);
            Ok(())
        }

        fn discard_staging(&self, stage_id: &str) -> Result<(), VfsError> {
            self.state
                .lock()
                .expect("state lock")
                .staged
                .remove(stage_id);
            Ok(())
        }

        fn empty_staging(&self) -> Result<(), VfsError> {
            self.state.lock().expect("state lock").staged.clear();
            Ok(())
        }
    }
}

#[cfg(all(feature = "saf", unix))]
pub use saf_fixture::{
    MemoryJni, SAF_FAKE_ROOT, SafConformanceBackend, SafFixtureWriter, saf_conformance_backend,
    saf_root,
};

use std::fs;
use std::io;

/// Creates a small, deterministic directory tree for tests.
///
/// The tree contains:
///
/// - `alpha.txt` — `alpha`
/// - `beta.rs` — `fn main() {}`
/// - `nested/gamma.md` — `# gamma`
/// - `.hidden` — `hidden`
///
/// The caller owns the returned [`tempfile::TempDir`] and keeps it alive for as
/// long as the fixture is needed.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when the temporary directory or any of
/// its files cannot be created.
pub fn sample_tree() -> io::Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;

    fs::write(root.path().join("alpha.txt"), "alpha")?;
    fs::write(root.path().join("beta.rs"), "fn main() {}")?;

    let nested = root.path().join("nested");
    fs::create_dir(&nested)?;
    fs::write(nested.join("gamma.md"), "# gamma")?;

    fs::write(root.path().join(".hidden"), "hidden")?;

    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::sample_tree;
    use std::collections::BTreeSet;

    #[test]
    fn sample_tree_contains_the_expected_entries() {
        let tree = sample_tree().expect("build sample tree");
        let root = tree.path();

        let names: BTreeSet<String> = std::fs::read_dir(root)
            .expect("read fixture root")
            .map(|entry| {
                entry
                    .expect("read fixture entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();

        for expected in ["alpha.txt", "beta.rs", "nested", ".hidden"] {
            assert!(names.contains(expected), "missing {expected} in {names:?}");
        }

        assert_eq!(
            std::fs::read_to_string(root.join("alpha.txt")).expect("read alpha"),
            "alpha"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("nested").join("gamma.md")).expect("read gamma"),
            "# gamma"
        );
    }
}
