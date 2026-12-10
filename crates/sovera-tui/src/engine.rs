// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Synchronous bridges to the asynchronous core, plus local directory reading.
//!
//! `handle_key` is deliberately synchronous so tests can drive one key at a
//! time. Core mutations are asynchronous, so each mutation is executed on a
//! short-lived worker thread with a current-thread runtime. Running the worker
//! on a separate thread also keeps `handle_key` safe to call from inside a
//! Tokio test: no nested runtime is ever started on the caller's thread.
//! Nothing here touches the filesystem during rendering.

use std::sync::{Arc, Mutex};

use sovera_core::{
    ConflictPolicy, GrantStore, Op, OpHook, OpJournal, OperationPlan, OpsEngine, Store,
    TransferManager, TransferProgress, TransferReport,
};
use sovera_ext::{CapabilityGateway, ExtensionHooks, ExtensionManager};
use sovera_vfs::{Entry, EntryKind, VfsPath};

use crate::error::TuiError;
use crate::state::sort_entries;

/// Reads and deterministically sorts the direct children of `path`.
///
/// Errors are surfaced to the caller so the status bar can explain why a pane
/// is empty; the listing itself never panics on unusual metadata.
pub(crate) fn list_dir(path: &VfsPath) -> Result<Vec<Entry>, TuiError> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(std::path::Path::new(path.as_str()))? {
        let item = item?;
        // A non-UTF-8 name would be mangled by `to_string_lossy`, and the
        // mangled string would become the entry's identity: later rename,
        // delete and copy operations would then target a nonexistent (or,
        // worse, coincidentally existing) path. Until the entry identity can
        // carry raw bytes, such entries are omitted from the listing rather
        // than silently retargeted.
        let Some(name) = item.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let metadata = std::fs::symlink_metadata(item.path())?;
        let file_type = metadata.file_type();
        let kind = if file_type.is_dir() {
            EntryKind::Dir
        } else if file_type.is_symlink() {
            let target = std::fs::read_link(item.path())
                .ok()
                .map(|path| path.to_string_lossy().into_owned());
            EntryKind::Symlink { target }
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|duration| i64::try_from(duration.as_secs()).ok());
        let extension = std::path::Path::new(&name)
            .extension()
            .and_then(|extension| extension.to_str())
            .filter(|extension| !extension.is_empty())
            .map(str::to_owned);
        entries.push(Entry {
            hidden: name.starts_with('.'),
            name,
            kind,
            size: metadata.len(),
            modified,
            read_only: metadata.permissions().readonly(),
            extension,
        });
    }
    sort_entries(&mut entries);
    Ok(entries)
}

/// Joins a final component onto a VFS path without fallible parsing.
pub(crate) fn join_path(base: &VfsPath, name: &str) -> VfsPath {
    VfsPath::local(std::path::Path::new(base.as_str()).join(name))
}

/// Builds the extension hooks registered on this face's engines at
/// construction time (ADR-0017 D4).
///
/// The manager is opened exactly like the CLI `ext` commands do: grants and
/// audit in `<config-dir>/state.db` beside `config.toml` (config dir from
/// `sovera_core::config::default_path()`'s parent), extensions under
/// `<config-dir>/extensions`. Returns `None` when either store cannot be
/// opened; callers then run hookless. The hook itself is B's pass-through
/// `ExtensionHooks`, behaviour-neutral today.
pub(crate) fn extension_hooks() -> Option<Arc<dyn OpHook>> {
    extension_manager().map(|manager| -> Arc<dyn OpHook> { Arc::new(ExtensionHooks::new(manager)) })
}

/// Builds the desktop `ExtensionManager` over the canonical config dir, or
/// `None` when either store cannot be opened.
///
/// This is the same manager [`extension_hooks`] wraps: the shipped TUI loop
/// also uses it directly to seed the extensions panel snapshot and to apply
/// the panel's queued `ExtAction`s (see `crate::run_app`), so the panel is
/// wired in the binary rather than only for hypothetical embedders.
pub(crate) fn extension_manager() -> Option<Arc<ExtensionManager>> {
    let config_dir = sovera_core::config::default_path().parent()?.to_path_buf();
    let state_db = config_dir.join("state.db");
    let grants = Arc::new(GrantStore::open(&state_db).ok()?);
    let store = Arc::new(Store::open(&state_db).ok()?);
    let gateway = Arc::new(CapabilityGateway::new(grants, Arc::clone(&store)));
    Some(Arc::new(ExtensionManager::new(
        config_dir.join("extensions"),
        gateway,
        store,
    )))
}

/// Executes `plan` with `OpsEngine` on a detached worker thread.
///
/// The engine carries the extension hooks registered by
/// `TuiApp::with_keymap` (see [`extension_hooks`]); `undo()` never consults
/// hooks, per the core contract.
pub(crate) fn execute_plan(
    engine: &mut OpsEngine,
    plan: OperationPlan,
) -> Result<OpJournal, TuiError> {
    let joined = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| TuiError::Io(error.to_string()))?;
            let journal = runtime.block_on(engine.execute(plan))?;
            Ok::<OpJournal, TuiError>(journal)
        });
        worker.join()
    });
    flatten(joined)
}

/// Applies the most recent inverse operation on a detached worker thread.
pub(crate) fn undo(engine: &mut OpsEngine) -> Result<Option<Op>, TuiError> {
    let joined = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| TuiError::Io(error.to_string()))?;
            let undone = runtime.block_on(engine.undo())?;
            Ok::<Option<Op>, TuiError>(undone)
        });
        worker.join()
    });
    flatten(joined)
}

/// One message from a background transfer worker to the UI thread.
pub(crate) enum TransferUpdate {
    /// Latest progress snapshot (`TransferManager` emission order).
    Progress(TransferProgress),
    /// The worker finished; the payload is the report and every progress
    /// snapshot, in emission order. Errors are pre-rendered to text so the
    /// update stays freely `Send`.
    Finished(Result<(TransferReport, Vec<TransferProgress>), String>),
}

/// Runs a bulk transfer on the *calling* (worker) thread, streaming progress
/// snapshots and the final result over `updates`.
///
/// The UI thread spawns this on a detached thread and keeps handling keys
/// meanwhile, so the transfer dialog's cancel key is reachable while a
/// transfer runs. Cancellation goes through the shared
/// `TransferManager::cancelled` flag: `TransferManager` is `Clone` over an
/// `Arc` flag, so the clone moved here observes the UI thread's `cancel()`.
pub(crate) fn run_transfer_worker(
    manager: TransferManager,
    pairs: Vec<(VfsPath, VfsPath, ConflictPolicy)>,
    updates: std::sync::mpsc::Sender<TransferUpdate>,
) {
    let snapshots = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&snapshots);
    let progress_tx = updates.clone();
    let result = (|| -> Result<(TransferReport, Vec<TransferProgress>), TuiError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| TuiError::Io(error.to_string()))?;
        let report = runtime.block_on(manager.copy_many(pairs, move |progress| {
            if let Ok(mut list) = recorder.lock() {
                list.push(progress);
            }
            let _ = progress_tx.send(TransferUpdate::Progress(progress));
        }))?;
        let guard = snapshots
            .lock()
            .map_err(|_| TuiError::Io("transfer progress lock poisoned".to_owned()))?;
        Ok((report, guard.clone()))
    })();
    let _ = updates.send(TransferUpdate::Finished(result.map_err(|e| e.to_string())));
}

/// Converts a scoped-thread join into the crate error type.
fn flatten<T>(
    joined: Result<Result<T, TuiError>, Box<dyn std::any::Any + Send>>,
) -> Result<T, TuiError> {
    match joined {
        Ok(result) => result,
        Err(_) => Err(TuiError::Io(
            "a TUI worker thread stopped unexpectedly".to_owned(),
        )),
    }
}
