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
        let name = item.file_name().to_string_lossy().into_owned();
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
    let config_dir = sovera_core::config::default_path().parent()?.to_path_buf();
    let state_db = config_dir.join("state.db");
    let grants = Arc::new(GrantStore::open(&state_db).ok()?);
    let store = Arc::new(Store::open(&state_db).ok()?);
    let gateway = Arc::new(CapabilityGateway::new(grants, Arc::clone(&store)));
    let manager = Arc::new(ExtensionManager::new(
        config_dir.join("extensions"),
        gateway,
        store,
    ));
    Some(Arc::new(ExtensionHooks::new(Arc::clone(&manager))))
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

/// Runs a bulk transfer and returns its report together with every progress
/// snapshot emitted by `TransferManager`, in emission order.
pub(crate) fn run_transfer(
    manager: &TransferManager,
    pairs: Vec<(VfsPath, VfsPath, ConflictPolicy)>,
) -> Result<(TransferReport, Vec<TransferProgress>), TuiError> {
    let snapshots = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&snapshots);
    let observer = Arc::clone(&snapshots);
    let joined = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| TuiError::Io(error.to_string()))?;
            let report = runtime.block_on(manager.copy_many(pairs, move |progress| {
                if let Ok(mut list) = recorder.lock() {
                    list.push(progress);
                }
            }))?;
            let guard = observer
                .lock()
                .map_err(|error| TuiError::Io(error.to_string()))?;
            Ok::<(TransferReport, Vec<TransferProgress>), TuiError>((report, guard.clone()))
        });
        worker.join()
    });
    flatten(joined)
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
