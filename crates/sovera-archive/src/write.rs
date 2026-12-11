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
//! an orphan `*.sovera-tmp-*` file that the next mount deletes. The repack
//! temp probe only proves the temp file can be created beside the source:
//! the standard library offers no portable free-space query
//! (`std::fs::metadata` reports file metadata, not filesystem capacity)
//! and no platform dependency is taken for one, so available bytes are
//! *not* verified against the source size up front (audit M-4). A short
//! filesystem surfaces as [`ArchiveError::NoSpace`] while the replacement
//! archive is being written, before the swap, leaving the source intact.
//!
//! `RemoveMode::Trash` and `Permanent` both repack-exclude the entry: an
//! archive has no recycle bin. Renames and copies are repacks too.
//! Untouched entries keep their recorded modification time and POSIX mode
//! where the driver reports them, and link entries are rewritten as links
//! where the format can represent them: tar writes symlink/hardlink
//! records (targets already recorded at index time), zip writes symlink
//! entries (target converted from recorded bytes; hard links have no zip
//! representation and become regular files). 7z rewrites entries with
//! driver defaults (no mtime/mode/link metadata is surfaced there);
//! read-only formats never reach this module (audit M-23).
//!
//! Repack residual (audits H-7/M-7, deliberately not fixed here): a repack
//! still materialises every untouched entry into a `Vec<WriteEntry>`
//! before writing (peak memory ≈ total uncompressed size, now bounded by
//! the mount per-entry/total caps rather than unbounded), and tar repacks
//! re-scan the source per entry, which is quadratic CPU on compressed
//! tars. A single-pass streaming repack needs a new per-driver streaming
//! write API, which is a larger redesign than this hardening slice.

use std::collections::HashSet;
use std::future::Future as _;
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
/// (empty for directories and links).
#[derive(Debug, Clone)]
pub(crate) struct WriteEntry {
    /// Normalised inner path.
    pub name: String,
    /// Full uncompressed content.
    pub data: Vec<u8>,
    /// Whether this is a directory entry.
    pub is_dir: bool,
    /// Original modification time (Unix seconds) to restore on rewrite,
    /// when the source entry reported one; `None` asks the driver for
    /// its default (audit M-23).
    pub modified: Option<i64>,
    /// POSIX mode bits to restore on rewrite, when known; `None` keeps
    /// the driver's default permissions.
    pub mode: Option<u32>,
    /// Link target for symlink/hardlink entries to be written as links;
    /// `None` writes a regular file (or directory) with `data`.
    pub link_target: Option<String>,
    /// Whether a link entry is a hard link rather than a symbolic link.
    pub link_is_hard: bool,
}

/// Interprets recorded entry bytes as a link target (zip stores symlink
/// targets as entry content): the bytes must be non-empty valid UTF-8.
pub(crate) fn link_target_from_bytes(data: &[u8]) -> Option<String> {
    String::from_utf8(data.to_vec())
        .ok()
        .filter(|target| !target.is_empty())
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

    // Temp-create probe first: creating the file fails fast if the
    // directory is unwritable (and with NoSpace on a metadata-full
    // filesystem) instead of after copying everything. This does *not*
    // verify available bytes against the source size — std has no
    // portable free-space query and no platform dependency is taken for
    // one (audit M-4); a short filesystem fails as NoSpace during
    // write_archive below, before any swap. create_new refuses a
    // pre-planted symlink at the predictable temp name; the probe is
    // then removed so the driver's own create_new output create is the
    // exclusive one.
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
                modified: entry.modified,
                mode: entry.mode,
                link_target: None,
                link_is_hard: false,
            }),
            ArchiveEntryKind::File => {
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
                    modified: entry.modified,
                    mode: entry.mode,
                    link_target: None,
                    link_is_hard: false,
                });
            }
            ArchiveEntryKind::Symlink => {
                // Preserve the link where the indexed entry recorded its
                // target (tar); where it did not (zip stores targets as
                // entry bytes), convert the recorded bytes when they are
                // a usable target, else keep the previous behaviour of
                // copying the recorded bytes as a regular file (audit M-23).
                if let Some(target) = entry.link_target.clone() {
                    entries.push(WriteEntry {
                        name: entry.inner,
                        data: Vec::new(),
                        is_dir: false,
                        modified: entry.modified,
                        mode: entry.mode,
                        link_target: Some(target),
                        link_is_hard: entry.link_is_hard,
                    });
                } else {
                    let data = driver
                        .read_entry(&source, &entry, mount.limits().max_entry_bytes)
                        .map_err(|error| {
                            with_context(
                                &format!("read entry `{}` from", entry.inner),
                                &source,
                                error,
                            )
                        })?;
                    let (data, link_target) = match link_target_from_bytes(&data) {
                        Some(target) => (Vec::new(), Some(target)),
                        None => (data, None),
                    };
                    entries.push(WriteEntry {
                        name: entry.inner,
                        data,
                        is_dir: false,
                        modified: entry.modified,
                        mode: entry.mode,
                        link_target,
                        link_is_hard: false,
                    });
                }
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
/// Bytes land in a journal temp file beside the source; `shutdown` flushes
/// and then commits the repack on the blocking pool: the first shutdown
/// poll spawns the commit with `spawn_blocking` and later polls drive its
/// join handle, returning `Pending` in between, so no async executor
/// thread ever runs the repack (audit H-8 — `VfsBackend::open_write`
/// offers no other commit hook; `AsyncWrite::poll_shutdown` driving the
/// handle is that path). The commit task syncs and closes the journal
/// writer before reading it back and repacking: closing before the repack
/// matters on Windows, where an open handle in the directory can block
/// the rename-swap (and removing the journal file afterwards). Dropping
/// the writer while a commit is in flight detaches the task, which runs
/// the repack to completion; dropping it after a *failed* commit renames
/// the retained journal to a `.sovera-recovery-` sibling (see
/// `recovery_path`) instead of deleting it, and retrying `shutdown`
/// re-attempts the commit from the same journal.
///
/// The journal is held as a plain `std::fs::File`, not `tokio::fs::File`:
/// dropping a tokio fs handle only *enqueues* the close on the blocking
/// pool, which raced the subsequent read/rename steps on Windows. A std
/// handle writes synchronously in `poll_write` (a bounded-poll tradeoff
/// for individual writes; the commit itself no longer runs in a poll, and
/// the handle is moved into the commit task and closed there). Dropping
/// without any shutdown attempt abandons the journal file, which the next
/// mount's orphan cleanup removes.
pub(crate) struct PendingWrite {
    file: Option<std::fs::File>,
    temp_path: PathBuf,
    mount: Arc<ArchiveMount>,
    inner_name: String,
    committed: bool,
    /// In-flight commit task, driven by `poll_shutdown`.
    commit_handle: Option<tokio::task::JoinHandle<Result<(), ArchiveError>>>,
    /// Whether a commit attempt has failed (journal retained; `Drop`
    /// renames it for recovery instead of deleting it).
    commit_failed: bool,
}

/// Reads a journal temp file, refusing to accumulate more than
/// `max_bytes` (the caller derives the budget from the per-entry and
/// total caps before the file is read).
fn read_journal_capped(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ArchiveError> {
    use std::io::Read as _;
    let mut file =
        std::fs::File::open(path).map_err(|error| io_context("read journal temp", path, error))?;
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

/// Path a failed commit's journal is renamed to on drop: the
/// `.sovera-tmp-` marker becomes `.sovera-recovery-`, so the next mount's
/// orphan cleanup (which matches the tmp prefix for that source) leaves
/// the recoverable journal beside the archive instead of deleting it.
fn recovery_path(temp_path: &Path) -> PathBuf {
    let file_name = temp_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "journal".to_owned());
    let renamed = file_name.replace(".sovera-tmp-", ".sovera-recovery-");
    match temp_path.parent() {
        Some(parent) => parent.join(renamed),
        None => PathBuf::from(renamed),
    }
}

/// The blocking half of a [`PendingWrite`] commit: sync and close the
/// journal writer, budget-read the journal, repack, and remove the
/// journal on success. On failure the journal temp is left in place so a
/// retried shutdown can re-attempt the commit from the same bytes.
fn commit_journal(
    mount: Arc<ArchiveMount>,
    journal: Option<std::fs::File>,
    temp_path: &Path,
    inner_name: &str,
) -> Result<(), ArchiveError> {
    // Sync and *really* close the journal writer before reading it back
    // and repacking: std File drop closes the handle synchronously, so
    // no journal handle survives into the rename-swap.
    if let Some(file) = journal {
        file.sync_all()
            .map_err(|error| io_context("sync journal temp", temp_path, error))?;
        drop(file);
    }
    // Budget the journal read from the mount caps before reading: the
    // new entry must fit the per-entry cap and keep the archive total
    // under its cap (net of any entry it replaces).
    let limits = mount.limits().clone();
    let snapshot = mount.snapshot();
    let replaced = snapshot
        .lookup(inner_name)
        .map(|entry| entry.size)
        .unwrap_or(0);
    let budget = limits
        .max_total_uncompressed_bytes
        .saturating_sub(snapshot.total_uncompressed().saturating_sub(replaced))
        .min(limits.max_entry_bytes);
    let data = read_journal_capped(temp_path, budget)?;
    // repack installs the rebuilt index under the write lock. A brand-new
    // entry carries no recorded mtime/mode, so the driver defaults apply.
    repack(
        &mount,
        vec![WriteEntry {
            name: inner_name.to_owned(),
            data,
            is_dir: false,
            modified: None,
            mode: None,
            link_target: None,
            link_is_hard: false,
        }],
        &HashSet::new(),
    )?;
    let _ = std::fs::remove_file(temp_path);
    Ok(())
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
            commit_handle: None,
            commit_failed: false,
        })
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

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.committed {
            return Poll::Ready(Ok(()));
        }
        if let Some(file) = this.file.as_mut()
            && let Err(error) = file.flush()
        {
            return Poll::Ready(Err(error));
        }
        // First shutdown poll spawns the commit on the blocking pool
        // (moving the journal handle with it); later polls drive the
        // join handle. The repack itself never runs in this poll
        // (audit H-8). Only a successful commit marks the writer
        // committed: a failed commit surfaces its error, retains the
        // journal, and a retried shutdown re-attempts from it (audit M-6).
        if this.commit_handle.is_none() {
            let mount = Arc::clone(&this.mount);
            let journal = this.file.take();
            let temp_path = this.temp_path.clone();
            let inner_name = this.inner_name.clone();
            this.commit_handle = Some(tokio::task::spawn_blocking(move || {
                commit_journal(mount, journal, &temp_path, &inner_name)
            }));
        }
        let outcome = {
            let Some(handle) = this.commit_handle.as_mut() else {
                return Poll::Pending;
            };
            Pin::new(handle).poll(cx)
        };
        match outcome {
            Poll::Ready(Ok(Ok(()))) => {
                this.commit_handle = None;
                this.committed = true;
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Ok(Err(error))) => {
                this.commit_handle = None;
                this.commit_failed = true;
                Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{error}; journal retained at {} for retry",
                        this.temp_path.display()
                    ),
                )))
            }
            Poll::Ready(Err(join_error)) => {
                this.commit_handle = None;
                this.commit_failed = true;
                Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "commit task failed: {join_error}; journal retained at {} for retry",
                        this.temp_path.display()
                    ),
                )))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let _ = self.file.take();
        if self.commit_handle.is_some() {
            // Commit still running on the blocking pool (detached by
            // dropping the handle): it owns the journal now — removes
            // it on success, leaves it in place on failure.
            return;
        }
        if self.commit_failed {
            // Failed commit: keep the journal recoverable beside the
            // source under a name the orphan cleanup does not match.
            let _ = std::fs::rename(&self.temp_path, recovery_path(&self.temp_path));
            return;
        }
        // Never shut down: abandon the partial journal write.
        let _ = std::fs::remove_file(&self.temp_path);
    }
}

#[cfg(test)]
mod tests {
    use super::recovery_path;
    use std::path::Path;

    #[test]
    fn recovery_path_escapes_the_orphan_cleanup_prefix() {
        let temp = Path::new("/tmp/pack.zip.sovera-tmp-deadbeef-42-0");
        let recovery = recovery_path(temp);
        assert_eq!(
            recovery.file_name().expect("file name").to_string_lossy(),
            "pack.zip.sovera-recovery-deadbeef-42-0"
        );
        assert_eq!(
            recovery.parent().expect("parent"),
            temp.parent().expect("parent")
        );
        // The renamed journal no longer carries the tmp marker prefix a
        // mount's orphan cleanup matches for this source.
        assert!(
            !recovery
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .starts_with("pack.zip.sovera-tmp-")
        );
    }
}
