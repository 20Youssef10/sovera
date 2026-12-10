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
use std::io::{self, Write};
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

/// Wraps a raw I/O error with the operation and path that produced it, so
/// bundle-level failures (probe create, journal read, fsync, …) name the
/// exact callsite instead of surfacing a bare "Access is denied".
fn io_context(op: &str, path: &Path, error: io::Error) -> ArchiveError {
    let detail = format!("{op} {}: {error}", path.display());
    match error.kind() {
        io::ErrorKind::NotFound => ArchiveError::NotFound(detail),
        io::ErrorKind::StorageFull => ArchiveError::NoSpace,
        _ => ArchiveError::Io(detail),
    }
}

/// Adds operation/path context to a driver [`ArchiveError`], preserving its
/// variant (only the free-form variants gain the prefix).
fn with_context(op: &str, path: &Path, error: ArchiveError) -> ArchiveError {
    match error {
        ArchiveError::Io(detail) => ArchiveError::Io(format!("{op} {}: {detail}", path.display())),
        ArchiveError::NotFound(detail) => {
            ArchiveError::NotFound(format!("{op} {}: {detail}", path.display()))
        }
        other => other,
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
        std::fs::rename(temp, source)
            .map_err(|error| io_context("installing rewritten archive", source, error))?;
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
/// scanned or was just read). Budget is ~5s total (60 attempts, backoff
/// 10ms growing to 100ms) because CI Defender contention on a just-read
/// source can exceed a shorter window. Non-retryable errors fail at once.
#[cfg(not(unix))]
fn rename_retries(from: &Path, to: &Path, what: &str) -> Result<(), ArchiveError> {
    const MAX_ATTEMPTS: u32 = 60;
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
                let backoff_ms = u64::from((10 + attempt * 2).min(100));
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
/// excluded, installing the rebuilt index itself before returning it.
///
/// The mount write lock is held across snapshot, swap and index install
/// so concurrent repacks cannot lose updates or install an index
/// describing the wrong archive (audit H-5), and the source stamp is
/// verified first so an externally replaced archive fails loudly
/// (audit M-29). If reindexing fails after the swap, the stamp is
/// invalidated: the write has committed on disk, but subsequent reads
/// fail until remount instead of serving the stale index (audit M-5).
///
/// Untouched file entries are copied through the format driver
/// (recompressed in the driver's default codec), each read bounded by
/// the per-entry cap. Upserted names replace same-named originals. Runs
/// synchronously; async callers use `spawn_blocking`.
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
    // Held until return: serialises snapshot -> swap -> reindex ->
    // install against other repacks of this mount.
    let _write_guard = mount.lock_writes();
    mount.verify_source_unchanged()?;
    let source = mount.source_path().to_path_buf();
    let dest = temp_archive_path(&source, mount.oid());

    // Free-space probe first (ADR-0017 risks): creating the journal file
    // fails fast with NoSpace instead of after copying everything.
    // create_new refuses a pre-planted symlink at the predictable temp
    // name; the probe is then removed so the driver's own create_new
    // output create is the exclusive one (audit M-4).
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)
    {
        Ok(probe) => drop(probe),
        Err(error) if error.kind() == io::ErrorKind::StorageFull => {
            return Err(ArchiveError::NoSpace);
        }
        Err(error) => return Err(io_context("create repack temp", &dest, error)),
    }
    let _ = std::fs::remove_file(&dest);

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
                // Each read_entry opens and drops its own source handle(s)
                // before returning, so no source reader is alive when the
                // swap runs below.
                let data = driver
                    .read_entry(&source, &entry, mount.limits().max_entry_bytes)
                    .map_err(|error| {
                        with_context(
                            &format!("read entry `{}` from", entry.inner),
                            &source,
                            error,
                        )
                    })?;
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
        return Err(with_context("write repack archive", &dest, error));
    }
    // Durability: fsync the new archive's contents, then close the handle
    // explicitly — Windows refuses to rename a file with any open handle,
    // including our own sync handle. (All driver writer handles are already
    // dropped by write_archive returning: each driver's finish() consumes
    // its writer and the returned handle is dropped before we get here.)
    // The fsync handle must be opened read+write: sync_all() maps to
    // FlushFileBuffers, which returns ERROR_ACCESS_DENIED on a read-only
    // handle on Windows.
    {
        let synced = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&dest)
            .map_err(|error| io_context("open repack archive for fsync", &dest, error))?;
        synced
            .sync_all()
            .map_err(|error| io_context("fsync repack archive", &dest, error))?;
    }
    swap_into_place(&dest, &source)?;
    if let Some(parent) = source.parent() {
        fsync_dir(parent);
    }

    match index_archive(&source, mount.format(), mount.limits()) {
        Ok(index) => {
            mount.replace_index(index.clone());
            Ok(index)
        }
        Err(error) => {
            mount.invalidate_source_stamp();
            Err(with_context("index rewritten archive", &source, error))
        }
    }
}

/// The async writer behind `VfsBackend::open_write` for archive mounts.
///
/// Bytes land in a journal temp file beside the source; `shutdown` flushes,
/// closes the journal writer, and then commits the repack. The commit runs
/// synchronously inside the shutdown poll (bounded by the archive's size)
/// rather than through a detached task, so a closed writer always implies a
/// visible result. Closing the writer before the repack matters on Windows:
/// an open handle in the directory can block the rename-swap (and removing
/// the journal file afterwards).
///
/// The journal is held as a plain `std::fs::File`, not `tokio::fs::File`:
/// dropping a tokio fs handle only *enqueues* the close on the blocking
/// pool, which raced the subsequent read/rename steps on Windows. A std
/// handle writes synchronously in `poll_write` (same bounded-poll tradeoff
/// as the commit itself) and closes synchronously on drop, so by the time
/// the repack runs no journal handle exists. Dropping without shutdown
/// abandons the journal file, which the next mount's orphan cleanup removes.
pub(crate) struct PendingWrite {
    file: Option<std::fs::File>,
    temp_path: PathBuf,
    mount: Arc<ArchiveMount>,
    inner_name: String,
    committed: bool,
}

/// Reads a journal temp file, refusing to accumulate more than
/// `max_bytes` (the caller derives the budget from the per-entry and
/// total caps before the file is read).
fn read_journal_capped(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ArchiveError> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)
        .map_err(|error| io_context("read journal temp", path, error))?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let n = file
            .read(&mut chunk)
            .map_err(|error| io_context("read journal temp", path, error))?;
        if n == 0 {
            break;
        }
        if data.len() as u64 + n as u64 > max_bytes {
            return Err(ArchiveError::BombLimit(format!(
                "written entry in {} exceeds the limit of {max_bytes} bytes",
                path.display()
            )));
        }
        data.extend_from_slice(&chunk[..n]);
    }
    Ok(data)
}

impl PendingWrite {
    /// Creates the journal temp file for a new entry write.
    ///
    /// The create itself is one synchronous syscall done inline; the async
    /// signature is kept for the backend call site.
    pub(crate) async fn create(
        mount: Arc<ArchiveMount>,
        inner_name: String,
    ) -> Result<Self, ArchiveError> {
        let temp_path = temp_archive_path(mount.source_path(), mount.oid());
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|error| io_context("create journal temp", &temp_path, error))?;
        Ok(Self {
            file: Some(file),
            temp_path,
            mount,
            inner_name,
            committed: false,
        })
    }

    fn commit(&mut self) -> Result<(), ArchiveError> {
        // Sync and *really* close the journal writer before reading it back
        // and repacking: std File drop closes the handle synchronously, so
        // no journal handle survives into the rename-swap.
        if let Some(file) = self.file.take() {
            file.sync_all()
                .map_err(|error| io_context("sync journal temp", &self.temp_path, error))?;
            drop(file);
        }
        // Budget the journal read from the mount caps before reading:
        // the new entry must fit the per-entry cap and keep the archive
        // total under its cap (net of any entry it replaces).
        let limits = self.mount.limits().clone();
        let snapshot = self.mount.snapshot();
        let replaced = snapshot
            .lookup(&self.inner_name)
            .map(|entry| entry.size)
            .unwrap_or(0);
        let budget = limits
            .max_total_uncompressed_bytes
            .saturating_sub(snapshot.total_uncompressed().saturating_sub(replaced))
            .min(limits.max_entry_bytes);
        let data = read_journal_capped(&self.temp_path, budget)?;
        // repack installs the rebuilt index under the write lock.
        repack(
            &self.mount,
            vec![WriteEntry {
                name: self.inner_name.clone(),
                data,
                is_dir: false,
            }],
            &HashSet::new(),
        )?;
        let _ = std::fs::remove_file(&self.temp_path);
        Ok(())
    }
}

impl AsyncWrite for PendingWrite {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match this.file.as_mut() {
            // Synchronous write on the journal handle (see struct docs).
            Some(file) => Poll::Ready(file.write(buf)),
            None => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "archive journal writer is already closed",
            ))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match this.file.as_mut() {
            Some(file) => Poll::Ready(file.flush()),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.committed {
            return Poll::Ready(Ok(()));
        }
        if let Some(file) = this.file.as_mut()
            && let Err(error) = file.flush()
        {
            return Poll::Ready(Err(error));
        }
        // commit() syncs and synchronously closes the journal writer before
        // reading it back and running the repack (see commit()). Only a
        // successful commit marks the writer committed: a failed commit
        // must stay retryable rather than report success on the next
        // shutdown poll (audit M-6).
        match this.commit() {
            Ok(()) => {
                this.committed = true;
                Poll::Ready(Ok(()))
            }
            Err(error) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                error.to_string(),
            ))),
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
