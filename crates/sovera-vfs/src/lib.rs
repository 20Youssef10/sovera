// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![forbid(unsafe_code)]
//! Universal virtual filesystem primitives for SOVERA.
//!
//! The crate defines the contract every storage provider implements
//! ([`VfsBackend`]), the path type faces pass around ([`VfsPath`]) and the
//! entry model shared by the core and its faces ([`Entry`]).
//!
//! Only the local filesystem backend ships in this crate today
//! ([`LocalBackend`]). Remote, archive and cloud backends are additive: they
//! implement the same trait and declare their capabilities so callers can
//! degrade gracefully.

mod entry;
mod error;
mod local;
mod path;

pub use entry::{BackendCaps, Entry, EntryKind, WatchLevel};
pub use error::VfsError;
pub use local::LocalBackend;
pub use path::VfsPath;

use async_trait::async_trait;

/// A storage backend addressable through [`VfsPath`].
///
/// Implementations must be cheap to share (`Send + Sync`) because panes,
/// watchers and transfer tasks call them concurrently.
#[async_trait]
pub trait VfsBackend: Send + Sync {
    /// Stable URI scheme handled by this backend, for example `"local"`.
    fn scheme(&self) -> &'static str;

    /// Capabilities this backend supports.
    fn capabilities(&self) -> BackendCaps;

    /// Lists the direct children of `path`.
    ///
    /// Ordering is unspecified; callers sort when they need a stable order.
    /// The returned entries borrow nothing from the backend, so callers may
    /// hold them across awaits.
    async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError>;
}
