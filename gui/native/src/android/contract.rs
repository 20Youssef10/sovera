// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Platform-neutral contracts for the Android bridges (ADR-0016 D1/D5/D6).
//!
//! This module is pure Rust and is compiled and tested on **every** host. No
//! JNI, Android framework or AccessKit type appears here: the real JNI calls
//! live in [`super::jni`] and the real injected adapter in [`super::a11y`],
//! both gated on `target_os = "android"`.
//!
//! # Direction of the seams
//!
//! * [`JniFacade`] is **Java → Rust**. Java calls a `native…` entry point; the
//!   entry point borrows a local `JNIEnv`, converts the arguments to plain
//!   strings/enums and forwards them to the installed facade. The facade is
//!   implemented by `gui/android`, which marshals to Slint with
//!   `slint::invoke_from_event_loop`. No state is touched on a JNI thread
//!   (docs/m4-security.md SAF-5).
//! * `sovera_vfs::SafJni` is **Rust → Java** and lives in the VFS crate. Its
//!   Android implementation is `super::jni::AndroidSafBridge`; this module
//!   deliberately does not duplicate that trait or its types.
//! * [`A11yHost`] is the tree/event publication seam used by
//!   [`super::a11y`]; its payloads are opaque here and become
//!   `accesskit::TreeUpdate` / `accesskit_android::QueuedEvents` on Android.
//!
//! SAF-2: a URI is an opaque token from an Activity Result callback, never a
//! path. A11-1: [`A11yAction`] is an allow-listed, JNI-free node-id/verb pair;
//! the authoritative `A11yIntent` mapping is `sovera_a11y::intent_from_action`.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// JNI request-code constants. `SafBridge.java` and Rust must agree on these;
/// they are the only discriminator carried back through the Activity Result
/// callback.
pub const SAF_REQ_OPEN_DOCUMENT: i32 = 0x5A01;
pub const SAF_REQ_OPEN_TREE: i32 = 0x5A02;
pub const SAF_REQ_CREATE_DOCUMENT: i32 = 0x5A03;

/// Grant bits delivered verbatim by `SafBridge.deliver`.
/// These match Android's `Intent.FLAG_GRANT_READ_URI_PERMISSION` (1) and
/// `FLAG_GRANT_WRITE_URI_PERMISSION` (2).
pub const SAF_GRANT_READ: i32 = 1;
pub const SAF_GRANT_WRITE: i32 = 2;

/// `PackageManager.PERMISSION_GRANTED` (0) and
/// `PackageManager.PERMISSION_DENIED` (-1), delivered verbatim by
/// `MediaBridge.nativeOnPermissionsResult` in the parallel `int[]` of
/// runtime-permission results. Any other value reads as denied downstream.
pub const PERMISSION_GRANTED: i32 = 0;
pub const PERMISSION_DENIED: i32 = -1;

/// Wire tokens used by `SafBridge.list` and `SafBridge.create`.
/// These mirror `sovera_vfs::saf::SafKind::as_str()`.
pub const SAF_KIND_FILE: &str = "file";
pub const SAF_KIND_DIR: &str = "dir";
pub const SAF_KIND_VIRTUAL: &str = "virtual";

/// Error codes in the `["err", CODE, message]` list envelope.
pub const SAF_ERR_NOT_FOUND: &str = "NOT_FOUND";
pub const SAF_ERR_PERMISSION_DENIED: &str = "PERMISSION_DENIED";
pub const SAF_ERR_UNSUPPORTED: &str = "UNSUPPORTED";
pub const SAF_ERR_IO: &str = "IO";

/// `DocumentsContract.Document` flag bits, read from `COLUMN_FLAGS`.
/// SAF-6/SAF-7: capability comes from these bits, never from
/// `DocumentFile.canWrite()` and never from a cached listing-time decision.
pub const DOCUMENT_FLAG_SUPPORTS_WRITE: i32 = 1 << 1;
pub const DOCUMENT_FLAG_SUPPORTS_DELETE: i32 = 1 << 2;
pub const DOCUMENT_FLAG_DIR_SUPPORTS_CREATE: i32 = 1 << 3;
pub const DOCUMENT_FLAG_SUPPORTS_RENAME: i32 = 1 << 6;
pub const DOCUMENT_FLAG_SUPPORTS_COPY: i32 = 1 << 7;
pub const DOCUMENT_FLAG_VIRTUAL_DOCUMENT: i32 = 1 << 9;
pub const DOCUMENT_FLAG_DIR: i32 = 1 << 12;

/// A SAF result delivered by `SafBridge` through `JniFacade::on_saf_result`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafRequestKind {
    /// `ACTION_OPEN_DOCUMENT` — one or more files.
    OpenDocument,
    /// `ACTION_OPEN_DOCUMENT_TREE` — a subtree root.
    OpenTree,
    /// `ACTION_CREATE_DOCUMENT` — a newly created file.
    CreateDocument,
}

impl SafRequestKind {
    /// Maps a JNI request code back to its kind. Unknown codes are rejected
    /// rather than guessed (SAF-2).
    pub fn from_request_code(code: i32) -> Option<Self> {
        match code {
            SAF_REQ_OPEN_DOCUMENT => Some(Self::OpenDocument),
            SAF_REQ_OPEN_TREE => Some(Self::OpenTree),
            SAF_REQ_CREATE_DOCUMENT => Some(Self::CreateDocument),
            _ => None,
        }
    }

    /// The request code sent in the Activity Result callback.
    pub fn request_code(self) -> i32 {
        match self {
            Self::OpenDocument => SAF_REQ_OPEN_DOCUMENT,
            Self::OpenTree => SAF_REQ_OPEN_TREE,
            Self::CreateDocument => SAF_REQ_CREATE_DOCUMENT,
        }
    }
}

/// Errors from the JNI plumbing itself. `SafJni` operations use
/// `sovera_vfs::VfsError` instead; this type is reserved for attach/callback
/// failures that have no URI-level meaning.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum JniBridgeError {
    #[error("Android JNI bridge unavailable on this target")]
    Unavailable,
    #[error("JNI bridge is not attached to a JavaVM")]
    NotAttached,
    /// Retained for callers that still match on it; `set_facade` and
    /// `configure_a11y` no longer return it (re-install is intentional).
    #[error("a JniFacade is already installed")]
    AlreadyInstalled,
    #[error("JNI bridge operation failed: {0}")]
    Jni(String),
    #[error("a11y bridge is not configured")]
    A11yNotConfigured,
    #[error("a11y bridge is already injected")]
    A11yAlreadyInjected,
}

/// Java → Rust facade. Implemented in `gui/android` and installed with
/// [`set_facade`] before the NativeActivity calls `SoveraBridge.init`.
///
/// Android may recreate NativeActivity **in the same process**: `android_main`
/// runs again and re-installs the facade. [`set_facade`] therefore replaces any
/// previous facade rather than failing, so a second launch is not fatal.
///
/// Every method is called on the JNI callback thread. Implementations must do
/// nothing but enqueue work (typically `slint::invoke_from_event_loop`) and
/// must never touch GUI state directly (ADR-0016 D2, SAF-5) — with the sole
/// exception of [`JniFacade::on_back_pressed`], whose synchronous
/// consumed/not-consumed answer is the whole point of the call (see there).
pub trait JniFacade: Send + Sync + 'static {
    /// Java delivered SAF picker results as `content://` URI strings.
    fn on_saf_result(&self, request: SafRequestKind, uris: &[String]);

    /// Java reconciled persisted grants on resume; stale roots must be dropped.
    ///
    /// `granted_flags` runs parallel to `uris`: entry *i* is the live
    /// `Intent.FLAG_GRANT_*` bitmask held for `uris[i]` at reconciliation
    /// time (WS8 MEDIUM-2), so a restored root keeps its persisted
    /// READ/WRITE bits. A shorter slice (or zeros) means "unknown" for the
    /// missing entries and must never be read as a capability claim.
    fn on_saf_permissions_changed(&self, uris: &[String], granted_flags: &[i32]);

    /// A SAF picker, grant or provider operation failed.
    fn on_saf_failure(&self, request: SafRequestKind, message: &str);

    /// Java delivered a runtime-permission dialog outcome as parallel
    /// arrays: `permissions[i]` was granted iff `grant_results[i]` equals
    /// [`PERMISSION_GRANTED`] (0). A shorter `grant_results` slice (or any
    /// other value) reads as denied for the missing tail. Two empty arrays
    /// mean the dialog was cancelled without a choice.
    ///
    /// Delivered by `MediaBridge.nativeOnPermissionsResult` (the Explorer
    /// Library media permissions); implementations update their cached
    /// per-collection grant map on the UI thread, never here.
    fn on_permissions_result(&self, _permissions: &[String], _grant_results: &[i32]) {}

    /// Java delivered a MediaStore consent-dialog outcome.
    ///
    /// `kind` is one of `"trash"`, `"restore"`, `"delete"` (the
    /// `MediaBridge` consent launchers); `success` is `true` only when the
    /// dialog returned `RESULT_OK`, at which point the requested operation
    /// has completely finished (official `MediaStore.createTrashRequest`
    /// reference). Delivered by `MediaBridge.nativeOnConsentResult`;
    /// implementations update status/caches on the UI thread, never here.
    fn on_consent_result(&self, _kind: &str, _success: bool) {}

    /// A SAF root was picked and its grant persisted. The facade calls
    /// `VfsPath::try_saf`, `SafBackend::register_root` and `persist_grant`
    /// here; this crate deliberately performs no backend call. The default
    /// keeps older facade implementations compiling.
    fn on_saf_root(&self, _root: SafRoot) {}

    /// TalkBack invoked an allow-listed action on a current tree node.
    fn on_a11y_action(&self, action: A11yAction);

    /// Injection completed (`true`) or was skipped for a pre-existing delegate
    /// (`false`).
    fn on_a11y_injected(&self, injected: bool);

    /// `SoveraBridge.init` attached the JavaVM and cached the GlobalRefs.
    fn on_bridge_attached(&self) {}

    /// The Android system back press arrived (Java → Rust, synchronous).
    ///
    /// Delivered by `SoveraBridge.nativeOnBackPressed` from the host
    /// Activity's `OnBackPressedCallback` (AndroidX dispatcher; see
    /// `SoveraBridge.java`). Unlike every other method here this one must
    /// answer *synchronously*, on the calling thread: that thread is the
    /// Android UI thread inside the back dispatch, Java is blocked waiting
    /// for the return value, and the press cannot be enqueued-and-guessed
    /// at. `true` means the press was consumed in Rust (the mobile
    /// `tab_back` chain popped a trail, switched a landing back to Local,
    /// or moved the shared machine) and Java must swallow it;
    /// `false` means Java runs the default chain (activity finish).
    /// Enqueueing a command and unconditionally returning `true` would lie
    /// at the Local landing root, where the activity must be allowed to
    /// finish, so implementations with a back handler must run it here,
    /// promptly and without blocking I/O (the handler runs UI-state
    /// mutations only; listings stay on their worker threads). The default
    /// `false` keeps older facade implementations compiling and behaving
    /// exactly as before this entry point existed.
    fn on_back_pressed(&self) -> bool {
        false
    }
}

static FACADE: RwLock<Option<Arc<dyn JniFacade>>> = RwLock::new(None);

/// Installs (or replaces) the facade before any native callback can fire.
///
/// Replacement is intentional: a recreated NativeActivity calls `android_main`
/// again in the same process and installs a fresh facade bound to the new UI.
/// The old facade is dropped outside the lock so its cleanup cannot re-enter.
pub fn set_facade(facade: Arc<dyn JniFacade>) -> Result<(), JniBridgeError> {
    let previous = FACADE
        .write()
        .unwrap_or_else(|error| error.into_inner())
        .replace(facade);
    drop(previous);
    Ok(())
}

/// Returns a clone of the installed facade, if one has been installed.
///
/// The returned `Arc` keeps the facade alive even if a concurrent re-install
/// replaces the slot. `gui/android` only needs to call methods on it.
pub fn facade() -> Option<Arc<dyn JniFacade>> {
    FACADE
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// A newly picked SAF root, with the grant flags actually held by this app.
///
/// Delivered by `JniFacade::on_saf_root` from the Activity Result callback
/// path. The URI string and the raw grant bitmask are passed through unchanged
/// from `SafBridge.deliver`, so the facade can call `VfsPath::try_saf(uri)`,
/// `SafBackend::register_root(uri)` and `persist_grant(uri)` without losing
/// information. The booleans are convenience views of `granted_flags`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafRoot {
    /// Opaque `content://` URI of the picked root, verbatim from Java.
    pub uri: String,
    /// Which Activity Result contract produced the root.
    pub request: SafRequestKind,
    /// Raw `Intent.FLAG_GRANT_*` bitmask, verbatim from Java's `int[]`.
    pub granted_flags: i32,
    /// `FLAG_GRANT_WRITE_URI_PERMISSION` was actually granted.
    pub writable: bool,
    /// `FLAG_GRANT_READ_URI_PERMISSION` was actually granted and persisted.
    pub persistable: bool,
    /// `ACTION_OPEN_DOCUMENT_TREE` granted recursive listing.
    pub list_tree: bool,
}

impl SafRoot {
    /// True when `mask` is fully contained in the granted bits.
    pub fn has_grant(self, mask: i32) -> bool {
        self.granted_flags & mask == mask
    }

    /// The capability envelope as booleans for the VFS layer to map onto
    /// `SafCaps` without this portable module depending on `sovera-vfs`.
    pub fn capabilities(&self) -> (bool, bool, bool) {
        (self.writable, self.persistable, self.list_tree)
    }
}

/// Chooses the Android default root from the app-owned storage candidates.
///
/// Mirrors the fallback order in `SoveraBridge.defaultRootPath()`: the
/// external-files dir wins when present, then the internal files dir, and
/// `"/"` only as a last resort when neither is available (or both are
/// empty). Keeping the second (Rust-side) selection pure means the fallback
/// contract is unit-testable on every host without an Android runtime, and
/// a null/empty Java result can never become an empty root path.
///
/// `"/"` is *not* a usable browsing root on Android (scoped storage makes
/// the local backend fail to list it); callers must treat it as the
/// degraded last resort and log accordingly.
pub fn select_default_root(external_files: Option<&str>, files_dir: Option<&str>) -> String {
    for path in [external_files, files_dir].into_iter().flatten() {
        if !path.is_empty() {
            return path.to_owned();
        }
    }
    String::from("/")
}

/// Whether the first-run SAF tree picker may fire now.
///
/// All four conditions are required:
///
/// * `has_grant` is false — a persisted/live grant already exists, so
///   restoring it (not picking again) is the right move;
/// * `already_requested` is false — the picker fires at most once per
///   grant cycle: cancel/failure can never loop-launch it;
/// * `reconciled` is true — the persisted-permission set has been reported
///   at least once this session, so "no grant" is authoritative rather
///   than "not yet known";
/// * `user_interacted` is true — the picker is a focus-stealing system
///   activity, so it launches only after the user has actually acted in
///   the app. A passive cold start (window just shown, accessibility tree
///   being inspected) is never pre-empted by a picker.
pub fn should_auto_pick(
    has_grant: bool,
    already_requested: bool,
    reconciled: bool,
    user_interacted: bool,
) -> bool {
    !has_grant && !already_requested && reconciled && user_interacted
}

/// Once-per-session guard for the first-run SAF tree picker.
///
/// `record_request` consumes the one shot (on launch, cancel or failure);
/// only `record_grant` — a grant actually arriving or being restored —
/// re-arms it, so a later revocation in the same session may prompt once
/// more while a cancel can never loop.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AutoPickGuard {
    requested: bool,
}

impl AutoPickGuard {
    /// A fresh guard that has not requested the picker this session.
    pub const fn new() -> Self {
        Self { requested: false }
    }

    /// Whether the picker was already requested in this grant cycle.
    pub const fn requested(&self) -> bool {
        self.requested
    }

    /// Whether the picker may fire now; see [`should_auto_pick`].
    pub fn should_request(&self, has_grant: bool, reconciled: bool, user_interacted: bool) -> bool {
        should_auto_pick(has_grant, self.requested, reconciled, user_interacted)
    }

    /// Consumes the one shot for this grant cycle.
    pub fn record_request(&mut self) {
        self.requested = true;
    }

    /// Re-arms the guard after a grant success (picked or restored).
    pub fn record_grant(&mut self) {
        self.requested = false;
    }
}

/// JNI-free mirror of `sovera_a11y::A11yIntent`.
///
/// The authoritative enum lives in `sovera-a11y` (ADR-0016 D3). This is the
/// deliberately small wire format handed to `gui/android`, whose
/// `map_a11y_intent` turns it into `GuiAction` and into
/// `GuiApp::handle_action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11yAction {
    Activate(u64),
    Focus(u64),
    Select(u64),
    Dismiss(u64),
}

impl A11yAction {
    /// Stable node id from the current tree, carried from `accesskit::NodeId`.
    pub fn node_id(self) -> u64 {
        match self {
            Self::Activate(id) | Self::Focus(id) | Self::Select(id) | Self::Dismiss(id) => id,
        }
    }
}

/// Tree/event publication seam used by the injected AccessKit adapter.
///
/// Payloads are opaque here so this module stays host-testable without
/// AccessKit. On Android, `Update = accesskit::TreeUpdate` and
/// `Events = accesskit_android::QueuedEvents`.
pub trait A11yHost: Send + Sync {
    /// Lazily-built tree payload.
    type Update: Send + 'static;
    /// Queued accessibility events payload.
    type Events: Send + 'static;

    /// Publish an update. The factory must be invoked only while the adapter
    /// is active, inside `InjectingAdapter::update_if_active` — that keeps a
    /// 1000-row patch construction inside the 16 ms frame budget when TalkBack
    /// is idle.
    fn update(&self, factory: Box<dyn FnOnce() -> Self::Update + Send>);

    /// Raise queued events on the UI thread with
    /// `QueuedEvents::raise(env, host)`.
    fn raise(&self, events: Self::Events);
}

/// Off-target [`A11yHost`]: factories are still invoked so tree-building code
/// is exercised in host tests, but no framework call is made.
#[derive(Debug, Default)]
pub struct CountingA11yHost {
    updates: AtomicUsize,
    raises: AtomicUsize,
}

impl CountingA11yHost {
    pub fn update_count(&self) -> usize {
        self.updates.load(Ordering::SeqCst)
    }
    pub fn raise_count(&self) -> usize {
        self.raises.load(Ordering::SeqCst)
    }
}

impl A11yHost for CountingA11yHost {
    type Update = ();
    type Events = ();

    fn update(&self, factory: Box<dyn FnOnce() -> Self::Update + Send>) {
        factory();
        self.updates.fetch_add(1, Ordering::SeqCst);
    }

    fn raise(&self, _events: Self::Events) {
        self.raises.fetch_add(1, Ordering::SeqCst);
    }
}

/// Every callback observed by [`FakeJni`], recorded in call order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JniEvent {
    SafResult {
        request: SafRequestKind,
        uris: Vec<String>,
    },
    SafPermissions {
        uris: Vec<String>,
        granted_flags: Vec<i32>,
    },
    SafFailure {
        request: SafRequestKind,
        message: String,
    },
    PermissionsResult {
        permissions: Vec<String>,
        grant_results: Vec<i32>,
    },
    ConsentResult {
        kind: String,
        success: bool,
    },
    A11yAction(A11yAction),
    A11yInjected(bool),
    SafRoot(SafRoot),
    BridgeAttached,
    /// One synchronous system-back query; `handled` is the value the fake
    /// returned to its caller (the configured result, `false` by default).
    BackPressed {
        handled: bool,
    },
}

/// Host-testable [`JniFacade`] that records calls instead of marshalling.
#[derive(Debug, Default)]
pub struct FakeJni {
    events: Mutex<Vec<JniEvent>>,
    /// Configured answer for `on_back_pressed`; `false` (unhandled, the
    /// trait default) until a test arms it.
    back_pressed_result: AtomicBool,
}

impl FakeJni {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of recorded events in call order.
    pub fn events(&self) -> Vec<JniEvent> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Arms the value `on_back_pressed` will next return (`true` = the
    /// press is consumed in Rust). Tests use this to prove the synchronous
    /// answer propagates instead of always reading as unhandled.
    pub fn set_back_pressed_result(&self, handled: bool) {
        self.back_pressed_result.store(handled, Ordering::SeqCst);
    }

    /// The currently armed `on_back_pressed` answer.
    pub fn back_pressed_result(&self) -> bool {
        self.back_pressed_result.load(Ordering::SeqCst)
    }
}

impl JniFacade for FakeJni {
    fn on_saf_result(&self, request: SafRequestKind, uris: &[String]) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::SafResult {
                request,
                uris: uris.to_vec(),
            });
    }

    fn on_saf_permissions_changed(&self, uris: &[String], granted_flags: &[i32]) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::SafPermissions {
                uris: uris.to_vec(),
                granted_flags: granted_flags.to_vec(),
            });
    }

    fn on_saf_failure(&self, request: SafRequestKind, message: &str) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::SafFailure {
                request,
                message: message.to_owned(),
            });
    }

    fn on_permissions_result(&self, permissions: &[String], grant_results: &[i32]) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::PermissionsResult {
                permissions: permissions.to_vec(),
                grant_results: grant_results.to_vec(),
            });
    }

    fn on_consent_result(&self, kind: &str, success: bool) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::ConsentResult {
                kind: kind.to_owned(),
                success,
            });
    }

    fn on_saf_root(&self, root: SafRoot) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::SafRoot(root));
    }

    fn on_a11y_action(&self, action: A11yAction) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::A11yAction(action));
    }

    fn on_a11y_injected(&self, injected: bool) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::A11yInjected(injected));
    }

    fn on_bridge_attached(&self) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::BridgeAttached);
    }

    fn on_back_pressed(&self) -> bool {
        let handled = self.back_pressed_result.load(Ordering::SeqCst);
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(JniEvent::BackPressed { handled });
        handled
    }
}

/// [`A11yHost`] fake that counts publications and raises.
#[derive(Debug, Default)]
pub struct FakeA11yHost {
    updates: AtomicUsize,
    raises: Mutex<Vec<()>>,
}

impl FakeA11yHost {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn update_count(&self) -> usize {
        self.updates.load(Ordering::SeqCst)
    }
    pub fn raise_count(&self) -> usize {
        self.raises.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

impl A11yHost for FakeA11yHost {
    type Update = ();
    type Events = ();

    fn update(&self, factory: Box<dyn FnOnce() -> Self::Update + Send>) {
        factory();
        self.updates.fetch_add(1, Ordering::SeqCst);
    }

    fn raise(&self, events: Self::Events) {
        self.raises
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(events);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn request_codes_round_trip_and_unknown_is_rejected() {
        for kind in [
            SafRequestKind::OpenDocument,
            SafRequestKind::OpenTree,
            SafRequestKind::CreateDocument,
        ] {
            assert_eq!(
                SafRequestKind::from_request_code(kind.request_code()),
                Some(kind)
            );
        }
        assert_eq!(SafRequestKind::from_request_code(0), None);
        assert_eq!(SafRequestKind::from_request_code(-1), None);
    }

    #[test]
    fn a11y_actions_expose_stable_node_ids() {
        let actions = [
            A11yAction::Activate(7),
            A11yAction::Focus(7),
            A11yAction::Select(9),
            A11yAction::Dismiss(11),
        ];
        assert_eq!(actions[0].node_id(), 7);
        assert_eq!(actions[2].node_id(), 9);
        assert_eq!(actions[3].node_id(), 11);
        assert_ne!(actions[0], actions[1]);
    }

    #[test]
    fn facade_records_callbacks_in_order() {
        let fake = FakeJni::new();
        fake.on_bridge_attached();
        let uri = "content://com.example.provider/document/42".to_owned();
        fake.on_saf_result(SafRequestKind::OpenDocument, std::slice::from_ref(&uri));
        fake.on_saf_permissions_changed(
            std::slice::from_ref(&uri),
            &[SAF_GRANT_READ | SAF_GRANT_WRITE],
        );
        fake.on_a11y_action(A11yAction::Activate(42));
        fake.on_a11y_injected(true);

        assert_eq!(
            fake.events(),
            vec![
                JniEvent::BridgeAttached,
                JniEvent::SafResult {
                    request: SafRequestKind::OpenDocument,
                    uris: vec![uri.clone()],
                },
                JniEvent::SafPermissions {
                    uris: vec![uri],
                    granted_flags: vec![SAF_GRANT_READ | SAF_GRANT_WRITE],
                },
                JniEvent::A11yAction(A11yAction::Activate(42)),
                JniEvent::A11yInjected(true),
            ]
        );
    }

    #[test]
    fn permissions_result_is_recorded_with_parallel_grants() {
        let fake = FakeJni::new();
        let permissions = vec![
            "android.permission.READ_MEDIA_IMAGES".to_owned(),
            "android.permission.READ_MEDIA_AUDIO".to_owned(),
        ];
        fake.on_permissions_result(&permissions, &[PERMISSION_GRANTED, PERMISSION_DENIED]);
        // A cancelled dialog forwards two empty arrays verbatim.
        fake.on_permissions_result(&[], &[]);

        assert_eq!(
            fake.events(),
            vec![
                JniEvent::PermissionsResult {
                    permissions: permissions.clone(),
                    grant_results: vec![PERMISSION_GRANTED, PERMISSION_DENIED],
                },
                JniEvent::PermissionsResult {
                    permissions: Vec::new(),
                    grant_results: Vec::new(),
                },
            ]
        );
        assert_eq!(PERMISSION_GRANTED, 0);
        assert_eq!(PERMISSION_DENIED, -1);
    }

    #[test]
    fn consent_result_is_recorded_with_kind_and_success() {
        let fake = FakeJni::new();
        fake.on_consent_result("trash", true);
        fake.on_consent_result("restore", false);
        fake.on_consent_result("delete", true);

        assert_eq!(
            fake.events(),
            vec![
                JniEvent::ConsentResult {
                    kind: "trash".to_owned(),
                    success: true,
                },
                JniEvent::ConsentResult {
                    kind: "restore".to_owned(),
                    success: false,
                },
                JniEvent::ConsentResult {
                    kind: "delete".to_owned(),
                    success: true,
                },
            ]
        );
    }

    #[test]
    fn back_press_defaults_to_unhandled_and_is_recorded() {
        let fake = FakeJni::new();
        assert!(!fake.back_pressed_result());
        // Unarmed, the fake mirrors the trait default: not consumed, so
        // Java would run the default chain (activity finish).
        assert!(!fake.on_back_pressed());
        assert_eq!(
            fake.events(),
            vec![JniEvent::BackPressed { handled: false }]
        );
    }

    #[test]
    fn back_press_configured_result_propagates_and_is_recorded() {
        let fake = FakeJni::new();
        fake.set_back_pressed_result(true);
        assert!(fake.back_pressed_result());
        assert!(
            fake.on_back_pressed(),
            "an armed consumed answer must reach the synchronous caller"
        );
        fake.set_back_pressed_result(false);
        assert!(!fake.on_back_pressed());
        assert_eq!(
            fake.events(),
            vec![
                JniEvent::BackPressed { handled: true },
                JniEvent::BackPressed { handled: false },
            ]
        );
    }

    #[test]
    fn default_facade_back_press_is_unhandled() {
        /// Minimal facade relying on every default method; proves an older
        /// implementation that predates `on_back_pressed` still compiles
        /// and answers "not consumed" instead of failing to build.
        struct LegacyFacade;

        impl JniFacade for LegacyFacade {
            fn on_saf_result(&self, _request: SafRequestKind, _uris: &[String]) {}

            fn on_saf_permissions_changed(&self, _uris: &[String], _granted_flags: &[i32]) {}

            fn on_saf_failure(&self, _request: SafRequestKind, _message: &str) {}

            fn on_a11y_action(&self, _action: A11yAction) {}

            fn on_a11y_injected(&self, _injected: bool) {}
        }

        assert!(!LegacyFacade.on_back_pressed());
    }

    #[test]
    fn a11y_host_fakes_build_lazily_and_count_raises() {
        let host = FakeA11yHost::new();
        // `A11yHost::update` takes a `'static` boxed closure, so share the
        // observed flag through an owned atomic rather than borrowing a local.
        let built = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&built);
        host.update(Box::new(move || {
            seen.store(true, Ordering::SeqCst);
        }));
        assert!(built.load(Ordering::SeqCst));
        assert_eq!(host.update_count(), 1);
        host.raise(());
        assert_eq!(host.raise_count(), 1);

        let fallback = CountingA11yHost::default();
        fallback.update(Box::new(|| {}));
        assert_eq!(fallback.update_count(), 1);
    }

    #[test]
    fn facade_replacement_wins_on_activity_recreation() {
        let first = Arc::new(FakeJni::new());
        let second = Arc::new(FakeJni::new());
        set_facade(Arc::clone(&first) as Arc<dyn JniFacade>).expect("first install");
        set_facade(Arc::clone(&second) as Arc<dyn JniFacade>).expect("replacement install");
        let installed = facade().expect("installed facade");
        installed.on_bridge_attached();
        assert!(
            first.events().is_empty(),
            "stale facade must not receive callbacks"
        );
        assert_eq!(second.events(), vec![JniEvent::BridgeAttached]);
    }

    #[test]
    fn default_root_selection_prefers_external_then_internal() {
        // External present wins, even when internal is also available.
        assert_eq!(
            select_default_root(
                Some("/storage/emulated/0/Android/data/x/files"),
                Some("/data/x/files")
            ),
            "/storage/emulated/0/Android/data/x/files"
        );
        // External unavailable (null) falls back to the internal files dir.
        assert_eq!(
            select_default_root(None, Some("/data/data/com.exapps.sovera/files")),
            "/data/data/com.exapps.sovera/files"
        );
        // Both unavailable is the "/" last resort.
        assert_eq!(select_default_root(None, None), "/");
    }

    #[test]
    fn default_root_selection_skips_empty_candidates() {
        assert_eq!(select_default_root(Some(""), Some("/files")), "/files");
        assert_eq!(select_default_root(Some(""), Some("")), "/");
        assert_eq!(select_default_root(Some(""), None), "/");
        assert_eq!(select_default_root(None, Some("")), "/");
    }

    #[test]
    fn auto_pick_requires_all_gates_open() {
        // The one firing combination: no grant, never requested,
        // reconciled, and the user has interacted.
        assert!(should_auto_pick(false, false, true, true));
        // Any single gate closed blocks the picker.
        assert!(!should_auto_pick(true, false, true, true));
        assert!(!should_auto_pick(false, true, true, true));
        assert!(!should_auto_pick(false, false, false, true));
        assert!(!should_auto_pick(false, false, true, false));
        assert!(!should_auto_pick(true, true, false, false));
    }

    #[test]
    fn auto_pick_guard_is_once_until_a_grant_succeeds() {
        let mut guard = AutoPickGuard::new();
        assert!(!guard.requested());
        assert!(guard.should_request(false, true, true));

        guard.record_request();
        assert!(guard.requested());
        assert!(!guard.should_request(false, true, true));

        // Only a grant success re-arms it.
        guard.record_grant();
        assert!(!guard.requested());
        assert!(guard.should_request(false, true, true));

        // A fresh grant cycle can consume the shot again, exactly once.
        guard.record_request();
        assert!(!guard.should_request(false, true, true));
    }

    #[test]
    fn wire_tokens_match_the_landed_saf_contract() {
        assert_eq!(SAF_KIND_FILE, "file");
        assert_eq!(SAF_KIND_DIR, "dir");
        assert_eq!(SAF_KIND_VIRTUAL, "virtual");
        assert_eq!(SAF_ERR_NOT_FOUND, "NOT_FOUND");
        assert_eq!(SAF_ERR_PERMISSION_DENIED, "PERMISSION_DENIED");
        assert_eq!(SAF_ERR_UNSUPPORTED, "UNSUPPORTED");
        assert_eq!(SAF_ERR_IO, "IO");
        // FLAG_SUPPORTS_WRITE is the only write-capability source (SAF-6).
        assert_ne!(DOCUMENT_FLAG_SUPPORTS_WRITE, 0);
        assert_ne!(DOCUMENT_FLAG_SUPPORTS_DELETE, DOCUMENT_FLAG_SUPPORTS_WRITE);
    }
}
