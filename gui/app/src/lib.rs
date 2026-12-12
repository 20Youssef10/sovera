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
use std::sync::{Arc, Mutex, MutexGuard};

use slint::{ComponentHandle, Global, Model as _, ModelRc, SharedString, VecModel};
use sovera_a11y::{A11yIntent, A11ySnapshot, DIALOG_ID, LIST_ID, STATUS_ID, TAB_ID_BASE};
use sovera_core::roots::{RootEntry, RootId};
use sovera_core::{LibraryCollection, LibraryPage};
use sovera_theme::ThemeTokens;
use state::{HomeEntry, HomeSection};
use thiserror::Error;

pub use i18n::{I18nError, SUPPORTED_LOCALES, apply_locale, resolve_locale};
pub use preview::{library_query, library_query_with_provider, theme_tokens};
pub use state::{
    ExtCommand, ExtView, GuiApp, HomeActivation, LibraryItemView, NetworkCommand,
    NetworkRemoveConfirm, RemoveCommand, RemoveConfirm, TrashCommand, TrashConfirm, TrashEntryView,
};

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
        } else if self.trash_confirm.is_some() {
            // The destructive-action confirmation is a modal surface over
            // the bin, so it takes the canonical dialog node as well.
            snapshot.dialog_open = true;
            snapshot.dialog_label = String::from("Recycle Bin");
        } else if let Some(state::RemoveConfirm::Permanent { name, .. }) = &self.remove_confirm {
            // A delete-from-listing that would degrade to permanent
            // deletion is modal too, and its label must say so.
            snapshot.dialog_open = true;
            snapshot.dialog_label = format!("Permanently delete {name}?");
        } else if self.network_add_open {
            snapshot.dialog_open = true;
            snapshot.dialog_label = String::from("Add network location");
        } else if self.network_remove_confirm.is_some() {
            snapshot.dialog_open = true;
            snapshot.dialog_label = String::from("Remove network location");
        }
        snapshot
    }
}

/// Intents understood by [`GuiApp::handle_action`].
#[derive(Debug)]
pub enum GuiAction {
    Open(String),
    /// Opens one storage-root catalogue entry by its stable id (sidebar
    /// and Home entry points). Resolution lives in the state machine
    /// against the seeded catalogue; see `GuiApp::open_root_by_key` for
    /// the string-keyed form the Slint models carry.
    OpenRoot(RootId),
    /// Shows the Home landing view (sidebar Home entry / wordmark).
    OpenHome,
    /// Shows the Recycle Bin view (sidebar Trash / Home Trash section).
    /// The listing itself runs on a worker thread; the state machine
    /// only marks the mirror stale.
    OpenTrash,
    /// Shows one library collection view (Home Library section). The
    /// query itself runs on a worker thread; the state machine only
    /// marks the mirror stale.
    OpenLibrary(LibraryCollection),
    /// Opens the mirrored library item at the row index by its path.
    OpenLibraryItem(usize),
    /// Restores the deleted entry at the row index (no confirmation:
    /// restore is reversible).
    RestoreTrash(usize),
    /// Arms the permanent-discard confirmation for the row index.
    DiscardTrash(usize),
    /// Arms the empty-all confirmation (only when caps allow emptying).
    EmptyTrash,
    /// Confirms the armed discard/empty action.
    ConfirmTrash,
    /// Cancels the armed discard/empty action.
    CancelTrash,
    /// Opens the desktop "Add network location" dialog.
    OpenNetworkAdd,
    /// Saves one network location from the dialog's URI and label
    /// fields. Validation lives in the state machine; the store
    /// effect is queued as a [`NetworkCommand`] for the face wiring.
    SaveNetworkLocation {
        uri: String,
        label: String,
    },
    /// Closes the "Add network location" dialog, queueing nothing.
    CancelNetworkAdd,
    /// Arms the removal confirmation for the saved location with
    /// this URI (two-step: nothing is removed until confirmed).
    RequestRemoveNetworkLocation(String),
    /// Confirms the armed saved-location removal.
    ConfirmRemoveNetworkLocation,
    /// Cancels the armed saved-location removal.
    CancelRemoveNetworkLocation,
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

/// Resolves a face-supplied open target against the current root.
///
/// Bare names (the mobile preview tap passes a bare entry name, sidebar
/// sections pass identifiers like `"Downloads"`) must be joined onto the
/// root instead of being opened verbatim as process-relative paths, which
/// would strand the browser on an unrelated working-directory-relative
/// root. Absolute paths and scheme URLs (`sovera://saf/…`) pass through
/// unchanged, as does an empty target (the root itself).
pub fn resolve_open_target(root: &str, path: &str) -> String {
    if path.is_empty() {
        return root.to_owned();
    }
    if path.contains("://") || Path::new(path).is_absolute() {
        return path.to_owned();
    }
    // Join through VfsPath, not the OS PathBuf: roots are canonical
    // '/'-joined VfsPaths on every platform (see the sovera-vfs path
    // contract), while PathBuf::join emits '\' on Windows and would mix
    // separators into the browsing root. Root spellings VfsPath rejects
    // fall back to the OS join, preserving previous behaviour there.
    if let Ok(root_path) = sovera_core::VfsPath::parse(root)
        && let Ok(joined) = root_path.join(path)
    {
        return joined.as_str().to_owned();
    }
    Path::new(root).join(path).to_string_lossy().into_owned()
}

/// Stable string key for a catalogue root id, carried by the Slint
/// `RootRow` models so a click can be mapped back to the typed
/// [`GuiAction::OpenRoot`] without joining a display label onto the
/// current root. This is exactly core's storage key
/// ([`RootId::as_storage_key`]): built-ins use their slug, volumes
/// embed the mount point verbatim (`volume:<mount>`), and the Android
/// entries use their kebab-case slugs — one encoding, owned by core,
/// round-tripping through [`GuiApp::open_root_by_key`].
pub fn root_id_key(id: &RootId) -> String {
    id.as_storage_key()
}

/// Decorative glyph per root kind (the caption/label carries the
/// meaning; see the UX entry-iconography table in
/// `docs/explorer/2026-12-11/03-ux-responsive-design.md` §4.1).
fn glyph_for(id: &RootId) -> &'static str {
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
        // Android entries never appear in the desktop catalogue; these
        // glyphs only keep the match exhaustive for the Android slice.
        RootId::AndroidPrimary => "▦",
        RootId::AndroidAppStorage => "▥",
        RootId::AndroidData => "⊞",
        RootId::AndroidObb => "▩",
    }
}

/// Human byte size for capacity text (host-formatted, like the existing
/// status-bar sizes; the bar itself only ever appears with real data).
fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Projects one catalogue entry onto its Slint row. Capacity is honest:
/// `has_capacity` (and therefore the bar) is set only when both total
/// and free bytes are known and the total is non-zero — never a
/// fabricated percentage. `selected` is the Home keyboard highlight.
/// Saved network locations show their URI as the subline (the label is
/// the display name; the URI is what identifies the place, and for a
/// `file://` location it also names the scheme that will open it).
fn root_row(entry: &RootEntry, selected: bool) -> RootRow {
    let path_text = match &entry.id {
        RootId::NetworkLocation { uri } => uri.clone(),
        _ => entry.path.clone().unwrap_or_default(),
    };
    let (has_capacity, used_fraction, detail_text) = match (entry.capacity_bytes, entry.free_bytes)
    {
        (Some(total), Some(free)) if total > 0 => {
            let free = free.min(total);
            let used = 1.0 - (free as f32 / total as f32);
            (
                true,
                used,
                format!("{} free of {}", format_bytes(free), format_bytes(total)),
            )
        }
        _ => (false, 0.0, String::new()),
    };
    RootRow {
        id_key: SharedString::from(root_id_key(&entry.id).as_str()),
        label: SharedString::from(entry.label.as_str()),
        glyph: SharedString::from(glyph_for(&entry.id)),
        path_text: SharedString::from(path_text.as_str()),
        detail_text: SharedString::from(detail_text.as_str()),
        has_capacity,
        used_fraction,
        selected,
    }
}

/// Decorative glyph and subline per library collection for its Home
/// row (the mobile Library landing copy, 03 §6).
fn library_home_parts(collection: LibraryCollection) -> (&'static str, &'static str) {
    match collection {
        LibraryCollection::Images => ("◧", "Photos and pictures"),
        LibraryCollection::Audio => ("♪", "Music and audio"),
        LibraryCollection::Videos => ("▶", "Films and video"),
        LibraryCollection::Documents => ("▤", "Documents and files"),
        LibraryCollection::Recent => ("◷", "Recently changed"),
    }
}

/// Projects one library collection onto its Home row. The dispatch
/// key (`library:<slug>`) is the Home model vocabulary for a
/// collection activation; it never reaches the root resolver.
fn library_home_row(collection: LibraryCollection, selected: bool) -> RootRow {
    let (glyph, detail) = library_home_parts(collection);
    RootRow {
        id_key: SharedString::from(
            format!("library:{}", state::library_collection_slug(collection)).as_str(),
        ),
        label: SharedString::from(state::library_collection_label(collection)),
        glyph: SharedString::from(glyph),
        path_text: SharedString::from(""),
        detail_text: SharedString::from(detail),
        has_capacity: false,
        used_fraction: 0.0,
        selected,
    }
}

/// The six Home section models plus the flattened entry count, built
/// from the one state-machine enumeration so section order, keyboard
/// clamp and Enter activation agree.
fn home_models(app: &GuiApp) -> ([Vec<RootRow>; 6], usize) {
    let mut quick_access = Vec::new();
    let mut partitions = Vec::new();
    let mut primary_folders = Vec::new();
    let mut library = Vec::new();
    let mut network = Vec::new();
    let mut trash = Vec::new();
    let entries = app.home_entries();
    let total = entries.len();
    for (index, (section, entry)) in entries.into_iter().enumerate() {
        let selected = index == app.selected;
        match entry {
            HomeEntry::Root(root) => {
                let row = root_row(root, selected);
                match section {
                    HomeSection::QuickAccess => quick_access.push(row),
                    HomeSection::Partitions => partitions.push(row),
                    HomeSection::PrimaryFolders => primary_folders.push(row),
                    HomeSection::Network => network.push(row),
                    HomeSection::Trash => trash.push(row),
                    HomeSection::Library => {
                        unreachable!("library section entries are collections, not roots")
                    }
                }
            }
            HomeEntry::Library(collection) => library.push(library_home_row(collection, selected)),
        }
    }
    (
        [
            quick_access,
            partitions,
            primary_folders,
            library,
            network,
            trash,
        ],
        total,
    )
}

fn roots_model(rows: Vec<RootRow>) -> ModelRc<RootRow> {
    ModelRc::new(VecModel::from(rows))
}

/// Projects the mirrored trash entries onto their Slint rows. Unknown
/// dates and sizes render as an em dash (never a fabricated zero), and
/// the original path falls back to the same marker when the platform
/// could not report one.
fn trash_rows_model(app: &GuiApp) -> ModelRc<TrashRow> {
    ModelRc::new(VecModel::from(
        app.trash_entries()
            .iter()
            .enumerate()
            .map(|(index, entry)| TrashRow {
                id: SharedString::from(entry.id.as_str()),
                name: SharedString::from(entry.name.as_str()),
                original_path: SharedString::from(entry.original_path.as_deref().unwrap_or("—")),
                deleted: SharedString::from(preview::format_modified(entry.deleted_at).as_str()),
                size: SharedString::from(
                    entry
                        .size
                        .map(format_bytes)
                        .unwrap_or_else(|| String::from("—"))
                        .as_str(),
                ),
                selected: index == app.selected,
            })
            .collect::<Vec<_>>(),
    ))
}

/// Projects the mirrored library entries onto their Slint rows.
/// Unknown dates and sizes render as an em dash (never a fabricated
/// zero), matching the trash rows.
fn library_rows_model(app: &GuiApp) -> ModelRc<LibraryRow> {
    ModelRc::new(VecModel::from(
        app.library_entries()
            .iter()
            .enumerate()
            .map(|(index, entry)| LibraryRow {
                name: SharedString::from(entry.name.as_str()),
                path: SharedString::from(entry.path.as_str()),
                modified: SharedString::from(preview::format_modified(entry.modified).as_str()),
                size: SharedString::from(
                    entry
                        .size
                        .map(format_bytes)
                        .unwrap_or_else(|| String::from("—"))
                        .as_str(),
                ),
                selected: index == app.selected,
            })
            .collect::<Vec<_>>(),
    ))
}

/// Original `PALETTE_COMMANDS` indices matching `query`, in display order.
fn palette_result_ids(query: &str) -> Vec<usize> {
    PALETTE_COMMANDS
        .iter()
        .enumerate()
        .filter(|(_, command)| fuzzy(command, query))
        .map(|(index, _)| index)
        .collect()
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
    let mut initial = GuiApp::new()?;
    // Delete policy (Explorer slice 2 follow-up): seed the behaviour
    // toggles from the on-disk config before the first frame, following
    // the roots/extensions mirror pattern. A malformed config is
    // logged and the conservative core defaults stand.
    match sovera_core::config::load_or_default(&sovera_core::config::default_path()) {
        Ok(config) => initial.set_behaviour(config.behaviour),
        Err(error) => {
            eprintln!("sovera-gui: configuration unavailable ({error}); using defaults");
        }
    }
    // Explorer slice 1: seed the roots catalogue once, before the first
    // frame. `discover_roots` is metadata-only enumeration (user dirs
    // plus the OS mount list); directory listings themselves still run
    // on the worker below, never on the UI thread.
    let discovered = sovera_core::roots::discover_roots();
    let discovered = seed_roots_with_store(discovered);
    initial.set_roots(discovered);
    let controller = Arc::new(Mutex::new(initial));
    // One ops engine for the session, shared by every remove/undo
    // worker: its undo log is what makes Ctrl+Z after a trash removal
    // restore through core's recorded `RestoreTrash` inverse.
    let ops_engine: SharedOpsEngine = Arc::new(Mutex::new(sovera_core::OpsEngine::with_mounts(
        sovera_core::MountTable::with_local_backend(),
    )));
    // Shared with every callback/hotkey: listing and preview work happens
    // on worker threads into this cache, never synchronously on the UI
    // thread (see `refresh_ui`).
    let directory_cache: SharedDirectoryCache = Arc::new(Mutex::new(DirectoryCache::new()));
    // Single-flight bookkeeping for recycle-bin listings/operations:
    // same worker discipline as the directory cache above.
    let trash_state: SharedTrashState = Arc::new(Mutex::new(TrashWorkerState::new()));
    // Single-flight bookkeeping for library queries: same worker
    // discipline as the recycle-bin state above.
    let library_state: SharedLibraryState = Arc::new(Mutex::new(LibraryWorkerState::new()));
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
        refresh_ui(
            &ui,
            &mut guard,
            &controller,
            &directory_cache,
            &trash_state,
            &library_state,
        );
    }
    wire_callbacks(
        &ui,
        Arc::clone(&controller),
        manager.clone(),
        Arc::clone(&directory_cache),
        Arc::clone(&trash_state),
        Arc::clone(&ops_engine),
        Arc::clone(&library_state),
    );
    register_hotkeys(
        ui.as_weak(),
        Arc::clone(&controller),
        manager,
        directory_cache,
        trash_state,
        ops_engine,
        library_state,
    );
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
    let state_db = state_db_path();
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
    // Wire the gateway's mount table at construction (audit H2), so
    // WASM guest→host filesystem callbacks resolve through the core
    // mount seam instead of failing closed as unconfigured.
    gateway.set_mounts(sovera_core::MountTable::with_local_backend());
    let manager = sovera_ext::ExtensionManager::new(config_dir.join("extensions"), gateway, store);
    Some(Arc::new(manager))
}

/// The canonical `state.db` path beside the config document (the
/// same layout [`extension_manager`] opens for grants/audit).
fn state_db_path() -> std::path::PathBuf {
    let config_dir = sovera_core::config::default_path()
        .parent()
        .map(|parent| parent.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from(".sovera"));
    config_dir.join("state.db")
}

/// Opens the canonical state store, logging (never failing) when it
/// cannot be opened: every caller is a best-effort mirror seed or a
/// queued-command drain, and the shell must start without the store.
fn open_state_store() -> Option<sovera_core::Store> {
    match sovera_core::Store::open(&state_db_path()) {
        Ok(store) => Some(store),
        Err(error) => {
            eprintln!("sovera-gui: store unavailable: {error}");
            None
        }
    }
}

/// Seeds one discovered catalogue with store user data, in order:
/// bookmark flags first (Quick Access, FR-DSK-14), then the saved
/// network locations merged after the Network singleton (core's
/// Network → locations → Trash order). Best-effort like the
/// extensions mirror above: a store that cannot be opened leaves the
/// plain discovered catalogue standing, and a failed location list
/// leaves it standing without locations — never a panic, never a
/// half-merged catalogue.
fn seed_roots_with_store(mut roots: Vec<RootEntry>) -> Vec<RootEntry> {
    let Some(store) = open_state_store() else {
        return roots;
    };
    if let Ok(bookmarks) = store.list_bookmarks() {
        sovera_core::roots::annotate_bookmarks(&mut roots, &bookmarks);
    }
    match store.list_network_locations() {
        Ok(locations) => roots = sovera_core::roots::merge_network_locations(roots, &locations),
        Err(error) => {
            eprintln!("sovera-gui: network locations unavailable: {error}");
        }
    }
    roots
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
        // Do not let the optimistic mirror flip masquerade as success:
        // tell the user (in the now-visible status line) that nothing was
        // applied.
        let dropped = commands.len();
        for command in commands {
            eprintln!("sovera-gui: dropping extension command {command:?} (no manager)");
        }
        if dropped > 0 {
            app.status = String::from("Extension change not applied (no manager)");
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

/// Applies queued saved-network-location commands to the store, then
/// merges the store's fresh list back into the catalogue mirror so
/// the sidebar/Home sections update live. Each operation and its
/// re-list travel together into [`GuiApp::apply_network_result`]: a
/// failed write (or a failed re-list after a successful write)
/// surfaces in the status line and merges nothing. With no store
/// available every queued command fails honestly instead of being
/// dropped silently. Called on the event-loop thread after every
/// dispatch, like [`drain_ext_commands`].
fn drain_network_commands(app: &mut GuiApp) {
    let commands = app.take_network_commands();
    if commands.is_empty() {
        return;
    }
    let store = open_state_store();
    for command in &commands {
        let (result, locations) = match &store {
            None => (Err(String::from("store unavailable")), Vec::new()),
            Some(store) => {
                let operation = match command {
                    NetworkCommand::Add { uri, label } => store.add_network_location(uri, label),
                    NetworkCommand::Remove { uri } => {
                        store.remove_network_location(uri).map(|_| ())
                    }
                };
                match operation.map_err(|error| error.to_string()).and_then(|()| {
                    store
                        .list_network_locations()
                        .map_err(|error| error.to_string())
                }) {
                    Ok(locations) => (Ok(()), locations),
                    Err(error) => (Err(error), Vec::new()),
                }
            }
        };
        app.apply_network_result(command, result, locations);
    }
}

fn wire_callbacks(
    ui: &AppWindow,
    controller: Arc<Mutex<GuiApp>>,
    manager: Option<ExtensionManagerHandle>,
    directory_cache: SharedDirectoryCache,
    trash_state: SharedTrashState,
    ops_engine: SharedOpsEngine,
    library_state: SharedLibraryState,
) {
    let weak = ui.as_weak();

    ui.on_request_action({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let directory_cache = Arc::clone(&directory_cache);
        let trash_state = Arc::clone(&trash_state);
        let manager = manager.clone();
        let ops_engine = Arc::clone(&ops_engine);
        let library_state = Arc::clone(&library_state);
        move |command| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            // Ctrl+Z applies the shared engine's undo inverse on a
            // worker; it is not a state-machine action, so it never
            // takes the controller lock on this thread.
            if &*command == "undo" {
                spawn_remove_undo(
                    Arc::clone(&controller),
                    ui.as_weak(),
                    Arc::clone(&directory_cache),
                    Arc::clone(&trash_state),
                    Arc::clone(&ops_engine),
                    Arc::clone(&library_state),
                );
                return;
            }
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui: GUI state lock poisoned; action dropped");
                return;
            };
            dispatch(&ui, &mut app, &command);
            drain_ext_commands(&mut app, &manager);
            drain_remove_commands(
                &mut app,
                &controller,
                &ui.as_weak(),
                &directory_cache,
                &trash_state,
                &ops_engine,
                &library_state,
            );
            drain_network_commands(&mut app);
            let quitting = app.quitting;
            refresh_ui(
                &ui,
                &mut app,
                &controller,
                &directory_cache,
                &trash_state,
                &library_state,
            );
            if quitting {
                let _ = slint::quit_event_loop();
            }
        }
    });

    ui.on_request_open({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let directory_cache = Arc::clone(&directory_cache);
        let trash_state = Arc::clone(&trash_state);
        let library_state = Arc::clone(&library_state);
        move |path| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui: GUI state lock poisoned; open dropped");
                return;
            };
            // Bare names join the current root; absolute paths pass through.
            let target = resolve_open_target(&app.root, path.as_ref());
            app.handle_action(GuiAction::Open(target));
            refresh_ui(
                &ui,
                &mut app,
                &controller,
                &directory_cache,
                &trash_state,
                &library_state,
            );
        }
    });

    // Sidebar and Home entry points carry stable root keys, resolved
    // against the catalogue in the state machine — never joined onto
    // the current root as a bare label.
    ui.on_request_open_root({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let directory_cache = Arc::clone(&directory_cache);
        let trash_state = Arc::clone(&trash_state);
        let library_state = Arc::clone(&library_state);
        move |key| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui: GUI state lock poisoned; root open dropped");
                return;
            };
            app.open_root_by_key(key.as_ref());
            refresh_ui(
                &ui,
                &mut app,
                &controller,
                &directory_cache,
                &trash_state,
                &library_state,
            );
        }
    });

    ui.on_request_open_home({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let directory_cache = Arc::clone(&directory_cache);
        let trash_state = Arc::clone(&trash_state);
        let library_state = Arc::clone(&library_state);
        move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui: GUI state lock poisoned; home open dropped");
                return;
            };
            app.handle_action(GuiAction::OpenHome);
            refresh_ui(
                &ui,
                &mut app,
                &controller,
                &directory_cache,
                &trash_state,
                &library_state,
            );
        }
    });

    // The "Add network location" dialog passes both field values in
    // one callback (a URI contains ':' characters, so packing them
    // into the `request-action(string)` channel would be ambiguous).
    ui.on_request_save_network({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let directory_cache = Arc::clone(&directory_cache);
        let trash_state = Arc::clone(&trash_state);
        let library_state = Arc::clone(&library_state);
        move |uri, label| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui: GUI state lock poisoned; network save dropped");
                return;
            };
            app.handle_action(GuiAction::SaveNetworkLocation {
                uri: uri.to_string(),
                label: label.to_string(),
            });
            drain_network_commands(&mut app);
            refresh_ui(
                &ui,
                &mut app,
                &controller,
                &directory_cache,
                &trash_state,
                &library_state,
            );
        }
    });

    ui.on_request_select({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let directory_cache = Arc::clone(&directory_cache);
        let trash_state = Arc::clone(&trash_state);
        let library_state = Arc::clone(&library_state);
        move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui: GUI state lock poisoned; select dropped");
                return;
            };
            // The face knows the row count; the state machine does not.
            // Clamp here so the snapshot can never report a phantom row.
            // On the Recycle Bin view the rows are trash entries; in a
            // library view they are the mirrored collection items.
            let count = if app.trash_open() {
                app.trash_entries().len()
            } else if app.library_open.is_some() {
                app.library_entries().len()
            } else {
                ui.get_rows().row_count()
            };
            let mut selected = index.max(0) as usize;
            if count > 0 && selected >= count {
                selected = count - 1;
            }
            app.handle_action(GuiAction::Select(selected));
            refresh_ui(
                &ui,
                &mut app,
                &controller,
                &directory_cache,
                &trash_state,
                &library_state,
            );
        }
    });

    ui.on_request_tab({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        let directory_cache = Arc::clone(&directory_cache);
        let trash_state = Arc::clone(&trash_state);
        let library_state = Arc::clone(&library_state);
        move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui: GUI state lock poisoned; tab switch dropped");
                return;
            };
            app.active_tab = (index.max(0) as usize).min(app.tabs.len().saturating_sub(1));
            app.root = app
                .tabs
                .get(app.active_tab)
                .cloned()
                .unwrap_or_else(|| app.root.clone());
            // A tab switch is a directory view: leave the bin and any
            // library collection behind.
            app.trash_open = false;
            app.library_open = None;
            app.clear_confirms();
            app.status = format!("Tab {}", app.active_tab + 1);
            refresh_ui(
                &ui,
                &mut app,
                &controller,
                &directory_cache,
                &trash_state,
                &library_state,
            );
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
    directory_cache: SharedDirectoryCache,
    trash_state: SharedTrashState,
    ops_engine: SharedOpsEngine,
    library_state: SharedLibraryState,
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
        let directory_cache = Arc::clone(&directory_cache);
        let trash_state = Arc::clone(&trash_state);
        let manager = manager.clone();
        let ops_engine = Arc::clone(&ops_engine);
        let library_state = Arc::clone(&library_state);
        if let Err(error) = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                eprintln!("sovera-gui: GUI state lock poisoned; hotkey dropped");
                return;
            };
            dispatch(&ui, &mut app, command);
            drain_ext_commands(&mut app, &manager);
            drain_remove_commands(
                &mut app,
                &controller,
                &weak,
                &directory_cache,
                &trash_state,
                &ops_engine,
                &library_state,
            );
            drain_network_commands(&mut app);
            refresh_ui(
                &ui,
                &mut app,
                &controller,
                &directory_cache,
                &trash_state,
                &library_state,
            );
        }) {
            eprintln!("sovera-gui: could not deliver hotkey: {error}");
        }
    });

    if let Err(error) = registration {
        eprintln!("sovera-gui: global shortcuts unavailable: {error}");
    }
}

fn dispatch(ui: &AppWindow, app: &mut GuiApp, command: &str) {
    // Search fields (title bar and palette overlay) ride the same
    // `request-action(string)` channel.
    if let Some(query) = command.strip_prefix("search:") {
        app.handle_action(GuiAction::Search(query.to_owned()));
        return;
    }
    if let Some(index) = command.strip_prefix("palette:") {
        // The click reports the *filtered* position; map it back to the
        // stable command id recorded by `refresh_ui` so filtering can
        // never re-point a click at the wrong command.
        match index.parse::<usize>() {
            Ok(filtered) => {
                match app
                    .palette_results
                    .get(filtered)
                    .and_then(|original| PALETTE_COMMANDS.get(*original))
                {
                    Some(name) => {
                        let name = *name;
                        dispatch(ui, app, name);
                    }
                    None => {
                        eprintln!("sovera-gui: unknown palette result {filtered} in '{command}'")
                    }
                }
            }
            Err(_) => eprintln!("sovera-gui: malformed palette command '{command}'"),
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

    // Recycle Bin row actions ride the same channel, indexed by row
    // position in the mirrored listing (the state machine resolves the
    // entry behind the index; the worker then owns the backend call).
    if let Some(index) = command.strip_prefix("trash-restore:") {
        match index.parse::<usize>() {
            Ok(index) => app.handle_action(GuiAction::RestoreTrash(index)),
            Err(_) => eprintln!("sovera-gui: malformed trash restore command '{command}'"),
        }
        return;
    }
    if let Some(index) = command.strip_prefix("trash-discard:") {
        match index.parse::<usize>() {
            Ok(index) => app.handle_action(GuiAction::DiscardTrash(index)),
            Err(_) => eprintln!("sovera-gui: malformed trash discard command '{command}'"),
        }
        return;
    }

    // Saved-network-location row removal rides the same channel,
    // carrying the row's stable root key ("network:<uri>"); stripping
    // that one prefix recovers the URI verbatim, colons and all.
    if let Some(key) = command.strip_prefix("network-remove:") {
        match key.strip_prefix("network:") {
            Some(uri) => app.handle_action(GuiAction::RequestRemoveNetworkLocation(uri.to_owned())),
            None => eprintln!("sovera-gui: malformed network remove command '{command}'"),
        }
        return;
    }

    // Library row activations ride the same channel: Home rows carry
    // their `library:<slug>` key, library items carry a row index
    // into the mirrored page (the state machine resolves the path).
    if let Some(key) = command.strip_prefix("library-open:") {
        match state::library_collection_for_key(key) {
            Some(collection) => app.handle_action(GuiAction::OpenLibrary(collection)),
            None => eprintln!("sovera-gui: malformed library open command '{command}'"),
        }
        return;
    }
    if let Some(index) = command.strip_prefix("library-open-item:") {
        match index.parse::<usize>() {
            Ok(index) => app.handle_action(GuiAction::OpenLibraryItem(index)),
            Err(_) => eprintln!("sovera-gui: malformed library item command '{command}'"),
        }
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
            // Esc also disarms every pending confirmation and closes
            // the "Add network location" dialog.
            app.clear_confirms();
            app.network_add_open = false;
            app.status = String::from("Ready");
        }
        "next-pane" => {
            let count = app.tabs.len().max(1);
            app.active_tab = (app.active_tab + 1) % count;
            // Keep the browsing root in sync with the newly active tab,
            // like the tab-click path does; advancing only the index left
            // both panes showing the previous tab's directory.
            if let Some(tab) = app.tabs.get(app.active_tab).cloned() {
                app.root = tab;
            }
            app.trash_open = false;
            app.library_open = None;
            app.clear_confirms();
            app.status = format!("Pane {}", app.active_tab + 1);
        }
        "down" => {
            // On Home the selection walks the flattened landing entries
            // (roots and library collections), not file rows (which the
            // Home view does not show); on the Recycle Bin it walks the
            // mirrored trash entries; in a library view it walks the
            // mirrored collection items.
            let count = if app.trash_open() {
                app.trash_entries().len()
            } else if app.library_open.is_some() {
                app.library_entries().len()
            } else if app.home_open {
                app.home_activations().len()
            } else {
                ui.get_rows().row_count()
            };
            let next = if count == 0 {
                0
            } else {
                (app.selected + 1).min(count - 1)
            };
            app.handle_action(GuiAction::Select(next));
        }
        "up-row" => app.handle_action(GuiAction::Select(app.selected.saturating_sub(1))),
        "parent" | "Parent" => app.handle_action(GuiAction::Up),
        "back" | "Back" => app.handle_action(GuiAction::Back),
        "forward" | "Forward" => app.handle_action(GuiAction::Forward),
        "open" | "Open" => {
            if app.trash_open() {
                // `l`/Enter (and Space, via its own command below) on a
                // trash row restores the highlighted entry, mirroring
                // Enter opening the highlighted file row.
                app.handle_action(GuiAction::RestoreTrash(app.selected));
            } else if app.library_open.is_some() {
                // `l`/Enter in a library view opens the highlighted
                // item by its path, exactly like a row tap.
                app.handle_action(GuiAction::OpenLibraryItem(app.selected));
            } else if app.home_open {
                // `l`/Enter on Home activates the highlighted landing
                // entry through the same resolution as a click: a
                // catalogue root, or a library collection.
                match app.home_activation_at(app.selected) {
                    Some(HomeActivation::Root(id)) => app.handle_action(GuiAction::OpenRoot(id)),
                    Some(HomeActivation::Library(collection)) => {
                        app.handle_action(GuiAction::OpenLibrary(collection))
                    }
                    None => {}
                }
            } else {
                let action = open_action(ui, app);
                app.handle_action(action);
            }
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
        "trash-open" => app.handle_action(GuiAction::OpenTrash),
        "trash-empty" => app.handle_action(GuiAction::EmptyTrash),
        "trash-confirm" => app.handle_action(GuiAction::ConfirmTrash),
        "trash-cancel" => app.handle_action(GuiAction::CancelTrash),
        "trash-restore-selected" => app.handle_action(GuiAction::RestoreTrash(app.selected)),
        "trash-discard-selected" => app.handle_action(GuiAction::DiscardTrash(app.selected)),
        "network-add-open" => app.handle_action(GuiAction::OpenNetworkAdd),
        "network-add-cancel" => app.handle_action(GuiAction::CancelNetworkAdd),
        "network-remove-confirm" => app.handle_action(GuiAction::ConfirmRemoveNetworkLocation),
        "network-remove-cancel" => app.handle_action(GuiAction::CancelRemoveNetworkLocation),
        "delete-selected" => {
            // Delete key in the directory view: resolve the highlighted
            // row (the same model read `open` uses) and hand the state
            // machine the target plus its backend's trash capabilities;
            // the recycle-policy outcome lives there.
            if app.trash_open() || app.home_open || app.library_open.is_some() {
                app.set_status("No file selected to delete");
            } else if let Some(row) = ui.get_rows().row_data(app.selected) {
                let name = row.name.to_string();
                if name.is_empty() || name.starts_with('↑') {
                    app.set_status("No file selected to delete");
                } else {
                    let target = resolve_open_target(&app.root, &name);
                    let caps = remove_caps_for(&target);
                    app.request_remove(vec![target], caps);
                }
            } else {
                app.set_status("No file selected to delete");
            }
        }
        "Open file…" => match sovera_gui_native::NativeBridge::open_file() {
            // Actually open the picked file's parent listing selection:
            // merely writing the path into the status line opened nothing
            // while implying success.
            Some(path) => {
                let target = resolve_open_target(&app.root, &path);
                app.handle_action(GuiAction::Open(target));
            }
            None => app.status = String::from("File dialog cancelled"),
        },
        "Pick folder…" => match sovera_gui_native::NativeBridge::pick_folder() {
            Some(path) => {
                let target = resolve_open_target(&app.root, &path);
                app.handle_action(GuiAction::Open(target));
            }
            None => app.status = String::from("Folder dialog cancelled"),
        },
        "Save preview…" => {
            let suggested = ui
                .get_rows()
                .row_data(app.selected)
                .map(|row| row.name.to_string())
                .unwrap_or_else(|| String::from("sovera-preview.txt"));
            match sovera_gui_native::NativeBridge::save_file(&suggested) {
                Some(path) => {
                    // Write the displayed preview text for real, and only
                    // report success once the bytes are on disk.
                    let detail = ui.get_preview_detail().to_string();
                    app.status = match std::fs::write(&path, &detail) {
                        Ok(()) => format!("Preview saved: {path}"),
                        Err(error) => format!("Cannot save preview: {error}"),
                    };
                }
                None => app.status = String::from("Save dialog cancelled"),
            }
        }
        _ => eprintln!("sovera-gui: unknown command '{command}'"),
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
    // Same canonical join as every other face-supplied open (see
    // `resolve_open_target`): no OS-separator PathBuf joins here either.
    GuiAction::Open(resolve_open_target(&app.root, &name))
}

/// One listing/preview job for the directory worker.
#[derive(Clone)]
struct ListingRequest {
    root: String,
    selected: usize,
    marks: std::collections::BTreeSet<usize>,
}

/// Last completed listing (and preview) plus single-flight bookkeeping.
///
/// Written only by worker threads (result) and the UI thread (requests);
/// `refresh_ui` reads it without performing any I/O. `generation` is the
/// latest spawned job; results from older generations are stale-dropped.
struct DirectoryCache {
    root: Option<String>,
    rows: Vec<FileRow>,
    preview_key: Option<(String, String)>,
    preview_kind: String,
    preview_detail: String,
    error: Option<String>,
    generation: u64,
    in_flight: Option<u64>,
    pending: Option<ListingRequest>,
}

impl DirectoryCache {
    fn new() -> Self {
        Self {
            root: None,
            rows: Vec::new(),
            preview_key: None,
            preview_kind: String::new(),
            preview_detail: String::new(),
            error: None,
            generation: 0,
            in_flight: None,
            pending: None,
        }
    }
}

type SharedDirectoryCache = Arc<Mutex<DirectoryCache>>;

fn lock_cache(cache: &Mutex<DirectoryCache>) -> MutexGuard<'_, DirectoryCache> {
    cache.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Single-flight bookkeeping for recycle-bin work.
///
/// Mirrors the directory cache discipline: at most one trash worker (a
/// listing or one queued operation, each of which ends in a fresh
/// listing) runs at a time; further commands queue here and stale
/// refresh requests coalesce into one follow-up listing. Written only
/// by the UI thread (drive) and worker threads (clearing `in_flight`).
struct TrashWorkerState {
    in_flight: bool,
    queued: Vec<TrashCommand>,
}

impl TrashWorkerState {
    fn new() -> Self {
        Self {
            in_flight: false,
            queued: Vec::new(),
        }
    }
}

type SharedTrashState = Arc<Mutex<TrashWorkerState>>;

fn lock_trash_state(state: &Mutex<TrashWorkerState>) -> MutexGuard<'_, TrashWorkerState> {
    state.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Single-flight bookkeeping for desktop library queries.
///
/// Mirrors the directory/trash discipline: at most one query runs
/// at a time, results carry the generation that spawned them, and a
/// page whose generation (or collection) no longer matches is
/// stale-dropped instead of repainting over the current view.
struct LibraryWorkerState {
    generation: u64,
    in_flight: Option<u64>,
}

impl LibraryWorkerState {
    fn new() -> Self {
        Self {
            generation: 0,
            in_flight: None,
        }
    }
}

type SharedLibraryState = Arc<Mutex<LibraryWorkerState>>;

fn lock_library_state(state: &Mutex<LibraryWorkerState>) -> MutexGuard<'_, LibraryWorkerState> {
    state.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Spawns the library query for the showing collection when the
/// mirror is stale and no query is in flight. Called from
/// `refresh_ui` on the UI thread; performs no I/O itself — the
/// walk runs on the spawned worker thread through
/// [`preview::library_query`].
fn drive_library_work(
    app: &mut GuiApp,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<AppWindow>,
    library_state: &SharedLibraryState,
    cache: &SharedDirectoryCache,
    trash_state: &SharedTrashState,
) {
    let Some(collection) = app.library_open() else {
        return;
    };
    if !app.library_stale() {
        return;
    }
    let generation = {
        let mut guard = lock_library_state(library_state);
        if guard.in_flight.is_some() {
            return;
        }
        guard.generation += 1;
        guard.in_flight = Some(guard.generation);
        guard.generation
    };
    let worker_state = Arc::clone(library_state);
    let handler_state = Arc::clone(library_state);
    let handler_controller = Arc::clone(controller);
    let handler_cache = Arc::clone(cache);
    let handler_trash_state = Arc::clone(trash_state);
    let handler_weak = weak.clone();
    std::thread::spawn(move || {
        let result = preview::library_query(collection);
        {
            let mut guard = lock_library_state(&worker_state);
            if guard.in_flight == Some(generation) {
                guard.in_flight = None;
            }
        }
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_library_result(
                &handler_weak,
                &handler_controller,
                &handler_state,
                &handler_cache,
                &handler_trash_state,
                generation,
                collection,
                result,
            );
        }) {
            eprintln!("sovera-gui: library wake-up failed: {error}");
        }
    });
}

/// UI-thread completion for one library generation: stale results
/// are dropped, the current generation applies its page (or error)
/// through the state machine's still-open guard, then the normal
/// refresh drives any follow-up the user queued meanwhile (for
/// example a newer collection opened during the query).
#[allow(clippy::too_many_arguments)]
fn apply_library_result(
    weak: &slint::Weak<AppWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    library_state: &SharedLibraryState,
    cache: &SharedDirectoryCache,
    trash_state: &SharedTrashState,
    generation: u64,
    collection: LibraryCollection,
    result: Result<LibraryPage, String>,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui: GUI state lock poisoned; library result dropped");
        return;
    };
    if lock_library_state(library_state).generation == generation {
        match result {
            Ok(page) => {
                app.set_library_page(collection, page);
            }
            Err(error) => {
                eprintln!("sovera-gui: Cannot load library collection: {error}");
                app.set_library_error(collection, error);
            }
        }
    }
    refresh_ui(&ui, &mut app, controller, cache, trash_state, library_state);
}

/// Drains queued commands from the state machine and spawns the next
/// trash worker when the bin is showing and none is in flight: queued
/// operations first (each ending in a fresh listing), then a stale
/// listing. Called from `refresh_ui` on the UI thread; performs no I/O.
fn drive_trash_work(
    app: &mut GuiApp,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<AppWindow>,
    trash_state: &SharedTrashState,
    cache: &SharedDirectoryCache,
    library_state: &SharedLibraryState,
) {
    let commands = app.take_trash_commands();
    if !commands.is_empty() {
        lock_trash_state(trash_state).queued.extend(commands);
    }
    if !app.trash_open() {
        return;
    }
    let command = {
        let mut guard = lock_trash_state(trash_state);
        if guard.in_flight {
            return;
        }
        if guard.queued.is_empty() {
            if !app.trash_stale() {
                return;
            }
            guard.in_flight = true;
            None
        } else {
            guard.in_flight = true;
            Some(guard.queued.remove(0))
        }
    };
    match command {
        Some(command) => {
            spawn_trash_op(trash_state, controller, weak, cache, library_state, command)
        }
        None => spawn_trash_listing(trash_state, controller, weak, cache, library_state),
    }
}

/// Spawns the trash listing worker. The result is applied on the UI
/// thread through `invoke_from_event_loop`, exactly like directory
/// listings; even if that wake-up is dropped the next refresh drives a
/// follow-up because the applied listing clears the stale flag.
fn spawn_trash_listing(
    trash_state: &SharedTrashState,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<AppWindow>,
    cache: &SharedDirectoryCache,
    library_state: &SharedLibraryState,
) {
    let worker_state = Arc::clone(trash_state);
    let handler_state = Arc::clone(trash_state);
    let handler_controller = Arc::clone(controller);
    let handler_cache = Arc::clone(cache);
    let handler_weak = weak.clone();
    let handler_library_state = Arc::clone(library_state);
    std::thread::spawn(move || {
        let result = preview::trash_listing();
        lock_trash_state(&worker_state).in_flight = false;
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_trash_listing_result(
                &handler_weak,
                &handler_controller,
                &handler_state,
                &handler_cache,
                result,
                &handler_library_state,
            );
        }) {
            eprintln!("sovera-gui: trash listing wake-up failed: {error}");
        }
    });
}

/// Spawns one operation worker: the command runs against the backend,
/// then the bin is re-listed, and both results are applied together so
/// the mirror always reflects backend truth after the operation.
fn spawn_trash_op(
    trash_state: &SharedTrashState,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<AppWindow>,
    cache: &SharedDirectoryCache,
    library_state: &SharedLibraryState,
    command: TrashCommand,
) {
    let worker_state = Arc::clone(trash_state);
    let handler_state = Arc::clone(trash_state);
    let handler_controller = Arc::clone(controller);
    let handler_cache = Arc::clone(cache);
    let handler_weak = weak.clone();
    let handler_library_state = Arc::clone(library_state);
    std::thread::spawn(move || {
        let result = preview::trash_op_and_list(&command);
        lock_trash_state(&worker_state).in_flight = false;
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_trash_op_result(
                &handler_weak,
                &handler_controller,
                &handler_state,
                &handler_cache,
                command,
                result,
                &handler_library_state,
            );
        }) {
            eprintln!("sovera-gui: trash operation wake-up failed: {error}");
        }
    });
}

/// Trash capabilities of the backend that owns `target`, resolved
/// through the mount-table seam (a pure scheme lookup, no I/O, so it
/// is safe on the dispatch path). An unresolvable target fails closed
/// to `unsupported`: the recycle policy then asks before any
/// permanent deletion instead of assuming a bin exists.
fn remove_caps_for(target: &str) -> sovera_vfs::TrashCaps {
    let mounts = sovera_core::MountTable::with_local_backend();
    sovera_core::VfsPath::parse(target)
        .ok()
        .and_then(|path| mounts.backend_for(&path).ok())
        .map_or_else(sovera_vfs::TrashCaps::unsupported, |backend| {
            backend.trash_caps()
        })
}

/// The session ops engine shared by the remove and undo workers.
type SharedOpsEngine = Arc<Mutex<sovera_core::OpsEngine>>;

/// Drains queued directory-listing removals and spawns one execution
/// worker per command, oldest first (the drain pattern the extension
/// commands use). Called on the event-loop thread after every
/// dispatch; performs no I/O itself.
fn drain_remove_commands(
    app: &mut GuiApp,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<AppWindow>,
    cache: &SharedDirectoryCache,
    trash_state: &SharedTrashState,
    engine: &SharedOpsEngine,
    library_state: &SharedLibraryState,
) {
    for command in app.take_remove_commands() {
        spawn_remove_op(
            controller,
            weak,
            cache,
            trash_state,
            engine,
            library_state,
            command,
        );
    }
}

/// Spawns the worker for one queued removal: the command's already
/// policy-resolved mode is executed through the shared ops engine
/// against the mount-table backend, then the outcome (including
/// whether an undo inverse was recorded) is applied on the UI thread
/// and the directory cache invalidated so the listing re-reads.
fn spawn_remove_op(
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<AppWindow>,
    cache: &SharedDirectoryCache,
    trash_state: &SharedTrashState,
    engine: &SharedOpsEngine,
    library_state: &SharedLibraryState,
    command: RemoveCommand,
) {
    let worker_engine = Arc::clone(engine);
    let handler_controller = Arc::clone(controller);
    let handler_cache = Arc::clone(cache);
    let handler_trash_state = Arc::clone(trash_state);
    let handler_weak = weak.clone();
    let handler_library_state = Arc::clone(library_state);
    std::thread::spawn(move || {
        let result = execute_remove(&worker_engine, &command);
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_remove_op_result(
                &handler_weak,
                &handler_controller,
                &handler_cache,
                &handler_trash_state,
                command,
                result,
                &handler_library_state,
            );
        }) {
            eprintln!("sovera-gui: remove wake-up failed: {error}");
        }
    });
}

/// Executes one queued removal on the worker thread and reports
/// whether the shared engine recorded a new undo inverse (for a
/// trash removal, core's verified `RestoreTrash`). The depth is
/// compared before and after execution, so a stale inverse from an
/// earlier operation never masquerades as this removal's restore.
fn execute_remove(engine: &SharedOpsEngine, command: &RemoveCommand) -> Result<bool, String> {
    let RemoveCommand::Remove { paths, mode } = command;
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        entries.push(sovera_core::VfsPath::parse(path).map_err(|error| error.to_string())?);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let mut guard = engine
        .lock()
        .map_err(|_| String::from("ops engine lock poisoned"))?;
    let before = guard.undo_len();
    let plan = sovera_core::OpsEngine::plan_remove(&entries, *mode);
    let journal = runtime
        .block_on(guard.execute(plan))
        .map_err(|error| error.to_string())?;
    let undo_available = guard.undo_len() > before;
    drop(guard);
    if let Some((_, message)) = journal.failed.first() {
        return Err(message.clone());
    }
    Ok(undo_available)
}

/// UI-thread completion for one removal worker: applies the outcome
/// to the state machine, invalidates the directory cache (the removed
/// row must leave the listing), repaints, and drives follow-up work.
fn apply_remove_op_result(
    weak: &slint::Weak<AppWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    cache: &SharedDirectoryCache,
    trash_state: &SharedTrashState,
    command: RemoveCommand,
    result: Result<bool, String>,
    library_state: &SharedLibraryState,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui: GUI state lock poisoned; remove result dropped");
        return;
    };
    app.apply_remove_result(&command, result);
    invalidate_directory_cache(cache);
    refresh_ui(&ui, &mut app, controller, cache, trash_state, library_state);
}

/// Drops the cached listing so the next refresh re-reads the
/// directory from the backend (used after a removal or an undo
/// changed what is on disk).
fn invalidate_directory_cache(cache: &SharedDirectoryCache) {
    let mut guard = lock_cache(cache);
    guard.root = None;
    guard.preview_key = None;
    guard.preview_kind.clear();
    guard.preview_detail.clear();
    guard.error = None;
}

/// Ctrl+Z: applies the shared engine's most recent undo inverse on a
/// worker (for a trash removal that is core's recorded
/// `RestoreTrash`), then reports the outcome in the status line.
fn spawn_remove_undo(
    controller: Arc<Mutex<GuiApp>>,
    weak: slint::Weak<AppWindow>,
    cache: SharedDirectoryCache,
    trash_state: SharedTrashState,
    engine: SharedOpsEngine,
    library_state: SharedLibraryState,
) {
    std::thread::spawn(move || {
        let result = execute_undo(&engine);
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_undo_result(
                &weak,
                &controller,
                &cache,
                &trash_state,
                result,
                &library_state,
            );
        }) {
            eprintln!("sovera-gui: undo wake-up failed: {error}");
        }
    });
}

/// Runs one engine undo on the worker thread, reporting the restored
/// entry's path when the applied inverse was a trash restore.
fn execute_undo(engine: &SharedOpsEngine) -> Result<Option<String>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let mut guard = engine
        .lock()
        .map_err(|_| String::from("ops engine lock poisoned"))?;
    let applied = runtime
        .block_on(guard.undo())
        .map_err(|error| error.to_string())?;
    Ok(applied.map(|op| match op {
        sovera_core::Op::RestoreTrash { path } => path.as_str().to_owned(),
        other => format!("{other:?}"),
    }))
}

/// UI-thread completion for one undo worker: reports the outcome in
/// the status line, invalidates the listing, and repaints.
fn apply_undo_result(
    weak: &slint::Weak<AppWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    cache: &SharedDirectoryCache,
    trash_state: &SharedTrashState,
    result: Result<Option<String>, String>,
    library_state: &SharedLibraryState,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui: GUI state lock poisoned; undo result dropped");
        return;
    };
    app.set_status(match result {
        Ok(Some(path)) => {
            let name = path
                .rsplit('/')
                .next()
                .filter(|segment| !segment.is_empty())
                .unwrap_or(path.as_str());
            format!("Restored {name}")
        }
        Ok(None) => String::from("Nothing to undo"),
        Err(error) => format!("Cannot undo: {error}"),
    });
    invalidate_directory_cache(cache);
    refresh_ui(&ui, &mut app, controller, cache, trash_state, library_state);
}

type TrashListingResult = Result<(Vec<TrashEntryView>, sovera_vfs::TrashCaps), String>;

/// UI-thread completion for one trash listing: applies the mirror (or
/// the error status), repaints, and drives any queued follow-up work.
fn apply_trash_listing_result(
    weak: &slint::Weak<AppWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    trash_state: &SharedTrashState,
    cache: &SharedDirectoryCache,
    result: TrashListingResult,
    library_state: &SharedLibraryState,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui: GUI state lock poisoned; trash listing dropped");
        return;
    };
    match result {
        Ok((entries, caps)) => app.set_trash_listing(entries, caps),
        Err(error) => {
            eprintln!("sovera-gui: Cannot list Recycle Bin: {error}");
            app.set_trash_listing_error(error);
        }
    }
    refresh_ui(&ui, &mut app, controller, cache, trash_state, library_state);
}

/// UI-thread completion for one trash operation: applies the refreshed
/// mirror with the operation outcome in the status line.
fn apply_trash_op_result(
    weak: &slint::Weak<AppWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    trash_state: &SharedTrashState,
    cache: &SharedDirectoryCache,
    command: TrashCommand,
    result: preview::TrashOpOutcome,
    library_state: &SharedLibraryState,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui: GUI state lock poisoned; trash result dropped");
        return;
    };
    let (op_result, listing) = result;
    match listing {
        Ok((entries, caps)) => app.apply_trash_result(&command, op_result, entries, caps),
        Err(error) => {
            // The refresh failed: surface both failures in the status
            // line and keep the previous mirror untouched.
            let detail = match op_result {
                Ok(()) => error,
                Err(op_error) => format!("{op_error}; listing failed: {error}"),
            };
            eprintln!("sovera-gui: Cannot list Recycle Bin: {detail}");
            app.set_trash_listing_error(detail);
        }
    }
    refresh_ui(&ui, &mut app, controller, cache, trash_state, library_state);
}

/// Refreshes the window from the cache (purely in-memory) and, when the
/// cache does not cover the current root/selection, queues a background
/// listing. No filesystem work — listing or preview — ever runs here, on
/// the UI thread, whatever the triggering callback was.
fn refresh_ui(
    ui: &AppWindow,
    app: &mut GuiApp,
    controller: &Arc<Mutex<GuiApp>>,
    cache: &SharedDirectoryCache,
    trash_state: &SharedTrashState,
    library_state: &SharedLibraryState,
) {
    apply_cached_ui(ui, app, cache);
    drive_trash_work(
        app,
        controller,
        &ui.as_weak(),
        trash_state,
        cache,
        library_state,
    );
    drive_library_work(
        app,
        controller,
        &ui.as_weak(),
        library_state,
        cache,
        trash_state,
    );
    let request = ListingRequest {
        root: app.root.clone(),
        selected: app.selected,
        marks: app.marks.clone(),
    };
    let needs = {
        let guard = lock_cache(cache);
        directory_needs_listing(&guard, &request)
    };
    // The Home landing is catalogue data, not a directory listing: while
    // it shows, no listing work is queued for the startup root. The same
    // holds for the Recycle Bin and library views, whose work is
    // driven above.
    if needs && !app.home_open && !app.trash_open && app.library_open.is_none() {
        maybe_spawn_listing(cache, controller, &ui.as_weak(), request);
    }
}

/// Whether `cache` already covers `request` (and its preview), so a refresh
/// after an unrelated callback (selection, palette toggle) does no work.
fn directory_needs_listing(cache: &DirectoryCache, request: &ListingRequest) -> bool {
    if cache.root.as_deref() != Some(request.root.as_str()) {
        return true;
    }
    if cache.error.is_some() {
        return true;
    }
    let selected_name = cache
        .rows
        .get(request.selected)
        .map(|row| row.name.to_string());
    match (&cache.preview_key, &selected_name) {
        (Some((root, name)), Some(selected)) => root != &request.root || name != selected,
        (None, None) => false,
        (Some(_), None) | (None, Some(_)) => true,
    }
}

/// Applies the cached snapshot to the window. Performs no I/O and spawns no
/// work; safe to call after every callback while a listing is in flight.
fn apply_cached_ui(ui: &AppWindow, app: &mut GuiApp, cache: &SharedDirectoryCache) {
    let (hit, rows, preview_key, preview_kind, preview_detail, has_error) = {
        let guard = lock_cache(cache);
        let hit = guard.root.as_deref() == Some(app.root.as_str());
        (
            hit,
            if hit { guard.rows.clone() } else { Vec::new() },
            guard.preview_key.clone(),
            guard.preview_kind.clone(),
            guard.preview_detail.clone(),
            guard.error.is_some(),
        )
    };
    // The face knows the row count; clamp the selection to it so the
    // snapshot never reports a phantom row-head. On Home the selection
    // indexes landing entries instead, on the Recycle Bin it indexes
    // trash entries and in a library view it indexes collection
    // items, so the file-row clamp must not reset it there (the
    // mirror setters clamp against their own rows).
    if !app.home_open && !app.trash_open && app.library_open.is_none() && app.selected >= rows.len()
    {
        app.selected = rows.len().saturating_sub(1);
    }
    // A listing that just recovered clears its stale error status (errors
    // themselves are set once, by `apply_listing_result`). The bin and
    // library views own their status sentences while they show.
    if !app.trash_open
        && app.library_open.is_none()
        && hit
        && !has_error
        && app.status.starts_with("Cannot list ")
    {
        app.set_status("Ready");
    }
    let _ = apply_snapshot(ui, &app.snapshot_state());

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
    // Home landing and sidebar root models (Explorer slice 1). Built
    // from the seeded catalogue on every refresh — a handful of rows —
    // so selection highlight and capacity text always match the state.
    let (sections, home_total) = home_models(app);
    let [
        quick_access,
        partitions,
        primary_folders,
        library,
        network,
        trash,
    ] = sections;
    ui.set_home_open(app.home_open);
    ui.set_home_quick_access(roots_model(quick_access));
    ui.set_home_partitions(roots_model(partitions.clone()));
    ui.set_home_primary_folders(roots_model(primary_folders));
    ui.set_home_library(roots_model(library));
    ui.set_home_network(roots_model(network));
    ui.set_home_trash(roots_model(trash));
    ui.set_sidebar_partitions(roots_model(partitions));
    ui.set_sidebar_bookmarked(roots_model(
        app.sidebar_bookmarked_entries()
            .into_iter()
            .map(|entry| root_row(entry, false))
            .collect(),
    ));
    ui.set_sidebar_network(roots_model(
        app.sidebar_network_entries()
            .into_iter()
            .map(|entry| root_row(entry, false))
            .collect(),
    ));
    // "Add network location" dialog state. The field texts are owned
    // by the Slint tree while the dialog is open (typing never round-
    // trips through a refresh), and cleared here whenever it closes,
    // so the next opening starts empty and a validation error keeps
    // the typed text for correction.
    ui.set_network_add_open(app.network_add_open());
    if !app.network_add_open() {
        ui.set_network_uri_text(SharedString::from(""));
        ui.set_network_label_text(SharedString::from(""));
    }
    ui.set_network_remove_confirm_open(app.network_remove_confirm().is_some());
    ui.set_network_remove_name(SharedString::from(
        app.network_remove_confirm()
            .map_or("", |confirm| confirm.label.as_str()),
    ));
    if app.home_open {
        // The breadcrumb names the landing itself; typing a path there
        // still opens it through the ordinary request-open channel.
        ui.set_breadcrumb_text(SharedString::from("Home"));
    }
    if app.trash_open {
        ui.set_breadcrumb_text(SharedString::from("Recycle Bin"));
    }
    if let Some(collection) = app.library_open() {
        ui.set_breadcrumb_text(SharedString::from(state::library_collection_label(
            collection,
        )));
    }
    // Library view models and state, projected from the mirror on
    // every refresh like the trash models above.
    ui.set_library_open(app.library_open.is_some());
    ui.set_library_title(SharedString::from(
        app.library_open()
            .map(state::library_collection_label)
            .unwrap_or(""),
    ));
    ui.set_library_rows(library_rows_model(app));
    ui.set_library_loading(app.library_loading());
    ui.set_library_truncated(app.library_truncated());
    ui.set_library_list_error(SharedString::from(app.library_error().unwrap_or("")));
    // Recycle Bin view models and confirmation state, projected from the
    // mirror on every refresh like the Home models above.
    ui.set_trash_open(app.trash_open);
    ui.set_trash_rows(trash_rows_model(app));
    ui.set_trash_loading(app.trash_loading());
    ui.set_trash_supported(app.trash_supported());
    ui.set_trash_can_restore(app.trash_caps().restore);
    ui.set_trash_can_discard(app.trash_caps().discard);
    ui.set_trash_can_empty(app.trash_caps().empty);
    ui.set_trash_list_error(SharedString::from(app.trash_error().unwrap_or("")));
    match app.remove_confirm() {
        // Kind 3 is the delete-from-listing permanent confirmation:
        // the same dialog component, framed as a permanent deletion
        // because no recycle bin exists on the owning backend.
        Some(RemoveConfirm::Permanent { name, .. }) => {
            ui.set_trash_confirm_kind(3);
            ui.set_trash_confirm_name(SharedString::from(name.as_str()));
        }
        None => match app.trash_confirm() {
            Some(TrashConfirm::Discard { name, .. }) => {
                ui.set_trash_confirm_kind(1);
                ui.set_trash_confirm_name(SharedString::from(name.as_str()));
            }
            Some(TrashConfirm::Empty) => {
                ui.set_trash_confirm_kind(2);
                ui.set_trash_confirm_name(SharedString::from(""));
            }
            None => {
                ui.set_trash_confirm_kind(0);
                ui.set_trash_confirm_name(SharedString::from(""));
            }
        },
    }
    let item_total = if app.trash_open {
        app.trash_entries().len()
    } else if app.library_open.is_some() {
        app.library_entries().len()
    } else if app.home_open {
        home_total
    } else {
        rows.len()
    };
    ui.set_item_count(SharedString::from(format!("{item_total} items")));
    ui.set_view_name(SharedString::from(app.view.label()));
    ui.set_active_pane(SharedString::from(format!("Pane {}", app.active_tab + 1)));

    // On Home, on the Recycle Bin and in a library view there is no
    // file selection to preview, whatever a stale directory cache
    // still holds.
    let selection = if app.home_open || app.trash_open || app.library_open.is_some() {
        None
    } else {
        rows.get(app.selected)
    };
    let size = selection.map_or(String::from("0 B"), |row| row.size.to_string());
    ui.set_selection_size(SharedString::from(format!("Selected: {size}")));

    match selection {
        Some(row) => {
            ui.set_preview_name(row.name.clone());
            let key = (app.root.clone(), row.name.to_string());
            if hit && preview_key.as_ref() == Some(&key) {
                ui.set_preview_kind(SharedString::from(preview_kind.as_str()));
                ui.set_preview_detail(SharedString::from(preview_detail.as_str()));
            } else {
                // Metadata is already known; the summary arrives with the
                // background preview read for this selection.
                ui.set_preview_kind(row.kind.clone());
                ui.set_preview_detail(SharedString::from(format!(
                    "Loading preview…\nModified: {}\nSize: {}",
                    row.modified, row.size
                )));
            }
        }
        None => {
            ui.set_preview_name(SharedString::from(""));
            ui.set_preview_kind(SharedString::from("Nothing selected"));
            ui.set_preview_detail(SharedString::from("Select a file to preview"));
        }
    }

    // Record the stable command ids behind the displayed (filtered)
    // results, so a click maps back to the command the user saw.
    let ids = palette_result_ids(&app.search);
    app.palette_results = ids.clone();
    ui.set_palette_results(strings_model(
        ids.iter()
            .map(|index| SharedString::from(PALETTE_COMMANDS[*index]))
            .collect(),
    ));
}

/// Spawns the single in-flight listing worker for `request`, or queues it
/// as pending when a worker is already running (latest request wins, so a
/// burst of selection changes coalesces into one follow-up listing).
fn maybe_spawn_listing(
    cache: &SharedDirectoryCache,
    controller: &Arc<Mutex<GuiApp>>,
    weak: &slint::Weak<AppWindow>,
    request: ListingRequest,
) {
    let generation = {
        let mut guard = lock_cache(cache);
        if guard.in_flight.is_some() {
            guard.pending = Some(request);
            return;
        }
        guard.generation += 1;
        guard.in_flight = Some(guard.generation);
        guard.generation
    };
    let worker_cache = Arc::clone(cache);
    let handler_cache = Arc::clone(cache);
    let handler_controller = Arc::clone(controller);
    let handler_weak = weak.clone();
    std::thread::spawn(move || {
        let result = match preview::rows_for(&request.root, &request.marks) {
            Ok(rows) => {
                let preview = rows.get(request.selected).map(|row| {
                    let (kind, summary) =
                        preview::preview_for_row(&request.root, row.name.as_str());
                    (
                        row.name.to_string(),
                        kind,
                        format!("{summary}\nModified: {}\nSize: {}", row.modified, row.size),
                    )
                });
                Ok((rows, preview))
            }
            Err(error) => Err(error),
        };
        {
            let mut guard = lock_cache(&worker_cache);
            if guard.generation == generation {
                match result {
                    Ok((rows, preview)) => {
                        guard.root = Some(request.root.clone());
                        guard.rows = rows;
                        guard.error = None;
                        match preview {
                            Some((name, kind, detail)) => {
                                guard.preview_key = Some((request.root.clone(), name));
                                guard.preview_kind = kind;
                                guard.preview_detail = detail;
                            }
                            None => {
                                guard.preview_key = None;
                                guard.preview_kind.clear();
                                guard.preview_detail.clear();
                            }
                        }
                    }
                    Err(error) => {
                        guard.root = Some(request.root.clone());
                        guard.rows = Vec::new();
                        guard.error = Some(error);
                        guard.preview_key = None;
                    }
                }
                guard.in_flight = None;
            }
        }
        // The cache already holds the result, so even if this wake-up is
        // dropped the next `refresh_ui` applies it; the wake-up only needs
        // to repaint promptly and to spawn any pending follow-up.
        if let Err(error) = slint::invoke_from_event_loop(move || {
            apply_listing_result(
                &handler_weak,
                &handler_controller,
                &handler_cache,
                generation,
            );
        }) {
            eprintln!("sovera-gui: listing wake-up failed: {error}");
        }
    });
}

/// UI-thread completion handler for one listing generation: drops stale
/// results, surfaces a listing error in the (visible) status line once,
/// repaints from the cache, and spawns the pending follow-up if any.
fn apply_listing_result(
    weak: &slint::Weak<AppWindow>,
    controller: &Arc<Mutex<GuiApp>>,
    cache: &SharedDirectoryCache,
    generation: u64,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Ok(mut app) = controller.lock() else {
        eprintln!("sovera-gui: GUI state lock poisoned; listing result dropped");
        return;
    };
    let (root, error, pending) = {
        let mut guard = lock_cache(cache);
        let stale = guard.generation != generation;
        let pending = guard.pending.take();
        let error = if stale { None } else { guard.error.clone() };
        (guard.root.clone(), error, pending)
    };
    if let Some(error) = &error
        && root.as_deref() == Some(app.root.as_str())
    {
        let status = format!("Cannot list {}: {error}", listing_label(&app.root));
        eprintln!("sovera-gui: {status}");
        app.set_status(status);
    }
    apply_cached_ui(&ui, &mut app, cache);
    if let Some(next) = pending {
        maybe_spawn_listing(cache, controller, weak, next);
    }
}

/// Status label for a root: SAF URIs are opaque tokens and never printed.
fn listing_label(root: &str) -> &str {
    if root.starts_with("sovera://saf/") {
        "SAF root"
    } else {
        root
    }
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
    use super::{palette_result_ids, parse_colour, resolve_open_target};

    #[test]
    fn open_targets_join_bare_names_onto_the_root() {
        assert_eq!(
            resolve_open_target("/home/user", "file.txt"),
            "/home/user/file.txt"
        );
        assert_eq!(resolve_open_target("/home/user", ""), "/home/user");
        assert_eq!(
            resolve_open_target("/home/user", "/etc/hosts"),
            "/etc/hosts"
        );
        let saf = resolve_open_target("sovera://saf/content://x/tree/y", "name");
        assert!(
            saf.starts_with("sovera://saf/") && saf.ends_with("name"),
            "SAF targets must stay scheme URLs: {saf}"
        );
    }

    #[test]
    fn palette_ids_track_the_filtered_display_order() {
        assert_eq!(palette_result_ids(""), (0..14).collect::<Vec<_>>());
        assert_eq!(palette_result_ids("open file"), vec![10]);
        assert!(palette_result_ids("open").contains(&0));
        assert!(palette_result_ids("no-such-command-zzz").is_empty());
    }

    #[test]
    fn colour_parsing_never_panics_on_multibyte_input() {
        assert_eq!(
            parse_colour("#2563eb"),
            slint::Color::from_rgb_u8(0x25, 0x63, 0xeb)
        );
        assert_eq!(parse_colour("red"), slint::Color::from_rgb_u8(0, 0, 0));
        // Six bytes, three two-byte characters: byte-index slicing would
        // panic here; the `get` ranges must degrade to black.
        assert_eq!(parse_colour("#ééé"), slint::Color::from_rgb_u8(0, 0, 0));
    }
}
