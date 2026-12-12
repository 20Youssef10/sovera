// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Core domain facade for SOVERA.
//!
//! `sovera-core` is the Layer-1 facade every face (GUI, TUI, CLI) calls. It
//! owns the session model and delegates all storage access to the universal
//! VFS layer, so faces never link a backend directly.
//!
//! The crate re-exports the handful of VFS types that make up the facade
//! surface, keeping downstream crates on a single import path:
//! [`Entry`], [`EntryKind`], [`VfsError`] and [`VfsPath`].
//!
//! It also owns the M0 configuration and state layer: TOML user settings
//! ([`config`]), the SQLite metadata/bookmark/audit store ([`store`]) and the
//! Layer-2 capability grant store ([`grants`]). The main types of each module
//! are re-exported here; free functions such as [`config::load_or_default`]
//! remain under their module for clarity.
//!
//! M1 adds the operations engine ([`ops`]) with its undo journal and the
//! bounded bulk-transfer manager ([`transfer`]). The Explorer recycle
//! slice adds the policy-only [`recycle`] module (`resolve_remove_mode`),
//! wired into ops removal planning. M5 adds budgeted
//! operation hooks ([`hooks`], registered via `OpsEngine::set_hooks` /
//! `TransferManager::set_hooks`, empty by default) and the
//! scheme/archive [`MountTable`] ([`mount`]) behind
//! [`Session::with_mounts`]. The Explorer slice adds the
//! storage-roots catalogue ([`roots`]): the named places faces offer,
//! with stable ids and honest availability states, the Android
//! volumes-snapshot merge and the [`RootRoute`] router that decides
//! how each entry opens. The Explorer library slice adds the
//! desktop [`library`] service: a bounded, cancellable filesystem
//! walk over those roots behind the object-safe
//! [`LibraryProvider`] trait the Android MediaStore provider
//! follows against.
//!
//! # Backend injection and the M4 SAF limit
//!
//! [`Session`] holds its backend as an `Arc<dyn VfsBackend>`. [`Session::open`]
//! keeps its original signature and behaviour and always builds a
//! [`LocalBackend`]; Android storage-access-framework (SAF) roots use
//! [`Session::with_backend`] to inject a different backend.
//!
//! [`Session::list`] is backend-agnostic. [`ops::OpsEngine`] and
//! [`transfer::TransferManager`] default to the local backend with
//! the historical up-front rejection of non-local paths, but both can
//! be constructed over an injected backend or a [`MountTable`]
//! (`with_backend` / `with_mounts`) so mounted (archive/SAF/memory)
//! backends execute operations without faces naming concrete backend
//! types. Cross-backend operands still fail per operation rather than
//! being silently reinterpreted as local filenames.

#![forbid(unsafe_code)]

pub mod config;
pub mod grants;
pub mod hooks;
pub mod library;
pub mod mount;
pub mod ops;
pub mod recycle;
pub mod roots;
pub mod store;
pub mod transfer;

use std::sync::Arc;

use sovera_vfs::{LocalBackend, VfsBackend};
use thiserror::Error;

pub use config::{BehaviourConfig, Config, ConfigError, UiConfig};
pub use grants::{
    Capability, Grant, GrantError, GrantStore, canonicalise_path_lexically, scope_matches,
};
pub use hooks::{HOOK_BUDGET, HookDecision, NoopHooks, OpContext, OpHook};
pub use library::{
    DEFAULT_LIBRARY_PAGE_LIMIT, DesktopLibraryProvider, LibraryCollection, LibraryItem,
    LibraryPage, LibraryProvider, MAX_SCAN_DEPTH, MAX_SCAN_ENTRIES,
};
pub use mount::MountTable;
pub use ops::{Op, OpJournal, OperationPlan, OpsEngine, UndoLog};
pub use recycle::resolve_remove_mode;
pub use roots::{
    ANDROID_PRIMARY_VOLUME_UUID, NetworkLocation, RootAvailability, RootEntry, RootId, RootRoute,
    android_volume_entries, annotate_bookmarks, discover_roots, merge_android_volumes,
    merge_network_locations, network_location_entries, route_for_entry,
};
pub use sovera_vfs::{
    BackendRegistry, ConflictPolicy, Entry, EntryKind, RemoveMode, TrashCaps, TrashEntry, TrashId,
    VfsError, VfsPath,
};
pub use store::{Bookmark, GENESIS_PREV_HASH, Store, StoreError};
pub use transfer::{TransferManager, TransferProgress, TransferReport};

/// Errors surfaced by the core facade.
#[derive(Debug, Error)]
pub enum CoreError {
    /// A failure raised by the virtual file system layer.
    #[error(transparent)]
    Vfs(#[from] VfsError),
    /// A planned operation or its undo could not be applied.
    #[error("operation failed: {0}")]
    Operation(String),
    /// A transfer was cancelled before it completed.
    #[error("cancelled")]
    Cancelled,
}

/// Returns the crate version recorded by Cargo at build time.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// An open browsing session rooted at a single [`VfsPath`].
///
/// A session owns its root path and the backend used to read it. Later
/// milestones add panes, tabs and the operations engine on top of this
/// structure; today it is the minimal handle the faces need to list a folder.
///
/// [`Session::open`] keeps the local backend. Android SAF roots are opened with
/// [`Session::with_backend`]; see the [module docs](self#backend-injection-and-the-m4-saf-limit)
/// for the M4 limitation on operations and transfers.
pub struct Session {
    root: VfsPath,
    backend: Arc<dyn VfsBackend>,
    mounts: Option<MountTable>,
}

impl Session {
    /// Opens a session rooted at `root` on the local filesystem.
    ///
    /// This signature and behaviour are unchanged: construction performs no
    /// I/O, the root is stored and only resolved on the first listing, so an
    /// unreachable root surfaces as an error from [`Session::list`] rather than
    /// from opening the session. The session is backed by
    /// `Arc::new(LocalBackend::new())`.
    pub fn open(root: VfsPath) -> Self {
        Self::with_backend(root, Arc::new(LocalBackend::new()))
    }

    /// Opens a session rooted at `root` using an explicitly injected backend.
    ///
    /// Used for SAF roots, whose paths address a content provider rather than
    /// the local filesystem. The backend is shared so panes and watchers can
    /// hold the same session handle. No I/O happens here: errors surface from
    /// [`Session::list`].
    pub fn with_backend(root: VfsPath, backend: Arc<dyn VfsBackend>) -> Self {
        Self {
            root,
            backend,
            mounts: None,
        }
    }

    /// Opens a session rooted at `root`, resolving the backend through a
    /// [`MountTable`] (scheme registry plus per-archive mounts) instead of
    /// a single injected backend.
    ///
    /// The stored fallback backend is whatever the table resolves `root`
    /// to (or a local backend when it resolves to nothing, so construction
    /// stays infallible); [`Session::list`] re-resolves through the table
    /// on every call. No I/O happens here.
    pub fn with_mounts(root: VfsPath, mounts: MountTable) -> Self {
        let backend = mounts
            .backend_for(&root)
            .unwrap_or_else(|_| Arc::new(LocalBackend::new()) as Arc<dyn VfsBackend>);
        Self {
            root,
            backend,
            mounts: Some(mounts),
        }
    }

    /// Returns the mount table this session resolves through, when opened
    /// with [`Session::with_mounts`].
    pub fn mounts(&self) -> Option<&MountTable> {
        self.mounts.as_ref()
    }

    /// Returns the root path this session was opened on.
    pub fn root(&self) -> &VfsPath {
        &self.root
    }

    /// Lists the direct children of the session root through the injected
    /// backend (the local backend for [`Session::open`]), or through the
    /// mount table's backend for the root when opened with
    /// [`Session::with_mounts`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Vfs`] when the backend cannot read the directory,
    /// for example a missing root, a permission denial or an unsupported
    /// scheme.
    pub async fn list(&self) -> Result<Vec<Entry>, CoreError> {
        let backend = match &self.mounts {
            Some(mounts) => mounts.backend_for(&self.root)?,
            None => Arc::clone(&self.backend),
        };
        Ok(backend.read_dir(&self.root).await?)
    }
}

/// Returns `true` when `path` addresses a backend other than the local one.
///
/// `VfsPath::scheme()` identifies SAF roots exactly. The `://` fallback keeps
/// parity with `LocalBackend`, which rejects URI-shaped local paths instead of
/// treating them as filenames. The engines use this to fail before applying
/// any local action to a SAF root.
pub(crate) fn is_non_local_path(path: &VfsPath) -> bool {
    path.scheme() != "local" || path.as_str().contains("://")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use sovera_vfs::{
        BackendCaps, ConflictPolicy, Entry, EntryKind, RemoveMode, VfsBackend, VfsError, WatchLevel,
    };
    use tokio::io::{AsyncRead, AsyncWrite};

    use super::{Session, VfsPath, version};

    /// A read-only backend that records every `read_dir` call.
    struct FakeBackend {
        entries: Vec<Entry>,
        read_dir_calls: Arc<AtomicUsize>,
        expected_root: &'static str,
    }

    #[async_trait]
    impl VfsBackend for FakeBackend {
        fn scheme(&self) -> &'static str {
            "fake"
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
            assert_eq!(
                path.as_str(),
                self.expected_root,
                "session root was not passed through"
            );
            self.read_dir_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.entries.clone())
        }

        async fn metadata(&self, _path: &VfsPath) -> Result<Entry, VfsError> {
            Err(VfsError::Unsupported(
                "fake backend is listing-only".to_owned(),
            ))
        }

        async fn create_dir(&self, _path: &VfsPath, _recursive: bool) -> Result<(), VfsError> {
            Err(VfsError::Unsupported(
                "fake backend is listing-only".to_owned(),
            ))
        }

        async fn remove(&self, _path: &VfsPath, _mode: RemoveMode) -> Result<(), VfsError> {
            Err(VfsError::Unsupported(
                "fake backend is listing-only".to_owned(),
            ))
        }

        async fn rename(&self, _from: &VfsPath, _to: &VfsPath) -> Result<(), VfsError> {
            Err(VfsError::Unsupported(
                "fake backend is listing-only".to_owned(),
            ))
        }

        async fn copy_file(
            &self,
            _from: &VfsPath,
            _to: &VfsPath,
            _policy: ConflictPolicy,
        ) -> Result<u64, VfsError> {
            Err(VfsError::Unsupported(
                "fake backend is listing-only".to_owned(),
            ))
        }

        async fn open_read(
            &self,
            _path: &VfsPath,
        ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError> {
            Err(VfsError::Unsupported(
                "fake backend is listing-only".to_owned(),
            ))
        }

        async fn open_write(
            &self,
            _path: &VfsPath,
        ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError> {
            Err(VfsError::Unsupported(
                "fake backend is listing-only".to_owned(),
            ))
        }
    }

    #[tokio::test]
    async fn default_session_lists_real_local_files() {
        let dir = tempfile::tempdir().expect("create temp dir");
        std::fs::write(dir.path().join("alpha.txt"), b"alpha").expect("write alpha");
        std::fs::write(dir.path().join("beta.rs"), b"fn main() {}").expect("write beta");

        // Same constructor the CLI/TUI/GUI use, with its unchanged signature.
        let session = Session::open(VfsPath::local(dir.path()));
        let entries = session.list().await.expect("list session root");

        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert!(
            names.contains(&"alpha.txt"),
            "missing alpha.txt in {names:?}"
        );
        assert!(names.contains(&"beta.rs"), "missing beta.rs in {names:?}");
    }

    #[tokio::test]
    async fn with_backend_uses_the_injected_backend_for_read_dir() {
        let calls = Arc::new(AtomicUsize::new(0));
        let backend = Arc::new(FakeBackend {
            entries: vec![Entry {
                name: "from-fake.txt".to_owned(),
                kind: EntryKind::File,
                size: 7,
                modified: None,
                read_only: false,
                hidden: false,
                extension: Some("txt".to_owned()),
            }],
            read_dir_calls: Arc::clone(&calls),
            expected_root: "fake-root",
        });

        let session: Session = Session::with_backend(VfsPath::local("fake-root"), backend);
        let entries = session.list().await.expect("list through fake backend");

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "from-fake.txt");
        assert_eq!(entries[0].size, 7);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "fake read_dir was not called once"
        );
    }

    #[test]
    fn version_is_reported() {
        assert!(!version().is_empty());
    }
}
