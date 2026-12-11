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
use sovera_core::{Entry, EntryKind};
use sovera_gui::{ExtView, GuiAction, GuiApp, GuiError, GuiSnapshot, theme_tokens};
use sovera_vfs::VfsBackend;

use crate::{ExtensionRow, FileRow, MobileWindow, SoveraTheme};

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
            apply_listing_result(&handler_weak, &handler_controller, generation);
        }) {
            eprintln!("sovera-gui-android: listing wake-up failed: {error}");
        }
    });
}

/// UI-thread completion handler for one listing generation.
fn apply_listing_result(
    weak: &slint::Weak<MobileWindow>,
    controller: &Arc<Mutex<GuiApp>>,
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
    {
        let status = listing_status(&app.snapshot_state().root, error);
        eprintln!("sovera-gui-android: {status}");
        app.set_status(status);
    }
    let _ = apply_cached_mobile(&ui, &mut app);
    if let Some(next) = pending {
        spawn_listing_request(next, controller, weak);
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
    #[cfg(target_os = "android")]
    let _command_pump = start_command_pump(&ui, Arc::clone(&controller), bridge, commands);

    {
        let mut guard = controller
            .lock()
            .map_err(|_| GuiError::Io(std::io::Error::other("GUI state lock poisoned")))?;
        refresh(&ui, &mut guard, &controller)?;
    }
    wire_callbacks(&ui, Arc::clone(&controller));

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
                let _ = refresh(&ui, &mut app, &controller);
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
) -> Result<(), GuiError> {
    apply_cached_mobile(ui, app)?;
    let root = app.snapshot_state().root;
    let needs = {
        let guard = lock_listing_cache();
        guard.root.as_deref() != Some(root.as_str()) || guard.error.is_some()
    };
    if needs {
        spawn_listing_request(root, controller, &ui.as_weak());
    }
    Ok(())
}

/// Applies the cached listing to the window. Performs no I/O and spawns no
/// work. A listing error is written into the status by
/// `apply_listing_result` (once, when the failure lands); a recovered
/// listing clears the stale error here so it cannot stick forever.
fn apply_cached_mobile(ui: &MobileWindow, app: &mut GuiApp) -> Result<(), GuiError> {
    let root = app.snapshot_state().root;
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
        && app
            .snapshot_state()
            .status
            .starts_with(LISTING_ERROR_PREFIX)
    {
        app.set_status("Ready");
    }
    let snap = app.snapshot_state();
    apply_mobile_snapshot(ui, &snap)?;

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

fn wire_callbacks(ui: &MobileWindow, controller: Arc<Mutex<GuiApp>>) {
    let weak = ui.as_weak();

    ui.on_request_action({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        move |command| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui-android: GUI state lock poisoned; callback dropped");
                return;
            };
            dispatch(&mut app, &command);
            drain_ext_commands(&mut app);
            let _ = refresh(&ui, &mut app, &controller);
        }
    });

    ui.on_request_open({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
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
            let target =
                sovera_gui::resolve_open_target(&app.snapshot_state().root, path.as_ref());
            app.handle_action(GuiAction::Open(target));
            let _ = refresh(&ui, &mut app, &controller);
        }
    });

    ui.on_request_select({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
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
            let _ = refresh(&ui, &mut app, &controller);
        }
    });

    ui.on_request_tab({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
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
            let _ = refresh(&ui, &mut app, &controller);
        }
    });
}

/// Maps a mobile callback command onto the shared state machine.
fn dispatch(app: &mut GuiApp, command: &str) {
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
        "back" | "Back" => app.handle_action(GuiAction::Back),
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

    #[test]
    fn mobile_dispatch_uses_only_shared_actions() {
        let mut app = GuiApp::new().unwrap();
        dispatch(&mut app, "back");
        assert!(
            app.snapshot_state()
                .status
                .contains("Nothing to go back to")
        );
        dispatch(&mut app, "toggle-mark:2");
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

        dispatch(&mut app, "ext-disable:dev.example.alpha");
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

        dispatch(&mut app, "Extensions");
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

        dispatch(&mut app, "saf-pick-tree");
        assert!(explicit_pick_pending());
        assert!(user_interacted());
        clear_explicit_pick_request();
        assert!(!explicit_pick_pending());

        // The search-field contract string counts as an interaction and
        // must not mutate browsing state.
        let root_before = app.snapshot_state().root;
        dispatch(&mut app, "interacted");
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
        dispatch(&mut app, "toggle-mark:0");
        assert!(app.snapshot_state().status.contains("Marked row 0"));

        dispatch(&mut app, "search:beta");
        assert_eq!(app.snapshot_state().status, "Search: beta");
        assert_eq!(app.search(), "beta");

        // Marks were cleared by the query change, so toggling the same
        // row marks it again instead of unmarking a stale index.
        dispatch(&mut app, "toggle-mark:0");
        assert!(
            app.snapshot_state().status.contains("Marked row 0"),
            "search must clear index-based marks, got '{}'",
            app.snapshot_state().status
        );

        dispatch(&mut app, "palette");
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
}
