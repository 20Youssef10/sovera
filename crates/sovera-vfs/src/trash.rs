// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Recycle-bin (trash) types shared by every [`VfsBackend`](crate::VfsBackend).
//!
//! These types are the additive trait extension designed in
//! `docs/explorer/2026-12-11/02-backend-architecture.md` §5.1: backends
//! declare what they can do through [`TrashCaps`] and implement as many of
//! the five `VfsBackend` trash methods as their platform allows. The trait
//! defaults degrade every operation to [`VfsError::Unsupported`](crate::VfsError::Unsupported),
//! so existing implementations keep compiling unchanged.

use std::fmt;

use crate::VfsPath;

/// Opaque identifier of one item in a backend's recycle bin.
///
/// The string form is backend-namespaced and platform-specific (for the
/// desktop local backend it is the `trash` crate's system id, lossily
/// stringified — see `LocalBackend`); faces must never parse it, only round
/// it back to the backend that issued it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrashId(pub String);

impl TrashId {
    /// Creates an id from its backend-specific string form.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the backend-specific string form. Prefer passing the whole
    /// [`TrashId`] back to the backend over using this accessor.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TrashId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<str> for TrashId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<String> for TrashId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for TrashId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// One item held in a backend's recycle bin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    /// Opaque handle for restore/discard operations.
    pub id: TrashId,
    /// Final component of the original path (the trashed item's name).
    pub name: String,
    /// Where the item lived before it was trashed, when the platform can
    /// say. `None` where it cannot — restore/discard must then rely on
    /// [`TrashEntry::id`] alone, never on a reconstructed path.
    pub original_path: Option<VfsPath>,
    /// Deletion time as Unix seconds, when the platform reports one that
    /// normalises cleanly. `None` when it does not (the `trash` crate's
    /// Linux `time_deleted` can be negative without its `jiff` feature, and
    /// a nonsense pre-epoch date must never reach a face).
    pub deleted_at: Option<i64>,
    /// Size in bytes, only where the backend can obtain it cheaply (a
    /// metadata call). `None` means "unknown", never zero.
    pub size: Option<u64>,
    /// Scheme of the backend that owns this entry (for example `"local"`),
    /// so merged listings can route restore/discard back to their owner.
    pub backend_scheme: &'static str,
}

/// Recycle-bin capabilities of a backend, reported by
/// [`VfsBackend::trash_caps`](crate::VfsBackend::trash_caps).
///
/// Deliberately separate from
/// [`BackendCaps`](crate::BackendCaps): that struct is built by literal in
/// every backend and test fake, so adding fields there would break all of
/// them for no benefit. Each field gates exactly one trait method:
///
/// - `list` → `list_trash` (and, by convention, "a real bin exists here");
/// - `restore` → `restore_trash`;
/// - `discard` → `discard_trash` (purge selected items);
/// - `empty` → `empty_trash` (purge every listed item).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrashCaps {
    /// The backend can list its recycle bin.
    pub list: bool,
    /// The backend can restore a trashed item by id.
    pub restore: bool,
    /// The backend can permanently purge selected trashed items.
    pub discard: bool,
    /// The backend can permanently purge every item in its bin.
    pub empty: bool,
}

impl TrashCaps {
    /// Builds a capability set from the four operation bits.
    pub const fn new(list: bool, restore: bool, discard: bool, empty: bool) -> Self {
        Self {
            list,
            restore,
            discard,
            empty,
        }
    }

    /// No recycle-bin support; every trash operation reports
    /// [`VfsError::Unsupported`](crate::VfsError::Unsupported).
    pub const fn unsupported() -> Self {
        Self::new(false, false, false, false)
    }

    /// Every trash operation is supported.
    pub const fn full() -> Self {
        Self::new(true, true, true, true)
    }

    /// Whether the backend has a listable recycle bin at all.
    ///
    /// This mirrors the `list` field (the capability the core
    /// remove-mode policy keys on); it exists so callers that think in
    /// "supported or not" terms do not have to reach for the field name.
    pub const fn supported(&self) -> bool {
        self.list
    }
}

#[cfg(test)]
mod tests {
    use super::{TrashCaps, TrashId};
    use crate::entry::{BackendCaps, Entry, WatchLevel};
    use crate::{ConflictPolicy, RemoveMode, VfsBackend, VfsError, VfsPath};
    use tokio::io::{AsyncRead, AsyncWrite};

    fn fake_unsupported() -> VfsError {
        VfsError::Unsupported("fake backend".to_owned())
    }

    /// Minimal backend that implements only the original trait surface.
    /// Its trash behaviour must therefore be exactly the trait defaults.
    struct NoTrashBackend;

    #[async_trait::async_trait]
    impl VfsBackend for NoTrashBackend {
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

        async fn read_dir(&self, _path: &VfsPath) -> Result<Vec<Entry>, VfsError> {
            Err(fake_unsupported())
        }

        async fn metadata(&self, _path: &VfsPath) -> Result<Entry, VfsError> {
            Err(fake_unsupported())
        }

        async fn create_dir(&self, _path: &VfsPath, _recursive: bool) -> Result<(), VfsError> {
            Err(fake_unsupported())
        }

        async fn remove(&self, _path: &VfsPath, _mode: RemoveMode) -> Result<(), VfsError> {
            Err(fake_unsupported())
        }

        async fn rename(&self, _from: &VfsPath, _to: &VfsPath) -> Result<(), VfsError> {
            Err(fake_unsupported())
        }

        async fn copy_file(
            &self,
            _from: &VfsPath,
            _to: &VfsPath,
            _policy: ConflictPolicy,
        ) -> Result<u64, VfsError> {
            Err(fake_unsupported())
        }

        async fn open_read(
            &self,
            _path: &VfsPath,
        ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError> {
            Err(fake_unsupported())
        }

        async fn open_write(
            &self,
            _path: &VfsPath,
        ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError> {
            Err(fake_unsupported())
        }
    }

    #[tokio::test]
    async fn default_trash_methods_degrade_to_unsupported() {
        let backend = NoTrashBackend;
        assert_eq!(backend.trash_caps(), TrashCaps::unsupported());
        assert!(!backend.trash_caps().supported());

        let probe = TrashId::new("sovera-fake-probe");
        assert!(matches!(
            backend.list_trash().await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.restore_trash(&probe).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.discard_trash(std::slice::from_ref(&probe)).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.empty_trash().await,
            Err(VfsError::Unsupported(_))
        ));
    }

    #[test]
    fn trash_caps_supported_mirrors_list() {
        let caps = TrashCaps::new(true, true, false, false);
        assert!(caps.supported());
        assert_eq!(TrashCaps::full(), TrashCaps::new(true, true, true, true));
        assert_eq!(TrashCaps::default(), TrashCaps::unsupported());
    }

    #[test]
    fn trash_id_round_trips_through_its_string_form() {
        let id = TrashId::new("local:/home/user/.local/share/Trash/info/x.trashinfo");
        assert_eq!(
            id.as_str(),
            "local:/home/user/.local/share/Trash/info/x.trashinfo"
        );
        assert_eq!(id.to_string(), id.as_str());
        assert_eq!(TrashId::from("abc"), TrashId::new("abc"));
        assert_eq!(TrashId::from("abc".to_owned()), TrashId::new("abc"));
    }
}
