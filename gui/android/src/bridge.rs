// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Android-only wiring of the canonical JNI bridge (ADR-0016 D1/D2/D3/D4/D5).
//!
//! Registration order matters: the Java→Rust facade must exist before any
//! native callback can fire, the a11y tree/intent seams must exist before the
//! Java helper injects, and `SoveraBridge.init(Activity)` (typed seam
//! [`seams::attach_java_bridge`]) runs only after all three are installed.
//!
//! `JniFacade: Send + Sync`, while Slint's generated window handle is not.
//! Therefore the facade holds **only** plain, lock-protected data and an mpsc
//! sender. The receiver lives on the UI thread in a Slint `Timer`, which drains
//! [`UiCommand`] values and touches the window there. No JNI callback ever
//! captures a Slint handle, and no `unsafe` is needed in this crate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock, mpsc};

use sovera_a11y::{A11yIntent, A11yTree, tree_for_snapshot};
use sovera_core::{RootEntry, discover_roots, merge_android_volumes};
use sovera_gui::{GuiAction, GuiApp};
use sovera_gui_native::android::{
    A11yAction, AutoPickGuard, JniBridgeAttacher, JniFacade, SafRequestKind, SafRoot,
    configure_a11y, default_root_path, installed_apps_json, jni_entry_points, media_delete_request,
    media_permissions_json, media_trash_request, register_android_saf, request_media_permissions,
    request_open_tree, request_tree_grant, set_facade, system_entries_json, volumes_json,
};
use sovera_vfs::{BackendRegistry, SafBackend, SafCaps, SafJni, VfsBackend, VfsError, VfsPath};

use crate::{mobile, seams};

/// Synchronous system-back handler, registered by `mobile.rs` (see
/// [`FacadeState::set_back_handler`]).
///
/// Called on the Android UI thread from inside the JNI back dispatch
/// (`nativeOnBackPressed`): it must run the mobile `tab_back` chain
/// synchronously and answer whether the press was consumed. It must be
/// prompt and must not perform blocking I/O — listings stay on their
/// existing worker threads, exactly as the header Back button's path does.
pub(crate) type BackHandler = Arc<dyn Fn() -> bool + Send + Sync>;

/// Pure-data work item sent from a JNI thread to the Slint UI thread.
#[derive(Debug)]
pub(crate) enum UiCommand {
    /// Canonical AccessKit intent from the UI-thread tree source.
    Intent(A11yIntent),
    /// Wire-form action delivered by the JNI agent.
    A11yAction(seams::A11yActionWire),
    /// A SAF root delivered by the Activity Result callback.
    SafRoot {
        uri: String,
        /// Per-root read/write truth for this root only (mobile Local tab).
        root_caps: seams::RootCaps,
        /// Per-root backend envelope (`write`/`persist`/`list_tree`) folded
        /// into the backend's global `SafCaps` by recomputation.
        envelope: SafCaps,
        persistable: bool,
    },
    /// Currently held SAF URIs after a permissions reconciliation, with
    /// the per-URI live grant bits probed at reconciliation time
    /// (WS8 MEDIUM-2; a missing entry means "unknown", never a claim).
    SafPermissions {
        retained: BTreeSet<String>,
        granted_flags: BTreeMap<String, i32>,
    },
    /// Runtime-permission dialog outcome (parallel name/grant arrays) for
    /// the Library media permissions; applied to the `FacadeState` media
    /// cache on the UI thread. Two empty arrays = cancelled dialog.
    PermissionsResult {
        permissions: Vec<String>,
        grant_results: Vec<i32>,
    },
    /// MediaStore consent-dialog outcome (`kind` is `trash`/`restore`/
    /// `delete`, `success` is `RESULT_OK` only); status surface here.
    /// On a success the mobile Recycle Bin listing is marked stale
    /// (`mobile::note_trash_consent`) so the pump's refresh re-lists
    /// through `FacadeState::trash_listing` (on `RESULT_OK` the
    /// consented operation has completely finished, per the official
    /// `MediaStore` reference).
    ConsentResult { kind: String, success: bool },
    /// Navigate to an already-validated path.
    Open(String),
    /// Host-side status text to apply on the UI thread via
    /// `GuiApp::set_status` (Rust-side string; no Slint change).
    StatusHint(String),
}

/// Status shown when the user picks no folder (cancel/failure): the
/// app-owned folder stays browsable, nothing else was granted.
const NO_FOLDER_HINT: &str = "No folder picked: browsing the app folder only";

/// System per-app persisted URI-grant budget: 512 on API 30+ and 128 on
/// API 29 (AOSP `UriGrantsManagerService.MAX_PERSISTED_URI_GRANTS`:
/// android-10.0.0_r47 = 128, android-11.0.0_r1 = 512). Beyond the budget
/// the system silently prunes the oldest persisted grants, so a grant
/// taken near the cap can vanish underneath the user. Retired roots must
/// therefore hand their budget back via `release_dropped_roots`
/// (release-on-forget); surfacing eviction choices in the UI when the
/// retained count approaches this budget is a follow-up slice, not this
/// one. SAF grants need no manifest permission, so nothing here changes
/// the permission surface.
const SAF_PERSISTED_GRANT_BUDGET: usize = 512;

/// Row cap for the MediaStore half of [`FacadeState::trash_listing`]:
/// the Java side defaults `limit <= 0` to 512 (`MediaBridge`
/// `DEFAULT_LIMIT`, mirroring the core library page default) and
/// clamps to its own hard bound, so 512 here keeps the listing page
/// sized like a library page. The Java `queryTrashed` merge truncates
/// to the same limit after its modified-descending sort.
const TRASH_MEDIA_LIMIT: i32 = 512;

/// Send + Sync state behind [`SoveraJniFacade`]. No Slint types live here.
pub(crate) struct FacadeState {
    pub(crate) controller: Arc<Mutex<GuiApp>>,
    tree: Mutex<A11yTree>,
    rows: Mutex<usize>,
    /// The JNI facade is reused across backend rebuilds; never cached per root.
    saf_jni: Arc<dyn SafJni>,
    /// Concrete backend: `register_root`/`persist_grant` are inherent methods,
    /// not part of `VfsBackend`. Clones share its root allow-list.
    saf: RwLock<Option<SafBackend>>,
    /// Mirror of the delivered roots, used to rebuild after a grant is revoked.
    saf_roots: Mutex<BTreeSet<String>>,
    /// Backend safety-floor envelope, recomputed from `root_envelopes`
    /// after every change (never a monotonic union carried across
    /// rebuilds, so revocation shrinks it).
    saf_caps: Mutex<SafCaps>,
    /// Per-root read/write truth keyed by the exact root string (the
    /// retained/delivered URI, trailing `/` trimmed — the same key as
    /// `saf_roots`). Catalogue storage keys (`RootId::as_storage_key`,
    /// e.g. `android-data`) resolve through [`FacadeState::root_caps`].
    /// Entries for released roots are dropped on every rebuild and
    /// wholesale on reconciliation.
    root_caps_map: Mutex<BTreeMap<String, seams::RootCaps>>,
    /// Per-root backend envelopes keyed as `root_caps_map`, folded into
    /// `saf_caps` by `seams::backend_caps_for_roots`. Kept beside the
    /// read/write map because `persist`/`list_tree` are envelope facts
    /// that `RootCaps` deliberately does not carry.
    root_envelopes: Mutex<BTreeMap<String, SafCaps>>,
    /// Once-per-session guard for the first-run SAF tree auto-pick.
    auto_pick: Mutex<AutoPickGuard>,
    /// Whether a permissions reconciliation has been applied this session,
    /// making "no grant" an authoritative answer rather than "unknown yet".
    saf_reconciled: Mutex<bool>,
    /// App-owned default root resolved once through JNI and cached, so the
    /// permissions command path mutates no JNI on the UI thread per tick.
    /// Only a non-`"/"` answer is cached; `"/"` retries next time.
    default_root: Mutex<Option<String>>,
    /// Storage-roots catalogue built once at install: the static
    /// `discover_roots()` entries merged with the Java volumes
    /// snapshot. Cached here for the mobile Local-tab catalogue
    /// slice, which reads it via `catalogue_roots()` at startup.
    catalogue_roots: Mutex<Vec<RootEntry>>,
    /// Library media-permission cache: seeded from
    /// `MediaBridge.hasMediaPermissions()` at install and folded with
    /// every permission-dialog result on the UI thread. Never persisted
    /// by SOVERA (grants change in system settings; the Java probe is the
    /// start-up truth — see `seams::MediaPermissions`).
    media_permissions: Mutex<seams::MediaPermissions>,
    /// Installed-apps snapshot, fetched lazily on first `installed_apps()`
    /// call and cached for the session (packages change rarely; a stale
    /// list is refreshed by restarting the app — no TTL in this slice).
    installed_apps: Mutex<Option<Vec<seams::InstalledApp>>>,
    /// System catalogue snapshot, fetched lazily on first
    /// `system_entries()` call and cached for the session.
    system_entries: Mutex<Option<Vec<seams::SystemEntry>>>,
    /// Synchronous system-back handler (see [`BackHandler`]), registered
    /// by `mobile::run_mobile` right after it installs the facade handle
    /// and builds its `MobileNav` (the `FACADE` precedent in `mobile.rs`).
    ///
    /// FRONTEND HOOK POINT: that registration — one
    /// `bridge.set_back_handler(...)` call in `run_mobile`, capturing the
    /// controller, nav and UI weak handle and adapting `tab_back` to
    /// return "consumed" — is the only remaining wiring for system back;
    /// until it lands, every press honestly answers `false` here and the
    /// activity finishes, exactly as before this slice. A fresh
    /// `FacadeState` is built per `bridge::install`, so a handler captured
    /// against a destroyed Activity's nav/UI can never survive recreation.
    back_handler: Mutex<Option<BackHandler>>,
    /// Bounded: a JNI burst must never grow the queue without limit.
    tx: mpsc::SyncSender<UiCommand>,
}

impl FacadeState {
    fn new(
        controller: Arc<Mutex<GuiApp>>,
        saf_jni: Arc<dyn SafJni>,
        tx: mpsc::SyncSender<UiCommand>,
    ) -> Self {
        Self {
            controller,
            tree: Mutex::new(A11yTree::default()),
            rows: Mutex::new(0),
            saf_jni,
            saf: RwLock::new(None),
            saf_roots: Mutex::new(BTreeSet::new()),
            saf_caps: Mutex::new(SafCaps::none()),
            root_caps_map: Mutex::new(BTreeMap::new()),
            root_envelopes: Mutex::new(BTreeMap::new()),
            auto_pick: Mutex::new(AutoPickGuard::new()),
            saf_reconciled: Mutex::new(false),
            default_root: Mutex::new(None),
            catalogue_roots: Mutex::new(Vec::new()),
            media_permissions: Mutex::new(seams::MediaPermissions::none()),
            installed_apps: Mutex::new(None),
            system_entries: Mutex::new(None),
            back_handler: Mutex::new(None),
            tx,
        }
    }

    fn enqueue(&self, command: UiCommand) {
        match self.tx.try_send(command) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                eprintln!("sovera-gui-android: UI command queue full; dropping command");
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                eprintln!("sovera-gui-android: UI command queue closed");
            }
        }
    }

    fn caps(&self) -> SafCaps {
        *self
            .saf_caps
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn backend(&self) -> Option<SafBackend> {
        // Recover a poisoned slot instead of returning `None`: silently
        // keeping the previous backend is worst exactly here, where
        // revocation correctness lives.
        self.saf
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
            .cloned()
    }

    /// The JNI-resolved default root, cached after the first non-`"/"`
    /// answer (see the `default_root` field). Resolution itself logs and
    /// falls back to `"/"`; this accessor never panics.
    fn cached_default_root(&self) -> String {
        {
            let guard = self
                .default_root
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(cached) = guard.as_ref() {
                return cached.clone();
            }
        }
        let resolved = resolve_default_root();
        if resolved != "/" {
            *self
                .default_root
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = Some(resolved.clone());
        }
        resolved
    }

    /// The install-time merged catalogue (see the
    /// `catalogue_roots` field). Consumed by the mobile Local-tab
    /// slice at startup (`mobile::run_mobile`).
    pub(crate) fn catalogue_roots(&self) -> Vec<RootEntry> {
        self.catalogue_roots
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Per-root capabilities for `root_key`, or `None` when no grant is
    /// held (or known) for that root — absence is "no claim", never a
    /// guessed capability.
    ///
    /// Lookup order: the exact root string first (the retained/delivered
    /// URI key the map is stored under, trailing `/` ignored), then the
    /// catalogue storage key (`RootId::as_storage_key`, e.g.
    /// `android-data`), resolved by classifying each held root URI with
    /// `seams::root_storage_key_for_uri`; the first match in key order
    /// wins. Per-root isolation is the point: a writable root never makes
    /// another root answer `write`.
    pub fn root_caps(&self, root_key: &str) -> Option<seams::RootCaps> {
        let map = self
            .root_caps_map
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(caps) = map.get(root_key.trim_end_matches('/')) {
            return Some(*caps);
        }
        map.iter()
            .find(|(root_uri, _)| {
                seams::root_storage_key_for_uri(root_uri).as_deref() == Some(root_key)
            })
            .map(|(_, caps)| *caps)
    }

    /// The `sovera://saf/…` path opening `package`'s
    /// `Android/data/<package>` folder on the volume mounted at
    /// `primary_path`, translated through a currently registered SAF
    /// tree root by the concrete backend — or `None` when no grant
    /// covering that package on that volume is held.
    ///
    /// This is the per-app counterpart of the picker flow: app taps
    /// with a grant held must open this path (which the listing worker
    /// routes to the SAF backend by scheme), never the plain volume
    /// path, which scoped storage refuses on API 30+ even when a grant
    /// exists. `None` is the signal to launch the seeded grant picker
    /// or report the denied state; it must not fall back to the local
    /// path. The translation is derived from the registered roots at
    /// call time (whole-area roots gain a `!<package>` trail,
    /// per-package roots are returned themselves), so a rebuild or
    /// revocation is reflected immediately — there is no alias table
    /// to keep in sync. See `SafBackend::saf_path_for_android_data`.
    pub fn saf_path_for_android_data(&self, primary_path: &str, package: &str) -> Option<String> {
        self.backend()
            .and_then(|backend| backend.saf_path_for_android_data(primary_path, package))
    }

    /// The `Android/obb` counterpart of
    /// [`Self::saf_path_for_android_data`]; the translation rules are
    /// identical, only the area segment differs.
    pub fn saf_path_for_android_obb(&self, primary_path: &str, package: &str) -> Option<String> {
        self.backend()
            .and_then(|backend| backend.saf_path_for_android_obb(primary_path, package))
    }

    /// Translates any `<primary>/Android/data|obb/<pkg>[/…]` volume
    /// path to its `sovera://saf/…` form through the currently
    /// registered roots (see `SafBackend::saf_path_for_local_android_path`),
    /// or `None` when no held grant covers it. Prefer the per-package
    /// helpers above for app taps; this general form serves deeper
    /// local sub-paths built from a seed path.
    pub fn saf_path_for_local_android_path(&self, local_path: &str) -> Option<String> {
        self.backend()
            .and_then(|backend| backend.saf_path_for_local_android_path(local_path))
    }

    /// Whether any Library media collection currently has usable access,
    /// recomputed from the cache on every call (seeded from the persisted
    /// Java probe at install, folded with each dialog result).
    pub fn media_permissions_granted(&self) -> bool {
        self.media_permissions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .any_granted()
    }

    /// Whether one Library collection (`images`/`audio`/`video`/
    /// `documents`/`recent`) currently has usable access; see
    /// [`seams::MediaPermissions::media_permission`] for the per-collection
    /// rules (selected-photos access counts for the visual collections).
    pub fn media_permission(&self, collection: &str) -> bool {
        self.media_permissions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .media_permission(collection)
    }

    /// Re-seeds the media cache from `MediaBridge.hasMediaPermissions()`
    /// (the persisted check) and returns the recomputed any-grant answer.
    ///
    /// Called once at install, after the Java bridge attach. A JNI failure
    /// or a malformed seed leaves the existing cache untouched (initially
    /// no grants, never a guessed grant) and is logged data-free. The
    /// dialogue-result path updates the same cache through
    /// `UiCommand::PermissionsResult` without re-probing.
    pub(crate) fn refresh_media_permissions(&self) -> bool {
        match media_permissions_json() {
            Ok(snapshot) => {
                if let Some(parsed) = seams::MediaPermissions::parse_has_permissions_json(&snapshot)
                {
                    *self
                        .media_permissions
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner()) = parsed;
                } else {
                    eprintln!("sovera-gui-android: media permission seed malformed; keeping cache");
                }
            }
            Err(error) => {
                eprintln!("sovera-gui-android: media permission seed unavailable: {error}");
            }
        }
        self.media_permissions_granted()
    }

    /// Launches the media runtime-permission dialog (the Java
    /// `MediaBridge.requestMediaPermissions` static) for an explicit user
    /// gesture with rationale — never at cold start.
    ///
    /// Returns `true` only when the dialog was launched or posted; `false`
    /// while the bridge/launcher is not ready (the caller may retry). The
    /// outcome updates the cache through the `PermissionsResult` command.
    pub fn request_media_permissions(&self) -> bool {
        // Unqualified call resolves to the imported free function, not to
        // this method (methods are only reachable through `self.`).
        request_media_permissions()
    }

    /// Launches the SAF tree picker seeded at `initial_uri`'s location.
    ///
    /// The value is a filesystem *path* (Java
    /// `SafBridge.requestTreeForPath` builds the tree document URI for
    /// it) or a ready-made `content://` tree/document URI (passed
    /// through). Best-effort and synchronous only in the launch:
    /// returns `true` when the picker was actually
    /// launched or posted, `false` when the bridge is not attached /
    /// the launcher is not registered yet (the caller may retry; the
    /// auto-pick shot is not consumed then). A successful launch
    /// consumes the one-shot auto-pick, exactly like
    /// `request_tree_explicit`, so `maybe_auto_pick` cannot immediately
    /// fire a second, generic picker over this one; the result arrives
    /// through the existing `on_saf_result`/`on_saf_root` flow, which
    /// registers whatever root the user actually chose. The path/URI
    /// is never logged (SAF-3).
    pub fn request_root_grant(&self, initial_uri: &str) -> bool {
        let launched = request_tree_grant(initial_uri);
        if launched {
            self.note_auto_pick_requested();
        }
        launched
    }

    /// The installed-apps snapshot, fetched over JNI on first call and
    /// cached for the session (see the `installed_apps` field).
    ///
    /// A JNI failure or a malformed payload caches the honest empty list
    /// rather than re-probing Java on every call; the parse itself is the
    /// host-tested `seams::parse_installed_apps_json`.
    pub fn installed_apps(&self) -> Vec<seams::InstalledApp> {
        {
            let guard = self
                .installed_apps
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(cached) = guard.as_ref() {
                return cached.clone();
            }
        }
        let payload = installed_apps_json();
        let parsed = match seams::parse_installed_apps_json(&payload) {
            Some(apps) => apps,
            None => {
                eprintln!(
                    "sovera-gui-android: installed-apps snapshot malformed; treating as empty"
                );
                Vec::new()
            }
        };
        *self
            .installed_apps
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(parsed.clone());
        parsed
    }

    /// The System catalogue snapshot, fetched over JNI on first call and
    /// cached for the session (see the `system_entries` field). Same
    /// failure discipline as [`FacadeState::installed_apps`].
    pub fn system_entries(&self) -> Vec<seams::SystemEntry> {
        {
            let guard = self
                .system_entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(cached) = guard.as_ref() {
                return cached.clone();
            }
        }
        let payload = system_entries_json();
        let parsed = match seams::parse_system_entries_json(&payload) {
            Some(entries) => entries,
            None => {
                eprintln!("sovera-gui-android: system catalogue malformed; treating as empty");
                Vec::new()
            }
        };
        *self
            .system_entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(parsed.clone());
        parsed
    }

    /// The unified mobile Recycle Bin listing: SAF staging entries
    /// merged with MediaStore trashed items, newest first.
    ///
    /// Each source fails independently and is reported honestly in
    /// [`seams::MobileTrashListing`]: a failing source leaves the
    /// other source's items in place with its own `available` flag
    /// `false`, so "unavailable" is never presented as "empty bin".
    /// This method therefore has no `Err` case — partial failure is
    /// data, not an error.
    ///
    /// The staged half reads through the synchronous
    /// [`SafJni::list_staging`] call this facade already owns
    /// (`self.saf_jni`, the same adapter `SafBackend::list_trash`
    /// wraps): the trait's `TrashEntry` drops the sidecar's
    /// `originUri` and hides the stage id behind the `TrashId`, both
    /// of which [`seams::MobileTrashItem::Staged`] carries, so the
    /// listing parses the staging JSON directly (pure parser:
    /// `seams::parse_staging_json`). The media half runs the Java
    /// `queryTrashed` union (`QUERY_ARG_MATCH_TRASHED = MATCH_ONLY`,
    /// API 30+; below that the Java side returns an honest empty
    /// page — as does the JNI wrapper while detached, so a pre-attach
    /// listing may report the media source available-but-empty) through
    /// the library payload parser, which keeps only rows recorded as
    /// trashed.
    ///
    /// Blocking JNI/provider work: call off the UI thread (the
    /// listing workers in `mobile` are the intended callers). URIs
    /// and paths never reach the log (SAF-3) — failures are logged as
    /// fixed phrases only.
    pub fn trash_listing(&self) -> seams::MobileTrashListing {
        let staged = self.staged_trash_items();
        let media = self.trashed_media_items(TRASH_MEDIA_LIMIT);
        seams::MobileTrashListing::assemble(staged, media)
    }

    /// The staged half of [`FacadeState::trash_listing`]: `Some`
    /// items for an available source (possibly an empty bin),
    /// `None` when the staging call or its parsing failed.
    fn staged_trash_items(&self) -> Option<Vec<seams::MobileTrashItem>> {
        let payload = match self.saf_jni.list_staging() {
            Ok(payload) => payload,
            Err(_) => {
                eprintln!("sovera-gui-android: staged trash listing unavailable");
                return None;
            }
        };
        match seams::parse_staging_json(&payload) {
            Some(items) => Some(items),
            None => {
                eprintln!(
                    "sovera-gui-android: staged trash listing malformed; \
                     treating the staged source as unavailable"
                );
                None
            }
        }
    }

    /// The MediaStore half of [`FacadeState::trash_listing`]: `Some`
    /// items for an available source (possibly an empty bin),
    /// `None` on a security refusal or a malformed payload.
    fn trashed_media_items(&self, limit: i32) -> Option<Vec<seams::MobileTrashItem>> {
        let payload = crate::library::fetch_media_trashed(limit);
        match crate::library::trashed_items_from_payload(&payload) {
            crate::library::TrashedPayload::Items(items) => Some(items),
            crate::library::TrashedPayload::SecurityRefused => {
                eprintln!(
                    "sovera-gui-android: media trash listing refused (permission); \
                     treating the media source as unavailable"
                );
                None
            }
            crate::library::TrashedPayload::Malformed => {
                eprintln!(
                    "sovera-gui-android: media trash listing malformed; \
                     treating the media source as unavailable"
                );
                None
            }
        }
    }

    /// Launches the MediaStore trash consent dialog for `uris`
    /// (`MediaStore.createTrashRequest(resolver, uris, true)` on the
    /// Java side).
    ///
    /// The batch is validated by `seams::consent_uris_csv` (non-empty,
    /// plain `content://` URIs only, at most
    /// [`seams::MAX_CONSENT_URIS`] — the API 36 per-request cap the
    /// Java side enforces again) and refused without launching when
    /// invalid; larger selections are the caller's to chunk, never
    /// silently truncated here.
    ///
    /// Returns `true` only when the dialog was launched or posted.
    /// The outcome arrives asynchronously as
    /// `UiCommand::ConsentResult { kind: "trash", success }`: on
    /// `RESULT_OK` the items are already trashed (the official
    /// reference: the operation has completely finished before the
    /// result is delivered), so callers re-list via
    /// [`FacadeState::trash_listing`] after a success status. URIs
    /// are never logged.
    pub fn trash_media(&self, uris: &[String]) -> bool {
        self.launch_trash_consent(uris, true)
    }

    /// Launches the MediaStore restore consent dialog for `uris`
    /// (the same `createTrashRequest` with `value = false`: on
    /// approval `IS_TRASHED` is cleared). Same validation, return
    /// value and asynchronous `ConsentResult { kind: "restore" }`
    /// contract as [`FacadeState::trash_media`].
    pub fn restore_media(&self, uris: &[String]) -> bool {
        self.launch_trash_consent(uris, false)
    }

    /// Launches the MediaStore permanent-delete consent dialog for
    /// `uris` (`MediaStore.createDeleteRequest(resolver, uris)`; on
    /// approval the provider deletes the items before the result is
    /// delivered). Same validation and return-value contract as
    /// [`FacadeState::trash_media`]; the outcome kind is `"delete"`.
    pub fn delete_media(&self, uris: &[String]) -> bool {
        let Some(csv) = seams::consent_uris_csv(uris) else {
            eprintln!(
                "sovera-gui-android: media delete request refused \
                 (empty, invalid or oversized URI list)"
            );
            return false;
        };
        media_delete_request(&csv)
    }

    /// Shared trash/restore launcher behind
    /// [`FacadeState::trash_media`] / [`FacadeState::restore_media`].
    fn launch_trash_consent(&self, uris: &[String], trash: bool) -> bool {
        let Some(csv) = seams::consent_uris_csv(uris) else {
            eprintln!(
                "sovera-gui-android: media trash/restore request refused \
                 (empty, invalid or oversized URI list)"
            );
            return false;
        };
        media_trash_request(&csv, trash)
    }

    /// Restores one staged entry to its recorded origin (create +
    /// copy + size-verify + staging cleanup on the Java side),
    /// delegating to the `SafBackend` trash trait with the exact
    /// `staging:<stageId>` `TrashId` encoding `saf.rs` defines
    /// (built by `seams::staged_trash_id`).
    ///
    /// Returns `true` only when the restore completed; `false` for
    /// a malformed stage id, a missing backend, or any backend
    /// refusal (a name collision at the origin keeps the staged
    /// entry). Blocking: the restore streams the staged payload, so
    /// call off the UI thread and outside any Tokio runtime (a fresh
    /// current-thread runtime is built per call, as in
    /// `release_dropped_roots`). The stage id is never logged.
    pub fn restore_staged(&self, stage_id: &str) -> bool {
        let Some(id) = seams::staged_trash_id(stage_id) else {
            eprintln!("sovera-gui-android: staged restore refused (invalid stage id)");
            return false;
        };
        let Some(backend) = self.backend() else {
            eprintln!("sovera-gui-android: staged restore unavailable (no SAF backend)");
            return false;
        };
        let done = block_on_trash_operation(backend.restore_trash(&id));
        if !done {
            eprintln!("sovera-gui-android: restoring a staged entry failed");
        }
        done
    }

    /// Permanently purges one staged entry (payload + sidecar),
    /// delegating to `SafBackend::discard_trash` with the `staging:`
    /// `TrashId` encoding. Same validation, blocking and logging
    /// contract as [`FacadeState::restore_staged`].
    pub fn discard_staged(&self, stage_id: &str) -> bool {
        let Some(id) = seams::staged_trash_id(stage_id) else {
            eprintln!("sovera-gui-android: staged discard refused (invalid stage id)");
            return false;
        };
        let Some(backend) = self.backend() else {
            eprintln!("sovera-gui-android: staged discard unavailable (no SAF backend)");
            return false;
        };
        let done = block_on_trash_operation(backend.discard_trash(std::slice::from_ref(&id)));
        if !done {
            eprintln!("sovera-gui-android: discarding a staged entry failed");
        }
        done
    }

    /// Permanently purges every staged entry, delegating to
    /// `SafBackend::empty_trash`. Same blocking contract as
    /// [`FacadeState::restore_staged`]; `true` only when the staging
    /// bin is empty afterwards. MediaStore trash is untouched (the
    /// system owns its expiry and its consent-gated deletes).
    pub fn empty_staged(&self) -> bool {
        let Some(backend) = self.backend() else {
            eprintln!("sovera-gui-android: emptying staged trash unavailable (no SAF backend)");
            return false;
        };
        let done = block_on_trash_operation(backend.empty_trash());
        if !done {
            eprintln!("sovera-gui-android: emptying the staged trash failed");
        }
        done
    }

    fn roots(&self) -> BTreeSet<String> {
        self.saf_roots
            .lock()
            .ok()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Rebuilds the backend with exactly `roots` and publishes it for previews.
    ///
    /// `SafBackend` has no unregister operation: a revoked grant must be
    /// dropped by replacing the backend (and the allow-list shared with its
    /// clones) rather than by forgetting a flag. Registration here is also
    /// the whole of the per-app `Android/data`/`obb` wiring: the backend
    /// derives each package's SAF path from these registered roots at
    /// call time, so this rebuild (and the in-place `register_root` in
    /// the `SafRoot` arm below) automatically starts and stops covering
    /// per-package paths as grants arrive and are revoked — no separate
    /// alias registration exists to synchronise.
    fn rebuild_saf_backend(&self, caps: SafCaps, roots: &BTreeSet<String>) {
        let backend = SafBackend::new(Arc::clone(&self.saf_jni), caps);
        for uri in roots {
            let _ = backend.register_root(uri);
        }
        // Recover a poisoned slot rather than silently keeping the
        // pre-revocation backend installed.
        match self.saf.write() {
            Ok(mut slot) => *slot = Some(backend.clone()),
            Err(poison) => *poison.into_inner() = Some(backend.clone()),
        }
        *self
            .saf_roots
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = roots.clone();
        *self
            .saf_caps
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = caps;
        // Released roots lose their per-root entries here too: the maps
        // must never keep answering capabilities for a root the backend
        // allow-list no longer contains.
        {
            let mut caps_by_root = self
                .root_caps_map
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            caps_by_root.retain(|root, _| roots.contains(root));
        }
        {
            let mut envelopes = self
                .root_envelopes
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            envelopes.retain(|root, _| roots.contains(root));
        }
        mobile::install_saf_backend(Arc::new(backend));
    }

    /// Consumes the one-shot auto-pick for this grant cycle (launch,
    /// cancel or failure — never re-armed except by `note_saf_grant`).
    fn note_auto_pick_requested(&self) {
        self.auto_pick
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .record_request();
    }

    /// Re-arms the auto-pick guard after a grant success (picked now or
    /// restored from persisted permissions).
    fn note_saf_grant(&self) {
        self.auto_pick
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .record_grant();
    }

    /// Evaluates the first-run SAF tree auto-pick on the UI pump tick.
    ///
    /// Fires at most once per grant cycle and only when every gate in
    /// `AutoPickGuard::should_request` is open (no grant, reconciled,
    /// user interacted, not yet requested). A `false` from Java means the
    /// launcher is not registered yet, so the next tick retries; a JNI
    /// error consumes the shot instead of retrying every 16 ms. Never
    /// logs a URI (SAF-3).
    pub(crate) fn maybe_auto_pick(&self) {
        if !mobile::user_interacted() {
            return;
        }
        let reconciled = *self
            .saf_reconciled
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !reconciled {
            return;
        }
        let has_grant = !self.roots().is_empty();
        let should = {
            let guard = self
                .auto_pick
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            guard.should_request(has_grant, reconciled, mobile::user_interacted())
        };
        if !should {
            return;
        }
        match request_open_tree() {
            Ok(true) => self.note_auto_pick_requested(),
            Ok(false) => {}
            Err(error) => {
                eprintln!("sovera-gui-android: SAF auto-pick unavailable: {error}");
                self.note_auto_pick_requested();
            }
        }
    }

    /// Launches the SAF tree picker for an explicit user gesture
    /// (`request-action("saf-pick-tree")`, relayed by the pump).
    ///
    /// Bypasses every auto-pick gate — the gesture itself is the consent,
    /// so no reconciliation/interaction preconditions apply — but still
    /// consumes the auto-pick shot via `note_auto_pick_requested`, so a
    /// cancel here cannot make `maybe_auto_pick` immediately re-launch.
    /// A later grant success re-arms the guard as usual, and the result
    /// arrives through the existing `on_saf_result`/`on_saf_root` flow.
    ///
    /// Returns `true` when the gesture is handled (picker launched, or a
    /// terminal JNI failure consumed the shot) and the pump should clear
    /// its pending flag; `false` only when the Java launcher is not
    /// registered yet, so the pump retries next tick without looping or
    /// logging. Never logs a URI (SAF-3).
    pub(crate) fn request_tree_explicit(&self) -> bool {
        match request_open_tree() {
            Ok(true) => {
                self.note_auto_pick_requested();
                true
            }
            Ok(false) => false,
            Err(error) => {
                eprintln!("sovera-gui-android: SAF explicit pick unavailable: {error}");
                self.note_auto_pick_requested();
                true
            }
        }
    }

    /// Registers (or replaces) the synchronous system-back handler.
    ///
    /// Called once by `mobile::run_mobile` after the nav and UI handle
    /// exist (see the `back_handler` field for the exact hook point and
    /// snippet). Replacement is intentional, mirroring `set_facade`: an
    /// activity recreation installs a fresh facade bound to the new UI,
    /// and the new handler must win over any stale closure. The handler
    /// runs on the Android UI thread during JNI back dispatch, so it may
    /// touch `GuiApp`/`MobileNav` state directly — the one place in this
    /// bridge where that is sound — but it must answer promptly and never
    /// block on I/O (see [`BackHandler`]).
    pub(crate) fn set_back_handler(&self, handler: BackHandler) {
        *self
            .back_handler
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(handler);
    }

    /// Answers one synchronous system-back query: `true` only when a
    /// handler is registered *and* it consumed the press.
    ///
    /// No handler (frontend registration not yet landed, or a host build)
    /// is honestly `false` — Java then runs the default chain and the
    /// activity finishes. There is deliberately no `UiCommand` variant for
    /// this: an enqueue-only design would have to guess the answer before
    /// the UI thread ran, lying at the Local landing root. The handler
    /// `Arc` is cloned out from under the lock so the callback itself runs
    /// lock-free here (it takes the controller/nav locks, never this one).
    pub(crate) fn on_back_pressed(&self) -> bool {
        let handler = self
            .back_handler
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        run_back_handler(handler.as_ref())
    }
}

/// Runs one registered back handler, if any, under `catch_unwind`.
///
/// A panicking handler reads as "not consumed" (logged data-free) rather
/// than unwinding into the JNI dispatch or — worse — being reported as
/// consumed; the JNI entry point guards again at its own boundary, so the
/// press can never cross into the JVM as an unwind from either layer.
fn run_back_handler(handler: Option<&BackHandler>) -> bool {
    let Some(handler) = handler else {
        return false;
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler())) {
        Ok(handled) => handled,
        Err(_) => {
            eprintln!(
                "sovera-gui-android: system-back handler panicked; \
                 treating the press as unhandled"
            );
            false
        }
    }
}

/// Adapts the JNI agent's foreign trait to this crate's local seam.
///
/// `sovera-gui-native` cannot depend on `sovera-gui-android` (dependency
/// cycle), so this one-line adapter is the only legal implementation site.
#[derive(Debug, Default, Clone)]
struct Attacher(Arc<JniBridgeAttacher>);

impl seams::JavaBridgeAttacher for Attacher {
    fn attach(&self) {
        // The foreign trait's implementation logs its own JNI errors.
        sovera_gui_native::android::JavaBridgeAttacher::attach(&*self.0);
    }
}

/// Adapts the JNI agent's safe raw-pointer hand-off to this crate's local seam.
#[derive(Debug, Default, Clone, Copy)]
struct Supplier;

impl seams::JavaActivitySupplier for Supplier {
    fn set_activity(&self, handle: seams::JavaActivityHandle) {
        let _ = sovera_gui_native::android::set_java_activity_from_ptr(handle.raw());
    }
}

/// Resolves the app-owned default root through `SoveraBridge.defaultRootPath()`.
///
/// Returns `"/"` only as a last resort (no Activity attached, or both
/// app-owned dirs unavailable); that case is logged to stderr and never
/// panics. Callers then rely on listing-error surfacing in `mobile` rather
/// than showing a silently empty folder.
fn resolve_default_root() -> String {
    match default_root_path() {
        Ok(path) if path != "/" => path,
        Ok(_) => {
            eprintln!(
                "sovera-gui-android: no app-owned default root available; \
                 falling back to / (listing may fail under scoped storage)"
            );
            String::from("/")
        }
        Err(error) => {
            eprintln!("sovera-gui-android: default root unavailable ({error}); falling back to /");
            String::from("/")
        }
    }
}

/// Fetches the Java volumes snapshot (`SoveraBridge.volumesJson()`).
///
/// Any failure — no Activity attached yet, or a JNI error — yields
/// the empty snapshot `"[]"`, logged data-free (the snapshot content
/// is never written to the log). The Java side already returns
/// `"[]"` for its own failures and never throws across JNI, so this
/// is belt-and-braces for the pre-attach window. Parsing and
/// catalogue semantics live in `sovera_core::roots`.
fn volumes_snapshot() -> String {
    match volumes_json() {
        Ok(snapshot) if !snapshot.is_empty() => snapshot,
        Ok(_) => String::from("[]"),
        Err(_) => {
            eprintln!("sovera-gui-android: volumes snapshot unavailable; using empty snapshot");
            String::from("[]")
        }
    }
}

/// Builds the Android catalogue: `discover_roots()` merged with the
/// live volumes snapshot (see `sovera_core::merge_android_volumes`).
///
/// `install` caches the result in `FacadeState::catalogue_roots`
/// at startup — after the Java bridge attach, so the snapshot fetch
/// has an Activity — instead of re-enumerating volumes over JNI per
/// tick. `mobile.rs` reads it once via `catalogue_roots()`.
fn merged_android_roots() -> Vec<RootEntry> {
    merge_android_volumes(discover_roots(), &volumes_snapshot())
}

/// Installed before `seams::set_java_activity` in `android_main`, so the
/// unowned Activity pointer is promoted to an owned GlobalRef on first launch.
pub(crate) fn install_activity_supplier() {
    let _ = seams::install_java_activity_supplier(std::sync::Arc::new(Supplier));
}

/// Installs all bridges and returns the UI-thread command receiver.
pub(crate) fn install(
    controller: Arc<Mutex<GuiApp>>,
) -> Result<(Arc<FacadeState>, mpsc::Receiver<UiCommand>), String> {
    // Retain every Java-called JNI export in the cdylib (see
    // `sovera_gui_native::android::jni_entry_points`).
    std::hint::black_box(jni_entry_points());
    let (tx, rx) = mpsc::sync_channel(256);
    let mut registry = BackendRegistry::new();
    let mount = register_android_saf(&mut registry, SafCaps::none())
        .map_err(|error| format!("register_android_saf: {error}"))?;
    let state = Arc::new(FacadeState::new(controller, mount.jni(), tx));

    // 1. Java -> Rust facade first, before any native callback can fire.
    set_facade(Arc::new(SoveraJniFacade(Arc::clone(&state))))
        .map_err(|error| format!("set_facade: {error}"))?;

    // 2. A11y tree/intent seams, before the Java helper injects.
    let tree_state = Arc::clone(&state);
    let intent_state = Arc::clone(&state);
    configure_a11y(
        Arc::new(move || build_tree(&tree_state).map(|tree| tree.to_tree_update())),
        Arc::new(move |intent| intent_state.enqueue(UiCommand::Intent(intent))),
    )
    .map_err(|error| format!("configure_a11y: {error}"))?;

    // 3. Live backend; capabilities start empty and come from the first root.
    let placeholder = SafBackend::new(Arc::clone(&state.saf_jni), SafCaps::none());
    match state.saf.write() {
        Ok(mut slot) => *slot = Some(placeholder.clone()),
        Err(poison) => *poison.into_inner() = Some(placeholder.clone()),
    }
    mobile::install_saf_backend(Arc::new(placeholder));

    // M4-JNI: SoveraBridge.init(Activity) — typed seam for the JNI agent.
    // Must run only after set_facade/configure_a11y/register_android_saf.
    let _installed =
        seams::install_java_bridge_attacher(Arc::new(Attacher(Arc::new(JniBridgeAttacher))));
    let _attached = seams::attach_java_bridge();

    // Startup root: `GuiApp::new()` defaults to "/", which the local backend
    // cannot list under Android scoped-storage rules (blank file list).
    // Seed the app-owned default root instead, via `set_root` so no "/"
    // entry is pushed onto the back stack. Resolution failure keeps "/"
    // as a logged last resort; listing errors then surface in the status
    // line (see `mobile::listing_for`) instead of silently emptying.
    let default_root = resolve_default_root();
    if default_root != "/" {
        // Cache it so later permissions commands never re-resolve over JNI.
        *state
            .default_root
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(default_root.clone());
        match state.controller.lock() {
            Ok(mut app) => {
                if let Err(error) = app.set_root(&default_root) {
                    eprintln!(
                        "sovera-gui-android: cannot set default root '{default_root}': {error}; keeping /"
                    );
                } else {
                    // set_root reports "Root: <path>"; the canonical idle
                    // status the a11y tree and smoke-CI expect is "Ready".
                    // Listing errors overwrite this via mobile::refresh.
                    app.set_status("Ready");
                }
            }
            Err(_) => {
                eprintln!("sovera-gui-android: GUI state lock poisoned; keeping default root /");
            }
        }
    }
    // Catalogue builder foundation for the mobile Local-tab slice:
    // merge the Java volumes snapshot into the static roots once,
    // after the bridge attach above, and cache the result. A failed
    // snapshot fetch degrades to the static catalogue (empty
    // snapshot), never to an error.
    *state
        .catalogue_roots
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = merged_android_roots();
    // Media-permission seed (persisted check): grants from a previous
    // session — or changed in system settings — are visible from the first
    // Library query without a fresh dialog. Failure keeps the empty cache.
    state.refresh_media_permissions();
    Ok((state, rx))
}

/// Lazily builds a canonical tree. Called by AccessKit on the UI thread
/// only, under the controller lock and the adapter mutex: it reads the
/// cached background listing (`mobile::entries_for`) and must never list
/// synchronously here.
fn build_tree(state: &FacadeState) -> Option<A11yTree> {
    let app = state.controller.lock().ok()?;
    let snapshot = app.a11y_snapshot();
    let entries = mobile::entries_for(&snapshot.root);
    let tree = tree_for_snapshot(&snapshot, &entries);
    // Same lock order as the command handlers (tree then rows); guards are
    // dropped at the end of each statement, so no nested locks are held.
    *state.tree.lock().ok()? = tree.clone();
    *state.rows.lock().ok()? = entries.len();
    Some(tree)
}

/// Validates a canonical intent against the cached tree and current row count.
fn action_for_intent(state: &FacadeState, intent: A11yIntent, root: &str) -> Option<GuiAction> {
    let node_id = seams::intent_node_id(intent);
    let label = state
        .tree
        .lock()
        .ok()?
        .nodes
        .iter()
        .find(|node| node.id == node_id)
        .map(|node| node.label.clone())
        .unwrap_or_default();
    let row_count = *state.rows.lock().ok()?;
    let label = if matches!(intent, A11yIntent::Activate(_)) {
        Path::new(root).join(label).to_string_lossy().into_owned()
    } else {
        label
    };
    seams::validated_a11y_action(intent, row_count, &label)
}

/// Validates a JNI wire action against the same canonical mapping.
fn action_for_wire(
    state: &FacadeState,
    wire: seams::A11yActionWire,
    root: &str,
) -> Option<GuiAction> {
    let label = state
        .tree
        .lock()
        .ok()?
        .nodes
        .iter()
        .find(|node| node.id == wire.node_id())
        .map(|node| node.label.clone())
        .unwrap_or_default();
    let row_count = *state.rows.lock().ok()?;
    let label = if matches!(
        wire,
        seams::A11yActionWire::Activate(_) | seams::A11yActionWire::Focus(_)
    ) {
        Path::new(root).join(label).to_string_lossy().into_owned()
    } else {
        label
    };
    seams::map_a11y_intent(wire, row_count, &label)
}

/// Releases persisted grants for roots a reconciliation dropped, on a
/// worker thread against the previous backend (whose allow-list
/// `unregister_root` also fails closed). Best-effort by design: a root the
/// user revoked in system settings makes the Java release refuse, and the
/// wholesale backend rebuild that follows has already removed the root
/// from every allow-list that matters. URIs are never logged (SAF-3).
fn release_dropped_roots(backend: SafBackend, dropped: Vec<String>) {
    std::thread::spawn(move || {
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            for uri in &dropped {
                if let Err(error) = runtime.block_on(backend.unregister_root(uri)) {
                    eprintln!("sovera-gui-android: releasing a dropped SAF root failed: {error}");
                }
            }
        }
    });
}

/// Drives one `SafBackend` trash operation to completion on a fresh
/// current-thread runtime, mirroring `release_dropped_roots`'s
/// block-on pattern. The staged-action APIs are synchronous by
/// contract (their `bool` means "completed"), so this blocks the
/// calling thread — callers must be worker threads, never the Slint
/// UI thread (a restore streams a whole staged payload). Any
/// failure — runtime build or backend refusal — reads as `false`;
/// the caller logs a fixed phrase, never the stage id or an error
/// string that might carry a URI (SAF-3).
fn block_on_trash_operation<Fut>(operation: Fut) -> bool
where
    Fut: std::future::Future<Output = Result<(), VfsError>>,
{
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(operation).is_ok(),
        Err(_) => false,
    }
}

/// Applies one queued command. Called only on the Slint UI thread.
pub(crate) fn apply_command(state: &FacadeState, app: &mut GuiApp, command: UiCommand) {
    match command {
        UiCommand::Open(target) => app.handle_action(GuiAction::Open(target)),
        UiCommand::Intent(intent) => {
            mobile::note_user_interaction();
            let root = app.snapshot_state().root;
            if let Some(action) = action_for_intent(state, intent, &root) {
                app.handle_action(action);
            }
        }
        UiCommand::A11yAction(wire) => {
            mobile::note_user_interaction();
            let root = app.snapshot_state().root;
            if let Some(action) = action_for_wire(state, wire, &root) {
                app.handle_action(action);
            }
        }
        UiCommand::SafRoot {
            uri,
            root_caps: added_root_caps,
            envelope: added_envelope,
            persistable,
        } => {
            // Per-root truth first: this root's read/write entry and its
            // backend envelope join the maps, then the backend envelope
            // is recomputed from every current root's envelope — never a
            // monotonic union carried across rebuilds, so a later
            // revocation can shrink it again.
            {
                let mut envelopes = state
                    .root_envelopes
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                envelopes.insert(uri.clone(), added_envelope);
            }
            {
                let mut caps_by_root = state
                    .root_caps_map
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                caps_by_root.insert(uri.clone(), added_root_caps);
            }
            let merged = {
                let envelopes = state
                    .root_envelopes
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                seams::backend_caps_for_roots(&envelopes)
            };
            let mut roots = state.roots();
            roots.insert(uri.clone());
            if merged != state.caps() || state.backend().is_none() {
                state.rebuild_saf_backend(merged, &roots);
            } else if let Some(backend) = state.backend() {
                // Idempotent; the allow-list is shared with the preview backend.
                if let Err(error) = backend.register_root(&uri) {
                    eprintln!("sovera-gui-android: register_root failed: {error}");
                }
            }
            // Keep the mirror in sync in both branches (rebuild also writes it).
            *state
                .saf_roots
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = roots;
            // A delivered root is a grant success: re-arm the auto-pick
            // guard for a possible later revocation in this session.
            state.note_saf_grant();

            if persistable {
                if let Some(backend) = state.backend() {
                    // Persisting a grant touches ContentResolver; keep it off
                    // the 16 ms UI pump so a slow provider cannot stall a frame.
                    std::thread::spawn(move || {
                        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                        {
                            if let Err(error) = runtime.block_on(backend.persist_grant(&uri)) {
                                eprintln!("sovera-gui-android: persist_grant failed: {error}");
                            }
                        }
                    });
                }
            }
            // Navigation is already queued by `on_saf_result`; do not open twice.
        }
        UiCommand::PermissionsResult {
            permissions,
            grant_results,
        } => {
            if permissions.is_empty() {
                // Cancelled dialog: the cache (and the status line) stand.
                return;
            }
            let (any_granted, selected_only) = {
                let mut cache = state
                    .media_permissions
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                cache.apply_results(&permissions, &grant_results);
                (
                    cache.any_granted(),
                    cache.visual_selected && !cache.images && !cache.video,
                )
            };
            if any_granted && selected_only {
                app.set_status("Showing selected photos and videos only");
            } else if any_granted {
                app.set_status("Media library access granted");
            } else {
                app.set_status("Media access denied: library shows SOVERA's own files only");
            }
        }
        UiCommand::ConsentResult { kind, success } => {
            // Status surface: the honest outcome line. A successful
            // trash-kind outcome also marks the mobile Recycle Bin
            // listing stale (`mobile::note_trash_consent`): RESULT_OK
            // means the consented operation has already finished,
            // and the command pump's refresh right after this drain
            // re-lists through the trash worker — never here, and
            // never synchronously on this thread.
            app.set_status(seams::consent_status(&kind, success));
            mobile::note_trash_consent(&kind, success);
        }
        UiCommand::StatusHint(text) => app.set_status(text),
        UiCommand::SafPermissions {
            retained,
            granted_flags,
        } => {
            // Recorded even when unchanged: the first reconciliation is
            // what makes "no grant" authoritative for the auto-pick gate
            // (the empty-at-startup case previously early-returned here).
            *state
                .saf_reconciled
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = true;
            // Per-root truth and the backend envelope are rebuilt from
            // the retained set and its live grant bits (WS8 MEDIUM-2):
            // a caps-only change (e.g. the write bit revoked while the
            // URI was retained) rebuilds too, while navigation below
            // keys off the root set changing. The maps are replaced
            // wholesale, so a dropped root's per-root entry disappears
            // here even when no rebuild follows; `release_dropped_roots`
            // below additionally hands its persisted budget back.
            let restored_caps = seams::restored_caps_for_roots(&retained, &granted_flags);
            let envelopes: BTreeMap<String, SafCaps> = retained
                .iter()
                .map(|uri| {
                    (
                        uri.clone(),
                        seams::restored_envelope_for_root(
                            uri,
                            granted_flags.get(uri).copied().unwrap_or(0),
                        ),
                    )
                })
                .collect();
            let new_caps = seams::backend_caps_for_roots(&envelopes);
            let previous_roots = state.roots();
            let changed = previous_roots != retained;
            *state
                .root_caps_map
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = restored_caps;
            *state
                .root_envelopes
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = envelopes;
            if retained.len() >= SAF_PERSISTED_GRANT_BUDGET {
                // Data-free (a count, never a URI): at the system budget
                // the oldest grants are pruned silently by the platform,
                // so release-on-forget/eviction is needed — follow-up
                // UI slice, documented at `SAF_PERSISTED_GRANT_BUDGET`.
                eprintln!(
                    "sovera-gui-android: persisted SAF grants at system budget \
                     ({SAF_PERSISTED_GRANT_BUDGET}); releasing a forgotten root is required"
                );
            }
            if changed || new_caps != state.caps() {
                if changed {
                    // Hand grants for roots this reconciliation dropped
                    // back to the system (WS8 MEDIUM-4) on the previous
                    // backend, best-effort and off the UI thread: a root
                    // the user already revoked in system settings makes
                    // the release refuse, which is not an error here.
                    let dropped: Vec<String> =
                        previous_roots.difference(&retained).cloned().collect();
                    if !dropped.is_empty()
                        && let Some(backend) = state.backend()
                    {
                        release_dropped_roots(backend, dropped);
                    }
                }
                state.rebuild_saf_backend(new_caps, &retained);
            }
            if !retained.is_empty() {
                state.note_saf_grant();
            }
            let root = app.snapshot_state().root;
            if root.starts_with(&VfsPath::saf("").to_string())
                && !retained.iter().any(|uri| root.ends_with(uri))
            {
                // A revoked SAF root must not fall back to "/" (unlistable
                // under scoped storage); reopen the app-owned default root.
                // The auto-pick guard still bounds any re-prompt to one
                // request per grant cycle in this session.
                app.handle_action(GuiAction::Open(state.cached_default_root()));
            } else if changed && !retained.is_empty() && root == state.cached_default_root() {
                // Restore navigation: still browsing the seeded app-owned
                // default root, so open the restored tree root. (Document
                // grants have no browsable tree root and stay unopened.)
                if let Some(uri) = retained.iter().find(|uri| seams::is_tree_uri(uri)) {
                    if let Ok(saf_root) = VfsPath::try_saf(uri) {
                        app.handle_action(GuiAction::Open(saf_root.to_string()));
                    }
                }
            }
        }
    }
}

/// Java→Rust facade. Holds no Slint handle: every method only enqueues data.
struct SoveraJniFacade(Arc<FacadeState>);

impl JniFacade for SoveraJniFacade {
    fn on_saf_result(&self, request: SafRequestKind, uris: &[String]) {
        let Some(uri) = uris.first() else {
            // Empty means the user cancelled (the Java deliver path sends
            // RESULT_CANCELED with no URIs). For the tree picker with no
            // grant held, consume the auto-pick shot and hint on the UI
            // thread; the app-folder listing stays usable.
            if matches!(request, SafRequestKind::OpenTree) && self.0.roots().is_empty() {
                self.0.note_auto_pick_requested();
                self.0
                    .enqueue(UiCommand::StatusHint(String::from(NO_FOLDER_HINT)));
            }
            return;
        };
        // `try_saf` quarantines malformed URIs; `VfsPath::saf` would not.
        // Never log the URI itself (SAF-3).
        let Ok(root) = VfsPath::try_saf(uri) else {
            eprintln!("sovera-gui-android: rejecting invalid SAF root");
            return;
        };
        self.0.enqueue(UiCommand::Open(root.to_string()));
    }

    fn on_saf_root(&self, root: SafRoot) {
        // Validation only: navigation comes from `on_saf_result`, which the
        // JNI agent delivers before this root-registration callback.
        if VfsPath::try_saf(&root.uri).is_err() {
            // Never log the URI itself (SAF-3).
            eprintln!("sovera-gui-android: rejecting invalid SAF root");
            return;
        }
        let (write, persist, list_tree) = root.capabilities();
        self.0.enqueue(UiCommand::SafRoot {
            uri: root.uri.trim_end_matches('/').to_owned(),
            root_caps: seams::saf_caps_for_root(root.granted_flags),
            envelope: SafCaps::new(write, persist, list_tree),
            persistable: root.persistable,
        });
    }

    fn on_saf_permissions_changed(&self, uris: &[String], granted_flags: &[i32]) {
        let retained = uris
            .iter()
            .map(|uri| uri.trim_end_matches('/').to_owned())
            .collect();
        // Parallel arrays (WS8 MEDIUM-2); a short flags slice leaves the
        // tail unknown (0), never a capability claim.
        let granted_flags = uris
            .iter()
            .enumerate()
            .map(|(index, uri)| {
                (
                    uri.trim_end_matches('/').to_owned(),
                    granted_flags.get(index).copied().unwrap_or(0),
                )
            })
            .collect();
        self.0.enqueue(UiCommand::SafPermissions {
            retained,
            granted_flags,
        });
    }

    fn on_saf_failure(&self, request: SafRequestKind, message: &str) {
        // Never mutate state off the UI thread: the hint is enqueued for
        // the pump, which applies it via `GuiApp::set_status`. Java failure
        // messages are fixed strings (no URIs, SAF-3). A persist-refused
        // failure is immediately followed by a successful result delivery,
        // whose `Open` then overwrites this hint in the same drain.
        eprintln!("sovera-gui-android: SAF {request:?} failed: {message}");
        if matches!(request, SafRequestKind::OpenTree) {
            self.0.note_auto_pick_requested();
            self.0
                .enqueue(UiCommand::StatusHint(String::from(NO_FOLDER_HINT)));
        }
    }

    fn on_permissions_result(&self, permissions: &[String], grant_results: &[i32]) {
        // Pure-data enqueue only (SAF-5): the cache update and the status
        // text happen in `apply_command` on the UI thread. Permission
        // *names* travel with the command (they are fixed platform
        // strings); no URI or path ever does.
        self.0.enqueue(UiCommand::PermissionsResult {
            permissions: permissions.to_vec(),
            grant_results: grant_results.to_vec(),
        });
    }

    fn on_consent_result(&self, kind: &str, success: bool) {
        // Pure-data enqueue only (SAF-5): the status text is computed on
        // the UI thread in `apply_command`. The kind token is one of the
        // fixed Java-side strings; no URI or path ever travels here.
        self.0.enqueue(UiCommand::ConsentResult {
            kind: kind.to_owned(),
            success,
        });
    }

    fn on_a11y_action(&self, action: A11yAction) {
        let wire = match action {
            A11yAction::Activate(id) => seams::A11yActionWire::Activate(id),
            A11yAction::Focus(id) => seams::A11yActionWire::Focus(id),
            A11yAction::Select(id) => seams::A11yActionWire::Select(id),
            A11yAction::Dismiss(id) => seams::A11yActionWire::Dismiss(id),
        };
        self.0.enqueue(UiCommand::A11yAction(wire));
    }

    fn on_a11y_injected(&self, injected: bool) {
        // Focus gating is a future concern; the value is deliberately not used
        // to mutate state on the JNI thread.
        let _ = injected;
    }

    fn on_bridge_attached(&self) {}

    fn on_back_pressed(&self) -> bool {
        // The synchronous exception to this facade's enqueue-only rule
        // (see `JniFacade::on_back_pressed` in the contract crate): Java
        // is blocked in `nativeOnBackPressed` on the Android UI thread
        // waiting for this answer, and the registered mobile handler runs
        // the `tab_back` chain right here, on that same UI thread. No
        // `UiCommand` is enqueued — guessing `true` before the UI thread
        // ran would trap the user at the Local landing root forever.
        self.0.on_back_pressed()
    }
}

#[cfg(test)]
mod tests {
    use super::{BackHandler, run_back_handler};
    use std::sync::Arc;

    #[test]
    fn absent_back_handler_is_unhandled() {
        // No frontend registration yet: the press must read as not
        // consumed so Java finishes the activity at the landing root.
        assert!(!run_back_handler(None));
    }

    #[test]
    fn back_handler_result_propagates() {
        let consumed: BackHandler = Arc::new(|| true);
        assert!(run_back_handler(Some(&consumed)));
        let declined: BackHandler = Arc::new(|| false);
        assert!(!run_back_handler(Some(&declined)));
    }

    #[test]
    fn panicking_back_handler_is_unhandled_not_consumed() {
        let panicking: BackHandler = Arc::new(|| panic!("handler failure"));
        assert!(
            !run_back_handler(Some(&panicking)),
            "a panic must never be reported as a consumed press"
        );
    }
}
