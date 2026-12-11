// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! AccessKit injected-adapter bridge (ADR-0016 D3/D5, docs/m4-security.md A11-1/A11-4/A11-5).
//!
//! `A11yBridge.java` finds the root `View`, checks that no accessibility
//! delegate exists and posts `nativeInjectA11y(View)` via `runOnUiThread`.
//! This module constructs the `InjectingAdapter` inside that JNI call, so the
//! environment and the view are both valid on the Android UI thread. The only
//! JNI state retained is a `JavaVM` and a view ref; no `JNIEnv` is ever cached.
//!
//! No Rust unwind may cross the `extern "system"` boundary (that is UB): the
//! native entry wraps all work in `catch_unwind` and reports failure through
//! `JniFacade::on_a11y_injected(false)`. Java sets its one-shot guard only
//! when that report says success.
//!
//! This module contains one of the three unsafe sites in
//! `sovera-gui-native`: [`construct_injecting_adapter`]. The other two are
//! in `super::jni` (`env_from_raw` and the promotion borrow in
//! `promote_raw_activity`).

#![allow(unsafe_code)]

use super::contract::{facade, A11yAction, A11yHost, JniBridgeError};
use super::jni::env_from_raw;
use accesskit::{ActionHandler, ActionRequest, ActivationHandler, TreeUpdate};
use accesskit_android::{InjectingAdapter, QueuedEvents};
use jni::objects::{GlobalRef, JObject};
use jni::sys::jclass;
use jni::JavaVM;
use sovera_a11y::A11yIntent;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, RwLock};

/// Produces a full or incremental `TreeUpdate` from the current GUI snapshot.
///
/// `gui/android` builds it from `sovera_a11y::tree_for_snapshot(...)` and
/// `A11yTree::to_tree_update()`, and must call [`configure_a11y`] before Java
/// invokes `SoveraBridge.init(Activity)`.
pub type TreeSource = Arc<dyn Fn() -> Option<TreeUpdate> + Send + Sync>;

/// Receives allow-listed `A11yIntent`s without any JNI type crossing the seam.
pub type IntentSink = Arc<dyn Fn(A11yIntent) + Send + Sync>;

/// Replaceable seams: a recreated NativeActivity re-runs `android_main` and
/// re-configures them with bridges bound to the new UI.
static TREE_SOURCE: RwLock<Option<TreeSource>> = RwLock::new(None);
static INTENT_SINK: RwLock<Option<IntentSink>> = RwLock::new(None);

/// Replaceable host slot. `Mutex<Option<_>>` (not `OnceLock`) so a release
/// clears the root View GlobalRef and a later attach can install a new host.
static HOST: Mutex<Option<Arc<AndroidA11yHost>>> = Mutex::new(None);

/// Installs (or replaces) the tree source and intent sink before injection.
///
/// Like `set_facade`, this intentionally replaces an earlier configuration so
/// an in-process NativeActivity recreation can rewire the bridge.
pub fn configure_a11y(tree: TreeSource, sink: IntentSink) -> Result<(), &'static str> {
    let old_tree = TREE_SOURCE
        .write()
        .unwrap_or_else(|error| error.into_inner())
        .replace(tree);
    let old_sink = INTENT_SINK
        .write()
        .unwrap_or_else(|error| error.into_inner())
        .replace(sink);
    drop((old_tree, old_sink));
    Ok(())
}

/// Snapshot of the installed host, if injection succeeded.
pub fn a11y_host() -> Option<Arc<AndroidA11yHost>> {
    HOST.lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// Removes and drops the host, clearing the cached View ref (A11-5).
pub fn release_a11y_host() {
    let previous = HOST
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    // Dropping the adapter posts a delegate-removal callback to Java; do it
    // after the lock is released to avoid re-entrant deadlock.
    drop(previous);
}

struct SoveraActivation {
    source: TreeSource,
}

impl ActivationHandler for SoveraActivation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        (self.source)()
    }
}

struct SoveraActions;

impl ActionHandler for SoveraActions {
    fn do_action(&mut self, request: ActionRequest) {
        // A11-1: only the four allow-listed intents from `sovera-a11y` may
        // reach the GUI; unknown actions and stale node ids are ignored.
        let Some(intent) = sovera_a11y::intent_from_action(request.action, request.target_node)
        else {
            return;
        };
        let sink = INTENT_SINK
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(sink) = sink {
            sink(intent);
            return;
        }
        if let Some(facade) = facade() {
            facade.on_a11y_action(intent_to_wire(intent));
        }
    }
}

fn intent_to_wire(intent: A11yIntent) -> A11yAction {
    match intent {
        A11yIntent::Activate(node) => A11yAction::Activate(u64::from(node)),
        A11yIntent::Focus(node) => A11yAction::Focus(u64::from(node)),
        A11yIntent::Select(node) => A11yAction::Select(u64::from(node)),
        A11yIntent::Dismiss(node) => A11yAction::Dismiss(u64::from(node)),
    }
}

/// Owns the injected adapter and the cached `JavaVM`/view ref.
pub struct AndroidA11yHost {
    vm: JavaVM,
    view: GlobalRef,
    adapter: Mutex<Option<InjectingAdapter>>,
}

impl AndroidA11yHost {
    /// Runs `operation` with a `JNIEnv` borrowed from the current thread.
    ///
    /// `AttachGuard` and `JNIEnv` have different types, so the environment is
    /// used *inside* each match arm while the owning guard (if any) is still
    /// alive. Returning a `JNIEnv` from the `Err` arm would leave it dangling
    /// after the guard detached the thread.
    fn with_env<T>(
        &self,
        operation: impl FnOnce(&mut jni::JNIEnv<'_>) -> T,
    ) -> Result<T, jni::errors::Error> {
        match self.vm.get_env() {
            Ok(mut env) => Ok(operation(&mut env)),
            Err(_) => {
                let mut guard = self.vm.attach_current_thread()?;
                Ok(operation(&mut *guard))
            }
        }
    }
}

impl A11yHost for AndroidA11yHost {
    type Update = TreeUpdate;
    type Events = QueuedEvents;

    fn update(&self, factory: Box<dyn FnOnce() -> Self::Update + Send>) {
        let mut guard = self
            .adapter
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(adapter) = guard.as_mut() else {
            return;
        };
        // `update_if_active` invokes the factory only while TalkBack is active.
        // AccessKit Android raises the resulting QueuedEvents with
        // `events.raise(env, host)` on the UI thread itself (0.9.1).
        adapter.update_if_active(move || factory());
    }

    fn raise(&self, events: Self::Events) {
        let result = self.with_env(|env| {
            // SAFETY: the view ref is a live global ref to the root View
            // captured on the UI thread, and queued events are raised on that
            // same UI thread while no lock required by the view's callbacks is
            // held.
            events.raise(env, self.view.as_obj());
        });
        if let Err(error) = result {
            eprintln!("sovera a11y: cannot borrow JNIEnv for raise: {error}");
        }
    }
}

/// Minimum SDK level for the injected adapter. AccessKit's installation
/// calls `View.getAccessibilityDelegate()`/`setAccessibilityDelegate()`
/// (both API 29+) from a posted UI-thread callback and `unwrap()`s the
/// results, so on API 26–28 injection must decline here, in the guarded
/// entry, rather than report success and panic inside that callback.
const MIN_SDK_FOR_INJECTING_ADAPTER: i32 = 29;

/// Reads `android/os/Build$VERSION.SDK_INT` for this process.
///
/// Read per injection attempt (injection is one-shot, so there is no
/// cache to invalidate across Activity recreation). Every failure path
/// clears the pending JNI exception before returning, mirroring the
/// discipline in `super::jni`: the decline must never return to Java
/// with an exception still pending.
fn sdk_int(env: &mut jni::JNIEnv<'_>) -> Result<i32, JniBridgeError> {
    let version_class = env
        .find_class("android/os/Build$VERSION")
        .map_err(|error| {
            let _ = env.exception_clear();
            JniBridgeError::Jni(format!("Build$VERSION class lookup: {error}"))
        })?;
    let sdk = env
        .get_static_field(&version_class, "SDK_INT", "I")
        .map_err(|error| {
            let _ = env.exception_clear();
            JniBridgeError::Jni(format!("SDK_INT field lookup: {error}"))
        })?;
    sdk.i()
        .map_err(|error| JniBridgeError::Jni(format!("SDK_INT value: {error}")))
}

/// Unsafe site (adapter construction): construct the injected adapter.
///
/// # Safety / invariant
///
/// `env` must be the `JNIEnv` of the **current UI-thread** JNI frame, and
/// `view` must be a live `android.view.View` with no pre-existing
/// accessibility delegate — verified in `A11yBridge.attach` — on API
/// 29+, which `inject_impl` has already enforced via
/// [`MIN_SDK_FOR_INJECTING_ADAPTER`] before this runs. The adapter
/// retains only a `JavaVM`, a global class ref and a weak view ref; no local
/// JNI reference outlives this call.
unsafe fn construct_injecting_adapter<'local>(
    env: &mut jni::JNIEnv<'local>,
    view: &JObject<'local>,
) -> Result<InjectingAdapter, JniBridgeError> {
    let source: TreeSource = TREE_SOURCE
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .ok_or(JniBridgeError::A11yNotConfigured)?;
    let activation = SoveraActivation { source };
    Ok(InjectingAdapter::new(env, view, activation, SoveraActions))
}

/// Work for `nativeInjectA11y`, kept fallible so nothing unwinds into Java.
fn inject_impl(env: *mut jni::sys::JNIEnv, view: JObject<'static>) -> Result<(), JniBridgeError> {
    let mut env = env_from_raw(env)?;
    // Mirror the Java side's API guard: below API 29 the delegate
    // methods the adapter calls do not exist, so decline through the
    // ordinary error path (logged data-free, `false` to Java, facade
    // notified) instead of constructing an adapter whose posted
    // UI-thread callback would fail on them.
    if sdk_int(&mut env)? < MIN_SDK_FOR_INJECTING_ADAPTER {
        return Err(JniBridgeError::Jni(
            "accessibility injection requires API 29 or newer".into(),
        ));
    }
    let vm = env
        .get_java_vm()
        .map_err(|error| JniBridgeError::Jni(format!("getJavaVM: {error}")))?;
    let view_ref = env
        .new_global_ref(&view)
        .map_err(|error| JniBridgeError::Jni(format!("view ref: {error}")))?;

    // SAFETY: called from the JNI frame posted by `Activity.runOnUiThread` in
    // `A11yBridge.attach`; env and view come from that frame, delegate absence
    // was checked in Java, and no local reference is retained past this call.
    let adapter = unsafe { construct_injecting_adapter(&mut env, &view)? };

    let host = Arc::new(AndroidA11yHost {
        vm,
        view: view_ref,
        adapter: Mutex::new(Some(adapter)),
    });
    let previous = HOST
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .replace(host);
    drop(previous);
    Ok(())
}

/// `A11yBridge.nativeInjectA11y(View)` — never unwinds into the JVM.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_A11yBridge_nativeInjectA11y(
    env: *mut jni::sys::JNIEnv,
    _class: jclass,
    view: JObject<'static>,
) -> jni::sys::jboolean {
    let outcome = match catch_unwind(AssertUnwindSafe(|| inject_impl(env, view))) {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            eprintln!("sovera a11y injection failed: {error}");
            false
        }
        Err(_) => {
            eprintln!("sovera a11y injection panicked; reported failure to Java");
            false
        }
    };
    if let Some(facade) = facade() {
        facade.on_a11y_injected(outcome);
    }
    if outcome {
        jni::sys::JNI_TRUE
    } else {
        jni::sys::JNI_FALSE
    }
}

/// `A11yBridge.nativeReleaseA11y()` — clears the slot and drops its delegate.
/// Guarded like every other entry point: no unwind crosses into the JVM.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_A11yBridge_nativeReleaseA11y(
    _env: *mut jni::sys::JNIEnv,
    _class: jclass,
) {
    if catch_unwind(AssertUnwindSafe(release_a11y_host)).is_err() {
        eprintln!("sovera a11y release panicked; caught at the JNI boundary");
    }
}
