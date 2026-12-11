// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Budgeted operation hooks (ADR-0017 D4).
//!
//! A hook lets a face (or the extension host) observe planned file
//! operations and veto them before they happen. There is no event bus:
//! [`crate::ops::OpsEngine`] and [`crate::transfer::TransferManager`] call
//! registered hooks directly, each invocation on a blocking thread with a
//! hard [`HOOK_BUDGET`] budget.
//!
//! The contract is deliberately asymmetric and fail-closed:
//!
//! - a `before_*` hook that denies, panics or overruns its budget aborts the
//!   whole plan/transfer with [`crate::CoreError`];
//! - an `after_op` hook that denies, panics or overruns is swallowed into
//!   the operation journal's `hook_warnings`, because the work it guarded
//!   has already happened and cannot be vetoed retroactively.
//!
//! Hooks are opt-in: engines default to an empty hook list, in which case
//! behaviour (including the local-only rejection of non-local paths) is
//! exactly as before M5. `undo()` does not consult hooks.

use std::sync::Arc;
use std::time::Duration;

use sovera_vfs::VfsPath;

/// Hard per-hook time budget for every hook invocation. Each phase
/// of a hook call — waiting for its blocking task to start, then the
/// task's execution — is bounded by this budget fail-closed (see
/// `run_hook`), so worst-case decision latency is ~2x this value plus
/// scheduling epsilon, not this value. Slow-hook fail-closed
/// semantics are unchanged.
pub const HOOK_BUDGET: Duration = Duration::from_millis(500);

/// The answer of a hook: let the guarded action proceed, or veto it.
///
/// `Deny` carries a human-readable reason that surfaces in the abort error
/// (`before_*`) or in the journal warnings (`after_op`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    /// Proceed with the guarded action.
    Allow,
    /// Abort (before) or warn (after), with this reason.
    Deny(String),
}

/// Context handed to `before_op`/`after_op` for one planned action.
///
/// `op` is a stable lowercase kind (`create_dir`, `copy`, `move`, `rename`,
/// `remove`, or `transfer`), `path` is the primary operand (the source for
/// copy/move/transfer), and `secondary_path` is the other operand (the
/// destination) when the action has one. Kept deliberately small and
/// cloneable so it can cross onto the blocking hook thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpContext {
    /// Stable lowercase operation kind.
    pub op: String,
    /// Primary path the operation acts on.
    pub path: VfsPath,
    /// Destination path for two-path operations, when applicable.
    pub secondary_path: Option<VfsPath>,
}

impl OpContext {
    /// Builds a context for `op` acting on `path`.
    pub fn new(op: impl Into<String>, path: VfsPath) -> Self {
        Self {
            op: op.into(),
            path,
            secondary_path: None,
        }
    }

    /// Attaches the secondary (destination) path.
    pub fn with_secondary(mut self, secondary_path: VfsPath) -> Self {
        self.secondary_path = Some(secondary_path);
        self
    }
}

/// A veto/observation hook for operations and transfers.
///
/// All methods default to [`HookDecision::Allow`], so an implementor only
/// overrides the decisions it cares about; [`NoopHooks`] is the always-allow
/// implementation. Implementations must be `Send + Sync` and cheap to call:
/// each invocation runs on a blocking thread under [`HOOK_BUDGET`], and a
/// `before_*` overrun aborts the guarded plan fail-closed.
pub trait OpHook: Send + Sync {
    /// Decides whether `ctx` may run. Called before each planned action.
    fn before_op(&self, _ctx: &OpContext) -> HookDecision {
        HookDecision::Allow
    }

    /// Notified after `ctx` ran, whatever its outcome. A `Deny` here cannot
    /// undo anything; it is recorded as a journal warning.
    fn after_op(&self, _ctx: &OpContext) -> HookDecision {
        HookDecision::Allow
    }

    /// Decides whether one transfer file may be copied. Called per file,
    /// before any file of the transfer starts.
    fn before_transfer(&self, _src: &VfsPath, _dst: &VfsPath) -> HookDecision {
        HookDecision::Allow
    }
}

/// The always-allow hook; also the shape of the trait defaults.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopHooks;

impl OpHook for NoopHooks {}

/// Runs one hook call on a blocking thread under [`HOOK_BUDGET`].
///
/// Returns the hook's decision, or an error string describing a timeout or a
/// panicking hook. A timed-out blocking task cannot be killed; it keeps
/// running to completion in the background and its late answer is discarded.
///
/// The budget bounds hook *execution*, not time spent queued for a
/// blocking thread: the task signals when it starts running and the
/// caller budgets execution from that point (waiting for the start is
/// itself bounded by the same budget, fail-closed). Under runner load
/// a trivial hook could otherwise time out before it ever ran.
/// Effective worst-case decision latency is therefore ~2x
/// [`HOOK_BUDGET`] (one budget per phase) plus scheduling epsilon; the
/// timeout error names the per-phase budget.
async fn run_hook<F>(hook: Arc<dyn OpHook>, what: &str, call: F) -> Result<HookDecision, String>
where
    F: FnOnce(&dyn OpHook) -> HookDecision + Send + 'static,
{
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let joined = tokio::task::spawn_blocking(move || {
        let _ = started_tx.send(());
        call(&*hook)
    });
    let timed_out = || format!("{what} hook timed out after {}ms", HOOK_BUDGET.as_millis());
    match tokio::time::timeout(HOOK_BUDGET, started_rx).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return Err(format!("{what} hook panicked")),
        Err(_) => return Err(timed_out()),
    }
    match tokio::time::timeout(HOOK_BUDGET, joined).await {
        Ok(Ok(decision)) => Ok(decision),
        Ok(Err(error)) => Err(format!("{what} hook panicked: {error}")),
        Err(_) => Err(timed_out()),
    }
}

/// Runs every registered `before_op`, fail-closed on the first denial,
/// timeout or panic. The error string is the deny reason / failure summary.
pub(crate) async fn before_op_all(
    hooks: &[Arc<dyn OpHook>],
    ctx: &OpContext,
) -> Result<(), String> {
    for hook in hooks {
        let ctx = ctx.clone();
        let decision = run_hook(Arc::clone(hook), "before_op", move |hook| {
            hook.before_op(&ctx)
        })
        .await?;
        if let HookDecision::Deny(reason) = decision {
            return Err(reason);
        }
    }
    Ok(())
}

/// Runs every registered `before_transfer`, fail-closed on the first denial,
/// timeout or panic.
pub(crate) async fn before_transfer_all(
    hooks: &[Arc<dyn OpHook>],
    src: &VfsPath,
    dst: &VfsPath,
) -> Result<(), String> {
    for hook in hooks {
        let src = src.clone();
        let dst = dst.clone();
        let decision = run_hook(Arc::clone(hook), "before_transfer", move |hook| {
            hook.before_transfer(&src, &dst)
        })
        .await?;
        if let HookDecision::Deny(reason) = decision {
            return Err(reason);
        }
    }
    Ok(())
}

/// Runs every registered `after_op`, appending any denial, timeout or panic
/// to `warnings` instead of failing: the guarded work already happened.
pub(crate) async fn after_op_all(
    hooks: &[Arc<dyn OpHook>],
    ctx: &OpContext,
    warnings: &mut Vec<String>,
) {
    for hook in hooks {
        let ctx = ctx.clone();
        let op_label = ctx.op.clone();
        let path_label = ctx.path.clone();
        match run_hook(Arc::clone(hook), "after_op", move |hook| {
            hook.after_op(&ctx)
        })
        .await
        {
            Ok(HookDecision::Allow) => {}
            Ok(HookDecision::Deny(reason)) => warnings.push(format!(
                "after_op hook denied {op_label} on {path_label}: {reason}"
            )),
            Err(reason) => warnings.push(format!(
                "after_op hook failed for {op_label} on {path_label}: {reason}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use sovera_vfs::{ConflictPolicy, VfsError, VfsPath};

    use super::{HookDecision, NoopHooks, OpContext, OpHook};
    use crate::CoreError;
    use crate::ops::{Op, OperationPlan, OpsEngine};
    use crate::transfer::TransferManager;

    struct DenyBefore;
    impl OpHook for DenyBefore {
        fn before_op(&self, _ctx: &OpContext) -> HookDecision {
            HookDecision::Deny("nope".to_owned())
        }
    }

    struct DenyTransfer;
    impl OpHook for DenyTransfer {
        fn before_transfer(&self, _src: &VfsPath, _dst: &VfsPath) -> HookDecision {
            HookDecision::Deny("transfer blocked".to_owned())
        }
    }

    /// Sleeps past the 500 ms budget in `before_op`.
    struct SlowBefore(Duration);
    impl OpHook for SlowBefore {
        fn before_op(&self, _ctx: &OpContext) -> HookDecision {
            std::thread::sleep(self.0);
            HookDecision::Allow
        }
    }

    /// Sleeps past the budget in `after_op` only.
    struct SlowAfter(Duration);
    impl OpHook for SlowAfter {
        fn after_op(&self, _ctx: &OpContext) -> HookDecision {
            std::thread::sleep(self.0);
            HookDecision::Allow
        }
    }

    struct DenyAfter;
    impl OpHook for DenyAfter {
        fn after_op(&self, _ctx: &OpContext) -> HookDecision {
            HookDecision::Deny("too late".to_owned())
        }
    }

    fn copy_plan(src: &VfsPath, dst: &VfsPath) -> OperationPlan {
        OperationPlan {
            actions: vec![Op::Copy {
                src: src.clone(),
                dst: dst.clone(),
                policy: ConflictPolicy::Overwrite,
            }],
        }
    }

    #[tokio::test]
    async fn deny_before_op_aborts_the_plan_and_copies_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"payload").expect("write source");
        let src = VfsPath::local(src);
        let dst = VfsPath::local(dir.path().join("dst.txt"));

        let mut engine = OpsEngine::new();
        engine.set_hooks(vec![Arc::new(DenyBefore)]);
        let result = engine.execute(copy_plan(&src, &dst)).await;

        match result {
            Err(CoreError::Vfs(VfsError::Unsupported(message))) => {
                assert!(message.contains("nope"), "unexpected message: {message}");
            }
            other => panic!("expected a hook Unsupported error, got {other:?}"),
        }
        assert!(!dir.path().join("dst.txt").exists());
    }

    #[tokio::test]
    async fn slow_before_op_times_out_fail_closed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"payload").expect("write source");
        let src = VfsPath::local(src);
        let dst = VfsPath::local(dir.path().join("dst.txt"));

        let mut engine = OpsEngine::new();
        engine.set_hooks(vec![Arc::new(SlowBefore(Duration::from_millis(1500)))]);
        let started = Instant::now();
        let result = engine.execute(copy_plan(&src, &dst)).await;

        match result {
            Err(CoreError::Vfs(VfsError::Unsupported(message))) => {
                assert!(
                    message.contains("timed out"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected a timeout Unsupported error, got {other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_millis(1400),
            "budget was not enforced"
        );
        assert!(!dir.path().join("dst.txt").exists());
    }

    #[tokio::test]
    async fn slow_after_op_is_swallowed_into_journal_warnings() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"payload").expect("write source");
        let src = VfsPath::local(src);
        let dst = VfsPath::local(dir.path().join("dst.txt"));

        let mut engine = OpsEngine::new();
        engine.set_hooks(vec![Arc::new(SlowAfter(Duration::from_millis(1200)))]);
        let journal = engine
            .execute(copy_plan(&src, &dst))
            .await
            .expect("after_op timeout must not fail the plan");

        assert_eq!(journal.completed.len(), 1);
        assert_eq!(journal.hook_warnings.len(), 1);
        assert!(
            journal.hook_warnings[0].contains("timed out"),
            "unexpected warning: {}",
            journal.hook_warnings[0]
        );
        assert!(dir.path().join("dst.txt").exists());
    }

    #[tokio::test]
    async fn deny_after_op_is_a_warning_not_a_failure() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"payload").expect("write source");
        let src = VfsPath::local(src);
        let dst = VfsPath::local(dir.path().join("dst.txt"));

        let mut engine = OpsEngine::new();
        engine.set_hooks(vec![Arc::new(DenyAfter)]);
        let journal = engine
            .execute(copy_plan(&src, &dst))
            .await
            .expect("execute");

        assert_eq!(journal.completed.len(), 1);
        assert!(
            journal
                .hook_warnings
                .iter()
                .any(|warning| warning.contains("too late")),
            "unexpected warnings: {:?}",
            journal.hook_warnings
        );
    }

    #[tokio::test]
    async fn noop_hook_keeps_default_behaviour() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"payload").expect("write source");
        let src = VfsPath::local(src);
        let dst = VfsPath::local(dir.path().join("dst.txt"));

        let mut engine = OpsEngine::new();
        engine.set_hooks(vec![Arc::new(NoopHooks)]);
        let journal = engine
            .execute(copy_plan(&src, &dst))
            .await
            .expect("execute");
        assert_eq!(journal.completed.len(), 1);
        assert!(journal.hook_warnings.is_empty());
        assert!(dir.path().join("dst.txt").exists());
    }

    #[tokio::test]
    async fn deny_before_transfer_aborts_before_any_copy() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src = dir.path().join("src.txt");
        std::fs::write(&src, b"payload").expect("write source");

        let mut manager = TransferManager::new(2);
        manager.set_hooks(vec![Arc::new(DenyTransfer)]);
        let result = manager
            .copy_many(
                vec![(
                    VfsPath::local(&src),
                    VfsPath::local(dir.path().join("dst.txt")),
                    ConflictPolicy::Overwrite,
                )],
                |_| {},
            )
            .await;

        match result {
            Err(CoreError::Vfs(VfsError::Unsupported(message))) => {
                assert!(
                    message.contains("transfer blocked"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected a hook Unsupported error, got {other:?}"),
        }
        assert!(!dir.path().join("dst.txt").exists());
    }

    #[tokio::test]
    async fn empty_hooks_preserve_the_local_only_rejection() {
        let mut engine = OpsEngine::new();
        engine.set_hooks(Vec::new());
        let plan = OperationPlan {
            actions: vec![Op::CreateDir {
                path: VfsPath::saf("content://com.example.provider/tree/docs"),
                recursive: false,
            }],
        };
        let result = engine.execute(plan).await;
        assert!(matches!(
            result,
            Err(CoreError::Vfs(VfsError::Unsupported(_)))
        ));
    }
}
