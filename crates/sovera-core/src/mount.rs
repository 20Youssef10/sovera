// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! The mount table: scheme backends plus per-archive backends.
//!
//! [`MountTable`] is the seam [`Session`](crate::Session) uses to resolve a
//! [`VfsPath`] to the backend that owns it without hard-coding one backend
//! per session:
//!
//! - ordinary schemes (`local`, `saf`, …) resolve through the scheme-keyed
//!   [`BackendRegistry`];
//! - archive paths (`sovera://archive/<oid>/…`) resolve through a map from
//!   archive object id (`oid`) to the backend instance mounted for that one
//!   archive, because a scheme registry can only hold one backend per
//!   scheme while every mounted archive is a distinct backend instance.
//!
//! `sovera-core` deliberately does **not** depend on `sovera-archive`: an
//! archive backend is just an `Arc<dyn VfsBackend>` here, keyed by `oid`.
//! The archive crate (or a face) builds the backend and mounts it; core
//! only dispatches paths to it. The `oid` is read with
//! [`VfsPath::archive_parts`] (`sovera://archive/<oid>/…`).
//!
//! A session opened with [`Session::with_mounts`](crate::Session::with_mounts)
//! resolves its root through the table on every `list()`; sessions opened
//! with `open`/`with_backend` keep their original behaviour exactly.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use sovera_vfs::{BackendRegistry, LocalBackend, VfsBackend, VfsError, VfsPath};

const ARCHIVE_PREFIX: &str = "sovera://archive/";

/// Scheme + archive mount table used to dispatch paths to backends.
///
/// The optional fallback backend is a last resort for paths no scheme or
/// archive mount matches. It exists for single-backend hosts and tests
/// (for example an in-memory backend whose scheme is not a parseable
/// `VfsPath` scheme); production mounts should leave it unset so unknown
/// schemes fail closed with [`VfsError::Unsupported`].
#[derive(Clone, Default)]
pub struct MountTable {
    backends: BackendRegistry,
    archives: BTreeMap<String, Arc<dyn VfsBackend>>,
    fallback: Option<Arc<dyn VfsBackend>>,
}

impl fmt::Debug for MountTable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MountTable")
            .field("schemes", &self.backends.schemes().collect::<Vec<_>>())
            .field("archives", &self.archives.keys().collect::<Vec<_>>())
            .field("has_fallback", &self.fallback.is_some())
            .finish()
    }
}

impl MountTable {
    /// Creates an empty mount table: no schemes, no archives, no fallback.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a mount table with only the local filesystem backend
    /// registered under the `local` scheme.
    ///
    /// This is the facade-side factory faces use instead of naming
    /// `LocalBackend` themselves (audit H1): the concrete backend type
    /// stays inside core, and faces resolve every path through the
    /// table. Unknown schemes still fail closed — no fallback is set.
    /// Registration on a fresh table cannot collide, so construction
    /// is infallible.
    pub fn with_local_backend() -> Self {
        let mut table = Self::new();
        let _ = table.register_backend(Arc::new(LocalBackend::new()));
        table
    }

    /// Creates a mount table from an existing scheme [`BackendRegistry`].
    pub fn with_backends(backends: BackendRegistry) -> Self {
        Self {
            backends,
            archives: BTreeMap::new(),
            fallback: None,
        }
    }

    /// Creates a mount table whose fallback backend serves any path that
    /// no scheme or archive mount matches. See the type docs for when to
    /// (and when not to) use this.
    pub fn with_default_backend(backend: Arc<dyn VfsBackend>) -> Self {
        Self {
            backends: BackendRegistry::new(),
            archives: BTreeMap::new(),
            fallback: Some(backend),
        }
    }

    /// Returns the underlying scheme registry.
    pub fn backends(&self) -> &BackendRegistry {
        &self.backends
    }

    /// Registers `backend` under its [`VfsBackend::scheme`].
    ///
    /// # Errors
    ///
    /// Returns [`VfsError::Io`] if a backend for that scheme is already
    /// registered (propagated from [`BackendRegistry::register`]).
    pub fn register_backend(&mut self, backend: Arc<dyn VfsBackend>) -> Result<(), VfsError> {
        self.backends.register(backend)
    }

    /// Mounts `backend` for archive paths under `oid`
    /// (`sovera://archive/<oid>/…`), replacing any previous mount for the
    /// same `oid`.
    pub fn mount_archive(&mut self, oid: String, backend: Arc<dyn VfsBackend>) {
        self.archives.insert(oid, backend);
    }

    /// Removes the archive mount for `oid`, returning its backend if any.
    pub fn unmount_archive(&mut self, oid: &str) -> Option<Arc<dyn VfsBackend>> {
        self.archives.remove(oid)
    }

    /// Lists the mounted archive object ids, in sorted order.
    pub fn archive_oids(&self) -> Vec<String> {
        self.archives.keys().cloned().collect()
    }

    /// Resolves the backend that owns `path`.
    ///
    /// Archive paths dispatch by `oid` first; everything else goes through
    /// the scheme registry. The fallback backend, when set, serves paths
    /// nothing else matched.
    ///
    /// # Errors
    ///
    /// Returns [`VfsError::Unsupported`] when no archive is mounted for the
    /// path's `oid`, or when no backend is registered for the path's
    /// scheme and no fallback is set.
    pub fn backend_for(&self, path: &VfsPath) -> Result<Arc<dyn VfsBackend>, VfsError> {
        if let Some(oid) = archive_oid(path) {
            if let Some(backend) = self.archives.get(oid) {
                return Ok(Arc::clone(backend));
            }
            if let Some(fallback) = &self.fallback {
                return Ok(Arc::clone(fallback));
            }
            return Err(VfsError::Unsupported(format!(
                "no archive is mounted for oid '{oid}' ({path})"
            )));
        }
        match self.backends.for_path(path) {
            Ok(backend) => Ok(backend),
            Err(error) => match &self.fallback {
                Some(fallback) => Ok(Arc::clone(fallback)),
                None => Err(error),
            },
        }
    }
}

/// How an operations engine resolves the backend for a path: the
/// default local filesystem, one injected backend for every path, or
/// a [`MountTable`] dispatching per path.
///
/// Crate-private on purpose: faces choose between the three shapes via
/// the engines' public constructors (`OpsEngine::new` /
/// `OpsEngine::with_backend` / `OpsEngine::with_mounts`, and the
/// `TransferManager` equivalents) without ever naming a concrete
/// backend type (audit H1/H2). The `Local` shape is also the
/// *local-only* mode: engines in that mode keep the historical up-front
/// rejection of non-local paths, while the other shapes let the
/// resolved backend decide per operation.
#[derive(Clone)]
pub(crate) enum BackendResolver {
    /// The platform local filesystem (the historical default).
    Local(Arc<LocalBackend>),
    /// One injected backend serving every path.
    Single(Arc<dyn VfsBackend>),
    /// Per-path dispatch through a mount table.
    Mounts(MountTable),
}

impl BackendResolver {
    /// The default local-filesystem resolver.
    pub(crate) fn local() -> Self {
        Self::Local(Arc::new(LocalBackend::new()))
    }

    /// Resolves the backend that owns `path` under this resolver.
    pub(crate) fn backend_for(&self, path: &VfsPath) -> Result<Arc<dyn VfsBackend>, VfsError> {
        match self {
            Self::Local(backend) => Ok(Arc::clone(backend) as Arc<dyn VfsBackend>),
            Self::Single(backend) => Ok(Arc::clone(backend)),
            Self::Mounts(mounts) => mounts.backend_for(path),
        }
    }

    /// Whether every path is forced onto the local filesystem (and
    /// non-local operands must therefore be rejected up front, as the
    /// engines historically did).
    pub(crate) fn is_local_only(&self) -> bool {
        matches!(self, Self::Local(_))
    }

    /// Fails when a mount-table resolver cannot resolve any of
    /// `paths`, so an engine can refuse a whole plan/transfer before
    /// its first action instead of half-applying it. Local and
    /// single-backend resolvers always succeed here; the backend
    /// itself reports per-operation failures for those.
    pub(crate) fn ensure_resolvable<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a VfsPath>,
    ) -> Result<(), VfsError> {
        if matches!(self, Self::Mounts(_)) {
            for path in paths {
                self.backend_for(path)?;
            }
        }
        Ok(())
    }
}

impl fmt::Debug for BackendResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(_) => formatter.write_str("BackendResolver::Local"),
            Self::Single(_) => formatter.write_str("BackendResolver::Single"),
            Self::Mounts(_) => formatter.write_str("BackendResolver::Mounts"),
        }
    }
}

/// Extracts the archive object id from `sovera://archive/<oid>/…`, if any.
fn archive_oid(path: &VfsPath) -> Option<&str> {
    match path.archive_parts() {
        Some((oid, _)) => (!oid.is_empty()).then_some(oid),
        None => {
            // Paths built without the archive scheme helpers still carry
            // the textual form; archive_parts covers those too, so this
            // is only a defensive fallback for non-standard spellings.
            let rest = path.as_str().strip_prefix(ARCHIVE_PREFIX)?;
            let oid = rest.split('/').next().unwrap_or("");
            (!oid.is_empty()).then_some(oid)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sovera_vfs::{BackendRegistry, LocalBackend, VfsBackend, VfsError, VfsPath};

    use super::MountTable;
    use crate::Session;

    #[test]
    fn scheme_paths_resolve_through_the_registry() {
        let mut mounts = MountTable::new();
        mounts
            .register_backend(Arc::new(LocalBackend::new()))
            .expect("register local");
        let backend = mounts
            .backend_for(&VfsPath::local("/tmp/example"))
            .expect("local backend");
        assert_eq!(backend.scheme(), "local");
    }

    #[test]
    fn archive_paths_dispatch_by_oid() {
        let mut mounts = MountTable::new();
        mounts.mount_archive(
            "abc123".to_owned(),
            Arc::new(LocalBackend::new()) as Arc<dyn VfsBackend>,
        );
        let path = VfsPath::archive("abc123", "inner.txt");
        let backend = mounts.backend_for(&path).expect("archive backend");
        assert_eq!(backend.scheme(), "local");
        assert_eq!(mounts.archive_oids(), vec!["abc123".to_owned()]);

        let missing = VfsPath::archive("nope", "inner.txt");
        assert!(matches!(
            mounts.backend_for(&missing),
            Err(VfsError::Unsupported(_))
        ));
    }

    #[test]
    fn archive_paths_from_the_vfs_constructor_dispatch_by_oid() {
        let oid = "a".repeat(32);
        let mut mounts = MountTable::new();
        mounts.mount_archive(
            oid.clone(),
            Arc::new(LocalBackend::new()) as Arc<dyn VfsBackend>,
        );
        let path = VfsPath::archive(&oid, "nested/file.txt");
        assert_eq!(path.scheme(), "archive");
        let backend = mounts.backend_for(&path).expect("archive backend");
        assert_eq!(backend.scheme(), "local");
    }

    #[test]
    fn unknown_scheme_fails_closed_without_fallback() {
        let mounts = MountTable::with_backends(BackendRegistry::new());
        let saf = VfsPath::saf("content://com.example.provider/tree/docs");
        assert!(matches!(
            mounts.backend_for(&saf),
            Err(VfsError::Unsupported(_))
        ));
    }

    #[test]
    fn fallback_serves_unmatched_paths() {
        let mounts = MountTable::with_default_backend(Arc::new(LocalBackend::new()));
        let saf = VfsPath::saf("content://com.example.provider/tree/docs");
        let backend = mounts.backend_for(&saf).expect("fallback backend");
        assert_eq!(backend.scheme(), "local");
    }

    #[tokio::test]
    async fn session_with_mounts_lists_through_the_table() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("alpha.txt"), b"alpha").expect("write alpha");

        let mounts = MountTable::with_default_backend(Arc::new(LocalBackend::new()));
        let session = Session::with_mounts(VfsPath::local(dir.path()), mounts);
        let entries = session.list().await.expect("list through mounts");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "alpha.txt");
        assert!(session.mounts().is_some());
    }
}
