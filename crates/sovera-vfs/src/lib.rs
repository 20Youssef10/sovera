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
use tokio::io::{AsyncRead, AsyncWrite};

/// How [`VfsBackend::remove`] disposes of an entry.
///
/// Backends without a recycle bin may degrade `Trash` to a permanent removal;
/// they must document that choice rather than silently ignoring the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveMode {
    /// Move the entry to the platform recycle bin where one exists.
    Trash,
    /// Delete the entry immediately, without recovery through a recycle bin.
    Permanent,
}

/// What [`VfsBackend::copy_file`] does when the destination already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    /// Leave the destination untouched and copy zero bytes.
    Skip,
    /// Replace the destination with the source and return the bytes copied.
    Overwrite,
    /// Leave the destination untouched and copy to an automatically numbered
    /// sibling instead.
    ///
    /// The first sibling is `file (2).ext`, then `file (3).ext`, and so on.
    /// Names without an extension gain the suffix before the end of the name
    /// (`readme (2)`). A backend returns an error when no free name is found.
    Rename,
    /// Copy only when the source and destination differ in size or in
    /// modification time; otherwise copy zero bytes.
    ///
    /// This is a cheap change detector, not a byte-for-byte comparison: two
    /// files with equal `size` and equal `modified` values are treated as
    /// identical even if their contents differ. When a backend reports no
    /// modification time it records `None` for both sides, so the size alone
    /// decides whether a `Compare` copy happens.
    Compare,
}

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

    /// Returns the metadata of `path` without following symbolic links.
    ///
    /// A missing path is reported as [`VfsError::NotFound`].
    async fn metadata(&self, path: &VfsPath) -> Result<Entry, VfsError>;

    /// Creates a directory at `path`.
    ///
    /// With `recursive` set, missing parents are created too and an existing
    /// directory is accepted. Without it, the parent must already exist.
    async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<(), VfsError>;

    /// Removes the entry at `path` according to `mode`.
    ///
    /// Directory removals are recursive: the entry and all of its descendants
    /// are disposed of together.
    async fn remove(&self, path: &VfsPath, mode: RemoveMode) -> Result<(), VfsError>;

    /// Renames `from` to `to` within the same backend.
    ///
    /// An existing destination is replaced by the source. Renaming into a
    /// descendant of `from` is an error.
    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<(), VfsError>;

    /// Copies the file at `from` to `to`, returning the number of bytes
    /// written.
    ///
    /// `policy` decides what happens when `to` already exists:
    /// [`ConflictPolicy::Skip`] copies zero bytes,
    /// [`ConflictPolicy::Overwrite`] replaces it,
    /// [`ConflictPolicy::Rename`] picks a numbered sibling, and
    /// [`ConflictPolicy::Compare`] copies only when `size` or `modified`
    /// differs. A missing destination is copied to under every policy.
    /// Copying a non-file source is an error.
    async fn copy_file(
        &self,
        from: &VfsPath,
        to: &VfsPath,
        policy: ConflictPolicy,
    ) -> Result<u64, VfsError>;

    /// Opens the file at `path` for reading.
    ///
    /// The returned stream is owned so callers may hold it across awaits.
    async fn open_read(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError>;

    /// Opens the file at `path` for writing, truncating any existing content.
    ///
    /// Missing parents are not created; call [`Self::create_dir`] first.
    async fn open_write(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError>;
}
