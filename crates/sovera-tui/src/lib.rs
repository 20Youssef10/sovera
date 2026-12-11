// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Terminal user interface for SOVERA.
//!
//! [`TuiApp`] is the face other crates drive: construct it with [`TuiApp::new`]
//! (or [`TuiApp::picker`] for the minimal profile), feed it key presses with
//! [`TuiApp::handle_key`] and draw it with [`TuiApp::render`]. Tests can bypass
//! the terminal entirely by building an [`AppState`] and calling
//! [`render_state`] against a `TestBackend`.
//!
//! The default keymap is vi-first (`h/j/k/l`, `gg/G`, `d/y/p`, `:` …) and the
//! `vi`, `emacs-lite`, `windows` and `macos` presets all resolve to the same
//! [`Verb`] set. Mutations go through `sovera_core::OpsEngine`; the palette and
//! the live filter use `sovera_search::fuzzy_filter`. Rendering is pure and
//! never performs I/O.

#![forbid(unsafe_code)]

mod engine;
mod error;
mod keymap;
mod render;
mod state;

pub use error::TuiError;
pub use keymap::{KEYMAP_PRESETS, KeyBinding, Keymap, Verb};
pub use render::render_state;
pub use sovera_core::MountTable;
pub use sovera_ext::ExtStatus;
pub use sovera_vfs::{Entry, EntryKind, VfsPath};
pub use state::{
    AppState, ConfirmState, DialogKind, InputAction, Mode, PaletteState, PaneState, RenameRow,
    RenameState, Tab, TransferRow, TransferRowState, TransferState, sort_entries,
};

use std::collections::BTreeSet;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use sovera_core::{
    ConflictPolicy, Op, OpHook, OperationPlan, OpsEngine, RemoveMode, TransferManager,
    TransferProgress,
};

use crate::state::TransferRowState as RowState;

/// What a single key press meant to the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiOutcome {
    /// Keep the event loop running.
    Continue,
    /// Leave the application.
    Quit,
    /// Picker mode selected these paths.
    Selected(Vec<VfsPath>),
    /// Picker mode was dismissed without a selection.
    Cancelled,
}

/// An intended change to one installed extension, queued by the extensions
/// panel for the embedding face to apply through its `ExtensionManager`.
///
/// The panel flips the snapshot row immediately so the screen stays
/// responsive; the face owns persistence (enabled set, grants, removal) and
/// retrieves queued actions with [`TuiApp::drain_ext_actions`] after handling
/// a key. The identifier is the extension `id`, never a filesystem path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtAction {
    /// Enable the extension with this id.
    Enable(String),
    /// Disable the extension with this id.
    Disable(String),
    /// Remove the extension with this id.
    Remove(String),
}

/// Event-driven terminal application.
///
/// [`TuiApp::state`] and [`TuiApp::state_mut`] expose the observable
/// [`AppState`]; see its rustdoc for the pane, tab, mode and dialog accessors.
pub struct TuiApp {
    state: AppState,
    keymap: Keymap,
    engine: OpsEngine,
    transfer: TransferManager,
    /// Backend resolution for listings and mutations: `Some` when the
    /// embedding face injected a [`MountTable`] (archive/SAF roots then
    /// list and operate through their mounted backends), `None` for the
    /// historical local-only default (`Session::open` + local engines).
    mounts: Option<MountTable>,
    /// Extension changes queued by the panel, drained by the embedding face.
    ext_actions: Vec<ExtAction>,
    /// Live progress/result channel of a background transfer, while one runs.
    transfer_rx: Option<std::sync::mpsc::Receiver<engine::TransferUpdate>>,
}

impl TuiApp {
    /// Opens `root` using the keymap from `keymap.toml`, falling back to vi.
    ///
    /// A missing or unreadable directory is reported in [`AppState::status`]
    /// rather than failing construction, so a stale path still yields a usable
    /// application.
    ///
    /// # Errors
    ///
    /// The constructor is currently infallible but returns a `Result` so faces
    /// can be written against a stable signature as configuration grows.
    pub fn new(root: VfsPath) -> Result<Self, TuiError> {
        let keymap = Keymap::load_or_default();
        Self::with_keymap(root, keymap)
    }

    /// Opens `root` (keymap from `keymap.toml`) resolving every listing
    /// and mutation through `mounts`, so archive/SAF roots browse like
    /// local ones. Construction still performs no other I/O than the
    /// initial listing, exactly like [`TuiApp::new`].
    ///
    /// # Errors
    ///
    /// Infallible today; see [`TuiApp::new`].
    pub fn with_mounts(root: VfsPath, mounts: MountTable) -> Result<Self, TuiError> {
        let keymap = Keymap::load_or_default();
        Self::with_keymap_and_mounts(root, keymap, mounts)
    }

    /// Opens `root` with an explicit keymap, bypassing `keymap.toml`.
    ///
    /// # Errors
    ///
    /// Infallible today; see [`TuiApp::new`].
    pub fn with_keymap(root: VfsPath, keymap: Keymap) -> Result<Self, TuiError> {
        Self::build(root, keymap, None)
    }

    /// Opens `root` with an explicit keymap and an injected [`MountTable`]
    /// (see [`TuiApp::with_mounts`]).
    ///
    /// # Errors
    ///
    /// Infallible today; see [`TuiApp::new`].
    pub fn with_keymap_and_mounts(
        root: VfsPath,
        keymap: Keymap,
        mounts: MountTable,
    ) -> Result<Self, TuiError> {
        Self::build(root, keymap, Some(mounts))
    }

    /// Shared constructor: `mounts` is `None` for the local-only default
    /// (existing callers and tests keep `Session::open` semantics and
    /// local engines) and `Some` to thread one table through listings,
    /// the operations engine and the transfer manager alike.
    fn build(root: VfsPath, keymap: Keymap, mounts: Option<MountTable>) -> Result<Self, TuiError> {
        let mut state = match engine::list_dir_with_mounts(&root, mounts.as_ref()) {
            Ok(entries) => AppState::new(root, entries),
            Err(error) => {
                let mut state = AppState::new(root, Vec::new());
                state.status = error.to_string();
                state
            }
        };
        state.keymap_name = keymap.name().to_owned();
        if let Some(warning) = keymap.warning() {
            state.status = warning.to_owned();
        }
        // Register the extension hooks (ADR-0017 D4) on both engines. A
        // manager that cannot be opened (unwritable config/state location)
        // degrades to hookless execution with a stderr warning.
        let hooks: Vec<Arc<dyn OpHook>> = match engine::extension_hooks() {
            Some(hook) => vec![hook],
            None => {
                eprintln!("warning: extension hooks unavailable; proceeding without them");
                Vec::new()
            }
        };
        let mut ops_engine = match &mounts {
            Some(mounts) => OpsEngine::with_mounts(mounts.clone()),
            None => OpsEngine::new(),
        };
        ops_engine.set_hooks(hooks.clone());
        let mut transfer = match &mounts {
            Some(mounts) => TransferManager::with_mounts(2, mounts.clone()),
            None => TransferManager::new(2),
        };
        transfer.set_hooks(hooks);
        Ok(Self {
            state,
            keymap,
            engine: ops_engine,
            transfer,
            mounts,
            ext_actions: Vec::new(),
            transfer_rx: None,
        })
    }

    /// Opens the minimal file-picker profile on `root`.
    ///
    /// `Enter` selects the marked paths (or the highlighted entry), `Esc`
    /// cancels. The renderer shows a single list with a one-line hint.
    ///
    /// # Errors
    ///
    /// Infallible today; see [`TuiApp::new`].
    pub fn picker(root: VfsPath) -> Result<Self, TuiError> {
        let mut app = Self::new(root)?;
        app.state.picker = true;
        app.state.status = "Enter: select · Esc: cancel".to_owned();
        Ok(app)
    }

    /// [`TuiApp::picker`] resolving through an injected [`MountTable`], so
    /// the picker can select from mounted archive/SAF roots.
    ///
    /// # Errors
    ///
    /// Infallible today; see [`TuiApp::new`].
    pub fn picker_with_mounts(root: VfsPath, mounts: MountTable) -> Result<Self, TuiError> {
        let mut app = Self::with_mounts(root, mounts)?;
        app.state.picker = true;
        app.state.status = "Enter: select · Esc: cancel".to_owned();
        Ok(app)
    }

    /// The injected mount table, or `None` for the local-only default.
    pub fn mounts(&self) -> Option<&MountTable> {
        self.mounts.as_ref()
    }

    /// Handles one key press and returns what the event loop should do next.
    ///
    /// Only [`KeyEventKind::Press`] events are acted on; repeats and releases
    /// are ignored. Printable characters are consumed directly in Input,
    /// Command and Dialog modes; otherwise the active [`Keymap`] resolves a
    /// [`Verb`].
    ///
    /// # Errors
    ///
    /// Returns [`TuiError`] when an operation or transfer fails.
    pub fn handle_key(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        if key.kind != KeyEventKind::Press {
            return Ok(TuiOutcome::Continue);
        }
        // Settle any background transfer progress/completion first, so a
        // finished transfer updates its rows before the key acts on them.
        self.poll_transfers();
        if key.code == KeyCode::Esc {
            return self.cancel_context();
        }
        match self.state.mode {
            Mode::Normal => self.handle_normal(key),
            Mode::Visual => self.handle_visual(key),
            Mode::Input => self.handle_input(key),
            Mode::Command => self.handle_command(key),
            Mode::Dialog => self.handle_dialog(key),
        }
    }

    /// Draws the current state into `frame`.
    pub fn render(&self, frame: &mut ratatui::Frame) {
        render_state(frame, &self.state);
    }

    /// Observable application state.
    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// Mutable application state, for tests that want to seed a fixture.
    pub fn state_mut(&mut self) -> &mut AppState {
        &mut self.state
    }

    /// Replaces the extensions panel snapshot shown by
    /// [`DialogKind::Extensions`].
    ///
    /// Faces build the snapshot from their `ExtensionManager::list()`; the
    /// panel mutates only this copy and
    /// queues [`ExtAction`]s for the face to persist.
    pub fn set_extensions(&mut self, extensions: Vec<ExtStatus>) {
        self.state.set_extensions(extensions);
    }

    /// The current extensions panel snapshot.
    pub fn extensions(&self) -> &[ExtStatus] {
        &self.state.extensions
    }

    /// Takes every extension change queued since the last call, in order.
    pub fn drain_ext_actions(&mut self) -> Vec<ExtAction> {
        std::mem::take(&mut self.ext_actions)
    }

    /// Drains background transfer progress and applies completion, without
    /// handling a key. The event loop calls this every iteration (between
    /// polls), and [`TuiApp::handle_key`] calls it before dispatching, so a
    /// running transfer stays cancellable and its dialog stays live.
    pub fn poll_background(&mut self) {
        self.poll_transfers();
    }

    /// Applies every pending [`engine::TransferUpdate`] without blocking.
    fn poll_transfers(&mut self) {
        use std::sync::mpsc::TryRecvError;
        let Some(receiver) = self.transfer_rx.as_ref() else {
            return;
        };
        loop {
            match receiver.try_recv() {
                Ok(engine::TransferUpdate::Progress(progress)) => {
                    self.state.transfer.progress = Some(progress);
                }
                Ok(engine::TransferUpdate::Finished(Ok((report, snapshots)))) => {
                    self.transfer_rx = None;
                    self.finish_transfer(report, &snapshots);
                    return;
                }
                Ok(engine::TransferUpdate::Finished(Err(error))) => {
                    self.transfer_rx = None;
                    self.state.transfer.running = false;
                    self.state.transfer.error = Some(error.clone());
                    self.state.status = format!("Transfer failed: {error}");
                    return;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.transfer_rx = None;
                    if self.state.transfer.running {
                        self.state.transfer.running = false;
                        self.state.transfer.error =
                            Some("Transfer worker stopped unexpectedly".to_owned());
                        self.state.status = "Transfer worker stopped unexpectedly".to_owned();
                    }
                    return;
                }
            }
        }
    }

    /// Applies a completed background transfer to the dialog rows and status.
    fn finish_transfer(
        &mut self,
        report: sovera_core::TransferReport,
        snapshots: &[TransferProgress],
    ) {
        let row_count = self.state.transfer.rows.len();
        for row in self.state.transfer.rows.iter_mut() {
            let failed = report
                .failed
                .iter()
                .any(|message| message.contains(row.src.as_str()));
            row.state = if failed {
                RowState::Failed("copy failed".to_owned())
            } else {
                RowState::Done
            };
        }
        self.state.transfer.progress = snapshots.last().copied().or(Some(TransferProgress {
            bytes: report.bytes,
            total: report.bytes,
            files_done: report.files,
            files_total: row_count,
        }));
        self.state.transfer.running = false;
        self.state.transfer.finished = true;
        self.state.status = format!(
            "Transferred {} file(s), {} failed",
            report.files,
            report.failed.len()
        );
        let index = self.state.active_pane;
        self.refresh(index);
    }

    /// Active pane's selected paths: marks when present, else the cursor.
    ///
    /// Marks resolve by entry identity against the *visible* entries, so a
    /// sort, filter or hidden-file toggle between marking and acting can never
    /// re-point the selection at a different file. When marks exist but none
    /// are currently visible, the result is empty rather than silently
    /// substituting the cursor entry.
    pub fn selected_paths(&self) -> Vec<VfsPath> {
        let pane = self.state.active_pane();
        if !pane.marked.is_empty() {
            return pane.marked_paths();
        }
        pane.entries
            .get(pane.selected)
            .map(|entry| engine::join_path(&pane.root, &entry.name))
            .into_iter()
            .collect()
    }

    // -- key handling --------------------------------------------------------

    fn handle_normal(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        if self.state.pending == Some('g') {
            self.state.pending = None;
            if key.code == KeyCode::Char('g') {
                self.state.active_pane_mut().selected = 0;
                self.state.status = "Top".to_owned();
                return Ok(TuiOutcome::Continue);
            }
        }
        let verb = match self.keymap.resolve(key) {
            Some(verb) => verb,
            None => return Ok(TuiOutcome::Continue),
        };
        if verb == Verb::Top {
            self.state.pending = Some('g');
            return Ok(TuiOutcome::Continue);
        }
        // Picker mode renders only a list and a hint line: no dialogs, no
        // input/command bars and no status line. Every verb that opens a
        // dialog/input or mutates the filesystem is therefore refused here,
        // so no key can start an invisible permanent delete (or rename,
        // create, paste, trash, undo, transfer…) whose confirmation the
        // user cannot see. Navigation, marking, hidden-toggle, find-next,
        // refresh and quit/cancel keep working, and `Enter` still returns
        // the selected paths unchanged.
        if self.state.picker {
            match verb {
                Verb::Cut
                | Verb::Yank
                | Verb::Paste
                | Verb::Rename
                | Verb::Create
                | Verb::Trash
                | Verb::Delete
                | Verb::Undo
                | Verb::Visual
                | Verb::Command
                | Verb::Frecency
                | Verb::Palette
                | Verb::Transfer
                | Verb::Help
                | Verb::Find
                | Verb::Filter
                | Verb::NewTab
                | Verb::CloseTab
                | Verb::SwitchTab(_)
                | Verb::NextTab
                | Verb::PrevTab
                | Verb::ToggleDualPane => {
                    self.state.status = "Unavailable in the picker".to_owned();
                    return Ok(TuiOutcome::Continue);
                }
                _ => {}
            }
        }
        match verb {
            Verb::Up => self.state.active_pane_mut().move_cursor(-1),
            Verb::Down => self.state.active_pane_mut().move_cursor(1),
            Verb::Left | Verb::Parent => self.go_parent(),
            Verb::Right | Verb::EnterDir => return self.enter_dir(),
            Verb::HistoryBack => self.history_move(-1),
            Verb::HistoryForward => self.history_move(1),
            Verb::Bottom => {
                let pane = self.state.active_pane_mut();
                pane.selected = pane.entries.len().saturating_sub(1);
            }
            Verb::NewTab => self.new_tab(),
            Verb::CloseTab => self.close_tab(),
            Verb::SwitchTab(number) => self.switch_tab(number),
            Verb::NextTab => self.cycle_tab(1),
            Verb::PrevTab => self.cycle_tab(-1),
            Verb::ToggleDualPane => {
                self.state.dual_pane = !self.state.dual_pane;
                self.state.status = format!("dual pane: {}", self.state.dual_pane);
            }
            Verb::ToggleSelect => self.state.active_pane_mut().toggle_mark(),
            Verb::SelectAll => {
                self.state.active_pane_mut().mark_all_visible();
            }
            Verb::ClearSelection => self.state.active_pane_mut().marked.clear(),
            Verb::Visual => {
                self.state.mode = Mode::Visual;
                self.state.visual_anchor = self.state.active_pane().selected;
                self.state.status = "Visual".to_owned();
            }
            Verb::Cut => self.set_clipboard(true),
            Verb::Yank => self.set_clipboard(false),
            Verb::Paste => self.paste()?,
            Verb::Rename => self.open_rename(),
            Verb::Create => self.open_input(InputAction::Create),
            Verb::Trash => self.remove_selected(RemoveMode::Trash)?,
            Verb::Delete => self.open_confirm(),
            Verb::Undo => self.undo_last()?,
            Verb::ToggleHidden => {
                let hidden = {
                    let pane = self.state.active_pane_mut();
                    pane.show_hidden = !pane.show_hidden;
                    pane.apply_view();
                    pane.show_hidden
                };
                self.state.status = format!("hidden: {hidden}");
            }
            Verb::Find => self.open_input(InputAction::Find),
            Verb::Filter => self.open_input(InputAction::Filter),
            Verb::NextMatch => self.cycle_match(1),
            Verb::PrevMatch => self.cycle_match(-1),
            Verb::Command => self.open_command(),
            Verb::Frecency => self.open_palette(true),
            Verb::Palette => self.open_palette(false),
            Verb::Transfer => self.open_transfer(),
            Verb::Help => self.open_dialog(DialogKind::Help),
            Verb::Refresh => self.refresh(self.state.active_pane),
            Verb::Quit => {
                return Ok(if self.state.picker {
                    TuiOutcome::Cancelled
                } else {
                    TuiOutcome::Quit
                });
            }
            Verb::Cancel => return self.cancel_context(),
            Verb::Top => {
                self.state.active_pane_mut().selected = 0;
            }
            Verb::Confirm => {}
        }
        Ok(TuiOutcome::Continue)
    }

    fn handle_visual(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        if self.state.picker {
            // Defence in depth: visual mode cannot be entered from the
            // picker (see `handle_normal`), and must never act there.
            self.state.mode = Mode::Normal;
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        let verb = self.keymap.resolve(key);
        match verb {
            Some(Verb::Up) => self.state.active_pane_mut().move_cursor(-1),
            Some(Verb::Down) => self.state.active_pane_mut().move_cursor(1),
            Some(Verb::Cut) | Some(Verb::Yank) => {
                let anchor = self.state.visual_anchor;
                let cursor = self.state.active_pane().selected;
                let (start, end) = (anchor.min(cursor), anchor.max(cursor));
                // Mark by entry identity, not by view index (see `PaneState::marked`).
                let identities: Vec<VfsPath> = {
                    let pane = self.state.active_pane();
                    (start..=end)
                        .filter_map(|index| pane.entries.get(index))
                        .map(|entry| pane.path_for_entry(entry))
                        .collect()
                };
                self.state.active_pane_mut().marked.extend(identities);
                let cut = verb == Some(Verb::Cut);
                self.state.mode = Mode::Normal;
                self.set_clipboard(cut);
            }
            Some(Verb::Visual) | Some(Verb::Cancel) => {
                self.state.mode = Mode::Normal;
                self.state.status = "Visual ended".to_owned();
            }
            _ => {}
        }
        Ok(TuiOutcome::Continue)
    }

    fn handle_input(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        match key.code {
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
            {
                self.state.input.push(character);
                self.apply_live_input();
            }
            KeyCode::Backspace => {
                self.state.input.pop();
                self.apply_live_input();
            }
            KeyCode::Enter => return self.commit_input(),
            _ => {}
        }
        Ok(TuiOutcome::Continue)
    }

    fn handle_command(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        match key.code {
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
            {
                self.state.command.push(character);
                self.preview_command();
            }
            KeyCode::Backspace => {
                self.state.command.pop();
                self.preview_command();
            }
            KeyCode::Enter => return self.commit_command(),
            _ => {}
        }
        Ok(TuiOutcome::Continue)
    }

    fn handle_dialog(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        if self.state.picker {
            // No dialog is ever opened in picker mode (`open_dialog`
            // refuses); if one is somehow present, dismiss it without
            // acting on any key it might have interpreted.
            self.state.dialog = None;
            self.state.confirm = ConfirmState::default();
            self.state.mode = Mode::Normal;
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        match self.state.dialog {
            Some(DialogKind::Rename) => self.dialog_rename(key),
            Some(DialogKind::Transfer) => self.dialog_transfer(key),
            Some(DialogKind::Palette) => self.dialog_palette(key),
            Some(DialogKind::Help) => {
                self.close_dialog();
                Ok(TuiOutcome::Continue)
            }
            Some(DialogKind::Confirm) => self.dialog_confirm(key),
            Some(DialogKind::Extensions) => self.dialog_extensions(key),
            None => {
                self.state.mode = Mode::Normal;
                Ok(TuiOutcome::Continue)
            }
        }
    }

    // -- navigation ----------------------------------------------------------

    fn go_parent(&mut self) {
        let index = self.state.active_pane;
        let current = self.state.active_pane().root.clone();
        match parent_path(&current) {
            Some(path) => self.load_dir(index, path, None),
            None => self.state.status = "Already at root".to_owned(),
        }
    }

    fn enter_dir(&mut self) -> Result<TuiOutcome, TuiError> {
        let index = self.state.active_pane;
        let (root, entry) = {
            let pane = self.state.active_pane();
            (pane.root.clone(), pane.entries.get(pane.selected).cloned())
        };
        let Some(entry) = entry else {
            if self.state.picker {
                return Ok(TuiOutcome::Selected(Vec::new()));
            }
            self.state.status = "No entry selected".to_owned();
            return Ok(TuiOutcome::Continue);
        };
        let path = engine::join_path(&root, &entry.name);
        if self.state.picker && entry.kind != EntryKind::Dir {
            return Ok(TuiOutcome::Selected(self.selected_paths()));
        }
        if entry.kind == EntryKind::Dir {
            self.load_dir(index, path, None);
        } else {
            self.state.status = format!("{} is not a directory", entry.name);
        }
        Ok(TuiOutcome::Continue)
    }

    fn history_move(&mut self, delta: isize) {
        let index = self.state.active_pane;
        let (length, cursor, current) = {
            let pane = self.state.active_pane();
            (pane.history.len(), pane.history_index, pane.root.clone())
        };
        let target = (cursor as isize + delta).clamp(0, length as isize) as usize;
        if target == cursor {
            self.state.status = "No further history".to_owned();
            return;
        }
        let path = if target < length {
            match self
                .state
                .pane(index)
                .and_then(|pane| pane.history.get(target).cloned())
            {
                Some(path) => path,
                None => return,
            }
        } else {
            current
        };
        self.load_dir(index, path, Some(target));
    }

    /// Loads `path` into pane `index`.
    ///
    /// `history_position` is `Some` for history jumps (which must not append)
    /// and `None` for ordinary navigation (which truncates stale future
    /// history and appends the old directory).
    fn load_dir(&mut self, index: usize, path: VfsPath, history_position: Option<usize>) {
        // A failed listing leaves the pane exactly where it was (root,
        // entries, marks and history intact): replacing the content with an
        // empty view on a transient error would lose the user's place and
        // present an unreadable directory as an empty one.
        let entries = match engine::list_dir_with_mounts(&path, self.mounts.as_ref()) {
            Ok(entries) => entries,
            Err(error) => {
                self.state.status = format!("Cannot read {path}: {error}");
                return;
            }
        };
        if let Some(pane) = self.state.pane_mut(index) {
            match history_position {
                Some(position) => pane.history_index = position,
                None => {
                    pane.history.truncate(pane.history_index);
                    pane.history.push(pane.root.clone());
                    pane.history_index = pane.history.len();
                }
            }
            pane.root = path.clone();
            if let Some(tab) = pane.tabs.get_mut(pane.active_tab) {
                tab.path = path.clone();
                tab.title = title_for(&path);
            }
            pane.selected = 0;
            pane.marked.clear();
            pane.filter.clear();
            pane.find.clear();
            pane.all_entries = entries;
            pane.apply_view();
        }
        *self
            .state
            .frecency
            .entry(path.as_str().to_owned())
            .or_insert(0) += 1;
        self.state.status = path.to_string();
    }

    /// Re-reads a pane's directory without changing tab or history state.
    ///
    /// On failure the previous listing stays on screen (with the error in
    /// the status line) instead of being wiped to an empty view.
    fn refresh(&mut self, index: usize) {
        let root = match self.state.pane(index) {
            Some(pane) => pane.root.clone(),
            None => return,
        };
        let entries = match engine::list_dir_with_mounts(&root, self.mounts.as_ref()) {
            Ok(entries) => entries,
            Err(error) => {
                self.state.status = format!("Cannot read {root}: {error}");
                return;
            }
        };
        if let Some(pane) = self.state.pane_mut(index) {
            pane.all_entries = entries;
            pane.apply_view();
        }
        self.state.status = format!("Refreshed {root}");
    }

    fn new_tab(&mut self) {
        let index = self.state.active_pane;
        let (path, count) = {
            let pane = self.state.active_pane();
            (pane.root.clone(), pane.tabs.len())
        };
        if count >= 9 {
            self.state.status = "At most nine tabs are supported".to_owned();
            return;
        }
        let number = {
            let Some(pane) = self.state.pane_mut(index) else {
                return;
            };
            pane.tabs.push(Tab::new(path));
            pane.active_tab = pane.tabs.len() - 1;
            pane.active_tab + 1
        };
        self.state.status = format!("Tab {number}");
    }

    fn close_tab(&mut self) {
        let index = self.state.active_pane;
        let count = self.state.active_pane().tabs.len();
        if count <= 1 {
            self.state.status = "Cannot close the last tab".to_owned();
            return;
        }
        let path = {
            let pane = self.state.active_pane_mut();
            let active = pane.active_tab.min(pane.tabs.len().saturating_sub(1));
            pane.tabs.remove(active);
            pane.active_tab = active.min(pane.tabs.len() - 1);
            pane.tabs[pane.active_tab].path.clone()
        };
        self.load_dir(index, path, None);
    }

    fn switch_tab(&mut self, number: u8) {
        if number == 0 {
            return;
        }
        let index = self.state.active_pane;
        let target = usize::from(number) - 1;
        let count = self.state.active_pane().tabs.len();
        if target >= count {
            self.state.status = format!("No tab {number}");
            return;
        }
        let path = match self
            .state
            .pane(index)
            .and_then(|pane| pane.tabs.get(target))
        {
            Some(tab) => tab.path.clone(),
            None => return,
        };
        if let Some(pane) = self.state.pane_mut(index) {
            pane.active_tab = target;
        }
        self.load_dir(index, path, None);
    }

    fn cycle_tab(&mut self, delta: isize) {
        let index = self.state.active_pane;
        let path = {
            let pane = self.state.active_pane();
            if pane.tabs.is_empty() {
                return;
            }
            let length = pane.tabs.len() as isize;
            let next = (pane.active_tab as isize + delta).rem_euclid(length) as usize;
            pane.tabs[next].path.clone()
        };
        if let Some(pane) = self.state.pane_mut(index) {
            let length = pane.tabs.len();
            pane.active_tab =
                (pane.active_tab as isize + delta).rem_euclid(length as isize) as usize;
        }
        self.load_dir(index, path, None);
    }

    fn cycle_match(&mut self, delta: isize) {
        if self.state.matches.is_empty() {
            self.state.status = "No find matches".to_owned();
            return;
        }
        let length = self.state.matches.len() as isize;
        let next = (self.state.match_index as isize + delta).rem_euclid(length) as usize;
        self.state.match_index = next;
        if let Some(&entry_index) = self.state.matches.get(next) {
            self.state.active_pane_mut().selected = entry_index;
            self.state.status = format!("Match {} of {}", next + 1, length);
        }
    }

    // -- clipboard and mutations --------------------------------------------

    fn set_clipboard(&mut self, cut: bool) {
        let paths = self.selected_paths();
        self.state.clipboard = paths.clone();
        self.state.cut = cut;
        self.state.status = format!(
            "{} {} path(s)",
            if cut { "Cut" } else { "Yanked" },
            paths.len()
        );
    }

    fn paste(&mut self) -> Result<(), TuiError> {
        if self.state.picker {
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(());
        }
        let sources = self.state.clipboard.clone();
        if sources.is_empty() {
            self.state.status = "Clipboard is empty".to_owned();
            return Ok(());
        }
        let destination = self.state.active_pane().root.clone();
        let plan = if self.state.cut {
            OpsEngine::plan_move(&sources, &destination, ConflictPolicy::Rename)
        } else {
            OpsEngine::plan_copy(&sources, &destination, ConflictPolicy::Rename)
        };
        let journal = engine::execute_plan(&mut self.engine, plan)?;
        let failed = journal.failed.len();
        // Retain only the sources whose operation failed: discarding the
        // whole clipboard after a partial paste would silently drop the
        // user's pending cut for the items that never moved.
        let failed_sources: BTreeSet<VfsPath> = journal
            .failed
            .iter()
            .filter_map(|(op, _)| match op {
                Op::Copy { src, .. } | Op::Move { src, .. } => Some(src.clone()),
                _ => None,
            })
            .collect();
        if failed_sources.is_empty() {
            self.state.clipboard.clear();
            self.state.cut = false;
        } else {
            self.state
                .clipboard
                .retain(|path| failed_sources.contains(path));
        }
        self.state.status = format!(
            "{} operation(s), {} failed{}",
            journal.completed.len(),
            failed,
            if failed_sources.is_empty() {
                ""
            } else {
                " (failed items kept on the clipboard)"
            }
        );
        self.refresh(self.state.active_pane);
        Ok(())
    }

    fn remove_selected(&mut self, mode: RemoveMode) -> Result<(), TuiError> {
        if self.state.picker {
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(());
        }
        let paths = self.selected_paths();
        if paths.is_empty() {
            self.state.status = "Nothing selected".to_owned();
            return Ok(());
        }
        let journal = engine::execute_plan(&mut self.engine, OpsEngine::plan_remove(&paths, mode))?;
        let index = self.state.active_pane;
        self.state.status = format!(
            "{} removed, {} failed",
            journal.completed.len(),
            journal.failed.len()
        );
        self.refresh(index);
        Ok(())
    }

    fn undo_last(&mut self) -> Result<(), TuiError> {
        if self.state.picker {
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(());
        }
        let undone = engine::undo(&mut self.engine)?;
        self.state.status = match undone {
            Some(operation) => format!("Undid {operation:?}"),
            None => "Nothing to undo".to_owned(),
        };
        self.refresh(self.state.active_pane);
        Ok(())
    }

    // -- one-line input ------------------------------------------------------

    fn open_input(&mut self, action: InputAction) {
        if self.state.picker {
            self.state.status = "Unavailable in the picker".to_owned();
            return;
        }
        self.state.input_action = action;
        self.state.input.clear();
        self.state.mode = Mode::Input;
        self.state.dialog = None;
        self.state.status = "Type a name · Enter: apply · Esc: cancel".to_owned();
    }

    fn apply_live_input(&mut self) {
        let action = self.state.input_action;
        let value = self.state.input.clone();
        let index = self.state.active_pane;
        match action {
            InputAction::Filter => {
                if let Some(pane) = self.state.pane_mut(index) {
                    pane.filter = value;
                    pane.apply_view();
                }
            }
            InputAction::Find => {
                let names: Vec<String> = self
                    .state
                    .active_pane()
                    .entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect();
                self.state.matches = sovera_search::fuzzy_filter(&names, &value)
                    .into_iter()
                    .map(|(position, _)| position)
                    .collect();
                self.state.match_index = 0;
                if let Some(&first) = self.state.matches.first() {
                    self.state.active_pane_mut().selected = first;
                }
                if let Some(pane) = self.state.pane_mut(index) {
                    pane.find = value;
                }
            }
            InputAction::Create | InputAction::RenameSingle | InputAction::Command => {}
        }
    }

    fn commit_input(&mut self) -> Result<TuiOutcome, TuiError> {
        if self.state.picker {
            // Input mode cannot be entered in the picker; never execute a
            // create/rename from a stale input state there.
            self.state.input.clear();
            self.state.mode = Mode::Normal;
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        let action = self.state.input_action;
        let value = self.state.input.trim().to_owned();
        let index = self.state.active_pane;
        let root = self.state.active_pane().root.clone();
        self.state.input.clear();
        self.state.mode = Mode::Normal;
        match action {
            InputAction::Create => {
                if value.is_empty() {
                    self.state.status = "Empty name".to_owned();
                    return Ok(TuiOutcome::Continue);
                }
                if !is_valid_new_name(&value) {
                    self.state.status = "Invalid name".to_owned();
                    return Ok(TuiOutcome::Continue);
                }
                let path = engine::join_path(&root, &value);
                let plan = OperationPlan {
                    actions: vec![Op::CreateDir {
                        path,
                        recursive: false,
                    }],
                };
                let journal = engine::execute_plan(&mut self.engine, plan)?;
                self.state.status = match journal.failed.first() {
                    Some((_, message)) => format!("Create failed: {message}"),
                    None => format!("Created {value}"),
                };
                self.refresh(index);
            }
            InputAction::RenameSingle => {
                let source = {
                    let pane = self.state.active_pane();
                    pane.entries
                        .get(pane.selected)
                        .map(|entry| engine::join_path(&pane.root, &entry.name))
                };
                let Some(source) = source else {
                    self.state.status = "No entry selected".to_owned();
                    return Ok(TuiOutcome::Continue);
                };
                if !is_valid_new_name(&value) {
                    self.state.status = "Invalid name".to_owned();
                    return Ok(TuiOutcome::Continue);
                }
                let destination = engine::join_path(&root, &value);
                let plan = OperationPlan {
                    actions: vec![Op::Rename {
                        from: source,
                        to: destination,
                    }],
                };
                let journal = engine::execute_plan(&mut self.engine, plan)?;
                self.state.status = match journal.failed.first() {
                    Some((_, message)) => format!("Rename failed: {message}"),
                    None => format!("Renamed to {value}"),
                };
                self.refresh(index);
            }
            InputAction::Filter => {
                let filter = self
                    .state
                    .pane(index)
                    .map(|pane| pane.filter.clone())
                    .unwrap_or_default();
                self.state.status = format!("Filter: {filter}");
            }
            InputAction::Find => self.state.status = format!("Find: {value}"),
            InputAction::Command => {}
        }
        Ok(TuiOutcome::Continue)
    }

    // -- command bar and palette --------------------------------------------

    fn open_command(&mut self) {
        if self.state.picker {
            self.state.status = "Unavailable in the picker".to_owned();
            return;
        }
        self.state.command = ":".to_owned();
        self.state.mode = Mode::Command;
        self.state.dialog = None;
        self.state.status = "Command · Enter: run · Esc: cancel".to_owned();
    }

    fn command_names() -> Vec<String> {
        [
            "quit",
            "write",
            "tabnew",
            "tabclose",
            "dual",
            "hidden",
            "transfer",
            "extensions",
            "help",
            "frecency",
            "undo",
            "refresh",
            "sort name",
            "sort size",
            "sort time",
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect()
    }

    fn preview_command(&mut self) {
        let query = self
            .state
            .command
            .strip_prefix(':')
            .unwrap_or(&self.state.command)
            .trim()
            .to_owned();
        if query.is_empty() {
            return;
        }
        let names = Self::command_names();
        if let Some(&(index, _)) = sovera_search::fuzzy_filter(&names, &query).first() {
            self.state.status = format!("Command: {}", names[index]);
        }
    }

    fn commit_command(&mut self) -> Result<TuiOutcome, TuiError> {
        if self.state.picker {
            // The command bar cannot be opened in the picker, and the
            // palette (its only other caller) is gated there too.
            self.state.command.clear();
            self.state.mode = Mode::Normal;
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        let raw = self
            .state
            .command
            .strip_prefix(':')
            .unwrap_or(&self.state.command)
            .trim()
            .to_owned();
        self.state.command.clear();
        self.state.mode = Mode::Normal;
        if raw.is_empty() {
            return Ok(TuiOutcome::Continue);
        }
        let (head, tail) = raw.split_once(' ').unwrap_or((raw.as_str(), ""));
        match head {
            "q" | "quit" => {
                return Ok(if self.state.picker {
                    TuiOutcome::Cancelled
                } else {
                    TuiOutcome::Quit
                });
            }
            // SOVERA edits no file contents, so there is nothing to write;
            // claiming "Written" would report an action that never happened.
            "w" | "write" => {
                self.state.status = "Write not applicable in the file browser".to_owned()
            }
            "tabnew" => self.new_tab(),
            "tabclose" => self.close_tab(),
            "dual" => {
                self.state.dual_pane = !self.state.dual_pane;
                self.state.status = format!("dual pane: {}", self.state.dual_pane);
            }
            "hidden" => {
                let pane = self.state.active_pane_mut();
                pane.show_hidden = !pane.show_hidden;
                pane.apply_view();
            }
            "transfer" => self.open_transfer(),
            "extensions" => self.open_extensions(),
            "help" => self.open_dialog(DialogKind::Help),
            "frecency" => self.open_palette(true),
            "undo" => self.undo_last()?,
            "refresh" => self.refresh(self.state.active_pane),
            "sort" => self.sort_current(tail.trim()),
            other => {
                let names: Vec<String> = self
                    .state
                    .active_pane()
                    .entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect();
                let matches = sovera_search::fuzzy_filter(&names, other);
                if let Some(&(index, _)) = matches.first() {
                    self.state.active_pane_mut().selected = index;
                    self.state.status = format!("Found {}", names[index]);
                } else {
                    self.state.status = format!("No match for '{other}'");
                }
            }
        }
        Ok(TuiOutcome::Continue)
    }

    fn sort_current(&mut self, key: &str) {
        let index = self.state.active_pane;
        // An unrecognised key must not silently sort by name while the
        // status line claims the requested order: report it instead.
        if !matches!(key, "name" | "size" | "time") {
            self.state.status = format!("Unknown sort key: {key}");
            return;
        }
        if let Some(pane) = self.state.pane_mut(index) {
            match key {
                "size" => pane.all_entries.sort_by(|left, right| {
                    right
                        .size
                        .cmp(&left.size)
                        .then_with(|| left.name.cmp(&right.name))
                }),
                "time" => pane.all_entries.sort_by(|left, right| {
                    right
                        .modified
                        .cmp(&left.modified)
                        .then_with(|| left.name.cmp(&right.name))
                }),
                _ => sort_entries(&mut pane.all_entries),
            }
            pane.apply_view();
        }
        self.state.status = format!("Sorted by {key}");
    }

    fn open_palette(&mut self, frecency: bool) {
        let pane = self.state.active_pane();
        let mut pairs: Vec<(String, VfsPath, u64)> = pane
            .entries
            .iter()
            .map(|entry| {
                let path = engine::join_path(&pane.root, &entry.name);
                let count = self.state.frecency.get(path.as_str()).copied().unwrap_or(0);
                (entry.name.clone(), path, count)
            })
            .collect();
        if frecency {
            pairs.sort_by(|left, right| right.2.cmp(&left.2).then_with(|| left.0.cmp(&right.0)));
        }
        let mut items: Vec<String> = pairs.iter().map(|pair| pair.0.clone()).collect();
        let mut paths: Vec<VfsPath> = pairs.into_iter().map(|pair| pair.1).collect();
        for name in Self::command_names() {
            items.push(name);
            // An empty path marks a command candidate rather than a file.
            paths.push(VfsPath::local(""));
        }
        let results = sovera_search::fuzzy_filter(&items, "");
        self.state.palette = PaletteState {
            query: String::new(),
            items,
            paths,
            results,
            selected: 0,
        };
        self.open_dialog(DialogKind::Palette);
    }

    fn dialog_palette(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        match key.code {
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
            {
                self.state.palette.query.push(character);
                self.recompute_palette();
            }
            KeyCode::Backspace => {
                self.state.palette.query.pop();
                self.recompute_palette();
            }
            KeyCode::Up => {
                self.state.palette.selected = self.state.palette.selected.saturating_sub(1);
            }
            KeyCode::Down => {
                let last = self.state.palette.results.len().saturating_sub(1);
                self.state.palette.selected =
                    self.state.palette.selected.saturating_add(1).min(last);
            }
            KeyCode::Enter => return self.apply_palette(),
            _ => {}
        }
        Ok(TuiOutcome::Continue)
    }

    fn recompute_palette(&mut self) {
        let items = self.state.palette.items.clone();
        let query = self.state.palette.query.clone();
        let results = sovera_search::fuzzy_filter(&items, &query);
        self.state.palette.selected = self
            .state
            .palette
            .selected
            .min(results.len().saturating_sub(1));
        self.state.palette.results = results;
    }

    fn apply_palette(&mut self) -> Result<TuiOutcome, TuiError> {
        let selected = self.state.palette.selected;
        let Some(&(item_index, _)) = self.state.palette.results.get(selected) else {
            self.state.status = "No palette results".to_owned();
            return Ok(TuiOutcome::Continue);
        };
        let label = self
            .state
            .palette
            .items
            .get(item_index)
            .cloned()
            .unwrap_or_default();
        let path = self.state.palette.paths.get(item_index).cloned();
        self.close_dialog();
        match path {
            Some(path) if !path.as_str().is_empty() => {
                let index = self.state.active_pane;
                let parent = std::path::Path::new(path.as_str())
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map(VfsPath::local);
                let name = std::path::Path::new(path.as_str())
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                if let Some(parent) = parent {
                    self.load_dir(index, parent, None);
                }
                if let (Some(pane), Some(name)) = (self.state.pane_mut(index), name)
                    && let Some(position) = pane.entries.iter().position(|entry| entry.name == name)
                {
                    pane.selected = position;
                }
                self.state.status = format!("Jumped to {label}");
            }
            _ => {
                self.state.command = format!(":{label}");
                return self.commit_command();
            }
        }
        Ok(TuiOutcome::Continue)
    }

    // -- dialogs -------------------------------------------------------------

    fn open_dialog(&mut self, kind: DialogKind) {
        if self.state.picker {
            // The picker renderer draws no dialogs, so opening one would
            // create invisible interactive state (above all the permanent
            // -delete confirmation). Refuse centrally as well as at the
            // verb gate in `handle_normal`.
            self.state.status = "Unavailable in the picker".to_owned();
            return;
        }
        self.state.mode = Mode::Dialog;
        self.state.dialog = Some(kind);
        self.state.pending = None;
    }

    fn close_dialog(&mut self) {
        self.state.dialog = None;
        self.state.mode = Mode::Normal;
    }

    fn open_rename(&mut self) {
        let (root, entries) = {
            let pane = self.state.active_pane();
            // Marks resolve by identity against the visible entries, so a
            // view change between marking and renaming renames the marked
            // files, never their current-row neighbours.
            let entries: Vec<Entry> = if pane.marked.is_empty() {
                pane.entries
                    .get(pane.selected)
                    .cloned()
                    .into_iter()
                    .collect()
            } else {
                pane.marked_entries().into_iter().cloned().collect()
            };
            (pane.root.clone(), entries)
        };
        let rows: Vec<RenameRow> = entries
            .iter()
            .map(|entry| RenameRow {
                old: engine::join_path(&root, &entry.name),
                old_name: entry.name.clone(),
                new_name: entry.name.clone(),
                conflict: false,
            })
            .collect();
        if rows.is_empty() {
            self.state.status = "Nothing to rename".to_owned();
            return;
        }
        self.state.rename = RenameState {
            rows,
            focus: 0,
            error: None,
        };
        self.refresh_rename_conflicts();
        self.open_dialog(DialogKind::Rename);
    }

    fn refresh_rename_conflicts(&mut self) {
        let existing: BTreeSet<String> = self
            .state
            .active_pane()
            .all_entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        let old_names: BTreeSet<String> = self
            .state
            .rename
            .rows
            .iter()
            .map(|row| row.old_name.clone())
            .collect();
        let mut seen = BTreeSet::new();
        for row in self.state.rename.rows.iter_mut() {
            // Conflicts are computed on the trimmed name, which is also the
            // name `apply_rename` would execute.
            let trimmed = row.new_name.trim().to_owned();
            let duplicate = !seen.insert(trimmed.clone());
            let clash = existing.contains(&trimmed) && !old_names.contains(&trimmed);
            row.conflict = duplicate || clash;
        }
    }

    fn dialog_rename(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        let length = self.state.rename.rows.len().saturating_sub(1);
        match key.code {
            KeyCode::Up | KeyCode::BackTab => {
                self.state.rename.focus = self.state.rename.focus.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Tab => {
                self.state.rename.focus = self.state.rename.focus.saturating_add(1).min(length);
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
            {
                let focus = self.state.rename.focus;
                if let Some(row) = self.state.rename.rows.get_mut(focus) {
                    row.new_name.push(character);
                }
                self.state.rename.error = None;
                self.refresh_rename_conflicts();
            }
            KeyCode::Backspace => {
                let focus = self.state.rename.focus;
                if let Some(row) = self.state.rename.rows.get_mut(focus) {
                    row.new_name.pop();
                }
                self.state.rename.error = None;
                self.refresh_rename_conflicts();
            }
            KeyCode::Enter => return self.apply_rename(),
            _ => {}
        }
        Ok(TuiOutcome::Continue)
    }

    fn apply_rename(&mut self) -> Result<TuiOutcome, TuiError> {
        if self.state.picker {
            self.close_dialog();
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        let rows = self.state.rename.rows.clone();
        let root = self.state.active_pane().root.clone();
        let mut seen = BTreeSet::new();
        let mut error: Option<String> = None;
        for row in &rows {
            let name = row.new_name.trim();
            if !is_valid_new_name(name) {
                error = Some(format!("Invalid name: {}", row.new_name));
                break;
            }
            if !seen.insert(name.to_owned()) {
                error = Some(format!("Duplicate name: {name}"));
                break;
            }
            if row.conflict {
                error = Some(format!("Name already exists: {name}"));
                break;
            }
        }
        if let Some(message) = error {
            self.state.rename.error = Some(message);
            return Ok(TuiOutcome::Continue);
        }
        let actions: Vec<Op> = rows
            .iter()
            .filter(|row| row.new_name.trim() != row.old_name)
            .map(|row| Op::Rename {
                from: engine::join_path(&root, &row.old_name),
                // Execute the trimmed name that was validated above.
                to: engine::join_path(&root, row.new_name.trim()),
            })
            .collect();
        if actions.is_empty() {
            self.close_dialog();
            self.state.status = "Nothing renamed".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        let journal = engine::execute_plan(&mut self.engine, OperationPlan { actions })?;
        let failed = journal.failed.len();
        let index = self.state.active_pane;
        self.close_dialog();
        self.state.status = format!("{} renamed, {} failed", journal.completed.len(), failed);
        self.refresh(index);
        Ok(TuiOutcome::Continue)
    }

    fn open_transfer(&mut self) {
        let sources = self.selected_paths();
        if sources.is_empty() {
            self.state.status = "Nothing to transfer".to_owned();
            return;
        }
        let index = self.state.active_pane;
        let other = if index == 0 { 1 } else { 0 };
        let destination = if self.state.dual_pane {
            self.state
                .pane(other)
                .map(|pane| pane.root.clone())
                .unwrap_or_else(|| self.state.active_pane().root.clone())
        } else {
            self.state.active_pane().root.clone()
        };
        let rows: Vec<TransferRow> = sources
            .into_iter()
            .map(|src| {
                let name = std::path::Path::new(src.as_str())
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| src.as_str().to_owned());
                TransferRow {
                    dst: engine::join_path(&destination, &name),
                    src,
                    state: RowState::Pending,
                }
            })
            .collect();
        self.state.transfer = TransferState {
            rows,
            progress: None,
            focus: 0,
            running: false,
            finished: false,
            error: None,
        };
        self.open_dialog(DialogKind::Transfer);
    }

    fn dialog_transfer(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        match key.code {
            KeyCode::Up => self.state.transfer.focus = self.state.transfer.focus.saturating_sub(1),
            KeyCode::Down => {
                let last = self.state.transfer.rows.len().saturating_sub(1);
                self.state.transfer.focus = self.state.transfer.focus.saturating_add(1).min(last);
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                self.transfer.cancel();
                self.state.transfer.error = Some("Cancellation requested".to_owned());
                self.state.status = "Cancelling transfer".to_owned();
            }
            KeyCode::Enter => return self.start_transfer(),
            _ => {}
        }
        Ok(TuiOutcome::Continue)
    }

    /// Starts the queued transfer on a detached worker thread and returns
    /// immediately: progress and completion arrive through `poll_transfers`
    /// (from `handle_key` and the event loop's `poll_background`), so keys —
    /// above all the transfer dialog's own `c` cancel — stay reachable for
    /// the whole copy instead of joining it synchronously.
    fn start_transfer(&mut self) -> Result<TuiOutcome, TuiError> {
        if self.state.picker {
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        self.poll_transfers();
        if self.state.transfer.running || self.transfer_rx.is_some() {
            self.state.status = "Transfer already running".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        let rows = self.state.transfer.rows.clone();
        if rows.is_empty() {
            self.state.status = "No files to transfer".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        if self.transfer.is_cancelled() {
            // Recreate through the same resolver (mounts included), or a
            // cancelled-then-restarted transfer would silently drop back
            // to the local-only manager.
            self.transfer = match &self.mounts {
                Some(mounts) => TransferManager::with_mounts(2, mounts.clone()),
                None => TransferManager::new(2),
            };
            self.state.transfer.error = None;
        }
        for row in self.state.transfer.rows.iter_mut() {
            row.state = RowState::Pending;
        }
        self.state.transfer.running = true;
        self.state.transfer.finished = false;
        self.state.transfer.progress = None;
        let pairs: Vec<(VfsPath, VfsPath, ConflictPolicy)> = rows
            .iter()
            .map(|row| (row.src.clone(), row.dst.clone(), ConflictPolicy::Rename))
            .collect();
        let (updates, receiver) = std::sync::mpsc::channel();
        self.transfer_rx = Some(receiver);
        // `TransferManager` clones share the cancellation flag, so the
        // dialog's `c` key cancels this worker through `self.transfer`.
        let manager = self.transfer.clone();
        std::thread::spawn(move || engine::run_transfer_worker(manager, pairs, updates));
        self.state.status = "Transfer running · c: cancel".to_owned();
        Ok(TuiOutcome::Continue)
    }

    fn open_extensions(&mut self) {
        if self.state.picker {
            self.state.status = "Extensions are unavailable in the picker".to_owned();
            return;
        }
        self.open_dialog(DialogKind::Extensions);
        self.state.status = "Extensions · space: enable/disable · x: remove".to_owned();
    }

    /// Keys in the extensions panel (direct handling, like the transfer
    /// dialog's `c` key): arrows or `j`/`k` move, `space`/`Enter` toggles the
    /// highlighted extension, `x`/`Delete` removes it from the snapshot.
    /// Every change is also queued as an [`ExtAction`] for the embedding face
    /// to apply through its `ExtensionManager`; removal is a plain key here
    /// because the shared confirm dialog is path-based and deletes files.
    fn dialog_extensions(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        let last = self.state.extensions.len().saturating_sub(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.state.extensions_selected = self.state.extensions_selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.state.extensions_selected =
                    self.state.extensions_selected.saturating_add(1).min(last);
            }
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle_selected_extension(),
            KeyCode::Char('x') | KeyCode::Char('X') | KeyCode::Delete => {
                self.remove_selected_extension();
            }
            _ => {}
        }
        Ok(TuiOutcome::Continue)
    }

    fn toggle_selected_extension(&mut self) {
        let selected = self.state.extensions_selected;
        let Some(extension) = self.state.extensions.get_mut(selected) else {
            self.state.status = "No extensions installed".to_owned();
            return;
        };
        extension.enabled = !extension.enabled;
        let (id, enabled) = (extension.id.clone(), extension.enabled);
        self.ext_actions.push(if enabled {
            ExtAction::Enable(id.clone())
        } else {
            ExtAction::Disable(id.clone())
        });
        self.state.status = format!(
            "Extension {id}: {}",
            if enabled { "enabled" } else { "disabled" }
        );
    }

    fn remove_selected_extension(&mut self) {
        if self.state.extensions.is_empty() {
            self.state.status = "No extensions installed".to_owned();
            return;
        }
        let selected = self
            .state
            .extensions_selected
            .min(self.state.extensions.len().saturating_sub(1));
        let removed = self.state.extensions.remove(selected);
        self.state.extensions_selected =
            selected.min(self.state.extensions.len().saturating_sub(1));
        self.ext_actions.push(ExtAction::Remove(removed.id.clone()));
        self.state.status = format!("Removed extension {}", removed.id);
    }

    fn open_confirm(&mut self) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            self.state.status = "Nothing to delete".to_owned();
            return;
        }
        self.state.confirm = ConfirmState {
            prompt: format!("Permanently delete {} path(s)?", paths.len()),
            paths,
            destructive: true,
        };
        self.open_dialog(DialogKind::Confirm);
    }

    fn dialog_confirm(&mut self, key: KeyEvent) -> Result<TuiOutcome, TuiError> {
        if self.state.picker {
            // Belt and braces: no confirmation can ever execute a permanent
            // delete in picker mode, where no dialog is rendered.
            self.close_dialog();
            self.state.confirm = ConfirmState::default();
            self.state.status = "Unavailable in the picker".to_owned();
            return Ok(TuiOutcome::Continue);
        }
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                let paths = self.state.confirm.paths.clone();
                let journal = engine::execute_plan(
                    &mut self.engine,
                    OpsEngine::plan_remove(&paths, RemoveMode::Permanent),
                )?;
                let index = self.state.active_pane;
                self.close_dialog();
                self.state.confirm = ConfirmState::default();
                self.state.status = format!(
                    "Deleted {} path(s), {} failed",
                    journal.completed.len(),
                    journal.failed.len()
                );
                self.refresh(index);
            }
            KeyCode::Char('n') | KeyCode::Char('N') => return self.cancel_context(),
            _ => {}
        }
        Ok(TuiOutcome::Continue)
    }

    fn cancel_context(&mut self) -> Result<TuiOutcome, TuiError> {
        if self.state.picker {
            self.state.mode = Mode::Normal;
            self.state.dialog = None;
            self.state.pending = None;
            return Ok(TuiOutcome::Cancelled);
        }
        self.state.dialog = None;
        self.state.mode = Mode::Normal;
        self.state.pending = None;
        self.state.command.clear();
        self.state.input.clear();
        self.state.rename.error = None;
        self.state.confirm = ConfirmState::default();
        self.state.status = "Cancelled".to_owned();
        Ok(TuiOutcome::Continue)
    }
}

/// Whether a trimmed name may be used as a new final path component.
///
/// Rejects empty names, `.`/`..` traversal components and both path
/// separators (plus NUL, which the filesystem would reject opaquely). The
/// rename paths validate the trimmed name and must execute exactly that
/// trimmed value, so validation and execution cannot drift apart.
fn is_valid_new_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// The parent of `current`, scheme-aware: local paths go through
/// `std::path` (OS separators preserved), while mounted roots are cut
/// textually — `/` for archive paths, `!` for SAF children (see
/// [`VfsPath::join`]) — and re-parsed so the scheme survives. `None` at a
/// filesystem or mount root.
fn parent_path(current: &VfsPath) -> Option<VfsPath> {
    if current.scheme() == "local" {
        return std::path::Path::new(current.as_str())
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| {
                VfsPath::parse(&path.to_string_lossy()).unwrap_or_else(|_| VfsPath::local(path))
            });
    }
    let separator = if current.scheme() == "saf" { '!' } else { '/' };
    let (head, tail) = current.as_str().rsplit_once(separator)?;
    if head.is_empty() || tail.is_empty() {
        return None;
    }
    VfsPath::parse(head).ok()
}

/// Returns the short label used for a tab title.
fn title_for(path: &VfsPath) -> String {
    std::path::Path::new(path.as_str())
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.as_str().to_owned())
}

/// Runs `root` in the alternate screen with raw mode enabled.
///
/// Both raw mode and the alternate screen are restored on every exit path,
/// including errors. Key releases and repeats are ignored.
///
/// # Errors
///
/// Returns [`TuiError`] when terminal setup, rendering or event reading fails,
/// or when an operation invoked by a key fails.
pub fn run(root: VfsPath) -> Result<TuiOutcome, TuiError> {
    run_app(TuiApp::new(root)?)
}

/// [`run`] resolving through an injected [`MountTable`] (archive/SAF
/// roots), for faces that mount backends before launching the TUI.
///
/// # Errors
///
/// Returns [`TuiError`] like [`run`].
pub fn run_with_mounts(root: VfsPath, mounts: MountTable) -> Result<TuiOutcome, TuiError> {
    run_app(TuiApp::with_mounts(root, mounts)?)
}

/// Runs the minimal picker and returns the selected paths, or `None` on
/// cancellation or quit.
///
/// # Errors
///
/// Returns [`TuiError`] when terminal setup or an operation fails.
pub fn run_picker(root: VfsPath) -> Result<Option<Vec<VfsPath>>, TuiError> {
    match run_app(TuiApp::picker(root)?)? {
        TuiOutcome::Selected(paths) => Ok(Some(paths)),
        TuiOutcome::Continue | TuiOutcome::Quit | TuiOutcome::Cancelled => Ok(None),
    }
}

/// [`run_picker`] resolving through an injected [`MountTable`].
///
/// # Errors
///
/// Returns [`TuiError`] like [`run_picker`].
pub fn run_picker_with_mounts(
    root: VfsPath,
    mounts: MountTable,
) -> Result<Option<Vec<VfsPath>>, TuiError> {
    match run_app(TuiApp::picker_with_mounts(root, mounts)?)? {
        TuiOutcome::Selected(paths) => Ok(Some(paths)),
        TuiOutcome::Continue | TuiOutcome::Quit | TuiOutcome::Cancelled => Ok(None),
    }
}

/// Variant of [`run_picker`] that keeps only directory selections.
///
/// Listings and the directory filter resolve through a
/// `MountTable::with_local_backend()` table, so local behaviour is
/// exactly as before (including following a symlinked directory,
/// matching the historical `Path::is_dir` filter). An empty result
/// after filtering is reported as `None`, which the CLI maps to the
/// cancel/empty exit code.
///
/// # Errors
///
/// Returns [`TuiError`] when terminal setup or an operation fails.
pub fn run_picker_dirs_only(root: VfsPath) -> Result<Option<Vec<VfsPath>>, TuiError> {
    run_picker_dirs_only_with_mounts(root, MountTable::with_local_backend())
}

/// [`run_picker_dirs_only`] resolving through an injected
/// [`MountTable`], so directory selections can come from mounted
/// archive/SAF roots too. The filter asks the resolved backend for
/// metadata instead of consulting the local OS path.
pub fn run_picker_dirs_only_with_mounts(
    root: VfsPath,
    mounts: MountTable,
) -> Result<Option<Vec<VfsPath>>, TuiError> {
    let picked = run_picker_with_mounts(root, mounts.clone())?;
    Ok(picked.map(|paths| filter_directories(&mounts, paths)))
}

/// Keeps only the picked paths that `mounts` reports as directories.
///
/// Runs on a scoped worker thread with its own current-thread
/// runtime (the same bridge pattern as `engine` listings), so calling
/// this from a Tokio test never nests runtimes. If the worker cannot
/// run at all, filtering falls back to the historical local
/// `Path::is_dir` check, which is exact for local paths.
fn filter_directories(mounts: &MountTable, paths: Vec<VfsPath>) -> Vec<VfsPath> {
    let joined = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(async move {
                    let mut kept = Vec::new();
                    for path in paths {
                        if is_directory_via_mounts(mounts, &path).await {
                            kept.push(path);
                        }
                    }
                    kept
                }),
                Err(_) => paths
                    .into_iter()
                    .filter(|path| std::path::Path::new(path.as_str()).is_dir())
                    .collect(),
            }
        });
        worker.join()
    });
    joined.unwrap_or_default()
}

/// Whether `mounts` reports `path` as a directory, following symlink
/// components the way `Path::is_dir` does for local paths (so a
/// symlinked directory selection still counts, via its target).
async fn is_directory_via_mounts(mounts: &MountTable, path: &VfsPath) -> bool {
    let mut current = path.clone();
    for _ in 0..8 {
        let Ok(backend) = mounts.backend_for(&current) else {
            return false;
        };
        let Ok(entry) = backend.metadata(&current).await else {
            return false;
        };
        match entry.kind {
            EntryKind::Dir => return true,
            EntryKind::Symlink {
                target: Some(target),
            } => {
                let Some(next) = resolve_link_target(&current, &target) else {
                    return false;
                };
                current = next;
            }
            _ => return false,
        }
    }
    false
}

/// Whether a symlink `target` is absolute for parent-joining purposes
/// in [`resolve_link_target`] below.
///
/// Mirrors `sovera-ext`'s gateway rule (SG-L1(a); duplicated here
/// because this face does not depend on gateway internals):
/// `/`-leading targets are absolute everywhere. On Windows a
/// backslash-leading (`\foo`), drive (`C:...`, rooted or
/// drive-relative) or UNC (`\\server\share`) target is likewise
/// resolved by the OS against the drive/root, never against the
/// link's parent directory — parent-joining it would resolve to a
/// nonsense path inside the link's directory. Unix behaviour is
/// unchanged (backslashes are ordinary filename characters there).
fn symlink_target_is_absolute(target: &str) -> bool {
    if target.starts_with('/') {
        return true;
    }
    #[cfg(windows)]
    return is_windows_absolute_target(target);
    #[cfg(not(windows))]
    return false;
}

/// Windows spellings that must not be parent-joined: root-relative
/// (`\foo`, which also covers UNC `\\server\share`) and
/// drive-prefixed (`C:...`).
#[cfg(windows)]
fn is_windows_absolute_target(target: &str) -> bool {
    let bytes = target.as_bytes();
    target.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Resolves a symlink target against the link's parent path, unless
/// the target is absolute (see [`symlink_target_is_absolute`]), in
/// which case it stands as written.
fn resolve_link_target(link: &VfsPath, target: &str) -> Option<VfsPath> {
    if symlink_target_is_absolute(target) {
        return VfsPath::parse(target).ok();
    }
    match link.as_str().rsplit_once('/') {
        Some(("", _)) => VfsPath::parse(&format!("/{target}")).ok(),
        Some((parent, _)) => VfsPath::parse(&format!("{parent}/{target}")).ok(),
        None => VfsPath::parse(target).ok(),
    }
}

/// Applies every queued extensions-panel action to `manager` (when it could
/// be opened), then re-seeds the panel snapshot from the manager so the
/// screen shows authoritative state. Without a manager the actions are
/// logged and dropped rather than evaporating silently at quit.
fn apply_ext_actions(app: &mut TuiApp, manager: Option<&sovera_ext::ExtensionManager>) {
    let actions = app.drain_ext_actions();
    if actions.is_empty() {
        return;
    }
    let Some(manager) = manager else {
        for action in &actions {
            eprintln!("sovera-tui: dropping extension action {action:?} (no manager)");
        }
        app.state_mut().status = "Extension change not applied (manager unavailable)".to_owned();
        return;
    };
    for action in &actions {
        let result = match action {
            ExtAction::Enable(id) => manager.set_enabled(id, true),
            ExtAction::Disable(id) => manager.set_enabled(id, false),
            ExtAction::Remove(id) => manager.remove(id),
        };
        if let Err(error) = result {
            eprintln!("sovera-tui: extension action {action:?} failed: {error}");
            app.state_mut().status = format!("Extension change failed: {error}");
        }
    }
    app.set_extensions(manager.list());
}

/// Shared raw-mode event loop for both profiles.
fn run_app(mut app: TuiApp) -> Result<TuiOutcome, TuiError> {
    use crossterm::execute;
    use crossterm::terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    };
    use ratatui::Terminal;
    use ratatui::backend::CrosstermBackend;
    use std::io;

    fn io_error(error: impl std::fmt::Display) -> TuiError {
        TuiError::Io(error.to_string())
    }

    // Restore the terminal on panic too, not only on the normal/error paths
    // below: raw mode otherwise survives the process and leaves the user's
    // shell broken. The previous hook still runs after restoration.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        let _ = disable_raw_mode();
        previous_hook(info);
    }));

    // Wire the extensions panel for the shipped binary: seed its snapshot
    // from the manager, then apply every queued action brought in by keys
    // below and re-seed, so toggles/removals persist (and a failed apply
    // snaps the optimistic flip back to the manager's state).
    let ext_manager = engine::extension_manager();
    if let Some(manager) = &ext_manager {
        app.set_extensions(manager.list());
    }

    enable_raw_mode().map_err(io_error)?;
    let mut stdout = io::stdout();
    let entered = execute!(&mut stdout, EnterAlternateScreen).is_ok();
    let outcome = (|| -> Result<TuiOutcome, TuiError> {
        if !entered {
            return Err(TuiError::Io("cannot enter the alternate screen".to_owned()));
        }
        let mut terminal = Terminal::new(CrosstermBackend::new(stdout)).map_err(io_error)?;
        loop {
            app.poll_background();
            terminal.draw(|frame| app.render(frame)).map_err(io_error)?;
            // Poll with a timeout instead of blocking in `read`, so a
            // running background transfer keeps repainting its progress
            // (and its completion is applied) while no key arrives.
            if !crossterm::event::poll(std::time::Duration::from_millis(100)).map_err(io_error)? {
                continue;
            }
            if let Event::Key(key) = crossterm::event::read().map_err(io_error)?
                && key.kind == KeyEventKind::Press
            {
                let outcome = app.handle_key(key)?;
                apply_ext_actions(&mut app, ext_manager.as_deref());
                if outcome != TuiOutcome::Continue {
                    return Ok(outcome);
                }
            }
        }
    })();

    if entered {
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
    let _ = disable_raw_mode();
    outcome
}

#[cfg(test)]
mod tests {
    use super::{KEYMAP_PRESETS, is_valid_new_name, symlink_target_is_absolute};

    #[test]
    fn preset_names_are_stable() {
        insta::assert_snapshot!(KEYMAP_PRESETS.join(","), @"vi,emacs-lite,windows,macos");
    }

    #[test]
    fn new_names_reject_traversal_and_separators() {
        assert!(is_valid_new_name("foo.txt"));
        assert!(is_valid_new_name("foo bar"));
        assert!(!is_valid_new_name(""));
        assert!(!is_valid_new_name("."));
        assert!(!is_valid_new_name(".."));
        assert!(!is_valid_new_name("a/b"));
        assert!(!is_valid_new_name("a\\b"));
        assert!(!is_valid_new_name("a\0b"));
    }

    #[test]
    fn picker_symlink_target_absoluteness_matches_platform_rules() {
        // Mirrors the gateway test (SG-L1(a)): `/`-leading targets are
        // absolute on every platform.
        assert!(symlink_target_is_absolute("/etc/passwd"));
        assert!(symlink_target_is_absolute("/"));

        #[cfg(windows)]
        {
            // Root-relative, UNC and drive spellings must never be
            // parent-joined on Windows.
            assert!(symlink_target_is_absolute("\\foo"));
            assert!(symlink_target_is_absolute("\\\\server\\share\\file"));
            assert!(symlink_target_is_absolute("C:\\foo"));
            assert!(symlink_target_is_absolute("C:foo"));
            assert!(!symlink_target_is_absolute("relative\\path"));
            assert!(!symlink_target_is_absolute("..\\up"));
        }
        #[cfg(not(windows))]
        {
            // Unix: backslashes are ordinary filename characters, so
            // only `/`-leading targets are absolute.
            assert!(!symlink_target_is_absolute("\\foo"));
            assert!(!symlink_target_is_absolute("C:\\foo"));
            assert!(!symlink_target_is_absolute("relative/path"));
        }
    }

    #[test]
    fn a_pty_can_be_opened_for_integration_harnesses() {
        let size = portable_pty::PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        assert!(portable_pty::native_pty_system().openpty(size).is_ok());
    }
}
