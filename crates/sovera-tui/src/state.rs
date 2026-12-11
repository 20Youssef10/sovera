// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors
//
//! Observable TUI state.
//!
//! Every field is public so a test can build a fixture by hand, and every
//! concept also has an accessor so callers do not need to remember layout
//! details. In particular:
//!
//! - [`AppState::active_pane`], [`AppState::pane`] and [`AppState::panes`]
//!   expose the two panes;
//! - [`PaneState::root`], [`PaneState::tabs`], [`PaneState::active_tab`],
//!   [`PaneState::selected`] and [`PaneState::entries`] expose the root, tabs,
//!   cursor and visible entries of a pane;
//! - [`AppState::mode`], [`AppState::dialog`] and [`AppState::status`] expose
//!   the current mode, optional [`DialogKind`] and status message;
//! - [`AppState::is_dual_pane`] and [`AppState::is_picker`] expose the two
//!   display profiles.

use std::collections::{BTreeMap, BTreeSet};

use sovera_core::TransferProgress;
use sovera_ext::ExtStatus;
use sovera_vfs::{Entry, EntryKind, VfsPath};

/// Interaction mode of the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Normal navigation; keymap verbs are dispatched.
    Normal,
    /// Visual selection anchored at [`AppState::visual_anchor`].
    Visual,
    /// The `:` command bar is open; text goes to [`AppState::command`].
    Command,
    /// A one-line input is open; text goes to [`AppState::input`].
    Input,
    /// A modal dialog is open; see [`AppState::dialog`].
    Dialog,
}

/// Which modal overlay is open.
///
/// The overlay's data lives in dedicated fields: [`AppState::rename`],
/// [`AppState::transfer`], [`AppState::palette`] and [`AppState::confirm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    /// Batch rename with a live old → new table.
    Rename,
    /// Transfer manager with per-file progress rows.
    Transfer,
    /// Fuzzy command palette.
    Palette,
    /// Key reference overlay.
    Help,
    /// Yes/no confirmation for a permanent delete.
    Confirm,
    /// Installed-extension manager panel (ADR-0017 D5).
    Extensions,
}

impl DialogKind {
    /// Stable lowercase label used by status messages and snapshots.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rename => "rename",
            Self::Transfer => "transfer",
            Self::Palette => "palette",
            Self::Help => "help",
            Self::Confirm => "confirm",
            Self::Extensions => "extensions",
        }
    }
}

/// Purpose of the one-line [`Mode::Input`] editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputAction {
    /// Create a directory from the entered name.
    Create,
    /// Rename the highlighted entry to the entered name.
    RenameSingle,
    /// Live fuzzy filter over visible entry names.
    Filter,
    /// Live incremental find over visible entry names.
    Find,
    /// Reserved for inputs opened from the command palette.
    Command,
}

/// One tab in a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    /// Directory shown by this tab.
    pub path: VfsPath,
    /// Short label derived from [`Tab::path`].
    pub title: String,
}

impl Tab {
    /// Creates a tab on `path` with a deterministic short title.
    pub fn new(path: VfsPath) -> Self {
        let title = std::path::Path::new(path.as_str())
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| path.as_str().to_owned());
        Self { path, title }
    }
}

/// Everything a single pane owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneState {
    /// Current directory; kept in sync with the active [`Tab::path`].
    pub root: VfsPath,
    /// Tabs opened in this pane, in display order.
    pub tabs: Vec<Tab>,
    /// Zero-based index of the active tab.
    pub active_tab: usize,
    /// Zero-based index of the highlighted entry in [`PaneState::entries`].
    pub selected: usize,
    /// Visible (hidden-filtered and fuzzy-filtered) entries.
    pub entries: Vec<Entry>,
    /// Unfiltered entries last read from disk.
    pub all_entries: Vec<Entry>,
    /// Full paths of entries toggled with `Space`.
    ///
    /// Marks are stable entry identities (the entry's path in this pane),
    /// never bare indices into the visible list: a view index silently
    /// re-points at a different file after sorting, filtering or toggling
    /// hidden files, and destructive operations consume these paths.
    /// `apply_view` prunes only identities that no longer exist in the
    /// unfiltered listing; an identity that is merely filtered out of the
    /// current view stays marked but does not resolve (see
    /// [`PaneState::marked_paths`]) until it becomes visible again.
    pub marked: BTreeSet<VfsPath>,
    /// Active fuzzy filter pattern.
    pub filter: String,
    /// Active incremental find pattern.
    pub find: String,
    /// Whether dotfiles are shown.
    pub show_hidden: bool,
    /// Directories visited in this pane, oldest first.
    pub history: Vec<VfsPath>,
    /// Index in [`PaneState::history`] of the current directory, when known.
    pub history_index: usize,
}

impl PaneState {
    /// Deterministic pane constructor; performs no I/O.
    pub fn new(root: VfsPath, entries: Vec<Entry>) -> Self {
        let mut pane = Self {
            root: root.clone(),
            tabs: vec![Tab::new(root)],
            active_tab: 0,
            selected: 0,
            entries: Vec::new(),
            all_entries: entries,
            marked: BTreeSet::new(),
            filter: String::new(),
            find: String::new(),
            show_hidden: false,
            history: Vec::new(),
            history_index: 0,
        };
        // Keep the caller's order (the real backend already sorts) but apply
        // the default hidden-file policy immediately.
        pane.apply_view();
        pane
    }

    /// Current directory of this pane.
    pub fn root(&self) -> &VfsPath {
        &self.root
    }

    /// Alias for [`PaneState::root`], for callers that think in terms of paths.
    pub fn path(&self) -> &VfsPath {
        &self.root
    }

    /// Tabs opened in this pane.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// Index of the active tab.
    pub fn active_tab(&self) -> usize {
        self.active_tab
    }

    /// Index of the highlighted entry.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Visible entries, in display order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Paths of entries toggled with `Space` (stable identities, not indices).
    pub fn marked(&self) -> &BTreeSet<VfsPath> {
        &self.marked
    }

    /// The full path of `entry` in this pane; the identity a mark stores.
    pub fn path_for_entry(&self, entry: &Entry) -> VfsPath {
        entry_path(&self.root, &entry.name)
    }

    /// Whether `entry` is currently marked.
    pub fn is_marked(&self, entry: &Entry) -> bool {
        self.marked.contains(&self.path_for_entry(entry))
    }

    /// Visible marked entries, in display order.
    pub fn marked_entries(&self) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|entry| self.is_marked(entry))
            .collect()
    }

    /// Paths of the visible marked entries, in display order.
    ///
    /// Marked entries that are filtered out of the current view are
    /// deliberately excluded: acting on an invisible file would repeat the
    /// wrong-target hazard the identity marks exist to remove.
    pub fn marked_paths(&self) -> Vec<VfsPath> {
        self.marked_entries()
            .into_iter()
            .map(|entry| self.path_for_entry(entry))
            .collect()
    }

    /// Marks `entry` (by identity).
    pub fn mark_entry(&mut self, entry: &Entry) {
        let path = self.path_for_entry(entry);
        self.marked.insert(path);
    }

    /// Marks every currently visible entry.
    pub fn mark_all_visible(&mut self) {
        self.marked = self
            .entries
            .iter()
            .map(|entry| self.path_for_entry(entry))
            .collect();
    }

    /// Active fuzzy filter pattern.
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Active incremental find pattern.
    pub fn find(&self) -> &str {
        &self.find
    }

    /// Whether dotfiles are shown.
    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    /// Recomputes [`PaneState::entries`] from the unfiltered listing.
    ///
    /// Hidden entries are removed unless [`PaneState::show_hidden`] is set, and
    /// a non-empty [`PaneState::filter`] is ranked with `fuzzy_filter`. The
    /// cursor is clamped to the resulting view. Marks keep their entry
    /// identities across the view change (sorting, filtering and hidden-file
    /// toggles all route through here); only identities whose entry has
    /// disappeared from the unfiltered listing are pruned.
    pub fn apply_view(&mut self) {
        let mut visible: Vec<Entry> = self
            .all_entries
            .iter()
            .filter(|entry| self.show_hidden || !entry.hidden)
            .cloned()
            .collect();
        if !self.filter.is_empty() {
            let names: Vec<String> = visible.iter().map(|entry| entry.name.clone()).collect();
            let ranked = sovera_search::fuzzy_filter(&names, &self.filter);
            let filtered: Vec<Entry> = ranked
                .into_iter()
                .filter_map(|(index, _)| visible.get(index).cloned())
                .collect();
            visible = filtered;
        }
        self.entries = visible;
        if self.selected >= self.entries.len() {
            self.selected = self.entries.len().saturating_sub(1);
        }
        // Prune by identity against the unfiltered listing, never by view
        // position: a mark whose entry is merely filtered out survives (but
        // does not resolve while invisible); a mark whose entry is gone is
        // dropped so a later file of the same name cannot inherit it.
        // Building the live identity set costs a path join + BTree
        // insert per entry; with nothing marked there is nothing to
        // prune (always the case for a fresh pane), so skip it.
        if !self.marked.is_empty() {
            let live: BTreeSet<VfsPath> = self
                .all_entries
                .iter()
                .map(|entry| entry_path(&self.root, &entry.name))
                .collect();
            self.marked.retain(|path| live.contains(path));
        }
    }

    /// Moves the cursor by `delta` entries, saturating at both ends.
    pub fn move_cursor(&mut self, delta: isize) {
        let last = self.entries.len().saturating_sub(1) as isize;
        let current = self.selected as isize;
        self.selected = (current + delta).clamp(0, last) as usize;
    }

    /// Toggles the mark on the highlighted entry.
    pub fn toggle_mark(&mut self) {
        let Some(entry) = self.entries.get(self.selected) else {
            return;
        };
        let path = self.path_for_entry(entry);
        if !self.marked.remove(&path) {
            self.marked.insert(path);
        }
    }
}

/// Joins a final component onto a pane root, mirroring
/// `crate::engine::join_path` (scheme-aware typed join with the local
/// path join as fallback) so mark identities and operation paths agree
/// byte for byte, including on mounted archive/SAF roots.
fn entry_path(root: &VfsPath, name: &str) -> VfsPath {
    root.join(name)
        .unwrap_or_else(|_| VfsPath::local(std::path::Path::new(root.as_str()).join(name)))
}

/// Sort directories first, then by case-insensitive name and raw name.
pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|left, right| {
        let left_dir = left.kind == EntryKind::Dir;
        let right_dir = right.kind == EntryKind::Dir;
        right_dir
            .cmp(&left_dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.name.cmp(&right.name))
    });
}

/// One row of the batch rename table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameRow {
    /// Original path.
    pub old: VfsPath,
    /// Original final component.
    pub old_name: String,
    /// Editable new final component.
    pub new_name: String,
    /// Whether the new name collides with another row or an existing entry.
    pub conflict: bool,
}

/// State of the batch rename dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenameState {
    /// One row per entry being renamed.
    pub rows: Vec<RenameRow>,
    /// Zero-based index of the edited row.
    pub focus: usize,
    /// Validation error shown instead of applying the plan.
    pub error: Option<String>,
}

/// Progress of one transfer row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferRowState {
    /// Queued, not started yet.
    Pending,
    /// Copied and verified.
    Done,
    /// Failed with a human-readable reason.
    Failed(String),
}

/// One row of the transfer manager overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRow {
    /// Source path.
    pub src: VfsPath,
    /// Destination path.
    pub dst: VfsPath,
    /// Outcome of the copy.
    pub state: TransferRowState,
}

/// State of the transfer manager overlay.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferState {
    /// One row per submitted file.
    pub rows: Vec<TransferRow>,
    /// Latest progress snapshot emitted by `TransferManager`.
    pub progress: Option<TransferProgress>,
    /// Zero-based index of the highlighted row.
    pub focus: usize,
    /// Whether a transfer is currently running.
    pub running: bool,
    /// Whether the last transfer has finished.
    pub finished: bool,
    /// Cancellation or transfer error.
    pub error: Option<String>,
}

/// State of the fuzzy command palette.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaletteState {
    /// Text typed by the user.
    pub query: String,
    /// Candidate labels (entry names followed by command names).
    pub items: Vec<String>,
    /// Paths parallel to `items`; empty for command candidates.
    pub paths: Vec<VfsPath>,
    /// `(item index, score)` pairs from `fuzzy_filter`, best first.
    pub results: Vec<(usize, u32)>,
    /// Zero-based index into `results`.
    pub selected: usize,
}

/// State of the permanent-delete confirmation dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfirmState {
    /// Question shown to the user.
    pub prompt: String,
    /// Paths that would be removed.
    pub paths: Vec<VfsPath>,
    /// Whether confirming performs an irreversible deletion.
    pub destructive: bool,
}

// Extensions panel snapshot rows use B's `sovera_ext::ExtStatus` directly
// (ADR-0017 D5): the panel only renders id/name/version/tier/enabled/
// needs_regrant and flips `enabled` locally, queuing an `ExtAction` for the
// embedding face to persist through its manager. The snapshot itself lives
// on `AppState::extensions`, refreshed by faces via `TuiApp::set_extensions`.

/// The complete observable state of the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppState {
    /// Left and right panes; index 0 is active unless changed.
    pub panes: [PaneState; 2],
    /// Zero-based index of the active pane (0 or 1).
    pub active_pane: usize,
    /// Current interaction mode.
    pub mode: Mode,
    /// Open modal overlay, if any.
    pub dialog: Option<DialogKind>,
    /// Status message shown in the footer.
    pub status: String,
    /// Name of the active keymap preset.
    pub keymap_name: String,
    /// Whether two panes are displayed.
    pub dual_pane: bool,
    /// Whether the minimal file-picker profile is active.
    pub picker: bool,
    /// First key of a two-key sequence, currently only vi `gg`.
    pub pending: Option<char>,
    /// What the one-line input editor is editing.
    pub input_action: InputAction,
    /// Current one-line input text.
    pub input: String,
    /// Current `:` command text, including the leading colon.
    pub command: String,
    /// Batch rename dialog data.
    pub rename: RenameState,
    /// Transfer manager data.
    pub transfer: TransferState,
    /// Command palette data.
    pub palette: PaletteState,
    /// Confirmation dialog data.
    pub confirm: ConfirmState,
    /// Entry indices matching the last incremental find.
    pub matches: Vec<usize>,
    /// Zero-based index into `matches`.
    pub match_index: usize,
    /// Clipboard paths from `d` (cut) or `y` (yank).
    pub clipboard: Vec<VfsPath>,
    /// Whether the clipboard holds a cut rather than a copy.
    pub cut: bool,
    /// Frecency counters keyed by path string, used by the `z` palette.
    pub frecency: BTreeMap<String, u64>,
    /// Anchor of the current visual selection.
    pub visual_anchor: usize,
    /// Installed-extension snapshot shown by the extensions panel.
    ///
    /// Owned by the calling face (built from its `ExtensionManager`); the
    /// panel only flips `enabled` / drops rows locally and reports the
    /// intended change through `TuiApp::drain_ext_actions`.
    pub extensions: Vec<ExtStatus>,
    /// Zero-based index of the highlighted row in [`AppState::extensions`].
    pub extensions_selected: usize,
}

impl AppState {
    /// Deterministic constructor used by tests and by `TuiApp`.
    ///
    /// Pane 0 receives `entries`; pane 1 starts empty. No filesystem access is
    /// performed, so snapshots are stable across machines.
    pub fn new(root: VfsPath, entries: Vec<Entry>) -> Self {
        Self {
            panes: [
                PaneState::new(root.clone(), entries),
                PaneState::new(root, Vec::new()),
            ],
            active_pane: 0,
            mode: Mode::Normal,
            dialog: None,
            status: "Ready".to_owned(),
            keymap_name: "vi".to_owned(),
            dual_pane: false,
            picker: false,
            pending: None,
            input_action: InputAction::Create,
            input: String::new(),
            command: String::new(),
            rename: RenameState::default(),
            transfer: TransferState::default(),
            palette: PaletteState::default(),
            confirm: ConfirmState::default(),
            matches: Vec::new(),
            match_index: 0,
            clipboard: Vec::new(),
            cut: false,
            frecency: BTreeMap::new(),
            visual_anchor: 0,
            extensions: Vec::new(),
            extensions_selected: 0,
        }
    }

    /// Active pane, falling back to pane 0 if `active_pane` is out of range.
    pub fn active_pane(&self) -> &PaneState {
        let index = if self.active_pane < self.panes.len() {
            self.active_pane
        } else {
            0
        };
        &self.panes[index]
    }

    /// Mutable active pane, falling back to pane 0.
    pub fn active_pane_mut(&mut self) -> &mut PaneState {
        let index = if self.active_pane < self.panes.len() {
            self.active_pane
        } else {
            0
        };
        &mut self.panes[index]
    }

    /// Pane at `index`, or `None` when the index is not 0 or 1.
    pub fn pane(&self, index: usize) -> Option<&PaneState> {
        self.panes.get(index)
    }

    /// Mutable pane at `index`.
    pub fn pane_mut(&mut self, index: usize) -> Option<&mut PaneState> {
        self.panes.get_mut(index)
    }

    /// Both panes, left first.
    pub fn panes(&self) -> &[PaneState; 2] {
        &self.panes
    }

    /// Current mode.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Open dialog, if any.
    pub fn dialog(&self) -> Option<&DialogKind> {
        self.dialog.as_ref()
    }

    /// Status message shown in the footer.
    pub fn status(&self) -> &str {
        &self.status
    }

    /// Whether the second pane is displayed.
    pub fn is_dual_pane(&self) -> bool {
        self.dual_pane
    }

    /// Whether the minimal picker profile is active.
    pub fn is_picker(&self) -> bool {
        self.picker
    }

    /// Current directory of the active pane.
    pub fn current_dir(&self) -> &VfsPath {
        &self.active_pane().root
    }

    /// Visible entries of the active pane.
    pub fn visible_entries(&self) -> &[Entry] {
        &self.active_pane().entries
    }

    /// Replaces the status message.
    pub fn set_status(&mut self, message: impl Into<String>) {
        self.status = message.into();
    }

    /// Replaces the extensions panel snapshot, clamping the highlight.
    pub fn set_extensions(&mut self, extensions: Vec<ExtStatus>) {
        self.extensions = extensions;
        if self.extensions_selected >= self.extensions.len() {
            self.extensions_selected = self.extensions.len().saturating_sub(1);
        }
    }

    /// The highlighted extension row, when the snapshot is not empty.
    pub fn selected_extension(&self) -> Option<&ExtStatus> {
        self.extensions.get(self.extensions_selected)
    }
}
