// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

use std::io::ErrorKind;
use std::path::Path;
use std::time::UNIX_EPOCH;

use tokio::fs::DirEntry;

use crate::VfsBackend;
use crate::entry::{BackendCaps, Entry, EntryKind, WatchLevel};
use crate::error::VfsError;
use crate::path::VfsPath;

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
        let directory = Path::new(path.as_str());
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

    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_secs()).ok());

    let extension = Path::new(&name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_owned);

    Ok(Some(Entry {
        hidden: name.starts_with('.'),
        read_only: metadata.permissions().readonly(),
        size: metadata.len(),
        name,
        kind,
        modified,
        extension,
    }))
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
}
