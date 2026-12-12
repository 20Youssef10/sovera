// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Thin mobile adapter over the *unmodified* desktop state API.
//!
//! `sovera_gui::{GuiApp, GuiSnapshot, apply_snapshot, create_ui}` keep their
//! signatures; this module adds the parallel `create_mobile_ui` /
//! `apply_mobile_snapshot` pair for the `MobileWindow` face of the same shared
//! `.slint` tree. No GUI logic is forked: every mutation still goes through
//! `GuiApp::handle_action`.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use slint::{ComponentHandle, Global as _, Model as _, ModelRc, SharedString, VecModel};
use sovera_core::{
    DEFAULT_LIBRARY_PAGE_LIMIT, Entry, EntryKind, LibraryCollection, LibraryItem, LibraryPage,
    LibraryProvider, RootAvailability, RootEntry, RootId, RootRoute, VfsError, route_for_entry,
};
use sovera_gui::{ExtView, GuiAction, GuiApp, GuiError, GuiSnapshot, theme_tokens};
use sovera_vfs::VfsBackend;

use crate::seams::{
    InstalledApp, MobileTrashItem, MobileTrashListing, SystemEntry, SystemEntryState,
};
use crate::{ExtensionRow, FileRow, MobileTrashRow, MobileWindow, RootRow, SoveraTheme};

/// SAF backend installed by the JNI bridge for `content://` roots.
///
/// Replaceable: when a grant is revoked we rebuild the backend with a smaller
/// root allow-list, so a stale `Arc` can never keep a revoked root usable.
static SAF_BACKEND: RwLock<Option<Arc<dyn VfsBackend>>> = RwLock::new(None);

/// Whether the user has acted in the app at least once this session.
///
/// Set from the Slint `request-*` callbacks (and from canonical a11y
/// intents in the bridge) — never from passive rendering or the command
/// pump's refresh — so a cold start that is merely displayed or inspected
/// does not count. The first-run SAF auto-pick gates on this: a
/// focus-stealing system picker launches only after demonstrable intent.
static USER_INTERACTED: AtomicBool = AtomicBool::new(false);

/// Records a user-visible interaction (see [`USER_INTERACTED`]).
pub(crate) fn note_user_interaction() {
    USER_INTERACTED.store(true, Ordering::SeqCst);
}

/// Whether any user-visible interaction has been recorded this session.
/// (`bridge` is android-only, so this reads dead on host builds.)
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn user_interacted() -> bool {
    USER_INTERACTED.load(Ordering::SeqCst)
}

/// Whether an explicit `"saf-pick-tree"` user gesture is awaiting launch.
///
/// The UI fires that action from its button; `dispatch` only records the
/// gesture here (this module is host-compiled and has no JNI), and the
/// Android command pump launches the picker via the bridge on its next
/// tick, clearing the flag once the attempt is handled.
static EXPLICIT_PICK_PENDING: AtomicBool = AtomicBool::new(false);

/// Records an explicit SAF tree-pick gesture for the pump to launch.
pub(crate) fn request_explicit_pick() {
    EXPLICIT_PICK_PENDING.store(true, Ordering::SeqCst);
}

/// Whether an explicit tree pick awaits launch on the pump tick.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn explicit_pick_pending() -> bool {
    EXPLICIT_PICK_PENDING.load(Ordering::SeqCst)
}

/// Clears a handled explicit tree pick (launched or terminally failed).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn clear_explicit_pick_request() {
    EXPLICIT_PICK_PENDING.store(false, Ordering::SeqCst);
}

/// Installs (or replaces) the SAF backend used for preview/listing of SAF roots.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn install_saf_backend(backend: Arc<dyn VfsBackend>) {
    // Recover a poisoned slot instead of silently keeping the previous
    // backend in place: after a revocation that would leave a stale,
    // still-privileged backend answering listings.
    match SAF_BACKEND.write() {
        Ok(mut slot) => *slot = Some(backend),
        Err(poison) => *poison.into_inner() = Some(backend),
    }
}

/// The installed bridge facade, for per-root grant actions from
/// dispatch (Android only; host builds have no facade and every
/// grant helper answers "unavailable"). Installed by `run_mobile`
/// right after `bridge::install`, following the `SAF_BACKEND`
/// precedent: the bridge stays the JNI owner, this static is only
/// the UI thread's handle for `root_caps` / `request_root_grant`.
#[cfg(target_os = "android")]
static FACADE: RwLock<Option<Arc<crate::bridge::FacadeState>>> = RwLock::new(None);

/// Installs the bridge facade handle (see [`FACADE`]).
#[cfg(target_os = "android")]
fn install_facade(facade: Arc<crate::bridge::FacadeState>) {
    match FACADE.write() {
        Ok(mut slot) => *slot = Some(facade),
        Err(poison) => *poison.into_inner() = Some(facade),
    }
}

#[cfg(target_os = "android")]
fn installed_facade() -> Option<Arc<crate::bridge::FacadeState>> {
    FACADE.read().ok().and_then(|slot| slot.as_ref().cloned())
}

/// Upper bound on entries materialised from one listing. The mobile face
/// renders through a virtualised `ListView`, but the canonical a11y tree is
/// built from the same listing, so an unbounded listing would still blow up
/// both; truncation is logged, never silent.
const MAX_MOBILE_ENTRIES: usize = 10_000;

/// Last completed listing plus single-flight bookkeeping.
///
/// Listings run on worker threads into this cache (the bounded JNI→UI
/// channel pattern the bridge already uses, with `invoke_from_event_loop`
/// as the repaint wake-up); the UI thread only ever reads it. `generation`
/// is the latest spawned job; older results are stale-dropped.
struct ListingCache {
    root: Option<String>,
    entries: Vec<Entry>,
    error: Option<String>,
    generation: u64,
    in_flight: Option<u64>,
    pending: Option<String>,
}

impl ListingCache {
    const fn new() -> Self {
        Self {
            root: None,
            entries: Vec::new(),
            error: None,
            generation: 0,
            in_flight: None,
            pending: None,
        }
    }
}

static LISTING_CACHE: Mutex<ListingCache> = Mutex::new(ListingCache::new());

fn lock_listing_cache() -> MutexGuard<'static, ListingCache> {
    LISTING_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Provider failure reduced to the two faces the mobile UI
/// distinguishes (04 §3 permission states): media permission missing
/// (error state, never an empty list) versus any other failure
/// (status naming the collection). The `PermissionDenied` inner text
/// is discarded on purpose — it may carry a provider path/URI, and
/// opaque URIs never reach status text or logs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LibraryQueryError {
    PermissionDenied,
    Failed(String),
}

impl LibraryQueryError {
    fn from_vfs(error: VfsError) -> Self {
        match error {
            VfsError::PermissionDenied(_) => Self::PermissionDenied,
            other => Self::Failed(other.to_string()),
        }
    }
}

/// Last completed library page plus single-flight bookkeeping,
/// mirroring [`ListingCache`]: queries run on worker threads, the UI
/// thread only reads. At most one query is in flight at a time and a
/// second activation queues as `pending` (latest wins), so a
/// collection is never queried twice concurrently. `stale` marks a
/// collection whose next render must re-query (set at activation,
/// cleared when its query spawns).
struct LibraryCache {
    collection: Option<LibraryCollection>,
    items: Vec<LibraryItem>,
    truncated: bool,
    error: Option<LibraryQueryError>,
    generation: u64,
    in_flight: Option<(u64, LibraryCollection)>,
    pending: Option<LibraryCollection>,
    stale: Option<LibraryCollection>,
}

impl LibraryCache {
    const fn new() -> Self {
        Self {
            collection: None,
            items: Vec::new(),
            truncated: false,
            error: None,
            generation: 0,
            in_flight: None,
            pending: None,
            stale: None,
        }
    }

    fn record_page(&mut self, collection: LibraryCollection, page: LibraryPage) {
        self.collection = Some(collection);
        self.items = page.items;
        self.truncated = page.truncated;
        self.error = None;
        if self.stale == Some(collection) {
            self.stale = None;
        }
    }

    fn record_error(&mut self, collection: LibraryCollection, error: LibraryQueryError) {
        self.collection = Some(collection);
        self.items = Vec::new();
        self.truncated = false;
        self.error = Some(error);
        if self.stale == Some(collection) {
            self.stale = None;
        }
    }
}

static LIBRARY_CACHE: Mutex<LibraryCache> = Mutex::new(LibraryCache::new());

fn lock_library_cache() -> MutexGuard<'static, LibraryCache> {
    LIBRARY_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Snapshot of what the Library drill-in renders for one collection:
/// the cached page when it is this collection's, otherwise the
/// loading view (a previous collection's items are never shown under
/// a new collection's breadcrumb).
#[derive(Debug, Clone, PartialEq, Eq)]
struct LibraryView {
    loading: bool,
    error: Option<LibraryQueryError>,
    items: Vec<LibraryItem>,
    truncated: bool,
}

fn library_view_for(cache: &LibraryCache, collection: LibraryCollection) -> LibraryView {
    let loading = cache
        .in_flight
        .map(|(_, in_flight)| in_flight == collection)
        .unwrap_or(false);
    if cache.collection == Some(collection) {
        LibraryView {
            loading,
            // A retry of this collection supersedes its previous
            // error: the view is loading, not still-denied.
            error: if loading { None } else { cache.error.clone() },
            items: cache.items.clone(),
            truncated: cache.truncated,
        }
    } else {
        LibraryView {
            loading: true,
            error: None,
            items: Vec::new(),
            truncated: false,
        }
    }
}

/// Whether `refresh` must spawn a worker query for `collection`:
/// the activation marked it stale, or the cache holds another
/// collection's page. A completed page (success or error) is covered
/// until the next activation marks it stale, so refresh ticks never
/// re-query in a loop.
fn library_needs_query(cache: &LibraryCache, collection: LibraryCollection) -> bool {
    if cache
        .in_flight
        .map(|(_, in_flight)| in_flight == collection)
        .unwrap_or(false)
    {
        return false;
    }
    cache.stale == Some(collection) || cache.collection != Some(collection)
}

/// Host-English label per collection (row captions, breadcrumb and
/// status sentences; the landing row labels ride the same host
/// projection as the desktop `RootRow` precedent).
fn library_label(collection: LibraryCollection) -> &'static str {
    match collection {
        LibraryCollection::Images => "Images",
        LibraryCollection::Audio => "Audio",
        LibraryCollection::Videos => "Videos",
        LibraryCollection::Documents => "Documents",
        LibraryCollection::Recent => "New files",
    }
}

/// Dispatch key of a landing row, and its collection. Exact matches
/// only: an unknown `mobile-library…` key is not a collection.
fn library_collection_for_key(key: &str) -> Option<LibraryCollection> {
    match key {
        "mobile-library-images" => Some(LibraryCollection::Images),
        "mobile-library-audio" => Some(LibraryCollection::Audio),
        "mobile-library-videos" => Some(LibraryCollection::Videos),
        "mobile-library-documents" => Some(LibraryCollection::Documents),
        "mobile-library-new" => Some(LibraryCollection::Recent),
        _ => None,
    }
}

#[allow(dead_code)]
fn library_key_for_collection(collection: LibraryCollection) -> &'static str {
    match collection {
        LibraryCollection::Images => "mobile-library-images",
        LibraryCollection::Audio => "mobile-library-audio",
        LibraryCollection::Videos => "mobile-library-videos",
        LibraryCollection::Documents => "mobile-library-documents",
        LibraryCollection::Recent => "mobile-library-new",
    }
}

/// Collection slug: the single vocabulary shared by the Library
/// trail sentinel (`library:<slug>`) and the bridge facade's
/// `media_permission(collection: &str)` argument. The landed
/// backend (`seams::MediaPermissions::media_permission`) accepts
/// these spellings, plural `videos` included alongside the singular
/// Java wire token.
fn library_collection_slug(collection: LibraryCollection) -> &'static str {
    match collection {
        LibraryCollection::Images => "images",
        LibraryCollection::Audio => "audio",
        LibraryCollection::Videos => "videos",
        LibraryCollection::Documents => "documents",
        LibraryCollection::Recent => "recent",
    }
}

/// Trail entry marking a Library drill-in inside the Library
/// [`TabSlot`]: a collection sentinel, never a filesystem root, so
/// `set_root` must never be called with it (guarded in `switch_tab`,
/// `tab_back`, `sync_external` and `refresh`).
fn library_trail_entry(collection: LibraryCollection) -> String {
    format!("library:{}", library_collection_slug(collection))
}

fn library_collection_for_trail(entry: &str) -> Option<LibraryCollection> {
    match entry {
        "library:images" => Some(LibraryCollection::Images),
        "library:audio" => Some(LibraryCollection::Audio),
        "library:videos" => Some(LibraryCollection::Videos),
        "library:documents" => Some(LibraryCollection::Documents),
        "library:recent" => Some(LibraryCollection::Recent),
        _ => None,
    }
}

/// Whether a permission-denied page should retry now that the
/// facade reports the grant (the dialog result landed while the
/// user stayed on the error view): the async permission result
/// refreshes through `refresh`, which re-queries instead of leaving
/// the denied state stale until the next tap.
fn library_retry_after_grant(
    cache: &LibraryCache,
    collection: LibraryCollection,
    permission: Option<bool>,
) -> bool {
    permission == Some(true)
        && cache.collection == Some(collection)
        && matches!(cache.error, Some(LibraryQueryError::PermissionDenied))
}

fn library_loading_status(collection: LibraryCollection) -> String {
    format!("Loading {}", library_label(collection))
}

fn library_permission_status(collection: LibraryCollection) -> String {
    format!("{} needs media permission", library_label(collection))
}

fn library_error_status(collection: LibraryCollection, error: &LibraryQueryError) -> String {
    match error {
        LibraryQueryError::PermissionDenied => library_permission_status(collection),
        LibraryQueryError::Failed(detail) => {
            format!("Cannot load {}: {detail}", library_label(collection))
        }
    }
}

/// Status for one Library view: permission/other errors name the
/// collection, loading is polite (03 §4.5), an empty page says so,
/// and a truncated page carries the visible truncated note (the status
/// bar shows it next to the item count) instead of looking complete.
fn library_status(collection: LibraryCollection, view: &LibraryView) -> String {
    if let Some(error) = &view.error {
        return library_error_status(collection, error);
    }
    if view.loading {
        return library_loading_status(collection);
    }
    if view.items.is_empty() {
        return format!("{} is empty", library_label(collection));
    }
    if view.truncated {
        return format!("Showing first {} items", view.items.len());
    }
    String::from("Ready")
}

/// What tapping a landing row does, decided purely from the
/// collection and the known media-permission state (`None` = unknown
/// on this build: query, and let a `PermissionDenied` page produce
/// the permission state). Unit-tested without any JNI/provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryActivation {
    Query(LibraryCollection),
    NeedsPermission(LibraryCollection),
}

fn library_activation_for(
    collection: LibraryCollection,
    permission: Option<bool>,
) -> LibraryActivation {
    match permission {
        Some(false) => LibraryActivation::NeedsPermission(collection),
        Some(true) | None => LibraryActivation::Query(collection),
    }
}

/// Records a Library drill-in on the tab trail (superseding nothing:
/// back pops one sentinel at a time, like a one-deep Local trail).
fn push_library_trail(nav: &mut MobileNav, collection: LibraryCollection) {
    let entry = library_trail_entry(collection);
    if nav.slot().trail.last() != Some(&entry) {
        nav.slot_mut().trail.push(entry);
    }
}

/// Activates one Library collection from its landing row. Pure over
/// `(app, nav, cache)` apart from the facade permission hook, so
/// dispatch tests drive it with a local cache and a stated
/// permission. Drilling in is a trail push like any other open;
/// `NeedsPermission` records the denied state in the cache (rendered
/// as an error view, never an empty folder) and fires the
/// fire-and-forget permission request through the facade. The
/// worker query itself is spawned by `refresh` after dispatch, here
/// only marked stale — dispatch never lists synchronously.
fn activate_library_collection(
    app: &mut GuiApp,
    nav: &mut MobileNav,
    collection: LibraryCollection,
    permission: Option<bool>,
    cache: &mut LibraryCache,
) {
    if nav.active != MobileTab::Library {
        app.set_status(format!(
            "{} is in the Library tab",
            library_label(collection)
        ));
        return;
    }
    match library_activation_for(collection, permission) {
        LibraryActivation::Query(_) => {
            push_library_trail(nav, collection);
            cache.stale = Some(collection);
            app.set_status(library_loading_status(collection));
        }
        LibraryActivation::NeedsPermission(_) => {
            push_library_trail(nav, collection);
            cache.record_error(collection, LibraryQueryError::PermissionDenied);
            let _ = request_media_permission();
            app.set_status(library_permission_status(collection));
        }
    }
}

/// Whether the bridge facade reports media permission for
/// `collection` (Android, once installed; `None` = unknown here —
/// host builds and a detached bridge claim nothing either way).
/// The facade accessor is `FacadeState::media_permission` (slice 3
/// backend half, beside `root_caps`/`request_root_grant`); the slug
/// vocabulary is [`library_collection_slug`].
#[cfg(target_os = "android")]
fn media_permission_for(collection: LibraryCollection) -> Option<bool> {
    installed_facade().map(|facade| facade.media_permission(library_collection_slug(collection)))
}

#[cfg(not(target_os = "android"))]
fn media_permission_for(_collection: LibraryCollection) -> Option<bool> {
    None
}

/// Launches the runtime media-permission request through the facade
/// (fire-and-forget; the result arrives async through the bridge's
/// permission-result command, a later slice re-queries then).
/// `false` when no facade is installed (host builds claim nothing).
/// The facade accessor is `FacadeState::request_media_permissions`.
#[cfg(target_os = "android")]
fn request_media_permission() -> bool {
    installed_facade()
        .map(|facade| facade.request_media_permissions())
        .unwrap_or(false)
}

#[cfg(not(target_os = "android"))]
fn request_media_permission() -> bool {
    false
}

/// Runs one provider query off the UI thread. The seam the worker
/// and the tests share: tests substitute a fake `LibraryProvider`.
fn query_with_provider(
    provider: &dyn LibraryProvider,
    collection: LibraryCollection,
) -> Result<LibraryPage, LibraryQueryError> {
    // No cancellation source is wired in this slice: the page limit
    // bounds the query, and the flag is never set.
    let cancel = AtomicBool::new(false);
    provider
        .query(collection, DEFAULT_LIBRARY_PAGE_LIMIT, &cancel)
        .map_err(LibraryQueryError::from_vfs)
}

/// Production query for one collection, through the landed
/// MediaStore provider (`crate::library::MediaLibraryProvider`,
/// slice 3 backend half: `LibraryProvider` over the Java
/// `MediaBridge.query`, `PermissionDenied` on a security refusal).
/// The provider module is host-compiled too (its host stub returns
/// an honest empty page), so this wiring is cfg-free; the worker
/// thread it runs on is spawned by `spawn_library_request`.
fn run_library_query(collection: LibraryCollection) -> Result<LibraryPage, LibraryQueryError> {
    let provider = crate::library::MediaLibraryProvider::new();
    query_with_provider(&provider, collection)
}

/// Spawns the single in-flight library worker for `collection`
/// (queueing as pending while another collection runs), mirroring
/// [`spawn_listing_request`]. The worker never touches Slint types;
/// completion repaints through `invoke_from_event_loop`.
fn spawn_library_request(
    collection: LibraryCollection,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<MobileWindow>,
    nav: &Arc<Mutex<MobileNav>>,
) {
    let generation = {
        let mut guard = lock_library_cache();
        if let Some((_, in_flight)) = guard.in_flight {
            if in_flight != collection {
                guard.pending = Some(collection);
            }
            return;
        }
        guard.generation += 1;
        guard.in_flight = Some((guard.generation, collection));
        if guard.stale == Some(collection) {
            guard.stale = None;
        }
        guard.generation
    };
    let handler_controller = Arc::clone(controller);
    let handler_weak = weak.clone();
    let handler_nav = Arc::clone(nav);
    std::thread::spawn(move || {
        let result = run_library_query(collection);
        {
            let mut guard = lock_library_cache();
            if guard.generation == generation {
                match result {
                    Ok(page) => guard.record_page(collection, page),
                    Err(error) => guard.record_error(collection, error),
                }
                guard.in_flight = None;
            }
        }
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_library_result(
                &handler_weak,
                &handler_controller,
                &handler_nav,
                generation,
                collection,
            );
        }) {
            eprintln!("sovera-gui-android: library wake-up failed: {error}");
        }
    });
}

/// Spawns a library query when `refresh` decides one is due
/// ([`library_needs_query`]); called only from `refresh`, never from
/// dispatch, so the single-flight bookkeeping stays in one place.
fn maybe_spawn_library_request(
    collection: LibraryCollection,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<MobileWindow>,
    nav: &Arc<Mutex<MobileNav>>,
) {
    let needs = {
        let guard = lock_library_cache();
        library_needs_query(&guard, collection)
            || library_retry_after_grant(&guard, collection, media_permission_for(collection))
    };
    if needs {
        spawn_library_request(collection, controller, weak, nav);
    }
}

/// UI-thread completion handler for one library generation: applies
/// the status once (permission-denied also fires the request hook),
/// repaints from the cache, then spawns any queued collection. A
/// collection the user has since left keeps its cached state for
/// the tab restore, but does not overwrite the visible status.
fn apply_library_result(
    weak: &slint::Weak<MobileWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    nav: &Arc<Mutex<MobileNav>>,
    generation: u64,
    collection: LibraryCollection,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui-android: GUI state lock poisoned; library result dropped");
        return;
    };
    let (status, permission_denied, pending) = {
        let mut guard = lock_library_cache();
        let stale = guard.generation != generation;
        let pending = guard.pending.take();
        let view = library_view_for(&guard, collection);
        let permission_denied = matches!(view.error, Some(LibraryQueryError::PermissionDenied));
        let status = if stale {
            None
        } else {
            Some(library_status(collection, &view))
        };
        (status, permission_denied, pending)
    };
    if let Some(status) = status {
        let still_drilled = {
            let nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
            nav.active == MobileTab::Library
                && nav
                    .slot()
                    .trail
                    .last()
                    .and_then(|entry| library_collection_for_trail(entry))
                    == Some(collection)
        };
        if still_drilled {
            if permission_denied {
                let _ = request_media_permission();
            }
            app.set_status(status);
        }
    }
    let _ = apply_cached_mobile(&ui, &mut app, nav);
    if let Some(next) = pending {
        spawn_library_request(next, controller, weak, nav);
    }
}

/// What tapping one library item does. Opening a `content://` item
/// URI via an Intent is a later slice: the tap shows the item's
/// name/path in the status and deliberately does not fake navigation
/// into a listing (the URI is not a browsable root here).
#[derive(Debug, Clone, PartialEq, Eq)]
enum LibraryItemOpen {
    /// Filesystem path (`DATA` column): open through the existing
    /// open path (`resolve_open_target` + `GuiAction::Open`, exactly
    /// the `request-open` callback's route).
    Filesystem(String),
    ContentUri {
        name: String,
        path: String,
    },
    Unavailable(String),
}

fn library_item_open_decision(item: &LibraryItem) -> LibraryItemOpen {
    if item.path.is_empty() {
        LibraryItemOpen::Unavailable(item.name.clone())
    } else if item.path.starts_with("content://") {
        LibraryItemOpen::ContentUri {
            name: item.name.clone(),
            path: item.path.clone(),
        }
    } else {
        LibraryItemOpen::Filesystem(item.path.clone())
    }
}

fn library_content_uri_status(name: &str, path: &str) -> String {
    format!("{name} ({path}) cannot be opened yet")
}

/// Opens the library item at `index` in `items` (the cached page for
/// `cache_collection`), guarded against stale views: the drill-in
/// collection on the trail must still be the cached one.
fn open_library_item_at(
    app: &mut GuiApp,
    nav: &mut MobileNav,
    items: &[LibraryItem],
    cache_collection: Option<LibraryCollection>,
    index: usize,
) {
    let expected = nav
        .slot()
        .trail
        .last()
        .and_then(|entry| library_collection_for_trail(entry));
    if nav.active != MobileTab::Library || expected.is_none() || expected != cache_collection {
        app.set_status("That item is not available");
        return;
    }
    let Some(item) = items.get(index) else {
        app.set_status("That item is not available");
        return;
    };
    match library_item_open_decision(item) {
        LibraryItemOpen::Filesystem(path) => {
            let target = sovera_gui::resolve_open_target(&app.snapshot_state().root, &path);
            app.handle_action(GuiAction::Open(target));
        }
        LibraryItemOpen::ContentUri { name, path } => {
            app.set_status(library_content_uri_status(&name, &path));
        }
        LibraryItemOpen::Unavailable(name) => {
            app.set_status(format!("{name}: not available"));
        }
    }
}

/// The cached page as displayed under `search` (name or path,
/// case-insensitive): display indices in the Slint list are indices
/// into this filtered order, never into the raw page.
fn library_visible_items(items: &[LibraryItem], search: &str) -> Vec<LibraryItem> {
    let needle = search.to_lowercase();
    items
        .iter()
        .filter(|item| {
            needle.is_empty()
                || item.name.to_lowercase().contains(&needle)
                || item.path.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect()
}

/// Opens a cached library item by display index (the Slint
/// `mobile-library-item:<index>` command): the index addresses the
/// search-filtered view, exactly like mark indices in a listing.
fn open_library_item_from_cache(app: &mut GuiApp, nav: &mut MobileNav, index: usize) {
    let guard = lock_library_cache();
    let visible = library_visible_items(&guard.items, app.search());
    open_library_item_at(app, nav, &visible, guard.collection, index);
}

/// Builds display rows for library items: search-filtered by name or
/// path (both are shown), marks carried by display index like
/// [`rows_for_entries`]. `FileRow` has no path field, so for library
/// rows the path subline rides the `kind` column of `MobileFileRow`
/// (name on the first line; path, modified and size below, unknown
/// size/date as `—`, never a fabricated zero). No `FileRow` struct
/// change: the desktop face shares the struct.
fn rows_for_library_items(
    items: &[LibraryItem],
    marks: &BTreeSet<usize>,
    search: &str,
) -> Vec<FileRow> {
    let visible = library_visible_items(items, search);
    visible
        .iter()
        .enumerate()
        .map(|(index, item)| FileRow {
            name: SharedString::from(item.name.as_str()),
            modified: SharedString::from(format_modified(item.modified)),
            size: SharedString::from(item.size.map_or_else(|| String::from("—"), format_size)),
            kind: SharedString::from(item.path.as_str()),
            marked: marks.contains(&index),
        })
        .collect()
}

/// Last completed mobile trash listing plus single-flight
/// bookkeeping, mirroring [`LibraryCache`]: listings and staged
/// mutations run on worker threads, the UI thread only records
/// decisions and reads. At most one listing is in flight at a time;
/// `stale` marks that the next render must re-list (set at
/// activation and on a successful MediaStore consent, cleared only
/// when a listing actually spawns — never by recording a page — so
/// a consent success landing mid-flight still re-lists afterwards).
/// `armed` is the two-step confirmation for a destructive tap (see
/// [`TrashActionDecision`]); `pending_op` is a staged mutation
/// recorded by dispatch for `refresh` to spawn off the UI thread.
struct TrashCache {
    listing: Option<MobileTrashListing>,
    generation: u64,
    in_flight: Option<u64>,
    stale: bool,
    armed: Option<TrashArm>,
    pending_op: Option<TrashMutation>,
    op_in_flight: bool,
}

impl TrashCache {
    const fn new() -> Self {
        Self {
            listing: None,
            generation: 0,
            in_flight: None,
            stale: false,
            armed: None,
            pending_op: None,
            op_in_flight: false,
        }
    }

    fn record_listing(&mut self, listing: MobileTrashListing) {
        self.listing = Some(listing);
        // A fresh listing supersedes any two-step arm: the row (or
        // header) it named may no longer exist.
        self.armed = None;
    }
}

static TRASH_CACHE: Mutex<TrashCache> = Mutex::new(TrashCache::new());

fn lock_trash_cache() -> MutexGuard<'static, TrashCache> {
    TRASH_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Which distinct state the Recycle Bin drill-in renders. The
/// backend listing has no error case (partial failure is data — see
/// `FacadeState::trash_listing`), so "error" on this face is exactly
/// [`Unavailable`](TrashViewState::Unavailable): both sources
/// unavailable, never to be confused with an empty bin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrashViewState {
    /// No listing has landed yet for this view.
    Loading,
    /// Both sources unavailable: an honest unavailable state.
    Unavailable,
    /// The SAF staging source produced no listing; media items show.
    PartialStagedUnavailable,
    /// The MediaStore source produced no listing; staged items show.
    PartialMediaUnavailable,
    /// Both sources available and empty.
    Empty,
    /// Both sources available with items to show.
    Ready,
}

/// Snapshot of what the Recycle Bin drill-in renders: the last
/// completed listing (the unavailable default until the first one
/// lands) plus whether a fetch is running.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TrashView {
    loading: bool,
    listing: MobileTrashListing,
    state: TrashViewState,
}

fn trash_view_for(cache: &TrashCache) -> TrashView {
    let loading = cache.in_flight.is_some() || cache.listing.is_none();
    let listing = cache
        .listing
        .clone()
        .unwrap_or_else(MobileTrashListing::unavailable);
    let state = trash_state_for(cache.listing.as_ref(), &listing);
    TrashView {
        loading,
        listing,
        state,
    }
}

/// The render state for one listing snapshot. `completed` is `None`
/// until the first fetch lands (the builder's unavailable default
/// must not read as "both sources unavailable" while still loading).
fn trash_state_for(
    completed: Option<&MobileTrashListing>,
    listing: &MobileTrashListing,
) -> TrashViewState {
    if completed.is_none() {
        return TrashViewState::Loading;
    }
    match (listing.staged_available, listing.media_available) {
        (false, false) => TrashViewState::Unavailable,
        (false, true) => TrashViewState::PartialStagedUnavailable,
        (true, false) => TrashViewState::PartialMediaUnavailable,
        (true, true) => {
            if listing.items.is_empty() {
                TrashViewState::Empty
            } else {
                TrashViewState::Ready
            }
        }
    }
}

/// Whether `refresh` must spawn a worker listing: the cache is
/// marked stale (activation, a completed mutation, a successful
/// consent) or no listing has ever landed. A completed listing
/// (any state) covers refresh ticks until the next stale marking,
/// so renders never re-list in a loop; one already in flight is
/// never duplicated.
fn trash_needs_query(cache: &TrashCache) -> bool {
    cache.in_flight.is_none() && (cache.stale || cache.listing.is_none())
}

/// Status for one Recycle Bin view, mirroring `library_status`:
/// loading first, then the unavailable and partial-availability
/// states (each names the unavailable source generically — never a
/// URI or path), then the available-but-empty state, then ready.
fn trash_status(view: &TrashView) -> String {
    if view.loading {
        return String::from("Loading Recycle Bin");
    }
    match view.state {
        TrashViewState::Loading => String::from("Loading Recycle Bin"),
        TrashViewState::Unavailable => String::from("Recycle Bin is not available"),
        TrashViewState::PartialStagedUnavailable => {
            String::from("Recycle Bin: staged files could not be listed")
        }
        TrashViewState::PartialMediaUnavailable => {
            String::from("Recycle Bin: media files could not be listed")
        }
        TrashViewState::Empty => String::from("Recycle Bin is empty"),
        TrashViewState::Ready => String::from("Ready"),
    }
}

/// The origin-document name segment of a staged item's `origin_uri`,
/// for display only: the last `/`-segment, percent-decoded, with any
/// `volume:` prefix and enclosing folders stripped
/// (`primary%3APictures%2Fcat.jpg` reads as `cat.jpg`). `None` when
/// the URI carries no parseable name (no `/`, a bad percent escape,
/// non-UTF-8 bytes, or an empty/control-carrying result) — the row
/// then shows the generic kind label instead of an ugly URI.
fn origin_document_name(uri: &str) -> Option<String> {
    let segment = uri.rsplit('/').next()?;
    if segment.is_empty() || segment == uri {
        return None;
    }
    let decoded = percent_decode(segment)?;
    let name = decoded
        .rsplit([':', '/'])
        .next()
        .filter(|name| !name.is_empty())?;
    if name.chars().any(|character| character.is_control()) {
        return None;
    }
    Some(name.to_owned())
}

/// Minimal percent-decoder for one URI segment (display only):
/// `%XX` hex escapes decode to bytes, everything else passes
/// through; `+` is literal (this is not form encoding).
/// `None` on a truncated/non-hex escape or non-UTF-8 output.
fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = (*bytes.get(index + 1)? as char).to_digit(16)?;
            let low = (*bytes.get(index + 2)? as char).to_digit(16)?;
            decoded.push((high * 16 + low) as u8);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// The subline shown under one trash row's name: staged items show
/// their origin document name when parseable, else the generic
/// "Staged file" kind label (their `origin_uri` is long and ugly);
/// media items show their `DATA` path, else the content URI itself.
fn trash_item_detail(item: &MobileTrashItem) -> String {
    match item {
        MobileTrashItem::Staged { origin_uri, .. } => {
            origin_document_name(origin_uri).unwrap_or_else(|| String::from("Staged file"))
        }
        MobileTrashItem::Media { uri, path, .. } => path
            .clone()
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| uri.clone()),
    }
}

/// The trash items as displayed under `search` (name or subline,
/// case-insensitive): display indices in the Slint list are indices
/// into this filtered order, exactly like library rows.
fn trash_visible_items(items: &[MobileTrashItem], search: &str) -> Vec<MobileTrashItem> {
    let needle = search.to_lowercase();
    items
        .iter()
        .filter(|item| {
            needle.is_empty()
                || item.name().to_lowercase().contains(&needle)
                || trash_item_detail(item).to_lowercase().contains(&needle)
        })
        .cloned()
        .collect()
}

/// Whether any staged items exist in `listing` (the header's
/// "Empty staged files" button shows only then).
fn trash_has_staged(listing: &MobileTrashListing) -> bool {
    listing
        .items
        .iter()
        .any(|item| matches!(item, MobileTrashItem::Staged { .. }))
}

/// Actions one trash row may offer, by item kind and per-source
/// availability (the listing's `staged_available` /
/// `media_available` flags — an item from an unavailable source
/// offers nothing, so even an inconsistent listing cannot produce
/// a live Restore/Discard/Delete for a source that failed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrashRowActions {
    restore: bool,
    discard: bool,
    delete: bool,
}

fn trash_row_actions(item: &MobileTrashItem, listing: &MobileTrashListing) -> TrashRowActions {
    match item {
        MobileTrashItem::Staged { .. } => TrashRowActions {
            restore: listing.staged_available,
            discard: listing.staged_available,
            delete: false,
        },
        MobileTrashItem::Media { .. } => TrashRowActions {
            restore: listing.media_available,
            discard: false,
            delete: listing.media_available,
        },
    }
}

/// One per-row action button (the Slint commands
/// `mobile-trash-restore:<i>` / `-discard:<i>` / `-delete:<i>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrashRowAction {
    Restore,
    Discard,
    Delete,
}

/// A staged mutation to run on a worker thread (the facade's
/// restore/discard/empty are blocking calls that must never run on
/// the UI thread — see `FacadeState::restore_staged`). `name` rides
/// along for the honest status sentence only.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TrashMutation {
    Restore { stage_id: String, name: String },
    Discard { stage_id: String, name: String },
    Empty,
}

/// Two-step confirmation identity for a destructive tap: the tap
/// that arms it and the tap that fires it name the same target by
/// stage id / media URI (never a display index, so a search change
/// cannot re-point an armed Discard at another row).
#[derive(Debug, Clone, PartialEq, Eq)]
enum TrashArm {
    DiscardStaged(String),
    DeleteMedia(String),
    EmptyStaged,
}

/// What one trash tap does, decided purely from the visible items,
/// the listing's availability, the current arm and the action.
/// Unit-tested without any JNI or facade.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TrashActionDecision {
    /// Guard failed (stale index, action unavailable for the kind
    /// or source, invalid stage id, or a media URI the consent
    /// batch validation refuses): explain, change nothing.
    Unavailable,
    /// First tap on a destructive action: arm it (the button
    /// relabels to "Tap again to confirm").
    Arm(TrashArm),
    /// Second tap on an armed Discard / Empty-staged (or any
    /// staged Restore): run the staged mutation on a worker.
    RunStaged(TrashMutation),
    /// A media Restore / armed Delete: launch the system consent
    /// dialog now. `uris` passed `seams::consent_uris_csv`
    /// validation in the decision; the facade validates again.
    LaunchConsent {
        kind: &'static str,
        uris: Vec<String>,
    },
}

fn trash_action_decision(
    visible_items: &[MobileTrashItem],
    listing: &MobileTrashListing,
    armed: Option<&TrashArm>,
    action: TrashRowAction,
    index: usize,
) -> TrashActionDecision {
    let Some(item) = visible_items.get(index) else {
        return TrashActionDecision::Unavailable;
    };
    let actions = trash_row_actions(item, listing);
    match item {
        MobileTrashItem::Staged { stage_id, name, .. } => {
            if !crate::seams::is_valid_stage_id(stage_id) {
                return TrashActionDecision::Unavailable;
            }
            match action {
                TrashRowAction::Restore if actions.restore => {
                    TrashActionDecision::RunStaged(TrashMutation::Restore {
                        stage_id: stage_id.clone(),
                        name: name.clone(),
                    })
                }
                TrashRowAction::Discard if actions.discard => {
                    let arm = TrashArm::DiscardStaged(stage_id.clone());
                    if armed == Some(&arm) {
                        TrashActionDecision::RunStaged(TrashMutation::Discard {
                            stage_id: stage_id.clone(),
                            name: name.clone(),
                        })
                    } else {
                        TrashActionDecision::Arm(arm)
                    }
                }
                _ => TrashActionDecision::Unavailable,
            }
        }
        MobileTrashItem::Media { uri, .. } => {
            let offered = match action {
                TrashRowAction::Restore => actions.restore,
                TrashRowAction::Delete => actions.delete,
                TrashRowAction::Discard => actions.discard,
            };
            if !offered {
                return TrashActionDecision::Unavailable;
            }
            let uris = vec![uri.clone()];
            if crate::seams::consent_uris_csv(&uris).is_none() {
                return TrashActionDecision::Unavailable;
            }
            match action {
                TrashRowAction::Restore => TrashActionDecision::LaunchConsent {
                    kind: crate::seams::CONSENT_RESTORE,
                    uris,
                },
                TrashRowAction::Delete => {
                    let arm = TrashArm::DeleteMedia(uri.clone());
                    if armed == Some(&arm) {
                        TrashActionDecision::LaunchConsent {
                            kind: crate::seams::CONSENT_DELETE,
                            uris,
                        }
                    } else {
                        TrashActionDecision::Arm(arm)
                    }
                }
                TrashRowAction::Discard => TrashActionDecision::Unavailable,
            }
        }
    }
}

/// What the header "Empty staged files" tap does, decided purely
/// from the listing and the current arm: only offered when staged
/// items exist from an available staged source; first tap arms,
/// second tap runs the staged empty mutation. MediaStore trash is
/// never touched by it (the system owns its expiry and consents).
fn trash_empty_staged_decision(
    listing: &MobileTrashListing,
    armed: Option<&TrashArm>,
) -> TrashActionDecision {
    if !listing.staged_available || !trash_has_staged(listing) {
        return TrashActionDecision::Unavailable;
    }
    if armed == Some(&TrashArm::EmptyStaged) {
        TrashActionDecision::RunStaged(TrashMutation::Empty)
    } else {
        TrashActionDecision::Arm(TrashArm::EmptyStaged)
    }
}

/// Status while a staged mutation runs on its worker.
fn trash_mutation_started_status(mutation: &TrashMutation) -> String {
    match mutation {
        TrashMutation::Restore { name, .. } => format!("Restoring {name}…"),
        TrashMutation::Discard { name, .. } => format!("Deleting {name}…"),
        TrashMutation::Empty => String::from("Emptying staged files…"),
    }
}

/// Status when a staged mutation completes (success or honest
/// failure — a refused restore keeps the staged entry, and the
/// re-list that follows shows it still there).
fn trash_mutation_status(mutation: &TrashMutation, success: bool) -> String {
    match (mutation, success) {
        (TrashMutation::Restore { name, .. }, true) => format!("Restored {name}"),
        (TrashMutation::Restore { name, .. }, false) => {
            format!("{name} could not be restored")
        }
        (TrashMutation::Discard { name, .. }, true) => {
            format!("Permanently deleted {name}")
        }
        (TrashMutation::Discard { name, .. }, false) => {
            format!("{name} could not be permanently deleted")
        }
        (TrashMutation::Empty, true) => String::from("Staged files emptied"),
        (TrashMutation::Empty, false) => String::from("Staged files could not be emptied"),
    }
}

/// Whether `nav` currently shows the Recycle Bin drill-in (Local
/// tab, `trash` sentinel on top of the trail).
fn in_trash_view(nav: &MobileNav) -> bool {
    nav.active == MobileTab::Local
        && matches!(
            nav.slot()
                .trail
                .last()
                .and_then(|entry| local_sentinel_for_trail(entry)),
            Some(LocalSentinel::Trash)
        )
}

/// Opens the Recycle Bin drill-in from its Local landing row:
/// pushes the `trash` sentinel (reusing the Apps/System trail
/// machinery), marks the listing stale for the worker fetch
/// `refresh` spawns after dispatch, and clears any arm. Outside
/// the Local tab (unreachable in the UI) it explains itself.
fn activate_trash(app: &mut GuiApp, nav: &mut MobileNav, cache: &mut TrashCache) {
    let in_local = nav.active == MobileTab::Local;
    activate_local_sentinel(app, nav, LocalSentinel::Trash);
    if in_local {
        cache.stale = true;
        cache.armed = None;
        app.set_status("Loading Recycle Bin");
    }
}

/// Applies one [`TrashActionDecision`] to the shared state: arms
/// a destructive tap, records a staged mutation for the worker
/// `refresh` spawns (dispatch never blocks on one), or launches a
/// media consent dialog and reports the wait honestly. Shared by
/// the row and header handlers.
fn apply_trash_decision(app: &mut GuiApp, cache: &mut TrashCache, decision: TrashActionDecision) {
    match decision {
        TrashActionDecision::Unavailable => {
            app.set_status("That item is not available");
        }
        TrashActionDecision::Arm(arm) => {
            cache.armed = Some(arm);
            app.set_status("Tap again to confirm");
        }
        TrashActionDecision::RunStaged(mutation) => {
            cache.armed = None;
            app.set_status(trash_mutation_started_status(&mutation));
            cache.pending_op = Some(mutation);
        }
        TrashActionDecision::LaunchConsent { kind, uris } => {
            cache.armed = None;
            if media_consent_launch(kind, &uris) {
                app.set_status("Waiting for confirmation…");
            } else {
                app.set_status("Cannot start the system confirmation");
            }
        }
    }
}

/// Acts on one trash row button at display `index` (the
/// search-filtered view, like library item taps). Outside the
/// Recycle Bin drill-in the tap explains itself.
fn activate_trash_row(
    app: &mut GuiApp,
    nav: &mut MobileNav,
    cache: &mut TrashCache,
    action: TrashRowAction,
    index: usize,
) {
    if !in_trash_view(nav) {
        app.set_status("That item is not available");
        return;
    }
    let listing = cache
        .listing
        .clone()
        .unwrap_or_else(MobileTrashListing::unavailable);
    let visible = trash_visible_items(&listing.items, app.search());
    let decision = trash_action_decision(&visible, &listing, cache.armed.as_ref(), action, index);
    apply_trash_decision(app, cache, decision);
}

/// Acts on the header "Empty staged files" button (visible only
/// when staged items exist — see `trash_has_staged`).
fn activate_trash_empty_staged(app: &mut GuiApp, nav: &mut MobileNav, cache: &mut TrashCache) {
    if !in_trash_view(nav) {
        app.set_status("That item is not available");
        return;
    }
    let listing = cache
        .listing
        .clone()
        .unwrap_or_else(MobileTrashListing::unavailable);
    let decision = trash_empty_staged_decision(&listing, cache.armed.as_ref());
    apply_trash_decision(app, cache, decision);
}

/// Launches one MediaStore consent dialog through the facade
/// (Android). The batch was validated by the decision before this
/// point and is validated again inside the facade; URIs never
/// enter strings or logs. `false` when no facade is installed
/// (host builds claim nothing). The outcome arrives async as
/// `UiCommand::ConsentResult` (see `note_trash_consent`).
#[cfg(target_os = "android")]
fn media_consent_launch(kind: &str, uris: &[String]) -> bool {
    let Some(facade) = installed_facade() else {
        return false;
    };
    match kind {
        crate::seams::CONSENT_DELETE => facade.delete_media(uris),
        crate::seams::CONSENT_RESTORE => facade.restore_media(uris),
        crate::seams::CONSENT_TRASH => facade.trash_media(uris),
        _ => false,
    }
}

#[cfg(not(target_os = "android"))]
fn media_consent_launch(_kind: &str, _uris: &[String]) -> bool {
    false
}

// The four consent-outcome helpers below have exactly one
// production caller chain — `note_trash_consent`, invoked from
// `bridge::apply_command`'s `ConsentResult` arm — and the bridge
// module is android-only, so on host lib builds they are dead
// outside tests (the seams.rs `cfg_attr` pattern for
// android-only items). They are wired where they can run; the
// attribute only covers the host build.

/// Whether a consent outcome kind belongs to the Recycle Bin
/// (trash/restore/delete — the three MediaStore consent kinds the
/// facade launches).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn trash_consent_is_trash_kind(kind: &str) -> bool {
    matches!(
        kind,
        crate::seams::CONSENT_TRASH | crate::seams::CONSENT_RESTORE | crate::seams::CONSENT_DELETE
    )
}

/// Whether a consent outcome must re-list the Recycle Bin: only a
/// success (`RESULT_OK` — the consented operation has completely
/// finished before delivery) for a trash kind. A refusal changes
/// nothing, so the current listing stands.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn trash_consent_relist_needed(kind: &str, success: bool) -> bool {
    success && trash_consent_is_trash_kind(kind)
}

/// Records one consent outcome against `cache`: any trash-kind
/// outcome disarms a two-step confirmation (the system dialog was
/// the second word, whichever way it went); a success also marks
/// the listing stale so the refresh the command pump runs right
/// after `apply_command` re-lists through the worker — the
/// `ConsentResult` → `refresh` → `maybe_spawn_trash_request`
/// chain. Unknown kinds change nothing.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn note_trash_consent_in(cache: &mut TrashCache, kind: &str, success: bool) {
    if !trash_consent_is_trash_kind(kind) {
        return;
    }
    cache.armed = None;
    if trash_consent_relist_needed(kind, success) {
        cache.stale = true;
    }
}

/// The bridge-facing half of [`note_trash_consent_in`]: called
/// from `bridge::apply_command`'s `ConsentResult` arm (the pump
/// then refreshes, which is where the re-list spawns — never on
/// the JNI thread, never synchronously).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn note_trash_consent(kind: &str, success: bool) {
    let mut guard = lock_trash_cache();
    note_trash_consent_in(&mut guard, kind, success);
}

/// Runs one trash listing fetch. The seam the worker and the
/// tests share: tests substitute a fake listing.
fn run_trash_listing_with<F: FnOnce() -> MobileTrashListing>(fetch: F) -> MobileTrashListing {
    fetch()
}

/// Production listing fetch through the landed facade
/// (`FacadeState::trash_listing`: staged JSON merged with
/// MediaStore trashed rows, per-source availability honest).
/// Host builds have no facade and answer the honest unavailable
/// listing. Blocking JNI/provider work: the worker thread spawned
/// by `spawn_trash_request` is the caller.
#[cfg(target_os = "android")]
fn run_trash_listing() -> MobileTrashListing {
    installed_facade()
        .map(|facade| facade.trash_listing())
        .unwrap_or_else(MobileTrashListing::unavailable)
}

#[cfg(not(target_os = "android"))]
fn run_trash_listing() -> MobileTrashListing {
    MobileTrashListing::unavailable()
}

/// Spawns the single in-flight trash listing worker (a second
/// need while one runs is already covered by the `stale` flag,
/// which the completion handler re-checks). The worker never
/// touches Slint types; completion repaints through
/// `invoke_from_event_loop`.
fn spawn_trash_request(
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<MobileWindow>,
    nav: &Arc<Mutex<MobileNav>>,
) {
    let generation = {
        let mut guard = lock_trash_cache();
        if guard.in_flight.is_some() {
            return;
        }
        guard.generation += 1;
        guard.in_flight = Some(guard.generation);
        guard.stale = false;
        guard.generation
    };
    let handler_controller = Arc::clone(controller);
    let handler_weak = weak.clone();
    let handler_nav = Arc::clone(nav);
    std::thread::spawn(move || {
        let listing = run_trash_listing_with(run_trash_listing);
        {
            let mut guard = lock_trash_cache();
            if guard.generation == generation {
                guard.record_listing(listing);
                guard.in_flight = None;
            }
        }
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_trash_result(&handler_weak, &handler_controller, &handler_nav, generation);
        }) {
            eprintln!("sovera-gui-android: trash wake-up failed: {error}");
        }
    });
}

/// Spawns a trash listing when `refresh` decides one is due
/// ([`trash_needs_query`]); called only from `refresh`.
fn maybe_spawn_trash_request(
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<MobileWindow>,
    nav: &Arc<Mutex<MobileNav>>,
) {
    let needs = {
        let guard = lock_trash_cache();
        trash_needs_query(&guard)
    };
    if needs {
        spawn_trash_request(controller, weak, nav);
    }
}

/// UI-thread completion handler for one trash generation: applies
/// the status once (only while the user is still in the drill-in),
/// repaints from the cache, then spawns a follow-up listing if a
/// stale marking landed mid-flight (e.g. a consent success).
fn apply_trash_result(
    weak: &slint::Weak<MobileWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    nav: &Arc<Mutex<MobileNav>>,
    generation: u64,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui-android: GUI state lock poisoned; trash result dropped");
        return;
    };
    let status = {
        let guard = lock_trash_cache();
        if guard.generation != generation {
            None
        } else {
            Some(trash_status(&trash_view_for(&guard)))
        }
    };
    if let Some(status) = status {
        let still_drilled = {
            let nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
            in_trash_view(&nav)
        };
        if still_drilled {
            app.set_status(status);
        }
    }
    let _ = apply_cached_mobile(&ui, &mut app, nav);
    maybe_spawn_trash_request(controller, weak, nav);
}

/// Staged-mutation operator seam, mirroring the library provider
/// seam: the worker and the tests share `run_trash_mutation_with`;
/// tests substitute a fake operator (no JNI in tests).
trait TrashOperator {
    fn restore_staged(&self, stage_id: &str) -> bool;
    fn discard_staged(&self, stage_id: &str) -> bool;
    fn empty_staged(&self) -> bool;
}

fn run_trash_mutation_with(operator: &dyn TrashOperator, mutation: &TrashMutation) -> bool {
    match mutation {
        TrashMutation::Restore { stage_id, .. } => operator.restore_staged(stage_id),
        TrashMutation::Discard { stage_id, .. } => operator.discard_staged(stage_id),
        TrashMutation::Empty => operator.empty_staged(),
    }
}

/// Production operator through the landed facade (Android): the
/// blocking staged restore/discard/empty calls. Host builds have
/// no facade and honestly report failure.
struct FacadeTrashOperator;

#[cfg(target_os = "android")]
impl TrashOperator for FacadeTrashOperator {
    fn restore_staged(&self, stage_id: &str) -> bool {
        installed_facade()
            .map(|facade| facade.restore_staged(stage_id))
            .unwrap_or(false)
    }

    fn discard_staged(&self, stage_id: &str) -> bool {
        installed_facade()
            .map(|facade| facade.discard_staged(stage_id))
            .unwrap_or(false)
    }

    fn empty_staged(&self) -> bool {
        installed_facade()
            .map(|facade| facade.empty_staged())
            .unwrap_or(false)
    }
}

#[cfg(not(target_os = "android"))]
impl TrashOperator for FacadeTrashOperator {
    fn restore_staged(&self, _stage_id: &str) -> bool {
        false
    }

    fn discard_staged(&self, _stage_id: &str) -> bool {
        false
    }

    fn empty_staged(&self) -> bool {
        false
    }
}

fn run_trash_mutation(mutation: &TrashMutation) -> bool {
    run_trash_mutation_with(&FacadeTrashOperator, mutation)
}

/// Spawns the worker for one recorded staged mutation (single
/// flight: a mutation already running keeps `pending_op` queued
/// for the completion refresh). The worker records the outcome
/// bookkeeping (stale for the re-list, disarm) before waking the
/// UI thread, which applies the status and refreshes.
fn spawn_trash_mutation(
    mutation: TrashMutation,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<MobileWindow>,
    nav: &Arc<Mutex<MobileNav>>,
) {
    {
        let mut guard = lock_trash_cache();
        if guard.op_in_flight {
            guard.pending_op = Some(mutation);
            return;
        }
        guard.op_in_flight = true;
    }
    let handler_controller = Arc::clone(controller);
    let handler_weak = weak.clone();
    let handler_nav = Arc::clone(nav);
    std::thread::spawn(move || {
        let success = run_trash_mutation(&mutation);
        {
            let mut guard = lock_trash_cache();
            guard.op_in_flight = false;
            guard.armed = None;
            guard.stale = true;
        }
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_trash_mutation_result(
                &handler_weak,
                &handler_controller,
                &handler_nav,
                &mutation,
                success,
            );
        }) {
            eprintln!("sovera-gui-android: trash mutation wake-up failed: {error}");
        }
    });
}

/// UI-thread completion handler for one staged mutation: the
/// honest outcome status (only while still in the drill-in), then
/// a refresh — which repaints the stale listing and spawns the
/// re-list (or a queued mutation) through `refresh`'s trash arm.
fn apply_trash_mutation_result(
    weak: &slint::Weak<MobileWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    nav: &Arc<Mutex<MobileNav>>,
    mutation: &TrashMutation,
    success: bool,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui-android: GUI state lock poisoned; trash result dropped");
        return;
    };
    let still_drilled = {
        let nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
        in_trash_view(&nav)
    };
    if still_drilled {
        app.set_status(trash_mutation_status(mutation, success));
    }
    let _ = refresh(&ui, &mut app, controller, nav);
}

/// Builds display rows for the visible trash items: the subline
/// rides the same two-line shape as library rows (origin/path
/// detail, then deleted date and size; unknown values as `—`,
/// never a fabricated zero). Per-row buttons gate on
/// `trash_row_actions` for the item's kind and source
/// availability; the armed destructive button relabels (Slint
/// side) from `discard_armed` / `delete_armed`. `selected` is the
/// clamped preserved selection (display index).
fn rows_for_trash_items(
    items: &[MobileTrashItem],
    listing: &MobileTrashListing,
    armed: Option<&TrashArm>,
    selected: usize,
) -> Vec<MobileTrashRow> {
    let selected = if items.is_empty() {
        0
    } else {
        selected.min(items.len() - 1)
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let actions = trash_row_actions(item, listing);
            let (timestamp, size, is_armed) = match item {
                MobileTrashItem::Staged {
                    stage_id,
                    deleted_at,
                    size,
                    ..
                } => (
                    *deleted_at,
                    size.map_or_else(|| String::from("—"), format_size),
                    armed == Some(&TrashArm::DiscardStaged(stage_id.clone())),
                ),
                MobileTrashItem::Media {
                    uri,
                    modified,
                    size,
                    ..
                } => (
                    *modified,
                    format_size(*size),
                    armed == Some(&TrashArm::DeleteMedia(uri.clone())),
                ),
            };
            let staged = matches!(item, MobileTrashItem::Staged { .. });
            MobileTrashRow {
                name: SharedString::from(item.name()),
                detail: SharedString::from(trash_item_detail(item).as_str()),
                deleted: SharedString::from(format_modified(timestamp).as_str()),
                size: SharedString::from(size.as_str()),
                staged,
                can_restore: actions.restore,
                can_discard: actions.discard,
                can_delete: actions.delete,
                discard_armed: staged && is_armed,
                delete_armed: !staged && is_armed,
                selected: index == selected,
            }
        })
        .collect()
}

/// The three top-level phone destinations (Explorer mobile slice;
/// 01 FR-MOB-01, 03 §2.3). Distinct from the browser-tab strip: these
/// switch *surfaces*, each with its own minimal trail (below), never
/// `GuiApp` directory tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MobileTab {
    Local,
    Library,
    Network,
}

impl MobileTab {
    /// Slint `mobile-tab` index (0 Local, 1 Library, 2 Network).
    fn index(self) -> i32 {
        match self {
            Self::Local => 0,
            Self::Library => 1,
            Self::Network => 2,
        }
    }

    /// Host-English landing name for breadcrumb/status text (the
    /// localised tab captions live in Slint `@tr` strings; status
    /// sentences ride the existing host-literal channel, 03 §8.4).
    fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Library => "Library",
            Self::Network => "Network",
        }
    }
}

/// Per-tab minimal navigation memory (01 FR-NAV-04, reduced to the
/// slice's contract): the trail of listing paths opened in the tab
/// (newest last; empty means the tab shows its entry-list landing)
/// plus the last row selection. The shared `GuiApp` back stack is
/// deliberately not reused across tabs — `set_root` on restore keeps
/// each tab's trail the single source of truth here.
#[derive(Debug, Default)]
struct TabSlot {
    trail: Vec<String>,
    selected: usize,
}

/// Mobile navigation state: active destination plus one [`TabSlot`]
/// per destination. Owned behind `Arc<Mutex<_>>` by the callbacks and
/// the command pump (lock order is always `GuiApp` then this state).
#[derive(Debug)]
pub(crate) struct MobileNav {
    active: MobileTab,
    local: TabSlot,
    library: TabSlot,
    network: TabSlot,
    /// App-owned default root captured at startup (the bridge-seeded
    /// root). The "App storage" row opens it (`OwnAppDirect` has no
    /// catalogue path), and popping a one-deep trail returns here.
    anchor: String,
    /// Last root observed by `sync_external`; distinguishes an
    /// external navigation (SAF result, preview tap) from our own
    /// tab restore, which must not push a duplicate trail entry.
    last_root: Option<String>,
}

impl MobileNav {
    fn new(anchor: String) -> Self {
        // The anchor starts observed: the first refresh reconciles
        // the seeded root through `sync_external`, and it must read
        // as "already here" (Local landing at launch), not as an
        // external open to push onto the trail.
        let last_root = (!anchor.is_empty()).then(|| anchor.clone());
        Self {
            active: MobileTab::Local,
            local: TabSlot::default(),
            library: TabSlot::default(),
            network: TabSlot::default(),
            anchor,
            last_root,
        }
    }

    fn slot(&self) -> &TabSlot {
        match self.active {
            MobileTab::Local => &self.local,
            MobileTab::Library => &self.library,
            MobileTab::Network => &self.network,
        }
    }

    fn slot_mut(&mut self) -> &mut TabSlot {
        match self.active {
            MobileTab::Local => &mut self.local,
            MobileTab::Library => &mut self.library,
            MobileTab::Network => &mut self.network,
        }
    }

    /// Whether the active tab shows its entry-list landing rather
    /// than a directory listing.
    fn at_landing(&self) -> bool {
        self.slot().trail.is_empty()
    }

    /// Reconciles the active trail with a root some other path opened
    /// (bridge SAF `Open`, preview tap). Our own restores already end
    /// on the trail top and are recognised by that equality; anything
    /// else that changed the root since the last observation is a
    /// genuine new visit and is pushed once.
    fn sync_external(&mut self, root: &str) {
        if self.active == MobileTab::Library {
            // The Library trail holds collection sentinels only
            // (`library:<slug>`): GuiApp root churn behind the
            // drill-in (the anchor, a tapped item's Open) must never
            // push a filesystem path onto it. Library activation,
            // back and tab switches own that trail exclusively.
            self.last_root = Some(root.to_owned());
            return;
        }
        if self.active == MobileTab::Local
            && matches!(
                self.slot()
                    .trail
                    .last()
                    .and_then(|entry| local_sentinel_for_trail(entry)),
                Some(LocalSentinel::Trash)
            )
        {
            // The Recycle Bin drill-in owns its trail the same way:
            // root churn behind it (the anchor, a consent refresh)
            // must never push a filesystem path over the sentinel
            // and lose the trash view.
            self.last_root = Some(root.to_owned());
            return;
        }
        if self.slot().trail.last().map(String::as_str) == Some(root) {
            self.last_root = Some(root.to_owned());
            return;
        }
        if self.last_root.as_deref() != Some(root) {
            self.slot_mut().trail.push(root.to_owned());
        }
        self.last_root = Some(root.to_owned());
    }
}

/// The storage-roots catalogue as the mobile face consumes it: the
/// bridge-merged `discover_roots()` entries (via
/// `FacadeState::catalogue_roots()`, this slice's first consumer)
/// plus the synthesised Downloads availability. Installed once at
/// startup; refreshes only read it.
#[derive(Debug, Clone, Default)]
struct MobileCatalogue {
    roots: Vec<RootEntry>,
    /// `<primary volume>/Download` when the seed-time existence probe
    /// found it, else `None` (the row then explains itself). The
    /// catalogue has no Android Downloads id (the desktop `Downloads`
    /// entry is excluded on Android), so this row is synthesised
    /// here from the primary volume path.
    downloads: Option<String>,
    /// Installed-apps snapshot for the Apps drill-in, fetched lazily
    /// through the bridge facade (`FacadeState::installed_apps`) at
    /// startup seeding. Empty on host builds (no JNI) and when the
    /// payload could not be read: the Apps list then renders its
    /// honest empty state instead of fabricated rows.
    apps: Vec<InstalledApp>,
    /// Curated System catalogue snapshot for the System drill-in,
    /// fetched the same way (`FacadeState::system_entries`).
    system: Vec<SystemEntry>,
}

static CATALOGUE: Mutex<MobileCatalogue> = Mutex::new(MobileCatalogue {
    roots: Vec::new(),
    downloads: None,
    apps: Vec::new(),
    system: Vec::new(),
});

/// Installs the startup catalogue, probing Downloads existence once
/// (metadata only; the probe runs before the event loop, never on a
/// refresh tick — 01 FR-NFR-01). Availability is a launch-time
/// snapshot for this slice; a listing that later fails still surfaces
/// through the existing listing-error path.
fn install_catalogue(
    roots: Vec<RootEntry>,
    apps: Vec<InstalledApp>,
    system: Vec<SystemEntry>,
) -> MobileCatalogue {
    let catalogue = MobileCatalogue {
        downloads: probe_downloads(&roots),
        roots,
        apps,
        system,
    };
    match CATALOGUE.lock() {
        Ok(mut slot) => *slot = catalogue.clone(),
        Err(poison) => *poison.into_inner() = catalogue.clone(),
    }
    catalogue
}

fn current_catalogue() -> MobileCatalogue {
    CATALOGUE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

/// The canonical `state.db` path beside the config document, mirroring
/// the desktop face's `state_db_path` in `sovera_gui::lib`: saved
/// network locations live in the core store, and the mobile face must
/// read the same store shape the desktop face writes.
fn mobile_state_db_path() -> std::path::PathBuf {
    let config_dir = sovera_core::config::default_path()
        .parent()
        .map(|parent| parent.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from(".sovera"));
    config_dir.join("state.db")
}

/// Merges the core store's saved network locations into the startup
/// catalogue (mobile slice 8 frontend half): the bridge catalogue is
/// `discover_roots()` merged with the volumes snapshot only, and
/// saved locations live in the store, so the mobile seeding applies
/// core's `merge_network_locations` here — the same merge the
/// desktop face performs in `seed_roots_with_store`. Best-effort:
/// a store that cannot be opened (or read) leaves the plain
/// catalogue standing and logs data-free (never a URI or path).
fn seed_network_locations(roots: Vec<RootEntry>) -> Vec<RootEntry> {
    let locations = sovera_core::Store::open(&mobile_state_db_path())
        .and_then(|store| store.list_network_locations());
    match locations {
        Ok(locations) => sovera_core::merge_network_locations(roots, &locations),
        Err(_) => {
            eprintln!("sovera-gui-android: saved network locations unavailable; continuing");
            roots
        }
    }
}

/// The path the synthesised Downloads row derives from: the primary
/// volume's path when the catalogue carries one (the volumes merge
/// fills it), else the first Ready volume's path.
fn primary_path_of(roots: &[RootEntry]) -> Option<String> {
    roots
        .iter()
        .find(|entry| entry.id == RootId::AndroidPrimary)
        .and_then(|entry| entry.path.clone())
        .or_else(|| {
            roots
                .iter()
                .find(|entry| {
                    matches!(entry.id, RootId::Volume { .. })
                        && entry.availability == RootAvailability::Ready
                })
                .and_then(|entry| entry.path.clone())
        })
}

/// Seed-time existence probe for `<primary>/Download`. `Session` has
/// no metadata operation, and this runs before the event loop, so a
/// plain `is_dir` metadata check is the honest probe: existence
/// only, never a readability claim (scoped storage decides that at
/// listing time).
fn probe_downloads(roots: &[RootEntry]) -> Option<String> {
    let primary = primary_path_of(roots)?;
    let candidate = format!("{}/Download", primary.trim_end_matches('/'));
    std::path::Path::new(&candidate)
        .is_dir()
        .then_some(candidate)
}

/// Decorative glyph per root kind for mobile entry rows. Mirrors the
/// desktop table in `sovera_gui` so the same place looks the same on
/// both faces (03 §4.1); the label always carries the meaning.
fn glyph_for_root(id: &RootId) -> &'static str {
    match id {
        RootId::Home => "⌂",
        RootId::Desktop => "▣",
        RootId::Documents => "▤",
        RootId::Downloads => "↓",
        RootId::Pictures => "◧",
        RootId::Music => "♪",
        RootId::Videos => "▶",
        RootId::Trash => "♺",
        RootId::Network | RootId::NetworkLocation { .. } => "◎",
        RootId::Volume { .. } => "▦",
        RootId::AndroidPrimary => "▦",
        RootId::AndroidAppStorage => "▥",
        RootId::AndroidData => "⊞",
        RootId::AndroidObb => "▩",
    }
}

/// Availability subline for one catalogue entry. Capacity text wins
/// when the platform reported real totals (v1: never — unknown stays
/// unknown, never a fabricated zero).
fn availability_detail(entry: &RootEntry) -> String {
    match entry.availability {
        RootAvailability::Ready => String::new(),
        RootAvailability::ReadOnly => String::from("Read-only"),
        RootAvailability::NeedsGrant => String::from("Grant needed"),
        RootAvailability::Revoked => String::from("Grant revoked"),
        RootAvailability::Missing => String::from("Not found"),
        RootAvailability::Unmounted => String::from("Not mounted"),
        RootAvailability::UnsupportedProtocol => String::from("Unsupported protocol"),
    }
}

/// Projects one catalogue entry onto its mobile entry row. The
/// capacity bar appears only with real totals (both known, non-zero
/// total — the desktop `root_row` rule); `detail_override` forces
/// the honest placeholder subline for this slice's catalogue-only
/// rows (trash, network).
fn catalogue_row(entry: &RootEntry, detail_override: Option<&str>) -> RootRow {
    let (has_capacity, used_fraction, capacity_detail) =
        match (entry.capacity_bytes, entry.free_bytes) {
            (Some(total), Some(free)) if total > 0 => {
                let free = free.min(total);
                (
                    true,
                    1.0 - (free as f32 / total as f32),
                    format!("{} free of {}", format_size(free), format_size(total)),
                )
            }
            _ => (false, 0.0, String::new()),
        };
    let detail_text = match detail_override {
        Some(detail) => detail.to_owned(),
        None if has_capacity => capacity_detail,
        None => availability_detail(entry),
    };
    RootRow {
        id_key: SharedString::from(sovera_gui::root_id_key(&entry.id).as_str()),
        label: SharedString::from(entry.label.as_str()),
        glyph: SharedString::from(glyph_for_root(&entry.id)),
        path_text: SharedString::from(entry.path.as_deref().unwrap_or("")),
        detail_text: SharedString::from(detail_text.as_str()),
        has_capacity,
        used_fraction,
        selected: false,
    }
}

/// One synthesised row (no catalogue entry backs it this slice).
fn synthesised_row(key: &str, label: &str, glyph: &str, detail: &str) -> RootRow {
    RootRow {
        id_key: SharedString::from(key),
        label: SharedString::from(label),
        glyph: SharedString::from(glyph),
        path_text: SharedString::from(""),
        detail_text: SharedString::from(detail),
        has_capacity: false,
        used_fraction: 0.0,
        selected: false,
    }
}

/// The hypothesised Downloads row: its own dispatch key, real path
/// when the probe found the folder, otherwise the reason it cannot
/// open yet. Never a fabricated path.
fn downloads_row(catalogue: &MobileCatalogue) -> RootRow {
    let (path_text, detail_text) = match (&catalogue.downloads, primary_path_of(&catalogue.roots)) {
        (Some(path), _) => (path.as_str(), ""),
        (None, Some(_)) => ("", "Not found"),
        (None, None) => ("", "Grant needed"),
    };
    RootRow {
        id_key: SharedString::from("mobile-downloads"),
        label: SharedString::from("Downloads"),
        glyph: SharedString::from("↓"),
        path_text: SharedString::from(path_text),
        detail_text: SharedString::from(detail_text),
        has_capacity: false,
        used_fraction: 0.0,
        selected: false,
    }
}

/// Local-tab landing rows in the brief's order: main storage, then
/// secondary volumes, app storage, Downloads, `Android/data`,
/// `Android/obb`, System and Apps (slice 7 — no `RootId` exists for
/// either, so each drills into its own sentinel-trail list instead
/// of a catalogue listing), and finally the Recycle Bin row (the
/// catalogue `trash` key intercepts to the `trash` sentinel
/// drill-in, slice 8 frontend half — `route_for_entry` stays
/// `Denied` for it because the bin is a view, not a directory).
fn local_entry_rows(catalogue: &MobileCatalogue) -> Vec<RootRow> {
    let find = |id: &RootId| catalogue.roots.iter().find(|entry| &entry.id == id);
    let mut rows = Vec::new();
    if let Some(entry) = find(&RootId::AndroidPrimary) {
        rows.push(catalogue_row(entry, None));
    }
    for entry in catalogue
        .roots
        .iter()
        .filter(|entry| matches!(entry.id, RootId::Volume { .. }))
    {
        rows.push(catalogue_row(entry, None));
    }
    if let Some(entry) = find(&RootId::AndroidAppStorage) {
        rows.push(catalogue_row(entry, None));
    }
    rows.push(downloads_row(catalogue));
    if let Some(entry) = find(&RootId::AndroidData) {
        rows.push(catalogue_row(entry, None));
    }
    if let Some(entry) = find(&RootId::AndroidObb) {
        rows.push(catalogue_row(entry, None));
    }
    rows.push(synthesised_row(
        "mobile-system",
        "System",
        "⚙",
        "System folders — read-only where the OS requires",
    ));
    rows.push(synthesised_row(
        "mobile-apps",
        "Apps",
        "⊞",
        "Installed applications",
    ));
    match find(&RootId::Trash) {
        Some(entry) => rows.push(catalogue_row(entry, Some("Deleted items"))),
        None => rows.push(synthesised_row(
            "trash",
            "Recycle Bin",
            "♺",
            "Deleted items",
        )),
    }
    rows
}

/// Library-tab landing rows (01 FR-LIB-01, 03 §6 sublines):
/// tapping one activates a real MediaStore-backed collection query
/// (slice 3; the provider is `crate::library::MediaLibraryProvider`
/// — see `run_library_query`). No counts are shown: none are known
/// until a query lands, and an unknown count is never rendered as
/// zero (03 §4.3).
fn library_entry_rows() -> Vec<RootRow> {
    [
        (
            "mobile-library-images",
            "Images",
            "◧",
            "Photos and pictures",
        ),
        ("mobile-library-audio", "Audio", "♪", "Music and audio"),
        ("mobile-library-videos", "Videos", "▶", "Films and video"),
        (
            "mobile-library-documents",
            "Documents",
            "▤",
            "Documents and files",
        ),
        ("mobile-library-new", "New files", "◷", "Recently changed"),
    ]
    .into_iter()
    .map(|(key, label, glyph, detail)| synthesised_row(key, label, glyph, detail))
    .collect()
}

/// One saved network location as a Network-tab row: the stored label
/// with the URI as its subline (mirroring the desktop `root_row`
/// projection — the URI is what identifies the place) and the shared
/// network glyph. Both `path_text` and `detail_text` carry the URI:
/// the mobile row renders the detail first, so the URI is the visible
/// subline for every scheme, `Ready` and unsupported alike.
fn network_location_row(entry: &RootEntry) -> RootRow {
    let uri = match &entry.id {
        RootId::NetworkLocation { uri } => uri.clone(),
        _ => entry.path.clone().unwrap_or_default(),
    };
    RootRow {
        id_key: SharedString::from(sovera_gui::root_id_key(&entry.id).as_str()),
        label: SharedString::from(entry.label.as_str()),
        glyph: SharedString::from(glyph_for_root(&entry.id)),
        path_text: SharedString::from(uri.as_str()),
        detail_text: SharedString::from(uri.as_str()),
        has_capacity: false,
        used_fraction: 0.0,
        selected: false,
    }
}

/// Network-tab landing rows (01 FR-NET-01/02): the catalogue Network
/// singleton first (status-only here — the row itself is the landing
/// header of this tab), then one row per saved network location in
/// catalogue order. No LAN discovery and no protocol client (01
/// FR-NET-04): a `file://` location opens its resolved local path,
/// every other scheme explains itself on activation. Add/remove
/// management stays desktop-only in this slice.
fn network_entry_rows(catalogue: &MobileCatalogue) -> Vec<RootRow> {
    let mut rows = match catalogue
        .roots
        .iter()
        .find(|entry| entry.id == RootId::Network)
    {
        Some(entry) => vec![catalogue_row(entry, Some("Not available yet"))],
        None => vec![synthesised_row(
            "network",
            "Network",
            "◎",
            "Not available yet",
        )],
    };
    for entry in &catalogue.roots {
        if matches!(entry.id, RootId::NetworkLocation { .. }) {
            rows.push(network_location_row(entry));
        }
    }
    rows
}

/// Entry rows for one tab's landing, search-filtered by label (the
/// mobile search field filters the current list, landings included —
/// 03 §2.3) with the preserved selection marked.
fn entry_rows(
    tab: MobileTab,
    catalogue: &MobileCatalogue,
    selected: usize,
    query: &str,
) -> Vec<RootRow> {
    let mut rows = match tab {
        MobileTab::Local => local_entry_rows(catalogue),
        MobileTab::Library => library_entry_rows(),
        MobileTab::Network => network_entry_rows(catalogue),
    };
    if !query.is_empty() {
        let needle = query.to_lowercase();
        rows.retain(|row| row.label.to_string().to_lowercase().contains(&needle));
    }
    for (index, row) in rows.iter_mut().enumerate() {
        row.selected = index == selected;
    }
    rows
}

/// Trail sentinels for the Local tab's three drill-in lists (Apps
/// and System, slice 7; the Recycle Bin, slice 8 frontend half).
/// Like the Library collection sentinels they are never filesystem
/// roots: `set_root` must never be called with one, and
/// back/tab-switch handling restores the list view instead.
/// Popping a sentinel lands on the Local entry list, exactly like
/// popping a one-deep directory trail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalSentinel {
    Apps,
    System,
    Trash,
}

impl LocalSentinel {
    fn trail_entry(self) -> &'static str {
        match self {
            Self::Apps => "apps",
            Self::System => "system",
            Self::Trash => "trash",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Apps => "Apps",
            Self::System => "System",
            Self::Trash => "Recycle Bin",
        }
    }
}

fn local_sentinel_for_trail(entry: &str) -> Option<LocalSentinel> {
    match entry {
        "apps" => Some(LocalSentinel::Apps),
        "system" => Some(LocalSentinel::System),
        "trash" => Some(LocalSentinel::Trash),
        _ => None,
    }
}

fn push_local_sentinel(nav: &mut MobileNav, sentinel: LocalSentinel) {
    let entry = sentinel.trail_entry().to_owned();
    if nav.slot().trail.last() != Some(&entry) {
        nav.slot_mut().trail.push(entry);
    }
}

/// Opens one Local sentinel list from its landing row. Outside the
/// Local tab (unreachable in the UI) it explains itself instead of
/// pushing a sentinel onto another tab's trail.
fn activate_local_sentinel(app: &mut GuiApp, nav: &mut MobileNav, sentinel: LocalSentinel) {
    if nav.active != MobileTab::Local {
        app.set_status(format!("{} is in the Local tab", sentinel.label()));
        return;
    }
    push_local_sentinel(nav, sentinel);
    app.set_status(sentinel.label());
}

/// The installed apps as the Apps list shows them under `search`
/// (label or package, case-insensitive — the existing mobile search
/// behaviour, applied to both visible fields).
fn app_visible_apps(apps: &[InstalledApp], search: &str) -> Vec<InstalledApp> {
    let needle = search.to_lowercase();
    apps.iter()
        .filter(|app| {
            needle.is_empty()
                || app.label.to_lowercase().contains(&needle)
                || app.package.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect()
}

/// Apps drill-in rows: label with the package as its subline. The
/// dispatch key carries the package (`mobile-app:<package>`) so a
/// search-filtered row still names exactly one app.
fn app_entry_rows(apps: &[InstalledApp], search: &str, selected: usize) -> Vec<RootRow> {
    app_visible_apps(apps, search)
        .iter()
        .enumerate()
        .map(|(index, app)| RootRow {
            id_key: SharedString::from(format!("mobile-app:{}", app.package).as_str()),
            label: SharedString::from(app.label.as_str()),
            glyph: SharedString::from("⊞"),
            path_text: SharedString::from(app.data_rel.as_str()),
            detail_text: SharedString::from(app.package.as_str()),
            has_capacity: false,
            used_fraction: 0.0,
            selected: index == selected,
        })
        .collect()
}

/// The seed path one app tap would grant or open: the primary volume
/// path joined with the app's relative `Android/data/<package>`
/// path (the bridge payload stays relative; the volume path is
/// prepended here, never fabricated).
fn app_seed_path(primary: &str, app: &InstalledApp) -> String {
    format!(
        "{}/{}",
        primary.trim_end_matches('/'),
        app.data_rel.trim_start_matches('/')
    )
}

/// What tapping one app row does, decided purely from the app, the
/// known primary volume path and whether a read grant for the
/// `android-data` catalogue root is already held. Unit-tested
/// without any JNI or facade.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AppActivation {
    /// A read grant is already held: open the seeded path through
    /// the ordinary open flow (its listing error, if any, is honest).
    OpenPath(String),
    /// No read grant: launch the seeded SAF tree picker for the
    /// app's folder (the existing grant flow).
    RequestGrant { label: String, seed: String },
    /// No primary volume path is known, so no honest seed exists.
    NoPrimaryPath { label: String },
}

fn app_activation_for(app: &InstalledApp, primary: Option<&str>, has_read: bool) -> AppActivation {
    let Some(primary) = primary else {
        return AppActivation::NoPrimaryPath {
            label: app.label.clone(),
        };
    };
    let seed = app_seed_path(primary, app);
    if has_read {
        AppActivation::OpenPath(seed)
    } else {
        AppActivation::RequestGrant {
            label: app.label.clone(),
            seed,
        }
    }
}

/// Launches the seeded tree-grant picker for one app folder via the
/// facade (Android). Returns whether the picker launched; the seed
/// is a filesystem path handed to Java, which builds the tree URI —
/// opaque URIs never enter this crate's strings or logs (SAF-3).
#[cfg(target_os = "android")]
fn request_app_grant(seed: &str) -> bool {
    installed_facade()
        .map(|facade| facade.request_root_grant(seed))
        .unwrap_or(false)
}

#[cfg(not(target_os = "android"))]
fn request_app_grant(_seed: &str) -> bool {
    false
}

/// Whether a read grant covering `Android/data` is already held for
/// `entry`: the `android-data` catalogue classification first (any
/// held root URI under an `Android/data` segment classifies there),
/// then the per-package key as stored. Absence is "no claim".
#[cfg(target_os = "android")]
fn app_read_granted(entry: &InstalledApp) -> bool {
    let Some(facade) = installed_facade() else {
        return false;
    };
    facade
        .root_caps("android-data")
        .map(|caps| caps.read)
        .unwrap_or(false)
        || facade
            .root_caps(&entry.package)
            .map(|caps| caps.read)
            .unwrap_or(false)
}

#[cfg(not(target_os = "android"))]
fn app_read_granted(_entry: &InstalledApp) -> bool {
    false
}

/// Applies one [`AppActivation`] decision. `has_read` is injected so
/// dispatch tests drive the granted path without a facade; the
/// production caller passes [`app_read_granted`]'s answer.
fn activate_installed_app(
    app: &mut GuiApp,
    nav: &mut MobileNav,
    catalogue: &MobileCatalogue,
    entry: &InstalledApp,
    has_read: bool,
) {
    if nav.active != MobileTab::Local {
        app.set_status(format!("{} is in the Local tab", entry.label));
        return;
    }
    let primary = primary_path_of(&catalogue.roots);
    match app_activation_for(entry, primary.as_deref(), has_read) {
        AppActivation::OpenPath(path) => open_path(app, nav, path),
        AppActivation::RequestGrant { label, seed } => {
            if request_app_grant(&seed) {
                app.set_status(format!("{label}: choose the folder to grant access"));
            } else {
                app.set_status(format!("{label} needs access granted"));
            }
        }
        AppActivation::NoPrimaryPath { label } => {
            app.set_status(format!("{label}: app storage is not available yet"));
        }
    }
}

/// Activates the app with `package` (the `mobile-app:` dispatch key
/// payload); an unknown package explains itself.
fn activate_app_by_package(
    app: &mut GuiApp,
    nav: &mut MobileNav,
    catalogue: &MobileCatalogue,
    package: &str,
) {
    match catalogue
        .apps
        .iter()
        .find(|candidate| candidate.package == package)
    {
        Some(entry) => {
            let entry = entry.clone();
            let has_read = app_read_granted(&entry);
            activate_installed_app(app, nav, catalogue, &entry, has_read);
        }
        None => app.set_status("That item is not available"),
    }
}

/// Availability subline state for one System row.
fn system_state_label(state: SystemEntryState) -> &'static str {
    match state {
        SystemEntryState::Ready => "Ready",
        SystemEntryState::Denied => "Access denied",
        SystemEntryState::Missing => "Not found",
    }
}

/// The System entries as the System list shows them under `search`
/// (label or path, case-insensitive).
fn system_visible_entries(entries: &[SystemEntry], search: &str) -> Vec<SystemEntry> {
    let needle = search.to_lowercase();
    entries
        .iter()
        .filter(|entry| {
            needle.is_empty()
                || entry.label.to_lowercase().contains(&needle)
                || entry.path.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect()
}

/// System drill-in rows: label with `path · state` as the subline
/// (the one subline field carries both facts the brief requires).
/// The dispatch key carries the display index into the
/// search-filtered view, exactly like library item taps.
fn system_entry_rows(entries: &[SystemEntry], search: &str, selected: usize) -> Vec<RootRow> {
    system_visible_entries(entries, search)
        .iter()
        .enumerate()
        .map(|(index, entry)| RootRow {
            id_key: SharedString::from(format!("mobile-system-entry:{index}").as_str()),
            label: SharedString::from(entry.label.as_str()),
            glyph: SharedString::from("⚙"),
            path_text: SharedString::from(entry.path.as_str()),
            detail_text: SharedString::from(
                format!("{} · {}", entry.path, system_state_label(entry.state)).as_str(),
            ),
            has_capacity: false,
            used_fraction: 0.0,
            selected: index == selected,
        })
        .collect()
}

/// What tapping one System row does, decided purely from its probed
/// state. Unit-tested without any JNI or facade.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SystemActivation {
    /// Readable at probe time: attempt the ordinary open-by-path
    /// listing (a later refusal surfaces as its honest error).
    OpenPath(String),
    Denied {
        label: String,
    },
    Missing {
        label: String,
    },
}

fn system_activation_for(entry: &SystemEntry) -> SystemActivation {
    match entry.state {
        SystemEntryState::Ready => SystemActivation::OpenPath(entry.path.clone()),
        SystemEntryState::Denied => SystemActivation::Denied {
            label: entry.label.clone(),
        },
        SystemEntryState::Missing => SystemActivation::Missing {
            label: entry.label.clone(),
        },
    }
}

/// Opens the System entry at display `index` (the search-filtered
/// view, like [`open_library_item_at`]). Denied and missing entries
/// explain themselves in the status line and never navigate.
fn activate_system_entry_at(
    app: &mut GuiApp,
    nav: &mut MobileNav,
    catalogue: &MobileCatalogue,
    index: usize,
) {
    let visible = system_visible_entries(&catalogue.system, app.search());
    let Some(entry) = visible.get(index) else {
        app.set_status("That item is not available");
        return;
    };
    if nav.active != MobileTab::Local {
        app.set_status(format!("{} is in the Local tab", entry.label));
        return;
    }
    match system_activation_for(entry) {
        SystemActivation::OpenPath(path) => open_path(app, nav, path),
        SystemActivation::Denied { label } => {
            app.set_status(format!("{label}: access denied"));
        }
        SystemActivation::Missing { label } => {
            app.set_status(format!("{label}: not found"));
        }
    }
}

/// Cached entries for `root` (empty on a miss or a recorded error). The
/// a11y tree builder calls this on the UI thread, under the controller
/// lock: it must never list synchronously.
pub(crate) fn cached_entries_for(root: &str) -> Vec<Entry> {
    let guard = lock_listing_cache();
    if guard.root.as_deref() == Some(root) && guard.error.is_none() {
        guard.entries.clone()
    } else {
        Vec::new()
    }
}

/// Spawns the single in-flight listing worker for `root`, or queues it as
/// pending when one is already running (latest root wins).
fn spawn_listing_request(
    root: String,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<MobileWindow>,
    nav: &Arc<Mutex<MobileNav>>,
) {
    let generation = {
        let mut guard = lock_listing_cache();
        if guard.in_flight.is_some() {
            guard.pending = Some(root);
            return;
        }
        guard.generation += 1;
        guard.in_flight = Some(guard.generation);
        guard.generation
    };
    let handler_controller = Arc::clone(controller);
    let handler_weak = weak.clone();
    let handler_nav = Arc::clone(nav);
    std::thread::spawn(move || {
        let result = listing_for(&root);
        {
            let mut guard = lock_listing_cache();
            if guard.generation == generation {
                match result {
                    Ok(entries) => {
                        guard.root = Some(root.clone());
                        guard.entries = entries;
                        guard.error = None;
                    }
                    Err(error) => {
                        guard.root = Some(root.clone());
                        guard.entries = Vec::new();
                        guard.error = Some(error);
                    }
                }
                guard.in_flight = None;
            }
        }
        // The cache already holds the result, so a dropped wake-up is
        // harmless: the next `refresh` applies it. The wake-up repaints
        // promptly and spawns any pending follow-up.
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_listing_result(&handler_weak, &handler_controller, &handler_nav, generation);
        }) {
            eprintln!("sovera-gui-android: listing wake-up failed: {error}");
        }
    });
}

/// UI-thread completion handler for one listing generation.
fn apply_listing_result(
    weak: &slint::Weak<MobileWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    nav: &Arc<Mutex<MobileNav>>,
    generation: u64,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui-android: GUI state lock poisoned; listing result dropped");
        return;
    };
    let (root, error, pending) = {
        let mut guard = lock_listing_cache();
        let stale = guard.generation != generation;
        let pending = guard.pending.take();
        let error = if stale { None } else { guard.error.clone() };
        (guard.root.clone(), error, pending)
    };
    if let Some(error) = &error
        && root.as_deref() == Some(app.snapshot_state().root.as_str())
        && !nav
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .at_landing()
    {
        let status = listing_status(&app.snapshot_state().root, error);
        eprintln!("sovera-gui-android: {status}");
        app.set_status(status);
    }
    let _ = apply_cached_mobile(&ui, &mut app, nav);
    if let Some(next) = pending {
        spawn_listing_request(next, controller, weak, nav);
    }
}

/// Creates the ADR-0016 mobile face. Desktop `create_ui()` is untouched.
pub fn create_mobile_ui() -> Result<MobileWindow, slint::PlatformError> {
    MobileWindow::new()
}

/// Mirrors a snapshot into `MobileWindow`.
///
/// This mirrors `sovera_gui::apply_snapshot` field for field, then rebinds the
/// same theme globals. It does not replace that function or change its type.
pub fn apply_mobile_snapshot(ui: &MobileWindow, snap: &GuiSnapshot) -> Result<(), GuiError> {
    ui.set_theme(SharedString::from(snap.theme.as_str()));
    ui.set_pro(snap.pro);
    ui.set_rtl(snap.rtl);
    ui.set_root_path(SharedString::from(snap.root.as_str()));
    ui.set_selected(as_i32(snap.selected));
    ui.set_status(SharedString::from(snap.status.as_str()));
    ui.set_breadcrumb_text(SharedString::from(snap.root.as_str()));
    // ADR-0017 D5 mirror only: MobileWindow carries the same `extensions`
    // model property as the desktop face (no panel is drawn on mobile at
    // M5), so the shared snapshot field stays current on Android too.
    ui.set_extensions(extensions_model(&snap.extensions));

    let fallback = sovera_gui::theme_tokens("sovera.light")
        .expect("the bundled light theme must always be available");
    let tokens = theme_tokens(&snap.theme).unwrap_or(fallback);
    let globals = SoveraTheme::get(ui);
    globals.set_theme_id(SharedString::from(snap.theme.as_str()));
    globals.set_bg_primary(parse_colour(&tokens.bg_primary));
    globals.set_fg_primary(parse_colour(&tokens.fg_primary));
    globals.set_accent(parse_colour(&tokens.accent_primary));
    Ok(())
}

/// Builds state, mirrors the first snapshot and runs the Slint event loop.
pub fn run_mobile() -> Result<(), GuiError> {
    let ui = create_mobile_ui()?;
    // Localisation parity with the desktop face: select the bundled
    // catalogue for the resolved locale now that the first component
    // exists (Slint requires this ordering in bundled mode). Failure is
    // logged, never fatal: English msgids remain in effect. Without this
    // the five shipped catalogues were dead code on Android.
    if let Err(error) = sovera_gui::apply_locale(&sovera_gui::resolve_locale()) {
        eprintln!("sovera-gui-android: locale selection failed ({error}); continuing in English");
    }
    let controller = Arc::new(Mutex::new(GuiApp::new()?));

    // M4-JNI: AccessKit root view hook + SAF host bridge are wired here, before
    // the Java helper is attached, by the canonical bridge installation.
    // The receiver stays on this UI thread; JNI callbacks only enqueue commands.
    #[cfg(target_os = "android")]
    let (bridge, commands) = crate::bridge::install(Arc::clone(&controller))
        .map_err(|message| GuiError::Io(std::io::Error::other(message)))?;
    // Explorer mobile slice: this face is the first consumer of the
    // bridge-cached catalogue (`discover_roots()` merged with the Java
    // volumes snapshot). Seed both the shared mirror (so `OpenRoot`
    // resolution works against real entries) and the mobile catalogue
    // the Local landing renders from. Host builds fall back to the
    // plain discovered catalogue (the Android catalogue shape only
    // exists on Android targets).
    #[cfg(target_os = "android")]
    let catalogue_roots = bridge.catalogue_roots();
    #[cfg(not(target_os = "android"))]
    let catalogue_roots = sovera_core::discover_roots();
    // Saved network locations live in the core store, not in the
    // bridge catalogue (which merges volumes only): merge them in
    // here so the Network tab and the shared roots mirror list them
    // (slice 8). Best-effort — see `seed_network_locations`.
    let catalogue_roots = seed_network_locations(catalogue_roots);
    // Installed-apps / System snapshots (slice 9 backend half):
    // fetched lazily through the facade's session caches on Android
    // (first call probes Java once); host builds have no facade and
    // seed honest empty lists.
    #[cfg(target_os = "android")]
    let (installed_apps, system_entries) = (bridge.installed_apps(), bridge.system_entries());
    #[cfg(not(target_os = "android"))]
    let (installed_apps, system_entries) = (Vec::new(), Vec::new());
    let catalogue = install_catalogue(catalogue_roots, installed_apps, system_entries);
    #[cfg(target_os = "android")]
    install_facade(Arc::clone(&bridge));
    let anchor = {
        let mut guard = controller
            .lock()
            .map_err(|_| GuiError::Io(std::io::Error::other("GUI state lock poisoned")))?;
        guard.set_roots(catalogue.roots.clone());
        // Captured after the bridge seeded the app-owned default root:
        // the OwnAppDirect ("App storage") target and landing anchor.
        guard.snapshot_state().root
    };
    let nav = Arc::new(Mutex::new(MobileNav::new(anchor)));
    // System-back registration (293a2a2 backend half): the Java
    // OnBackPressedDispatcher asks synchronously whether Rust
    // consumed the press, so the handler runs `system_back`
    // inline on the Android UI thread under the usual
    // GuiApp → MobileNav lock order (never the enqueue-only
    // UiCommand channel, which would have to guess the answer
    // before the UI thread ran) and refreshes only on a consumed
    // press. Both locks drop when the inner block ends, before
    // `refresh` re-locks them itself. Registered here, after the
    // nav exists and before `start_command_pump` moves `bridge`.
    #[cfg(target_os = "android")]
    {
        let back_controller = Arc::clone(&controller);
        let back_nav = Arc::clone(&nav);
        let back_ui = ui.as_weak();
        bridge.set_back_handler(Arc::new(move || {
            note_user_interaction();
            let consumed = {
                let mut app = back_controller
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let mut nav = back_nav.lock().unwrap_or_else(|poison| poison.into_inner());
                system_back(&mut app, &mut nav)
            };
            if consumed {
                if let Some(ui) = back_ui.upgrade() {
                    let mut app = back_controller
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    let _ = refresh(&ui, &mut app, &back_controller, &back_nav);
                }
            }
            consumed
        }));
    }
    #[cfg(target_os = "android")]
    let _command_pump = start_command_pump(
        &ui,
        Arc::clone(&controller),
        Arc::clone(&nav),
        bridge,
        commands,
    );

    {
        let mut guard = controller
            .lock()
            .map_err(|_| GuiError::Io(std::io::Error::other("GUI state lock poisoned")))?;
        refresh(&ui, &mut guard, &controller, &nav)?;
    }
    wire_callbacks(&ui, Arc::clone(&controller), nav);

    ui.run()?;
    Ok(())
}

/// Drains UI commands on the Slint event-loop thread.
///
/// The timer callback is created and consumed on this thread, so it may hold
/// the non-Send window weak handle. The `Receiver` is not shared with JNI code.
#[cfg(target_os = "android")]
fn start_command_pump(
    ui: &MobileWindow,
    controller: Arc<Mutex<GuiApp>>,
    nav: Arc<Mutex<MobileNav>>,
    bridge: Arc<crate::bridge::FacadeState>,
    commands: std::sync::mpsc::Receiver<crate::bridge::UiCommand>,
) -> slint::Timer {
    use slint::{Timer, TimerMode};
    use std::time::Duration;

    let weak = ui.as_weak();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let mut changed = false;
        while let Ok(command) = commands.try_recv() {
            let Ok(mut app) = controller.lock() else {
                break;
            };
            crate::bridge::apply_command(&bridge, &mut app, command);
            changed = true;
        }
        if changed {
            if let Ok(mut app) = controller.lock() {
                // Bridge intents never queue ext commands today, but drain
                // here too so a future intent-mapped ext action cannot
                // strand work in the queue (logged/no-op: no manager).
                drain_ext_commands(&mut app);
                let _ = refresh(&ui, &mut app, &controller, &nav);
            }
        }
        // Explicit "saf-pick-tree" gestures bypass the auto-pick guard
        // (still consuming its one shot there); the flag clears only once
        // the bridge reports the attempt handled, so an unregistered
        // launcher retries next tick instead of dropping the gesture.
        if explicit_pick_pending() && bridge.request_tree_explicit() {
            clear_explicit_pick_request();
        }
        // First-run SAF auto-pick: evaluated on the same 16 ms UI tick,
        // after this tick's commands (including any grant reconciliation)
        // have been applied. Cheap atomic/mutex gates when it must not fire.
        bridge.maybe_auto_pick();
    });
    // The caller keeps this Timer alive until the event loop returns.
    timer
}

/// Prefix of every status produced by [`listing_status`]; `refresh` uses it
/// to recognise (and clear) a stale listing error. Only `listing_status`
/// produces this prefix: `handle_action` statuses start with the verb
/// (`"Open: …"`, `"Search: …"`, `"Cannot open …"`), never with it.
const LISTING_ERROR_PREFIX: &str = "Cannot list ";

/// Refreshes the window: applies the cached listing (if any) and queues a
/// background listing when the cache does not cover the current root (or
/// last failed for it). No listing ever runs synchronously here, on any
/// thread the callbacks or the command pump run on.
pub(crate) fn refresh(
    ui: &MobileWindow,
    app: &mut GuiApp,
    controller: &Arc<Mutex<GuiApp>>,
    nav: &Arc<Mutex<MobileNav>>,
) -> Result<(), GuiError> {
    apply_cached_mobile(ui, app, nav)?;
    // At a tab landing there is no directory to list: the entry rows
    // are the catalogue projection above, never a background listing.
    if nav
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .at_landing()
    {
        return Ok(());
    }
    // Recycle Bin drill-in: the trail top is the `trash` sentinel,
    // not a root to list — run a recorded staged mutation first
    // (single flight; a queued one retries at its completion
    // refresh), else spawn the worker listing
    // (`maybe_spawn_trash_request`), never a directory listing.
    {
        let in_trash = {
            let locked = nav.lock().unwrap_or_else(|poison| poison.into_inner());
            in_trash_view(&locked)
        };
        if in_trash {
            let pending_op = {
                let mut guard = lock_trash_cache();
                if guard.op_in_flight {
                    // A staged mutation is running: its completion
                    // refresh drives whatever follows.
                    return Ok(());
                }
                guard.pending_op.take()
            };
            if let Some(operation) = pending_op {
                spawn_trash_mutation(operation, controller, &ui.as_weak(), nav);
            } else {
                maybe_spawn_trash_request(controller, &ui.as_weak(), nav);
            }
            return Ok(());
        }
    }
    // Apps/System drill-ins: the trail top is a Local sentinel, not
    // a root to list — its rows are the seeded catalogue snapshot,
    // rendered in `apply_cached_mobile`; spawning a listing for the
    // root behind the sentinel would repaint the wrong view.
    {
        let nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
        if nav.active == MobileTab::Local
            && nav
                .slot()
                .trail
                .last()
                .and_then(|entry| local_sentinel_for_trail(entry))
                .is_some()
        {
            return Ok(());
        }
    }
    // Library drill-in: the trail top is a collection sentinel, not
    // a root to list — spawn its worker query instead (single-flight
    // in `maybe_spawn_library_request`), never a directory listing.
    let library_collection = {
        let nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
        if nav.active == MobileTab::Library {
            nav.slot()
                .trail
                .last()
                .and_then(|entry| library_collection_for_trail(entry))
        } else {
            None
        }
    };
    if let Some(collection) = library_collection {
        maybe_spawn_library_request(collection, controller, &ui.as_weak(), nav);
        return Ok(());
    }
    let root = app.snapshot_state().root;
    let needs = {
        let guard = lock_listing_cache();
        guard.root.as_deref() != Some(root.as_str()) || guard.error.is_some()
    };
    if needs {
        spawn_listing_request(root, controller, &ui.as_weak(), nav);
    }
    Ok(())
}

/// Applies the cached listing to the window. Performs no I/O and spawns no
/// work. A listing error is written into the status by
/// `apply_listing_result` (once, when the failure lands); a recovered
/// listing clears the stale error here so it cannot stick forever.
fn apply_cached_mobile(
    ui: &MobileWindow,
    app: &mut GuiApp,
    nav: &Arc<Mutex<MobileNav>>,
) -> Result<(), GuiError> {
    let root = app.snapshot_state().root;
    // Reconcile the active trail with any root another path opened
    // (bridge SAF result, preview tap) before choosing the view.
    {
        let mut nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
        nav.sync_external(&root);
    }
    let (tab, landing, saved_selected) = {
        let nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
        (nav.active, nav.at_landing(), nav.slot().selected)
    };
    // Library drill-in (slice 3 UI half): the active trail top is a
    // collection sentinel, rendered from `LIBRARY_CACHE` below and
    // never from the listing cache. A non-sentinel Library trail top
    // (defensive; activation owns the trail) falls back to the
    // landing instead of listing a sentinel as a path.
    let library_collection = if tab == MobileTab::Library && !landing {
        let nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
        nav.slot()
            .trail
            .last()
            .and_then(|entry| library_collection_for_trail(entry))
    } else {
        None
    };
    let landing =
        landing || (tab == MobileTab::Library && !landing && library_collection.is_none());
    // Apps/System drill-in (slice 7): the Local trail top is a
    // sentinel, rendered through the same entry-list branch as the
    // landing (the rows are catalogue data, not a directory
    // listing) with the sentinel's own name as the breadcrumb.
    let local_sentinel = if tab == MobileTab::Local && !landing {
        let nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
        nav.slot()
            .trail
            .last()
            .and_then(|entry| local_sentinel_for_trail(entry))
    } else {
        None
    };
    if let Some(sentinel) = local_sentinel {
        if sentinel == LocalSentinel::Trash {
            // Recycle Bin drill-in (slice 8 frontend half): rendered
            // from `TRASH_CACHE`, never from the listing cache or
            // the catalogue snapshot. Loading, unavailable, partial
            // availability and empty stay distinct (see
            // `trash_state_for`); the file-row model stays empty.
            let (view, armed) = {
                let guard = lock_trash_cache();
                (trash_view_for(&guard), guard.armed.clone())
            };
            let visible = trash_visible_items(&view.listing.items, app.search());
            let rows =
                rows_for_trash_items(&visible, &view.listing, armed.as_ref(), saved_selected);
            app.clamp_selected(rows.len());
            let snap = app.snapshot_state();
            apply_mobile_snapshot(ui, &snap)?;
            ui.set_mobile_tab(tab.index());
            ui.set_entries_visible(false);
            ui.set_library_mode(false);
            ui.set_library_loading(false);
            ui.set_library_error(false);
            ui.set_trash_mode(true);
            ui.set_trash_loading(view.loading);
            ui.set_trash_unavailable(matches!(view.state, TrashViewState::Unavailable));
            ui.set_trash_partial(matches!(
                view.state,
                TrashViewState::PartialStagedUnavailable | TrashViewState::PartialMediaUnavailable
            ));
            ui.set_trash_has_staged(trash_has_staged(&view.listing));
            ui.set_trash_empty_armed(armed == Some(TrashArm::EmptyStaged));
            ui.set_entries(ModelRc::new(VecModel::from(Vec::<RootRow>::new())));
            ui.set_rows(ModelRc::new(VecModel::from(Vec::<FileRow>::new())));
            let count = rows.len();
            ui.set_trash_rows(ModelRc::new(VecModel::from(rows)));
            ui.set_breadcrumb_text(SharedString::from(sentinel.label()));
            ui.set_item_count(SharedString::from(format!("{count} items")));
            return Ok(());
        }
        let snap = app.snapshot_state();
        apply_mobile_snapshot(ui, &snap)?;
        ui.set_mobile_tab(tab.index());
        ui.set_entries_visible(true);
        ui.set_library_mode(false);
        ui.set_library_loading(false);
        ui.set_library_error(false);
        ui.set_trash_mode(false);
        ui.set_rows(ModelRc::new(VecModel::from(Vec::<FileRow>::new())));
        let catalogue = current_catalogue();
        let entries = match sentinel {
            LocalSentinel::Apps => app_entry_rows(&catalogue.apps, app.search(), saved_selected),
            LocalSentinel::System => {
                system_entry_rows(&catalogue.system, app.search(), saved_selected)
            }
            // Unreachable: the Trash arm returned above after
            // rendering from `TRASH_CACHE` into the trash-rows
            // model. Trash items are never `RootRow` entries, so
            // the only honest entries-model value here is empty.
            LocalSentinel::Trash => Vec::new(),
        };
        let count = entries.len();
        ui.set_entries(ModelRc::new(VecModel::from(entries)));
        ui.set_breadcrumb_text(SharedString::from(sentinel.label()));
        ui.set_item_count(SharedString::from(format!("{count} items")));
        return Ok(());
    }
    if let Some(collection) = library_collection {
        let view = {
            let guard = lock_library_cache();
            library_view_for(&guard, collection)
        };
        let marks = app.marks().clone();
        let rows = rows_for_library_items(&view.items, &marks, app.search());
        app.clamp_selected(rows.len());
        let snap = app.snapshot_state();
        apply_mobile_snapshot(ui, &snap)?;
        ui.set_mobile_tab(tab.index());
        ui.set_entries_visible(false);
        ui.set_library_mode(true);
        ui.set_library_loading(view.loading);
        ui.set_library_error(view.error.is_some());
        ui.set_trash_mode(false);
        ui.set_entries(ModelRc::new(VecModel::from(Vec::<RootRow>::new())));
        let count = rows.len();
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_tabs(ModelRc::new(VecModel::from(
            app.tabs()
                .iter()
                .map(|tab| SharedString::from(tab.as_str()))
                .collect::<Vec<_>>(),
        )));
        ui.set_breadcrumb_text(SharedString::from(library_label(collection)));
        ui.set_item_count(SharedString::from(format!("{count} items")));
        return Ok(());
    }
    let (hit, entries, has_error) = {
        let guard = lock_listing_cache();
        let hit = guard.root.as_deref() == Some(root.as_str());
        (
            hit,
            if hit {
                guard.entries.clone()
            } else {
                Vec::new()
            },
            hit && guard.error.is_some(),
        )
    };
    let visible: Vec<Entry> = if has_error { Vec::new() } else { entries };
    let rows = rows_for_entries(&visible, app.marks(), app.search());
    app.clamp_selected(rows.len());
    if hit
        && !has_error
        && !landing
        && app
            .snapshot_state()
            .status
            .starts_with(LISTING_ERROR_PREFIX)
    {
        app.set_status("Ready");
    }
    let snap = app.snapshot_state();
    apply_mobile_snapshot(ui, &snap)?;

    ui.set_mobile_tab(tab.index());
    ui.set_entries_visible(landing);
    ui.set_library_mode(false);
    ui.set_library_loading(false);
    ui.set_library_error(false);
    ui.set_trash_mode(false);
    if landing {
        // Entry-list landing: catalogue rows for the active tab,
        // search-filtered, with the tab's preserved selection. The
        // file-row model stays empty (the Slint face instantiates
        // only the entries branch), and the breadcrumb names the
        // destination instead of the stale listing root behind it.
        let catalogue = current_catalogue();
        let entries = entry_rows(tab, &catalogue, saved_selected, app.search());
        let count = entries.len();
        ui.set_entries(ModelRc::new(VecModel::from(entries)));
        ui.set_rows(ModelRc::new(VecModel::from(Vec::<FileRow>::new())));
        ui.set_breadcrumb_text(SharedString::from(tab.label()));
        ui.set_item_count(SharedString::from(format!("{count} items")));
        return Ok(());
    }

    let count = rows.len();
    ui.set_rows(ModelRc::new(VecModel::from(rows)));
    // Mirror the real tab strip from the state machine, not a synthetic
    // single-entry model that left the strip permanently hidden.
    ui.set_tabs(ModelRc::new(VecModel::from(
        app.tabs()
            .iter()
            .map(|tab| SharedString::from(tab.as_str()))
            .collect::<Vec<_>>(),
    )));
    ui.set_item_count(SharedString::from(format!("{count} items")));
    Ok(())
}

fn wire_callbacks(ui: &MobileWindow, controller: Arc<Mutex<GuiApp>>, nav: Arc<Mutex<MobileNav>>) {
    let weak = ui.as_weak();

    ui.on_request_action({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let nav = Arc::clone(&nav);
        move |command| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui-android: GUI state lock poisoned; callback dropped");
                return;
            };
            let catalogue = current_catalogue();
            {
                let mut nav = nav.lock().unwrap_or_else(|poison| poison.into_inner());
                dispatch(&mut app, &mut nav, &catalogue, &command);
            }
            drain_ext_commands(&mut app);
            let _ = refresh(&ui, &mut app, &controller, &nav);
        }
    });

    ui.on_request_open({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let nav = Arc::clone(&nav);
        move |path| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            note_user_interaction();
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui-android: GUI state lock poisoned; callback dropped");
                return;
            };
            // Bare names (preview tap) join the current root; absolute
            // paths and SAF URLs pass through unchanged.
            let target = sovera_gui::resolve_open_target(&app.snapshot_state().root, path.as_ref());
            app.handle_action(GuiAction::Open(target));
            let _ = refresh(&ui, &mut app, &controller, &nav);
        }
    });

    ui.on_request_select({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let nav = Arc::clone(&nav);
        move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            note_user_interaction();
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui-android: GUI state lock poisoned; callback dropped");
                return;
            };
            // The face knows the displayed row count; clamp to it so the
            // snapshot can never report a phantom row.
            let count = ui.get_rows().row_count();
            let mut selected = index.max(0) as usize;
            if count > 0 && selected >= count {
                selected = count - 1;
            }
            app.handle_action(GuiAction::Select(selected));
            let _ = refresh(&ui, &mut app, &controller, &nav);
        }
    });

    ui.on_request_tab({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let nav = Arc::clone(&nav);
        move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            note_user_interaction();
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui-android: GUI state lock poisoned; callback dropped");
                return;
            };
            // Clamp the requested tab to the strip the face actually has
            // (swipes can overshoot), open it, and refresh — skipping the
            // refresh left the previous directory's rows on screen.
            let count = ui.get_tabs().row_count();
            if count == 0 {
                let _ = apply_mobile_snapshot(&ui, &app.snapshot_state());
                return;
            }
            let clamped = (index.max(0) as usize).min(count - 1);
            ui.set_active_tab(as_i32(clamped));
            let tab = ui
                .get_tabs()
                .row_data(clamped)
                .map(|value| value.to_string());
            if let Some(tab) = tab {
                app.handle_action(GuiAction::Open(tab));
            }
            let _ = refresh(&ui, &mut app, &controller, &nav);
        }
    });
}

/// Maps a mobile callback command onto the shared state machine.
///
/// Explorer mobile slice additions ride the same `request-action`
/// channel with their own prefixes, distinct from the browser-tab
/// strip (`request-tab`): `mobile-tab:<local|library|network>`
/// switches the top-level destination, `mobile-open:<key>` activates
/// a landing entry row, and `mobile-back` is the tab-aware back
/// (header button; the Android system back press reaches the same
/// `tab_back` synchronously via `system_back` — see there).
fn dispatch(app: &mut GuiApp, nav: &mut MobileNav, catalogue: &MobileCatalogue, command: &str) {
    note_user_interaction();
    // The search field rides `request-action`: its text is a query for
    // `GuiAction::Search` (which filters the listing), never a path to open.
    if let Some(query) = command.strip_prefix("search:") {
        app.handle_action(GuiAction::Search(query.to_owned()));
        return;
    }
    if let Some(index) = command.strip_prefix("toggle-mark:") {
        let index = index.parse::<usize>().unwrap_or(0);
        app.handle_action(GuiAction::ToggleMark(index));
        return;
    }
    if let Some(target) = command.strip_prefix("mobile-tab:") {
        let tab = match target {
            "library" | "1" => MobileTab::Library,
            "network" | "2" => MobileTab::Network,
            _ => MobileTab::Local,
        };
        switch_tab(app, nav, tab);
        return;
    }
    if let Some(key) = command.strip_prefix("mobile-open:") {
        open_entry(app, nav, catalogue, key);
        return;
    }
    // Library item tap (slice 3 UI half): the Slint ListView delegate
    // fires this after `request-select` in Library mode; the index
    // is a display index into the search-filtered view of the cached
    // page (the listing convention — see `open_library_item_from_cache`).
    if let Some(index) = command.strip_prefix("mobile-library-item:") {
        let index = index.parse::<usize>().unwrap_or(usize::MAX);
        open_library_item_from_cache(app, nav, index);
        return;
    }

    // Recycle Bin row actions (slice 8 frontend half): the Slint
    // delegate fires these per-row buttons with a display index
    // into the search-filtered trash view; the decision (arm /
    // staged mutation / media consent launch) is pure over the
    // cached listing — see `trash_action_decision`. The staged
    // mutation it may record is spawned by `refresh` right after
    // dispatch, never run here on the UI thread.
    if let Some(index) = command.strip_prefix("mobile-trash-restore:") {
        let index = index.parse::<usize>().unwrap_or(usize::MAX);
        let mut guard = lock_trash_cache();
        activate_trash_row(app, nav, &mut guard, TrashRowAction::Restore, index);
        return;
    }
    if let Some(index) = command.strip_prefix("mobile-trash-discard:") {
        let index = index.parse::<usize>().unwrap_or(usize::MAX);
        let mut guard = lock_trash_cache();
        activate_trash_row(app, nav, &mut guard, TrashRowAction::Discard, index);
        return;
    }
    if let Some(index) = command.strip_prefix("mobile-trash-delete:") {
        let index = index.parse::<usize>().unwrap_or(usize::MAX);
        let mut guard = lock_trash_cache();
        activate_trash_row(app, nav, &mut guard, TrashRowAction::Delete, index);
        return;
    }
    if command == "mobile-trash-empty-staged" {
        let mut guard = lock_trash_cache();
        activate_trash_empty_staged(app, nav, &mut guard);
        return;
    }

    // ADR-0017 D5 (Android): ext actions ride the same `request-action`
    // channel as desktop and land on the shared `GuiApp` mirror. No
    // manager is wired here, so they mutate the mirror only (see
    // `drain_ext_commands`); there is no JNI and no install/update.
    if let Some(id) = command.strip_prefix("ext-enable:") {
        app.handle_action(GuiAction::EnableExtension(id.to_owned()));
        return;
    }
    if let Some(id) = command.strip_prefix("ext-disable:") {
        app.handle_action(GuiAction::DisableExtension(id.to_owned()));
        return;
    }
    if let Some(id) = command.strip_prefix("ext-remove:") {
        app.handle_action(GuiAction::RemoveExtension(id.to_owned()));
        return;
    }

    match command {
        // Tab-aware back (03 §2.3): pop the active tab's trail, at a
        // Library/Network landing return to Local, at the Local
        // landing delegate to the shared machine (its
        // "Nothing to go back to" status there — the system back
        // press answers unconsumed at that root, see `system_back`).
        "back" | "Back" | "mobile-back" => tab_back(app, nav),
        "forward" | "Forward" => app.handle_action(GuiAction::Forward),
        "parent" | "Parent" => app.handle_action(GuiAction::Up),
        "open" | "Open" => {
            let root = app.snapshot_state().root;
            app.handle_action(GuiAction::Open(root));
        }
        "new-tab" | "New tab" => app.handle_action(GuiAction::NewTab),
        "close-tab" | "Close tab" => app.handle_action(GuiAction::CloseTab),
        "toggle-pro" | "Toggle Pro mode" => app.handle_action(GuiAction::TogglePro),
        "next-view" | "Next view" => app.handle_action(GuiAction::NextView),
        "help" | "Help" => app.handle_action(GuiAction::Help),
        // The mobile face draws no palette overlay; say so in the status
        // line instead of letting the button silently do nothing.
        "palette" => app.set_status("Command palette is not available on this face"),
        "extensions" | "Extensions" => app.handle_action(GuiAction::OpenExtensions),
        // Contractual with the UI workstream: the mobile empty-state
        // "Choose a folder" button fires exactly this action. It only
        // records the gesture here; the Android pump launches the picker
        // via the bridge (explicit gestures bypass the auto-pick guard
        // but still consume its shot — see `bridge::request_tree_explicit`).
        "saf-pick-tree" => request_explicit_pick(),
        // Contractual with the UI workstream: fired from the search
        // LineEdit on edit/accept, since focusing or typing in the field
        // fires no other request-* callback. Interaction is already noted
        // at the top of dispatch; the arm makes the contract explicit and
        // keeps this string from ever falling into the catch-all.
        "interacted" => {}
        _ => eprintln!("sovera-gui-android: unknown command '{command}'"),
    }
}

/// Switches the active top-level destination, preserving each tab's
/// trail and selection (01 FR-NAV-04, minimal slice form: last path
/// plus selection, restored via `set_root`). Re-tapping the active
/// tab pops its trail to the entry-list landing (03 §2.3).
fn switch_tab(app: &mut GuiApp, nav: &mut MobileNav, target: MobileTab) {
    if target == nav.active {
        nav.slot_mut().trail.clear();
        app.set_status(target.label());
        return;
    }
    nav.slot_mut().selected = app.selected();
    nav.active = target;
    let (top, selected) = {
        let slot = nav.slot();
        (slot.trail.last().cloned(), slot.selected)
    };
    if target == MobileTab::Library {
        // A Library drill-in restores its collection view, never a
        // `set_root` of the sentinel: selection comes back through
        // the shared machine and the status from the cache view
        // (loading/error/loaded), like a listing restore.
        match top.and_then(|entry| library_collection_for_trail(&entry)) {
            Some(collection) => {
                if selected > 0 {
                    app.handle_action(GuiAction::Select(selected));
                }
                let view = {
                    let guard = lock_library_cache();
                    library_view_for(&guard, collection)
                };
                app.set_status(library_status(collection, &view));
            }
            None => app.set_status(target.label()),
        }
        return;
    }
    // An Apps/System sentinel restores its list view, never a
    // `set_root` of the sentinel (same rule as Library above); the
    // Recycle Bin sentinel additionally restores its honest view
    // status (loading/unavailable/partial/empty) from the cache.
    if let Some(sentinel) = top.as_deref().and_then(local_sentinel_for_trail) {
        if selected > 0 {
            app.handle_action(GuiAction::Select(selected));
        }
        match sentinel {
            LocalSentinel::Trash => {
                let view = {
                    let guard = lock_trash_cache();
                    trash_view_for(&guard)
                };
                app.set_status(trash_status(&view));
            }
            _ => app.set_status(sentinel.label()),
        }
        return;
    }
    match top {
        Some(path) => {
            let _ = app.set_root(&path);
            if selected > 0 {
                app.handle_action(GuiAction::Select(selected));
            }
        }
        None => app.set_status(target.label()),
    }
}

/// One Android system-back press, answered synchronously for the
/// JNI dispatcher (see the registration in `run_mobile`): runs
/// [`tab_back`] under the caller's `GuiApp` → `MobileNav` locks
/// and reports whether the press was consumed. Consumed means:
/// the active trail was non-empty (a drill-in popped one level,
/// sentinel or directory), or the active tab was not Local (a
/// Library/Network landing switched back to Local), or the shared
/// machine's root actually changed while delegating at the Local
/// landing. At the Local landing root with nowhere to go the
/// press is honestly NOT consumed — Java then runs its default
/// chain and the activity finishes, the correct system-back
/// behaviour there. Unit-tested without JNI.
///
/// Its only production caller is the cfg(android) registration
/// closure in `run_mobile`; on host lib builds only tests call
/// it, hence the dead-code attribute for non-Android targets.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn system_back(app: &mut GuiApp, nav: &mut MobileNav) -> bool {
    let trail_empty = nav.slot().trail.is_empty();
    let at_local = nav.active == MobileTab::Local;
    let root_before = app.snapshot_state().root;
    tab_back(app, nav);
    !trail_empty || !at_local || app.snapshot_state().root != root_before
}

/// Tab-aware back (03 §2.3 system-back semantics): pop the active
/// tab's trail one level; emptying the trail lands on that tab's
/// entry list; at a Library/Network landing, switch to Local
/// (restoring its trail); at the Local landing, delegate to the
/// shared machine.
///
/// System back reaches this function synchronously, not via the
/// enqueue-only `UiCommand` channel — a queued design would have
/// to guess "consumed" before the UI thread ran, lying at the
/// Local landing root. Instead `run_mobile` registers a handler
/// with `FacadeState::set_back_handler` (`bridge.rs`, 293a2a2)
/// that runs [`system_back`] on the Android UI thread during JNI
/// back dispatch (Java standalone `OnBackPressedDispatcher` →
/// `nativeOnBackPressed` → `FacadeState::on_back_pressed`) and
/// answers consumed/not-consumed from this function's effects.
/// The header Back button dispatches the same `tab_back` here.
fn tab_back(app: &mut GuiApp, nav: &mut MobileNav) {
    if nav.active == MobileTab::Library && !nav.slot().trail.is_empty() {
        // Library drill-in back: pop the collection sentinel (back
        // to the Library landing, or to the previous collection in
        // the trail). No `set_root`: the shared machine's root was
        // never the sentinel, and the landing's own back (below)
        // switches to Local as before.
        nav.slot_mut().trail.pop();
        match nav
            .slot()
            .trail
            .last()
            .and_then(|entry| library_collection_for_trail(entry))
        {
            Some(collection) => {
                let view = {
                    let guard = lock_library_cache();
                    library_view_for(&guard, collection)
                };
                app.set_status(library_status(collection, &view));
            }
            None => app.set_status(nav.active.label()),
        }
        return;
    }
    if !nav.slot().trail.is_empty() {
        nav.slot_mut().trail.pop();
        match nav.slot().trail.last().cloned() {
            // Back to an Apps/System sentinel restores that list
            // view; the shared machine's root (a path opened from
            // the list) is left alone, exactly as Library back
            // leaves its root alone — the sentinel is never a root.
            Some(parent) if local_sentinel_for_trail(&parent).is_some() => {
                let sentinel = local_sentinel_for_trail(&parent).expect("guarded above");
                app.set_status(sentinel.label());
            }
            Some(parent) => {
                let _ = app.set_root(&parent);
                app.set_status(format!("Back: {parent}"));
            }
            None => {
                // Back at the drilled root returns to the entry list.
                // Reset the shared machine to the anchor so the next
                // open pushes a clean back stack; the landing itself
                // is a view flag here, like desktop Home. Mark the
                // anchor as already observed so `sync_external` does
                // not mistake our own reset for an external open and
                // push it straight back onto the trail.
                if !nav.anchor.is_empty() {
                    let _ = app.set_root(&nav.anchor.clone());
                    nav.last_root = Some(nav.anchor.clone());
                }
                app.set_status(nav.active.label());
            }
        }
    } else if nav.active != MobileTab::Local {
        switch_tab(app, nav, MobileTab::Local);
    } else {
        app.handle_action(GuiAction::Back);
    }
}

/// Opens a validated listing path in the active tab and records it
/// on the tab trail (only when the shared machine actually landed
/// there — a rejected open leaves the landing untouched).
fn open_path(app: &mut GuiApp, nav: &mut MobileNav, path: String) {
    if path.is_empty() {
        app.set_status("That place is not available");
        return;
    }
    app.handle_action(GuiAction::Open(path.clone()));
    if app.snapshot_state().root == path && nav.slot().trail.last() != Some(&path) {
        nav.slot_mut().trail.push(path);
    }
}

/// Seed path for a `SafTree` row's grant picker: the entry's own
/// path when the catalogue carries one, else the primary volume
/// path with the row's suffix (`Android/data`, `Android/obb`).
/// `None` when no primary path is known — the picker cannot be
/// seeded honestly without one.
fn grant_seed_path(entry: &RootEntry, catalogue: &MobileCatalogue) -> Option<String> {
    if let Some(path) = &entry.path {
        return Some(path.clone());
    }
    let primary = primary_path_of(&catalogue.roots)?;
    let suffix = match entry.id {
        RootId::AndroidData => "/Android/data",
        RootId::AndroidObb => "/Android/obb",
        _ => "",
    };
    Some(format!("{}{suffix}", primary.trim_end_matches('/')))
}

/// Whether the per-root caps map already grants read for `key`
/// (Android, once the facade is installed; host builds answer
/// false). Absence is "no claim", never a guessed capability.
#[cfg(target_os = "android")]
fn root_read_granted(key: &str) -> bool {
    installed_facade()
        .and_then(|facade| facade.root_caps(key))
        .map(|caps| caps.read)
        .unwrap_or(false)
}

#[cfg(not(target_os = "android"))]
fn root_read_granted(_key: &str) -> bool {
    false
}

/// Launches the seeded tree-grant picker for a `SafTree` row via
/// the facade (Android). Returns whether the picker launched; the
/// path is handed to Java, which builds the tree URI — opaque URIs
/// never enter this crate's strings or logs (SAF-3).
#[cfg(target_os = "android")]
fn request_grant_for(entry: &RootEntry, catalogue: &MobileCatalogue) -> bool {
    let Some(facade) = installed_facade() else {
        return false;
    };
    let Some(seed) = grant_seed_path(entry, catalogue) else {
        return false;
    };
    facade.request_root_grant(&seed)
}

#[cfg(not(target_os = "android"))]
fn request_grant_for(entry: &RootEntry, catalogue: &MobileCatalogue) -> bool {
    // Host builds have no facade: keep the seed computation exercised
    // (and the function live) while honestly reporting unavailable.
    let _ = grant_seed_path(entry, catalogue);
    false
}

/// Activates one landing entry row by dispatch key.
///
/// Ready rows open their resolved path in one navigation (01
/// FR-NAV-01) through the core router — never a display label joined
/// onto the current root. Grant-needed rows explain themselves in
/// the status line and stay on the landing (01 FR-NAV-06). System
/// and Apps rows drill into their sentinel lists (slice 7), the
/// Recycle Bin row drills into the `trash` sentinel view (slice 8),
/// and a saved network location row opens its routed path or quotes
/// core's denial reason. Library category rows drill into their
/// collection (see the `mobile-library` arm).
fn open_entry(app: &mut GuiApp, nav: &mut MobileNav, catalogue: &MobileCatalogue, key: &str) {
    // Synthesised rows first: they have no catalogue entry to route.
    match key {
        "mobile-downloads" => {
            match &catalogue.downloads {
                Some(path) => open_path(app, nav, path.clone()),
                None => match primary_path_of(&catalogue.roots) {
                    Some(_) => app.set_status("Downloads: not found"),
                    None => app.set_status("Downloads needs access granted"),
                },
            }
            return;
        }
        "mobile-system" => {
            activate_local_sentinel(app, nav, LocalSentinel::System);
            return;
        }
        "mobile-apps" => {
            activate_local_sentinel(app, nav, LocalSentinel::Apps);
            return;
        }
        "trash" => {
            // The Recycle Bin row (catalogue key and synthesised
            // fallback alike): drills into the trash sentinel view
            // and marks the listing stale for the worker fetch —
            // intercepted here because `route_for_entry` keeps
            // Trash `Denied` (a catalogue section, not a directory).
            let mut guard = lock_trash_cache();
            activate_trash(app, nav, &mut guard);
            return;
        }
        _ if key.starts_with("mobile-app:") => {
            // One installed-app row (slice 7): the package names the
            // app; activation opens its seeded `Android/data` path
            // (grant held) or launches the seeded grant picker for
            // that folder (no grant) — see `activate_installed_app`.
            let package = &key["mobile-app:".len()..];
            activate_app_by_package(app, nav, catalogue, package);
            return;
        }
        _ if key.starts_with("mobile-system-entry:") => {
            // One System catalogue row: a display index into the
            // search-filtered view (the library-item convention).
            let index = key["mobile-system-entry:".len()..]
                .parse::<usize>()
                .unwrap_or(usize::MAX);
            activate_system_entry_at(app, nav, catalogue, index);
            return;
        }
        _ if key.starts_with("mobile-library") => {
            // Library collections are not catalogue roots: the row
            // key names the collection, activation drills into the
            // Library tab slot and marks the collection stale for
            // the worker query `refresh` spawns after dispatch
            // (or records the permission-denied state when the
            // facade already knows permission is missing).
            match library_collection_for_key(key) {
                Some(collection) => {
                    let permission = media_permission_for(collection);
                    let mut guard = lock_library_cache();
                    activate_library_collection(app, nav, collection, permission, &mut guard);
                }
                None => app.set_status("Library is not available yet"),
            }
            return;
        }
        _ => {}
    }

    let Some(entry) = catalogue
        .roots
        .iter()
        .find(|entry| sovera_gui::root_id_key(&entry.id) == key)
    else {
        app.set_status("That place is not available");
        return;
    };
    let label = entry.label.clone();
    match route_for_entry(entry) {
        RootRoute::VolumeDirect(path) => open_path(app, nav, path),
        RootRoute::OwnAppDirect => {
            let path = entry.path.clone().unwrap_or_else(|| nav.anchor.clone());
            open_path(app, nav, path);
        }
        RootRoute::SafTree(_) => {
            // Per-root grant flow (the parallel caps slice landed
            // `FacadeState::root_caps` / `request_root_grant`): a
            // held read grant is never re-picked; otherwise launch
            // the seeded picker for this row's folder. The result
            // arrives through the existing SAF flow, which opens
            // whatever root the user chose. Host builds (no facade)
            // keep the status-only path.
            let key = entry.id.as_storage_key();
            if root_read_granted(&key) {
                app.set_status(format!("{label} access already granted"));
            } else if request_grant_for(entry, catalogue) {
                app.set_status(format!("{label}: choose the folder to grant access"));
            } else {
                app.set_status(format!("{label} needs access granted"));
            }
        }
        RootRoute::NeedsGrant => {
            app.set_status(format!("{label} needs access granted"));
        }
        RootRoute::Denied(reason) => {
            if matches!(entry.id, RootId::NetworkLocation { .. }) {
                // Core owns the denial wording (02 §6: an
                // unsupported scheme reads "unsupported protocol");
                // the face quotes the routed reason verbatim after
                // the location's label, like the desktop face, and
                // never contacts a protocol client.
                app.set_status(format!("{label}: {reason}"));
            } else {
                match entry.id {
                    // Defensive: the `trash` key intercepts above
                    // before catalogue routing, so this arm is
                    // unreachable through the landing rows; keep it
                    // opening the same drill-in rather than a dead
                    // placeholder if a future key reaches it.
                    RootId::Trash => {
                        let mut guard = lock_trash_cache();
                        activate_trash(app, nav, &mut guard);
                    }
                    RootId::Network => app.set_status("Network is not available yet"),
                    _ => app.set_status(format!("{label}: not available")),
                }
            }
        }
        RootRoute::MediaStoreQuery => {
            // Reserved for Library collections, which are not
            // catalogue roots (`route_for_entry` never returns it —
            // see the synthesised-row arm above); defensive only.
            app.set_status("Library is not available yet");
        }
    }
}

/// Drains extension commands queued on the shared mirror.
///
/// ADR-0017 D5 wires no `ExtensionManager` on Android (list/disable/remove
/// operate on the mirror only; install/update are out of scope and no JNI
/// is added), so drained commands are logged and dropped rather than
/// applied. The desktop face drains into its manager instead.
fn drain_ext_commands(app: &mut GuiApp) {
    for command in app.take_ext_commands() {
        eprintln!(
            "sovera-gui-android: ignoring extension command {command:?} \
             (no ExtensionManager on Android, ADR-0017 D5)"
        );
    }
}

fn extensions_model(views: &[ExtView]) -> ModelRc<ExtensionRow> {
    ModelRc::new(VecModel::from(
        views
            .iter()
            .map(|view| ExtensionRow {
                id: SharedString::from(view.id.as_str()),
                name: SharedString::from(view.name.as_str()),
                version: SharedString::from(view.version.as_str()),
                tier: SharedString::from(view.tier.as_str()),
                enabled: view.enabled,
                needs_regrant: view.needs_regrant,
                capability_count: i32::try_from(view.capability_count).unwrap_or(i32::MAX),
            })
            .collect::<Vec<_>>(),
    ))
}

/// Lists the current root through the shared core VFS facade, preserving errors.
///
/// SAF roots use `Session::with_backend(root, mount.backend())`; local roots
/// keep `Session::open`. A successful empty listing stays `Ok(vec![])`
/// (a real empty directory); parse, runtime, missing-backend and backend
/// list failures are returned as text so callers surface them instead of
/// silently showing an empty folder.
/// The process-wide runtime listings run on (worker threads only): one
/// shared multi-thread runtime instead of a fresh one per refresh.
fn listing_runtime() -> Option<&'static tokio::runtime::Runtime> {
    static RUNTIME: std::sync::OnceLock<Option<tokio::runtime::Runtime>> =
        std::sync::OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .ok()
        })
        .as_ref()
}

pub(crate) fn listing_for(root: &str) -> Result<Vec<Entry>, String> {
    let path = sovera_core::VfsPath::parse(root).map_err(|error| error.to_string())?;
    let runtime = listing_runtime().ok_or_else(|| String::from("runtime unavailable"))?;
    let session = if path.scheme() == "saf" {
        let backend = SAF_BACKEND
            .read()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        match backend {
            Some(backend) => sovera_core::Session::with_backend(path, backend),
            None => {
                return Err(String::from("SAF backend unavailable (no tree picked yet)"));
            }
        }
    } else {
        sovera_core::Session::open(path)
    };
    let mut entries = runtime
        .block_on(session.list())
        .map_err(|error| error.to_string())?;
    entries.sort_by_key(|entry| {
        (
            !matches!(entry.kind, EntryKind::Dir),
            entry.name.to_lowercase(),
        )
    });
    if entries.len() > MAX_MOBILE_ENTRIES {
        eprintln!("sovera-gui-android: listing truncated to {MAX_MOBILE_ENTRIES} entries");
        entries.truncate(MAX_MOBILE_ENTRIES);
    }
    Ok(entries)
}

/// Cached-facade for the a11y tree builder. Called by AccessKit on the UI
/// thread only (under the controller lock), so it must never list: it
/// returns the last completed background listing for `root`, or empty when
/// none has landed yet. The visible face surfaces listing errors via
/// [`refresh`]; the tree simply has no rows until one succeeds. Used by
/// `bridge::build_tree` on Android only.
#[allow(dead_code)]
pub(crate) fn entries_for(root: &str) -> Vec<Entry> {
    cached_entries_for(root)
}

/// Status text for a listing failure. SAF URIs are opaque tokens and must
/// never be printed (SAF-3), so a SAF root is labelled generically.
fn listing_status(root: &str, error: &str) -> String {
    let label = if root.starts_with("sovera://saf/") {
        "SAF root"
    } else {
        root
    };
    format!("{LISTING_ERROR_PREFIX}{label}: {error}")
}

/// Builds display rows: search-filtered (case-insensitive substring),
/// with marks and modified times rendered faithfully instead of discarded.
/// Mark indices are display indices; `GuiAction::Search` clears marks on
/// every query change so they cannot re-point at a different file.
fn rows_for_entries(entries: &[Entry], marks: &BTreeSet<usize>, search: &str) -> Vec<FileRow> {
    let needle = search.to_lowercase();
    entries
        .iter()
        .filter(|entry| needle.is_empty() || entry.name.to_lowercase().contains(&needle))
        .enumerate()
        .map(|(index, entry)| FileRow {
            name: SharedString::from(entry.name.as_str()),
            modified: SharedString::from(format_modified(entry.modified)),
            size: SharedString::from(format_size(entry.size)),
            kind: SharedString::from(kind_label(&entry.kind)),
            marked: marks.contains(&index),
        })
        .collect()
}

/// Formats Unix seconds as UTC `YYYY-MM-DD HH:MM` without a date crate
/// (mirrors the desktop preview adapter).
fn format_modified(modified: Option<i64>) -> String {
    let Some(seconds) = modified else {
        return String::from("—");
    };
    let days = seconds.div_euclid(86_400);
    let within_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        within_day / 3_600,
        (within_day % 3_600) / 60
    )
}

/// Howard Hinnant's civil-from-days algorithm; `days` is relative to 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_097 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn kind_label(kind: &EntryKind) -> &'static str {
    match kind {
        EntryKind::Dir => "Folder",
        EntryKind::Symlink { .. } => "Link",
        EntryKind::Other => "Other",
        EntryKind::File => "File",
    }
}

fn format_size(size: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let (mut value, mut unit) = (size as f64, 0);
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{size} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn as_i32(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn parse_colour(value: &str) -> slint::Color {
    let digits = value.strip_prefix('#').unwrap_or(value);
    if digits.len() != 6 {
        return slint::Color::from_rgb_u8(0, 0, 0);
    }
    // `get` ranges, not indexing: a six-byte multibyte string must degrade
    // to black channels, never panic on a char boundary.
    let pair = |range: std::ops::Range<usize>| {
        digits
            .get(range)
            .map_or(0, |hex| u8::from_str_radix(hex, 16).unwrap_or(0))
    };
    slint::Color::from_rgb_u8(pair(0..2), pair(2..4), pair(4..6))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fresh navigation state for dispatch tests: Local landing with
    /// the anchor at a recognisable app-owned stand-in path.
    fn test_nav() -> MobileNav {
        MobileNav::new(String::from("/app-files"))
    }

    fn test_cat() -> MobileCatalogue {
        MobileCatalogue::default()
    }

    #[test]
    fn mobile_dispatch_uses_only_shared_actions() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = test_cat();
        dispatch(&mut app, &mut nav, &cat, "back");
        assert!(
            app.snapshot_state()
                .status
                .contains("Nothing to go back to")
        );
        dispatch(&mut app, &mut nav, &cat, "toggle-mark:2");
        // Shared GuiApp status contract (state.rs ToggleMark arm).
        assert!(app.snapshot_state().status.contains("Marked row 2"));
    }

    #[test]
    fn mobile_dispatch_forwards_extension_actions_to_the_mirror() {
        use sovera_gui::ExtCommand;

        let mut app = GuiApp::new().unwrap();
        app.set_extensions(vec![ExtView {
            id: String::from("dev.example.alpha"),
            name: String::from("Alpha"),
            version: String::from("1.0.0"),
            tier: String::from("wasm"),
            enabled: true,
            needs_regrant: false,
            capability_count: 1,
        }]);

        let mut nav = test_nav();
        let cat = test_cat();
        dispatch(&mut app, &mut nav, &cat, "ext-disable:dev.example.alpha");
        let snapshot = app.snapshot_state();
        assert_eq!(snapshot.extensions.len(), 1);
        assert!(
            !snapshot.extensions[0].enabled,
            "mobile ext-disable must flip the shared mirror"
        );
        assert_eq!(
            app.take_ext_commands(),
            vec![ExtCommand::Disable(String::from("dev.example.alpha"))]
        );

        dispatch(&mut app, &mut nav, &cat, "Extensions");
        assert_eq!(app.snapshot_state().status, "Extensions");
    }

    #[test]
    fn size_labels_are_human_readable() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(2048), "2.0 KB");
    }

    #[test]
    fn listing_errors_are_reported_not_silently_empty() {
        // Unparseable roots are errors, never an empty listing.
        assert!(listing_for("").is_err());
        // A missing local directory must error through the backend rather
        // than degrade to the old silent empty model.
        let missing =
            std::env::temp_dir().join(format!("sovera-gui-android-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&missing);
        assert!(listing_for(&missing.to_string_lossy()).is_err());
    }

    #[test]
    fn empty_directory_is_a_successful_empty_listing() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "sovera-gui-android-empty-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create empty temp dir");
        let result = listing_for(&dir.to_string_lossy());
        let _ = std::fs::remove_dir_all(&dir);
        let entries = result.expect("empty dir must list successfully");
        assert!(entries.is_empty());
    }

    #[test]
    fn saf_pick_tree_and_interacted_actions_are_routed() {
        // Only this test touches EXPLICIT_PICK_PENDING; clear around it so
        // the (monotonic) interaction flag and test order stay irrelevant.
        clear_explicit_pick_request();
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = test_cat();

        dispatch(&mut app, &mut nav, &cat, "saf-pick-tree");
        assert!(explicit_pick_pending());
        assert!(user_interacted());
        clear_explicit_pick_request();
        assert!(!explicit_pick_pending());

        // The search-field contract string counts as an interaction and
        // must not mutate browsing state.
        let root_before = app.snapshot_state().root;
        dispatch(&mut app, &mut nav, &cat, "interacted");
        assert!(user_interacted());
        assert_eq!(app.snapshot_state().root, root_before);
        assert!(!explicit_pick_pending());
    }

    #[test]
    fn rows_render_marks_modified_times_and_search_filter() {
        let entries = vec![
            Entry {
                name: String::from("alpha.txt"),
                kind: EntryKind::File,
                size: 12,
                modified: Some(1_700_000_000),
                read_only: false,
                hidden: false,
                extension: Some(String::from("txt")),
            },
            Entry {
                name: String::from("beta.rs"),
                kind: EntryKind::File,
                size: 34,
                modified: None,
                read_only: false,
                hidden: false,
                extension: Some(String::from("rs")),
            },
        ];
        let marks = BTreeSet::from([1]);

        let rows = rows_for_entries(&entries, &marks, "");
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].marked);
        assert!(rows[1].marked, "the marked row must render its mark");
        assert!(
            rows[0].modified.contains("2023-11-14"),
            "modified times must be formatted, not discarded: '{}'",
            rows[0].modified
        );
        assert_eq!(rows[1].modified.as_str(), "—");

        let filtered = rows_for_entries(&entries, &marks, "beta");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name.as_str(), "beta.rs");
    }

    #[test]
    fn search_dispatch_filters_and_clears_marks() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = test_cat();
        dispatch(&mut app, &mut nav, &cat, "toggle-mark:0");
        assert!(app.snapshot_state().status.contains("Marked row 0"));

        dispatch(&mut app, &mut nav, &cat, "search:beta");
        assert_eq!(app.snapshot_state().status, "Search: beta");
        assert_eq!(app.search(), "beta");

        // Marks were cleared by the query change, so toggling the same
        // row marks it again instead of unmarking a stale index.
        dispatch(&mut app, &mut nav, &cat, "toggle-mark:0");
        assert!(
            app.snapshot_state().status.contains("Marked row 0"),
            "search must clear index-based marks, got '{}'",
            app.snapshot_state().status
        );

        dispatch(&mut app, &mut nav, &cat, "palette");
        assert!(
            app.snapshot_state()
                .status
                .contains("not available on this face"),
            "the mobile palette button must explain itself, got '{}'",
            app.snapshot_state().status
        );
    }

    #[test]
    fn listing_status_never_leaks_saf_uri() {
        let root = "sovera://saf/content://com.example.provider/document/42";
        let status = listing_status(root, "permission denied");
        assert!(status.contains("SAF root"), "{status}");
        assert!(!status.contains("content://"), "{status}");

        let local = listing_status(
            "/storage/emulated/0/Android/data/com.exapps.sovera/files",
            "not found",
        );
        assert!(local.starts_with("Cannot list /storage"), "{local}");
        assert!(local.contains("not found"), "{local}");
    }

    fn fixture_entry(
        id: RootId,
        label: &str,
        path: Option<&str>,
        availability: RootAvailability,
    ) -> RootEntry {
        RootEntry {
            id,
            label: String::from(label),
            path: path.map(|path| path.to_owned()),
            availability,
            capacity_bytes: None,
            free_bytes: None,
            bookmarked: false,
        }
    }

    /// The merged Android catalogue shape (Android CI target) as the
    /// bridge would cache it, built explicitly so host tests exercise
    /// the same rows and routing.
    fn fixture_catalogue() -> MobileCatalogue {
        MobileCatalogue {
            roots: vec![
                fixture_entry(
                    RootId::AndroidPrimary,
                    "Main storage",
                    Some("/storage/emulated/0"),
                    RootAvailability::NeedsGrant,
                ),
                fixture_entry(
                    RootId::Volume {
                        mount_point: String::from("/mnt/sd-card"),
                    },
                    "SD card",
                    Some("/mnt/sd-card"),
                    RootAvailability::Ready,
                ),
                fixture_entry(
                    RootId::AndroidAppStorage,
                    "App storage",
                    None,
                    RootAvailability::Ready,
                ),
                fixture_entry(
                    RootId::AndroidData,
                    "Android/data",
                    None,
                    RootAvailability::NeedsGrant,
                ),
                fixture_entry(
                    RootId::AndroidObb,
                    "Android/obb",
                    None,
                    RootAvailability::NeedsGrant,
                ),
                fixture_entry(RootId::Trash, "Recycle Bin", None, RootAvailability::Ready),
                fixture_entry(RootId::Network, "Network", None, RootAvailability::Ready),
            ],
            downloads: Some(String::from("/storage/emulated/0/Download")),
            apps: Vec::new(),
            system: Vec::new(),
        }
    }

    #[test]
    fn local_rows_follow_catalogue_order_with_honest_details() {
        let rows = local_entry_rows(&fixture_catalogue());
        let keys: Vec<&str> = rows.iter().map(|row| row.id_key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "android-primary",
                "volume:/mnt/sd-card",
                "android-app-storage",
                "mobile-downloads",
                "android-data",
                "android-obb",
                "mobile-system",
                "mobile-apps",
                "trash",
            ]
        );
        // Grant-needed and placeholder rows say so in their subline;
        // the volume shows no capacity bar for unknown totals.
        assert_eq!(rows[0].detail_text.as_str(), "Grant needed");
        assert!(!rows[1].has_capacity, "unknown capacity must show no bar");
        assert_eq!(rows[6].label.as_str(), "System");
        assert_eq!(
            rows[6].detail_text.as_str(),
            "System folders — read-only where the OS requires"
        );
        assert_eq!(rows[7].label.as_str(), "Apps");
        assert_eq!(rows[7].detail_text.as_str(), "Installed applications");
        assert_eq!(rows[8].detail_text.as_str(), "Deleted items");
    }

    #[test]
    fn network_location_rows_use_network_glyph_and_protocol_detail() {
        // Saved network locations (core `NetworkLocation`) share the
        // Network singleton's glyph, and an unsupported scheme says
        // so in its subline instead of reading as an empty folder.
        let location = RootId::NetworkLocation {
            uri: String::from("smb://server/share"),
        };
        assert_eq!(glyph_for_root(&location), glyph_for_root(&RootId::Network));
        let entry = fixture_entry(
            location,
            "Share",
            None,
            RootAvailability::UnsupportedProtocol,
        );
        assert_eq!(availability_detail(&entry), "Unsupported protocol");
        let row = catalogue_row(&entry, None);
        assert_eq!(row.detail_text.as_str(), "Unsupported protocol");
        assert_eq!(row.glyph.as_str(), glyph_for_root(&RootId::Network));
    }

    #[test]
    fn library_rows_carry_collection_sublines_network_stays_placeholder() {
        let catalogue = fixture_catalogue();
        let library = entry_rows(MobileTab::Library, &catalogue, 0, "");
        let labels: Vec<&str> = library.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["Images", "Audio", "Videos", "Documents", "New files"]
        );
        let details: Vec<&str> = library.iter().map(|row| row.detail_text.as_str()).collect();
        assert_eq!(
            details,
            vec![
                "Photos and pictures",
                "Music and audio",
                "Films and video",
                "Documents and files",
                "Recently changed",
            ],
            "03 §6 sublines; no fabricated counts (unknown is not zero)"
        );

        let network = entry_rows(MobileTab::Network, &catalogue, 0, "");
        assert_eq!(network.len(), 1);
        assert_eq!(network[0].label.as_str(), "Network");
        assert_eq!(network[0].detail_text.as_str(), "Not available yet");
    }

    #[test]
    fn downloads_probe_uses_primary_download_dir() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let primary = std::env::temp_dir().join(format!(
            "sovera-gui-android-primary-{}-{nanos}",
            std::process::id()
        ));
        let primary_text = primary.to_string_lossy().into_owned();
        let roots = vec![fixture_entry(
            RootId::AndroidPrimary,
            "Main storage",
            Some(primary_text.as_str()),
            RootAvailability::NeedsGrant,
        )];
        assert_eq!(probe_downloads(&roots), None, "no Download dir yet");

        let download = primary.join("Download");
        std::fs::create_dir_all(&download).expect("create Download probe dir");
        assert_eq!(
            probe_downloads(&roots),
            Some(download.to_string_lossy().into_owned())
        );
        let _ = std::fs::remove_dir_all(&primary);
        assert_eq!(probe_downloads(&[]), None, "no primary volume, no probe");
    }

    #[test]
    fn local_ready_row_opens_listing_path() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();

        dispatch(&mut app, &mut nav, &cat, "mobile-open:volume:/mnt/sd-card");
        assert_eq!(app.snapshot_state().root, "/mnt/sd-card");
        assert!(!nav.at_landing(), "a Ready row leaves the landing");
        assert_eq!(nav.local.trail, vec![String::from("/mnt/sd-card")]);
    }

    #[test]
    fn app_storage_and_downloads_rows_open_their_paths() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();

        // OwnAppDirect has no catalogue path: the anchor (app-owned
        // default root captured at startup) is the target.
        dispatch(&mut app, &mut nav, &cat, "mobile-open:android-app-storage");
        assert_eq!(app.snapshot_state().root, "/app-files");

        dispatch(&mut app, &mut nav, &cat, "mobile-open:mobile-downloads");
        assert_eq!(app.snapshot_state().root, "/storage/emulated/0/Download");
    }

    #[test]
    fn needs_grant_row_reports_status_without_navigating() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();
        let root_before = app.snapshot_state().root;

        dispatch(&mut app, &mut nav, &cat, "mobile-open:android-data");
        assert_eq!(app.snapshot_state().root, root_before);
        assert!(nav.at_landing(), "a denied row stays on the landing");
        assert!(
            app.snapshot_state()
                .status
                .contains("Android/data needs access granted"),
            "status must name the missing grant: {}",
            app.snapshot_state().status
        );
    }

    #[test]
    fn placeholder_rows_report_status_without_navigating() {
        // The Network singleton stays status-only in this slice; the
        // Recycle Bin row drills into its view instead (covered by
        // the trash tests below).
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();
        let root_before = app.snapshot_state().root;

        dispatch(&mut app, &mut nav, &cat, "mobile-open:network");
        assert_eq!(
            app.snapshot_state().status,
            "Network is not available yet",
            "the network row must explain itself"
        );
        assert_eq!(app.snapshot_state().root, root_before);
        assert!(nav.at_landing(), "the network row must not navigate");
    }

    #[test]
    fn tab_switch_preserves_per_tab_root() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();

        // Launch reconciliation: the seeded anchor is already
        // observed, so the first refresh stays on the Local landing.
        nav.sync_external("/app-files");
        assert!(nav.at_landing(), "launch lands on the Local entry list");

        dispatch(&mut app, &mut nav, &cat, "mobile-open:volume:/mnt/sd-card");
        assert_eq!(nav.active, MobileTab::Local);

        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        assert_eq!(nav.active, MobileTab::Library);
        assert!(nav.at_landing(), "Library starts at its entry list");
        assert_eq!(app.snapshot_state().status, "Library");

        dispatch(&mut app, &mut nav, &cat, "mobile-tab:local");
        assert_eq!(nav.active, MobileTab::Local);
        assert!(!nav.at_landing(), "Local restores its drilled listing");
        assert_eq!(app.snapshot_state().root, "/mnt/sd-card");
        assert_eq!(nav.local.trail, vec![String::from("/mnt/sd-card")]);
    }

    #[test]
    fn retap_active_tab_pops_to_landing() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();

        dispatch(&mut app, &mut nav, &cat, "mobile-open:volume:/mnt/sd-card");
        assert!(!nav.at_landing());

        dispatch(&mut app, &mut nav, &cat, "mobile-tab:local");
        assert!(nav.at_landing(), "re-tap pops to the tab root list");
        assert_eq!(app.snapshot_state().status, "Local");
    }

    #[test]
    fn grant_seed_paths_derive_from_the_primary_volume() {
        let cat = fixture_catalogue();
        let data = cat
            .roots
            .iter()
            .find(|entry| entry.id == RootId::AndroidData)
            .expect("fixture carries Android/data");
        assert_eq!(
            grant_seed_path(data, &cat).as_deref(),
            Some("/storage/emulated/0/Android/data")
        );

        let primary = cat
            .roots
            .iter()
            .find(|entry| entry.id == RootId::AndroidPrimary)
            .expect("fixture carries the primary volume");
        assert_eq!(
            grant_seed_path(primary, &cat).as_deref(),
            Some("/storage/emulated/0"),
            "an entry's own path wins over derivation"
        );

        let bare = MobileCatalogue {
            roots: vec![fixture_entry(
                RootId::AndroidObb,
                "Android/obb",
                None,
                RootAvailability::NeedsGrant,
            )],
            downloads: None,
            apps: Vec::new(),
            system: Vec::new(),
        };
        assert_eq!(
            grant_seed_path(&bare.roots[0], &bare),
            None,
            "no primary path, no fabricated seed"
        );
    }

    #[test]
    fn tab_back_pops_trail_then_landing_then_local_tab() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();

        dispatch(&mut app, &mut nav, &cat, "mobile-open:volume:/mnt/sd-card");
        // Simulate the refresh-time reconciliation: our own reset to
        // the anchor must not be mistaken for an external open.
        nav.sync_external("/mnt/sd-card");
        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert!(nav.at_landing(), "back from the drilled root lands");
        assert_eq!(app.snapshot_state().root, "/app-files");
        assert_eq!(app.snapshot_state().status, "Local");
        nav.sync_external("/app-files");
        assert!(nav.at_landing(), "the anchor reset stays on the landing");

        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert_eq!(nav.active, MobileTab::Local, "Library back goes to Local");

        // At the Local landing itself, back delegates to the shared
        // machine (backgrounding is the JNI host's job, see tab_back).
        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert!(
            app.snapshot_state()
                .status
                .contains("Nothing to go back to"),
            "got '{}'",
            app.snapshot_state().status
        );
    }

    #[test]
    fn system_back_reports_consumed_like_the_header_back_chain() {
        // Local landing root: tab_back delegates to the shared
        // machine (nothing to go back to) and the press is NOT
        // consumed — Java's default chain finishes the activity.
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        assert!(!system_back(&mut app, &mut nav));
        assert!(nav.at_landing());
        assert!(
            app.snapshot_state()
                .status
                .contains("Nothing to go back to"),
            "the delegation still ran: {}",
            app.snapshot_state().status
        );

        // Drilled Local root: consumed, pops to the landing.
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();
        dispatch(&mut app, &mut nav, &cat, "mobile-open:volume:/mnt/sd-card");
        nav.sync_external("/mnt/sd-card");
        assert!(system_back(&mut app, &mut nav));
        assert!(nav.at_landing(), "a drilled root pops to the landing");

        // Library landing: consumed, switches back to Local.
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        assert!(system_back(&mut app, &mut nav));
        assert_eq!(nav.active, MobileTab::Local);

        // Library drill-in: consumed, pops the collection sentinel
        // and stays on the Library landing.
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:mobile-library-images",
        );
        assert!(system_back(&mut app, &mut nav));
        assert_eq!(nav.active, MobileTab::Library);
        assert!(nav.at_landing(), "the collection sentinel popped");

        // Recycle Bin sentinel: consumed, pops to the Local landing.
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        dispatch(&mut app, &mut nav, &cat, "mobile-open:trash");
        assert!(system_back(&mut app, &mut nav));
        assert_eq!(nav.active, MobileTab::Local);
        assert!(nav.at_landing(), "the trash sentinel popped");
    }

    fn library_item(
        name: &str,
        path: &str,
        size: Option<u64>,
        modified: Option<i64>,
        collection: LibraryCollection,
    ) -> LibraryItem {
        LibraryItem {
            path: String::from(path),
            name: String::from(name),
            size,
            modified,
            collection,
        }
    }

    /// Fake backend for the provider seam, mirroring how the listing
    /// tests fake their backends: the query path is exercised here
    /// with no JNI/MediaStore involvement.
    struct FakeLibraryProvider(Result<LibraryPage, VfsError>);

    impl LibraryProvider for FakeLibraryProvider {
        fn query(
            &self,
            _collection: LibraryCollection,
            _limit: usize,
            _cancel: &AtomicBool,
        ) -> Result<LibraryPage, VfsError> {
            self.0.clone()
        }
    }

    #[test]
    fn library_collection_keys_slugs_labels_and_trail_roundtrip() {
        use LibraryCollection::*;
        for (key, collection, slug, label) in [
            ("mobile-library-images", Images, "images", "Images"),
            ("mobile-library-audio", Audio, "audio", "Audio"),
            ("mobile-library-videos", Videos, "videos", "Videos"),
            (
                "mobile-library-documents",
                Documents,
                "documents",
                "Documents",
            ),
            ("mobile-library-new", Recent, "recent", "New files"),
        ] {
            assert_eq!(library_collection_for_key(key), Some(collection), "{key}");
            assert_eq!(library_key_for_collection(collection), key, "{key}");
            assert_eq!(library_collection_slug(collection), slug, "{key}");
            assert_eq!(library_label(collection), label, "{key}");
            assert_eq!(
                library_collection_for_trail(&library_trail_entry(collection)),
                Some(collection),
                "{key} trail sentinel must roundtrip"
            );
        }
        assert_eq!(library_collection_for_key("mobile-library-item:0"), None);
        assert_eq!(library_collection_for_trail("/storage/emulated/0"), None);
    }

    #[test]
    fn library_activation_decision_table_is_pure() {
        use LibraryCollection::*;
        for collection in [Images, Audio, Videos, Documents, Recent] {
            assert_eq!(
                library_activation_for(collection, Some(true)),
                LibraryActivation::Query(collection),
                "{collection:?} granted"
            );
            assert_eq!(
                library_activation_for(collection, Some(false)),
                LibraryActivation::NeedsPermission(collection),
                "{collection:?} denied"
            );
            assert_eq!(
                library_activation_for(collection, None),
                LibraryActivation::Query(collection),
                "{collection:?} unknown queries; a denied page still applies"
            );
        }
    }

    #[test]
    fn library_row_activation_drills_into_the_tab_slot() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");

        let root_before = app.snapshot_state().root;
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:mobile-library-images",
        );
        assert_eq!(nav.active, MobileTab::Library);
        assert!(!nav.at_landing(), "activation leaves the landing");
        assert_eq!(nav.library.trail, vec![String::from("library:images")]);
        assert_eq!(app.snapshot_state().status, "Loading Images");
        assert_eq!(
            app.snapshot_state().root,
            root_before,
            "activation must never set_root a collection sentinel"
        );

        // The same row key fired outside the Library tab (unreachable
        // in the UI) explains itself instead of pushing a sentinel
        // onto the Local trail.
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        dispatch(&mut app, &mut nav, &cat, "mobile-open:mobile-library-audio");
        assert_eq!(app.snapshot_state().status, "Audio is in the Library tab");
        assert!(nav.at_landing());
        assert!(nav.local.trail.is_empty());
    }

    #[test]
    fn library_needs_permission_records_an_error_state_not_empty() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");

        let mut cache = LibraryCache::new();
        activate_library_collection(
            &mut app,
            &mut nav,
            LibraryCollection::Images,
            Some(false),
            &mut cache,
        );
        assert_eq!(nav.library.trail, vec![String::from("library:images")]);
        assert_eq!(cache.collection, Some(LibraryCollection::Images));
        assert_eq!(cache.error, Some(LibraryQueryError::PermissionDenied));
        assert!(cache.items.is_empty());
        assert!(!library_needs_query(&cache, LibraryCollection::Images));
        assert_eq!(app.snapshot_state().status, "Images needs media permission");

        let view = library_view_for(&cache, LibraryCollection::Images);
        assert_eq!(
            library_status(LibraryCollection::Images, &view),
            "Images needs media permission",
            "the denied state must not read as an empty folder"
        );
        let empty = LibraryView {
            loading: false,
            error: None,
            items: Vec::new(),
            truncated: false,
        };
        assert_eq!(
            library_status(LibraryCollection::Images, &empty),
            "Images is empty"
        );

        // Once the async permission result reports the grant, the
        // denied page retries; while that retry is in flight the
        // view is loading, not still-denied.
        assert!(library_retry_after_grant(
            &cache,
            LibraryCollection::Images,
            Some(true)
        ));
        assert!(!library_retry_after_grant(
            &cache,
            LibraryCollection::Images,
            Some(false)
        ));
        assert!(!library_retry_after_grant(
            &cache,
            LibraryCollection::Images,
            None
        ));
        cache.in_flight = Some((9, LibraryCollection::Images));
        let retrying = library_view_for(&cache, LibraryCollection::Images);
        assert!(retrying.loading);
        assert_eq!(retrying.error, None);
        assert_eq!(
            library_status(LibraryCollection::Images, &retrying),
            "Loading Images"
        );
        cache.in_flight = None;

        // Granted/unknown permission marks the collection stale for
        // the worker query refresh spawns; recording the page covers
        // it again until the next activation.
        let mut cache = LibraryCache::new();
        activate_library_collection(
            &mut app,
            &mut nav,
            LibraryCollection::Audio,
            Some(true),
            &mut cache,
        );
        assert!(library_needs_query(&cache, LibraryCollection::Audio));
        cache.record_page(
            LibraryCollection::Audio,
            LibraryPage {
                items: vec![library_item(
                    "song.mp3",
                    "/storage/emulated/0/Music/song.mp3",
                    Some(10),
                    Some(1_700_000_000),
                    LibraryCollection::Audio,
                )],
                truncated: false,
                skipped_errors: 0,
            },
        );
        assert!(!library_needs_query(&cache, LibraryCollection::Audio));
    }

    #[test]
    fn library_fake_provider_page_denied_and_failed_paths() {
        use LibraryCollection::*;
        let page = LibraryPage {
            items: vec![
                library_item(
                    "cat.jpg",
                    "/storage/emulated/0/DCIM/cat.jpg",
                    Some(2048),
                    Some(1_700_000_000),
                    Images,
                ),
                library_item(
                    "dog.jpg",
                    "content://media/external/images/media/42",
                    None,
                    None,
                    Images,
                ),
            ],
            truncated: true,
            skipped_errors: 0,
        };
        let provider = FakeLibraryProvider(Ok(page.clone()));
        let result = query_with_provider(&provider, Images).expect("fake page");
        assert_eq!(result, page);

        let rows = rows_for_library_items(&result.items, &BTreeSet::new(), "");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name.as_str(), "cat.jpg");
        assert_eq!(
            rows[0].kind.as_str(),
            "/storage/emulated/0/DCIM/cat.jpg",
            "the path subline rides the middle column for library rows"
        );
        assert_eq!(rows[0].size.as_str(), "2.0 KB");
        assert!(
            rows[0].modified.contains("2023-11-14"),
            "dates render when present: '{}'",
            rows[0].modified
        );
        assert_eq!(rows[1].size.as_str(), "—", "unknown size is not zero");
        assert_eq!(rows[1].modified.as_str(), "—");

        let by_path = rows_for_library_items(&result.items, &BTreeSet::new(), "dcim");
        assert_eq!(by_path.len(), 1, "search filters by path as well as name");
        assert_eq!(by_path[0].name.as_str(), "cat.jpg");

        let mut cache = LibraryCache::new();
        cache.record_page(Images, page);
        let view = library_view_for(&cache, Images);
        assert_eq!(
            library_status(Images, &view),
            "Showing first 2 items",
            "a truncated page must say it is partial"
        );

        // PermissionDenied from the provider: the inner text (which
        // may carry a URI) never reaches the status.
        let denied = FakeLibraryProvider(Err(VfsError::PermissionDenied(String::from(
            "content://secret/1",
        ))));
        let error = query_with_provider(&denied, Images)
            .expect_err("denied query must surface as an error, not an empty page");
        assert_eq!(error, LibraryQueryError::PermissionDenied);
        let status = library_error_status(Images, &error);
        assert_eq!(status, "Images needs media permission");
        assert!(!status.contains("content://"), "{status}");

        let failed = FakeLibraryProvider(Err(VfsError::Io(String::from("disk gone"))));
        let error = query_with_provider(&failed, Audio).expect_err("failed query");
        assert_eq!(
            library_error_status(Audio, &error),
            "Cannot load Audio: I/O error: disk gone",
            "other errors name the collection"
        );
    }

    #[test]
    fn library_item_tap_opens_filesystem_paths_and_refuses_content_uris() {
        use LibraryCollection::*;
        let items = vec![
            library_item(
                "cat.jpg",
                "/storage/emulated/0/DCIM/cat.jpg",
                Some(2048),
                Some(1_700_000_000),
                Images,
            ),
            library_item(
                "dog.jpg",
                "content://media/external/images/media/42",
                None,
                None,
                Images,
            ),
            library_item("mystery.jpg", "", None, None, Images),
        ];
        assert_eq!(
            library_item_open_decision(&items[0]),
            LibraryItemOpen::Filesystem(String::from("/storage/emulated/0/DCIM/cat.jpg"))
        );

        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        nav.active = MobileTab::Library;
        nav.library.trail.push(String::from("library:images"));
        let root_before = app.snapshot_state().root;

        open_library_item_at(&mut app, &mut nav, &items, Some(Images), 1);
        assert_eq!(
            app.snapshot_state().root,
            root_before,
            "a content URI must not fake navigation into a listing"
        );
        assert_eq!(
            app.snapshot_state().status,
            "dog.jpg (content://media/external/images/media/42) cannot be opened yet"
        );

        open_library_item_at(&mut app, &mut nav, &items, Some(Images), 2);
        assert_eq!(app.snapshot_state().status, "mystery.jpg: not available");

        open_library_item_at(&mut app, &mut nav, &items, Some(Images), 9);
        assert_eq!(app.snapshot_state().status, "That item is not available");

        open_library_item_at(&mut app, &mut nav, &items, Some(Images), 0);
        assert_eq!(
            app.snapshot_state().root,
            "/storage/emulated/0/DCIM/cat.jpg",
            "filesystem paths go through the existing open path"
        );

        // Display indices address the search-filtered view.
        let visible = library_visible_items(&items, "dcim");
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].name, "cat.jpg");
    }

    #[test]
    fn library_back_chain_and_sync_guard_keep_the_sentinel_trail() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:mobile-library-images",
        );

        // Root churn behind the drill-in (anchor, item opens) must
        // never push filesystem paths onto the Library trail.
        nav.sync_external("/storage/emulated/0/DCIM/cat.jpg");
        assert_eq!(nav.library.trail, vec![String::from("library:images")]);

        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert!(nav.at_landing(), "back from a collection lands");
        assert_eq!(nav.active, MobileTab::Library);
        assert_eq!(app.snapshot_state().status, "Library");

        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert_eq!(nav.active, MobileTab::Local, "landing back goes to Local");
    }

    #[test]
    fn library_tab_preservation_keeps_landing_and_drill_selection() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");

        // Landing selection rides the existing TabSlot mechanism:
        // saved on switch-away, marked again by entry_rows.
        app.handle_action(GuiAction::Select(2));
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:local");
        assert_eq!(nav.library.selected, 2, "landing selection preserved");
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        let rows = entry_rows(MobileTab::Library, &cat, nav.library.selected, "");
        assert!(rows[2].selected, "the preserved row is marked again");
        assert!(!rows[0].selected);

        // Drill-in selection and trail survive a round-trip too.
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:mobile-library-videos",
        );
        app.handle_action(GuiAction::Select(3));
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:local");
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        assert_eq!(nav.library.trail, vec![String::from("library:videos")]);
        assert_eq!(app.selected(), 3, "drill selection restored, not reset");
        assert!(!nav.at_landing());
    }

    fn fixture_app(package: &str, label: &str) -> InstalledApp {
        InstalledApp {
            package: String::from(package),
            label: String::from(label),
            data_rel: format!("Android/data/{package}"),
        }
    }

    fn fixture_system(label: &str, path: &str, state: SystemEntryState) -> SystemEntry {
        SystemEntry {
            label: String::from(label),
            path: String::from(path),
            state,
        }
    }

    #[test]
    fn app_rows_seed_and_activation_decisions_are_pure() {
        let apps = vec![
            fixture_app("com.example.alpha", "Alpha"),
            fixture_app("org.other.beta", "Beta"),
        ];
        let rows = app_entry_rows(&apps, "", 1);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label.as_str(), "Alpha");
        assert_eq!(
            rows[0].detail_text.as_str(),
            "com.example.alpha",
            "the package is the subline"
        );
        assert_eq!(rows[0].id_key.as_str(), "mobile-app:com.example.alpha");
        assert!(rows[1].selected, "the preserved selection is marked");
        let by_package = app_entry_rows(&apps, "org.other", 0);
        assert_eq!(by_package.len(), 1, "search filters by package too");
        assert_eq!(by_package[0].label.as_str(), "Beta");

        let alpha = &apps[0];
        assert_eq!(
            app_seed_path("/storage/emulated/0/", alpha),
            "/storage/emulated/0/Android/data/com.example.alpha"
        );
        assert_eq!(
            app_activation_for(alpha, Some("/storage/emulated/0"), true),
            AppActivation::OpenPath(String::from(
                "/storage/emulated/0/Android/data/com.example.alpha"
            )),
            "a held read grant opens the seeded path"
        );
        assert_eq!(
            app_activation_for(alpha, Some("/storage/emulated/0"), false),
            AppActivation::RequestGrant {
                label: String::from("Alpha"),
                seed: String::from("/storage/emulated/0/Android/data/com.example.alpha"),
            },
            "no grant seeds the picker at the app folder"
        );
        assert_eq!(
            app_activation_for(alpha, None, true),
            AppActivation::NoPrimaryPath {
                label: String::from("Alpha")
            },
            "no primary path means no honest seed is invented"
        );
    }

    #[test]
    fn app_tap_granted_opens_the_seed_and_back_returns_to_the_list() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let mut cat = fixture_catalogue();
        cat.apps = vec![fixture_app("com.example.alpha", "Alpha")];

        dispatch(&mut app, &mut nav, &cat, "mobile-open:mobile-apps");
        assert_eq!(nav.local.trail, vec![String::from("apps")]);
        assert_eq!(app.snapshot_state().status, "Apps");
        assert!(!nav.at_landing());

        let entry = cat.apps[0].clone();
        activate_installed_app(&mut app, &mut nav, &cat, &entry, true);
        let seed = "/storage/emulated/0/Android/data/com.example.alpha";
        assert_eq!(app.snapshot_state().root, seed);
        assert_eq!(
            nav.local.trail,
            vec![String::from("apps"), String::from(seed)]
        );

        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert_eq!(
            nav.local.trail,
            vec![String::from("apps")],
            "back from the opened app returns to the Apps list"
        );
        assert_eq!(app.snapshot_state().status, "Apps");
        assert_eq!(
            app.snapshot_state().root,
            seed,
            "the sentinel is a view, never set as the root"
        );

        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert!(nav.at_landing(), "back from the list lands on Local");
        assert_eq!(app.snapshot_state().root, "/app-files");
        nav.sync_external("/app-files");
        assert!(nav.at_landing(), "the anchor reset is not re-pushed");
    }

    #[test]
    fn app_tap_without_a_grant_reports_the_missing_access() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let mut cat = fixture_catalogue();
        cat.apps = vec![fixture_app("com.example.alpha", "Alpha")];
        dispatch(&mut app, &mut nav, &cat, "mobile-open:mobile-apps");
        let root_before = app.snapshot_state().root;

        // Host activation: no facade is installed, so the seeded
        // grant request cannot launch and the tap explains itself
        // instead of navigating or pretending access was granted.
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:mobile-app:com.example.alpha",
        );
        assert_eq!(app.snapshot_state().status, "Alpha needs access granted");
        assert_eq!(app.snapshot_state().root, root_before);
        assert_eq!(nav.local.trail, vec![String::from("apps")]);

        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:mobile-app:com.example.missing",
        );
        assert_eq!(app.snapshot_state().status, "That item is not available");
    }

    #[test]
    fn system_rows_states_and_tap_routing_are_honest() {
        let entries = vec![
            fixture_system("System", "/system", SystemEntryState::Ready),
            fixture_system("Internal data", "/data/system", SystemEntryState::Denied),
            fixture_system("Vendor", "/vendor/firmware", SystemEntryState::Missing),
        ];
        let rows = system_entry_rows(&entries, "", 0);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].detail_text.as_str(), "/system · Ready");
        assert_eq!(rows[1].detail_text.as_str(), "/data/system · Access denied");
        assert_eq!(rows[2].id_key.as_str(), "mobile-system-entry:2");
        assert_eq!(
            system_activation_for(&entries[0]),
            SystemActivation::OpenPath(String::from("/system"))
        );
        assert_eq!(
            system_activation_for(&entries[1]),
            SystemActivation::Denied {
                label: String::from("Internal data")
            }
        );
        assert_eq!(
            system_activation_for(&entries[2]),
            SystemActivation::Missing {
                label: String::from("Vendor")
            }
        );

        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let mut cat = fixture_catalogue();
        cat.system = entries;
        dispatch(&mut app, &mut nav, &cat, "mobile-open:mobile-system");
        assert_eq!(nav.local.trail, vec![String::from("system")]);
        assert_eq!(app.snapshot_state().status, "System");

        // Denied and missing rows explain themselves without moving.
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:mobile-system-entry:1",
        );
        assert_eq!(app.snapshot_state().status, "Internal data: access denied");
        assert_eq!(app.snapshot_state().root, "/");
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:mobile-system-entry:2",
        );
        assert_eq!(app.snapshot_state().status, "Vendor: not found");
        assert_eq!(nav.local.trail, vec![String::from("system")]);

        // Ready rows take the ordinary open-by-path route; back
        // returns to the System list, not to a sentinel root.
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:mobile-system-entry:0",
        );
        assert_eq!(app.snapshot_state().root, "/system");
        assert_eq!(
            nav.local.trail,
            vec![String::from("system"), String::from("/system")]
        );
        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert_eq!(nav.local.trail, vec![String::from("system")]);
        assert_eq!(app.snapshot_state().status, "System");

        // Display indices address the search-filtered view.
        app.handle_action(GuiAction::Search(String::from("vendor")));
        assert_eq!(system_visible_entries(&cat.system, "vendor").len(), 1);
        activate_system_entry_at(&mut app, &mut nav, &cat, 0);
        assert_eq!(app.snapshot_state().status, "Vendor: not found");
    }

    #[test]
    fn local_sentinel_survives_a_tab_round_trip() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();
        dispatch(&mut app, &mut nav, &cat, "mobile-open:mobile-apps");

        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        assert_eq!(nav.active, MobileTab::Library);
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:local");
        assert_eq!(nav.active, MobileTab::Local);
        assert_eq!(nav.local.trail, vec![String::from("apps")]);
        assert_eq!(app.snapshot_state().status, "Apps");
        assert_eq!(
            app.snapshot_state().root,
            "/",
            "restoring the sentinel never sets it as the root"
        );
    }

    #[test]
    fn network_locations_list_and_activate_per_scheme() {
        let mut cat = fixture_catalogue();
        cat.roots.push(fixture_entry(
            RootId::NetworkLocation {
                uri: String::from("file:///srv/shared"),
            },
            "Shared",
            Some("/srv/shared"),
            RootAvailability::Ready,
        ));
        cat.roots.push(fixture_entry(
            RootId::NetworkLocation {
                uri: String::from("smb://server/share"),
            },
            "Studio NAS",
            None,
            RootAvailability::UnsupportedProtocol,
        ));

        let rows = entry_rows(MobileTab::Network, &cat, 0, "");
        assert_eq!(rows.len(), 3, "singleton plus the two saved locations");
        assert_eq!(rows[0].label.as_str(), "Network");
        assert_eq!(rows[0].detail_text.as_str(), "Not available yet");
        assert_eq!(rows[1].label.as_str(), "Shared");
        assert_eq!(
            rows[1].detail_text.as_str(),
            "file:///srv/shared",
            "the URI is the location row subline"
        );
        assert_eq!(rows[1].glyph.as_str(), "◎");
        assert_eq!(rows[1].id_key.as_str(), "network:file:///srv/shared");
        assert_eq!(rows[2].detail_text.as_str(), "smb://server/share");

        // file:// Ready opens its resolved local path in one tap.
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:network");
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:network:file:///srv/shared",
        );
        assert_eq!(app.snapshot_state().root, "/srv/shared");
        assert_eq!(nav.network.trail, vec![String::from("/srv/shared")]);

        // An unsupported scheme quotes core's denial reason and
        // stays on the destination; no protocol client is contacted.
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:network");
        dispatch(
            &mut app,
            &mut nav,
            &cat,
            "mobile-open:network:smb://server/share",
        );
        assert_eq!(
            app.snapshot_state().status,
            "Studio NAS: unsupported protocol"
        );
        assert_eq!(app.snapshot_state().root, "/");
        assert!(
            nav.at_landing(),
            "an unsupported location must not navigate"
        );

        // The singleton keeps its existing status-only behaviour.
        dispatch(&mut app, &mut nav, &cat, "mobile-open:network");
        assert_eq!(app.snapshot_state().status, "Network is not available yet");
    }

    fn staged_trash_item(name: &str) -> MobileTrashItem {
        MobileTrashItem::Staged {
            stage_id: String::from("stage-1-alpha"),
            name: String::from(name),
            origin_uri: String::from(
                "content://com.example.documents/document/primary%3APictures%2Fcat.jpg",
            ),
            deleted_at: Some(1_700_000_000),
            size: Some(2048),
        }
    }

    fn media_trash_item(name: &str) -> MobileTrashItem {
        MobileTrashItem::Media {
            uri: String::from("content://media/external/images/media/42"),
            path: Some(String::from("/storage/emulated/0/DCIM/dog.jpg")),
            name: String::from(name),
            size: 4096,
            modified: Some(1_700_100_000),
        }
    }

    /// Direct-construction listing (order kept as given, unlike
    /// `assemble`'s newest-first merge) for decision tests.
    fn trash_listing_with(items: Vec<MobileTrashItem>) -> MobileTrashListing {
        MobileTrashListing {
            items,
            staged_available: true,
            media_available: true,
        }
    }

    #[test]
    fn trash_sentinel_drills_backs_out_and_survives_a_tab_round_trip() {
        assert_eq!(LocalSentinel::Trash.trail_entry(), "trash");
        assert_eq!(LocalSentinel::Trash.label(), "Recycle Bin");
        assert_eq!(
            local_sentinel_for_trail("trash"),
            Some(LocalSentinel::Trash)
        );
        assert_eq!(local_sentinel_for_trail("trashbin"), None);

        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();
        let root_before = app.snapshot_state().root;

        dispatch(&mut app, &mut nav, &cat, "mobile-open:trash");
        assert_eq!(nav.active, MobileTab::Local);
        assert_eq!(nav.local.trail, vec![String::from("trash")]);
        assert!(!nav.at_landing(), "activation leaves the landing");
        assert_eq!(app.snapshot_state().status, "Loading Recycle Bin");
        assert_eq!(
            app.snapshot_state().root,
            root_before,
            "activation must never set_root the trash sentinel"
        );

        // Root churn behind the drill-in must never push a
        // filesystem path over the sentinel (the Library guard).
        nav.sync_external("/storage/emulated/0/DCIM/cat.jpg");
        assert_eq!(nav.local.trail, vec![String::from("trash")]);

        // Back pops the sentinel to the Local landing (existing
        // tab_back chain), resetting to the anchor.
        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert!(nav.at_landing(), "back from the bin lands");
        assert_eq!(app.snapshot_state().status, "Local");
        assert_eq!(app.snapshot_state().root, "/app-files");
        nav.sync_external("/app-files");
        assert!(nav.at_landing(), "the anchor reset is not re-pushed");

        // The drill-in (trail + honest loading status, no listing
        // has landed in tests) survives a tab round-trip.
        dispatch(&mut app, &mut nav, &cat, "mobile-open:trash");
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:local");
        assert_eq!(nav.active, MobileTab::Local);
        assert_eq!(nav.local.trail, vec![String::from("trash")]);
        assert_eq!(app.snapshot_state().status, "Loading Recycle Bin");
        dispatch(&mut app, &mut nav, &cat, "mobile-back");
        assert!(nav.at_landing());

        // The same row key fired outside the Local tab (unreachable
        // in the UI) explains itself instead of pushing a sentinel
        // onto another tab's trail.
        dispatch(&mut app, &mut nav, &cat, "mobile-tab:library");
        dispatch(&mut app, &mut nav, &cat, "mobile-open:trash");
        assert_eq!(
            app.snapshot_state().status,
            "Recycle Bin is in the Local tab"
        );
        assert!(nav.library.trail.is_empty());
    }

    #[test]
    fn trash_view_states_are_distinct_and_never_leak_uris() {
        let mut cache = TrashCache::new();
        let view = trash_view_for(&cache);
        assert_eq!(view.state, TrashViewState::Loading);
        assert!(view.loading);
        assert_eq!(trash_status(&view), "Loading Recycle Bin");
        assert!(trash_needs_query(&cache), "no listing yet must fetch");

        cache.record_listing(MobileTrashListing::assemble(Some(vec![]), Some(vec![])));
        let view = trash_view_for(&cache);
        assert_eq!(view.state, TrashViewState::Empty);
        assert_eq!(trash_status(&view), "Recycle Bin is empty");
        assert!(!trash_needs_query(&cache));

        // Neither source available: unavailable, never empty.
        cache.record_listing(MobileTrashListing::unavailable());
        let view = trash_view_for(&cache);
        assert_eq!(view.state, TrashViewState::Unavailable);
        assert_eq!(trash_status(&view), "Recycle Bin is not available");

        // Partial: staged unavailable, media items still list.
        cache.record_listing(MobileTrashListing::assemble(
            None,
            Some(vec![media_trash_item("dog.jpg")]),
        ));
        let view = trash_view_for(&cache);
        assert_eq!(view.state, TrashViewState::PartialStagedUnavailable);
        let status = trash_status(&view);
        assert_eq!(status, "Recycle Bin: staged files could not be listed");
        assert!(!status.contains("content://"), "{status}");
        assert!(!status.contains("dog.jpg"), "{status}");

        // Partial: media unavailable, staged items still list.
        cache.record_listing(MobileTrashListing::assemble(
            Some(vec![staged_trash_item("cat.jpg")]),
            None,
        ));
        let view = trash_view_for(&cache);
        assert_eq!(view.state, TrashViewState::PartialMediaUnavailable);
        assert_eq!(
            trash_status(&view),
            "Recycle Bin: media files could not be listed"
        );

        cache.record_listing(trash_listing_with(vec![
            staged_trash_item("cat.jpg"),
            media_trash_item("dog.jpg"),
        ]));
        let view = trash_view_for(&cache);
        assert_eq!(view.state, TrashViewState::Ready);
        assert_eq!(trash_status(&view), "Ready");

        // A re-list in flight reads as loading, like the library
        // retry (the cached page supersedes nothing yet).
        cache.in_flight = Some(9);
        let view = trash_view_for(&cache);
        assert!(view.loading);
        assert_eq!(trash_status(&view), "Loading Recycle Bin");
        assert!(!trash_needs_query(&cache), "single flight");
        cache.in_flight = None;
        cache.stale = true;
        assert!(trash_needs_query(&cache), "stale must re-list");
    }

    #[test]
    fn trash_origin_detail_filter_and_row_projection() {
        assert_eq!(
            origin_document_name(
                "content://com.android.providers.media.documents/document/primary%3APictures%2Fcat.jpg"
            )
            .as_deref(),
            Some("cat.jpg")
        );
        assert_eq!(
            origin_document_name("content://x/document/primary%3Acat.jpg").as_deref(),
            Some("cat.jpg")
        );
        assert_eq!(
            origin_document_name("content://x/tree/primary%3ADownload%2Fnotes.txt").as_deref(),
            Some("notes.txt")
        );
        assert_eq!(
            origin_document_name("content://x/document/name%20with%20spaces.txt").as_deref(),
            Some("name with spaces.txt")
        );
        assert_eq!(origin_document_name(""), None);
        assert_eq!(origin_document_name("content://x/document/%zz"), None);

        // Staged subline: parsed origin name, else the kind label.
        assert_eq!(trash_item_detail(&staged_trash_item("cat.jpg")), "cat.jpg");
        let mut bare = staged_trash_item("mystery.bin");
        if let MobileTrashItem::Staged { origin_uri, .. } = &mut bare {
            origin_uri.clear();
        }
        assert_eq!(trash_item_detail(&bare), "Staged file");

        // Media subline: DATA path, else the URI.
        assert_eq!(
            trash_item_detail(&media_trash_item("dog.jpg")),
            "/storage/emulated/0/DCIM/dog.jpg"
        );
        let mut uri_only = media_trash_item("dog.jpg");
        if let MobileTrashItem::Media { path, .. } = &mut uri_only {
            *path = None;
        }
        assert_eq!(
            trash_item_detail(&uri_only),
            "content://media/external/images/media/42"
        );

        let listing = trash_listing_with(vec![
            staged_trash_item("cat.jpg"),
            media_trash_item("dog.jpg"),
            bare,
        ]);
        let armed = TrashArm::DiscardStaged(String::from("stage-1-alpha"));
        let rows = rows_for_trash_items(&listing.items, &listing, Some(&armed), 0);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].name.as_str(), "cat.jpg");
        assert_eq!(rows[0].detail.as_str(), "cat.jpg");
        assert!(
            rows[0].deleted.contains("2023-11-14"),
            "deleted dates render when present: '{}'",
            rows[0].deleted
        );
        assert_eq!(rows[0].size.as_str(), "2.0 KB");
        assert!(rows[0].staged && rows[0].can_restore && rows[0].can_discard);
        assert!(!rows[0].can_delete);
        assert!(rows[0].discard_armed, "the armed row relabels");
        assert!(rows[0].selected);
        assert!(!rows[1].selected);
        assert_eq!(rows[1].detail.as_str(), "/storage/emulated/0/DCIM/dog.jpg");
        assert_eq!(rows[1].size.as_str(), "4.0 KB");
        assert!(rows[1].can_restore && rows[1].can_delete && !rows[1].can_discard);
        assert!(!rows[1].staged && !rows[1].delete_armed);
        // Unknown date/size for the bare staged item render as the
        // em dash, never a fabricated zero. (Its fixture carries a
        // date/size, so clear them first via a fresh item.)
        let mut unknown = staged_trash_item("unknown.bin");
        if let MobileTrashItem::Staged {
            deleted_at, size, ..
        } = &mut unknown
        {
            *deleted_at = None;
            *size = None;
        }
        let unknown_rows = rows_for_trash_items(&[unknown], &listing, None, 0);
        assert_eq!(unknown_rows[0].deleted.as_str(), "—");
        assert_eq!(unknown_rows[0].size.as_str(), "—");

        // Search filters by name or subline, case-insensitively.
        let by_name = trash_visible_items(&listing.items, "CAT");
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].name(), "cat.jpg");
        let by_subline = trash_visible_items(&listing.items, "dcim");
        assert_eq!(by_subline.len(), 1);
        assert_eq!(by_subline[0].name(), "dog.jpg");
    }

    #[test]
    fn trash_action_decisions_by_kind_availability_and_arm() {
        let staged = staged_trash_item("cat.jpg");
        let media = media_trash_item("dog.jpg");
        let listing = trash_listing_with(vec![staged.clone(), media.clone()]);
        let items = listing.items.clone();
        let discard_arm = TrashArm::DiscardStaged(String::from("stage-1-alpha"));
        let delete_arm =
            TrashArm::DeleteMedia(String::from("content://media/external/images/media/42"));

        assert_eq!(
            trash_action_decision(&items, &listing, None, TrashRowAction::Restore, 0),
            TrashActionDecision::RunStaged(TrashMutation::Restore {
                stage_id: String::from("stage-1-alpha"),
                name: String::from("cat.jpg"),
            })
        );
        assert_eq!(
            trash_action_decision(&items, &listing, None, TrashRowAction::Discard, 0),
            TrashActionDecision::Arm(discard_arm.clone())
        );
        assert_eq!(
            trash_action_decision(
                &items,
                &listing,
                Some(&discard_arm),
                TrashRowAction::Discard,
                0
            ),
            TrashActionDecision::RunStaged(TrashMutation::Discard {
                stage_id: String::from("stage-1-alpha"),
                name: String::from("cat.jpg"),
            })
        );
        assert_eq!(
            trash_action_decision(&items, &listing, None, TrashRowAction::Delete, 0),
            TrashActionDecision::Unavailable,
            "staged items have no media delete"
        );

        let uris = vec![String::from("content://media/external/images/media/42")];
        assert!(crate::seams::consent_uris_csv(&uris).is_some());
        assert_eq!(
            trash_action_decision(&items, &listing, None, TrashRowAction::Restore, 1),
            TrashActionDecision::LaunchConsent {
                kind: crate::seams::CONSENT_RESTORE,
                uris: uris.clone(),
            }
        );
        assert_eq!(
            trash_action_decision(&items, &listing, None, TrashRowAction::Discard, 1),
            TrashActionDecision::Unavailable,
            "media items are already trashed: no discard"
        );
        assert_eq!(
            trash_action_decision(&items, &listing, None, TrashRowAction::Delete, 1),
            TrashActionDecision::Arm(delete_arm.clone())
        );
        assert_eq!(
            trash_action_decision(
                &items,
                &listing,
                Some(&delete_arm),
                TrashRowAction::Delete,
                1
            ),
            TrashActionDecision::LaunchConsent {
                kind: crate::seams::CONSENT_DELETE,
                uris,
            }
        );

        // An item from an unavailable source offers nothing.
        let staged_down = MobileTrashListing {
            items: items.clone(),
            staged_available: false,
            media_available: true,
        };
        assert_eq!(
            trash_action_decision(
                &staged_down.items.clone(),
                &staged_down,
                None,
                TrashRowAction::Restore,
                0
            ),
            TrashActionDecision::Unavailable
        );
        assert_eq!(
            trash_action_decision(
                &staged_down.items.clone(),
                &staged_down,
                None,
                TrashRowAction::Restore,
                1
            ),
            TrashActionDecision::LaunchConsent {
                kind: crate::seams::CONSENT_RESTORE,
                uris: vec![String::from("content://media/external/images/media/42")],
            },
            "the available source still acts"
        );

        // Consent-batch validation refuses non-content:// and
        // comma-carrying URIs in the decision itself.
        let mut bad_uri = media.clone();
        if let MobileTrashItem::Media { uri, .. } = &mut bad_uri {
            *uri = String::from("https://example.invalid/x");
        }
        let bad_listing = trash_listing_with(vec![bad_uri.clone()]);
        assert_eq!(
            trash_action_decision(
                &bad_listing.items,
                &bad_listing,
                None,
                TrashRowAction::Restore,
                0
            ),
            TrashActionDecision::Unavailable
        );
        if let MobileTrashItem::Media { uri, .. } = &mut bad_uri {
            *uri = String::from("content://media/a,b");
        }
        let bad_listing = trash_listing_with(vec![bad_uri]);
        assert_eq!(
            trash_action_decision(
                &bad_listing.items,
                &bad_listing,
                None,
                TrashRowAction::Delete,
                0
            ),
            TrashActionDecision::Unavailable
        );

        // A malformed stage id can never act.
        let mut bad_stage = staged.clone();
        if let MobileTrashItem::Staged { stage_id, .. } = &mut bad_stage {
            *stage_id = String::from("../evil");
        }
        let bad_listing = trash_listing_with(vec![bad_stage]);
        assert_eq!(
            trash_action_decision(
                &bad_listing.items,
                &bad_listing,
                None,
                TrashRowAction::Restore,
                0
            ),
            TrashActionDecision::Unavailable
        );

        // Out-of-range display indices refuse cleanly.
        assert_eq!(
            trash_action_decision(&items, &listing, None, TrashRowAction::Restore, 9),
            TrashActionDecision::Unavailable
        );

        // Header empty-staged: offered only with staged items from
        // an available staged source; two-step like Discard.
        assert_eq!(
            trash_empty_staged_decision(&listing, None),
            TrashActionDecision::Arm(TrashArm::EmptyStaged)
        );
        assert_eq!(
            trash_empty_staged_decision(&listing, Some(&TrashArm::EmptyStaged)),
            TrashActionDecision::RunStaged(TrashMutation::Empty)
        );
        let media_only = trash_listing_with(vec![media]);
        assert_eq!(
            trash_empty_staged_decision(&media_only, None),
            TrashActionDecision::Unavailable
        );
        assert_eq!(
            trash_empty_staged_decision(&staged_down, None),
            TrashActionDecision::Unavailable
        );
    }

    #[test]
    fn trash_two_step_activation_arms_then_records_the_mutation() {
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        nav.local.trail.push(String::from("trash"));
        let mut cache = TrashCache::new();
        cache.listing = Some(trash_listing_with(vec![
            staged_trash_item("cat.jpg"),
            media_trash_item("dog.jpg"),
        ]));

        // First Discard tap arms only.
        activate_trash_row(&mut app, &mut nav, &mut cache, TrashRowAction::Discard, 0);
        assert_eq!(
            cache.armed,
            Some(TrashArm::DiscardStaged(String::from("stage-1-alpha")))
        );
        assert_eq!(cache.pending_op, None);
        assert_eq!(app.snapshot_state().status, "Tap again to confirm");

        // Second tap records the staged mutation for the worker
        // `refresh` spawns (dispatch itself never blocks on it).
        activate_trash_row(&mut app, &mut nav, &mut cache, TrashRowAction::Discard, 0);
        assert_eq!(cache.armed, None);
        assert_eq!(
            cache.pending_op,
            Some(TrashMutation::Discard {
                stage_id: String::from("stage-1-alpha"),
                name: String::from("cat.jpg"),
            })
        );
        assert_eq!(app.snapshot_state().status, "Deleting cat.jpg…");
        cache.pending_op = None; // the `refresh` spawn took it

        // Arming a different destructive action disarms the first.
        activate_trash_row(&mut app, &mut nav, &mut cache, TrashRowAction::Discard, 0);
        activate_trash_row(&mut app, &mut nav, &mut cache, TrashRowAction::Delete, 1);
        assert_eq!(
            cache.armed,
            Some(TrashArm::DeleteMedia(String::from(
                "content://media/external/images/media/42"
            )))
        );

        // Second Delete tap launches the consent dialog; on this
        // host there is no facade, so the launch honestly fails
        // and the arm clears either way.
        activate_trash_row(&mut app, &mut nav, &mut cache, TrashRowAction::Delete, 1);
        assert_eq!(cache.armed, None);
        assert_eq!(cache.pending_op, None);
        assert_eq!(
            app.snapshot_state().status,
            "Cannot start the system confirmation"
        );

        // Media Restore launches immediately (no arm: the system
        // dialog is its confirmation) — same honest host failure.
        activate_trash_row(&mut app, &mut nav, &mut cache, TrashRowAction::Restore, 1);
        assert_eq!(
            app.snapshot_state().status,
            "Cannot start the system confirmation"
        );

        // Staged Restore records its mutation at once.
        activate_trash_row(&mut app, &mut nav, &mut cache, TrashRowAction::Restore, 0);
        assert_eq!(
            cache.pending_op,
            Some(TrashMutation::Restore {
                stage_id: String::from("stage-1-alpha"),
                name: String::from("cat.jpg"),
            })
        );
        assert_eq!(app.snapshot_state().status, "Restoring cat.jpg…");
        cache.pending_op = None;

        // Header empty-staged is two-step too.
        activate_trash_empty_staged(&mut app, &mut nav, &mut cache);
        assert_eq!(cache.armed, Some(TrashArm::EmptyStaged));
        assert_eq!(app.snapshot_state().status, "Tap again to confirm");
        activate_trash_empty_staged(&mut app, &mut nav, &mut cache);
        assert_eq!(cache.pending_op, Some(TrashMutation::Empty));
        assert_eq!(app.snapshot_state().status, "Emptying staged files…");

        // With no staged items the header action refuses.
        cache.listing = Some(MobileTrashListing::assemble(
            Some(vec![]),
            Some(vec![media_trash_item("dog.jpg")]),
        ));
        cache.armed = None;
        cache.pending_op = None;
        activate_trash_empty_staged(&mut app, &mut nav, &mut cache);
        assert_eq!(app.snapshot_state().status, "That item is not available");
        assert_eq!(cache.pending_op, None);

        // Outside the drill-in the row handler explains itself.
        nav.active = MobileTab::Library;
        activate_trash_row(&mut app, &mut nav, &mut cache, TrashRowAction::Restore, 0);
        assert_eq!(app.snapshot_state().status, "That item is not available");
    }

    #[test]
    fn trash_consent_outcomes_relist_only_on_trash_kind_success() {
        for (kind, success, expected) in [
            ("trash", true, true),
            ("restore", true, true),
            ("delete", true, true),
            ("trash", false, false),
            ("restore", false, false),
            ("delete", false, false),
            ("bogus", true, false),
            ("", true, false),
        ] {
            assert_eq!(
                trash_consent_relist_needed(kind, success),
                expected,
                "{kind}/{success}"
            );
        }

        let mut cache = TrashCache::new();
        cache.armed = Some(TrashArm::EmptyStaged);
        note_trash_consent_in(&mut cache, "restore", true);
        assert_eq!(cache.armed, None, "any trash-kind outcome disarms");
        assert!(cache.stale, "a success marks the listing stale");

        cache.armed = Some(TrashArm::DeleteMedia(String::from(
            "content://media/external/images/media/42",
        )));
        cache.stale = false;
        note_trash_consent_in(&mut cache, "delete", false);
        assert_eq!(cache.armed, None);
        assert!(!cache.stale, "a cancellation changes nothing");

        cache.armed = Some(TrashArm::EmptyStaged);
        note_trash_consent_in(&mut cache, "bogus", true);
        assert_eq!(
            cache.armed,
            Some(TrashArm::EmptyStaged),
            "unknown kinds touch nothing"
        );
        assert!(!cache.stale);
    }

    /// Fake staged-mutation operator for the seam, mirroring the
    /// fake library provider: records each call by method and id
    /// with no JNI/facade involvement.
    struct FakeTrashOperator {
        restore: bool,
        discard: bool,
        empty: bool,
        calls: std::cell::RefCell<Vec<String>>,
    }

    impl TrashOperator for FakeTrashOperator {
        fn restore_staged(&self, stage_id: &str) -> bool {
            self.calls.borrow_mut().push(format!("restore:{stage_id}"));
            self.restore
        }

        fn discard_staged(&self, stage_id: &str) -> bool {
            self.calls.borrow_mut().push(format!("discard:{stage_id}"));
            self.discard
        }

        fn empty_staged(&self) -> bool {
            self.calls.borrow_mut().push(String::from("empty"));
            self.empty
        }
    }

    #[test]
    fn trash_fake_listing_and_mutation_operator_seams() {
        let listing = trash_listing_with(vec![staged_trash_item("cat.jpg")]);
        let fetched = run_trash_listing_with(|| listing.clone());
        assert_eq!(fetched, listing);
        assert_eq!(
            run_trash_listing_with(run_trash_listing),
            MobileTrashListing::unavailable(),
            "the host seam honestly answers unavailable (no JNI here)"
        );

        let operator = FakeTrashOperator {
            restore: true,
            discard: false,
            empty: true,
            calls: std::cell::RefCell::new(Vec::new()),
        };
        let restore = TrashMutation::Restore {
            stage_id: String::from("stage-1-alpha"),
            name: String::from("cat.jpg"),
        };
        assert!(run_trash_mutation_with(&operator, &restore));
        let discard = TrashMutation::Discard {
            stage_id: String::from("stage-1-alpha"),
            name: String::from("cat.jpg"),
        };
        assert!(!run_trash_mutation_with(&operator, &discard));
        assert!(run_trash_mutation_with(
            &operator,
            &TrashMutation::Empty
        ));
        assert_eq!(
            operator.calls.borrow().clone(),
            vec![
                String::from("restore:stage-1-alpha"),
                String::from("discard:stage-1-alpha"),
                String::from("empty"),
            ]
        );

        // Honest completion sentences for both outcomes.
        assert_eq!(trash_mutation_status(&restore, true), "Restored cat.jpg");
        assert_eq!(
            trash_mutation_status(&restore, false),
            "cat.jpg could not be restored"
        );
        assert_eq!(
            trash_mutation_status(&discard, true),
            "Permanently deleted cat.jpg"
        );
        assert_eq!(
            trash_mutation_status(&discard, false),
            "cat.jpg could not be permanently deleted"
        );
        assert_eq!(
            trash_mutation_status(&TrashMutation::Empty, true),
            "Staged files emptied"
        );
        assert_eq!(
            trash_mutation_status(&TrashMutation::Empty, false),
            "Staged files could not be emptied"
        );
    }

    #[test]
    fn trash_dispatch_row_commands_route_and_guard() {
        // The dispatch prefixes reach the row handler; with no
        // listing landed (tests never spawn the worker) every row
        // action refuses honestly instead of acting blind.
        let mut app = GuiApp::new().unwrap();
        let mut nav = test_nav();
        let cat = fixture_catalogue();

        dispatch(&mut app, &mut nav, &cat, "mobile-trash-restore:0");
        assert_eq!(app.snapshot_state().status, "That item is not available");

        dispatch(&mut app, &mut nav, &cat, "mobile-open:trash");
        for command in [
            "mobile-trash-restore:0",
            "mobile-trash-discard:0",
            "mobile-trash-delete:0",
            "mobile-trash-empty-staged",
        ] {
            dispatch(&mut app, &mut nav, &cat, command);
            assert_eq!(
                app.snapshot_state().status,
                "That item is not available",
                "{command} must refuse without a listing"
            );
            assert_eq!(nav.local.trail, vec![String::from("trash")]);
        }
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn host_library_query_stub_returns_an_empty_page() {
        // No JNI exists on host targets: the provider's host stub
        // answers an honest empty page (never a fabricated listing,
        // never a permission claim). The denied path itself is
        // covered above through the fake provider.
        let page = run_library_query(LibraryCollection::Images)
            .expect("the host stub must produce a page, not an error");
        assert!(page.items.is_empty());
        assert!(!page.truncated);
    }
}
