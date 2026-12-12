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
use sovera_vfs::{SafCaps, TrashId};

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

/// One installed application as reported by
/// `SoveraBridge.installedAppsJson()` (the Explorer Apps tab backend half).
///
/// `data_rel` is the <em>relative</em> path `Android/data/<package>`; the
/// consumer prepends the primary volume path, so no absolute path travels
/// over JNI. `label` already fell back to the package name on the Java side
/// when no human label was available.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub struct InstalledApp {
    /// Application package name (stable identity of the row).
    pub package: String,
    /// Human-readable label, or the package name when none was available.
    pub label: String,
    /// Relative app-data path: `Android/data/<package>`.
    pub data_rel: String,
}

/// Availability state of one System catalogue row, probed on the Java side
/// (`exists` + `canRead`); see `SoveraBridge.systemEntriesJson()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub enum SystemEntryState {
    /// The directory exists and was readable at probe time.
    Ready,
    /// The directory exists but is not readable by this app.
    Denied,
    /// The directory does not exist on this device.
    Missing,
}

/// One curated System catalogue entry as reported by
/// `SoveraBridge.systemEntriesJson()` (read-only; never a grantable root).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub struct SystemEntry {
    /// Display label (for example `"Internal data"`).
    pub label: String,
    /// Absolute directory path (for example `"/data"`).
    pub path: String,
    /// Probed availability state.
    pub state: SystemEntryState,
}

/// Parses the `SoveraBridge.installedAppsJson()` payload
/// `[{"package":String,"label":String,"data_rel":String}, ...]`.
///
/// All-or-nothing like the MediaStore payload parser in `library.rs`:
/// `"[]"`/empty yields `Some(vec![])`, any malformation (missing required
/// key, bad escape, trailing garbage) yields `None` so the caller keeps
/// its previous cache instead of guessing rows. Unknown keys are skipped.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn parse_installed_apps_json(payload: &str) -> Option<Vec<InstalledApp>> {
    let trimmed = payload.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Some(Vec::new());
    }
    let mut parser = FlatParser::new(trimmed);
    parser.skip_whitespace();
    parser.expect(b'[')?;
    parser.skip_whitespace();
    let mut apps = Vec::new();
    if parser.expect(b']').is_none() {
        loop {
            apps.push(parser.parse_installed_app()?);
            parser.skip_whitespace();
            if parser.expect(b',').is_some() {
                continue;
            }
            parser.expect(b']')?;
            break;
        }
    }
    parser.skip_whitespace();
    parser.at_end().then_some(apps)
}

/// Parses the `SoveraBridge.systemEntriesJson()` payload
/// `[{"label":String,"path":String,"state":String}, ...]`.
///
/// Same all-or-nothing discipline as [`parse_installed_apps_json`]; an
/// unrecognised state token is malformed (`None`), never guessed at.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn parse_system_entries_json(payload: &str) -> Option<Vec<SystemEntry>> {
    let trimmed = payload.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Some(Vec::new());
    }
    let mut parser = FlatParser::new(trimmed);
    parser.skip_whitespace();
    parser.expect(b'[')?;
    parser.skip_whitespace();
    let mut entries = Vec::new();
    if parser.expect(b']').is_none() {
        loop {
            entries.push(parser.parse_system_entry()?);
            parser.skip_whitespace();
            if parser.expect(b',').is_some() {
                continue;
            }
            parser.expect(b']')?;
            break;
        }
    }
    parser.skip_whitespace();
    parser.at_end().then_some(entries)
}

impl SystemEntryState {
    /// Maps the Java wire token (`ready`/`denied`/`missing`) to the typed
    /// state; anything else is rejected rather than guessed.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn from_wire(token: &str) -> Option<Self> {
        match token {
            "ready" => Some(Self::Ready),
            "denied" => Some(Self::Denied),
            "missing" => Some(Self::Missing),
            _ => None,
        }
    }
}

/// MediaStore consent kind: trash a batch (`createTrashRequest(..., true)`).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const CONSENT_TRASH: &str = "trash";
/// MediaStore consent kind: restore a batch (`createTrashRequest(..., false)`).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const CONSENT_RESTORE: &str = "restore";
/// MediaStore consent kind: permanently delete a batch
/// (`createDeleteRequest`).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const CONSENT_DELETE: &str = "delete";

/// Honest status text for one MediaStore consent outcome.
///
/// `success` is only ever `true` when the system dialog returned
/// `RESULT_OK`, at which point the requested operation has completely
/// finished (official `MediaStore.createTrashRequest` reference); every
/// other outcome (cancelled, refused, not launched) reads as such and
/// never claims the items changed. Unknown kinds get a generic line.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn consent_status(kind: &str, success: bool) -> &'static str {
    match (kind, success) {
        (CONSENT_TRASH, true) => "Moved to trash",
        (CONSENT_TRASH, false) => "Trash request was cancelled or refused",
        (CONSENT_RESTORE, true) => "Restored from trash",
        (CONSENT_RESTORE, false) => "Restore request was cancelled or refused",
        (CONSENT_DELETE, true) => "Permanently deleted",
        (CONSENT_DELETE, false) => "Delete request was cancelled or refused",
        (_, true) => "System consent dialog finished",
        (_, false) => "System consent request was cancelled or refused",
    }
}

/// Per-request URI cap for the MediaStore batch consent APIs.
///
/// Official `MediaStore.createTrashRequest` / `createDeleteRequest`
/// reference (developer.android.com, re-verified for this slice): when
/// targeting API 36 (`Build.VERSION_CODES.BAKLAVA`) and above, at most
/// 2,000 URIs may be sent per request, and sending more raises
/// `IllegalArgumentException`. The Java `MediaBridge` enforces the same
/// cap in `parseUriCsv` (`MAX_CONSENT_URIS`); this Rust-side check is the
/// double guard so an oversized batch is refused here rather than
/// silently truncated — callers chunk larger selections themselves.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const MAX_CONSENT_URIS: usize = 2000;

/// One item in the unified mobile Recycle Bin listing (04 §5: the
/// MediaStore bin and the SAF staging bin presented as one destination).
///
/// The two kinds stay distinct variants because their actions differ:
/// [`Staged`](MobileTrashItem::Staged) items restore/discard through the
/// `SafBackend` staging bin by stage id, while
/// [`Media`](MobileTrashItem::Media) items restore/delete only through
/// the system MediaStore consent dialog (see `FacadeState` in
/// `bridge.rs`). URIs and paths carried here are opaque tokens for the
/// owning backend: they are never logged (SAF-3).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub enum MobileTrashItem {
    /// An item in the app-private SAF staging bin (Bin 2: payload plus
    /// JSON sidecar under `.sovera-trash`, listed by
    /// `SafBridge.listStaging()`).
    Staged {
        /// Stage id issued at staging time (the payload/sidecar stem).
        stage_id: String,
        /// Display name recorded at staging time.
        name: String,
        /// Opaque `content://` URI of the origin document, recorded in
        /// the sidecar at staging time. Internal only: restore routes
        /// by stage id, never by a reconstructed path.
        origin_uri: String,
        /// Deletion time as Unix seconds, when the sidecar carried a
        /// normalisable one (pre-epoch values read as unknown, matching
        /// `SafBackend::list_trash`).
        deleted_at: Option<i64>,
        /// Staged size in bytes as recorded at staging time; `None`
        /// means unknown, never zero.
        size: Option<u64>,
    },
    /// A trashed media item (Bin 1: `MediaColumns.IS_TRASHED = 1`,
    /// queried by the Java `MediaBridge.queryTrashed` with
    /// `QUERY_ARG_MATCH_TRASHED = MATCH_ONLY` — official reference:
    /// trashed items are filtered away by default and `MATCH_ONLY`
    /// keeps exactly the trashed rows; API 30+ only).
    Media {
        /// Content URI of the media item (the consent-dialog token).
        uri: String,
        /// The verbatim `DATA` path, when the provider reported one.
        path: Option<String>,
        /// Display name (`DISPLAY_NAME`); falls back to the last path
        /// segment when the provider sent an empty name (the library
        /// mapping rule in `library.rs`).
        name: String,
        /// Size in bytes (0 when the provider column was null).
        size: u64,
        /// `DATE_MODIFIED` in Unix seconds, when reported.
        modified: Option<i64>,
    },
}

impl MobileTrashItem {
    /// The timestamp the merged listing sorts by: `deleted_at` for
    /// staged items, `modified` for media items. `None` (unknown)
    /// sorts last.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn timestamp(&self) -> Option<i64> {
        match self {
            Self::Staged { deleted_at, .. } => *deleted_at,
            Self::Media { modified, .. } => *modified,
        }
    }

    /// The display name of the item.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn name(&self) -> &str {
        match self {
            Self::Staged { name, .. } => name,
            Self::Media { name, .. } => name,
        }
    }

    /// Stable identity used only as the final sort tie-break: the
    /// stage id for staged items, the content URI for media items.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn sort_id(&self) -> &str {
        match self {
            Self::Staged { stage_id, .. } => stage_id,
            Self::Media { uri, .. } => uri,
        }
    }

    /// Source rank for sort tie-breaks: staged items before media
    /// items when timestamp and name are equal.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn source_rank(&self) -> u8 {
        match self {
            Self::Staged { .. } => 0,
            Self::Media { .. } => 1,
        }
    }
}

/// The unified mobile Recycle Bin listing with honest per-source
/// availability.
///
/// Either source may fail independently (staging detached, media
/// permission refused, malformed payload): the other source's items
/// are still returned and the failing source reports `available ==
/// false`, so the face can show a partial listing labelled as such
/// instead of confusing "unavailable" with "empty bin". On host
/// builds (no JNI bridge) the honest answer is [`Self::unavailable`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub struct MobileTrashListing {
    /// Merged items, newest first (see [`merge_mobile_trash`]).
    pub items: Vec<MobileTrashItem>,
    /// Whether the SAF staging source produced a listing (an empty
    /// bin counts as available; a detached or malformed source does
    /// not).
    pub staged_available: bool,
    /// Whether the MediaStore source produced a listing (the
    /// `{"error":"security"}` marker and malformed payloads count as
    /// unavailable, never as an empty bin).
    pub media_available: bool,
}

impl MobileTrashListing {
    /// Assembles a listing from the two source results: `Some` is an
    /// available source (possibly empty), `None` an unavailable one.
    /// Items are merged newest-first by [`merge_mobile_trash`].
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn assemble(
        staged: Option<Vec<MobileTrashItem>>,
        media: Option<Vec<MobileTrashItem>>,
    ) -> Self {
        let staged_available = staged.is_some();
        let media_available = media.is_some();
        Self {
            items: merge_mobile_trash(staged.unwrap_or_default(), media.unwrap_or_default()),
            staged_available,
            media_available,
        }
    }

    /// The no-source answer: no JNI bridge (host builds), or every
    /// source unavailable. Empty and unavailable, never a claim that
    /// either bin is empty.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn unavailable() -> Self {
        Self {
            items: Vec::new(),
            staged_available: false,
            media_available: false,
        }
    }
}

/// Merges the staged and media trash items into one newest-first list
/// (pure; the ordering the Recycle Bin face renders).
///
/// Primary key: timestamp descending (`deleted_at` / `modified`),
/// with unknown timestamps last. Ties break deterministically by
/// name ascending, then staged before media, then stage id / content
/// URI ascending, so equal-timestamp items never swap between
/// listings.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn merge_mobile_trash(
    staged: Vec<MobileTrashItem>,
    media: Vec<MobileTrashItem>,
) -> Vec<MobileTrashItem> {
    let mut items = staged;
    items.extend(media);
    items.sort_by(|left, right| {
        right
            .timestamp()
            .cmp(&left.timestamp())
            .then_with(|| left.name().cmp(right.name()))
            .then_with(|| left.source_rank().cmp(&right.source_rank()))
            .then_with(|| left.sort_id().cmp(right.sort_id()))
    });
    items
}

/// Whether `uri` may travel in a MediaStore consent batch: a non-trivial
/// `content://` URI with no comma (the CSV separator) and no whitespace
/// or control characters. Provider item URIs never contain those; a
/// comma would smuggle a second URI into the Java-side CSV split.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn consent_uri_valid(uri: &str) -> bool {
    uri.strip_prefix("content://")
        .is_some_and(|rest| !rest.is_empty())
        && !uri.contains(',')
        && !uri
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

/// Validates a consent batch and joins it into the comma-separated form
/// the Java `MediaBridge.createTrashRequest` / `createDeleteRequest`
/// statics consume.
///
/// Returns `None` — the caller must refuse without launching — when the
/// batch is empty, exceeds [`MAX_CONSENT_URIS`], or contains any URI
/// that is not a plain `content://` URI (see `consent_uri_valid`). The
/// Java side re-validates identically (scheme, cap); this is the
/// Rust-side double guard, and neither layer logs a URI.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn consent_uris_csv(uris: &[String]) -> Option<String> {
    if uris.is_empty() || uris.len() > MAX_CONSENT_URIS {
        return None;
    }
    if !uris.iter().all(|uri| consent_uri_valid(uri)) {
        return None;
    }
    Some(uris.join(","))
}

/// TrashId prefix for SAF staging entries, exactly as `SafBackend`
/// mints them in `crates/sovera-vfs/src/saf.rs` (`list_trash` builds
/// `TrashId::new(format!("staging:{}", entry.stage_id))` and
/// `staging_stage_id` strips the same prefix). This consumer reuses
/// that encoding; it must never invent a second one.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const SAF_STAGING_TRASH_ID_PREFIX: &str = "staging:";

/// Whether `stage_id` has the shape `SafBridge` issues and accepts
/// (`stage-<millis>-<uuid>`; see `SafBridge.validStageId`): 1–128
/// characters from `[A-Za-z0-9._-]`, never containing `..` (hence
/// never a path separator or parent reference). Anything else cannot
/// name a staged entry and is refused before any backend call.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn is_valid_stage_id(stage_id: &str) -> bool {
    !stage_id.is_empty()
        && stage_id.len() <= 128
        && !stage_id.contains("..")
        && stage_id.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

/// Builds the `SafBackend` [`TrashId`] for one staged entry, using the
/// exact `staging:<stageId>` encoding `saf.rs` defines (see
/// [`SAF_STAGING_TRASH_ID_PREFIX`]).
///
/// Returns `None` unless `stage_id` passes [`is_valid_stage_id`]: a
/// malformed id can never name a staged entry, so the caller refuses
/// instead of handing the backend a foreign-shaped id.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn staged_trash_id(stage_id: &str) -> Option<TrashId> {
    is_valid_stage_id(stage_id)
        .then(|| TrashId::new(format!("{SAF_STAGING_TRASH_ID_PREFIX}{stage_id}")))
}

/// Parses the `SafJni::list_staging()` payload
/// `[{"stageId":String,"name":String,"originUri":String,"deletedAt":number|null,"size":number|null}, ...]`
/// (the `SafBridge.listStaging()` JSON sidecars) into staged
/// [`MobileTrashItem`]s.
///
/// All-or-nothing, mirroring `parse_installed_apps_json` here and
/// `parse_staging_json` in `saf.rs` (same emitter shape): `"[]"`/empty
/// yields `Some(vec![])`; any malformation (missing required key, bad
/// escape, trailing garbage) yields `None` so the caller marks the
/// staged source unavailable instead of guessing rows. Unknown keys
/// are skipped. A negative `size` reads as unknown (`None`, never a
/// fabricated zero) and a pre-epoch `deletedAt` likewise — the same
/// normalisation `SafBackend::list_trash` applies to `TrashEntry`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn parse_staging_json(payload: &str) -> Option<Vec<MobileTrashItem>> {
    let trimmed = payload.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Some(Vec::new());
    }
    let mut parser = FlatParser::new(trimmed);
    parser.skip_whitespace();
    parser.expect(b'[')?;
    parser.skip_whitespace();
    let mut items = Vec::new();
    if parser.expect(b']').is_none() {
        loop {
            items.push(parser.parse_staged_entry()?);
            parser.skip_whitespace();
            if parser.expect(b',').is_some() {
                continue;
            }
            parser.expect(b']')?;
            break;
        }
    }
    parser.skip_whitespace();
    parser.at_end().then_some(items)
}

/// Minimal strict JSON cursor for the fixed Apps/System payload shapes,
/// mirroring the MediaStore parser in `library.rs`: standard escapes
/// including `\uXXXX` surrogate pairs, raw control characters are
/// malformed, unknown keys are skipped with a depth cap.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
struct FlatParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl<'a> FlatParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn consume_literal(&mut self, literal: &[u8]) -> Option<()> {
        let rest = self.bytes.get(self.pos..)?;
        if rest.starts_with(literal) {
            self.pos += literal.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_installed_app(&mut self) -> Option<InstalledApp> {
        self.skip_whitespace();
        self.expect(b'{')?;
        let (mut package, mut label, mut data_rel) = (None, None, None);
        self.skip_whitespace();
        if self.expect(b'}').is_none() {
            loop {
                self.skip_whitespace();
                let key = self.parse_string()?;
                self.skip_whitespace();
                self.expect(b':')?;
                self.skip_whitespace();
                match key.as_str() {
                    "package" => package = Some(self.parse_string()?),
                    "label" => label = Some(self.parse_string_or_null()?.unwrap_or_default()),
                    "data_rel" => data_rel = Some(self.parse_string_or_null()?.unwrap_or_default()),
                    _ => self.skip_value(0)?,
                }
                self.skip_whitespace();
                if self.expect(b',').is_some() {
                    continue;
                }
                self.expect(b'}')?;
                break;
            }
        }
        Some(InstalledApp {
            package: package?,
            label: label?,
            data_rel: data_rel?,
        })
    }

    fn parse_system_entry(&mut self) -> Option<SystemEntry> {
        self.skip_whitespace();
        self.expect(b'{')?;
        let (mut label, mut path, mut state) = (None, None, None);
        self.skip_whitespace();
        if self.expect(b'}').is_none() {
            loop {
                self.skip_whitespace();
                let key = self.parse_string()?;
                self.skip_whitespace();
                self.expect(b':')?;
                self.skip_whitespace();
                match key.as_str() {
                    "label" => label = Some(self.parse_string()?),
                    "path" => path = Some(self.parse_string()?),
                    "state" => state = Some(self.parse_string()?),
                    _ => self.skip_value(0)?,
                }
                self.skip_whitespace();
                if self.expect(b',').is_some() {
                    continue;
                }
                self.expect(b'}')?;
                break;
            }
        }
        Some(SystemEntry {
            label: label?,
            path: path?,
            state: SystemEntryState::from_wire(&state?)?,
        })
    }

    fn parse_staged_entry(&mut self) -> Option<MobileTrashItem> {
        self.skip_whitespace();
        self.expect(b'{')?;
        let (mut stage_id, mut name, mut origin_uri) = (None, None, None);
        let mut deleted_at: Option<i64> = None;
        let mut size: Option<u64> = None;
        self.skip_whitespace();
        if self.expect(b'}').is_none() {
            loop {
                self.skip_whitespace();
                let key = self.parse_string()?;
                self.skip_whitespace();
                self.expect(b':')?;
                self.skip_whitespace();
                match key.as_str() {
                    // The three identity fields are required: without
                    // them the row cannot be restored or labelled, so
                    // the whole payload is malformed (the Java listing
                    // already skips sidecars missing name/origin).
                    "stageId" => stage_id = Some(self.parse_string()?),
                    "name" => name = Some(self.parse_string()?),
                    "originUri" => origin_uri = Some(self.parse_string()?),
                    // Raw pass-through here; the pre-epoch filter is
                    // applied when the item is built below (mirroring
                    // `SafBackend::list_trash`).
                    "deletedAt" => {
                        deleted_at = self.parse_number_or_null()?;
                    }
                    "size" => {
                        size = self
                            .parse_number_or_null()?
                            .filter(|value| *value >= 0)
                            .map(|value| value as u64);
                    }
                    _ => self.skip_value(0)?,
                }
                self.skip_whitespace();
                if self.expect(b',').is_some() {
                    continue;
                }
                self.expect(b'}')?;
                break;
            }
        }
        Some(MobileTrashItem::Staged {
            stage_id: stage_id?,
            name: name?,
            origin_uri: origin_uri?,
            deleted_at: deleted_at.filter(|value| *value >= 0),
            size,
        })
    }

    /// Parses a JSON integer or `null`. Outer `None` = malformed;
    /// inner `None` = explicit JSON `null`. Fractions/exponents are
    /// malformed here (the Java emitters write integers).
    fn parse_number_or_null(&mut self) -> Option<Option<i64>> {
        self.skip_whitespace();
        if self.peek() == Some(b'n') {
            self.consume_literal(b"null")?;
            return Some(None);
        }
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return None;
        }
        std::str::from_utf8(self.bytes.get(start..self.pos)?)
            .ok()?
            .parse::<i64>()
            .ok()
            .map(Some)
    }

    /// Parses a JSON string or `null`. Outer `None` = malformed; inner
    /// `None` = explicit JSON `null`.
    fn parse_string_or_null(&mut self) -> Option<Option<String>> {
        self.skip_whitespace();
        if self.peek() == Some(b'"') {
            self.parse_string().map(Some)
        } else {
            self.consume_literal(b"null")?;
            Some(None)
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut decoded: Vec<u8> = Vec::new();
        loop {
            let byte = self.peek()?;
            self.pos += 1;
            match byte {
                b'"' => return String::from_utf8(decoded).ok(),
                b'\\' => {
                    let escape = self.peek()?;
                    self.pos += 1;
                    match escape {
                        b'"' => decoded.push(b'"'),
                        b'\\' => decoded.push(b'\\'),
                        b'/' => decoded.push(b'/'),
                        b'b' => decoded.push(0x08),
                        b'f' => decoded.push(0x0C),
                        b'n' => decoded.push(b'\n'),
                        b'r' => decoded.push(b'\r'),
                        b't' => decoded.push(b'\t'),
                        b'u' => {
                            let character = self.parse_unicode_escape()?;
                            let mut buffer = [0u8; 4];
                            decoded
                                .extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
                        }
                        _ => return None,
                    }
                }
                0x00..=0x1F => return None,
                _ => decoded.push(byte),
            }
        }
    }

    fn parse_unicode_escape(&mut self) -> Option<char> {
        let first = self.parse_hex4()?;
        if (0xD800..=0xDBFF).contains(&first) {
            self.expect(b'\\')?;
            self.expect(b'u')?;
            let second = self.parse_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&second) {
                return None;
            }
            let code_point = 0x1_0000 + ((first - 0xD800) << 10) + (second - 0xDC00);
            char::from_u32(code_point)
        } else if (0xDC00..=0xDFFF).contains(&first) {
            None
        } else {
            char::from_u32(first)
        }
    }

    fn parse_hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.peek()?;
            self.pos += 1;
            value = value * 16 + (byte as char).to_digit(16)?;
        }
        Some(value)
    }

    /// Skips any JSON value (for unknown keys), depth-capped.
    fn skip_value(&mut self, depth: usize) -> Option<()> {
        const MAX_SKIP_DEPTH: usize = 16;
        if depth > MAX_SKIP_DEPTH {
            return None;
        }
        self.skip_whitespace();
        match self.peek()? {
            b'"' => {
                self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                self.skip_whitespace();
                if self.expect(b'}').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_whitespace();
                    self.parse_string()?;
                    self.skip_whitespace();
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_whitespace();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b'}')?;
                    return Some(());
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_whitespace();
                if self.expect(b']').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_whitespace();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b']')?;
                    return Some(());
                }
            }
            b't' => self.consume_literal(b"true"),
            b'f' => self.consume_literal(b"false"),
            b'n' => self.consume_literal(b"null"),
            _ => self.skip_number(),
        }
    }

    fn skip_number(&mut self) -> Option<()> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let mut saw_digit = false;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            saw_digit = true;
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        saw_digit.then_some(())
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
    fn installed_apps_json_parses_and_fails_closed() {
        let parsed = parse_installed_apps_json(
            r#"[{"package":"com.example.app","label":"Example \"App\"","data_rel":"Android/data/com.example.app","extra":[1,true]}]"#,
        )
        .expect("emitter shape");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].package, "com.example.app");
        assert_eq!(parsed[0].label, "Example \"App\"");
        assert_eq!(parsed[0].data_rel, "Android/data/com.example.app");

        assert_eq!(parse_installed_apps_json("[]"), Some(Vec::new()));
        assert_eq!(parse_installed_apps_json(""), Some(Vec::new()));
        // Missing a required key, truncated, or garbage: never guessed.
        assert_eq!(
            parse_installed_apps_json(r#"[{"package":"com.x","label":"X"}]"#),
            None
        );
        assert_eq!(parse_installed_apps_json("[{\"package\":"), None);
        assert_eq!(parse_installed_apps_json("not json"), None);
        assert_eq!(parse_installed_apps_json("{}"), None);
    }

    #[test]
    fn system_entries_json_parses_states_and_fails_closed() {
        let parsed = parse_system_entries_json(
            r#"[{"label":"Root","path":"/","state":"ready"},{"label":"Internal data","path":"/data","state":"denied"},{"label":"Temporary","path":"/tmp","state":"missing"}]"#,
        )
        .expect("emitter shape");
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].state, SystemEntryState::Ready);
        assert_eq!(parsed[1].state, SystemEntryState::Denied);
        assert_eq!(parsed[2].state, SystemEntryState::Missing);
        assert_eq!(parsed[1].path, "/data");

        assert_eq!(SystemEntryState::from_wire("bogus"), None);
        assert_eq!(
            parse_system_entries_json(r#"[{"label":"X","path":"/x","state":"bogus"}]"#),
            None,
            "an unknown state token must not be guessed at"
        );
        assert_eq!(parse_system_entries_json("[]"), Some(Vec::new()));
        assert_eq!(parse_system_entries_json("[{"), None);
    }

    #[test]
    fn consent_status_never_claims_a_change_without_success() {
        assert_eq!(consent_status(CONSENT_TRASH, true), "Moved to trash");
        assert_eq!(
            consent_status(CONSENT_TRASH, false),
            "Trash request was cancelled or refused"
        );
        assert_eq!(consent_status(CONSENT_RESTORE, true), "Restored from trash");
        assert_eq!(
            consent_status(CONSENT_RESTORE, false),
            "Restore request was cancelled or refused"
        );
        assert_eq!(consent_status(CONSENT_DELETE, true), "Permanently deleted");
        assert_eq!(
            consent_status(CONSENT_DELETE, false),
            "Delete request was cancelled or refused"
        );
        assert!(!consent_status("bogus", false).contains("Moved"));
    }

    #[test]
    fn merge_mobile_trash_sorts_newest_first_with_none_last_and_stable_ties() {
        let staged =
            |stage_id: &str, name: &str, deleted_at: Option<i64>| MobileTrashItem::Staged {
                stage_id: stage_id.to_owned(),
                name: name.to_owned(),
                origin_uri: format!("content://docs/document/{stage_id}"),
                deleted_at,
                size: Some(1),
            };
        let media = |uri: &str, name: &str, modified: Option<i64>| MobileTrashItem::Media {
            uri: uri.to_owned(),
            path: None,
            name: name.to_owned(),
            size: 1,
            modified,
        };

        // Newest first across both sources; unknown timestamps last.
        let merged = merge_mobile_trash(
            vec![
                staged("stage-2", "b.txt", Some(200)),
                staged("stage-1", "a.txt", None),
            ],
            vec![
                media("content://m/2", "z.txt", Some(300)),
                media("content://m/1", "a.txt", Some(200)),
            ],
        );
        let order: Vec<&str> = merged.iter().map(MobileTrashItem::name).collect();
        assert_eq!(order, ["z.txt", "a.txt", "b.txt", "a.txt"]);

        // Equal timestamp and name: staged before media, then stage
        // id ascending — a total, deterministic order.
        let merged = merge_mobile_trash(
            vec![
                staged("stage-2", "x.txt", Some(5)),
                staged("stage-1", "x.txt", Some(5)),
            ],
            vec![media("content://m/1", "x.txt", Some(5))],
        );
        let kinds: Vec<&str> = merged
            .iter()
            .map(|item| match item {
                MobileTrashItem::Staged { stage_id, .. } => stage_id.as_str(),
                MobileTrashItem::Media { uri, .. } => uri.as_str(),
            })
            .collect();
        assert_eq!(kinds, ["stage-1", "stage-2", "content://m/1"]);
    }

    #[test]
    fn trash_listing_assemble_reports_partial_availability_honestly() {
        let staged_item = MobileTrashItem::Staged {
            stage_id: "stage-1".to_owned(),
            name: "a.txt".to_owned(),
            origin_uri: "content://docs/document/1".to_owned(),
            deleted_at: Some(10),
            size: Some(3),
        };

        // One source available: its items survive, the other is
        // flagged unavailable rather than claimed empty.
        let listing = MobileTrashListing::assemble(Some(vec![staged_item.clone()]), None);
        assert!(listing.staged_available);
        assert!(!listing.media_available);
        assert_eq!(listing.items, vec![staged_item]);

        // An available-but-empty source is distinct from unavailable.
        let listing = MobileTrashListing::assemble(None, Some(Vec::new()));
        assert!(!listing.staged_available);
        assert!(listing.media_available);
        assert!(listing.items.is_empty());

        // The host/no-bridge answer.
        assert_eq!(
            MobileTrashListing::assemble(None, None),
            MobileTrashListing::unavailable()
        );
        assert_eq!(
            MobileTrashListing::unavailable(),
            MobileTrashListing {
                items: Vec::new(),
                staged_available: false,
                media_available: false,
            }
        );
    }

    #[test]
    fn consent_uris_csv_validates_scheme_batch_and_separators() {
        let valid = vec![
            "content://media/external/images/media/1".to_owned(),
            "content://media/external/video/media/2".to_owned(),
        ];
        assert_eq!(
            consent_uris_csv(&valid),
            Some(
                "content://media/external/images/media/1,content://media/external/video/media/2"
                    .to_owned()
            )
        );

        // Empty batches launch nothing.
        assert_eq!(consent_uris_csv(&[]), None);
        assert_eq!(consent_uris_csv(&[String::new()]), None);

        // Only plain content:// URIs may travel in a consent batch.
        for uri in [
            "file:///storage/emulated/0/a.jpg",
            "content://",
            "Content://media/external/images/media/1",
            "content://media/external/images/media/1 ",
            "content://media/external/images/media/1,content://media/external/video/media/2",
        ] {
            assert_eq!(
                consent_uris_csv(&[uri.to_owned()]),
                None,
                "uri {uri:?} must be refused"
            );
        }

        // The 2,000 cap is inclusive here and exclusive above it (the
        // Java side enforces the same bound again).
        let one = "content://media/external/images/media/1".to_owned();
        let at_cap = vec![one.clone(); MAX_CONSENT_URIS];
        assert!(consent_uris_csv(&at_cap).is_some());
        let over_cap = vec![one; MAX_CONSENT_URIS + 1];
        assert_eq!(consent_uris_csv(&over_cap), None);
        assert_eq!(MAX_CONSENT_URIS, 2000);
    }

    #[test]
    fn staged_trash_id_reuses_the_saf_encoding_and_refuses_foreign_ids() {
        // Exactly the encoding `SafBackend::list_trash` mints in
        // saf.rs: TrashId::new(format!("staging:{stage_id}")).
        let id = staged_trash_id("stage-1730000000000-abc").expect("well-formed stage id");
        assert_eq!(id, TrashId::new("staging:stage-1730000000000-abc"));
        assert_eq!(
            id.as_str(),
            format!("{SAF_STAGING_TRASH_ID_PREFIX}stage-1730000000000-abc")
        );

        // Shapes `SafBridge.validStageId` refuses never become ids.
        for stage_id in ["", "a/b", "a\\b", "..", "a..b", "stage id", "stage:1"] {
            assert_eq!(staged_trash_id(stage_id), None, "stage id {stage_id:?}");
            assert!(!is_valid_stage_id(stage_id));
        }
        assert_eq!(staged_trash_id(&"a".repeat(129)), None);
        assert!(staged_trash_id(&"a".repeat(128)).is_some());
    }

    #[test]
    fn staging_json_parses_entries_and_fails_closed() {
        let payload = r#"[{"stageId":"stage-1","name":"a.txt","originUri":"content://docs/document/1","deletedAt":1700000000,"size":42,"mime":"text/plain"},{"stageId":"stage-2","name":"b.txt","originUri":"content://docs/document/2","deletedAt":null,"size":-1},{"stageId":"stage-3","name":"c.txt","originUri":"content://docs/document/3","deletedAt":-5,"size":null}]"#;
        let items = parse_staging_json(payload).expect("emitter shape");
        assert_eq!(items.len(), 3);
        assert_eq!(
            items[0],
            MobileTrashItem::Staged {
                stage_id: "stage-1".to_owned(),
                name: "a.txt".to_owned(),
                origin_uri: "content://docs/document/1".to_owned(),
                deleted_at: Some(1_700_000_000),
                size: Some(42),
            }
        );
        // Null deletion time and negative size read as unknown, never
        // as a fabricated zero / pre-epoch instant.
        assert_eq!(items[1].timestamp(), None);
        assert_eq!(
            items[1],
            MobileTrashItem::Staged {
                stage_id: "stage-2".to_owned(),
                name: "b.txt".to_owned(),
                origin_uri: "content://docs/document/2".to_owned(),
                deleted_at: None,
                size: None,
            }
        );
        assert_eq!(items[2].timestamp(), None, "pre-epoch deletedAt is unknown");

        assert_eq!(parse_staging_json("[]"), Some(Vec::new()));
        assert_eq!(parse_staging_json(""), Some(Vec::new()));
        // Missing a required key, wrong types, truncation, trailing
        // garbage: the whole payload is malformed, never half-guessed.
        for bad in [
            r#"[{"stageId":"s","name":"a.txt"}]"#,
            r#"[{"stageId":"s","name":"a.txt","originUri":"content://d/1","deletedAt":"soon","size":1}]"#,
            r#"[{"stageId":"s","name":"a.txt","originUri":"content://d/1","deletedAt":1,"size":1}]trailing"#,
            "[{\"stageId\":",
            "not json",
            "{}",
        ] {
            assert_eq!(parse_staging_json(bad), None, "payload {bad:?}");
        }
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
