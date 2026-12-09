// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! SOVERA's native Slint shell: a light friendly default face and a dark,
//! dense Pro face toggled with `F8` (docs/design.md, ADR-0015).
//!
//! The markup is compiled into the binary by `build.rs`; this module contains
//! only the state mirror and event-loop wiring. No I/O happens while rendering.

#![deny(unsafe_code)]

mod i18n;
mod preview;
mod state;

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use slint::{ComponentHandle, Global, Model as _, ModelRc, SharedString, VecModel};
use sovera_a11y::{A11yIntent, A11ySnapshot, DIALOG_ID, LIST_ID, STATUS_ID, TAB_ID_BASE};
use sovera_theme::ThemeTokens;
use thiserror::Error;

pub use i18n::{I18nError, SUPPORTED_LOCALES, apply_locale};
pub use preview::theme_tokens;
pub use state::{ExtCommand, ExtView, GuiApp};

slint::include_modules!();

/// Errors surfaced by the shell.
#[derive(Debug, Error)]
pub enum GuiError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("virtual filesystem error: {0}")]
    Vfs(#[from] sovera_vfs::VfsError),
    #[error("Slint platform error: {0}")]
    Slint(#[from] slint::PlatformError),
    #[error("preview error: {0}")]
    Preview(String),
}

/// A value-free view of the shell state, stable across runs and platforms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiSnapshot {
    pub theme: String,
    pub pro: bool,
    pub rtl: bool,
    pub root: String,
    pub tab_count: usize,
    pub selected: usize,
    pub status: String,
    /// Mirror of the installed extensions (ADR-0017 D5); empty when no face
    /// wiring has seeded it, e.g. in headless tests and on Android.
    pub extensions: Vec<ExtView>,
}

impl fmt::Display for GuiSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "theme={} pro={} rtl={} root={} tabs={} selected={} status={} extensions={}",
            self.theme,
            self.pro,
            self.rtl,
            self.root,
            self.tab_count,
            self.selected,
            self.status,
            self.extensions.len()
        )
    }
}

impl From<&GuiSnapshot> for A11ySnapshot {
    /// Adapts the value-free GUI view onto the canonical a11y view.
    ///
    /// `root`, `tab_count`, `selected` and `status` are carried across verbatim.
    /// `GuiSnapshot` deliberately has no `active_tab` field (its public shape is
    /// frozen for existing callers), so `active_tab` falls back to `0`: the
    /// first tab always exists whenever `tab_count > 0`, and an empty tab set
    /// marks no tab selected. Likewise the transient overlay and preview state
    /// is absent from `GuiSnapshot`, so `dialog_open`, `dialog_label`,
    /// `preview_label` and `status_assertive` take their neutral defaults.
    /// `extensions` likewise has no canonical a11y node yet and is ignored.
    /// Callers that own a [`GuiApp`] should prefer [`GuiApp::a11y_snapshot`],
    /// which fills in the real active tab and overlay flags.
    fn from(snapshot: &GuiSnapshot) -> Self {
        Self {
            root: snapshot.root.clone(),
            tab_count: snapshot.tab_count,
            active_tab: 0,
            selected: snapshot.selected,
            status: snapshot.status.clone(),
            dialog_open: false,
            dialog_label: String::new(),
            preview_label: String::new(),
            status_assertive: false,
        }
    }
}

impl GuiApp {
    /// Builds the canonical a11y snapshot from the live state machine.
    ///
    /// This is the desktop counterpart of the Android adapter: it adds the
    /// `active_tab` and visible overlay state that [`GuiSnapshot`] intentionally
    /// omits. [`GuiApp::snapshot_state`] is unchanged and keeps its existing
    /// shape.
    ///
    /// # Limitation
    ///
    /// `preview_label` stays empty: the preview text is derived from Slint row
    /// data during a render pass, which this headless state machine never sees,
    /// so the canonical tree omits the preview node rather than announcing a
    /// stale label. `status_assertive` also stays `false` because no core event
    /// currently marks a transfer as urgent. Both can be filled by a platform
    /// adapter that has that information without changing this mapping.
    pub fn a11y_snapshot(&self) -> A11ySnapshot {
        let mut snapshot = A11ySnapshot::from(&self.snapshot_state());
        snapshot.active_tab = self.active_tab;

        // The palette and help overlays are the shell's only modal surfaces.
        // Mapping either one onto the canonical dialog node lets TalkBack trap
        // focus in the same place the Slint face does; the palette is not itself
        // a `GuiAction`, so it is reported with its spoken label.
        if self.palette_open {
            snapshot.dialog_open = true;
            snapshot.dialog_label = String::from("Palette");
        } else if self.help_open {
            snapshot.dialog_open = true;
            snapshot.dialog_label = String::from("Help");
        } else if self.extensions_open {
            snapshot.dialog_open = true;
            snapshot.dialog_label = String::from("Extensions");
        }
        snapshot
    }
}

/// Intents understood by [`GuiApp::handle_action`].
#[derive(Debug)]
pub enum GuiAction {
    Open(String),
    Up,
    Back,
    Forward,
    NewTab,
    CloseTab,
    Select(usize),
    ToggleMark(usize),
    Search(String),
    TogglePro,
    NextView,
    Help,
    OpenExtensions,
    DisableExtension(String),
    EnableExtension(String),
    RemoveExtension(String),
    Quit,
}

/// The families of canonical node ids that carry a GUI action.
///
/// Ids come from `sovera-a11y` and are positional: snapshot rows occupy
/// `LIST_ID + 1 .. TAB_ID_BASE` (row `index` is `3 + index`), tabs occupy
/// `TAB_ID_BASE .. STATUS_ID`, and the dialog has its own reserved id. Keeping
/// the ranges here in sync with the canonical crate is what makes an AccessKit
/// `NodeId` safe to route back into the state machine.
enum CanonicalNode {
    List,
    Row(usize),
    Tab,
    Dialog,
    Other,
}

fn canonical_node(id: u64) -> CanonicalNode {
    match id {
        LIST_ID => CanonicalNode::List,
        DIALOG_ID => CanonicalNode::Dialog,
        id if (TAB_ID_BASE..STATUS_ID).contains(&id) => CanonicalNode::Tab,
        id if (LIST_ID + 1..TAB_ID_BASE).contains(&id) => {
            CanonicalNode::Row((id - (LIST_ID + 1)) as usize)
        }
        _ => CanonicalNode::Other,
    }
}

/// Maps an accessibility intent back onto the GUI action the bridge dispatches.
///
/// This is the desktop-side converse of `sovera_a11y::intent_from_action`: the
/// Android bridge receives an `A11yIntent` (derived from an AccessKit action on
/// a canonical node), passes the node's spoken label, and receives the
/// [`GuiAction`] to feed to [`GuiApp::handle_action`].
///
/// - `Activate` on a row or the file list opens the announced item. `label` is
///   the node's spoken label; a platform bridge that needs a full path should
///   resolve it against the current root before dispatching.
/// - `Focus` and `Select` on a row move the shell's selection, so focus and
///   screen-reader selection cannot diverge.
/// - `Dismiss` on a tab closes it; `Dismiss` on the modal dialog toggles the
///   help overlay closed (the palette has no public `GuiAction` toggle yet).
/// - Every other combination returns `None` so the bridge can ignore it safely.
pub fn a11y_intent_for_gui_action(intent: A11yIntent, label: &str) -> Option<GuiAction> {
    match intent {
        A11yIntent::Activate(node) => match canonical_node(u64::from(node)) {
            CanonicalNode::List | CanonicalNode::Row(_) => Some(GuiAction::Open(label.to_owned())),
            _ => None,
        },
        A11yIntent::Focus(node) | A11yIntent::Select(node) => {
            match canonical_node(u64::from(node)) {
                CanonicalNode::Row(index) => Some(GuiAction::Select(index)),
                _ => None,
            }
        }
        A11yIntent::Dismiss(node) => match canonical_node(u64::from(node)) {
            CanonicalNode::Tab => Some(GuiAction::CloseTab),
            CanonicalNode::Dialog => Some(GuiAction::Help),
            _ => None,
        },
    }
}

/// Alias with the arguments-first reading of the same mapping.
///
/// Kept so platform bridges can spell the conversion either way without
/// duplicating the node-id classification above.
pub fn gui_action_for_a11y_intent(intent: A11yIntent, label: &str) -> Option<GuiAction> {
    a11y_intent_for_gui_action(intent, label)
}

const PALETTE_COMMANDS: [&str; 14] = [
    "Open",
    "Parent",
    "Back",
    "Forward",
    "New tab",
    "Close tab",
    "Toggle Pro mode",
    "Next view",
    "Search",
    "Help",
    "Open file…",
    "Pick folder…",
    "Save preview…",
    "Extensions",
];

/// Instantiates the compiled component without touching the state machine.
pub fn create_ui() -> Result<AppWindow, slint::PlatformError> {
    AppWindow::new()
}

/// Mirrors a snapshot into the UI. Pure with respect to the filesystem: all
/// values are already computed by the caller, so this is safe in a callback.
pub fn apply_snapshot(ui: &AppWindow, snap: &GuiSnapshot) -> Result<(), GuiError> {
    ui.set_theme(SharedString::from(snap.theme.as_str()));
    ui.set_pro(snap.pro);
    ui.set_rtl(snap.rtl);
    ui.set_root_path(SharedString::from(snap.root.as_str()));
    ui.set_tab_count(as_i32(snap.tab_count));
    ui.set_selected(as_i32(snap.selected));
    ui.set_status(SharedString::from(snap.status.as_str()));
    ui.set_breadcrumb_text(SharedString::from(snap.root.as_str()));
    ui.set_extensions(extensions_model(&snap.extensions));

    let fallback = ThemeTokens {
        bg_primary: String::from("#f8f9ff"),
        fg_primary: String::from("#0b1c30"),
        accent_primary: String::from("#2563eb"),
    };
    let tokens = theme_tokens(&snap.theme).unwrap_or(fallback);
    let globals = SoveraTheme::get(ui);
    globals.set_theme_id(SharedString::from(snap.theme.as_str()));
    globals.set_bg_primary(parse_colour(&tokens.bg_primary));
    globals.set_fg_primary(parse_colour(&tokens.fg_primary));
    globals.set_accent(parse_colour(&tokens.accent_primary));
    Ok(())
}

/// Runs the raw Slint event loop. There is no alternate screen and no
/// terminal takeover: this is a native window, not a TUI.
pub fn run_gui() -> Result<(), GuiError> {
    let ui = create_ui()?;
    // Localisation (ADR-0018 D1C): select the bundled catalogue for the
    // resolved locale now that the first component exists (Slint requires
    // this ordering in bundled mode). Failure is logged, never fatal:
    // English msgids remain in effect.
    if let Err(error) = i18n::apply_locale(&i18n::resolve_locale()) {
        eprintln!("sovera-gui: locale selection failed ({error}); continuing in English");
    }
    let controller = Arc::new(Mutex::new(GuiApp::new()?));
    // Desktop-only (ADR-0017 D5): seed the extensions mirror from the
    // manager before the first frame. `None` (store unavailable) simply
    // leaves the mirror empty; the shell still starts.
    let manager = extension_manager();
    {
        let mut guard = controller
            .lock()
            .map_err(|_| GuiError::Io(std::io::Error::other("GUI state lock poisoned")))?;
        if let Some(manager) = &manager {
            refresh_extensions(&mut guard, manager);
        }
        refresh_ui(&ui, &guard);
    }
    wire_callbacks(&ui, Arc::clone(&controller), manager.clone());
    register_hotkeys(ui.as_weak(), Arc::clone(&controller), manager);
    ui.run()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// M5 extensions wiring (ADR-0017 D5, desktop face).
//
// Landed B contract this face was adapted to (workstream B, ADR-0017 D5):
//   ExtensionManager::new(root: PathBuf, gateway: Arc<CapabilityGateway>,
//                         store: Arc<Store>) -> Self
//   list(&self) -> Vec<ExtStatus>                     (infallible)
//   set_enabled(&self, id: &str, enabled: bool) -> Result<(), ExtError>
//   remove(&self, id: &str) -> Result<(), ExtError>
//   ExtStatus { id, name, version: String, tier: ExtensionTier,
//               enabled, needs_regrant: bool, capabilities: Vec<Capability> }
// The manager is `&self` over `Arc` internals ("cheap to share behind an
// Arc for faces"), so the handle needs no lock. It is still optional at
// runtime: when store construction fails, ext commands drained by the
// callbacks are logged and dropped, and headless tests never need a
// manager at all (`GuiApp::new()` keeps an empty mirror until a face
// seeds it).
type ExtensionManagerHandle = Arc<sovera_ext::ExtensionManager>;

/// Builds the desktop `ExtensionManager` over the canonical config dir.
///
/// Mirrors `sovera_core::config::default_path`: the config document lives
/// at `<config-dir>/config.toml`, so its parent is the SOVERA config dir
/// (`$SOVERA_CONFIG_DIR`, else `dirs::config_dir()/sovera`, else
/// `./.sovera`). Extensions live in `<config-dir>/extensions` and the
/// grant/audit state DB in `state.db` beside the config document — the
/// same layout the CLI faces use (`sovera-term`'s `ext` module).
fn extension_manager() -> Option<ExtensionManagerHandle> {
    let config_dir = sovera_core::config::default_path()
        .parent()
        .map(|parent| parent.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from(".sovera"));
    // Same `<config-dir>/state.db` the CLI faces open (sovera-term's ext
    // module): one file holding the grants table and the audit chain.
    // `GrantStore` and the audit `Store` are separate connections to it,
    // used sequentially on the UI thread.
    let state_db = config_dir.join("state.db");
    let store = match sovera_core::Store::open(&state_db) {
        Ok(store) => Arc::new(store),
        Err(error) => {
            eprintln!("sovera-gui: extension store unavailable: {error}");
            return None;
        }
    };
    let grants = match sovera_core::GrantStore::open(&state_db) {
        Ok(grants) => Arc::new(grants),
        Err(error) => {
            eprintln!("sovera-gui: extension grants unavailable: {error}");
            return None;
        }
    };
    let gateway = Arc::new(sovera_ext::CapabilityGateway::new(
        grants,
        Arc::clone(&store),
    ));
    let manager = sovera_ext::ExtensionManager::new(config_dir.join("extensions"), gateway, store);
    Some(Arc::new(manager))
}

/// Maps one manager status onto the value-free mirror view: capability
/// payloads (scopes) never cross into `GuiApp`, only their count does.
fn ext_view_from_status(status: &sovera_ext::ExtStatus) -> ExtView {
    ExtView {
        id: status.id.clone(),
        name: status.name.clone(),
        version: status.version.clone(),
        // Lowercase tier label, matching the manifest/serde spelling.
        tier: match status.tier {
            sovera_ext::ExtensionTier::Wasm => "wasm",
            sovera_ext::ExtensionTier::Script => "script",
            sovera_ext::ExtensionTier::Native => "native",
            sovera_ext::ExtensionTier::Js => "js",
        }
        .to_owned(),
        enabled: status.enabled,
        needs_regrant: status.needs_regrant,
        capability_count: status.capabilities.len(),
    }
}

/// Re-lists the manager into the mirror (`list()` is infallible: broken
/// installs are skipped by the manager, never surfaced as errors here).
fn refresh_extensions(app: &mut GuiApp, manager: &ExtensionManagerHandle) {
    app.set_extensions(manager.list().iter().map(ext_view_from_status).collect());
}

/// Applies queued mirror commands to the manager, then refreshes the
/// mirror from the manager so the panel shows authoritative state.
///
/// With no manager (construction failed) the commands are drained, logged
/// and dropped: the mirror keeps its optimistic flip, but nothing reaches
/// disk. Called on the event-loop thread after every dispatch.
fn drain_ext_commands(app: &mut GuiApp, manager: &Option<ExtensionManagerHandle>) {
    let commands = app.take_ext_commands();
    if commands.is_empty() {
        return;
    }
    let Some(manager) = manager else {
        for command in commands {
            eprintln!("sovera-gui: dropping extension command {command:?} (no manager)");
        }
        return;
    };
    for command in &commands {
        let result = match command {
            ExtCommand::Enable(id) => manager.set_enabled(id, true),
            ExtCommand::Disable(id) => manager.set_enabled(id, false),
            ExtCommand::Remove(id) => manager.remove(id),
        };
        if let Err(error) = result {
            eprintln!("sovera-gui: extension command {command:?} failed: {error}");
        }
    }
    // Authoritative re-list: a failed op (e.g. unknown id) snaps the mirror
    // back to manager state instead of keeping the optimistic flip.
    refresh_extensions(app, manager);
}

fn wire_callbacks(
    ui: &AppWindow,
    controller: Arc<Mutex<GuiApp>>,
    manager: Option<ExtensionManagerHandle>,
) {
    let weak = ui.as_weak();

    ui.on_request_action({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let manager = manager.clone();
        move |command| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                return;
            };
            dispatch(&ui, &mut app, &command);
            drain_ext_commands(&mut app, &manager);
            let quitting = app.quitting;
            refresh_ui(&ui, &app);
            if quitting {
                let _ = slint::quit_event_loop();
            }
        }
    });

    ui.on_request_open({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        move |path| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                return;
            };
            app.handle_action(GuiAction::Open(path.to_string()));
            refresh_ui(&ui, &app);
        }
    });

    ui.on_request_select({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                return;
            };
            app.handle_action(GuiAction::Select(index.max(0) as usize));
            refresh_ui(&ui, &app);
        }
    });

    ui.on_request_tab({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                return;
            };
            app.active_tab = (index.max(0) as usize).min(app.tabs.len().saturating_sub(1));
            app.root = app
                .tabs
                .get(app.active_tab)
                .cloned()
                .unwrap_or_else(|| app.root.clone());
            app.status = format!("Tab {}", app.active_tab + 1);
            refresh_ui(&ui, &app);
        }
    });
}

/// Global shortcuts arrive from a native thread. `Weak` is Send but upgrades
/// only on the event-loop thread, so every action is marshalled through
/// `invoke_from_event_loop` before touching Slint properties.
fn register_hotkeys(
    weak: slint::Weak<AppWindow>,
    controller: Arc<Mutex<GuiApp>>,
    manager: Option<ExtensionManagerHandle>,
) {
    use sovera_gui_native::HotkeyAction;

    let registration = sovera_gui_native::register_global_shortcuts(move |hotkey| {
        let command = match hotkey {
            HotkeyAction::Palette => "palette",
            HotkeyAction::NewTab => "new-tab",
            HotkeyAction::CloseTab => "close-tab",
            HotkeyAction::TogglePro => "toggle-pro",
            HotkeyAction::Search => "search",
        };
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let manager = manager.clone();
        if let Err(error) = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                return;
            };
            dispatch(&ui, &mut app, command);
            drain_ext_commands(&mut app, &manager);
            refresh_ui(&ui, &app);
        }) {
            eprintln!("sovera-gui: could not deliver hotkey: {error}");
        }
    });

    if let Err(error) = registration {
        eprintln!("sovera-gui: global shortcuts unavailable: {error}");
    }
}

fn dispatch(ui: &AppWindow, app: &mut GuiApp, command: &str) {
    if let Some(index) = command.strip_prefix("palette:") {
        let index = index.parse::<usize>().unwrap_or(0);
        if let Some(name) = PALETTE_COMMANDS.get(index) {
            dispatch(ui, app, name);
        }
        return;
    }

    // Extensions panel buttons ride the same `request-action(string)`
    // channel as every other desktop command (ADR-0017 D5).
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
        "palette" => {
            app.palette_open = !app.palette_open;
            app.status = if app.palette_open {
                String::from("Palette")
            } else {
                String::from("Palette closed")
            };
        }
        "escape" => {
            app.palette_open = false;
            app.help_open = false;
            app.extensions_open = false;
            app.status = String::from("Ready");
        }
        "next-pane" => {
            let count = app.tabs.len().max(1);
            app.active_tab = (app.active_tab + 1) % count;
            app.status = format!("Pane {}", app.active_tab + 1);
        }
        "down" => app.handle_action(GuiAction::Select(app.selected.saturating_add(1))),
        "up-row" => app.handle_action(GuiAction::Select(app.selected.saturating_sub(1))),
        "parent" | "Parent" => app.handle_action(GuiAction::Up),
        "back" | "Back" => app.handle_action(GuiAction::Back),
        "forward" | "Forward" => app.handle_action(GuiAction::Forward),
        "open" | "Open" => {
            let action = open_action(ui, app);
            app.handle_action(action);
        }
        "new-tab" | "New tab" => app.handle_action(GuiAction::NewTab),
        "close-tab" | "Close tab" => app.handle_action(GuiAction::CloseTab),
        "toggle-pro" | "Toggle Pro mode" => app.handle_action(GuiAction::TogglePro),
        "next-view" | "Next view" => app.handle_action(GuiAction::NextView),
        "search" | "Search" => {
            let query = app.search.clone();
            app.handle_action(GuiAction::Search(query));
        }
        "help" | "Help" => app.handle_action(GuiAction::Help),
        "extensions" | "Extensions" | "open-extensions" => {
            app.handle_action(GuiAction::OpenExtensions)
        }
        "Open file…" => match sovera_gui_native::NativeBridge::open_file() {
            Some(path) => app.status = format!("Open file: {path}"),
            None => app.status = String::from("File dialog cancelled"),
        },
        "Pick folder…" => match sovera_gui_native::NativeBridge::pick_folder() {
            Some(path) => app.handle_action(GuiAction::Open(path)),
            None => app.status = String::from("Folder dialog cancelled"),
        },
        "Save preview…" => {
            let suggested = ui
                .get_rows()
                .row_data(app.selected)
                .map(|row| row.name.to_string())
                .unwrap_or_else(|| String::from("sovera-preview.txt"));
            match sovera_gui_native::NativeBridge::save_file(&suggested) {
                Some(path) => app.status = format!("Preview saved: {path}"),
                None => app.status = String::from("Save dialog cancelled"),
            }
        }
        _ => {}
    }
}

/// Uses the selected row from the model, keeping the Rust state machine free
/// of widget knowledge.
fn open_action(ui: &AppWindow, app: &GuiApp) -> GuiAction {
    let Some(row) = ui.get_rows().row_data(app.selected) else {
        return GuiAction::Open(app.root.clone());
    };
    let name = row.name.to_string();
    if name.is_empty() || name.starts_with('↑') {
        return GuiAction::Open(app.root.clone());
    }
    let target = Path::new(app.root.as_str())
        .join(name.as_str())
        .to_string_lossy()
        .into_owned();
    GuiAction::Open(target)
}

fn refresh_ui(ui: &AppWindow, app: &GuiApp) {
    let _ = apply_snapshot(ui, &app.snapshot_state());

    let rows = preview::rows_for(&app.root);
    ui.set_rows(rows_model(rows.clone()));
    ui.set_tabs(strings_model(
        app.tabs
            .iter()
            .map(|tab| SharedString::from(tab.as_str()))
            .collect(),
    ));
    ui.set_active_tab(as_i32(app.active_tab));
    ui.set_tab_count(as_i32(app.tabs.len()));
    ui.set_palette_open(app.palette_open);
    ui.set_help_open(app.help_open);
    ui.set_extensions_open(app.extensions_open);
    ui.set_item_count(SharedString::from(format!("{} items", rows.len())));
    ui.set_view_name(SharedString::from(app.view.label()));
    ui.set_active_pane(SharedString::from(format!("Pane {}", app.active_tab + 1)));

    let selection = rows.get(app.selected);
    let size = selection.map_or(String::from("0 B"), |row| row.size.to_string());
    ui.set_selection_size(SharedString::from(format!("Selected: {size}")));

    // `sovera_preview::preview_for` reads a bounded head of the selected file
    // in response to a user action; no preview I/O happens in a render pass.
    match selection {
        Some(row) => {
            let (kind, summary) = preview::preview_for_row(&app.root, row.name.as_str());
            ui.set_preview_name(row.name.clone());
            ui.set_preview_kind(SharedString::from(kind.as_str()));
            ui.set_preview_detail(SharedString::from(format!(
                "{summary}\nModified: {}\nSize: {}",
                row.modified, row.size
            )));
        }
        None => {
            ui.set_preview_name(SharedString::from(""));
            ui.set_preview_kind(SharedString::from("Nothing selected"));
            ui.set_preview_detail(SharedString::from("Select a file to preview"));
        }
    }

    let results = PALETTE_COMMANDS
        .iter()
        .filter(|command| fuzzy(command, &app.search))
        .map(|command| SharedString::from(*command))
        .collect();
    ui.set_palette_results(strings_model(results));
}

fn fuzzy(command: &str, query: &str) -> bool {
    let command_lower = command.to_lowercase();
    let query_lower = query.to_lowercase();
    let mut characters = command_lower.chars();
    query_lower
        .chars()
        .all(|needle| characters.any(|candidate| candidate == needle))
}

fn rows_model(rows: Vec<FileRow>) -> ModelRc<FileRow> {
    ModelRc::new(VecModel::from(rows))
}

fn strings_model(values: Vec<SharedString>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(values))
}

fn extensions_model(views: &[ExtView]) -> ModelRc<ExtensionRow> {
    ModelRc::new(VecModel::from(
        views.iter().map(extension_row).collect::<Vec<_>>(),
    ))
}

fn extension_row(view: &ExtView) -> ExtensionRow {
    ExtensionRow {
        id: SharedString::from(view.id.as_str()),
        name: SharedString::from(view.name.as_str()),
        version: SharedString::from(view.version.as_str()),
        tier: SharedString::from(view.tier.as_str()),
        enabled: view.enabled,
        needs_regrant: view.needs_regrant,
        capability_count: as_i32(view.capability_count),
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
    let red = u8::from_str_radix(&digits[0..2], 16).unwrap_or(0);
    let green = u8::from_str_radix(&digits[2..4], 16).unwrap_or(0);
    let blue = u8::from_str_radix(&digits[4..6], 16).unwrap_or(0);
    slint::Color::from_rgb_u8(red, green, blue)
}
