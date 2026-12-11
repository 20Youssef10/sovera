// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Bounded, cancellable bulk transfers.
//!
//! [`TransferManager`] runs one task per file but admits at most `workers`
//! tasks at a time using a [`Semaphore`]. Each task emits progress over an
//! in-memory channel; the calling face receives a single, ordered callback
//! stream without needing `'static` closures or its own event loop.
//!
//! Cancellation is checked *between* files, never in the middle of a backend
//! copy. That means a cancelled transfer leaves no partial file of its own: a
//! file is either fully copied by the backend or not started at all. Backends
//! that implement resumable or temporary-file writes keep their own policy.
//!
//! Every successful copy is verified by comparing the destination size from
//! [`VfsBackend::metadata`] against the source size. A mismatch is counted as
//! a failure in [`TransferReport::failed`] even though the backend reported
//! success.
//!
//! # Backend resolution (M4, generalised in Wave 2)
//!
//! The default manager ([`TransferManager::new`]) is local-only as in
//! M4: a SAF root or any other non-local source or destination is
//! rejected by [`Self::copy_many`] up front with
//! [`VfsError::Unsupported`] (wrapped in [`CoreError::Vfs`]); it is
//! never attempted as a local path. Managers built with
//! [`TransferManager::with_backend`] or
//! [`TransferManager::with_mounts`] resolve each file's source and
//! destination through the injected backend/mount table instead;
//! a mount table that cannot resolve an operand refuses the whole
//! transfer up front, and cross-backend copies fail per file (the
//! destination backend cannot read a foreign source path).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sovera_vfs::{ConflictPolicy, VfsBackend, VfsError, VfsPath};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use crate::CoreError;
use crate::hooks::{OpContext, OpHook, after_op_all, before_transfer_all};
use crate::is_non_local_path;
use crate::mount::{BackendResolver, MountTable};
use crate::ops::resolve_target;

/// A snapshot of a transfer in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferProgress {
    /// Bytes verified as written so far.
    pub bytes: u64,
    /// Sum of the source sizes known before the transfer started.
    pub total: u64,
    /// Files that have finished, including skipped, failed and cancelled ones.
    pub files_done: usize,
    /// Total number of files submitted.
    pub files_total: usize,
}

/// The result of a completed transfer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferReport {
    /// Bytes verified as written.
    pub bytes: u64,
    /// Number of files copied and verified successfully.
    pub files: usize,
    /// Human-readable descriptions of failed or mismatched files.
    pub failed: Vec<String>,
    /// Denials, timeouts and panics from `after_op` hooks run after the
    /// transfer. Empty when no hooks are registered.
    pub hook_warnings: Vec<String>,
}

/// Runs bulk copies with bounded parallelism and cooperative cancellation.
#[derive(Clone)]
pub struct TransferManager {
    resolver: BackendResolver,
    workers: usize,
    cancelled: Arc<AtomicBool>,
    hooks: Arc<Vec<Arc<dyn OpHook>>>,
}

impl std::fmt::Debug for TransferManager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TransferManager")
            .field("workers", &self.workers)
            .field("cancelled", &self.cancelled.load(Ordering::SeqCst))
            .field("hooks", &self.hooks.len())
            .finish()
    }
}

impl Default for TransferManager {
    fn default() -> Self {
        Self::new(1)
    }
}

impl TransferManager {
    /// Creates a manager with `workers` concurrent file tasks.
    ///
    /// Values below one are clamped to one, so the constructor is infallible.
    /// The default manager is local-only (see the module docs).
    pub fn new(workers: usize) -> Self {
        Self {
            resolver: BackendResolver::local(),
            workers: workers.max(1),
            cancelled: Arc::new(AtomicBool::new(false)),
            hooks: Arc::new(Vec::new()),
        }
    }

    /// Creates a manager with `workers` concurrent file tasks that runs
    /// every copy on the injected `backend` (see
    /// [`OpsEngine::with_backend`](crate::ops::OpsEngine::with_backend)
    /// for the same shape on the operations engine).
    pub fn with_backend(workers: usize, backend: Arc<dyn VfsBackend>) -> Self {
        Self {
            resolver: BackendResolver::Single(backend),
            workers: workers.max(1),
            cancelled: Arc::new(AtomicBool::new(false)),
            hooks: Arc::new(Vec::new()),
        }
    }

    /// Creates a manager with `workers` concurrent file tasks that
    /// resolves each file's source and destination backends through
    /// `mounts`.
    pub fn with_mounts(workers: usize, mounts: MountTable) -> Self {
        Self {
            resolver: BackendResolver::Mounts(mounts),
            workers: workers.max(1),
            cancelled: Arc::new(AtomicBool::new(false)),
            hooks: Arc::new(Vec::new()),
        }
    }

    /// Replaces the registered transfer hooks (empty by default).
    ///
    /// With hooks set, [`Self::copy_many`] calls `before_transfer` for every
    /// file before starting any copy: a denial, panic or budget timeout
    /// (500 ms, see [`crate::hooks`]) aborts the whole transfer
    /// fail-closed. After a completed transfer, `after_op` runs per file
    /// and its failures land in [`TransferReport::hook_warnings`]. With no
    /// hooks set, behaviour is unchanged.
    pub fn set_hooks(&mut self, hooks: Vec<Arc<dyn OpHook>>) {
        self.hooks = Arc::new(hooks);
    }

    /// Requests cancellation of all in-flight and future transfers.
    ///
    /// Cancellation is sticky: construct a new manager to start a fresh
    /// transfer after cancelling this one.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Returns `true` after [`Self::cancel`] has been called.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Copies `pairs` and reports progress through `on_progress`.
    ///
    /// Progress is emitted at least once per started file and once more when
    /// cancellation is observed. The callback runs on the task that drives the
    /// transfer, so it should be cheap and must not block.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Cancelled`] when cancellation was requested before
    /// or during the transfer. Storage failures are per-file and collected in
    /// [`TransferReport::failed`] instead. Returns [`CoreError::Vfs`] wrapping
    /// [`VfsError::Unsupported`] when the default local-only manager sees a
    /// SAF or otherwise non-local path, or when a mount-table manager
    /// cannot resolve some operand; no task is spawned in those cases.
    /// Likewise, when hooks are set, a `before_transfer` denial, panic or
    /// budget timeout aborts the transfer before any file is copied, with
    /// the reason in the error message.
    pub async fn copy_many<F>(
        &self,
        pairs: Vec<(VfsPath, VfsPath, ConflictPolicy)>,
        on_progress: F,
    ) -> Result<TransferReport, CoreError>
    where
        F: Fn(TransferProgress) + Send + Sync,
    {
        if self.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        if self.resolver.is_local_only() {
            for (src, dst, _) in &pairs {
                for path in [src, dst] {
                    if is_non_local_path(path) {
                        return Err(CoreError::Vfs(VfsError::Unsupported(format!(
                            "{path}: transfer manager is local-only in M4; SAF roots are not supported"
                        ))));
                    }
                }
            }
        } else {
            // Mount-table managers refuse the whole transfer up front
            // when an operand does not resolve; single-backend
            // managers always resolve and report per-file instead.
            self.resolver
                .ensure_resolvable(pairs.iter().flat_map(|(src, dst, _)| [src, dst]))
                .map_err(CoreError::Vfs)?;
        }

        // Hook gate: every file is vetted before any copy starts, so a
        // denial aborts the whole transfer with nothing written.
        let hook_pairs: Vec<(VfsPath, VfsPath)> = pairs
            .iter()
            .map(|(src, dst, _)| (src.clone(), dst.clone()))
            .collect();
        if !self.hooks.is_empty() {
            for (src, dst) in &hook_pairs {
                if let Err(reason) = before_transfer_all(&self.hooks, src, dst).await {
                    return Err(CoreError::Vfs(VfsError::Unsupported(format!(
                        "hook denied transfer {src} -> {dst}: {reason}"
                    ))));
                }
            }
        }

        let files_total = pairs.len();
        let mut total = 0u64;
        for (src, _, _) in &pairs {
            if let Ok(backend) = self.resolver.backend_for(src)
                && let Ok(entry) = backend.metadata(src).await
            {
                total = total.saturating_add(entry.size);
            }
        }

        let emit = |bytes: u64, files_done: usize| {
            on_progress(TransferProgress {
                bytes,
                total,
                files_done,
                files_total,
            });
        };

        let semaphore = Arc::new(Semaphore::new(self.workers));
        let (sender, mut receiver) = mpsc::unbounded_channel::<ProgressEvent>();
        let mut tasks = JoinSet::new();
        let mut failed: Vec<String> = Vec::new();

        for (src, dst, policy) in pairs {
            // Resolution was pre-validated for mount tables above and
            // is infallible for local/single resolvers; a failure here
            // is recorded per file rather than panicking the transfer.
            let (src_backend, dst_backend) = match (
                self.resolver.backend_for(&src),
                self.resolver.backend_for(&dst),
            ) {
                (Ok(src_backend), Ok(dst_backend)) => (src_backend, dst_backend),
                (Err(error), _) | (_, Err(error)) => {
                    failed.push(format!("{src} -> {dst}: {error}"));
                    continue;
                }
            };
            let semaphore = Arc::clone(&semaphore);
            let cancelled = Arc::clone(&self.cancelled);
            let task_sender = sender.clone();
            tasks.spawn(async move {
                let _ = copy_one(
                    &src_backend,
                    &dst_backend,
                    &semaphore,
                    &cancelled,
                    &src,
                    &dst,
                    policy,
                    &task_sender,
                )
                .await;
            });
        }
        // With the producer handle dropped, `recv` ends once every task has
        // sent its final event and exited.
        drop(sender);

        let mut bytes = 0u64;
        let mut files_done = 0usize;
        let mut files_ok = 0usize;
        let mut cancellation_emitted = false;

        while let Some(event) = receiver.recv().await {
            match event {
                ProgressEvent::Started => emit(bytes, files_done),
                ProgressEvent::Copied(written) => {
                    bytes = bytes.saturating_add(written);
                    emit(bytes, files_done);
                }
                ProgressEvent::Finished { outcome } => {
                    files_done += 1;
                    match outcome {
                        FileOutcome::Ok => files_ok += 1,
                        FileOutcome::Failed(message) => failed.push(message),
                        FileOutcome::Cancelled => {
                            if !cancellation_emitted {
                                cancellation_emitted = true;
                                emit(bytes, files_done);
                            }
                        }
                    }
                    emit(bytes, files_done);
                }
            }
        }

        // Join every task so panics are surfaced as failures rather than being
        // silently dropped with the JoinSet.
        while let Some(joined) = tasks.join_next().await {
            if let Err(error) = joined {
                failed.push(format!("transfer task failed: {error}"));
            }
        }

        if self.is_cancelled() || cancellation_emitted {
            if !cancellation_emitted {
                emit(bytes, files_done);
            }
            return Err(CoreError::Cancelled);
        }

        // `after_op` per completed file, reusing the op context with the
        // destination as primary path. Failures are warnings only; a
        // cancelled transfer returns above and skips this notification.
        let mut hook_warnings = Vec::new();
        if !self.hooks.is_empty() {
            for (src, dst) in &hook_pairs {
                let ctx = OpContext::new("transfer", dst.clone()).with_secondary(src.clone());
                after_op_all(&self.hooks, &ctx, &mut hook_warnings).await;
            }
        }

        Ok(TransferReport {
            bytes,
            files: files_ok,
            failed,
            hook_warnings,
        })
    }
}

/// Outcome of one file task.
#[derive(Debug)]
enum FileOutcome {
    Ok,
    Failed(String),
    Cancelled,
}

/// Events sent from file tasks to the progress loop.
#[derive(Debug)]
enum ProgressEvent {
    Started,
    Copied(u64),
    Finished { outcome: FileOutcome },
}

/// Copies and verifies one file, emitting its progress events.
///
/// The source is read through `src_backend` and written (and
/// verified) through `dst_backend`; for the default local manager
/// both are the same backend.
#[allow(clippy::too_many_arguments)]
async fn copy_one(
    src_backend: &Arc<dyn VfsBackend>,
    dst_backend: &Arc<dyn VfsBackend>,
    semaphore: &Semaphore,
    cancelled: &AtomicBool,
    src: &VfsPath,
    dst: &VfsPath,
    policy: ConflictPolicy,
    sender: &mpsc::UnboundedSender<ProgressEvent>,
) {
    let permit = match semaphore.acquire().await {
        Ok(permit) => permit,
        Err(error) => {
            finish(
                sender,
                FileOutcome::Failed(format!("{src}: transfer semaphore closed: {error}")),
            );
            return;
        }
    };

    // The only cancellation point: between files, before any write begins.
    if cancelled.load(Ordering::SeqCst) {
        finish(sender, FileOutcome::Cancelled);
        drop(permit);
        return;
    }

    let _ = sender.send(ProgressEvent::Started);

    let source = match src_backend.metadata(src).await {
        Ok(entry) => entry,
        Err(error) => {
            finish(sender, FileOutcome::Failed(format!("{src}: {error}")));
            return;
        }
    };
    let target = match resolve_target(&**dst_backend, dst, policy).await {
        Ok(target) => target,
        Err(error) => {
            finish(sender, FileOutcome::Failed(format!("{dst}: {error}")));
            return;
        }
    };

    match dst_backend.copy_file(src, dst, policy).await {
        Ok(written) => match dst_backend.metadata(&target).await {
            Ok(destination) if destination.size == source.size => {
                let _ = sender.send(ProgressEvent::Copied(written));
                finish(sender, FileOutcome::Ok);
            }
            Ok(destination) => finish(
                sender,
                FileOutcome::Failed(format!(
                    "verification failed for {dst}: expected {} bytes, found {} at {target}",
                    source.size, destination.size
                )),
            ),
            Err(error) => finish(
                sender,
                FileOutcome::Failed(format!("verification failed for {dst}: {error}")),
            ),
        },
        Err(error) => finish(
            sender,
            FileOutcome::Failed(format!("{src} -> {dst}: {error}")),
        ),
    }
}

/// Sends the final event for a file.
fn finish(sender: &mpsc::UnboundedSender<ProgressEvent>, outcome: FileOutcome) {
    let _ = sender.send(ProgressEvent::Finished { outcome });
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use sovera_vfs::{ConflictPolicy, VfsError, VfsPath};

    use super::{TransferManager, TransferProgress};
    use crate::CoreError;

    #[tokio::test]
    async fn copy_many_copies_twelve_files_with_three_workers() {
        let source_dir = tempfile::tempdir().expect("source dir");
        let destination_dir = tempfile::tempdir().expect("destination dir");
        let mut pairs = Vec::new();
        for index in 0..12 {
            let name = format!("file-{index:02}.txt");
            let payload = format!("payload {index}");
            let source = source_dir.path().join(&name);
            std::fs::write(&source, payload.as_bytes()).expect("write source");
            pairs.push((
                VfsPath::local(source),
                VfsPath::local(destination_dir.path().join(&name)),
                ConflictPolicy::Overwrite,
            ));
        }
        let expected_bytes: u64 = (0..12)
            .map(|index| format!("payload {index}").len() as u64)
            .sum();

        let ticks: Arc<Mutex<Vec<TransferProgress>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&ticks);
        let manager = TransferManager::new(3);
        let report = manager
            .copy_many(pairs, |progress| {
                recorder.lock().expect("lock progress").push(progress);
            })
            .await
            .expect("copy many");

        assert!(
            report.failed.is_empty(),
            "unexpected failures: {:?}",
            report.failed
        );
        assert_eq!(report.files, 12);
        assert_eq!(report.bytes, expected_bytes);

        let observed = ticks.lock().expect("lock progress").clone();
        assert!(observed.len() >= 12, "expected at least one tick per file");
        assert_eq!(observed[0].files_total, 12);
        assert_eq!(observed[0].total, expected_bytes);
        assert!(observed.iter().any(|tick| tick.files_done == 12));
        assert!(observed.iter().any(|tick| tick.bytes == expected_bytes));

        for index in 0..12 {
            let name = format!("file-{index:02}.txt");
            let expected = format!("payload {index}");
            assert_eq!(
                std::fs::read(destination_dir.path().join(&name)).expect("read destination"),
                expected.into_bytes()
            );
        }
    }

    #[tokio::test]
    async fn cancel_from_progress_callback_stops_before_all_files() {
        let source_dir = tempfile::tempdir().expect("source dir");
        let destination_dir = tempfile::tempdir().expect("destination dir");
        let mut pairs = Vec::new();
        for index in 0..12 {
            let name = format!("cancel-{index:02}.txt");
            let source = source_dir.path().join(&name);
            std::fs::write(&source, format!("payload {index}")).expect("write source");
            pairs.push((
                VfsPath::local(source),
                VfsPath::local(destination_dir.path().join(&name)),
                ConflictPolicy::Overwrite,
            ));
        }

        let manager = TransferManager::new(3);
        let result = manager.copy_many(pairs, |_| manager.cancel()).await;
        assert!(matches!(result, Err(CoreError::Cancelled)));
        assert!(manager.is_cancelled());

        let copied = std::fs::read_dir(destination_dir.path())
            .expect("read destination")
            .count();
        assert!(
            copied < 12,
            "cancellation should stop early, got {copied} files"
        );
    }

    #[tokio::test]
    async fn missing_source_is_reported_but_other_files_are_copied() {
        let source_dir = tempfile::tempdir().expect("source dir");
        let destination_dir = tempfile::tempdir().expect("destination dir");
        let good = source_dir.path().join("good.txt");
        std::fs::write(&good, b"present").expect("write source");
        let good_destination = VfsPath::local(destination_dir.path().join("good.txt"));

        let pairs = vec![
            (
                VfsPath::local(source_dir.path().join("absent.txt")),
                VfsPath::local(destination_dir.path().join("absent.txt")),
                ConflictPolicy::Overwrite,
            ),
            (
                VfsPath::local(&good),
                good_destination.clone(),
                ConflictPolicy::Overwrite,
            ),
        ];

        let manager = TransferManager::new(2);
        let report = manager.copy_many(pairs, |_| {}).await.expect("copy many");
        assert_eq!(report.files, 1);
        assert_eq!(report.failed.len(), 1);
        assert!(report.failed[0].contains("absent.txt"));
        assert_eq!(report.bytes, b"present".len() as u64);
        assert_eq!(
            std::fs::read(good_destination.as_str()).expect("read destination"),
            b"present".to_vec()
        );
    }

    #[tokio::test]
    async fn already_cancelled_manager_rejects_a_transfer() {
        let manager = TransferManager::new(4);
        manager.cancel();
        let result = manager.copy_many(Vec::new(), |_| {}).await;
        assert!(matches!(result, Err(CoreError::Cancelled)));
    }

    #[tokio::test]
    async fn saf_destination_is_rejected_without_starting_a_transfer() {
        let source_dir = tempfile::tempdir().expect("source dir");
        let source = source_dir.path().join("file.txt");
        std::fs::write(&source, b"payload").expect("write source");
        let saf = VfsPath::saf("content://com.example.provider/tree/docs");
        let pairs = vec![(VfsPath::local(source), saf, ConflictPolicy::Overwrite)];

        let result = TransferManager::new(1).copy_many(pairs, |_| {}).await;
        assert!(
            matches!(&result, Err(CoreError::Vfs(VfsError::Unsupported(_)))),
            "expected a documented unsupported error, got {result:?}"
        );
    }

    #[tokio::test]
    async fn mounted_manager_copies_within_memory_backend() {
        use sovera_testkit::MemoryVfs;

        let mut vfs = MemoryVfs::new();
        vfs.insert_dir("/out");
        vfs.insert_file("/a.txt", b"hello");
        vfs.insert_file("/b.txt", b"world!");
        let vfs = Arc::new(vfs);
        let mounts = crate::MountTable::with_default_backend(
            Arc::clone(&vfs) as Arc<dyn sovera_vfs::VfsBackend>
        );
        let manager = TransferManager::with_mounts(2, mounts);
        let pairs = vec![
            (
                VfsPath::parse("/a.txt").expect("source a"),
                VfsPath::parse("/out/a.txt").expect("destination a"),
                ConflictPolicy::Overwrite,
            ),
            (
                VfsPath::parse("/b.txt").expect("source b"),
                VfsPath::parse("/out/b.txt").expect("destination b"),
                ConflictPolicy::Overwrite,
            ),
        ];
        let report = manager
            .copy_many(pairs, |_| {})
            .await
            .expect("mounted transfer succeeds");
        assert_eq!(report.files, 2);
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(report.bytes, 11);
    }
}
