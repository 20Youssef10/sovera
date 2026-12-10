// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Headless GUI state machine.
//!
//! Every interaction is applied here before any Slint property is touched, so
//! the same actions produce the same snapshot with no windowing system, no
//! display and no filesystem reads. Rendering only mirrors this state.

use std::collections::BTreeSet;
use std::path::Path;

use crate::{GuiAction, GuiError, GuiSnapshot};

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
            GuiAction::Up => {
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
                    self.forward.push(self.root.clone());
                    self.set_current_root(previous, "Back");
                } else {
                    self.status = String::from("Nothing to go back to");
                }
            }
            GuiAction::Forward => {
                if let Some(next) = self.forward.pop() {
                    self.back.push(self.root.clone());
                    self.set_current_root(next, "Forward");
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

    fn navigate_to(&mut self, target: String, verb: &str) {
        if target == self.root {
            self.status = format!("{verb}: already at {target}");
            return;
        }
        self.back.push(self.root.clone());
        self.forward.clear();
        self.set_current_root(target, verb);
    }

    fn set_current_root(&mut self, target: String, verb: &str) {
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
}
