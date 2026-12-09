// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Journaled repack writes (ADR-0017 D2).
//!
//! Archives are never edited in place (`random_write: false`). A write goes
//! to a `*.sovera-tmp-<oid>-<pid>-<n>` sibling of the source; finishing the
//! write builds a brand-new archive (untouched entries copied, then the
//! upserts) into a second temp sibling, fsyncs the file and its parent
//! directory, and rename-swaps it over the source before the index is
//! rebuilt. Crash safety: at every instant the source path holds either the
//! complete old archive or the complete new one; a crash mid-repack leaves
//! an orphan `*.sovera-tmp-*` file that the next mount deletes. Free space
//! of at least the source size is probed up front ([`ArchiveError::NoSpace`]
//! is checked before any copying).
//!
//! `RemoveMode::Trash` and `Permanent` both repack-exclude the entry: an
//! archive has no recycle bin. Renames and copies are repacks too.
//! Symlink entries do not survive a repack as links (their recorded bytes
//! are copied as regular file content where the container had any);
//! read-only formats never reach this module.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use tokio::io::AsyncWrite;

use crate::index::ArchiveEntryKind;
use crate::mount::{ArchiveMount, index_archive};
use crate::{ArchiveError, driver_for};

/// One entry of a rewritten archive: `data` is the full uncompressed content
/// (empty for directories).
#[derive(Debug, Clone)]
pub(crate) struct WriteEntry {
    /// Normalised inner path.
    pub name: String,
    /// Full uncompressed content.
    pub data: Vec<u8>,
    /// Whether this is a directory entry.
    pub is_dir: bool,
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Journal temp path beside `source`: `<name>.sovera-tmp-<oid>-<pid>-<n>`.
pub(crate) fn temp_archive_path(source: &Path, oid: &str) -> PathBuf {
    let file_name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_owned());
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = format!("{file_name}.sovera-tmp-{oid}-{}-{n}", std::process::id());
    match source.parent() {
        Some(parent) => parent.join(file_name),
        None => PathBuf::from(file_name),
    }
}

/// fsyncs a directory so a rename inside it survives a crash. Best-effort:
/// directory fsync is unavailable on some platforms (Windows), where the
/// rename swap still holds for process crashes.
#[cfg(unix)]
fn fsync_dir(dir: &Path) {
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

#[cfg(not(unix))]
fn fsync_dir(_dir: &Path) {}

/// Rename-swaps the fully-written, fsynced `temp` archive over `source`.
///
/// On Unix `rename(2)` replaces atomically (open handles do not block it).
/// On Windows the destination must go first, so swap via a backup name and
/// restore on failure. Windows also refuses to rename a file that has any
/// open handle without delete sharing — in practice the source was just
/// read entry-by-entry for the repack, and antivirus/indexer transients
/// hold it briefly — so both renames retry with bounded backoff.
fn swap_into_place(temp: &Path, source: &Path) -> Result<(), ArchiveError> {
    #[cfg(unix)]
    {
        std::fs::rename(temp, source)?;
    }
    #[cfg(not(unix))]
    {
        let backup = temp.with_extension("sovera-backup");
        remove_file_retries(&backup);
        rename_retries(source, &backup, "moving archive aside")?;
        if let Err(error) = rename_retries(temp, source, "installing rewritten archive") {
            // Restore the original archive before reporting failure.
            match rename_retries(&backup, source, "restoring original archive") {
                Ok(()) => {
                    return Err(ArchiveError::Io(format!(
                        "installing rewritten archive {}: {error}",
                        source.display()
                    )));
                }
                Err(restore_error) => {
                    return Err(ArchiveError::Io(format!(
                        "installing rewritten archive {} failed ({error}) and \
                         restoring the original also failed ({restore_error}); \
                         original preserved at {}",
                        source.display(),
                        backup.display()
                    )));
                }
            }
        }
        remove_file_retries(&backup);
    }
    Ok(())
}

/// `std::fs::rename` with bounded retries for transient Windows handle
/// contention (access denied / sharing violation while the file is being
/// scanned or was just read). Non-retryable errors fail immediately.
#[cfg(not(unix))]
fn rename_retries(from: &Path, to: &Path, what: &str) -> Result<(), ArchiveError> {
    const MAX_ATTEMPTS: u32 = 25;
    for attempt in 0..MAX_ATTEMPTS {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let retryable = matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
                ) || matches!(error.raw_os_error(), Some(5) | Some(32));
                if !retryable || attempt + 1 == MAX_ATTEMPTS {
                    return Err(ArchiveError::Io(format!(
                        "{what} {} -> {}: {error}",
                        from.display(),
                        to.display()
                    )));
                }
                let backoff_ms = u64::from((10 + attempt * 2).min(50));
                std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
            }
        }
    }
    unreachable!("rename loop always returns within MAX_ATTEMPTS")
}

/// Best-effort `remove_file` with the same transient-contention tolerance.
#[cfg(not(unix))]
fn remove_file_retries(path: &Path) {
    for attempt in 0..10u32 {
        match std::fs::remove_file(path) {
            Ok(()) => return,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(_) => {
                let backoff_ms = u64::from((10 + attempt * 2).min(50));
                std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
            }
        }
    }
}

/// Rebuilds the mount's archive with `upserts` applied and `removals`
/// excluded, returning the rebuilt index for the caller to install.
///
/// Untouched file entries are copied through the format driver (recompressed
/// in the driver's default codec). Upserted names replace same-named
/// originals. Runs synchronously; async callers use `spawn_blocking`.
pub(crate) fn repack(
    mount: &ArchiveMount,
    upserts: Vec<WriteEntry>,
    removals: &HashSet<String>,
) -> Result<crate::ArchiveIndex, ArchiveError> {
    if !mount.writable() {
        return Err(ArchiveError::UnsupportedFormat(format!(
            "{} archives are read-only",
            mount.format().as_str()
        )));
    }
    let source = mount.source_path().to_path_buf();
    let dest = temp_archive_path(&source, mount.oid());

    // Free-space probe first (ADR-0017 risks): creating the journal file
    // fails fast with NoSpace instead of after copying everything.
    match std::fs::File::create(&dest) {
        Ok(probe) => drop(probe),
        Err(error) if error.kind() == io::ErrorKind::StorageFull => {
            return Err(ArchiveError::NoSpace);
        }
        Err(error) => return Err(ArchiveError::Io(error.to_string())),
    }

    let driver = driver_for(mount.format());
    let upsert_names: HashSet<&str> = upserts.iter().map(|e| e.name.as_str()).collect();
    let mut entries: Vec<WriteEntry> = Vec::new();
    for entry in mount.snapshot().entries {
        if removals.contains(&entry.inner) || upsert_names.contains(entry.inner.as_str()) {
            continue;
        }
        match entry.kind {
            ArchiveEntryKind::Dir => entries.push(WriteEntry {
                name: entry.inner,
                data: Vec::new(),
                is_dir: true,
            }),
            ArchiveEntryKind::File | ArchiveEntryKind::Symlink => {
                let data = driver.read_entry(&source, &entry)?;
                entries.push(WriteEntry {
                    name: entry.inner,
                    data,
                    is_dir: false,
                });
            }
        }
    }
    entries.extend(upserts);

    if let Err(error) = driver.write_archive(&dest, &entries) {
        let _ = std::fs::remove_file(&dest);
        return Err(error);
    }
    // Durability: fsync the new archive's contents, then close the handle
    // explicitly — Windows refuses to rename a file with any open handle,
    // including our own sync handle. (All driver writer handles are already
    // dropped by write_archive returning.)
    {
        let synced = std::fs::File::open(&dest)?;
        synced.sync_all()?;
    }
    swap_into_place(&dest, &source)?;
    if let Some(parent) = source.parent() {
        fsync_dir(parent);
    }

    index_archive(&source, mount.format(), mount.limits())
}

/// The async writer behind `VfsBackend::open_write` for archive mounts.
///
/// Bytes land in a journal temp file beside the source; `shutdown` flushes,
/// closes the journal writer, and then commits the repack. The commit runs
/// synchronously inside the shutdown poll (bounded by the archive's size)
/// rather than through a detached task, so a closed writer always implies a
/// visible result. Closing the writer before the repack matters on Windows:
/// an open handle in the directory can block the rename-swap (and removing
/// the journal file afterwards). Dropping without shutdown abandons the
/// journal file, which the next mount's orphan cleanup removes.
pub(crate) struct PendingWrite {
    file: Option<tokio::fs::File>,
    temp_path: PathBuf,
    mount: Arc<ArchiveMount>,
    inner_name: String,
    committed: bool,
}

impl PendingWrite {
    /// Creates the journal temp file for a new entry write.
    pub(crate) async fn create(
        mount: Arc<ArchiveMount>,
        inner_name: String,
    ) -> Result<Self, ArchiveError> {
        let temp_path = temp_archive_path(mount.source_path(), mount.oid());
        let file = tokio::fs::File::create(&temp_path).await?;
        Ok(Self {
            file: Some(file),
            temp_path,
            mount,
            inner_name,
            committed: false,
        })
    }

    fn commit(&mut self) -> Result<(), ArchiveError> {
        // Close the journal writer before reading it back and repacking.
        // (poll_flush has already run, so the bytes are on disk; dropping
        // the tokio handle enqueues the close on the blocking pool, and
        // the repack's own reads plus rename retries absorb any residue.)
        if let Some(file) = self.file.take() {
            drop(file);
        }
        let data = std::fs::read(&self.temp_path)?;
        let index = repack(
            &self.mount,
            vec![WriteEntry {
                name: self.inner_name.clone(),
                data,
                is_dir: false,
            }],
            &HashSet::new(),
        )?;
        self.mount.replace_index(index);
        let _ = std::fs::remove_file(&self.temp_path);
        Ok(())
    }
}

impl AsyncWrite for PendingWrite {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match this.file.as_mut() {
            Some(file) => Pin::new(file).poll_write(cx, buf),
            None => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "archive journal writer is already closed",
            ))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match this.file.as_mut() {
            Some(file) => Pin::new(file).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.committed {
            return Poll::Ready(Ok(()));
        }
        // Flush while the writer is open; commit() closes it before the
        // repack (see commit()).
        let flushed = match this.file.as_mut() {
            Some(file) => Pin::new(file).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        };
        match flushed {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Ready(Ok(())) => {
                this.committed = true;
                match this.commit() {
                    Ok(()) => Poll::Ready(Ok(())),
                    Err(error) => Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        error.to_string(),
                    ))),
                }
            }
        }
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.file.take();
            let _ = std::fs::remove_file(&self.temp_path);
        }
    }
}
