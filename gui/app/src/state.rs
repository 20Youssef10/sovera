// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Headless GUI state machine.
//!
//! Every interaction is applied here before any Slint property is touched, so
//! the same actions produce the same snapshot with no windowing system, no
//! display and no filesystem reads. Rendering only mirrors this state.

use std::collections::BTreeSet;
use std::path::Path;

use sovera_core::roots::{NetworkLocation, RootAvailability, RootEntry, RootId, RootRoute};
use sovera_core::{
    BehaviourConfig, LibraryCollection, LibraryItem, LibraryPage, Op, OperationPlan, OpsEngine,
};
use sovera_vfs::{RemoveMode, TrashCaps, TrashEntry, VfsError, VfsPath};

use crate::{GuiAction, GuiError, GuiSnapshot};

/// Back/forward stack sentinel for the Home view.
///
/// Home is a view, not a directory, so it cannot be represented by a root
/// path string without colliding with a real `/` listing (partitions may
/// legitimately root at `/`). Navigation pushes this sentinel when leaving
/// Home; popping it restores the Home view and never becomes `root` or a
/// tab entry.
const HOME_STACK_ENTRY: &str = "sovera://home";

/// Back/forward stack sentinel for the Recycle Bin view.
///
/// The bin is a view over backend-held entries, not a directory, so it
/// gets the same sentinel treatment as Home: pushing the current location
/// before opening it and popping this sentinel restores the bin view
/// without it ever becoming `root` or a tab entry.
const TRASH_STACK_ENTRY: &str = "sovera://trash";

/// Back/forward stack sentinel prefix for a Library collection view.
///
/// Like Home and Trash, a library collection is a view over a query,
/// not a directory: the sentinel `sovera://library/<collection>`
/// rides the same stacks, and `location_entry` emits it while a
/// collection shows so Back/Forward restore the view (and re-query)
/// without the sentinel ever becoming `root` or a tab entry.
const LIBRARY_STACK_PREFIX: &str = "sovera://library/";

/// The five desktop library collections in Home section order.
pub(crate) const LIBRARY_COLLECTIONS: [LibraryCollection; 5] = [
    LibraryCollection::Images,
    LibraryCollection::Audio,
    LibraryCollection::Videos,
    LibraryCollection::Documents,
    LibraryCollection::Recent,
];

/// Collection slug: the one vocabulary shared by the stack sentinel
/// (`sovera://library/<slug>`), the Home row key
/// (`library:<slug>`) and the dispatch protocol strings.
pub(crate) fn library_collection_slug(collection: LibraryCollection) -> &'static str {
    match collection {
        LibraryCollection::Images => "images",
        LibraryCollection::Audio => "audio",
        LibraryCollection::Videos => "videos",
        LibraryCollection::Documents => "documents",
        LibraryCollection::Recent => "recent",
    }
}

fn library_collection_for_slug(slug: &str) -> Option<LibraryCollection> {
    match slug {
        "images" => Some(LibraryCollection::Images),
        "audio" => Some(LibraryCollection::Audio),
        "videos" => Some(LibraryCollection::Videos),
        "documents" => Some(LibraryCollection::Documents),
        "recent" => Some(LibraryCollection::Recent),
        _ => None,
    }
}

/// Host-English label per collection (row captions, view title and
/// status sentences; the localised section heading lives in Slint).
pub(crate) fn library_collection_label(collection: LibraryCollection) -> &'static str {
    match collection {
        LibraryCollection::Images => "Images",
        LibraryCollection::Audio => "Audio",
        LibraryCollection::Videos => "Videos",
        LibraryCollection::Documents => "Documents",
        LibraryCollection::Recent => "Recent",
    }
}

fn library_stack_entry(collection: LibraryCollection) -> String {
    format!("sovera://library/{}", library_collection_slug(collection))
}

/// The collection a stack sentinel names, if `entry` is one.
pub(crate) fn library_collection_for_stack_entry(entry: &str) -> Option<LibraryCollection> {
    entry
        .strip_prefix(LIBRARY_STACK_PREFIX)
        .and_then(library_collection_for_slug)
}

/// The collection a Home library row key (`library:<slug>`) names.
pub(crate) fn library_collection_for_key(key: &str) -> Option<LibraryCollection> {
    key.strip_prefix("library:")
        .and_then(library_collection_for_slug)
}

/// The Home landing sections, in visual order (Explorer desktop slice 1).
///
/// One flattened enumeration of [`GuiApp::home_entries`] drives both
/// the section models and Home keyboard navigation, so the highlighted row,
/// the `j`/`k` clamp and `l`/Enter activation can never disagree about
/// which entry a selection index names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HomeSection {
    QuickAccess,
    Partitions,
    PrimaryFolders,
    Library,
    Network,
    Trash,
}

/// One activatable Home entry: a catalogue root, or one library
/// collection (collections are not roots and have no `RootId`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeActivation {
    Root(RootId),
    Library(LibraryCollection),
}

/// One Home entry as the face projects it: a borrowed catalogue root
/// or an owned library collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HomeEntry<'a> {
    Root(&'a RootEntry),
    Library(LibraryCollection),
}

/// Fixed order of the primary user folders wherever they are listed
/// (sidebar Quick Access mirrors are Slint-side; the Home catalogue
/// projection uses this order rather than catalogue order).
fn primary_folder_order(id: &RootId) -> Option<usize> {
    match id {
        RootId::Home => Some(0),
        RootId::Desktop => Some(1),
        RootId::Documents => Some(2),
        RootId::Downloads => Some(3),
        RootId::Pictures => Some(4),
        RootId::Music => Some(5),
        RootId::Videos => Some(6),
        RootId::Trash
        | RootId::Network
        | RootId::NetworkLocation { .. }
        | RootId::Volume { .. }
        | RootId::AndroidPrimary
        | RootId::AndroidAppStorage
        | RootId::AndroidData
        | RootId::AndroidObb => None,
    }
}

/// Display label for a root id that has no catalogue entry (status text
/// only; the label comes from the entry itself whenever one exists).
fn root_label(id: &RootId) -> String {
    match id {
        RootId::Home => String::from("Home"),
        RootId::Desktop => String::from("Desktop"),
        RootId::Documents => String::from("Documents"),
        RootId::Downloads => String::from("Downloads"),
        RootId::Pictures => String::from("Pictures"),
        RootId::Music => String::from("Music"),
        RootId::Videos => String::from("Videos"),
        RootId::Trash => String::from("Recycle Bin"),
        RootId::Network => String::from("Network"),
        // Saved network locations have no catalogue entry in the
        // not-found path that uses this label, so the stored URI is
        // the label verbatim (core uses the same fallback); the
        // entry-carried label wins whenever an entry exists.
        RootId::NetworkLocation { uri } => uri.clone(),
        RootId::Volume { mount_point } => mount_point.clone(),
        // Android entries never appear in the desktop catalogue; these
        // labels only keep the match exhaustive for the Android slice.
        RootId::AndroidPrimary => String::from("Main storage"),
        RootId::AndroidAppStorage => String::from("App storage"),
        RootId::AndroidData => String::from("Android/data"),
        RootId::AndroidObb => String::from("Android/obb"),
    }
}

/// Suggested display label for a saved network location whose label
/// field was left empty: the last path segment of the URI, or the host
/// segment when the URI has no path (`smb://server/share` → `share`,
/// `smb://server` → `server`). Pure string work; the caller has already
/// validated the URI, and an empty result keeps the core fallback
/// (the URI itself) in `network_location_entries`.
pub(crate) fn suggested_network_label(uri: &str) -> String {
    let trimmed = uri.trim();
    let after_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let after_scheme = after_scheme.trim_end_matches('/');
    if after_scheme.is_empty() {
        return trimmed.to_owned();
    }
    match after_scheme.rsplit('/').next() {
        Some(segment) if !segment.is_empty() => segment.to_owned(),
        _ => after_scheme.to_owned(),
    }
}

/// Validates a user-typed network URI before it may reach the store:
/// the store layer accepts any label/URI verbatim, so the face refuses
/// garbage here instead of storing it. The URI must contain `://`
/// with a non-empty scheme (a letter followed by letters, digits,
/// `+`, `-` or `.` — the same rule core applies when it maps a stored
/// URI onto a catalogue entry) and a non-empty remainder. Returns the
/// trimmed URI on success, or the status sentence to show on failure.
fn validate_network_uri(uri: &str) -> Result<String, String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Err(String::from("Cannot add network location: enter a URI"));
    }
    let Some((scheme, remainder)) = trimmed.split_once("://") else {
        return Err(String::from(
            "Cannot add network location: URI must contain \"://\"",
        ));
    };
    let mut scheme_chars = scheme.chars();
    let scheme_is_valid = matches!(scheme_chars.next(), Some(first) if first.is_ascii_alphabetic())
        && scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_is_valid {
        return Err(String::from(
            "Cannot add network location: URI scheme is invalid",
        ));
    }
    if remainder.is_empty() {
        return Err(String::from(
            "Cannot add network location: URI ends after \"://\"",
        ));
    }
    Ok(trimmed.to_owned())
}

/// Display name for a delete batch: the last path segment of the
/// first target, with a count suffix naming the rest of the batch.
fn remove_display_name(paths: &[String]) -> String {
    let Some(first) = paths.first() else {
        return String::new();
    };
    let segment = first
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or(first.as_str());
    if paths.len() > 1 {
        format!("{segment} and {} more", paths.len() - 1)
    } else {
        segment.to_owned()
    }
}

/// Parses delete targets through the core VFS facade (the same pure
/// validation every navigation path goes through).
fn parse_paths(paths: &[String]) -> Result<Vec<VfsPath>, VfsError> {
    paths.iter().map(|path| VfsPath::parse(path)).collect()
}

/// The centre-column views cycled by `NextView`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewMode {
    List,
    Grid,
    Columns,
}

impl ViewMode {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::List => Self::Grid,
            Self::Grid => Self::Columns,
            Self::Columns => Self::List,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::List => "List",
            Self::Grid => "Grid",
            Self::Columns => "Columns",
        }
    }
}

/// Value-free mirror of one extension's manager status (ADR-0017 D5).
///
/// This is the face-side projection of `sovera_ext::ExtStatus`: capability
/// payloads (scopes, URLs) never cross into `GuiApp`, only their count does,
/// so the snapshot stays safe to hand to a11y trees and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub tier: String,
    pub enabled: bool,
    pub needs_regrant: bool,
    pub capability_count: usize,
}

/// An extension mutation queued by [`GuiApp::handle_action`] for the face
/// wiring to apply to the `ExtensionManager`, then re-list into the mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtCommand {
    Enable(String),
    Disable(String),
    Remove(String),
}

/// Value-free mirror of one backend recycle-bin entry.
///
/// The view carries the opaque backend id as its string form plus the
/// display fields only; restore/discard round the id back to the backend
/// that issued it and never reconstruct a path from the display fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntryView {
    pub id: String,
    pub name: String,
    pub original_path: Option<String>,
    pub deleted_at: Option<i64>,
    pub size: Option<u64>,
    pub backend_scheme: String,
}

impl From<&TrashEntry> for TrashEntryView {
    fn from(entry: &TrashEntry) -> Self {
        Self {
            id: entry.id.as_str().to_owned(),
            name: entry.name.clone(),
            original_path: entry
                .original_path
                .as_ref()
                .map(|path| path.as_str().to_owned()),
            deleted_at: entry.deleted_at,
            size: entry.size,
            backend_scheme: entry.backend_scheme.to_owned(),
        }
    }
}

/// Value-free mirror of one desktop library item: display fields
/// plus the openable path. Unknown size/date stay `None` (the face
/// renders an em dash, never a fabricated zero).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryItemView {
    pub path: String,
    pub name: String,
    pub size: Option<u64>,
    pub modified: Option<i64>,
    pub collection: LibraryCollection,
}

impl From<&LibraryItem> for LibraryItemView {
    fn from(item: &LibraryItem) -> Self {
        Self {
            path: item.path.clone(),
            name: item.name.clone(),
            size: item.size,
            modified: item.modified,
            collection: item.collection,
        }
    }
}

/// A recycle-bin mutation queued by [`GuiApp::handle_action`] for the face
/// wiring to run on a worker thread against the backend, then re-list into
/// the mirror. Discard and empty are queued only after confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashCommand {
    Restore(String),
    Discard(String),
    Empty,
}

/// A destructive recycle-bin action awaiting confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashConfirm {
    Discard { id: String, name: String },
    Empty,
}

/// A removal from a directory listing queued by the delete flow for
/// the face wiring to execute through the core ops engine. `mode` is
/// the *resolved* mode: the state machine plans delete requests
/// through `OpsEngine::plan_remove_with_policy`, so the worker
/// executes exactly the mode the policy produced (trash where a
/// listable bin exists, permanent only where the user confirmed it
/// or opted out of the trash altogether).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveCommand {
    Remove {
        paths: Vec<String>,
        mode: RemoveMode,
    },
}

/// A delete-from-listing awaiting permanent-deletion confirmation.
///
/// Armed only when the recycle policy refuses a trash deletion: the
/// backend has no listable bin, the user is on the trash-by-default
/// path, and no permanent deletion was confirmed yet. Nothing is
/// queued while this is armed; confirming re-plans the removal with
/// `permanent_confirmed = true` (see `GuiApp::confirm_trash`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveConfirm {
    Permanent {
        paths: Vec<String>,
        name: String,
        caps: TrashCaps,
    },
}

/// A saved-network-location mutation queued by [`GuiApp::handle_action`]
/// for the face wiring to apply to the store, then re-list into the
/// catalogue mirror. Add carries the already-validated, trimmed URI
/// and the effective label (an empty label field became the suggested
/// label in the state machine; when even that is empty the core entry
/// mapping falls back to the URI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkCommand {
    Add { uri: String, label: String },
    Remove { uri: String },
}

/// A saved network location removal awaiting confirmation. Removal is
/// deliberately two-step like the recycle-bin discard: the first
/// action only arms this, and nothing reaches the store until the
/// confirmation is taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkRemoveConfirm {
    pub uri: String,
    pub label: String,
}

/// All mutable state behind the native shell.
#[derive(Debug)]
pub struct GuiApp {
    pub(crate) theme: String,
    pub(crate) pro: bool,
    pub(crate) rtl: bool,
    pub(crate) root: String,
    pub(crate) tabs: Vec<String>,
    pub(crate) active_tab: usize,
    pub(crate) selected: usize,
    pub(crate) marks: BTreeSet<usize>,
    pub(crate) search: String,
    pub(crate) status: String,
    pub(crate) back: Vec<String>,
    pub(crate) forward: Vec<String>,
    pub(crate) view: ViewMode,
    pub(crate) palette_open: bool,
    /// Original `PALETTE_COMMANDS` indices of the currently displayed
    /// (filtered) palette results, in display order. A click reports the
    /// filtered position, so the face maps it back through these ids —
    /// filtering must never re-point a click at a different command.
    pub(crate) palette_results: Vec<usize>,
    pub(crate) help_open: bool,
    pub(crate) extensions_open: bool,
    pub(crate) extensions: Vec<ExtView>,
    pub(crate) ext_commands: Vec<ExtCommand>,
    pub(crate) quitting: bool,
    /// Mirror of the core storage-roots catalogue (`discover_roots`),
    /// seeded by the desktop face wiring. Empty until seeded (headless
    /// tests and Android seed only what their face needs); `OpenRoot`
    /// against an empty catalogue reports not-found instead of joining a
    /// display label onto the current root.
    pub(crate) roots: Vec<RootEntry>,
    /// Whether the centre pane shows the Home landing instead of the
    /// directory listing for `root`. Starts `true` on desktop; any
    /// successful directory navigation clears it, `OpenHome`/Back to the
    /// Home sentinel set it. Android never reads it (its face has no
    /// Home view in this slice), and its seeded default root clears it
    /// through the ordinary `Open` path.
    pub(crate) home_open: bool,
    /// Whether the centre pane shows the Recycle Bin view. Like Home it
    /// is a view, not a directory: `root` keeps its last directory value
    /// while it shows, and the back stack carries the trash sentinel.
    pub(crate) trash_open: bool,
    /// Mirror of the local backend recycle-bin listing, seeded by the
    /// face wiring from a worker-thread listing (never on the UI thread).
    pub(crate) trash_entries: Vec<TrashEntryView>,
    /// Capabilities reported with that listing; they gate the row and
    /// empty actions and decide the unsupported state (`list == false`).
    pub(crate) trash_caps: TrashCaps,
    /// A trash listing or operation is in flight (or queued by the face).
    pub(crate) trash_loading: bool,
    /// The face wiring owes the mirror a fresh listing on a worker.
    pub(crate) trash_stale: bool,
    /// The last listing failure, kept distinct from the empty state.
    pub(crate) trash_error: Option<String>,
    /// A destructive action awaiting confirmation, if any.
    pub(crate) trash_confirm: Option<TrashConfirm>,
    /// Recycle-bin mutations queued for the face wiring to run off-thread.
    pub(crate) trash_commands: Vec<TrashCommand>,
    /// The library collection whose view is showing, if any. Like
    /// Home/Trash it is a view, not a directory: `root` keeps its
    /// last directory value while it shows, and the back stack
    /// carries the `sovera://library/<collection>` sentinel.
    pub(crate) library_open: Option<LibraryCollection>,
    /// Mirror of the open collection's last worker page, seeded by
    /// the face wiring (never listed on the UI thread).
    pub(crate) library_entries: Vec<LibraryItemView>,
    /// Whether a library query is in flight (the loading state).
    pub(crate) library_loading: bool,
    /// The face wiring owes the mirror a fresh query on a worker.
    pub(crate) library_stale: bool,
    /// The last query failure, kept distinct from the empty state.
    pub(crate) library_error: Option<String>,
    /// Whether the mirrored page is partial (scan/limit truncated).
    pub(crate) library_truncated: bool,
    /// Behaviour toggles seeded by the face wiring from the on-disk
    /// config. `trash_by_default` and `confirm_permanent_delete`
    /// drive delete policy; the core defaults stand until seeded.
    pub(crate) behaviour: BehaviourConfig,
    /// Directory-listing removals queued for the face wiring to run
    /// off-thread through the ops engine.
    pub(crate) remove_commands: Vec<RemoveCommand>,
    /// A delete-from-listing awaiting permanent-deletion confirmation.
    pub(crate) remove_confirm: Option<RemoveConfirm>,
    /// Whether the desktop "Add network location" dialog is showing.
    /// Purely a desktop-face concern: Android never opens it, and the
    /// state machine holds no draft text (the dialog passes its field
    /// values with the save action itself).
    pub(crate) network_add_open: bool,
    /// A saved network location removal awaiting confirmation, if any.
    pub(crate) network_remove_confirm: Option<NetworkRemoveConfirm>,
    /// Saved-network-location mutations queued for the face wiring to
    /// apply to the store (like `ext_commands`, on the UI thread: the
    /// store is a local SQLite file and the operations are single
    /// statements, so no worker is needed).
    pub(crate) network_commands: Vec<NetworkCommand>,
}

impl GuiApp {
    /// Creates the default, light, single-pane face.
    ///
    /// No platform, display or filesystem access is performed here.
    pub fn new() -> Result<Self, GuiError> {
        Ok(Self {
            theme: String::from("sovera.light"),
            pro: false,
            rtl: false,
            root: String::from("/"),
            tabs: vec![String::from("/")],
            active_tab: 0,
            selected: 0,
            marks: BTreeSet::new(),
            search: String::new(),
            status: String::from("Ready"),
            back: Vec::new(),
            forward: Vec::new(),
            view: ViewMode::List,
            palette_open: false,
            palette_results: Vec::new(),
            help_open: false,
            extensions_open: false,
            extensions: Vec::new(),
            ext_commands: Vec::new(),
            quitting: false,
            roots: Vec::new(),
            // Desktop launches on the Home landing (FR-DSK-01). `root`
            // stays "/" so snapshots and the canonical a11y tree keep
            // their existing shape; the listing for it is simply not
            // requested while the Home view is showing.
            home_open: true,
            trash_open: false,
            trash_entries: Vec::new(),
            trash_caps: TrashCaps::unsupported(),
            trash_loading: false,
            trash_stale: false,
            trash_error: None,
            trash_confirm: None,
            trash_commands: Vec::new(),
            library_open: None,
            library_entries: Vec::new(),
            library_loading: false,
            library_stale: false,
            library_error: None,
            library_truncated: false,
            behaviour: BehaviourConfig::default(),
            remove_commands: Vec::new(),
            remove_confirm: None,
            network_add_open: false,
            network_remove_confirm: None,
            network_commands: Vec::new(),
        })
    }

    /// Sets the browsing root through the core VFS facade.
    ///
    /// Validation is pure (path parsing); listing happens later in a user
    /// action, never during a render pass.
    pub fn set_root(&mut self, path: &str) -> Result<(), GuiError> {
        let parsed = sovera_core::VfsPath::parse(path)?;
        let target = parsed.as_str().to_owned();
        self.back.clear();
        self.forward.clear();
        // An explicit root is a directory view, never the Home landing,
        // the Recycle Bin view or a library collection view.
        self.home_open = false;
        self.trash_open = false;
        self.library_open = None;
        self.clear_confirms();
        self.set_current_root(target, "Root");
        Ok(())
    }

    /// Toggles the Pro face, switching between the light and dark defaults.
    ///
    /// An explicit high-contrast selection survives the toggle, because high
    /// contrast is a theme shared by both faces (ADR-0015).
    pub fn toggle_pro(&mut self) {
        self.pro = !self.pro;
        if self.theme != "sovera.high-contrast" {
            self.theme = if self.pro {
                "sovera.dark"
            } else {
                "sovera.light"
            }
            .to_owned();
        }
        self.status = if self.pro {
            String::from("Pro mode: on")
        } else {
            String::from("Pro mode: off")
        };
    }

    /// Selects one of the three bundled themes; unknown ids are ignored.
    ///
    /// Dark *is* the Pro face and light *is* the default face, so selecting
    /// either also sets the Pro flag. High contrast is a theme only and leaves
    /// Pro off until `F8` is pressed explicitly.
    pub fn set_theme(&mut self, id: &str) {
        if crate::theme_tokens(id).is_some() {
            self.theme = id.to_owned();
            self.pro = id == "sovera.dark";
            self.status = format!("Theme: {id}");
        } else {
            self.status = format!("Unknown theme: {id}");
        }
    }

    /// Enables or disables the explicit mirrored layout.
    pub fn set_rtl(&mut self, enabled: bool) {
        self.rtl = enabled;
        self.status = if enabled {
            String::from("Layout: RTL")
        } else {
            String::from("Layout: LTR")
        };
    }

    /// Replaces the extensions mirror with the face wiring's current list.
    ///
    /// The desktop face feeds this from `ExtensionManager::list`; Android
    /// leaves it empty unless a host seeds it. Headless tests drive it
    /// directly: no manager exists in this state machine.
    pub fn set_extensions(&mut self, extensions: Vec<ExtView>) {
        self.extensions = extensions;
    }

    /// Replaces the behaviour toggles with the face wiring's loaded
    /// configuration. The desktop face seeds this from
    /// `sovera_core::config::load_or_default` before the first frame
    /// (the same mirror pattern as extensions and roots); headless
    /// tests seed it directly. Until seeded, the conservative core
    /// defaults apply (trash by default, confirm permanent deletion).
    pub fn set_behaviour(&mut self, behaviour: BehaviourConfig) {
        self.behaviour = behaviour;
    }

    /// The behaviour toggles currently driving delete policy.
    pub fn behaviour(&self) -> &BehaviourConfig {
        &self.behaviour
    }

    /// Replaces the storage-roots mirror with the core catalogue.
    ///
    /// The desktop face feeds this from `sovera_core::roots::discover_roots`
    /// before the first frame (the same mirror pattern as extensions).
    /// Navigation by root goes through [`GuiAction::OpenRoot`] against
    /// this catalogue, never through display-label joins.
    pub fn set_roots(&mut self, roots: Vec<RootEntry>) {
        self.roots = roots;
    }

    /// Merges the store's saved network locations into the catalogue
    /// mirror with core's [`merge_network_locations`]: the Network
    /// singleton stays the landing entry, the locations follow it as
    /// its children, and Trash follows them. The supplied list is
    /// authoritative — a location removed from the store disappears
    /// on the next merge, exactly like the volumes merge.
    pub fn set_network_locations(&mut self, locations: Vec<NetworkLocation>) {
        self.roots = sovera_core::roots::merge_network_locations(
            std::mem::take(&mut self.roots),
            &locations,
        );
    }

    /// Whether the desktop "Add network location" dialog is showing.
    pub fn network_add_open(&self) -> bool {
        self.network_add_open
    }

    /// The saved-location removal awaiting confirmation, if any.
    pub fn network_remove_confirm(&self) -> Option<&NetworkRemoveConfirm> {
        self.network_remove_confirm.as_ref()
    }

    /// Whether the Home landing (rather than a directory listing) is the
    /// current centre-pane view.
    pub fn home_open(&self) -> bool {
        self.home_open
    }

    /// Whether the Recycle Bin view is the current centre-pane view.
    pub fn trash_open(&self) -> bool {
        self.trash_open
    }

    /// The mirrored recycle-bin entries, in listing order.
    pub fn trash_entries(&self) -> &[TrashEntryView] {
        &self.trash_entries
    }

    /// Capabilities reported with the mirrored listing.
    pub fn trash_caps(&self) -> TrashCaps {
        self.trash_caps
    }

    /// Whether the backend reported a listable recycle bin. Before the
    /// first listing completes this is `false` alongside `trash_loading`.
    pub fn trash_supported(&self) -> bool {
        self.trash_caps.list
    }

    /// Whether a trash listing is in flight (the loading state).
    pub fn trash_loading(&self) -> bool {
        self.trash_loading
    }

    /// Whether the face wiring owes the mirror a fresh listing. The
    /// desktop face reads this on refresh and lists on a worker thread.
    pub fn trash_stale(&self) -> bool {
        self.trash_stale
    }

    /// The last listing failure, distinct from the empty state.
    pub fn trash_error(&self) -> Option<&str> {
        self.trash_error.as_deref()
    }

    /// The destructive action awaiting confirmation, if any.
    pub fn trash_confirm(&self) -> Option<&TrashConfirm> {
        self.trash_confirm.as_ref()
    }

    /// The library collection currently showing, if any.
    pub fn library_open(&self) -> Option<LibraryCollection> {
        self.library_open
    }

    /// The mirrored entries of the open collection's last page.
    pub fn library_entries(&self) -> &[LibraryItemView] {
        &self.library_entries
    }

    /// Whether a library query is in flight (the loading state).
    pub fn library_loading(&self) -> bool {
        self.library_loading
    }

    /// Whether the face wiring owes the mirror a fresh query.
    pub fn library_stale(&self) -> bool {
        self.library_stale
    }

    /// The last query failure, distinct from the empty state.
    pub fn library_error(&self) -> Option<&str> {
        self.library_error.as_deref()
    }

    /// Whether the mirrored page is partial (truncated).
    pub fn library_truncated(&self) -> bool {
        self.library_truncated
    }

    /// Applies one worker page for `collection`. Returns `false`
    /// (and changes nothing) when that collection is no longer the
    /// open view — a late page must never overwrite the status or
    /// rows of wherever the user has since navigated. Loading,
    /// empty and truncated outcomes each get their own status
    /// sentence, so none masquerades as another.
    pub fn set_library_page(&mut self, collection: LibraryCollection, page: LibraryPage) -> bool {
        if self.library_open != Some(collection) {
            return false;
        }
        let count = page.items.len();
        self.library_entries = page.items.iter().map(LibraryItemView::from).collect();
        self.library_truncated = page.truncated;
        self.library_loading = false;
        self.library_stale = false;
        self.library_error = None;
        self.clamp_selected(self.library_entries.len());
        let label = library_collection_label(collection);
        self.status = if self.library_entries.is_empty() {
            format!("{label} is empty")
        } else if self.library_truncated {
            format!("Showing first {count} items")
        } else {
            format!("{label}: {count} items")
        };
        true
    }

    /// Records a query failure for `collection`, under the same
    /// still-open guard as [`GuiApp::set_library_page`]: the error
    /// state is distinct from empty and never overwrites a view the
    /// user has since left.
    pub fn set_library_error(
        &mut self,
        collection: LibraryCollection,
        error: impl Into<String>,
    ) -> bool {
        if self.library_open != Some(collection) {
            return false;
        }
        let error = error.into();
        self.library_loading = false;
        self.library_stale = false;
        self.status = format!(
            "Cannot load {}: {error}",
            library_collection_label(collection)
        );
        self.library_error = Some(error);
        true
    }

    /// Saved network locations in catalogue order (Network singleton
    /// first is a separate localised sidebar button, so this lists
    /// only the locations themselves). The sidebar renders them under
    /// its NETWORK heading, after that singleton.
    pub(crate) fn sidebar_network_entries(&self) -> Vec<&RootEntry> {
        self.roots
            .iter()
            .filter(|entry| matches!(entry.id, RootId::NetworkLocation { .. }))
            .collect()
    }

    /// Catalogue entries flagged as bookmarks that are neither primary
    /// folders nor volumes (those have their own sidebar sections), in
    /// catalogue order. The sidebar renders them under Quick Access after
    /// the localised primary-folder buttons.
    pub(crate) fn sidebar_bookmarked_entries(&self) -> Vec<&RootEntry> {
        self.roots
            .iter()
            .filter(|entry| {
                entry.bookmarked
                    && primary_folder_order(&entry.id).is_none()
                    && !matches!(entry.id, RootId::Volume { .. })
            })
            .collect()
    }

    /// Home sections in visual order: Quick Access (bookmarked roots),
    /// Partitions (volumes), Primary folders (fixed order), Library
    /// (the five collections), Network, Trash. This single enumeration
    /// backs the Home section models, the keyboard clamp and Enter
    /// activation, so they cannot drift apart.
    pub(crate) fn home_entries(&self) -> Vec<(HomeSection, HomeEntry<'_>)> {
        let mut entries: Vec<(HomeSection, HomeEntry<'_>)> = Vec::new();
        for entry in &self.roots {
            if entry.bookmarked {
                entries.push((HomeSection::QuickAccess, HomeEntry::Root(entry)));
            }
        }
        for entry in &self.roots {
            if matches!(entry.id, RootId::Volume { .. }) {
                entries.push((HomeSection::Partitions, HomeEntry::Root(entry)));
            }
        }
        let mut primaries: Vec<(usize, &RootEntry)> = self
            .roots
            .iter()
            .filter_map(|entry| primary_folder_order(&entry.id).map(|order| (order, entry)))
            .collect();
        primaries.sort_by_key(|(order, _)| *order);
        let mut seen: Vec<usize> = Vec::new();
        for (order, entry) in primaries {
            if !seen.contains(&order) {
                seen.push(order);
                entries.push((HomeSection::PrimaryFolders, HomeEntry::Root(entry)));
            }
        }
        for collection in LIBRARY_COLLECTIONS {
            entries.push((HomeSection::Library, HomeEntry::Library(collection)));
        }
        for entry in &self.roots {
            if matches!(entry.id, RootId::Network | RootId::NetworkLocation { .. }) {
                entries.push((HomeSection::Network, HomeEntry::Root(entry)));
            }
        }
        for entry in &self.roots {
            if matches!(entry.id, RootId::Trash) {
                entries.push((HomeSection::Trash, HomeEntry::Root(entry)));
            }
        }
        entries
    }

    /// Catalogue-root Home entries in visual order (the Library
    /// collections excluded). Kept for callers that only walk roots;
    /// Home keyboard navigation uses [`GuiApp::home_activations`],
    /// whose indices also cover the Library rows.
    pub(crate) fn home_section_entries(&self) -> Vec<(HomeSection, &RootEntry)> {
        self.home_entries()
            .into_iter()
            .filter_map(|(section, entry)| match entry {
                HomeEntry::Root(root) => Some((section, root)),
                HomeEntry::Library(_) => None,
            })
            .collect()
    }

    /// Activatable Home entries in visual order (roots and library
    /// collections interleaved by section), for keyboard navigation
    /// (`j`/`k` clamp and `l`/Enter activation on the Home view).
    pub fn home_activations(&self) -> Vec<HomeActivation> {
        self.home_entries()
            .into_iter()
            .map(|(_, entry)| match entry {
                HomeEntry::Root(root) => HomeActivation::Root(root.id.clone()),
                HomeEntry::Library(collection) => HomeActivation::Library(collection),
            })
            .collect()
    }

    /// The activatable Home entry at `index`, if any.
    pub fn home_activation_at(&self, index: usize) -> Option<HomeActivation> {
        self.home_activations().get(index).cloned()
    }

    /// Root ids in Home visual order (Library collections excluded),
    /// for callers that only walk catalogue roots. Built on
    /// [`GuiApp::home_section_entries`], the one roots-only Home
    /// projection, so the two can never disagree.
    pub fn home_root_ids(&self) -> Vec<RootId> {
        self.home_section_entries()
            .into_iter()
            .map(|(_, entry)| entry.id.clone())
            .collect()
    }

    /// Row indices marked on this face (long-press on mobile).
    pub fn marks(&self) -> &BTreeSet<usize> {
        &self.marks
    }

    /// The current search query (faces filter rows with it).
    pub fn search(&self) -> &str {
        &self.search
    }

    /// Tab roots in display order.
    pub fn tabs(&self) -> &[String] {
        &self.tabs
    }

    /// The highlighted row index.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Clamps the selection to a face-known row count.
    ///
    /// The state machine deliberately knows no row count (listings live in
    /// the faces); `Select` stores any index, so faces that know the
    /// visible row count clamp through here instead of letting the
    /// snapshot report a phantom row.
    pub fn clamp_selected(&mut self, row_count: usize) {
        if self.selected >= row_count {
            self.selected = row_count.saturating_sub(1);
        }
    }

    /// Replaces the status line text directly.
    ///
    /// Face wiring uses this for host-side failures that are not
    /// [`GuiAction`]s (for example an Android listing error): it writes the
    /// same `status` field the snapshots read, so both the shell mirror
    /// (`snapshot_state().status`) and the accessibility tree
    /// (`a11y_snapshot().status`) announce it. Existing `handle_action`
    /// paths keep owning the status from the next user action. Callers
    /// should pass already-sanitised text (never opaque SAF URIs).
    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
    }

    /// Drains the pending extension commands queued by
    /// [`GuiApp::handle_action`], oldest first.
    ///
    /// The face wiring owns the `ExtensionManager` (desktop) or drops them
    /// after logging (Android, ADR-0017 D5: no manager wired there).
    pub fn take_ext_commands(&mut self) -> Vec<ExtCommand> {
        std::mem::take(&mut self.ext_commands)
    }

    /// Drains the pending recycle-bin commands queued by
    /// [`GuiApp::handle_action`], oldest first.
    ///
    /// The face wiring runs each command on a worker thread against the
    /// backend that owns the entry, then applies the outcome plus a fresh
    /// listing through [`GuiApp::apply_trash_result`].
    pub fn take_trash_commands(&mut self) -> Vec<TrashCommand> {
        std::mem::take(&mut self.trash_commands)
    }

    /// Drains the pending saved-network-location commands queued by
    /// [`GuiApp::handle_action`], oldest first.
    ///
    /// The desktop face wiring applies each command to the store and
    /// then applies the outcome plus a fresh
    /// [`Store::list_network_locations`](sovera_core::Store::list_network_locations)
    /// through [`GuiApp::apply_network_result`], so the catalogue the
    /// user sees is always store truth, never an optimistic guess.
    pub fn take_network_commands(&mut self) -> Vec<NetworkCommand> {
        std::mem::take(&mut self.network_commands)
    }

    /// Applies one store-executed network command plus the fresh
    /// location list taken after it. Success merges the list into the
    /// catalogue and names the affected location; failure surfaces
    /// the backend error and leaves the catalogue untouched.
    pub fn apply_network_result(
        &mut self,
        command: &NetworkCommand,
        result: Result<(), String>,
        locations: Vec<NetworkLocation>,
    ) {
        // The display name is captured before any merge: a successful
        // removal drops the catalogue entry that carried the label.
        let display = match command {
            NetworkCommand::Add { uri, label } => {
                let shown = label.trim();
                if shown.is_empty() {
                    uri.clone()
                } else {
                    shown.to_owned()
                }
            }
            NetworkCommand::Remove { uri } => self
                .roots
                .iter()
                .find(|entry| {
                    matches!(&entry.id, RootId::NetworkLocation { uri: saved } if saved == uri)
                })
                .map(|entry| entry.label.clone())
                .unwrap_or_else(|| uri.clone()),
        };
        match (command, result) {
            (_, Err(error)) => {
                self.status = match command {
                    NetworkCommand::Add { .. } => {
                        format!("Cannot save network location: {error}")
                    }
                    NetworkCommand::Remove { .. } => {
                        format!("Cannot remove network location: {error}")
                    }
                };
            }
            (NetworkCommand::Add { .. }, Ok(())) => {
                self.set_network_locations(locations);
                self.network_add_open = false;
                self.status = format!("Saved network location: {display}");
            }
            (NetworkCommand::Remove { .. }, Ok(())) => {
                self.set_network_locations(locations);
                self.network_remove_confirm = None;
                self.status = format!("Removed network location: {display}");
            }
        }
    }

    /// Drains the pending directory-listing removals queued by the
    /// delete flow, oldest first.
    ///
    /// The face wiring executes each removal through the core ops
    /// engine on a worker thread, then applies the outcome through
    /// [`GuiApp::apply_remove_result`].
    pub fn take_remove_commands(&mut self) -> Vec<RemoveCommand> {
        std::mem::take(&mut self.remove_commands)
    }

    /// The delete-from-listing awaiting permanent-deletion confirmation.
    pub fn remove_confirm(&self) -> Option<&RemoveConfirm> {
        self.remove_confirm.as_ref()
    }

    /// Disarms all confirmation dialogs (recycle-bin actions,
    /// delete-from-listing, and saved-location removal): leaving the
    /// view or location that armed one must never leave a live
    /// confirmation behind.
    pub(crate) fn clear_confirms(&mut self) {
        self.trash_confirm = None;
        self.remove_confirm = None;
        self.network_remove_confirm = None;
    }

    /// Replaces the recycle-bin mirror with a fresh worker-thread listing
    /// and reports the resulting state in the status line: unsupported
    /// (`caps.list == false`) and empty are distinct sentences, neither
    /// masquerading as the other.
    pub fn set_trash_listing(&mut self, entries: Vec<TrashEntryView>, caps: TrashCaps) {
        let count = entries.len();
        self.apply_trash_listing(entries, caps);
        self.status = if !self.trash_caps.list {
            String::from("Recycle Bin is not available on this platform")
        } else if count == 0 {
            String::from("Recycle Bin is empty")
        } else {
            format!("Recycle Bin: {count} items")
        };
    }

    /// Records a listing failure in the status line and keeps the current
    /// mirror: a failed refresh must never render as an empty bin.
    pub fn set_trash_listing_error(&mut self, error: impl Into<String>) {
        let error = error.into();
        self.trash_loading = false;
        self.trash_stale = false;
        self.status = format!("Cannot list Recycle Bin: {error}");
        self.trash_error = Some(error);
    }

    /// Applies one worker-executed recycle-bin command plus the fresh
    /// listing taken after it. Success names the affected entry; failure
    /// surfaces the entry name and the backend error while the refreshed
    /// mirror keeps the view consistent with the backend.
    pub fn apply_trash_result(
        &mut self,
        command: &TrashCommand,
        result: Result<(), String>,
        entries: Vec<TrashEntryView>,
        caps: TrashCaps,
    ) {
        let name = match command {
            TrashCommand::Restore(id) | TrashCommand::Discard(id) => self
                .trash_entries
                .iter()
                .find(|entry| &entry.id == id)
                .map(|entry| entry.name.clone()),
            TrashCommand::Empty => None,
        };
        self.apply_trash_listing(entries, caps);
        self.status = match (command, result) {
            (TrashCommand::Restore(_), Ok(())) => match &name {
                Some(name) => format!("Restored {name}"),
                None => String::from("Restored item from Recycle Bin"),
            },
            (TrashCommand::Restore(_), Err(error)) => match &name {
                Some(name) => format!("Cannot restore {name}: {error}"),
                None => format!("Cannot restore item from Recycle Bin: {error}"),
            },
            (TrashCommand::Discard(_), Ok(())) => match &name {
                Some(name) => format!("Permanently deleted {name}"),
                None => String::from("Permanently deleted item from Recycle Bin"),
            },
            (TrashCommand::Discard(_), Err(error)) => match &name {
                Some(name) => format!("Cannot permanently delete {name}: {error}"),
                None => format!("Cannot permanently delete item from Recycle Bin: {error}"),
            },
            (TrashCommand::Empty, Ok(())) => String::from("Recycle Bin emptied"),
            (TrashCommand::Empty, Err(error)) => format!("Cannot empty Recycle Bin: {error}"),
        };
    }

    /// Applies one worker-executed directory-listing removal. Success
    /// names the affected entry and says plainly whether it was
    /// recycled or permanently deleted; a trash removal whose undo
    /// inverse the engine recorded (core records `RestoreTrash` only
    /// where restore is supported and a bin entry was verified)
    /// names the Ctrl+Z restore affordance. Failure surfaces the
    /// entry name and the execution error.
    pub fn apply_remove_result(&mut self, command: &RemoveCommand, result: Result<bool, String>) {
        let RemoveCommand::Remove { paths, mode } = command;
        let name = remove_display_name(paths);
        self.status = match (mode, result) {
            (RemoveMode::Trash, Ok(true)) => {
                format!("Moved {name} to Recycle Bin — Ctrl+Z to restore")
            }
            (RemoveMode::Trash, Ok(false)) => format!("Moved {name} to Recycle Bin"),
            (RemoveMode::Permanent, Ok(_)) => format!("Permanently deleted {name}"),
            (_, Err(error)) => format!("Cannot delete {name}: {error}"),
        };
    }

    /// Shared mirror replacement for listings and post-operation refreshes.
    fn apply_trash_listing(&mut self, entries: Vec<TrashEntryView>, caps: TrashCaps) {
        self.trash_entries = entries;
        self.trash_caps = caps;
        self.trash_loading = false;
        self.trash_stale = false;
        self.trash_error = None;
        self.clamp_selected(self.trash_entries.len());
    }

    /// Applies one UI intent. Failures are reported in the status line rather
    /// than returned, because callbacks cannot propagate errors.
    pub fn handle_action(&mut self, action: GuiAction) {
        match action {
            GuiAction::Open(path) => match sovera_core::VfsPath::parse(&path) {
                Ok(parsed) => {
                    let target = parsed.as_str().to_owned();
                    self.navigate_to(target, "Open");
                }
                Err(error) => {
                    self.status = format!("Cannot open '{path}': {error}");
                }
            },
            GuiAction::OpenRoot(id) => self.open_root(&id),
            GuiAction::OpenHome => {
                if self.home_open {
                    self.status = String::from("Home: already showing");
                } else {
                    self.back.push(self.location_entry());
                    self.forward.clear();
                    self.home_open = true;
                    self.trash_open = false;
                    self.library_open = None;
                    self.clear_confirms();
                    self.selected = 0;
                    self.marks.clear();
                    self.status = String::from("Home");
                }
            }
            GuiAction::OpenLibrary(collection) => self.open_library_view(collection, "Open"),
            GuiAction::OpenLibraryItem(index) => self.open_library_item_at(index),
            GuiAction::OpenTrash => self.open_trash_view("Open"),
            GuiAction::RestoreTrash(index) => self.restore_trash_at(index),
            GuiAction::DiscardTrash(index) => self.request_discard_at(index),
            GuiAction::EmptyTrash => self.request_empty_trash(),
            GuiAction::ConfirmTrash => self.confirm_trash(),
            GuiAction::CancelTrash => {
                self.clear_confirms();
                self.status = String::from("Trash action cancelled");
            }
            GuiAction::OpenNetworkAdd => self.open_network_add(),
            GuiAction::SaveNetworkLocation { uri, label } => {
                self.save_network_location(&uri, &label)
            }
            GuiAction::CancelNetworkAdd => self.cancel_network_add(),
            GuiAction::RequestRemoveNetworkLocation(uri) => {
                self.request_remove_network_location(&uri)
            }
            GuiAction::ConfirmRemoveNetworkLocation => self.confirm_remove_network_location(),
            GuiAction::CancelRemoveNetworkLocation => self.cancel_remove_network_location(),
            GuiAction::Up => {
                if self.home_open || self.trash_open || self.library_open.is_some() {
                    // Home has no parent directory; say so instead of
                    // silently listing the startup root.
                    self.status = String::from("Already at the top level");
                    return;
                }
                let parent = Path::new(self.root.as_str())
                    .parent()
                    .and_then(|value| value.to_str())
                    .filter(|value| !value.is_empty())
                    .unwrap_or("/")
                    .to_owned();
                if parent == self.root {
                    self.status = String::from("Already at the top level");
                } else {
                    self.navigate_to(parent, "Up");
                }
            }
            GuiAction::Back => {
                if let Some(previous) = self.back.pop() {
                    self.forward.push(self.location_entry());
                    if previous == HOME_STACK_ENTRY {
                        self.show_home("Back");
                    } else if previous == TRASH_STACK_ENTRY {
                        self.show_trash("Back");
                    } else if let Some(collection) = library_collection_for_stack_entry(&previous) {
                        self.show_library(collection, "Back");
                    } else {
                        self.home_open = false;
                        self.trash_open = false;
                        self.library_open = None;
                        self.clear_confirms();
                        self.set_current_root(previous, "Back");
                    }
                } else {
                    self.status = String::from("Nothing to go back to");
                }
            }
            GuiAction::Forward => {
                if let Some(next) = self.forward.pop() {
                    self.back.push(self.location_entry());
                    if next == HOME_STACK_ENTRY {
                        self.show_home("Forward");
                    } else if next == TRASH_STACK_ENTRY {
                        self.show_trash("Forward");
                    } else if let Some(collection) = library_collection_for_stack_entry(&next) {
                        self.show_library(collection, "Forward");
                    } else {
                        self.home_open = false;
                        self.trash_open = false;
                        self.library_open = None;
                        self.clear_confirms();
                        self.set_current_root(next, "Forward");
                    }
                } else {
                    self.status = String::from("Nothing to go forward to");
                }
            }
            GuiAction::NewTab => {
                self.tabs.push(self.root.clone());
                self.active_tab = self.tabs.len() - 1;
                self.selected = 0;
                self.status = format!("New tab {}", self.active_tab + 1);
            }
            GuiAction::CloseTab => {
                if self.tabs.len() == 1 {
                    self.status = String::from("Cannot close the last tab");
                    return;
                }
                self.tabs.remove(self.active_tab);
                self.active_tab = self.active_tab.min(self.tabs.len() - 1);
                if let Some(root) = self.tabs.get(self.active_tab) {
                    self.root = root.clone();
                }
                self.selected = 0;
                self.status = String::from("Tab closed");
            }
            GuiAction::Select(index) => {
                self.selected = index;
                self.status = format!("Selected row {index}");
            }
            GuiAction::ToggleMark(index) => {
                if self.marks.remove(&index) {
                    self.status = format!("Unmarked row {index}");
                } else {
                    self.marks.insert(index);
                    self.status = format!("Marked row {index}");
                }
            }
            GuiAction::Search(query) => {
                self.search = query.clone();
                // Marks are row indices on this face; a new query can
                // filter rows, so retained indices could re-point at
                // different files. Changing the query clears them.
                self.marks.clear();
                self.status = if query.is_empty() {
                    String::from("Search cleared")
                } else {
                    format!("Search: {query}")
                };
            }
            GuiAction::TogglePro => self.toggle_pro(),
            GuiAction::NextView => {
                self.view = self.view.next();
                self.status = format!("View: {}", self.view.label());
            }
            GuiAction::OpenExtensions => {
                // State-wise no-op for the mirror itself: the panel opens
                // over the current list, which only the face wiring refreshes.
                self.extensions_open = true;
                self.status = String::from("Extensions");
            }
            GuiAction::EnableExtension(id) => {
                if let Some(entry) = self.extensions.iter_mut().find(|entry| entry.id == id) {
                    entry.enabled = true;
                    self.status = format!("Extension enabled: {id}");
                    self.ext_commands.push(ExtCommand::Enable(id));
                } else {
                    self.status = format!("Unknown extension: {id}");
                }
            }
            GuiAction::DisableExtension(id) => {
                if let Some(entry) = self.extensions.iter_mut().find(|entry| entry.id == id) {
                    entry.enabled = false;
                    self.status = format!("Extension disabled: {id}");
                    self.ext_commands.push(ExtCommand::Disable(id));
                } else {
                    self.status = format!("Unknown extension: {id}");
                }
            }
            GuiAction::RemoveExtension(id) => {
                if let Some(position) = self.extensions.iter().position(|entry| entry.id == id) {
                    self.extensions.remove(position);
                    self.status = format!("Extension removed: {id}");
                    self.ext_commands.push(ExtCommand::Remove(id));
                } else {
                    self.status = format!("Unknown extension: {id}");
                }
            }
            GuiAction::Help => {
                self.help_open = !self.help_open;
                self.status = if self.help_open {
                    String::from("Help")
                } else {
                    String::from("Help closed")
                };
            }
            GuiAction::Quit => {
                self.quitting = true;
                self.status = String::from("Quit");
            }
        }
    }

    /// Returns a value-free, deterministic view of the current state.
    pub fn snapshot_state(&self) -> GuiSnapshot {
        GuiSnapshot {
            theme: self.theme.clone(),
            pro: self.pro,
            rtl: self.rtl,
            root: self.root.clone(),
            tab_count: self.tabs.len(),
            selected: self.selected,
            status: self.status.clone(),
            extensions: self.extensions.clone(),
        }
    }

    /// The stack entry naming the current location: the library
    /// sentinel while a collection view shows, the trash sentinel
    /// while the Recycle Bin view shows, the Home sentinel while the
    /// Home view shows, otherwise the current root.
    fn location_entry(&self) -> String {
        if let Some(collection) = self.library_open {
            library_stack_entry(collection)
        } else if self.trash_open {
            String::from(TRASH_STACK_ENTRY)
        } else if self.home_open {
            String::from(HOME_STACK_ENTRY)
        } else {
            self.root.clone()
        }
    }

    /// Shows the Home view after a Back/Forward pop landed on the Home
    /// sentinel. `root` keeps its last directory value (the snapshot and
    /// a11y shapes are unchanged); the face renders Home from
    /// `home_open`, and the breadcrumb follows it.
    fn show_home(&mut self, verb: &str) {
        self.home_open = true;
        self.trash_open = false;
        self.library_open = None;
        self.clear_confirms();
        self.selected = 0;
        self.marks.clear();
        self.status = format!("{verb}: Home");
    }

    /// Opens the Recycle Bin view, pushing the current location (Home
    /// sentinel, trash sentinel or directory root) so Back returns to
    /// exactly where the user came from. Re-opening while the bin shows
    /// simply marks the mirror stale for a worker refresh.
    fn open_trash_view(&mut self, verb: &str) {
        if self.trash_open {
            self.trash_loading = true;
            self.trash_stale = true;
            self.status = format!("{verb}: Recycle Bin");
            return;
        }
        self.back.push(self.location_entry());
        self.forward.clear();
        self.show_trash(verb);
    }

    /// Shows the Recycle Bin view after an open or a Back/Forward pop
    /// landed on the trash sentinel. The mirror is marked stale so the
    /// face lists on a worker thread; `root` keeps its last directory
    /// value, exactly as Home does.
    fn show_trash(&mut self, verb: &str) {
        self.trash_open = true;
        self.home_open = false;
        self.library_open = None;
        self.clear_confirms();
        self.trash_loading = true;
        self.trash_stale = true;
        self.selected = 0;
        self.marks.clear();
        self.status = format!("{verb}: Recycle Bin");
    }

    /// Opens one library collection view, pushing the current
    /// location (Home sentinel, trash sentinel, library sentinel or
    /// directory root) so Back returns to exactly where the user came
    /// from. Re-opening the showing collection simply marks the
    /// mirror stale for a worker refresh.
    fn open_library_view(&mut self, collection: LibraryCollection, verb: &str) {
        if self.library_open == Some(collection) {
            self.library_loading = true;
            self.library_stale = true;
            self.status = format!("{verb}: {}", library_collection_label(collection));
            return;
        }
        self.back.push(self.location_entry());
        self.forward.clear();
        self.show_library(collection, verb);
    }

    /// Shows one collection view after an open or a Back/Forward pop
    /// landed on its sentinel. The mirror is cleared and marked
    /// stale so the face queries on a worker thread; a previous
    /// collection's items are never shown under the new title.
    /// `root` keeps its last directory value, exactly as Home does.
    fn show_library(&mut self, collection: LibraryCollection, verb: &str) {
        self.library_open = Some(collection);
        self.home_open = false;
        self.trash_open = false;
        self.clear_confirms();
        self.library_loading = true;
        self.library_stale = true;
        self.library_error = None;
        self.library_truncated = false;
        self.library_entries.clear();
        self.selected = 0;
        self.marks.clear();
        self.status = format!("{verb}: {}", library_collection_label(collection));
    }

    /// Opens the mirrored library item at `index` through the
    /// ordinary open-by-path navigation. The library sentinel rides
    /// the back stack (`navigate_to` pushes `location_entry`), so
    /// Back returns to this collection view.
    fn open_library_item_at(&mut self, index: usize) {
        if self.library_open.is_none() {
            self.status = String::from("Library is not open");
            return;
        }
        let Some(item) = self.library_entries.get(index) else {
            self.status = String::from("No library item selected");
            return;
        };
        let path = item.path.clone();
        self.selected = index;
        self.navigate_to(path, "Open");
    }

    /// Queues a restore for the entry at `index`. Restore is reversible,
    /// so it needs no confirmation; the mirror is left untouched until
    /// the worker result and its fresh listing are applied.
    fn restore_trash_at(&mut self, index: usize) {
        if !self.trash_open {
            self.status = String::from("Recycle Bin is not open");
            return;
        }
        if !self.trash_caps.restore {
            self.status = String::from("Restore is not available in this Recycle Bin");
            return;
        }
        let Some(entry) = self.trash_entries.get(index) else {
            self.status = String::from("No deleted item selected");
            return;
        };
        let (id, name) = (entry.id.clone(), entry.name.clone());
        self.selected = index;
        self.trash_commands.push(TrashCommand::Restore(id));
        self.status = format!("Restoring {name}…");
    }

    /// Arms the discard confirmation for the entry at `index`. Nothing
    /// is queued until [`GuiApp::confirm_trash`].
    fn request_discard_at(&mut self, index: usize) {
        if !self.trash_open {
            self.status = String::from("Recycle Bin is not open");
            return;
        }
        if !self.trash_caps.discard {
            self.status = String::from("Permanent deletion is not available in this Recycle Bin");
            return;
        }
        let Some(entry) = self.trash_entries.get(index) else {
            self.status = String::from("No deleted item selected");
            return;
        };
        let (id, name) = (entry.id.clone(), entry.name.clone());
        self.selected = index;
        self.status = format!("Permanently delete {name}?");
        self.remove_confirm = None;
        self.trash_confirm = Some(TrashConfirm::Discard { id, name });
    }

    /// Arms the empty confirmation, only when the backend can empty and
    /// the bin holds something to purge.
    fn request_empty_trash(&mut self) {
        if !self.trash_open {
            self.status = String::from("Recycle Bin is not open");
            return;
        }
        if !self.trash_caps.empty {
            self.status = String::from("Empty trash is not available in this Recycle Bin");
            return;
        }
        if self.trash_entries.is_empty() {
            self.status = String::from("Recycle Bin is empty");
            return;
        }
        self.status = String::from("Empty the Recycle Bin?");
        self.remove_confirm = None;
        self.trash_confirm = Some(TrashConfirm::Empty);
    }

    /// Requests deletion of `paths` from the directory listing,
    /// resolving the effective remove mode through the core recycle
    /// policy (`OpsEngine::plan_remove_with_policy`) against the
    /// owning backend's trash capabilities and the seeded behaviour
    /// toggles.
    ///
    /// The face wiring resolves `paths` (selected listing rows joined
    /// onto the current root) and `caps` (the mount-table backend for
    /// the first target) off the state machine, exactly as it resolves
    /// open targets; this method owns only the policy outcome:
    ///
    /// - resolved `Trash` (a listable bin exists): one
    ///   `RemoveCommand` is queued immediately — the trash-by-default
    ///   fast path, with no confirmation;
    /// - resolved `Permanent` (the user opted out of the trash via
    ///   `trash_by_default = false`, or turned
    ///   `confirm_permanent_delete` off, which is folded into
    ///   `permanent_confirmed` below): one `RemoveCommand` is queued;
    /// - refused with `PermissionDenied` (no bin, trash-by-default
    ///   on, unconfirmed): nothing is queued and the
    ///   permanent-deletion confirmation is armed instead; confirming
    ///   re-plans with `permanent_confirmed = true`.
    pub fn request_remove(&mut self, paths: Vec<String>, caps: TrashCaps) {
        if self.trash_open || self.home_open || self.library_open.is_some() || paths.is_empty() {
            self.status = String::from("No file selected to delete");
            return;
        }
        let name = remove_display_name(&paths);
        let entries = match parse_paths(&paths) {
            Ok(entries) => entries,
            Err(error) => {
                self.status = format!("Cannot delete {name}: {error}");
                return;
            }
        };
        // Fold the confirm preference in up front: a user who turned
        // "confirm permanent delete" off has already answered yes to
        // the degraded-permanent case, so the policy need not refuse.
        let permanent_confirmed = !self.behaviour.confirm_permanent_delete;
        // A delete request supersedes any armed bin confirmation: the
        // bin view is not showing, so its dialog must not linger.
        self.clear_confirms();
        match OpsEngine::plan_remove_with_policy(
            &entries,
            RemoveMode::Trash,
            caps,
            &self.behaviour,
            permanent_confirmed,
        ) {
            Ok(plan) => self.queue_resolved_remove(&paths, &name, &plan),
            Err(VfsError::PermissionDenied(_)) => {
                self.status = format!("Permanently delete {name}?");
                self.remove_confirm = Some(RemoveConfirm::Permanent { paths, name, caps });
            }
            Err(error) => {
                self.status = format!("Cannot delete {name}: {error}");
            }
        }
    }

    /// Queues the removal a successful policy plan resolved to and
    /// reports it in the status line. The plan's first removal action
    /// carries the effective mode (the policy resolves one mode for
    /// the whole batch); a plan without one queues nothing.
    fn queue_resolved_remove(&mut self, paths: &[String], name: &str, plan: &OperationPlan) {
        let mode = plan.actions.iter().find_map(|action| match action {
            Op::Remove { mode, .. } => Some(*mode),
            _ => None,
        });
        let Some(mode) = mode else {
            self.status = String::from("No file selected to delete");
            return;
        };
        self.remove_commands.push(RemoveCommand::Remove {
            paths: paths.to_vec(),
            mode,
        });
        self.status = match mode {
            RemoveMode::Trash => format!("Moving {name} to Recycle Bin…"),
            RemoveMode::Permanent => format!("Permanently deleting {name}…"),
        };
    }

    /// Executes the confirmed permanent-deletion path: re-plans the
    /// armed targets with `permanent_confirmed = true`, which the
    /// policy resolves to `Permanent` on a bin-less backend, and
    /// queues exactly that plan. An unexpected re-plan refusal queues
    /// nothing and surfaces in the status line.
    fn confirm_remove_permanent(&mut self, paths: Vec<String>, name: String, caps: TrashCaps) {
        let entries = match parse_paths(&paths) {
            Ok(entries) => entries,
            Err(error) => {
                self.status = format!("Cannot delete {name}: {error}");
                return;
            }
        };
        match OpsEngine::plan_remove_with_policy(
            &entries,
            RemoveMode::Trash,
            caps,
            &self.behaviour,
            true,
        ) {
            Ok(plan) => self.queue_resolved_remove(&paths, &name, &plan),
            Err(error) => {
                self.status = format!("Cannot delete {name}: {error}");
            }
        }
    }

    /// Confirms the armed destructive action: queues exactly one command
    /// for the face wiring to run on a worker thread.
    fn confirm_trash(&mut self) {
        // A pending delete-from-listing confirmation re-plans through
        // the same policy with the confirmation folded in; only the
        // re-plan's resolved mode is ever queued.
        if let Some(RemoveConfirm::Permanent { paths, name, caps }) = self.remove_confirm.take() {
            self.confirm_remove_permanent(paths, name, caps);
            return;
        }
        match self.trash_confirm.take() {
            Some(TrashConfirm::Discard { id, name }) => {
                self.trash_commands.push(TrashCommand::Discard(id));
                self.status = format!("Permanently deleting {name}…");
            }
            Some(TrashConfirm::Empty) => {
                self.trash_commands.push(TrashCommand::Empty);
                self.status = String::from("Emptying Recycle Bin…");
            }
            None => {
                self.status = String::from("Nothing to confirm");
            }
        }
    }

    /// Opens the "Add network location" dialog (and disarms any
    /// pending removal confirmation, so the two dialogs never stack).
    fn open_network_add(&mut self) {
        self.network_add_open = true;
        self.network_remove_confirm = None;
        self.status = String::from("Add network location");
    }

    /// Closes the "Add network location" dialog without queueing
    /// anything; the typed text is discarded with the dialog.
    fn cancel_network_add(&mut self) {
        self.network_add_open = false;
        self.status = String::from("Add network location cancelled");
    }

    /// Validates and queues one new saved network location. An
    /// invalid URI is reported in the status line and queues nothing
    /// (the dialog stays open so the text can be corrected); a valid
    /// one is trimmed, an empty label field takes the suggested label
    /// from the URI, and exactly one command is queued for the face
    /// wiring to persist.
    fn save_network_location(&mut self, uri: &str, label: &str) {
        let uri = match validate_network_uri(uri) {
            Ok(uri) => uri,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        let label = label.trim();
        let label = if label.is_empty() {
            suggested_network_label(&uri)
        } else {
            label.to_owned()
        };
        let display = if label.is_empty() {
            uri.clone()
        } else {
            label.clone()
        };
        self.network_commands
            .push(NetworkCommand::Add { uri, label });
        self.network_add_open = false;
        self.status = format!("Adding network location: {display}");
    }

    /// Arms the removal confirmation for the saved location with
    /// `uri`. Nothing reaches the store until
    /// [`GuiApp::confirm_remove_network_location`]; an unknown URI
    /// explains itself instead of arming a confirmation for a row
    /// that does not exist.
    fn request_remove_network_location(&mut self, uri: &str) {
        let Some(entry) = self.roots.iter().find(
            |entry| matches!(&entry.id, RootId::NetworkLocation { uri: saved } if saved == uri),
        ) else {
            self.status = format!("{uri}: not found");
            return;
        };
        let label = entry.label.clone();
        self.network_add_open = false;
        self.status = format!("Remove {label}?");
        self.network_remove_confirm = Some(NetworkRemoveConfirm {
            uri: uri.to_owned(),
            label,
        });
    }

    /// Confirms the armed removal: queues exactly one command for
    /// the face wiring to apply to the store.
    fn confirm_remove_network_location(&mut self) {
        match self.network_remove_confirm.take() {
            Some(confirm) => {
                self.status = format!("Removing network location: {}", confirm.label);
                self.network_commands
                    .push(NetworkCommand::Remove { uri: confirm.uri });
            }
            None => {
                self.status = String::from("Nothing to confirm");
            }
        }
    }

    /// Cancels the armed removal; the location stays saved.
    fn cancel_remove_network_location(&mut self) {
        self.network_remove_confirm = None;
        self.status = String::from("Remove network location cancelled");
    }

    fn navigate_to(&mut self, target: String, verb: &str) {
        // From Home or the Recycle Bin, opening the startup root itself
        // is still a real navigation (a volume may root at "/"), so the
        // already-there short-circuit only applies inside the directory
        // view.
        if target == self.root && !self.home_open && !self.trash_open && self.library_open.is_none()
        {
            self.status = format!("{verb}: already at {target}");
            return;
        }
        self.back.push(self.location_entry());
        self.forward.clear();
        self.home_open = false;
        self.trash_open = false;
        self.library_open = None;
        self.clear_confirms();
        self.set_current_root(target, verb);
    }

    /// Resolves one catalogue root for activation.
    ///
    /// Ready (and read-only) entries with a path navigate straight to the
    /// resolved path — never a display label joined onto the current
    /// root. Every other state explains itself in the status line and
    /// leaves the current location (Home or directory) unchanged:
    /// grant-needed and revoked name the missing access, missing and
    /// unmounted say so plainly, an unsupported-protocol location
    /// quotes core's own denied reason, the virtual Trash root opens
    /// the Recycle Bin view (a backend listing, not a directory), and
    /// the virtual Network root reports its placeholder destination.
    fn open_root(&mut self, id: &RootId) {
        let Some(entry) = self.roots.iter().find(|entry| &entry.id == id) else {
            self.status = format!("{}: not found", root_label(id));
            return;
        };
        let label = entry.label.clone();
        let path = entry.path.clone();
        let needs_grant = matches!(
            entry.availability,
            RootAvailability::NeedsGrant | RootAvailability::Revoked
        );
        let missing = matches!(entry.availability, RootAvailability::Missing);
        let unmounted = matches!(entry.availability, RootAvailability::Unmounted);
        let ready = matches!(
            entry.availability,
            RootAvailability::Ready | RootAvailability::ReadOnly
        );
        let is_trash = matches!(entry.id, RootId::Trash);
        let is_network = matches!(entry.id, RootId::Network);
        let unsupported = matches!(entry.availability, RootAvailability::UnsupportedProtocol);
        if unsupported {
            // Core owns the exact wording ("unsupported protocol"):
            // its routing verdict for this availability is a denial
            // carrying that reason, and the face quotes it verbatim
            // rather than inventing its own sentence. No protocol
            // client is contacted and the user stays put.
            let reason = match sovera_core::roots::route_for_entry(entry) {
                RootRoute::Denied(reason) => reason,
                _ => String::from("unsupported protocol"),
            };
            self.status = format!("{label}: {reason}");
            return;
        }
        if needs_grant {
            self.status = format!("{label} needs access granted");
            return;
        }
        if missing {
            self.status = format!("{label}: not found");
            return;
        }
        if unmounted {
            self.status = format!("{label}: not mounted");
            return;
        }
        if !ready {
            self.status = format!("{label}: not available");
            return;
        }
        // The trash catalogue entry is virtual (no path): it opens the
        // Recycle Bin view wherever the user currently stands, so Back
        // returns through the sentinel stack to Home or the folder.
        if is_trash {
            self.open_trash_view("Open");
            return;
        }
        match path {
            Some(path) => self.navigate_to(path, "Open"),
            None if is_network => {
                self.status = String::from("Network is not available yet");
            }
            None => {
                self.status = format!("{label}: not available");
            }
        }
    }

    /// Resolves a face-supplied root key (see `crate::root_id_key`, the
    /// encoding the Slint models carry) onto [`GuiAction::OpenRoot`]
    /// semantics. An unknown key — an unseeded catalogue, say — explains
    /// itself instead of navigating anywhere.
    pub fn open_root_by_key(&mut self, key: &str) {
        let id = self
            .roots
            .iter()
            .find(|entry| crate::root_id_key(&entry.id) == key)
            .map(|entry| entry.id.clone());
        match id {
            Some(id) => self.open_root(&id),
            None => {
                self.status = String::from("That place is not available");
            }
        }
    }

    fn set_current_root(&mut self, target: String, verb: &str) {
        // A directory root is neither the Home landing, the bin nor
        // a library collection view.
        self.trash_open = false;
        self.library_open = None;
        self.clear_confirms();
        self.root = target.clone();
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            *tab = target.clone();
        }
        self.selected = 0;
        self.marks.clear();
        self.status = format!("{verb}: {target}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_status_reaches_gui_and_a11y_snapshots() {
        let mut app = GuiApp::new().unwrap();

        app.set_status("Cannot list /missing: not found");
        assert_eq!(
            app.snapshot_state().status,
            "Cannot list /missing: not found"
        );
        assert_eq!(
            app.a11y_snapshot().status,
            "Cannot list /missing: not found"
        );

        // Owned `String` values are accepted too, and replace the text.
        app.set_status(String::from("Ready"));
        assert_eq!(app.snapshot_state().status, "Ready");
        assert_eq!(app.a11y_snapshot().status, "Ready");
    }

    fn root_entry(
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

    fn app_with_roots(roots: Vec<RootEntry>) -> GuiApp {
        let mut app = GuiApp::new().unwrap();
        app.set_roots(roots);
        app
    }

    #[test]
    fn app_starts_on_the_home_view_not_a_root_listing() {
        let app = GuiApp::new().unwrap();

        assert!(app.home_open(), "launch must land on Home (FR-DSK-01)");
        // The snapshot root keeps its existing startup value: Home is a
        // view over it, not a fabricated directory.
        assert_eq!(app.snapshot_state().root, "/");
    }

    #[test]
    fn open_root_ready_navigates_to_the_resolved_path() {
        let mut app = app_with_roots(vec![root_entry(
            RootId::Desktop,
            "Desktop",
            Some("/home/test/Desktop"),
            RootAvailability::Ready,
        )]);

        app.handle_action(GuiAction::OpenRoot(RootId::Desktop));

        let snapshot = app.snapshot_state();
        assert_eq!(snapshot.root, "/home/test/Desktop");
        assert!(!app.home_open(), "opening a root leaves the Home view");
        // Regression guard for the old bare-label defect: the target is
        // the resolved path, never "/Desktop" joined onto the old root.
        assert_ne!(snapshot.root, "/Desktop");

        // Back returns to the Home view, not to a "/" listing.
        app.handle_action(GuiAction::Back);
        assert!(app.home_open(), "Back from a root must return to Home");
    }

    #[test]
    fn open_root_needs_grant_explains_and_stays_put() {
        let mut app = app_with_roots(vec![root_entry(
            RootId::Downloads,
            "Downloads",
            Some("/home/test/Downloads"),
            RootAvailability::NeedsGrant,
        )]);

        app.handle_action(GuiAction::OpenRoot(RootId::Downloads));

        let snapshot = app.snapshot_state();
        assert_eq!(snapshot.root, "/", "a denied root must not navigate");
        assert!(app.home_open(), "still on the landing the user came from");
        assert!(
            snapshot.status.contains("Downloads")
                && snapshot.status.contains("needs access granted"),
            "status must name the missing grant: {}",
            snapshot.status
        );
    }

    #[test]
    fn open_root_missing_reports_not_found_without_navigating() {
        let mut app = app_with_roots(vec![root_entry(
            RootId::Pictures,
            "Pictures",
            Some("/home/test/Pictures"),
            RootAvailability::Missing,
        )]);

        app.handle_action(GuiAction::OpenRoot(RootId::Pictures));

        let snapshot = app.snapshot_state();
        assert_eq!(snapshot.root, "/");
        assert!(
            snapshot.status.contains("Pictures") && snapshot.status.contains("not found"),
            "status must distinguish missing from empty: {}",
            snapshot.status
        );
    }

    #[test]
    fn open_root_volume_id_round_trips_by_key_and_by_id() {
        let volume = RootId::Volume {
            mount_point: String::from("/mnt/data"),
        };
        let mut app = app_with_roots(vec![root_entry(
            volume.clone(),
            "/mnt/data",
            Some("/mnt/data"),
            RootAvailability::Ready,
        )]);

        // The Slint-facing key encoding must round-trip a volume id.
        let key = crate::root_id_key(&volume);
        assert_eq!(key, "volume:/mnt/data");
        app.open_root_by_key(&key);
        assert_eq!(app.snapshot_state().root, "/mnt/data");

        // And the typed action resolves the same entry directly.
        app.handle_action(GuiAction::Back);
        assert!(app.home_open());
        app.handle_action(GuiAction::OpenRoot(volume));
        assert_eq!(app.snapshot_state().root, "/mnt/data");
    }

    #[test]
    fn open_root_trash_opens_the_recycle_bin_view() {
        let mut app = app_with_roots(vec![root_entry(
            RootId::Trash,
            "Recycle Bin",
            None,
            RootAvailability::Ready,
        )]);

        app.handle_action(GuiAction::OpenRoot(RootId::Trash));

        assert!(app.trash_open(), "the trash root opens the bin view");
        assert!(!app.home_open(), "the bin replaces the Home landing");
        assert!(app.trash_loading(), "opening marks the mirror stale");

        // Back returns to the Home landing through the sentinel stack.
        app.handle_action(GuiAction::Back);
        assert!(app.home_open(), "Back from the bin returns to Home");
        assert!(!app.trash_open());
    }

    #[test]
    fn open_home_from_a_directory_then_back_restores_it() {
        let mut app = GuiApp::new().unwrap();
        app.set_root("/home/test").unwrap();
        assert!(!app.home_open());

        app.handle_action(GuiAction::OpenHome);
        assert!(app.home_open(), "OpenHome shows the landing");
        // Home has no parent: Up explains instead of listing "/".
        app.handle_action(GuiAction::Up);
        assert_eq!(app.snapshot_state().status, "Already at the top level");

        app.handle_action(GuiAction::Back);
        assert!(!app.home_open(), "Back leaves Home for the directory");
        assert_eq!(app.snapshot_state().root, "/home/test");
    }

    #[test]
    fn open_root_unknown_id_reports_not_found() {
        let mut app = GuiApp::new().unwrap();

        app.handle_action(GuiAction::OpenRoot(RootId::Videos));

        let snapshot = app.snapshot_state();
        assert_eq!(snapshot.root, "/");
        assert!(
            snapshot.status.contains("Videos") && snapshot.status.contains("not found"),
            "an unseeded catalogue must explain itself: {}",
            snapshot.status
        );
    }

    fn library_page(items: Vec<LibraryItem>, truncated: bool) -> LibraryPage {
        LibraryPage {
            items,
            truncated,
            skipped_errors: 0,
        }
    }

    fn library_item(name: &str, path: &str) -> LibraryItem {
        LibraryItem {
            path: String::from(path),
            name: String::from(name),
            size: Some(12),
            modified: Some(1_700_000_000),
            collection: LibraryCollection::Images,
        }
    }

    #[test]
    fn library_open_item_and_back_roundtrip_through_the_sentinel() {
        let mut app = GuiApp::new().unwrap();
        assert!(app.home_open());

        app.handle_action(GuiAction::OpenLibrary(LibraryCollection::Images));
        assert_eq!(app.library_open(), Some(LibraryCollection::Images));
        assert!(!app.home_open());
        assert!(app.library_loading() && app.library_stale());
        assert_eq!(app.snapshot_state().status, "Open: Images");
        assert_eq!(
            library_collection_for_stack_entry("sovera://library/images"),
            Some(LibraryCollection::Images)
        );

        assert!(app.set_library_page(
            LibraryCollection::Images,
            library_page(
                vec![library_item("cat.jpg", "/home/test/Pictures/cat.jpg")],
                false
            ),
        ));
        assert_eq!(app.snapshot_state().status, "Images: 1 items");

        // Opening an item navigates by its path; Back returns to the
        // collection view (re-querying), then Back again to Home.
        app.handle_action(GuiAction::OpenLibraryItem(0));
        assert_eq!(app.library_open(), None);
        assert_eq!(app.snapshot_state().root, "/home/test/Pictures/cat.jpg");

        app.handle_action(GuiAction::Back);
        assert_eq!(app.library_open(), Some(LibraryCollection::Images));
        assert!(app.library_entries().is_empty(), "the view re-queries");
        assert!(app.library_stale());

        app.handle_action(GuiAction::Back);
        assert!(app.home_open(), "Back from the collection returns to Home");
        assert_eq!(app.library_open(), None);

        // OpenLibraryItem outside the view explains itself.
        app.handle_action(GuiAction::OpenLibraryItem(0));
        assert_eq!(app.snapshot_state().status, "Library is not open");
    }

    #[test]
    fn library_page_states_are_distinct_and_guarded_by_collection() {
        let mut app = GuiApp::new().unwrap();
        app.handle_action(GuiAction::OpenLibrary(LibraryCollection::Audio));

        // A page for another collection is dropped whole.
        assert!(!app.set_library_page(
            LibraryCollection::Images,
            library_page(vec![library_item("cat.jpg", "/x/cat.jpg")], false),
        ));
        assert!(app.library_entries().is_empty());
        assert_eq!(app.snapshot_state().status, "Open: Audio");

        // Empty, truncated and error are three different sentences.
        assert!(app.set_library_page(LibraryCollection::Audio, library_page(vec![], false)));
        assert_eq!(app.snapshot_state().status, "Audio is empty");
        assert!(app.set_library_page(
            LibraryCollection::Audio,
            library_page(
                vec![
                    library_item("a.mp3", "/x/a.mp3"),
                    library_item("b.mp3", "/x/b.mp3"),
                ],
                true,
            ),
        ));
        assert_eq!(app.snapshot_state().status, "Showing first 2 items");
        assert!(app.library_truncated());
        assert!(app.set_library_error(LibraryCollection::Audio, "disk gone"));
        assert_eq!(app.snapshot_state().status, "Cannot load Audio: disk gone");
        assert_eq!(app.library_error(), Some("disk gone"));
        assert!(!app.library_loading());
    }

    #[test]
    fn home_activations_place_library_between_primaries_and_network() {
        let app = app_with_roots(vec![
            root_entry(
                RootId::Desktop,
                "Desktop",
                Some("/home/test/Desktop"),
                RootAvailability::Ready,
            ),
            root_entry(RootId::Network, "Network", None, RootAvailability::Ready),
            root_entry(RootId::Trash, "Recycle Bin", None, RootAvailability::Ready),
        ]);
        let activations = app.home_activations();
        assert_eq!(activations[0], HomeActivation::Root(RootId::Desktop));
        assert_eq!(
            activations[1..6],
            [
                HomeActivation::Library(LibraryCollection::Images),
                HomeActivation::Library(LibraryCollection::Audio),
                HomeActivation::Library(LibraryCollection::Videos),
                HomeActivation::Library(LibraryCollection::Documents),
                HomeActivation::Library(LibraryCollection::Recent),
            ]
        );
        assert_eq!(activations[6], HomeActivation::Root(RootId::Network));
        assert_eq!(activations[7], HomeActivation::Root(RootId::Trash));
        assert_eq!(
            app.home_activation_at(3),
            Some(HomeActivation::Library(LibraryCollection::Videos))
        );
        // The roots-only view keeps its pre-Library meaning.
        assert_eq!(
            app.home_root_ids(),
            vec![RootId::Desktop, RootId::Network, RootId::Trash]
        );
        assert_eq!(
            library_collection_for_key("library:recent"),
            Some(LibraryCollection::Recent)
        );
    }
}
