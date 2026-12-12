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
use sovera_core::RootId;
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

/// Per-root SAF capabilities for exactly one granted root.
///
/// This is the mobile Local tab's truth, keyed by root string in
/// `bridge::FacadeState`: a write bit on one root must never appear as a
/// write claim on another (the old global-union bug). `persist` and
/// `list_tree` are deliberately absent — they are backend-envelope facts
/// (`SafCaps`, see [`restored_envelope_for_root`]), not per-root read/write
/// truth for the UI. Current `SafCaps` fields are `{write, persist,
/// list_tree}`; there is no `read` field there, so `read` is new here and
/// `write` maps across unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RootCaps {
    /// `Intent.FLAG_GRANT_READ_URI_PERMISSION` held for this root.
    pub read: bool,
    /// `Intent.FLAG_GRANT_WRITE_URI_PERMISSION` held for this root.
    pub write: bool,
}

impl RootCaps {
    /// Builds per-root capabilities.
    pub const fn new(read: bool, write: bool) -> Self {
        Self { read, write }
    }

    /// No capabilities; no claim is made for this root.
    #[allow(dead_code)]
    pub const fn none() -> Self {
        Self {
            read: false,
            write: false,
        }
    }
}

/// Derives one root's [`RootCaps`] from its granted-flags bitmask alone.
///
/// Unknown bits are ignored: only [`SAF_GRANT_READ`] and [`SAF_GRANT_WRITE`]
/// ever become claims.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn saf_caps_for_root(flags_bits: i32) -> RootCaps {
    RootCaps::new(
        flags_bits & SAF_GRANT_READ != 0,
        flags_bits & SAF_GRANT_WRITE != 0,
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

/// Per-root capabilities for every grant restored from persisted
/// permissions, keyed by the retained root string itself.
///
/// The retained set comes from `ContentResolver.getPersistedUriPermissions`
/// (Java `SafBridge.reconcilePermissions`) and is authoritative for *which*
/// roots exist; `flags` carries, per retained root, the live
/// `Intent.FLAG_GRANT_*` bits probed at reconciliation time (the URI and
/// its tree ancestor; WS8 MEDIUM-2). Each root's `read`/`write` come from
/// that root's own bits only — a write bit on one root never leaks into
/// another root's entry. A retained root with no flags entry (or zero
/// bits — the pre-flags reconciliation path) is present with
/// [`RootCaps::none()`]: membership is known, capabilities are not
/// claimed. Flags for non-retained roots never appear in the map.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn restored_caps_for_roots(
    retained: &BTreeSet<String>,
    flags: &BTreeMap<String, i32>,
) -> BTreeMap<String, RootCaps> {
    retained
        .iter()
        .map(|root| {
            (
                root.clone(),
                saf_caps_for_root(flags.get(root).copied().unwrap_or(0)),
            )
        })
        .collect()
}

/// Backend envelope for one restored root, preserving the old
/// `restored_caps` semantics *per root*: a retained root is by definition
/// persisted (`persist = true`), tree URIs add `list_tree` (without it
/// `SafBackend::read_dir` refuses a restored tree), and `write` comes
/// from that root's own bits. The backend (`SafBackend` in `sovera-vfs`)
/// still takes one global [`SafCaps`] envelope in this slice, so
/// [`backend_caps_for_roots`] folds these per-root envelopes into it as
/// the safety floor; the per-root map above remains the UI's truth.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn restored_envelope_for_root(uri: &str, flags_bits: i32) -> SafCaps {
    SafCaps::new(saf_caps_for_root(flags_bits).write, true, is_tree_uri(uri))
}

/// Recomputes the backend's global [`SafCaps`] envelope from the current
/// per-root envelopes.
///
/// This replaces the old pairwise `merge_saf_caps` monotonic union: the
/// result is rebuilt from the map that exists *now*, so revoking the last
/// write-capable (or last tree) root shrinks the envelope back instead of
/// letting the backend claim that capability session-wide. An empty map
/// is [`SafCaps::none()`].
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn backend_caps_for_roots(envelopes: &BTreeMap<String, SafCaps>) -> SafCaps {
    envelopes.values().fold(SafCaps::none(), |current, added| {
        SafCaps::new(
            current.write || added.write,
            current.persist || added.persist,
            current.list_tree || added.list_tree,
        )
    })
}

/// `PackageManager.PERMISSION_GRANTED` (0), delivered in the parallel
/// `int[]` of a runtime-permission result (`MediaBridge` /
/// `nativeOnPermissionsResult`). Mirrors
/// `sovera_gui_native::android::contract::PERMISSION_GRANTED` (kept local
/// for the same seam-mirroring reason as the SAF grant bits above).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const PERMISSION_GRANTED: i32 = 0;

/// Runtime permission names the Explorer Library requests, verbatim from
/// `MediaBridge` (`Manifest.permission.*` values). Unknown names in a
/// result batch are ignored by [`MediaPermissions::apply_results`].
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const MEDIA_PERMISSION_IMAGES: &str = "android.permission.READ_MEDIA_IMAGES";
/// See [`MEDIA_PERMISSION_IMAGES`].
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const MEDIA_PERMISSION_VIDEO: &str = "android.permission.READ_MEDIA_VIDEO";
/// See [`MEDIA_PERMISSION_IMAGES`].
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const MEDIA_PERMISSION_AUDIO: &str = "android.permission.READ_MEDIA_AUDIO";
/// API 34+ selected-photos access: grants only the images/videos the user
/// picked in the permission dialog. The MediaStore provider filters rows
/// itself under this grant, so it counts as access for the visual
/// collections; audio has no partial analogue.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const MEDIA_PERMISSION_VISUAL_USER_SELECTED: &str =
    "android.permission.READ_MEDIA_VISUAL_USER_SELECTED";
/// Pre-API-33 legacy gate for every media collection (declared capped at
/// `maxSdkVersion="32"`); a grant here sets all three collection flags.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const MEDIA_PERMISSION_LEGACY_READ: &str = "android.permission.READ_EXTERNAL_STORAGE";

/// Cached Library media-permission state, one flag per collection.
///
/// Seeded from `MediaBridge.hasMediaPermissions()` at install (persisted
/// check) and updated from every permission-dialog result
/// ([`MediaPermissions::apply_results`]); the UI thread owns the cache
/// behind `FacadeState`'s mutex and the JNI thread never touches it. This
/// is deliberately *not* persisted by SOVERA itself: grants can change in
/// system settings between sessions, so the Java-side
/// `checkSelfPermission` probe is the only source of truth at start-up
/// (official partial-access guidance: never store permission state).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub struct MediaPermissions {
    /// Full `READ_MEDIA_IMAGES` grant (or the legacy pre-33 grant).
    pub images: bool,
    /// Full `READ_MEDIA_AUDIO` grant (or the legacy pre-33 grant).
    pub audio: bool,
    /// Full `READ_MEDIA_VIDEO` grant (or the legacy pre-33 grant).
    pub video: bool,
    /// API 34+ `READ_MEDIA_VISUAL_USER_SELECTED` grant (selected
    /// photos/videos only). Only ever set from a dialog result:
    /// `hasMediaPermissions()` folds it into `images`/`video` instead.
    pub visual_selected: bool,
}

impl MediaPermissions {
    /// Builds a permission cache from its four flags.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub const fn new(images: bool, audio: bool, video: bool, visual_selected: bool) -> Self {
        Self {
            images,
            audio,
            video,
            visual_selected,
        }
    }

    /// No grants known; no claim is made for any collection.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub const fn none() -> Self {
        Self {
            images: false,
            audio: false,
            video: false,
            visual_selected: false,
        }
    }

    /// Whether any collection has usable access, the
    /// `media_permissions_granted()` answer: a full grant anywhere, or
    /// selected-photos access.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub const fn any_granted(&self) -> bool {
        self.images || self.audio || self.video || self.visual_selected
    }

    /// Whether `collection` (a Library wire name: `images`, `audio`,
    /// `video`, `documents`, `recent`) currently has usable access.
    ///
    /// `images`/`video` count selected-photos access — under it the
    /// provider returns exactly the user's selected subset, which is real
    /// (if partial) access the face should label honestly rather than
    /// treat as denied. `documents` (the `Files` view) and `recent` (the
    /// union) need any grant at all. Unknown names claim nothing.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn media_permission(&self, collection: &str) -> bool {
        match collection {
            "images" => self.images || self.visual_selected,
            // Both spellings: the Java wire token is singular `video`,
            // the frontend's collection slug (and the core enum variant
            // `LibraryCollection::Videos`) is plural.
            "video" | "videos" => self.video || self.visual_selected,
            "audio" => self.audio,
            "documents" | "recent" => self.any_granted(),
            _ => false,
        }
    }

    /// Folds one permission-dialog result (parallel name/grant arrays,
    /// grant `0` == granted, anything else denied) into the cache.
    ///
    /// A name whose grant entry is missing (short slice) reads as denied
    /// — conservative, never a claim. The legacy
    /// `READ_EXTERNAL_STORAGE` grant sets all three collection flags (it
    /// gates every collection pre-API-33). Unknown names are ignored, so
    /// an unrelated permission in the same batch cannot disturb the map.
    /// An empty batch (cancelled dialog) changes nothing.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn apply_results(&mut self, permissions: &[String], grant_results: &[i32]) {
        for (index, permission) in permissions.iter().enumerate() {
            let granted = grant_results.get(index) == Some(&PERMISSION_GRANTED);
            match permission.as_str() {
                MEDIA_PERMISSION_IMAGES => self.images = granted,
                MEDIA_PERMISSION_VIDEO => self.video = granted,
                MEDIA_PERMISSION_AUDIO => self.audio = granted,
                MEDIA_PERMISSION_VISUAL_USER_SELECTED => self.visual_selected = granted,
                MEDIA_PERMISSION_LEGACY_READ => {
                    self.images = granted;
                    self.audio = granted;
                    self.video = granted;
                }
                _ => {}
            }
        }
    }

    /// Parses the `MediaBridge.hasMediaPermissions()` object
    /// `{"images":bool,"audio":bool,"video":bool}` (any key order,
    /// whitespace tolerated).
    ///
    /// Returns `None` unless all three keys parse as booleans: the cache
    /// keeps its previous contents on a malformed seed rather than
    /// guessing grants. The Java emitter folds selected-photos access
    /// into `images`/`video`, so `visual_selected` is left `false` here.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn parse_has_permissions_json(payload: &str) -> Option<Self> {
        Some(Self {
            images: json_bool_value(payload, "images")?,
            audio: json_bool_value(payload, "audio")?,
            video: json_bool_value(payload, "video")?,
            visual_selected: false,
        })
    }
}

/// Extracts `"key":true|false` from a flat JSON object string by scanning
/// for the quoted key (the emitter is ours and fixed-shape; this parser
/// only needs to tolerate key order and whitespace, and fails closed).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn json_bool_value(payload: &str, key: &str) -> Option<bool> {
    let quoted_key = format!("\"{key}\"");
    let key_at = payload.find(&quoted_key)?;
    let rest = payload[key_at + quoted_key.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

/// Catalogue storage key ([`RootId::as_storage_key`]) for a SAF root URI,
/// when the URI itself identifies the catalogue destination.
///
/// The document id of an external-storage tree URI encodes the volume
/// and relative path (`<volume>:Android/data/<pkg>`, percent-encoded in
/// the raw URI), so `android-data`/`android-obb` roots are recognised by
/// that segment at a `:` boundary. Any other tree URI on the `primary`
/// volume aliases to `android-primary`. Everything else returns `None`:
/// an unclassified root makes no catalogue claim rather than a guessed
/// one. This is an alias for catalogue lookups only — the per-root map
/// itself stays keyed by the exact root string.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn root_storage_key_for_uri(uri: &str) -> Option<String> {
    // The volume separator in a raw tree URI is usually the encoded
    // colon (`%3A`), not a literal `:` — both must be recognised, with
    // the slash raw or encoded (`%2F`), before the generic primary
    // alias below is allowed to claim the root.
    let has_segment = |name: &str| {
        [":", "%3A", "%3a"].iter().any(|separator| {
            uri.contains(&format!("{separator}Android/{name}"))
                || uri.contains(&format!("{separator}Android%2F{name}"))
                || uri.contains(&format!("{separator}Android%2f{name}"))
        })
    };
    if has_segment("data") {
        Some(RootId::AndroidData.as_storage_key())
    } else if has_segment("obb") {
        Some(RootId::AndroidObb.as_storage_key())
    } else if is_tree_uri(uri) && uri.contains("primary") {
        Some(RootId::AndroidPrimary.as_storage_key())
    } else {
        None
    }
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
    fn saf_caps_for_root_reads_only_the_grant_bits() {
        assert_eq!(saf_caps_for_root(0), RootCaps::none());
        assert_eq!(
            saf_caps_for_root(SAF_GRANT_READ),
            RootCaps::new(true, false)
        );
        assert_eq!(
            saf_caps_for_root(SAF_GRANT_WRITE),
            RootCaps::new(false, true)
        );
        assert_eq!(
            saf_caps_for_root(SAF_GRANT_READ | SAF_GRANT_WRITE),
            RootCaps::new(true, true)
        );
        // Unknown bits never become claims.
        assert_eq!(saf_caps_for_root(0b1111_1100), RootCaps::none());
        assert_eq!(
            saf_caps_for_root(SAF_GRANT_READ | 0b1000),
            RootCaps::new(true, false)
        );
    }

    #[test]
    fn restored_caps_for_roots_are_per_root_not_a_global_union() {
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

        // REGRESSION (global-union bug): a write bit on one root must not
        // leak into another root's capabilities. The tree is read-only,
        // the document is writable — each keeps exactly its own bits.
        let restored = restored_caps_for_roots(
            &BTreeSet::from([tree.clone(), document.clone()]),
            &flags(&[
                (&tree, SAF_GRANT_READ),
                (&document, SAF_GRANT_READ | SAF_GRANT_WRITE),
            ]),
        );
        assert_eq!(restored.len(), 2);
        assert_eq!(
            restored.get(&tree),
            Some(&RootCaps::new(true, false)),
            "read-only tree must not gain write from the document"
        );
        assert_eq!(restored.get(&document), Some(&RootCaps::new(true, true)));

        // Empty retained set: no entries at all, even when flags claim
        // write for roots that are not retained.
        assert!(
            restored_caps_for_roots(
                &BTreeSet::new(),
                &flags(&[(&tree, SAF_GRANT_READ | SAF_GRANT_WRITE)]),
            )
            .is_empty()
        );

        // No flags entry (the pre-flags reconciliation path): the root is
        // present (membership known) but no capability is invented.
        let restored = restored_caps_for_roots(&BTreeSet::from([tree.clone()]), &BTreeMap::new());
        assert_eq!(restored.get(&tree), Some(&RootCaps::none()));

        // READ alone never claims write; WRITE survives the restore
        // (WS8 MEDIUM-2) on its own root only.
        let restored = restored_caps_for_roots(
            &BTreeSet::from([tree.clone()]),
            &flags(&[(&tree, SAF_GRANT_READ)]),
        );
        assert_eq!(restored.get(&tree), Some(&RootCaps::new(true, false)));
        let restored = restored_caps_for_roots(
            &BTreeSet::from([tree.clone()]),
            &flags(&[(&tree, SAF_GRANT_READ | SAF_GRANT_WRITE)]),
        );
        assert_eq!(restored.get(&tree), Some(&RootCaps::new(true, true)));

        // Flags for non-retained roots never leak in.
        let restored = restored_caps_for_roots(
            &BTreeSet::from([tree.clone()]),
            &flags(&[(&String::from("content://other/tree/x"), SAF_GRANT_WRITE)]),
        );
        assert_eq!(restored.len(), 1);
        assert_eq!(restored.get(&tree), Some(&RootCaps::none()));

        // A write-only restored document keeps write without read.
        let restored = restored_caps_for_roots(
            &BTreeSet::from([document.clone()]),
            &flags(&[(&document, SAF_GRANT_WRITE)]),
        );
        assert_eq!(restored.get(&document), Some(&RootCaps::new(false, true)));
    }

    #[test]
    fn restored_envelopes_preserve_per_root_backend_semantics() {
        let tree = String::from("content://com.example.documents/tree/primary%3ADocuments");
        let document = String::from("content://com.example.documents/document/primary%3Afile.txt");

        // Retained => persisted; tree => listable; write from own bits only.
        let envelope = restored_envelope_for_root(&tree, 0);
        assert!(envelope.persist && envelope.list_tree && !envelope.write);
        let envelope = restored_envelope_for_root(&tree, SAF_GRANT_READ);
        assert!(envelope.persist && envelope.list_tree && !envelope.write);
        let envelope = restored_envelope_for_root(&tree, SAF_GRANT_READ | SAF_GRANT_WRITE);
        assert!(envelope.persist && envelope.list_tree && envelope.write);
        // A restored writable document persists and writes, without
        // claiming tree listing.
        let envelope = restored_envelope_for_root(&document, SAF_GRANT_WRITE);
        assert!(envelope.persist && envelope.write && !envelope.list_tree);

        // The backend envelope is recomputed from the map that exists now:
        // removing the write-capable root shrinks `write` back to false
        // (the old monotonic merge could never shrink).
        let mut envelopes = BTreeMap::from([
            (
                tree.clone(),
                restored_envelope_for_root(&tree, SAF_GRANT_READ),
            ),
            (
                document.clone(),
                restored_envelope_for_root(&document, SAF_GRANT_WRITE),
            ),
        ]);
        let backend = backend_caps_for_roots(&envelopes);
        assert!(backend.write && backend.persist && backend.list_tree);
        envelopes.remove(&document);
        let backend = backend_caps_for_roots(&envelopes);
        assert!(!backend.write && backend.persist && backend.list_tree);
        assert_eq!(backend_caps_for_roots(&BTreeMap::new()), SafCaps::none());
    }

    #[test]
    fn root_storage_keys_classify_only_recognised_roots() {
        let data = String::from(
            "content://com.android.externalstorage.documents/tree/primary%3AAndroid%2Fdata%2Fcom.example.app",
        );
        let obb = String::from(
            "content://com.android.externalstorage.documents/tree/primary%3AAndroid%2Fobb%2Fcom.example.app",
        );
        let dcim =
            String::from("content://com.android.externalstorage.documents/tree/primary%3ADCIM");
        assert_eq!(
            root_storage_key_for_uri(&data),
            Some(RootId::AndroidData.as_storage_key())
        );
        assert_eq!(
            root_storage_key_for_uri(&obb),
            Some(RootId::AndroidObb.as_storage_key())
        );
        assert_eq!(
            root_storage_key_for_uri(&dcim),
            Some(RootId::AndroidPrimary.as_storage_key())
        );
        // Unclassified roots make no catalogue claim.
        let sd =
            String::from("content://com.android.externalstorage.documents/tree/1234-5678%3ADCIM");
        assert_eq!(root_storage_key_for_uri(&sd), None);
        let document = String::from(
            "content://com.android.externalstorage.documents/document/primary%3Afile.txt",
        );
        assert_eq!(root_storage_key_for_uri(&document), None);
    }

    #[test]
    fn opaque_view_round_trips_without_jni_types() {
        let view = A11yHostView::from_host_id(42);
        assert_eq!(view.host_id(), 42);
        assert_eq!(A11yHostView::pending().host_id(), 0);
        assert_eq!(A11yActionWire::Select(7).node_id(), 7);
    }

    #[test]
    fn media_permission_results_update_only_the_named_collection() {
        let mut permissions = MediaPermissions::none();
        permissions.apply_results(
            &[
                MEDIA_PERMISSION_IMAGES.to_owned(),
                MEDIA_PERMISSION_AUDIO.to_owned(),
            ],
            &[PERMISSION_GRANTED, -1],
        );
        assert_eq!(
            permissions,
            MediaPermissions::new(true, false, false, false),
            "images granted, audio denied, video untouched"
        );
        assert!(permissions.media_permission("images"));
        assert!(!permissions.media_permission("audio"));
        assert!(!permissions.media_permission("video"));
        assert!(!permissions.media_permission("videos"));
        assert!(permissions.media_permission("documents"));
        assert!(permissions.media_permission("recent"));
        assert!(permissions.any_granted());
        assert!(!permissions.media_permission("bogus"));

        // A later denial revokes exactly that collection.
        permissions.apply_results(&[MEDIA_PERMISSION_IMAGES.to_owned()], &[-1]);
        assert_eq!(permissions, MediaPermissions::none());
        assert!(!permissions.any_granted());
    }

    #[test]
    fn media_permission_selected_photos_count_as_visual_access_only() {
        let mut permissions = MediaPermissions::none();
        permissions.apply_results(
            &[MEDIA_PERMISSION_VISUAL_USER_SELECTED.to_owned()],
            &[PERMISSION_GRANTED],
        );
        assert!(permissions.visual_selected);
        assert!(permissions.media_permission("images"));
        assert!(permissions.media_permission("video"));
        assert!(
            !permissions.media_permission("audio"),
            "audio has no partial-access analogue"
        );
        assert!(permissions.any_granted());
        // Full grants supersede the partial flag without clearing it.
        permissions.apply_results(&[MEDIA_PERMISSION_IMAGES.to_owned()], &[PERMISSION_GRANTED]);
        assert!(permissions.images && permissions.visual_selected);
    }

    #[test]
    fn media_permission_legacy_grant_opens_every_collection() {
        let mut permissions = MediaPermissions::none();
        permissions.apply_results(
            &[MEDIA_PERMISSION_LEGACY_READ.to_owned()],
            &[PERMISSION_GRANTED],
        );
        assert_eq!(permissions, MediaPermissions::new(true, true, true, false));
        permissions.apply_results(&[MEDIA_PERMISSION_LEGACY_READ.to_owned()], &[-1]);
        assert_eq!(permissions, MediaPermissions::none());
    }

    #[test]
    fn media_permission_short_or_empty_results_claim_nothing() {
        let mut permissions = MediaPermissions::new(true, true, true, false);
        // Missing grant entry for a named permission reads as denied.
        permissions.apply_results(&[MEDIA_PERMISSION_IMAGES.to_owned()], &[]);
        assert!(!permissions.images && permissions.audio && permissions.video);
        // Unknown names and empty batches change nothing.
        let before = permissions;
        permissions.apply_results(
            &["android.permission.CAMERA".to_owned()],
            &[PERMISSION_GRANTED],
        );
        permissions.apply_results(&[], &[]);
        assert_eq!(permissions, before);
    }

    #[test]
    fn media_permissions_seed_json_parses_order_insensitively_and_fails_closed() {
        let parsed = MediaPermissions::parse_has_permissions_json(
            "{\"images\":true,\"audio\":false,\"video\":true}",
        )
        .expect("emitter shape");
        assert_eq!(parsed, MediaPermissions::new(true, false, true, false));
        let parsed = MediaPermissions::parse_has_permissions_json(
            "{ \"video\" : false , \"images\" : false , \"audio\" : true }",
        )
        .expect("reordered shape");
        assert_eq!(parsed, MediaPermissions::new(false, true, false, false));
        assert_eq!(
            MediaPermissions::parse_has_permissions_json("[]"),
            None,
            "an array is not the seed object"
        );
        assert_eq!(
            MediaPermissions::parse_has_permissions_json("{\"images\":true}"),
            None,
            "a partial object must not guess the missing keys"
        );
        assert_eq!(
            MediaPermissions::parse_has_permissions_json("not json"),
            None
        );
        assert_eq!(MediaPermissions::parse_has_permissions_json(""), None);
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
