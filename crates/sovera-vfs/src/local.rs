// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use tokio::fs::DirEntry;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::VfsBackend;
use crate::entry::{BackendCaps, Entry, EntryKind, WatchLevel};
use crate::error::VfsError;
use crate::path::VfsPath;
use crate::trash::{TrashCaps, TrashEntry, TrashId};
use crate::{ConflictPolicy, RemoveMode};

/// Upper bound on numbered destinations tried by [`ConflictPolicy::Rename`].
const MAX_RENAME_CANDIDATES: u32 = 10_000;

/// The local filesystem backend.
///
/// Paths are interpreted by the host operating system, so platform path
/// semantics (drive letters, long paths, case sensitivity) apply unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalBackend;

impl LocalBackend {
    /// Creates a local backend handle.
    pub fn new() -> Self {
        Self
    }

    /// Permanently removes `target`, shared by `Permanent` and by the
    /// Android degradation of `Trash`.
    async fn remove_permanent(path: &VfsPath, target: &Path) -> Result<(), VfsError> {
        let metadata = tokio::fs::symlink_metadata(target)
            .await
            .map_err(|error| map_io(error, path.as_str()))?;
        let result = if metadata.is_dir() {
            tokio::fs::remove_dir_all(target).await
        } else {
            tokio::fs::remove_file(target).await
        };
        result.map_err(|error| map_io(error, path.as_str()))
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

#[async_trait::async_trait]
impl VfsBackend for LocalBackend {
    fn scheme(&self) -> &'static str {
        "local"
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            watch: WatchLevel::Native,
            random_write: true,
            atomic_rename: true,
            symlink: true,
            hardlink: true,
        }
    }

    async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError> {
        let directory = local_path(path)?;
        let mut reader = tokio::fs::read_dir(directory)
            .await
            .map_err(|error| map_io(error, path.as_str()))?;

        let mut entries = Vec::new();
        while let Some(directory_entry) = reader
            .next_entry()
            .await
            .map_err(|error| map_io(error, path.as_str()))?
        {
            match entry_from(directory_entry).await {
                Ok(Some(entry)) => entries.push(entry),
                // The entry vanished between readdir and stat; skip it.
                Ok(None) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(entries)
    }

    async fn metadata(&self, path: &VfsPath) -> Result<Entry, VfsError> {
        let target = local_path(path)?;
        let metadata = tokio::fs::symlink_metadata(target)
            .await
            .map_err(|error| map_io(error, path.as_str()))?;
        let kind = {
            let file_type = metadata.file_type();
            if file_type.is_symlink() {
                let link_target = tokio::fs::read_link(target)
                    .await
                    .ok()
                    .map(|target| target.to_string_lossy().into_owned());
                EntryKind::Symlink {
                    target: link_target,
                }
            } else if file_type.is_dir() {
                EntryKind::Dir
            } else if file_type.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            }
        };
        let name = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.as_str().to_owned());
        Ok(entry_from_metadata(name, kind, &metadata))
    }

    async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<(), VfsError> {
        let target = local_path(path)?;
        let result = if recursive {
            tokio::fs::create_dir_all(target).await
        } else {
            tokio::fs::create_dir(target).await
        };
        result.map_err(|error| map_io(error, path.as_str()))
    }

    async fn remove(&self, path: &VfsPath, mode: RemoveMode) -> Result<(), VfsError> {
        let target = local_path(path)?;
        match mode {
            RemoveMode::Trash => {
                #[cfg(not(target_os = "android"))]
                {
                    // The trash crate is synchronous and may block on IPC, so
                    // keep it off the async runtime's worker threads.
                    let owned = target.to_path_buf();
                    let context = path.as_str().to_owned();
                    let task = tokio::task::spawn_blocking(move || trash::delete(owned));
                    match task.await {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(error)) => Err(VfsError::Io(format!("{context}: {error}"))),
                        Err(error) => Err(VfsError::Io(format!(
                            "{context}: trash task failed: {error}"
                        ))),
                    }
                }
                #[cfg(target_os = "android")]
                {
                    // ADR-0010 distributes Android store-free and ADR-0016
                    // routes its file access through SAF; `trash` has no
                    // Android backend, so there is no recycle bin to honour.
                    // Degrade `Trash` to the same permanent removal as
                    // `Permanent` rather than depending on desktop-only code.
                    Self::remove_permanent(path, target).await
                }
            }
            RemoveMode::Permanent => Self::remove_permanent(path, target).await,
        }
    }

    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<(), VfsError> {
        let source = local_path(from)?;
        let destination = local_path(to)?;
        tokio::fs::rename(source, destination)
            .await
            .map_err(|error| map_io(error, &format!("{} -> {}", from, to)))
    }

    async fn copy_file(
        &self,
        from: &VfsPath,
        to: &VfsPath,
        policy: ConflictPolicy,
    ) -> Result<u64, VfsError> {
        let source = local_path(from)?;
        let source_entry = self.metadata(from).await?;
        if source_entry.kind != EntryKind::File {
            return Err(VfsError::Io(format!("{from}: not a regular file")));
        }

        let existing = match self.metadata(to).await {
            Ok(entry) => Some(entry),
            Err(VfsError::NotFound(_)) => None,
            Err(error) => return Err(error),
        };

        let target = match (existing, policy) {
            (None, _) => to.clone(),
            (Some(_), ConflictPolicy::Skip) => return Ok(0),
            (Some(_), ConflictPolicy::Overwrite) => to.clone(),
            (Some(existing), ConflictPolicy::Compare) => {
                if existing.size == source_entry.size && existing.modified == source_entry.modified
                {
                    return Ok(0);
                }
                to.clone()
            }
            (Some(_), ConflictPolicy::Rename) => self.free_copy_target(to).await?,
        };

        tokio::fs::copy(source, Path::new(target.as_str()))
            .await
            .map_err(|error| map_io(error, target.as_str()))
    }

    async fn open_read(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError> {
        let target = local_path(path)?;
        let file = tokio::fs::File::open(target)
            .await
            .map_err(|error| map_io(error, path.as_str()))?;
        Ok(Box::new(file))
    }

    async fn open_write(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError> {
        let target = local_path(path)?;
        let file = tokio::fs::File::create(target)
            .await
            .map_err(|error| map_io(error, path.as_str()))?;
        Ok(Box::new(file))
    }

    fn trash_caps(&self) -> TrashCaps {
        // Mirrors the `trash` crate's own `os_limited` gate (trash 5.4:
        // Windows plus freedesktop Unix with its default `freedesktop`
        // feature; `cfg(windows)` is the `target_os = "windows"` alias).
        // macOS can still recycle through `remove(Trash)` above, but has
        // no listable bin through the crate, so it reports unsupported.
        #[cfg(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            TrashCaps::full()
        }
        #[cfg(not(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        )))]
        {
            TrashCaps::unsupported()
        }
    }

    async fn list_trash(&self) -> Result<Vec<TrashEntry>, VfsError> {
        #[cfg(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            local_trash::list().await
        }
        #[cfg(not(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        )))]
        {
            Err(VfsError::Unsupported(
                "LocalBackend recycle-bin listing is unavailable on this platform".to_owned(),
            ))
        }
    }

    async fn restore_trash(&self, _id: &TrashId) -> Result<(), VfsError> {
        #[cfg(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            local_trash::restore(_id).await
        }
        #[cfg(not(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        )))]
        {
            Err(VfsError::Unsupported(
                "LocalBackend recycle-bin restore is unavailable on this platform".to_owned(),
            ))
        }
    }

    async fn discard_trash(&self, _ids: &[TrashId]) -> Result<(), VfsError> {
        #[cfg(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            local_trash::discard(_ids).await
        }
        #[cfg(not(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        )))]
        {
            Err(VfsError::Unsupported(
                "LocalBackend recycle-bin discard is unavailable on this platform".to_owned(),
            ))
        }
    }

    async fn empty_trash(&self) -> Result<(), VfsError> {
        #[cfg(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            local_trash::empty().await
        }
        #[cfg(not(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        )))]
        {
            Err(VfsError::Unsupported(
                "LocalBackend recycle-bin emptying is unavailable on this platform".to_owned(),
            ))
        }
    }
}

/// Desktop recycle-bin operations via the `trash` crate's `os_limited`
/// surface.
///
/// The gate mirrors the crate's own `os_limited` module gate in trash 5.4
/// (`target_os = "windows"` is the built-in `cfg(windows)` alias): the
/// module exists only on Windows and freedesktop Unix (the `trash`
/// dependency's default `freedesktop` feature), so macOS keeps
/// `remove(Trash)` working through `trash::delete` while
/// listing/restore/discard/empty stay honestly `Unsupported`, and Android
/// never compiles the `trash` crate at all.
///
/// Every call is synchronous and, on Linux, touches the mount-point
/// queries the crate flags as needing care around concurrent `getmntent`
/// users, so each one runs on `spawn_blocking`, serialised like the
/// existing `trash::delete` path in `remove`. The bin listed is the
/// user's shared OS recycle bin: `os_limited` has no per-application
/// namespace, so — as with any other client of it — items trashed by
/// other applications appear here too.
#[cfg(any(
    windows,
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
mod local_trash {
    use crate::VfsPath;
    use crate::error::VfsError;
    use crate::trash::{TrashEntry, TrashId};

    /// Lists the shared OS recycle bin as [`TrashEntry`] values.
    pub(super) async fn list() -> Result<Vec<TrashEntry>, VfsError> {
        let task = tokio::task::spawn_blocking(|| -> Result<Vec<TrashEntry>, VfsError> {
            let items =
                trash::os_limited::list().map_err(|error| map_error("listing trash", error))?;
            let mut entries = Vec::with_capacity(items.len());
            for item in &items {
                // Size is best-effort: one unreadable item must not fail
                // the whole listing, and directories report an entry
                // count rather than bytes, which `size()` maps to `None`.
                let size = trash::os_limited::metadata(item)
                    .ok()
                    .and_then(|metadata| metadata.size.size());
                entries.push(entry_from(item, size));
            }
            Ok(entries)
        });
        await_task(task).await
    }

    /// Restores one item by re-listing the bin and matching on id, because
    /// `restore_all` consumes whole crate items rather than ids.
    pub(super) async fn restore(id: &TrashId) -> Result<(), VfsError> {
        let wanted = TrashId::new(id.as_str());
        let task = tokio::task::spawn_blocking(move || -> Result<(), VfsError> {
            let items =
                trash::os_limited::list().map_err(|error| map_error("listing trash", error))?;
            let found = find_item(&items, &wanted)?;
            trash::os_limited::restore_all([found])
                .map_err(|error| map_error("restoring trash item", error))
        });
        await_task(task).await
    }

    /// Purges the selected items. Every id is validated against a fresh
    /// listing before anything is purged, so a stale id cannot half-empty
    /// the caller's selection.
    pub(super) async fn discard(ids: &[TrashId]) -> Result<(), VfsError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut wanted = ids.to_vec();
        wanted.sort();
        wanted.dedup();
        let task = tokio::task::spawn_blocking(move || -> Result<(), VfsError> {
            let items =
                trash::os_limited::list().map_err(|error| map_error("listing trash", error))?;
            let mut selected = Vec::with_capacity(wanted.len());
            for id in &wanted {
                selected.push(find_item(&items, id)?);
            }
            trash::os_limited::purge_all(selected)
                .map_err(|error| map_error("purging trash items", error))
        });
        await_task(task).await
    }

    /// Purges the whole shared OS bin (list, then purge what was listed).
    pub(super) async fn empty() -> Result<(), VfsError> {
        let task = tokio::task::spawn_blocking(|| -> Result<(), VfsError> {
            let items =
                trash::os_limited::list().map_err(|error| map_error("listing trash", error))?;
            trash::os_limited::purge_all(items).map_err(|error| map_error("emptying trash", error))
        });
        await_task(task).await
    }

    /// Maps one crate trash item onto the shared [`TrashEntry`] shape.
    fn entry_from(item: &trash::TrashItem, size: Option<u64>) -> TrashEntry {
        TrashEntry {
            // The crate's own system id (the Windows parsing name, the
            // Linux `.trashinfo` path), lossily stringified. `TrashItem`
            // equality is defined over this id alone, and restore/purge
            // above re-list and match on the same string, so ids stay
            // stable across sessions with no invented encoding built from
            // the original path or the deletion time.
            id: TrashId(item.id.to_string_lossy().into_owned()),
            name: item.name.to_string_lossy().into_owned(),
            original_path: Some(VfsPath::local(item.original_path())),
            // Without its `jiff` feature the crate reports a negative
            // `time_deleted` on Linux; never surface that as a date.
            deleted_at: (item.time_deleted >= 0).then_some(item.time_deleted),
            size,
            backend_scheme: "local",
        }
    }

    /// Finds the live crate item for `id` in a freshly listed bin.
    fn find_item(items: &[trash::TrashItem], id: &TrashId) -> Result<trash::TrashItem, VfsError> {
        items
            .iter()
            .find(|item| item.id.to_string_lossy().into_owned() == id.as_str())
            .cloned()
            .ok_or_else(|| VfsError::NotFound(format!("trash id '{}'", id.as_str())))
    }

    /// Maps a `trash` crate failure onto the shared VFS error surface,
    /// naming the blocking path for restore collisions and twins.
    fn map_error(operation: &str, error: trash::Error) -> VfsError {
        match error {
            trash::Error::RestoreCollision { path, .. } => VfsError::Io(format!(
                "{operation}: restore collision at '{}'",
                path.display()
            )),
            trash::Error::RestoreTwins { path, .. } => VfsError::Io(format!(
                "{operation}: duplicate trash items for '{}'",
                path.display()
            )),
            error => VfsError::Io(format!("{operation}: {error}")),
        }
    }

    /// Awaits a blocking trash task, mapping a panicked task onto `Io`.
    async fn await_task<T>(
        task: tokio::task::JoinHandle<Result<T, VfsError>>,
    ) -> Result<T, VfsError> {
        match task.await {
            Ok(result) => result,
            Err(error) => Err(VfsError::Io(format!("trash task failed: {error}"))),
        }
    }
}

/// Rejects paths carrying a foreign URI scheme before touching the OS.
fn local_path(path: &VfsPath) -> Result<&Path, VfsError> {
    let text = path.as_str();
    if text.contains("://") {
        return Err(VfsError::Unsupported(format!(
            "{text}: LocalBackend only handles the local scheme"
        )));
    }
    Ok(Path::new(text))
}

/// Builds the `file (2).ext` sibling for a numbered copy.
fn numbered_path(path: &VfsPath, number: u32) -> Option<VfsPath> {
    let target = Path::new(path.as_str());
    let name = target.file_name()?.to_str()?;
    let stem = target.file_stem()?.to_str()?;
    let extension = match target.extension().and_then(|extension| extension.to_str()) {
        Some(extension) if !extension.is_empty() => format!(".{extension}"),
        _ => String::new(),
    };
    // `name` is only used to keep hidden names that have no stem meaningful.
    let base = if stem.is_empty() { name } else { stem };
    let numbered = format!("{base} ({number}){extension}");
    let renamed = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(numbered),
        _ => PathBuf::from(numbered),
    };
    Some(VfsPath::local(renamed))
}

/// Converts a raw directory entry into an [`Entry`].
///
/// Returns `Ok(None)` when the entry disappeared while it was being inspected,
/// so a concurrent delete does not fail the whole listing.
async fn entry_from(directory_entry: DirEntry) -> Result<Option<Entry>, VfsError> {
    let name = directory_entry.file_name().to_string_lossy().into_owned();
    let path = directory_entry.path();
    let context = path.to_string_lossy().into_owned();

    let file_type = match directory_entry.file_type().await {
        Ok(file_type) => file_type,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(map_io(error, &context)),
    };

    // `DirEntry::metadata` does not follow symlinks, so broken links keep
    // their own metadata and stay visible in the listing.
    let metadata = match directory_entry.metadata().await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(map_io(error, &context)),
    };

    let kind = if file_type.is_symlink() {
        let target = tokio::fs::read_link(&path)
            .await
            .ok()
            .map(|target| target.to_string_lossy().into_owned());
        EntryKind::Symlink { target }
    } else if file_type.is_dir() {
        EntryKind::Dir
    } else if file_type.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    };

    Ok(Some(entry_from_metadata(name, kind, &metadata)))
}

/// Fills the shared [`Entry`] fields from operating-system metadata.
fn entry_from_metadata(name: String, kind: EntryKind, metadata: &std::fs::Metadata) -> Entry {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_secs()).ok());

    let extension = Path::new(&name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_owned);

    Entry {
        hidden: name.starts_with('.'),
        read_only: metadata.permissions().readonly(),
        size: metadata.len(),
        name,
        kind,
        modified,
        extension,
    }
}

/// Maps an OS error onto the typed VFS error surface.
fn map_io(error: std::io::Error, context: &str) -> VfsError {
    match error.kind() {
        ErrorKind::NotFound => VfsError::NotFound(context.to_owned()),
        ErrorKind::PermissionDenied => VfsError::PermissionDenied(context.to_owned()),
        _ => VfsError::Io(format!("{context}: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::LocalBackend;
    use crate::VfsBackend;
    use crate::entry::{EntryKind, WatchLevel};
    use crate::error::VfsError;
    use crate::path::VfsPath;

    #[test]
    fn declares_local_capabilities() {
        let backend = LocalBackend::new();
        assert_eq!(backend.scheme(), "local");
        let caps = backend.capabilities();
        assert_eq!(caps.watch, WatchLevel::Native);
        assert!(caps.random_write);
        assert!(caps.atomic_rename);
        assert!(caps.symlink);
        assert!(caps.hardlink);
    }

    #[tokio::test]
    async fn read_dir_reports_names_kinds_and_sizes() {
        let directory = tempfile::tempdir().expect("temp directory");
        std::fs::write(directory.path().join("alpha.txt"), b"hello").expect("write file");
        std::fs::create_dir(directory.path().join("beta")).expect("create directory");
        std::fs::write(directory.path().join(".secret"), b"x").expect("write hidden file");

        let path = VfsPath::local(directory.path());
        let entries = LocalBackend::new()
            .read_dir(&path)
            .await
            .expect("read directory");

        assert_eq!(entries.len(), 3);

        let alpha = entries
            .iter()
            .find(|entry| entry.name == "alpha.txt")
            .expect("alpha.txt present");
        assert_eq!(alpha.kind, EntryKind::File);
        assert_eq!(alpha.size, 5);
        assert_eq!(alpha.extension.as_deref(), Some("txt"));
        assert!(!alpha.hidden);

        let beta = entries
            .iter()
            .find(|entry| entry.name == "beta")
            .expect("beta present");
        assert_eq!(beta.kind, EntryKind::Dir);
        assert!(beta.extension.is_none());

        let secret = entries
            .iter()
            .find(|entry| entry.name == ".secret")
            .expect(".secret present");
        assert!(secret.hidden);
        assert!(secret.extension.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_dir_reports_symlink_targets() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().expect("temp directory");
        std::fs::write(directory.path().join("alpha.txt"), b"hello").expect("write file");
        symlink("alpha.txt", directory.path().join("link")).expect("create symlink");
        symlink("missing.txt", directory.path().join("broken")).expect("create broken symlink");

        let path = VfsPath::local(directory.path());
        let entries = LocalBackend::new()
            .read_dir(&path)
            .await
            .expect("read directory");

        let link = entries
            .iter()
            .find(|entry| entry.name == "link")
            .expect("link present");
        assert_eq!(
            link.kind,
            EntryKind::Symlink {
                target: Some("alpha.txt".to_owned())
            }
        );

        let broken = entries
            .iter()
            .find(|entry| entry.name == "broken")
            .expect("broken link present");
        assert!(matches!(
            broken.kind,
            EntryKind::Symlink {
                target: Some(ref target)
            } if target == "missing.txt"
        ));
    }

    #[tokio::test]
    async fn read_dir_missing_directory_is_not_found() {
        let path = VfsPath::local("/sovera-vfs-does-not-exist-9f3c1a");
        let error = LocalBackend::new()
            .read_dir(&path)
            .await
            .expect_err("missing directory must fail");
        assert!(matches!(error, VfsError::NotFound(_)));
    }

    #[test]
    fn trash_caps_match_platform_support() {
        let caps = LocalBackend::new().trash_caps();
        #[cfg(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            assert!(caps.list, "os_limited platforms can list the bin");
            assert!(caps.restore);
            assert!(caps.discard);
            assert!(caps.empty);
            assert!(caps.supported());
        }
        #[cfg(not(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        )))]
        {
            use crate::trash::TrashCaps;

            assert_eq!(caps, TrashCaps::unsupported());
            assert!(!caps.supported());
        }
    }

    /// Real-bin round trip through the OS trash in a temp directory.
    ///
    /// The bin is shared with the whole user account, so the trashed
    /// entry is located by name rather than assumed to be the only item,
    /// and only that entry is restored/discarded — `empty_trash` is never
    /// exercised against a real user bin here.
    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn trash_round_trip_restores_the_original_file() {
        let backend = LocalBackend::new();
        #[cfg(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            use crate::RemoveMode;

            let directory = tempfile::tempdir().expect("temp directory");
            let file = directory.path().join("sovera-trash-round-trip.txt");
            std::fs::write(&file, b"recoverable").expect("write file");
            let path = VfsPath::local(&file);

            backend
                .remove(&path, RemoveMode::Trash)
                .await
                .expect("trash file");
            assert!(matches!(
                backend.metadata(&path).await,
                Err(VfsError::NotFound(_))
            ));

            let entries = backend.list_trash().await.expect("list trash");
            let entry = entries
                .iter()
                .find(|entry| entry.name == "sovera-trash-round-trip.txt")
                .expect("trashed entry is listed");
            assert!(entry.original_path.is_some());
            // `deleted_at` normalises the crate's Linux negative-time
            // quirk to `None`; a reported value must never be pre-epoch.
            assert!(matches!(entry.deleted_at, None | Some(0..)));
            // Size is best-effort per platform (a metadata call); when a
            // platform reports one it must be the seeded length.
            assert!(matches!(entry.size, None | Some(11)));

            backend
                .restore_trash(&entry.id)
                .await
                .expect("restore trashed file");
            assert_eq!(
                std::fs::read(&file).expect("read restored file"),
                b"recoverable".to_vec()
            );
        }
        #[cfg(not(any(
            windows,
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        )))]
        {
            use crate::trash::TrashCaps;

            assert_eq!(backend.trash_caps(), TrashCaps::unsupported());
            assert!(matches!(
                backend.list_trash().await,
                Err(VfsError::Unsupported(_))
            ));
        }
    }

    #[cfg(any(
        windows,
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    ))]
    #[tokio::test]
    async fn trash_discard_purges_only_the_selected_entry() {
        use crate::RemoveMode;

        let backend = LocalBackend::new();
        let directory = tempfile::tempdir().expect("temp directory");
        let file = directory.path().join("sovera-trash-discard.txt");
        std::fs::write(&file, b"purge me").expect("write file");
        let path = VfsPath::local(&file);

        backend
            .remove(&path, RemoveMode::Trash)
            .await
            .expect("trash file");
        let entries = backend.list_trash().await.expect("list trash");
        let entry = entries
            .iter()
            .find(|entry| entry.name == "sovera-trash-discard.txt")
            .cloned()
            .expect("trashed entry is listed");

        backend
            .discard_trash(std::slice::from_ref(&entry.id))
            .await
            .expect("discard trashed file");

        let after = backend.list_trash().await.expect("list trash again");
        assert!(
            after.iter().all(|candidate| candidate.id != entry.id),
            "discarded entry must leave the bin"
        );
        assert!(matches!(
            backend.metadata(&path).await,
            Err(VfsError::NotFound(_))
        ));
        // Discarding again now reports the stale id as not found.
        assert!(matches!(
            backend.discard_trash(&[entry.id]).await,
            Err(VfsError::NotFound(_))
        ));
    }
}
