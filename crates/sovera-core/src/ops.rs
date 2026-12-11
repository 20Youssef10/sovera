// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Planned file operations, execution journals and the undo log.
//!
//! Faces never mutate storage directly. They build an [`OperationPlan`], hand
//! it to [`OpsEngine::execute`] and inspect the returned [`OpJournal`]. Every
//! action is applied independently: a failure is recorded in
//! [`OpJournal::failed`] and execution continues with the next action, so a
//! bulk operation is never lost because one file was unreadable.
//!
//! # Undo limits (honest contract)
//!
//! [`UndoLog`] stores the *inverse* of each successful action, not the action
//! itself. Inverses are deliberately shallow because the VFS does not yet
//! expose snapshots, trash restoration or version history:
//!
//! - `CreateDir` inverts to `Remove(Permanent)`. If the directory already
//!   existed (allowed with `recursive: true`), undoing deletes that pre-existing
//!   directory and its contents instead of restoring it.
//! - `Copy` inverts to `Remove(Permanent)` of the destination. Previous
//!   destination contents are **not** restored, so `Overwrite` and `Skip` are
//!   overwritten by this limitation. With `ConflictPolicy::Rename` the journal
//!   records the numbered sibling the backend selected.
//! - `Move` inverts to a `Move` back to the source, with `Overwrite` so the
//!   source path is reclaimed. When a backend cannot rename and the engine
//!   falls back to copy + delete, the copy can be undone but the deleted source
//!   cannot be recovered.
//! - `Rename` inverts to a `Rename` back. An existing destination is replaced,
//!   as in the forward direction.
//! - `Remove(Trash)` has **no** inverse: restoring from the recycle bin needs
//!   trash APIs that are not part of the VFS contract today.
//! - `Remove(Permanent)` has **no** inverse: the bytes are gone.
//!
//! `undo()` does not record new inverses for the actions it applies, so the log
//! shrinks monotonically and never ping-pongs between two states.
//!
//! # Backend resolution (M4, generalised in Wave 2)
//!
//! The default engine ([`OpsEngine::new`]) is local-only as in M4: a
//! SAF root or any other non-local path reaching
//! [`OpsEngine::execute`] is rejected before the first action runs
//! with [`VfsError::Unsupported`] (wrapped in [`CoreError::Vfs`]), so
//! it can never be silently interpreted as a local filename or
//! partially applied. Faces that inject a backend
//! ([`OpsEngine::with_backend`]) or a mount table
//! ([`OpsEngine::with_mounts`]) get a generic engine instead: each
//! action runs on the backend resolved for its path, failures are
//! recorded per action in the journal as usual, and a mount table
//! that cannot resolve some operand refuses the whole plan up front.
//! Cross-backend copies/moves still fail per action (the destination
//! backend cannot read a foreign source path) rather than silently
//! succeeding — same-backend mounted operations are the working shape.
//! Operation hooks ([`crate::hooks`], registered via
//! [`OpsEngine::set_hooks`], empty by default) do not change the
//! local-only rejection.

use std::sync::Arc;

use sovera_vfs::{ConflictPolicy, RemoveMode, VfsBackend, VfsError, VfsPath};

use crate::hooks::{OpContext, OpHook, after_op_all, before_op_all};
use crate::mount::{BackendResolver, MountTable};
use crate::{CoreError, is_non_local_path};

/// Upper bound on numbered destinations probed for `ConflictPolicy::Rename`.
///
/// Kept in step with the VFS backend's documented `file (2).ext` scheme.
const MAX_RENAME_CANDIDATES: u32 = 10_000;

/// A single storage action in an [`OperationPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Creates a directory, optionally creating missing parents.
    CreateDir {
        /// Directory to create.
        path: VfsPath,
        /// Whether missing parents are created too.
        recursive: bool,
    },
    /// Copies a file to a destination.
    Copy {
        /// Source file.
        src: VfsPath,
        /// Destination file (or numbered sibling under `Rename`).
        dst: VfsPath,
        /// How an existing destination is handled.
        policy: ConflictPolicy,
    },
    /// Moves an entry within a backend.
    Move {
        /// Entry to move.
        src: VfsPath,
        /// Destination path.
        dst: VfsPath,
        /// How an existing destination is handled.
        policy: ConflictPolicy,
    },
    /// Renames an entry in place, replacing an existing destination.
    Rename {
        /// Current name.
        from: VfsPath,
        /// New name.
        to: VfsPath,
    },
    /// Removes an entry, recursively when it is a directory.
    Remove {
        /// Entry to remove.
        path: VfsPath,
        /// Whether the entry goes to the trash or is deleted immediately.
        mode: RemoveMode,
    },
}

impl Op {
    /// Returns the inverse of this action, when one is representable.
    ///
    /// See the [module docs](self#undo-limits-honest-contract) for the cases
    /// where no honest inverse exists.
    pub fn inverse(&self) -> Option<Op> {
        match self {
            Self::CreateDir { path, .. } => Some(Op::Remove {
                path: path.clone(),
                mode: RemoveMode::Permanent,
            }),
            Self::Copy { dst, .. } => Some(Op::Remove {
                path: dst.clone(),
                mode: RemoveMode::Permanent,
            }),
            Self::Move { src, dst, .. } => Some(Op::Move {
                src: dst.clone(),
                dst: src.clone(),
                policy: ConflictPolicy::Overwrite,
            }),
            Self::Rename { from, to } => Some(Op::Rename {
                from: to.clone(),
                to: from.clone(),
            }),
            // Trash restoration and permanent deletion need snapshots or
            // recycle-bin APIs that the VFS does not expose yet.
            Self::Remove { .. } => None,
        }
    }
}

/// Every operand path of `op`, for mount-table resolution checks.
fn op_paths(op: &Op) -> Vec<&VfsPath> {
    match op {
        Op::CreateDir { path, .. } | Op::Remove { path, .. } => vec![path],
        Op::Copy { src, dst, .. } | Op::Move { src, dst, .. } => vec![src, dst],
        Op::Rename { from, to } => vec![from, to],
    }
}

/// Returns the first path in `op` that the local-only engine cannot address.
fn non_local_path(op: &Op) -> Option<&VfsPath> {
    match op {
        Op::CreateDir { path, .. } | Op::Remove { path, .. } => {
            is_non_local_path(path).then_some(path)
        }
        Op::Copy { src, dst, .. } | Op::Move { src, dst, .. } => {
            if is_non_local_path(src) {
                Some(src)
            } else {
                is_non_local_path(dst).then_some(dst)
            }
        }
        Op::Rename { from, to } => {
            if is_non_local_path(from) {
                Some(from)
            } else {
                is_non_local_path(to).then_some(to)
            }
        }
    }
}

/// Builds the hook context for `op`: kind name, primary path, destination.
fn op_context(op: &Op) -> OpContext {
    match op {
        Op::CreateDir { path, .. } => OpContext::new("create_dir", path.clone()),
        Op::Copy { src, dst, .. } => {
            OpContext::new("copy", src.clone()).with_secondary(dst.clone())
        }
        Op::Move { src, dst, .. } => {
            OpContext::new("move", src.clone()).with_secondary(dst.clone())
        }
        Op::Rename { from, to } => {
            OpContext::new("rename", from.clone()).with_secondary(to.clone())
        }
        Op::Remove { path, .. } => OpContext::new("remove", path.clone()),
    }
}

/// An ordered set of actions to apply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperationPlan {
    /// Actions in execution order.
    pub actions: Vec<Op>,
}

/// The outcome of one [`OpsEngine::execute`] call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpJournal {
    /// Monotonically increasing identifier assigned by the engine.
    pub id: u64,
    /// Actions that completed successfully, in execution order.
    pub completed: Vec<Op>,
    /// Actions that failed, paired with a human-readable reason.
    pub failed: Vec<(Op, String)>,
    /// Denials, timeouts and panics from `after_op` hooks. `after_op`
    /// failures never fail the plan (the work already happened), so they
    /// are recorded here instead; empty when no hooks are registered or
    /// every hook allowed promptly.
    pub hook_warnings: Vec<String>,
}

/// A LIFO stack of inverse actions.
#[derive(Debug, Default)]
pub struct UndoLog {
    entries: Vec<Op>,
}

impl UndoLog {
    /// Records the inverse of `op`, when one exists.
    pub fn record(&mut self, op: &Op) {
        if let Some(inverse) = op.inverse() {
            self.entries.push(inverse);
        }
    }

    /// Pops the most recently recorded inverse.
    pub fn pop(&mut self) -> Option<Op> {
        self.entries.pop()
    }

    /// Returns the number of pending inverses.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when there is nothing to undo.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// What an [`OpsEngine::apply`] call actually did.
///
/// A single requested `Move` can expand into two actions when the backend does
/// not support rename, so both successes and failures are collected.
#[derive(Debug, Default)]
struct ApplyOutcome {
    performed: Vec<Op>,
    failed: Option<(Op, String)>,
}

impl ApplyOutcome {
    /// Builds an outcome carrying one failed action.
    fn fail(op: &Op, error: impl std::fmt::Display) -> Self {
        Self {
            performed: Vec::new(),
            failed: Some((op.clone(), error.to_string())),
        }
    }
}

/// Executes plans against the resolved backend(s) and maintains their undo log.
///
/// The engine is intentionally single-threaded: journals must have a stable
/// action order, which is easier to guarantee without concurrent execution.
/// Bulk, high-throughput copies belong in
/// [`TransferManager`](crate::transfer::TransferManager).
pub struct OpsEngine {
    resolver: BackendResolver,
    undo_log: UndoLog,
    next_id: u64,
    hooks: Vec<Arc<dyn OpHook>>,
}

impl std::fmt::Debug for OpsEngine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpsEngine")
            .field("resolver", &self.resolver)
            .field("undo_log", &self.undo_log)
            .field("next_id", &self.next_id)
            .field("hooks", &self.hooks.len())
            .finish()
    }
}

impl Default for OpsEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl OpsEngine {
    /// Creates an empty engine with a fresh undo log.
    ///
    /// The default engine is local-only (see the module docs): SAF and
    /// other non-local operands are rejected before the first action.
    pub fn new() -> Self {
        Self {
            resolver: BackendResolver::local(),
            undo_log: UndoLog::default(),
            next_id: 0,
            hooks: Vec::new(),
        }
    }

    /// Creates an engine that runs every action on `backend`.
    ///
    /// Faces inject a mounted backend (for example a SAF backend or an
    /// archive backend) through this constructor so they never name the
    /// concrete backend type themselves (audit H1/H2). There is no
    /// up-front local-only rejection in this mode: the backend decides
    /// per operation, and failures land in the journal.
    pub fn with_backend(backend: Arc<dyn VfsBackend>) -> Self {
        Self {
            resolver: BackendResolver::Single(backend),
            undo_log: UndoLog::default(),
            next_id: 0,
            hooks: Vec::new(),
        }
    }

    /// Creates an engine that resolves each action's backend through
    /// `mounts` (scheme registry plus per-archive mounts).
    ///
    /// A plan whose operands do not all resolve is refused before its
    /// first action runs; operands that resolve to *different*
    /// backends fail per action (see the module docs).
    pub fn with_mounts(mounts: MountTable) -> Self {
        Self {
            resolver: BackendResolver::Mounts(mounts),
            undo_log: UndoLog::default(),
            next_id: 0,
            hooks: Vec::new(),
        }
    }

    /// Replaces the registered operation hooks (empty by default).
    ///
    /// With hooks set, [`Self::execute`] calls `before_op` before each
    /// action and `after_op` after it, each under the hook budget in
    /// [`crate::hooks`] (500 ms): a `before_op` denial, panic or timeout
    /// aborts the rest of the plan fail-closed, while `after_op` failures
    /// land in [`OpJournal::hook_warnings`]. With no hooks set, behaviour
    /// is unchanged, including the local-only rejection below.
    pub fn set_hooks(&mut self, hooks: Vec<Arc<dyn OpHook>>) {
        self.hooks = hooks;
    }

    /// Plans copies of `sources` into `dst`.
    ///
    /// When `dst` resolves to a directory on the local filesystem, the source
    /// file name is appended so `cpy(src/a.txt, dst/)` copies to
    /// `dst/a.txt`. Planning probes the local filesystem only (these
    /// associated constructors are synchronous and backend-free); a
    /// non-existent or non-local `dst` is treated as a file destination.
    /// Callers wanting a new folder should plan a `CreateDir` action
    /// first, and callers planning against mounted backends should
    /// build their `Op::Copy` destinations explicitly.
    pub fn plan_copy(sources: &[VfsPath], dst: &VfsPath, policy: ConflictPolicy) -> OperationPlan {
        let actions = sources
            .iter()
            .map(|src| Op::Copy {
                src: src.clone(),
                dst: plan_destination(src, dst),
                policy,
            })
            .collect();
        OperationPlan { actions }
    }

    /// Plans moves of `sources` into `dst`.
    ///
    /// Directory destinations are resolved exactly as in [`Self::plan_copy`].
    pub fn plan_move(sources: &[VfsPath], dst: &VfsPath, policy: ConflictPolicy) -> OperationPlan {
        let actions = sources
            .iter()
            .map(|src| Op::Move {
                src: src.clone(),
                dst: plan_destination(src, dst),
                policy,
            })
            .collect();
        OperationPlan { actions }
    }

    /// Plans removal of `paths` using `mode`.
    pub fn plan_remove(paths: &[VfsPath], mode: RemoveMode) -> OperationPlan {
        let actions = paths
            .iter()
            .map(|path| Op::Remove {
                path: path.clone(),
                mode,
            })
            .collect();
        OperationPlan { actions }
    }

    /// Applies every action in `plan` and returns its journal.
    ///
    /// Failures are per-action and never abort the remaining plan. Successful
    /// actions append their inverse to the undo log.
    ///
    /// When hooks are registered (see [`Self::set_hooks`]), `before_op` runs
    /// before each action: a denial, panic or budget timeout aborts the
    /// remaining plan fail-closed (actions already applied stay applied and
    /// undoable). `after_op` runs after each action; its failures are
    /// recorded in [`OpJournal::hook_warnings`], never returned.
    ///
    /// # Errors
    ///
    /// Storage errors for resolved paths do not fail this method; they are
    /// recorded in [`OpJournal::failed`]. It returns [`CoreError::Vfs`] with
    /// [`VfsError::Unsupported`] when the default local-only engine sees a
    /// SAF or otherwise non-local path, when a mount-table engine cannot
    /// resolve some operand — both before any action is applied — and
    /// likewise when a `before_op` hook denies or overruns its budget
    /// (the reason is in the message).
    pub async fn execute(&mut self, plan: OperationPlan) -> Result<OpJournal, CoreError> {
        if self.resolver.is_local_only()
            && let Some(path) = plan.actions.iter().find_map(non_local_path)
        {
            return Err(CoreError::Vfs(VfsError::Unsupported(format!(
                "{path}: ops engine is local-only in M4; SAF roots are not supported"
            ))));
        }
        // Mount-table engines resolve every operand before the first
        // action, so an unresolvable plan fails whole instead of
        // half-applying. Local/single resolvers always pass here and
        // report per-operation failures in the journal instead.
        self.resolver
            .ensure_resolvable(plan.actions.iter().flat_map(op_paths))
            .map_err(CoreError::Vfs)?;

        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let mut journal = OpJournal {
            id,
            completed: Vec::new(),
            failed: Vec::new(),
            hook_warnings: Vec::new(),
        };

        for op in plan.actions {
            let ctx = op_context(&op);
            if !self.hooks.is_empty()
                && let Err(reason) = before_op_all(&self.hooks, &ctx).await
            {
                return Err(CoreError::Vfs(VfsError::Unsupported(format!(
                    "hook denied {} on {}: {reason}",
                    ctx.op, ctx.path
                ))));
            }
            let outcome = self.apply(&op).await;
            for done in outcome.performed {
                self.undo_log.record(&done);
                journal.completed.push(done);
            }
            if let Some((failed_op, message)) = outcome.failed {
                journal.failed.push((failed_op, message));
            }
            if !self.hooks.is_empty() {
                after_op_all(&self.hooks, &ctx, &mut journal.hook_warnings).await;
            }
        }
        Ok(journal)
    }

    /// Applies the most recent inverse and returns it.
    ///
    /// Returns `Ok(None)` when nothing is pending. The applied inverse is not
    /// itself recorded, so repeated `undo()` calls walk the log backwards.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Operation`] when the inverse cannot be applied;
    /// the failed inverse is discarded from the log.
    pub async fn undo(&mut self) -> Result<Option<Op>, CoreError> {
        let Some(inverse) = self.undo_log.pop() else {
            return Ok(None);
        };
        let outcome = self.apply(&inverse).await;
        if let Some((failed_op, message)) = outcome.failed {
            return Err(CoreError::Operation(format!(
                "undo {inverse:?} failed at {failed_op:?}: {message}"
            )));
        }
        Ok(Some(inverse))
    }

    /// Returns the number of inverse actions currently pending.
    pub fn undo_len(&self) -> usize {
        self.undo_log.len()
    }

    /// Applies one action, expanding `Move` into copy + remove when the backend
    /// reports that rename is unsupported.
    ///
    /// Each action resolves its backend(s) through the engine's
    /// resolver first; a resolution failure is recorded as the action's
    /// failure (mount-table plans are pre-validated in `execute`, so
    /// this only fires for single-backend engines whose backend
    /// rejects the path itself).
    async fn apply(&self, op: &Op) -> ApplyOutcome {
        match op {
            Op::CreateDir { path, recursive } => {
                let backend = match self.resolver.backend_for(path) {
                    Ok(backend) => backend,
                    Err(error) => return ApplyOutcome::fail(op, error),
                };
                match backend.create_dir(path, *recursive).await {
                    Ok(()) => ApplyOutcome {
                        performed: vec![op.clone()],
                        failed: None,
                    },
                    Err(error) => ApplyOutcome::fail(op, error),
                }
            }
            Op::Copy { src, dst, policy } => {
                let backend = match self.resolver.backend_for(dst) {
                    Ok(backend) => backend,
                    Err(error) => return ApplyOutcome::fail(op, error),
                };
                let target = match resolve_target(&*backend, dst, *policy).await {
                    Ok(target) => target,
                    Err(error) => return ApplyOutcome::fail(op, error),
                };
                match backend.copy_file(src, dst, *policy).await {
                    Ok(_) => ApplyOutcome {
                        performed: vec![Op::Copy {
                            src: src.clone(),
                            dst: target,
                            policy: *policy,
                        }],
                        failed: None,
                    },
                    Err(error) => ApplyOutcome::fail(op, error),
                }
            }
            Op::Move { src, dst, policy } => {
                let src_backend = match self.resolver.backend_for(src) {
                    Ok(backend) => backend,
                    Err(error) => return ApplyOutcome::fail(op, error),
                };
                let dst_backend = match self.resolver.backend_for(dst) {
                    Ok(backend) => backend,
                    Err(error) => return ApplyOutcome::fail(op, error),
                };
                let target = match resolve_target(&*dst_backend, dst, *policy).await {
                    Ok(target) => target,
                    Err(error) => return ApplyOutcome::fail(op, error),
                };
                if let Some(outcome) = self
                    .move_precheck(
                        op,
                        &*src_backend,
                        dst_backend.clone(),
                        src,
                        &target,
                        *policy,
                    )
                    .await
                {
                    return outcome;
                }
                // Rename only exists within one backend; across
                // backends the copy+delete fallback is the honest path
                // (and fails per action if the destination backend
                // cannot read the foreign source).
                if !Arc::ptr_eq(&src_backend, &dst_backend) {
                    return self
                        .move_fallback(op, &*src_backend, &*dst_backend, src, &target, *policy)
                        .await;
                }
                match src_backend.rename(src, &target).await {
                    Ok(()) => ApplyOutcome {
                        performed: vec![Op::Move {
                            src: src.clone(),
                            dst: target,
                            policy: *policy,
                        }],
                        failed: None,
                    },
                    Err(VfsError::Unsupported(_)) => {
                        self.move_fallback(op, &*src_backend, &*dst_backend, src, &target, *policy)
                            .await
                    }
                    Err(error) => ApplyOutcome::fail(op, error),
                }
            }
            Op::Rename { from, to } => {
                let backend = match self.resolver.backend_for(from) {
                    Ok(backend) => backend,
                    Err(error) => return ApplyOutcome::fail(op, error),
                };
                match backend.rename(from, to).await {
                    Ok(()) => ApplyOutcome {
                        performed: vec![op.clone()],
                        failed: None,
                    },
                    Err(error) => ApplyOutcome::fail(op, error),
                }
            }
            Op::Remove { path, mode } => {
                let backend = match self.resolver.backend_for(path) {
                    Ok(backend) => backend,
                    Err(error) => return ApplyOutcome::fail(op, error),
                };
                match backend.remove(path, *mode).await {
                    Ok(()) => ApplyOutcome {
                        performed: vec![op.clone()],
                        failed: None,
                    },
                    Err(error) => ApplyOutcome::fail(op, error),
                }
            }
        }
    }

    /// Honours `Skip` and `Compare` before a rename; returns `Some` when the
    /// move is a successful no-op or an error, `None` when it may proceed.
    async fn move_precheck(
        &self,
        op: &Op,
        src_backend: &dyn VfsBackend,
        dst_backend: Arc<dyn VfsBackend>,
        src: &VfsPath,
        target: &VfsPath,
        policy: ConflictPolicy,
    ) -> Option<ApplyOutcome> {
        let destination = match dst_backend.metadata(target).await {
            Ok(entry) => entry,
            Err(VfsError::NotFound(_)) => return None,
            Err(error) => return Some(ApplyOutcome::fail(op, error)),
        };
        match policy {
            ConflictPolicy::Skip => Some(ApplyOutcome::default()),
            ConflictPolicy::Compare => match src_backend.metadata(src).await {
                Ok(source)
                    if source.size == destination.size
                        && source.modified == destination.modified =>
                {
                    Some(ApplyOutcome::default())
                }
                Ok(_) => None,
                Err(error) => Some(ApplyOutcome::fail(op, error)),
            },
            ConflictPolicy::Overwrite | ConflictPolicy::Rename => None,
        }
    }

    /// Implements a move on a backend that cannot rename: copy, then delete.
    ///
    /// Both steps are journaled. If the deletion fails the copy is still kept
    /// in `performed`, leaving an honest partial journal. The copy runs
    /// on the destination backend and the removal on the source
    /// backend, so cross-backend moves fail at the copy step rather
    /// than silently landing on the wrong filesystem.
    async fn move_fallback(
        &self,
        op: &Op,
        src_backend: &dyn VfsBackend,
        dst_backend: &dyn VfsBackend,
        src: &VfsPath,
        target: &VfsPath,
        policy: ConflictPolicy,
    ) -> ApplyOutcome {
        match dst_backend.copy_file(src, target, policy).await {
            Ok(_) => {
                let copied = Op::Copy {
                    src: src.clone(),
                    dst: target.clone(),
                    policy,
                };
                let removal = Op::Remove {
                    path: src.clone(),
                    mode: RemoveMode::Permanent,
                };
                match src_backend.remove(src, RemoveMode::Permanent).await {
                    Ok(()) => ApplyOutcome {
                        performed: vec![copied, removal],
                        failed: None,
                    },
                    Err(error) => ApplyOutcome {
                        performed: vec![copied],
                        failed: Some((removal, error.to_string())),
                    },
                }
            }
            Err(error) => ApplyOutcome::fail(op, error),
        }
    }
}

/// Resolves the path a copy or move will actually write.
///
/// Only `ConflictPolicy::Rename` can redirect a write: it selects the first
/// free `file (2).ext` sibling, matching the VFS backend's documented scheme.
pub(crate) async fn resolve_target<B: VfsBackend + ?Sized>(
    backend: &B,
    dst: &VfsPath,
    policy: ConflictPolicy,
) -> Result<VfsPath, VfsError> {
    if policy != ConflictPolicy::Rename {
        return Ok(dst.clone());
    }
    match backend.metadata(dst).await {
        Err(VfsError::NotFound(_)) => return Ok(dst.clone()),
        Ok(_) => {}
        Err(error) => return Err(error),
    }
    for number in 2..=MAX_RENAME_CANDIDATES {
        let candidate =
            numbered_path(dst, number).ok_or_else(|| VfsError::InvalidPath(dst.to_string()))?;
        match backend.metadata(&candidate).await {
            Err(VfsError::NotFound(_)) => return Ok(candidate),
            Ok(_) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(VfsError::Io(format!("{dst}: no free numbered target")))
}

/// Builds the `file (2).ext` sibling for `number`.
fn numbered_path(path: &VfsPath, number: u32) -> Option<VfsPath> {
    let target = std::path::Path::new(path.as_str());
    let name = target.file_name()?.to_str()?;
    let stem = target.file_stem()?.to_str()?;
    let extension = match target.extension().and_then(|extension| extension.to_str()) {
        Some(extension) if !extension.is_empty() => format!(".{extension}"),
        _ => String::new(),
    };
    let base = if stem.is_empty() { name } else { stem };
    let numbered = format!("{base} ({number}){extension}");
    let renamed = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(numbered),
        _ => std::path::PathBuf::from(numbered),
    };
    Some(VfsPath::local(renamed))
}

/// Appends the source file name when `dst` is an existing directory.
fn plan_destination(src: &VfsPath, dst: &VfsPath) -> VfsPath {
    let is_directory = match std::fs::metadata(dst.as_str()) {
        Ok(metadata) => metadata.is_dir(),
        Err(_) => false,
    };
    if !is_directory {
        return dst.clone();
    }
    let name = match std::path::Path::new(src.as_str()).file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => src.as_str().to_owned(),
    };
    VfsPath::local(std::path::Path::new(dst.as_str()).join(name))
}

#[cfg(test)]
mod tests {
    use super::{
        ConflictPolicy, Op, OperationPlan, OpsEngine, RemoveMode, UndoLog, VfsError, VfsPath,
    };
    use crate::CoreError;

    #[test]
    fn plan_copy_appends_name_for_directory_destination() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("alpha.txt");
        std::fs::write(&source, b"alpha").expect("write source");
        let destination = dir.path().join("out");
        std::fs::create_dir(&destination).expect("create destination");

        let source_path = VfsPath::local(&source);
        let plan = OpsEngine::plan_copy(
            std::slice::from_ref(&source_path),
            &VfsPath::local(&destination),
            ConflictPolicy::Overwrite,
        );
        assert_eq!(plan.actions.len(), 1);
        match &plan.actions[0] {
            Op::Copy { src, dst, policy } => {
                assert_eq!(src, &source_path);
                assert_eq!(dst, &VfsPath::local(destination.join("alpha.txt")));
                assert_eq!(*policy, ConflictPolicy::Overwrite);
            }
            other => panic!("expected a Copy action, got {other:?}"),
        }
    }

    #[test]
    fn plan_move_and_remove_build_one_action_per_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = VfsPath::local(dir.path().join("first"));
        let second = VfsPath::local(dir.path().join("second"));
        let destination = VfsPath::local(dir.path().join("out"));

        let moves = OpsEngine::plan_move(
            &[first.clone(), second.clone()],
            &destination,
            ConflictPolicy::Skip,
        );
        assert_eq!(
            moves.actions,
            vec![
                Op::Move {
                    src: first.clone(),
                    dst: destination.clone(),
                    policy: ConflictPolicy::Skip,
                },
                Op::Move {
                    src: second.clone(),
                    dst: destination,
                    policy: ConflictPolicy::Skip,
                },
            ]
        );

        let removals = OpsEngine::plan_remove(std::slice::from_ref(&first), RemoveMode::Trash);
        assert_eq!(
            removals.actions,
            vec![Op::Remove {
                path: first,
                mode: RemoveMode::Trash,
            }]
        );
    }

    #[test]
    fn undo_log_records_inverse_for_every_op() {
        let path = |name: &str| VfsPath::local(format!("/tmp/sovera-{name}"));
        let cases = vec![
            (
                Op::CreateDir {
                    path: path("dir"),
                    recursive: true,
                },
                Some(Op::Remove {
                    path: path("dir"),
                    mode: RemoveMode::Permanent,
                }),
            ),
            (
                Op::Copy {
                    src: path("a"),
                    dst: path("b"),
                    policy: ConflictPolicy::Skip,
                },
                Some(Op::Remove {
                    path: path("b"),
                    mode: RemoveMode::Permanent,
                }),
            ),
            (
                Op::Move {
                    src: path("a"),
                    dst: path("b"),
                    policy: ConflictPolicy::Compare,
                },
                Some(Op::Move {
                    src: path("b"),
                    dst: path("a"),
                    policy: ConflictPolicy::Overwrite,
                }),
            ),
            (
                Op::Rename {
                    from: path("a"),
                    to: path("b"),
                },
                Some(Op::Rename {
                    from: path("b"),
                    to: path("a"),
                }),
            ),
            (
                Op::Remove {
                    path: path("a"),
                    mode: RemoveMode::Trash,
                },
                None,
            ),
            (
                Op::Remove {
                    path: path("a"),
                    mode: RemoveMode::Permanent,
                },
                None,
            ),
        ];

        for (op, expected) in cases {
            let mut log = UndoLog::default();
            assert_eq!(op.inverse(), expected);
            log.record(&op);
            assert_eq!(log.len(), expected.is_some() as usize);
            assert_eq!(log.is_empty(), expected.is_none());
            assert_eq!(log.pop(), expected);
            assert!(log.is_empty());
            assert_eq!(log.pop(), None);
        }
    }

    #[tokio::test]
    async fn executes_copy_move_rename_create_and_remove() {
        let dir = tempfile::tempdir().expect("temp dir");
        let write = |name: &str, payload: &[u8]| {
            let location = dir.path().join(name);
            std::fs::write(&location, payload).expect("write fixture");
            VfsPath::local(location)
        };

        let source = write("source.txt", b"payload");
        let rename_from = write("old-name.txt", b"rename me");
        let move_from = write("movable.txt", b"move me");
        let remove_target = write("doomed.txt", b"delete me");
        let copied = VfsPath::local(dir.path().join("copied.txt"));
        let renamed_to = VfsPath::local(dir.path().join("new-name.txt"));
        let moved_to = VfsPath::local(dir.path().join("moved.txt"));
        let created = VfsPath::local(dir.path().join("created"));

        let plan = OperationPlan {
            actions: vec![
                Op::CreateDir {
                    path: created.clone(),
                    recursive: false,
                },
                Op::Copy {
                    src: source,
                    dst: copied.clone(),
                    policy: ConflictPolicy::Overwrite,
                },
                Op::Rename {
                    from: rename_from,
                    to: renamed_to.clone(),
                },
                Op::Move {
                    src: move_from,
                    dst: moved_to.clone(),
                    policy: ConflictPolicy::Overwrite,
                },
                Op::Remove {
                    path: remove_target,
                    mode: RemoveMode::Permanent,
                },
            ],
        };

        let mut engine = OpsEngine::new();
        let journal = engine.execute(plan).await.expect("execute plan");
        assert!(
            journal.failed.is_empty(),
            "unexpected failures: {:?}",
            journal.failed
        );
        assert_eq!(journal.completed.len(), 5);
        assert_eq!(journal.id, 0);

        assert!(std::path::Path::new(created.as_str()).is_dir());
        assert_eq!(
            std::fs::read(copied.as_str()).expect("read copy"),
            b"payload".to_vec()
        );
        assert!(std::path::Path::new(renamed_to.as_str()).is_file());
        assert_eq!(
            std::fs::read(moved_to.as_str()).expect("read move"),
            b"move me".to_vec()
        );
        assert!(!dir.path().join("doomed.txt").exists());
        assert_eq!(engine.undo_len(), 4);
    }

    #[tokio::test]
    async fn undo_restores_rename_and_removes_copied_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let original = dir.path().join("original.txt");
        std::fs::write(&original, b"original").expect("write original");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, b"copied").expect("write source");

        let original_path = VfsPath::local(&original);
        let renamed_to = VfsPath::local(dir.path().join("renamed.txt"));
        let copied_to = VfsPath::local(dir.path().join("copy.txt"));
        let plan = OperationPlan {
            actions: vec![
                Op::Rename {
                    from: original_path.clone(),
                    to: renamed_to.clone(),
                },
                Op::Copy {
                    src: VfsPath::local(&source),
                    dst: copied_to.clone(),
                    policy: ConflictPolicy::Overwrite,
                },
            ],
        };

        let mut engine = OpsEngine::new();
        let journal = engine.execute(plan).await.expect("execute plan");
        assert!(journal.failed.is_empty());
        assert!(!original.exists());
        assert!(std::path::Path::new(renamed_to.as_str()).exists());
        assert!(std::path::Path::new(copied_to.as_str()).exists());

        let first = engine
            .undo()
            .await
            .expect("first undo")
            .expect("an inverse");
        assert!(matches!(
            first,
            Op::Remove {
                mode: RemoveMode::Permanent,
                ..
            }
        ));
        assert!(!std::path::Path::new(copied_to.as_str()).exists());

        let second = engine
            .undo()
            .await
            .expect("second undo")
            .expect("an inverse");
        assert!(matches!(second, Op::Rename { .. }));
        assert!(original.exists());
        assert!(!std::path::Path::new(renamed_to.as_str()).exists());
        assert_eq!(engine.undo_len(), 0);
        assert!(engine.undo().await.expect("empty undo").is_none());
    }

    #[tokio::test]
    async fn failed_action_is_recorded_without_aborting_the_plan() {
        let dir = tempfile::tempdir().expect("temp dir");
        let good = dir.path().join("good.txt");
        std::fs::write(&good, b"good").expect("write good");
        let missing = VfsPath::local(dir.path().join("missing.txt"));
        let expected_copy = VfsPath::local(dir.path().join("copied.txt"));

        let plan = OperationPlan {
            actions: vec![
                Op::Copy {
                    src: missing.clone(),
                    dst: VfsPath::local(dir.path().join("never.txt")),
                    policy: ConflictPolicy::Overwrite,
                },
                Op::Copy {
                    src: VfsPath::local(&good),
                    dst: expected_copy.clone(),
                    policy: ConflictPolicy::Overwrite,
                },
            ],
        };

        let journal = OpsEngine::new()
            .execute(plan)
            .await
            .expect("execute continues past failures");
        assert_eq!(journal.completed.len(), 1);
        assert_eq!(journal.failed.len(), 1);
        assert_eq!(
            journal.failed[0].0,
            Op::Copy {
                src: missing,
                dst: VfsPath::local(dir.path().join("never.txt")),
                policy: ConflictPolicy::Overwrite,
            }
        );
        assert!(!journal.failed[0].1.is_empty());
        assert_eq!(
            std::fs::read(expected_copy.as_str()).expect("read copy"),
            b"good".to_vec()
        );
    }

    #[tokio::test]
    async fn saf_path_is_rejected_before_any_action_is_applied() {
        let saf = VfsPath::saf("content://com.example.provider/tree/docs");
        let plan = OperationPlan {
            actions: vec![Op::CreateDir {
                path: saf,
                recursive: false,
            }],
        };

        let result = OpsEngine::new().execute(plan).await;
        assert!(
            matches!(&result, Err(CoreError::Vfs(VfsError::Unsupported(_)))),
            "expected a documented unsupported error, got {result:?}"
        );
    }

    #[tokio::test]
    async fn mounted_and_injected_engines_run_on_memory_backend() {
        use std::sync::Arc;

        use sovera_testkit::MemoryVfs;
        use sovera_vfs::VfsBackend as _;

        let mut vfs = MemoryVfs::new();
        vfs.insert_dir("/out");
        vfs.insert_file("/a.txt", b"hello");
        let vfs = Arc::new(vfs);

        // Mount-table engine: operands resolve through the table.
        let mounts = crate::MountTable::with_default_backend(
            Arc::clone(&vfs) as Arc<dyn sovera_vfs::VfsBackend>
        );
        let mut engine = OpsEngine::with_mounts(mounts);
        let plan = OperationPlan {
            actions: vec![Op::Copy {
                src: VfsPath::parse("/a.txt").expect("source path"),
                dst: VfsPath::parse("/out/b.txt").expect("destination path"),
                policy: ConflictPolicy::Overwrite,
            }],
        };
        let journal = engine.execute(plan).await.expect("mounted copy executes");
        assert_eq!(journal.completed.len(), 1);
        assert!(journal.failed.is_empty(), "{:?}", journal.failed);
        let mut reader = vfs
            .open_read(&VfsPath::parse("/out/b.txt").expect("copied path"))
            .await
            .expect("read copied file");
        let mut buf = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut buf)
            .await
            .expect("read copied bytes");
        assert_eq!(buf, b"hello");

        // Single injected backend: no mounts involved.
        let mut single =
            OpsEngine::with_backend(Arc::clone(&vfs) as Arc<dyn sovera_vfs::VfsBackend>);
        let plan = OperationPlan {
            actions: vec![Op::CreateDir {
                path: VfsPath::parse("/made").expect("directory path"),
                recursive: false,
            }],
        };
        let journal = single
            .execute(plan)
            .await
            .expect("injected create executes");
        assert_eq!(journal.completed.len(), 1);
        assert!(journal.failed.is_empty(), "{:?}", journal.failed);
    }
}
