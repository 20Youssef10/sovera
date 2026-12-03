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
//! bounded bulk-transfer manager ([`transfer`]).

#![forbid(unsafe_code)]

pub mod config;
pub mod grants;
pub mod ops;
pub mod store;
pub mod transfer;

use sovera_vfs::{LocalBackend, VfsBackend};
use thiserror::Error;

pub use config::{BehaviourConfig, Config, ConfigError, UiConfig};
pub use grants::{Capability, Grant, GrantError, GrantStore, scope_matches};
pub use ops::{Op, OpJournal, OperationPlan, OpsEngine, UndoLog};
pub use sovera_vfs::{ConflictPolicy, Entry, EntryKind, RemoveMode, VfsError, VfsPath};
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
pub struct Session {
    root: VfsPath,
    backend: LocalBackend,
}

impl Session {
    /// Opens a session rooted at `root`.
    ///
    /// Construction performs no I/O: the root is stored and only resolved on
    /// the first listing, so an unreachable root surfaces as an error from
    /// [`Session::list`] rather than from opening the session.
    pub fn open(root: VfsPath) -> Self {
        Self {
            root,
            backend: LocalBackend::new(),
        }
    }

    /// Returns the root path this session was opened on.
    pub fn root(&self) -> &VfsPath {
        &self.root
    }

    /// Lists the direct children of the session root.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Vfs`] when the backend cannot read the directory,
    /// for example a missing root, a permission denial or an unsupported
    /// scheme.
    pub async fn list(&self) -> Result<Vec<Entry>, CoreError> {
        Ok(self.backend.read_dir(&self.root).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::{Session, VfsPath, version};

    #[tokio::test]
    async fn lists_files_in_a_temporary_directory() {
        let dir = tempfile::tempdir().expect("create temp dir");
        std::fs::write(dir.path().join("alpha.txt"), b"alpha").expect("write alpha");
        std::fs::write(dir.path().join("beta.rs"), b"fn main() {}").expect("write beta");

        let session = Session::open(VfsPath::local(dir.path()));
        let entries = session.list().await.expect("list session root");

        let count = entries.len();
        assert!(count >= 2, "expected at least two entries, got {count}");
    }

    #[test]
    fn version_is_reported() {
        assert!(!version().is_empty());
    }
}
