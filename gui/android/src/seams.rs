// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Typed, JNI-free integration seams for the M4 bridge agents.
//!
//! ADR-0016 D5 confines unsafe code to `gui/native/src/android/` (three
//! narrowly scoped sites: the `JNIEnv` borrow, the Activity promotion
//! borrow, and the adapter construction) and the single site in
//! `crates/sovera-vfs/src/saf.rs`. This module therefore carries **no** JNI
//! types, no raw pointers and no unsafe code: only opaque ids, owned
//! strings and boxed safe callbacks cross the boundary.
//!
//! The shapes here deliberately mirror
//! `sovera_gui_native::android::contract::{A11yAction, SafRequestKind,
//! JniFacade}` so that replacing these local seams with the real bridge is a
//! mechanical hand-off. That module is owned by another agent and is not yet
//! re-exported from `sovera-gui-native`, hence the local copies stay here.
//!
//! `android_main` calls [`inject_a11y`] and [`register_saf_host`]. Both are
//! inert no-ops until the bridge agent installs implementations with
//! [`install_a11y_injector`] / [`install_saf_host_bridge`]. The Java helpers
//! `A11yBridge` (root `View`) and `SafBridge` are owned by that agent and are
//! intentionally absent from this crate.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, OnceLock};

use accesskit::NodeId;
use sovera_a11y::{
    A11yIntent, ALERT_ID, DIALOG_ID, LIST_ID, PREVIEW_ID, ROOT_ID, STATUS_ID, TAB_ID_BASE,
    node_id_for_row, row_index_from_node_id as a11y_row_index_from_node_id,
};
use sovera_gui::{GuiAction, a11y_intent_for_gui_action};
use sovera_vfs::SafCaps;

/// Opaque, safe handle for the Android host `View` supplied by `A11yBridge`.
///
/// The bridge agent converts its JNI-local `jobject` into this id on the UI
/// thread; this crate never sees or caches a `JNIEnv`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct A11yHostView(u64);

impl A11yHostView {
    /// Placeholder used at first attach, before the Java helper reports the id.
    pub const fn pending() -> Self {
        Self(0)
    }

    /// Wraps a host-assigned identifier. No ownership is implied.
    pub const fn from_host_id(id: u64) -> Self {
        Self(id)
    }

    /// Returns the opaque identifier for the bridge to map back to its `View`.
    pub const fn host_id(self) -> u64 {
        self.0
    }
}

/// JNI-free mirror of the bridge agent's `A11yAction`.
///
/// The authoritative enum is `sovera_a11y::A11yIntent`; this wire form keeps
/// `sovera-gui-android` compilable while that contract is being wired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11yActionWire {
    Activate(u64),
    Focus(u64),
    Select(u64),
    Dismiss(u64),
}

impl A11yActionWire {
    /// Stable node id carried from `accesskit::NodeId`.
    pub const fn node_id(self) -> u64 {
        match self {
            Self::Activate(id) | Self::Focus(id) | Self::Select(id) | Self::Dismiss(id) => id,
        }
    }
}

/// Callback used by the AccessKit host to report TalkBack actions.
pub type A11yIntentSink = Arc<dyn Fn(A11yActionWire) + Send + Sync>;

/// Stable node id of a canonical [`A11yIntent`], without naming AccessKit types.
pub fn intent_node_id(intent: A11yIntent) -> u64 {
    match intent {
        A11yIntent::Activate(node)
        | A11yIntent::Focus(node)
        | A11yIntent::Select(node)
        | A11yIntent::Dismiss(node) => u64::from(node),
    }
}

/// Inverts the canonical *snapshot* row id scheme.
///
/// `sovera_a11y::tree_for_snapshot` gives row `index` the id
/// `node_id_for_row(index + 1)`; we invert with the landed canonical helper
/// `sovera_a11y::row_index_from_node_id` and then round-trip through
/// `node_id_for_row` to reject stale ids. The index is range-checked against
/// the current row count, so reserved and unknown node ids can never become a
/// row index.
pub fn row_index_from_node_id(node_id: u64, row_count: usize) -> Option<usize> {
    let node = NodeId::from(node_id);
    // Chrome ids are disjoint from rows in the canonical tree. Reject them
    // explicitly in addition to the canonical inverse, so a stale or malicious
    // id can never reach a row action.
    if matches!(
        node_id,
        ROOT_ID | LIST_ID | STATUS_ID | ALERT_ID | DIALOG_ID | PREVIEW_ID
    ) || node_id >= TAB_ID_BASE
    {
        return None;
    }
    let index = a11y_row_index_from_node_id(node)?;
    (index < row_count && node_id_for_row(index + 1) == node).then_some(index)
}

/// Validate a canonical intent against the current row count, then delegate the
/// action choice to the desktop's canonical mapping (ADR-0016 D3).
///
/// Row intents must round-trip through `row_index_from_node_id` (out-of-range
/// and chrome ids return `None`); `Dismiss` on a tab or on the dialog is the
/// one non-row case delegated unchanged, so TalkBack users can close a tab
/// or dismiss a dialog exactly as on desktop. Every other combination
/// returns `None`; `GuiApp::handle_action` remains the only mutation path.
pub fn validated_a11y_action(
    intent: A11yIntent,
    row_count: usize,
    label: &str,
) -> Option<GuiAction> {
    let node_id = intent_node_id(intent);
    if let A11yIntent::Dismiss(_) = intent
        && (node_id == DIALOG_ID || (TAB_ID_BASE..STATUS_ID).contains(&node_id))
    {
        return a11y_intent_for_gui_action(intent, label);
    }
    let index = row_index_from_node_id(node_id, row_count)?;
    let node = node_id_for_row(index + 1);
    let validated = match intent {
        A11yIntent::Activate(_) => A11yIntent::Activate(node),
        A11yIntent::Focus(_) => A11yIntent::Focus(node),
        A11yIntent::Select(_) => A11yIntent::Select(node),
        A11yIntent::Dismiss(_) => A11yIntent::Dismiss(node),
    };
    a11y_intent_for_gui_action(validated, label)
}

/// Maps the JNI-free wire form onto the canonical validated action.
pub fn map_a11y_intent(action: A11yActionWire, row_count: usize, label: &str) -> Option<GuiAction> {
    let node = NodeId::from(action.node_id());
    let intent = match action {
        A11yActionWire::Activate(_) => A11yIntent::Activate(node),
        A11yActionWire::Focus(_) => A11yIntent::Focus(node),
        A11yActionWire::Select(_) => A11yIntent::Select(node),
        A11yActionWire::Dismiss(_) => A11yIntent::Dismiss(node),
    };
    validated_a11y_action(intent, row_count, label)
}

/// AccessKit host seam, implemented in `gui/native/src/android/a11y.rs`.
pub trait A11yInjector: Send + Sync {
    /// Inject once, after the root view attaches, on the UI thread only.
    fn inject_a11y(&self, view: A11yHostView, intent_sink: A11yIntentSink);
}

/// SAF document mode requested from Rust; mirrors `SafRequestKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafMode {
    OpenDocument,
    OpenTree,
    CreateDocument,
}

/// SAF request sent to the Java `SafBridge` through its JNI facade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafRequest {
    pub mode: SafMode,
    pub mime: String,
}

/// SAF result delivered as a `content://` URI string (no JNI types).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafResult {
    pub uri: String,
    pub display_name: String,
}

/// Callback invoked on the Slint UI thread with a SAF result.
pub type SafResultSink = Arc<dyn Fn(SafResult) + Send + Sync>;

/// `Intent.FLAG_GRANT_READ_URI_PERMISSION`: mirrors
/// `sovera_gui_native::android::contract::SAF_GRANT_READ` (kept local for
/// the same seam-mirroring reason as the shapes above).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const SAF_GRANT_READ: i32 = 1;

/// `Intent.FLAG_GRANT_WRITE_URI_PERMISSION`: mirrors
/// `sovera_gui_native::android::contract::SAF_GRANT_WRITE`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const SAF_GRANT_WRITE: i32 = 2;

/// Builds the backend capability envelope from a delivered root's flags.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn saf_caps_from_flags(write: bool, persist: bool, list_tree: bool) -> SafCaps {
    SafCaps::new(write, persist, list_tree)
}

/// Capabilities only ever grow while roots accumulate; a revoked root rebuilds
/// the backend from scratch instead of subtracting from this union.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn merge_saf_caps(current: SafCaps, added: SafCaps) -> SafCaps {
    SafCaps::new(
        current.write || added.write,
        current.persist || added.persist,
        current.list_tree || added.list_tree,
    )
}

/// Whether a SAF URI addresses a document tree rather than a single document.
///
/// Tree URIs are built by `DocumentsContract` tree helpers and structurally
/// carry a `/tree/` segment (`content://…/tree/…`), unlike document URIs
/// (`content://…/document/…`). Only the segment position is inspected; the
/// opaque remainder is never interpreted (or logged).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn is_tree_uri(uri: &str) -> bool {
    uri.contains("/tree/")
}

/// Capability envelope for grants restored from persisted permissions.
///
/// The retained set comes from `ContentResolver.getPersistedUriPermissions`
/// (Java `SafBridge.reconcilePermissions`) and is authoritative: every
/// retained URI is by definition persisted (`persist`), and tree URIs add
/// `list_tree` (without it `SafBackend::read_dir` refuses a restored tree).
///
/// `granted_flags` carries, per retained URI, the live
/// `Intent.FLAG_GRANT_*` bits probed at reconciliation time (the URI and
/// its tree ancestor; WS8 MEDIUM-2): `write` is claimed only when some
/// retained URI's bits carry [`SAF_GRANT_WRITE`]. A URI with no entry (or
/// zero bits — the pre-flags reconciliation path) contributes no write
/// claim, preserving the old conservative behaviour for that root.
///
/// The envelope is rebuilt from the retained set and its flags alone —
/// never merged with a previous envelope — so revoking the last
/// write-capable root shrinks `write` back to false instead of letting the
/// backend claim write session-wide. An empty retained set is
/// `SafCaps::none()` regardless of any flags supplied for other URIs.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn restored_caps(
    granted_flags: &BTreeMap<String, i32>,
    retained: &BTreeSet<String>,
) -> SafCaps {
    if retained.is_empty() {
        return SafCaps::none();
    }
    let write = retained
        .iter()
        .any(|uri| granted_flags.get(uri).copied().unwrap_or(0) & SAF_GRANT_WRITE != 0);
    let list_tree = retained.iter().any(|uri| is_tree_uri(uri));
    SafCaps::new(write, true, list_tree)
}

/// SAF host seam, implemented by the Java `SafBridge` plus a Rust facade.
pub trait SafHostBridge: Send + Sync {
    /// Registers where Android Activity results are delivered.
    fn register_result_sink(&self, sink: SafResultSink);
    /// Starts an Activity Result contract on the UI thread.
    fn request(&self, request: SafRequest);
}

/// Installation error for a seam that another agent has already filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeamError {
    AlreadyInstalled,
}

impl fmt::Display for SeamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyInstalled => formatter.write_str("JNI seam already installed"),
        }
    }
}

/// Typed seam for attaching the Java bridge from the UI thread.
///
/// The JNI agent implements this in `gui/native/src/android/jni.rs`, where the
/// two permitted `unsafe` sites live. It must call `SoveraBridge.init(Activity)`
/// **after** `set_facade`, `configure_a11y` and `register_android_saf` have
/// succeeded. This crate never sees a `JNIEnv` or an `Activity`.
pub trait JavaBridgeAttacher: Send + Sync {
    fn attach(&self);
}

/// Opaque handle for the unowned global Activity reference exposed by
/// `android_activity::AndroidApp::activity_as_ptr()`.
///
/// Casting the pointer to `usize` is safe. Converting it into an owned
/// `jni::GlobalRef` is **not** safe here (ADR-0016 D5 forbids unsafe in this
/// crate), and the backend's pointer is already a global reference: do not
/// wrap it in `AutoLocal`/`GlobalRef` a second time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JavaActivityHandle(usize);

impl JavaActivityHandle {
    /// Carries the backend's unowned global reference across the seam.
    pub fn from_ptr(ptr: *mut std::ffi::c_void) -> Self {
        Self(ptr as usize)
    }

    /// Opaque value for the JNI agent to map back to its `jobject`.
    pub const fn raw(self) -> usize {
        self.0
    }
}

/// Implemented by the JNI agent, where the permitted unsafe JNI sites live.
pub trait JavaActivitySupplier: Send + Sync {
    fn set_activity(&self, handle: JavaActivityHandle);
}

static A11Y_INJECTOR: OnceLock<Arc<dyn A11yInjector>> = OnceLock::new();
static SAF_BRIDGE: OnceLock<Arc<dyn SafHostBridge>> = OnceLock::new();
static JAVA_ATTACHER: OnceLock<Arc<dyn JavaBridgeAttacher>> = OnceLock::new();
static JAVA_ACTIVITY_SUPPLIER: OnceLock<Arc<dyn JavaActivitySupplier>> = OnceLock::new();

/// Installs the real AccessKit injector. Called by the bridge agent once.
pub fn install_a11y_injector(injector: Arc<dyn A11yInjector>) -> Result<(), SeamError> {
    A11Y_INJECTOR
        .set(injector)
        .map_err(|_| SeamError::AlreadyInstalled)
}

/// Installs the real SAF host bridge. Called by the bridge agent once.
pub fn install_saf_host_bridge(bridge: Arc<dyn SafHostBridge>) -> Result<(), SeamError> {
    SAF_BRIDGE
        .set(bridge)
        .map_err(|_| SeamError::AlreadyInstalled)
}

/// Reserve point: `// M4-JNI: AccessKit root view hook`.
///
/// Returns `false` until the bridge agent installs an injector, so the shell
/// stays runnable while the accessibility agent works in parallel.
pub fn inject_a11y(view: A11yHostView, intent_sink: A11yIntentSink) -> bool {
    let Some(injector) = A11Y_INJECTOR.get() else {
        return false;
    };
    injector.inject_a11y(view, intent_sink);
    true
}

/// Reserve point: `// M4-JNI: SAF host bridge`.
///
/// Returns `false` until the bridge agent installs a SAF implementation.
pub fn register_saf_host(sink: SafResultSink) -> bool {
    let Some(bridge) = SAF_BRIDGE.get() else {
        return false;
    };
    bridge.register_result_sink(sink);
    true
}

/// Installs the JNI agent's Java-bridge attacher (once).
pub fn install_java_bridge_attacher(
    attacher: Arc<dyn JavaBridgeAttacher>,
) -> Result<(), SeamError> {
    JAVA_ATTACHER
        .set(attacher)
        .map_err(|_| SeamError::AlreadyInstalled)
}

/// Installs the JNI agent's Activity supplier (once).
pub fn install_java_activity_supplier(
    supplier: Arc<dyn JavaActivitySupplier>,
) -> Result<(), SeamError> {
    JAVA_ACTIVITY_SUPPLIER
        .set(supplier)
        .map_err(|_| SeamError::AlreadyInstalled)
}

/// Supplies the unowned Activity global ref from `AndroidApp` to the JNI agent.
/// Returns `false` until a supplier is installed; never takes ownership.
pub fn set_java_activity(handle: JavaActivityHandle) -> bool {
    let Some(supplier) = JAVA_ACTIVITY_SUPPLIER.get() else {
        return false;
    };
    supplier.set_activity(handle);
    true
}

/// Calls `SoveraBridge.init(Activity)` through the typed seam, if installed.
/// Returns `false` until the JNI agent installs an attacher.
pub fn attach_java_bridge() -> bool {
    let Some(attacher) = JAVA_ATTACHER.get() else {
        return false;
    };
    attacher.attach();
    true
}

/// Starts a SAF document request through the installed bridge, if any.
pub fn request_saf(request: SafRequest) -> bool {
    let Some(bridge) = SAF_BRIDGE.get() else {
        return false;
    };
    bridge.request(request);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_node_ids_are_inverted_and_range_checked() {
        let row_count = 5;
        // Snapshot rows use node_id_for_row(index + 1): row 0 is id 3, not 0.
        assert_eq!(
            row_index_from_node_id(node_id_for_row(1).0, row_count),
            Some(0)
        );
        assert_eq!(
            row_index_from_node_id(node_id_for_row(row_count).0, row_count),
            Some(row_count - 1)
        );
        assert_eq!(
            row_index_from_node_id(node_id_for_row(row_count + 1).0, row_count),
            None
        );
        // Reserved chrome ids and unknown ids are never rows.
        for id in [
            ROOT_ID,
            LIST_ID,
            TAB_ID_BASE,
            TAB_ID_BASE + 1,
            STATUS_ID,
            ALERT_ID,
            DIALOG_ID,
            PREVIEW_ID,
            u64::MAX,
        ] {
            assert_eq!(row_index_from_node_id(id, row_count), None, "id {id}");
        }
        assert_eq!(row_index_from_node_id(node_id_for_row(1).0, 0), None);
    }

    #[test]
    fn talkback_actions_only_touch_validated_rows() {
        let row_count = 5;
        let first = node_id_for_row(1).0; // snapshot row 0
        let last = node_id_for_row(row_count).0; // snapshot row 4

        // GuiAction derives Debug only, so match variants rather than compare.
        assert!(matches!(
            map_a11y_intent(A11yActionWire::Focus(first), row_count, "a.txt"),
            Some(GuiAction::Select(0))
        ));
        assert!(matches!(
            map_a11y_intent(A11yActionWire::Select(first), row_count, "a.txt"),
            Some(GuiAction::Select(0))
        ));
        assert!(matches!(
            map_a11y_intent(A11yActionWire::Select(last), row_count, "e.txt"),
            Some(GuiAction::Select(4))
        ));
        assert!(matches!(
            map_a11y_intent(A11yActionWire::Activate(last), row_count, "e.txt"),
            Some(GuiAction::Open(path)) if path.as_str() == "e.txt"
        ));

        // A node id must never become a mark/toggle action.
        assert!(!matches!(
            map_a11y_intent(A11yActionWire::Select(first), row_count, "a.txt"),
            Some(GuiAction::ToggleMark(_))
        ));

        // Dismiss is the one non-row verb delegated to the desktop mapping:
        // tabs close and the dialog dismisses, as on desktop.
        assert!(matches!(
            map_a11y_intent(A11yActionWire::Dismiss(TAB_ID_BASE), row_count, "x"),
            Some(GuiAction::CloseTab)
        ));
        assert!(matches!(
            map_a11y_intent(A11yActionWire::Dismiss(DIALOG_ID), row_count, "x"),
            Some(GuiAction::Help)
        ));

        // Out-of-range rows and the remaining non-row/unknown ids are
        // ignored for every verb (Dismiss included).
        let ignored = [
            node_id_for_row(row_count + 1).0,
            ROOT_ID,
            LIST_ID,
            TAB_ID_BASE,
            TAB_ID_BASE + 2,
            STATUS_ID,
            ALERT_ID,
            DIALOG_ID,
            PREVIEW_ID,
            u64::MAX,
        ];
        for id in ignored {
            for action in [
                A11yActionWire::Activate(id),
                A11yActionWire::Focus(id),
                A11yActionWire::Select(id),
                A11yActionWire::Dismiss(id),
            ] {
                // Tab-range and dialog dismissals are delegated (asserted
                // above); everything else must be ignored.
                let delegated_dismiss = matches!(action, A11yActionWire::Dismiss(_))
                    && (id == DIALOG_ID || (TAB_ID_BASE..STATUS_ID).contains(&id));
                if delegated_dismiss {
                    continue;
                }
                assert!(
                    map_a11y_intent(action, row_count, "x").is_none(),
                    "id {id} must be ignored"
                );
            }
        }
        assert!(map_a11y_intent(A11yActionWire::Select(first), 0, "a").is_none());
    }

    #[test]
    fn saf_capabilities_are_built_from_flags_and_merge_monotonically() {
        let none = saf_caps_from_flags(false, false, false);
        let open = saf_caps_from_flags(false, false, false);
        let tree = saf_caps_from_flags(true, true, true);
        assert_eq!(merge_saf_caps(none, open), none);
        let merged = merge_saf_caps(open, tree);
        assert_eq!(merged, tree);
        assert_eq!(merge_saf_caps(merged, none), merged);
        // A partial grant never silently gains the missing capability.
        let partial = saf_caps_from_flags(true, false, false);
        assert!(!merge_saf_caps(none, partial).persist);
        assert!(!merge_saf_caps(none, partial).list_tree);
    }

    #[test]
    fn restored_caps_come_from_the_persisted_set_and_its_flags() {
        let tree = String::from("content://com.example.documents/tree/primary%3ADocuments");
        let document = String::from("content://com.example.documents/document/primary%3Afile.txt");

        assert!(is_tree_uri(&tree));
        assert!(!is_tree_uri(&document));

        let flags = |entries: &[(&String, i32)]| -> BTreeMap<String, i32> {
            entries
                .iter()
                .map(|(uri, bits)| ((*uri).clone(), *bits))
                .collect()
        };

        // Empty retained set: the authoritative envelope is empty, even
        // when flags claim write for URIs that are not retained.
        assert_eq!(
            restored_caps(&BTreeMap::new(), &BTreeSet::new()),
            SafCaps::none()
        );
        assert_eq!(
            restored_caps(
                &flags(&[(&tree, SAF_GRANT_READ | SAF_GRANT_WRITE)]),
                &BTreeSet::new()
            ),
            SafCaps::none()
        );

        // No flags entry (the pre-flags reconciliation path): persisted and
        // listable, but no write claim is invented.
        let restored = restored_caps(&BTreeMap::new(), &BTreeSet::from([tree.clone()]));
        assert!(restored.persist);
        assert!(restored.list_tree);
        assert!(!restored.write);

        // READ alone never claims write.
        let restored = restored_caps(
            &flags(&[(&tree, SAF_GRANT_READ)]),
            &BTreeSet::from([tree.clone()]),
        );
        assert!(restored.persist && restored.list_tree && !restored.write);

        // WRITE in the reconciled bits survives the restore (WS8 MEDIUM-2).
        let restored = restored_caps(
            &flags(&[(&tree, SAF_GRANT_READ | SAF_GRANT_WRITE)]),
            &BTreeSet::from([tree.clone()]),
        );
        assert!(restored.persist && restored.list_tree && restored.write);

        // A restored writable document persists and writes, without tree
        // listing.
        let restored = restored_caps(
            &flags(&[(&document, SAF_GRANT_WRITE)]),
            &BTreeSet::from([document.clone()]),
        );
        assert!(restored.persist && restored.write && !restored.list_tree);

        // The envelope is the union over retained URIs only: a write bit
        // on a retained document upgrades the shared envelope even when
        // the tree itself is read-only, and flags for non-retained URIs
        // never leak in.
        let restored = restored_caps(
            &flags(&[
                (&tree, SAF_GRANT_READ),
                (&document, SAF_GRANT_READ | SAF_GRANT_WRITE),
            ]),
            &BTreeSet::from([tree.clone(), document.clone()]),
        );
        assert!(restored.write && restored.persist && restored.list_tree);
        let restored = restored_caps(
            &flags(&[(&String::from("content://other/tree/x"), SAF_GRANT_WRITE)]),
            &BTreeSet::from([tree.clone()]),
        );
        assert!(!restored.write && restored.persist && restored.list_tree);
    }

    #[test]
    fn opaque_view_round_trips_without_jni_types() {
        let view = A11yHostView::from_host_id(42);
        assert_eq!(view.host_id(), 42);
        assert_eq!(A11yHostView::pending().host_id(), 0);
        assert_eq!(A11yActionWire::Select(7).node_id(), 7);
    }

    #[test]
    fn unset_seams_are_inert() {
        let intent_seen = Arc::new(std::sync::Mutex::new(false));
        let seen = Arc::clone(&intent_seen);
        assert!(!inject_a11y(
            A11yHostView::pending(),
            Arc::new(move |_| *seen.lock().unwrap() = true),
        ));
        assert!(!register_saf_host(Arc::new(|_| {})));
        assert!(!request_saf(SafRequest {
            mode: SafMode::OpenDocument,
            mime: String::from("text/plain"),
        }));
        assert!(!*intent_seen.lock().unwrap());
    }
}
