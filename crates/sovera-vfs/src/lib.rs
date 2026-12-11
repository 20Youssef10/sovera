// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![deny(unsafe_code)]
//! Universal virtual filesystem primitives for SOVERA.
//!
//! The crate defines the contract every storage provider implements
//! ([`VfsBackend`]), the path type faces pass around ([`VfsPath`]) and the
//! entry model shared by the core and its faces ([`Entry`]).
//!
//! [`LocalBackend`] ships unconditionally. The optional `saf` feature adds the
//! Android Storage Access Framework backend (`SafBackend`); it is **off by
//! default** so portable CI stays free of Android/Java headers. Enable it only
//! for the Android contract and build jobs. SAF is Unix/Android-only: the
//! module and its re-exports are absent on Windows even if the feature is
//! unified there through a dependency.
//!
//! # Android SAF bridge contract (ADR-0016 §D4)
//!
//! Java owns framework objects; Rust owns state. The Java class
//! `com.exapps.sovera.SafBridge` is reached through a thin JNI adapter in
//! `sovera-gui-native` that implements the `SafJni` trait. The adapter
//! must expose these exact JNI calls (all string arguments are opaque
//! `content://` URIs, never filesystem paths):
//!
//! | Rust call | Java method | Bridge operation |
//! |---|---|---|
//! | `SafJni::open` | `static int open(String uri, String mode)` | `ContentResolver.openFileDescriptor(uri, "r"\|"w").detachFd()`; return the `jint` fd, throw on failure |
//! | `SafJni::list` | `static String[] list(String uri)` | `DocumentsContract` child cursor, flattened as `["ok", name, uri, kind, size, modified, writable, deletable, ...]` |
//! | `SafJni::persist` | `static void persist(String uri)` | `takePersistableUriPermission(uri, READ\|WRITE)` |
//! | `SafJni::delete` | `static void delete(String uri)` | `DocumentsContract.deleteDocument(resolver, uri)` |
//! | `SafJni::create` | `static String create(String parent, String name, String kind)` | `DocumentsContract.createDocument(...)` with `kind` = `"file"` or `"dir"` |
//! | `SafJni::rename` | `static String rename(String uri, String name)` | `DocumentsContract.renameDocument(resolver, uri, name)` |
//! | `SafJni::copy` | `static String copy(String source, String parent, String name)` | create target document and stream bytes from source to target; return its URI |
//!
//! Errors use the envelope `["err", CODE, message]` with `CODE` one of
//! `NOT_FOUND`, `PERMISSION_DENIED`, `UNSUPPORTED`, `IO`, mapped to the matching
//! [`VfsError`] variant by the adapter. The picker entry points
//! (`ACTION_OPEN_DOCUMENT`, `ACTION_OPEN_DOCUMENT_TREE`,
//! `ACTION_CREATE_DOCUMENT`) live on the Activity side and deliver the chosen
//! URI to Rust. The JNI glue must convert it with `VfsPath::try_saf(uri)`, then
//! call `SafBackend::register_root(uri)` before `persist_grant(uri)`: roots are
//! never inferred from user-supplied paths, and every later operation is
//! scoped to a registered root subtree.
//!
//! # Unsafe policy
//!
//! The crate root uses `deny(unsafe_code)` rather than `forbid` because
//! ADR-0016 §D5 sanctions exactly one site here: `owned_fd_from_jint`, the
//! sole owner of a detached file descriptor. Do not add another unsafe block.
//!
//! # Backend injection
//!
//! [`BackendRegistry`] is the in-crate seam for mounting schemes. `Session`
//! still hard-codes `LocalBackend` in `sovera-core`; wiring the registry (and
//! `Session::with_backend(root, Arc<dyn VfsBackend>)`) is a separate, later
//! change owned by core/gui.
//!
//! # Recycle bin
//!
//! [`VfsBackend`] gains five trash methods with default `Unsupported`
//! implementations ([`TrashCaps`], [`TrashEntry`], [`TrashId`]), so backends
//! without a bin keep compiling unchanged and degrade honestly.
//! `LocalBackend` implements them through the `trash` crate's `os_limited`
//! surface where that exists (Windows and freedesktop Unix); elsewhere they
//! stay `Unsupported` even though `remove(Trash)` may still recycle.

mod entry;
mod error;
mod local;
mod path;
mod trash;

// SAF is Unix/Android-only: `std::os::fd` and `fcntl` do not exist on Windows.
// The module and its re-exports are simply absent there; no compile_error, so
// a feature unified onto a Windows core leg still compiles cleanly.
#[cfg(all(feature = "saf", unix))]
pub mod saf;

pub use entry::{BackendCaps, Entry, EntryKind, WatchLevel};
pub use error::VfsError;
pub use local::LocalBackend;
pub use path::VfsPath;
pub use trash::{TrashCaps, TrashEntry, TrashId};

#[cfg(all(feature = "saf", unix))]
pub use saf::{
    SafBackend, SafCaps, SafChild, SafJni, SafKind, SafMeta, SafMode, owned_fd_from_jint,
};

use std::collections::BTreeMap;
use std::sync::Arc;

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

    /// Recycle-bin capabilities of this backend.
    ///
    /// The default reports no support, matching the default trash methods
    /// below. Deliberately separate from [`BackendCaps`]: that struct is
    /// built by literal in every backend, so new fields there would break
    /// all of them for no benefit.
    fn trash_caps(&self) -> TrashCaps {
        TrashCaps::unsupported()
    }

    /// Lists the items currently in this backend's recycle bin.
    ///
    /// The default reports [`VfsError::Unsupported`]. Ordering is
    /// unspecified; callers sort when they need a stable order.
    async fn list_trash(&self) -> Result<Vec<TrashEntry>, VfsError> {
        Err(VfsError::Unsupported(format!(
            "backend '{}' has no recycle bin",
            self.scheme()
        )))
    }

    /// Restores the trashed item identified by `id` to its original path.
    ///
    /// The default reports [`VfsError::Unsupported`]. An unknown `id` is
    /// [`VfsError::NotFound`] in implementations that support restore.
    async fn restore_trash(&self, _id: &TrashId) -> Result<(), VfsError> {
        Err(VfsError::Unsupported(format!(
            "backend '{}' has no recycle bin",
            self.scheme()
        )))
    }

    /// Permanently purges the trashed items identified by `ids`.
    ///
    /// The default reports [`VfsError::Unsupported`]. An empty `ids` slice
    /// is a no-op in implementations that support discard.
    async fn discard_trash(&self, _ids: &[TrashId]) -> Result<(), VfsError> {
        Err(VfsError::Unsupported(format!(
            "backend '{}' has no recycle bin",
            self.scheme()
        )))
    }

    /// Permanently purges every item in this backend's recycle bin.
    ///
    /// The default reports [`VfsError::Unsupported`] and is deliberately
    /// *not* built on `list_trash` + `discard_trash`: defaulting a
    /// destructive "purge everything" onto a backend that only overrode
    /// listing would be a footgun. Backends that implement discard may
    /// implement this as list-then-discard themselves.
    async fn empty_trash(&self) -> Result<(), VfsError> {
        Err(VfsError::Unsupported(format!(
            "backend '{}' has no recycle bin",
            self.scheme()
        )))
    }
}

/// A scheme-keyed set of backends.
///
/// This is the injection seam callers need to stop hard-coding
/// [`LocalBackend`]: register a backend for each mounted scheme, then resolve
/// a [`VfsPath`] to the backend that owns it. `sovera-core` must adopt this
/// (via `Session::with_backend`) before SAF roots reach the session; nothing
/// outside this crate is changed by the SAF workstream.
#[derive(Clone, Default)]
pub struct BackendRegistry {
    backends: BTreeMap<String, Arc<dyn VfsBackend>>,
}

impl BackendRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `backend` under its reported [`VfsBackend::scheme`].
    ///
    /// Returns [`VfsError::Io`] if the scheme is already registered.
    pub fn register(&mut self, backend: Arc<dyn VfsBackend>) -> Result<(), VfsError> {
        let scheme = backend.scheme().to_owned();
        if self.backends.contains_key(&scheme) {
            return Err(VfsError::Io(format!(
                "backend for scheme '{scheme}' is already registered"
            )));
        }
        self.backends.insert(scheme, backend);
        Ok(())
    }

    /// Returns the backend registered for `scheme`, if any.
    pub fn get(&self, scheme: &str) -> Option<Arc<dyn VfsBackend>> {
        self.backends.get(scheme).cloned()
    }

    /// Resolves the backend that owns `path`.
    ///
    /// Reports [`VfsError::Unsupported`] when no backend is mounted for the
    /// path's scheme.
    pub fn for_path(&self, path: &VfsPath) -> Result<Arc<dyn VfsBackend>, VfsError> {
        self.get(path.scheme()).ok_or_else(|| {
            VfsError::Unsupported(format!(
                "no backend is mounted for scheme '{}' ({path})",
                path.scheme()
            ))
        })
    }

    /// Iterates over registered scheme names.
    pub fn schemes(&self) -> impl Iterator<Item = &str> {
        self.backends.keys().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::{BackendRegistry, LocalBackend, VfsError, VfsPath};
    use std::sync::Arc;

    #[test]
    fn registry_resolves_local_paths() {
        let mut registry = BackendRegistry::new();
        registry
            .register(Arc::new(LocalBackend::new()))
            .expect("register local");
        assert_eq!(registry.schemes().collect::<Vec<_>>(), vec!["local"]);
        assert_eq!(registry.get("local").expect("local").scheme(), "local");
        let path = VfsPath::parse("/tmp/example").expect("path");
        assert_eq!(registry.for_path(&path).expect("backend").scheme(), "local");
        assert!(registry.register(Arc::new(LocalBackend::new())).is_err());
        assert!(matches!(
            registry.for_path(&VfsPath::saf("content://fake/doc/1")),
            Err(VfsError::Unsupported(_))
        ));
    }
}
