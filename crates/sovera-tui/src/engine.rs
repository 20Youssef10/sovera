// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Synchronous bridges to the asynchronous core and directory listing.
//!
//! `handle_key` is deliberately synchronous so tests can drive one key at a
//! time. Core mutations are asynchronous, so each mutation is executed on a
//! short-lived worker thread with a current-thread runtime. Running the worker
//! on a separate thread also keeps `handle_key` safe to call from inside a
//! Tokio test: no nested runtime is ever started on the caller's thread.
//! Nothing here touches the filesystem during rendering.

use std::sync::{Arc, Mutex};

use sovera_core::{
    ConflictPolicy, GrantStore, MountTable, Op, OpHook, OpJournal, OperationPlan, OpsEngine,
    Session, Store, TransferManager, TransferProgress, TransferReport,
};
use sovera_ext::{CapabilityGateway, ExtensionHooks, ExtensionManager};
use sovera_vfs::{Entry, VfsPath};

use crate::error::TuiError;
use crate::state::sort_entries;

/// Reads and deterministically sorts the direct children of `path`.
///
/// Listings go through the Layer-1 facade (`Session::list`, audit H1)
/// instead of reading the OS directory directly, so the pane, the mutation
/// engines and any future mounted roots all resolve paths the same
/// way. The listing runs on a scoped worker thread with its own
/// current-thread runtime, exactly like [`execute_plan`], so calling
/// this from inside a Tokio test never nests runtimes.
///
/// Errors are surfaced to the caller so the status bar can explain why a pane
/// is empty; the listing itself never panics on unusual metadata.
/// Listing through an injected [`MountTable`] when one is present:
/// archive (`sovera://archive/…`) and other scheme roots then resolve to
/// their mounted backends instead of the local filesystem. `None` keeps
/// the historical local default (`Session::open`) exactly.
pub(crate) fn list_dir_with_mounts(
    path: &VfsPath,
    mounts: Option<&MountTable>,
) -> Result<Vec<Entry>, TuiError> {
    let session = match mounts {
        Some(mounts) => Session::with_mounts(path.clone(), mounts.clone()),
        None => Session::open(path.clone()),
    };
    let joined = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| TuiError::Io(error.to_string()))?;
            runtime.block_on(session.list()).map_err(TuiError::Core)
        });
        worker.join()
    });
    let mut entries = flatten(joined)?;
    // A non-UTF-8 name would be mangled by the backend's lossy
    // conversion, and the mangled string would become the entry's
    // identity: later rename, delete and copy operations would then
    // target a nonexistent (or, worse, coincidentally existing) path.
    // Until entry identity can carry raw bytes, entries whose names
    // carry the lossy replacement character are omitted from the
    // listing rather than silently retargeted (the pre-facade raw
    // `read_dir` listing skipped non-UTF-8 names outright).
    entries.retain(|entry| !entry.name.contains('\u{fffd}'));
    sort_entries(&mut entries);
    Ok(entries)
}

/// Joins a final component onto a VFS path, scheme-aware via
/// [`VfsPath::join`] so mounted (archive/SAF) roots keep their scheme
/// instead of being flattened into local OS paths. Names the typed join
/// rejects (empty segments, separators) fall back to the historical
/// local path join, preserving previous behaviour for local roots.
pub(crate) fn join_path(base: &VfsPath, name: &str) -> VfsPath {
    base.join(name)
        .unwrap_or_else(|_| VfsPath::local(std::path::Path::new(base.as_str()).join(name)))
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
    // Wire the gateway's mount table (audit H2) so WASM guest→host
    // filesystem callbacks resolve through the same core mount seam
    // as listings instead of failing closed as unconfigured.
    gateway.set_mounts(MountTable::with_local_backend());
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
