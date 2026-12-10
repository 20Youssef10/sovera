// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Keymap presets and on-disk keymap configuration.
//!
//! A [`Keymap`] is a flat list of [`KeyBinding`] → [`Verb`] pairs. Resolution is
//! a small linear scan (well under a hundred bindings), which keeps the mapping
//! easy to inspect and removes any dependence on ordering traits of crossterm's
//! key types. Uppercase vi commands and `Shift` + function keys are handled by
//! [`KeyBinding::from_event`]: a lone `Shift` is discarded, while a `Shift`
//! combined with `Ctrl`/`Alt`/`Super` is preserved.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Deserialize;

/// Preset names accepted by [`Keymap::preset`] and by the `name` key of
/// `keymap.toml`, in display order.
pub const KEYMAP_PRESETS: &[&str] = &["vi", "emacs-lite", "windows", "macos"];

/// A verb is the mode-independent meaning of a key press.
///
/// [`crate::TuiApp::handle_key`] decides how a verb acts in the current
/// [`crate::state::Mode`]; Input, Command and Dialog modes consume printable characters
/// directly and only use `Escape`/`Cancel` from the keymap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// Move the cursor to the previous visible entry.
    Up,
    /// Move the cursor to the next visible entry.
    Down,
    /// Go to the parent directory (vi `h`, arrows and platform equivalents).
    Left,
    /// Enter the highlighted directory (vi `l`, arrows and equivalents).
    Right,
    /// Enter the highlighted directory.
    EnterDir,
    /// Go to the parent directory.
    Parent,
    /// Go back in this pane's directory history.
    HistoryBack,
    /// Go forward in this pane's directory history.
    HistoryForward,
    /// Jump to the first visible entry (the second `g` of vi `gg`).
    Top,
    /// Jump to the last visible entry (vi `G`).
    Bottom,
    /// Open a new tab on the current directory.
    NewTab,
    /// Close the active tab.
    CloseTab,
    /// Switch to tab `n` (1-based; digit keys and Alt/Cmd-number).
    SwitchTab(u8),
    /// Select the next tab, wrapping at the end.
    NextTab,
    /// Select the previous tab, wrapping at the start.
    PrevTab,
    /// Show or hide the second pane.
    ToggleDualPane,
    /// Leave the application (mapped to cancellation in picker mode).
    Quit,
    /// Toggle the mark on the highlighted entry.
    ToggleSelect,
    /// Mark every visible entry.
    SelectAll,
    /// Clear every mark.
    ClearSelection,
    /// Enter visual selection mode.
    Visual,
    /// Cut the marked entries to the clipboard.
    Cut,
    /// Copy the marked entries to the clipboard.
    Yank,
    /// Paste the clipboard into the active pane.
    Paste,
    /// Open the batch rename dialog.
    Rename,
    /// Open the new-folder input.
    Create,
    /// Send the marked entries to the recycle bin.
    Trash,
    /// Ask before permanently deleting the marked entries.
    Delete,
    /// Undo the most recent operations journal.
    Undo,
    /// Show or hide dotfiles.
    ToggleHidden,
    /// Start incremental find.
    Find,
    /// Start an incremental fuzzy filter.
    Filter,
    /// Jump to the next find match.
    NextMatch,
    /// Jump to the previous find match.
    PrevMatch,
    /// Open the command bar.
    Command,
    /// Open the frecency-ranked command palette.
    Frecency,
    /// Open the command palette (without the frecency pre-ranking).
    Palette,
    /// Open the transfer manager overlay.
    Transfer,
    /// Open the help overlay.
    Help,
    /// Confirm the pending destructive action.
    Confirm,
    /// Cancel the current input, dialog or selection.
    Cancel,
    /// Re-read the active directory.
    Refresh,
}

/// A key code plus its significant modifiers.
///
/// A binding never carries `KeyEventKind`; only key presses are dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBinding {
    /// The key itself.
    pub code: KeyCode,
    /// Significant modifiers (`Shift` is dropped when it is the only one).
    pub modifiers: KeyModifiers,
}

impl KeyBinding {
    /// Builds a binding with no modifiers.
    pub fn plain(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Builds a binding with explicit modifiers.
    pub fn modified(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }

    /// Canonicalises a key event for lookup.
    ///
    /// A lone `Shift` is removed so that `G` and `?` work regardless of whether
    /// the terminal reports the press as `Char('G') + SHIFT` or `Char('G')`.
    pub fn from_event(event: KeyEvent) -> Self {
        let significant = event.modifiers
            & (KeyModifiers::SHIFT
                | KeyModifiers::CONTROL
                | KeyModifiers::ALT
                | KeyModifiers::SUPER);
        let modifiers = if significant == KeyModifiers::SHIFT {
            KeyModifiers::NONE
        } else {
            significant
        };
        Self {
            code: event.code,
            modifiers,
        }
    }
}

/// A named, resolvable set of bindings.
///
/// Use [`Keymap::preset`] for a built-in layout and [`Keymap::load_or_default`]
/// to honour `$SOVERA_CONFIG_DIR/keymap.toml` (falling back to vi).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    name: String,
    bindings: Vec<(KeyBinding, Verb)>,
    warning: Option<String>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::preset("vi").unwrap_or_else(|| Self {
            name: "vi".to_owned(),
            bindings: Vec::new(),
            warning: None,
        })
    }
}

impl Keymap {
    /// Returns one of [`KEYMAP_PRESETS`] by name, or `None` for an unknown name.
    pub fn preset(name: &str) -> Option<Self> {
        let bindings = match name {
            "vi" => vi_bindings(),
            "emacs-lite" => emacs_bindings(),
            "windows" => windows_bindings(),
            "macos" => macos_bindings(),
            _ => return None,
        };
        Some(Self {
            name: name.to_owned(),
            bindings,
            warning: None,
        })
    }

    /// Loads `keymap.toml` from the SOVERA config directory.
    ///
    /// Resolution order: `$SOVERA_CONFIG_DIR/keymap.toml`, then
    /// `dirs::config_dir()/sovera/keymap.toml`, then `./.sovera/keymap.toml`.
    /// A missing, unreadable or invalid file silently yields the vi preset; in
    /// the latter two cases [`Keymap::warning`] explains why.
    pub fn load_or_default() -> Self {
        let mut map = Self::default();
        let path = keymap_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<KeymapFile>(&text) {
                Ok(file) => {
                    let wanted = file.preset.name.trim();
                    if wanted.is_empty() {
                        map.warning =
                            Some(format!("{}: empty preset name; using vi", path.display()));
                    } else if let Some(preset) = Self::preset(wanted) {
                        map = preset;
                    } else {
                        map.warning = Some(format!(
                            "{}: unknown preset '{wanted}'; using vi",
                            path.display()
                        ));
                    }
                }
                Err(error) => {
                    map.warning = Some(format!("{}: {error}; using vi", path.display()));
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                map.warning = Some(format!("{}: {error}; using vi", path.display()));
            }
        }
        map
    }

    /// The preset name (`"vi"` unless a config selected another preset).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The fallback explanation when `keymap.toml` could not be used.
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// Resolves a key press into a verb using the exact binding first.
    ///
    /// If no exact binding exists, an ASCII case-flipped fallback is tried so
    /// that terminals disagreeing about the `Shift` bit still behave the same.
    pub fn resolve(&self, key: KeyEvent) -> Option<Verb> {
        let binding = KeyBinding::from_event(key);
        if let Some((_, verb)) = self
            .bindings
            .iter()
            .find(|(candidate, _)| *candidate == binding)
        {
            return Some(*verb);
        }
        if let KeyCode::Char(character) = binding.code {
            for flipped in [
                character.to_ascii_lowercase(),
                character.to_ascii_uppercase(),
            ] {
                let alternate = KeyBinding {
                    code: KeyCode::Char(flipped),
                    modifiers: binding.modifiers,
                };
                if let Some((_, verb)) = self
                    .bindings
                    .iter()
                    .find(|(candidate, _)| *candidate == alternate)
                {
                    return Some(*verb);
                }
            }
        }
        None
    }
}

/// The on-disk shape of `keymap.toml`: `[preset] name = "vi"`.
#[derive(Debug, Default, Deserialize)]
struct KeymapFile {
    #[serde(default)]
    preset: PresetSection,
}

#[derive(Debug, Default, Deserialize)]
struct PresetSection {
    #[serde(default)]
    name: String,
}

/// Returns the keymap file path used by [`Keymap::load_or_default`].
fn keymap_path() -> PathBuf {
    if let Some(directory) = std::env::var_os("SOVERA_CONFIG_DIR") {
        return PathBuf::from(directory).join("keymap.toml");
    }
    match dirs::config_dir() {
        Some(directory) => directory.join("sovera").join("keymap.toml"),
        None => PathBuf::from(".sovera").join("keymap.toml"),
    }
}

// Binding helpers -----------------------------------------------------------

fn plain(code: KeyCode, verb: Verb) -> (KeyBinding, Verb) {
    (KeyBinding::plain(code), verb)
}

fn modified(modifiers: KeyModifiers, code: KeyCode, verb: Verb) -> (KeyBinding, Verb) {
    (KeyBinding::modified(code, modifiers), verb)
}

/// Arrow keys are available in every preset, including vi.
fn arrows() -> Vec<(KeyBinding, Verb)> {
    vec![
        plain(KeyCode::Up, Verb::Up),
        plain(KeyCode::Down, Verb::Down),
        plain(KeyCode::Left, Verb::Left),
        plain(KeyCode::Right, Verb::Right),
    ]
}

fn digit_tabs(modifiers: KeyModifiers) -> Vec<(KeyBinding, Verb)> {
    (1..=9)
        .map(|digit| {
            modified(
                modifiers,
                KeyCode::Char(char::from(b'0' + digit)),
                Verb::SwitchTab(digit),
            )
        })
        .collect()
}

// Presets -------------------------------------------------------------------

fn vi_bindings() -> Vec<(KeyBinding, Verb)> {
    let mut bindings = arrows();
    bindings.extend([
        plain(KeyCode::Char('h'), Verb::Left),
        plain(KeyCode::Char('j'), Verb::Down),
        plain(KeyCode::Char('k'), Verb::Up),
        plain(KeyCode::Char('l'), Verb::Right),
        plain(KeyCode::Char('g'), Verb::Top),
        plain(KeyCode::Char('G'), Verb::Bottom),
        plain(KeyCode::Char('H'), Verb::HistoryBack),
        plain(KeyCode::Char('L'), Verb::HistoryForward),
        plain(KeyCode::Char('t'), Verb::NewTab),
        plain(KeyCode::Char('w'), Verb::CloseTab),
        plain(KeyCode::Char('q'), Verb::Quit),
        plain(KeyCode::Enter, Verb::EnterDir),
        plain(KeyCode::Backspace, Verb::Parent),
        plain(KeyCode::Char(' '), Verb::ToggleSelect),
        plain(KeyCode::Char('A'), Verb::SelectAll),
        plain(KeyCode::Char('U'), Verb::ClearSelection),
        plain(KeyCode::Char('v'), Verb::Visual),
        plain(KeyCode::Char('d'), Verb::Cut),
        plain(KeyCode::Char('y'), Verb::Yank),
        plain(KeyCode::Char('p'), Verb::Paste),
        plain(KeyCode::Char('r'), Verb::Rename),
        plain(KeyCode::Char('a'), Verb::Create),
        plain(KeyCode::Delete, Verb::Trash),
        plain(KeyCode::Char('x'), Verb::Delete),
        plain(KeyCode::Char('.'), Verb::ToggleHidden),
        plain(KeyCode::Char(';'), Verb::Find),
        plain(KeyCode::Char('/'), Verb::Filter),
        plain(KeyCode::Char('n'), Verb::NextMatch),
        plain(KeyCode::Char('N'), Verb::PrevMatch),
        plain(KeyCode::Char(':'), Verb::Command),
        plain(KeyCode::Char('z'), Verb::Frecency),
        plain(KeyCode::Char('T'), Verb::Transfer),
        plain(KeyCode::Char('?'), Verb::Help),
        plain(KeyCode::F(8), Verb::ToggleDualPane),
        plain(KeyCode::Esc, Verb::Cancel),
        plain(KeyCode::Char('u'), Verb::Undo),
        modified(KeyModifiers::CONTROL, KeyCode::Char('p'), Verb::Palette),
        modified(KeyModifiers::CONTROL, KeyCode::Char('z'), Verb::Undo),
    ]);
    bindings.extend(digit_tabs(KeyModifiers::NONE));
    bindings
}

fn emacs_bindings() -> Vec<(KeyBinding, Verb)> {
    let mut bindings = arrows();
    bindings.extend([
        // Every preset must have a documented way out in Normal mode
        // (raw mode turns Ctrl-C into a key event, not a signal).
        plain(KeyCode::Char('q'), Verb::Quit),
        plain(KeyCode::Enter, Verb::EnterDir),
        plain(KeyCode::Backspace, Verb::Parent),
        plain(KeyCode::Delete, Verb::Trash),
        plain(KeyCode::Esc, Verb::Cancel),
        plain(KeyCode::Char(' '), Verb::ToggleSelect),
        plain(KeyCode::Char('v'), Verb::Visual),
        plain(KeyCode::Char(':'), Verb::Command),
        plain(KeyCode::Char('?'), Verb::Help),
        modified(KeyModifiers::CONTROL, KeyCode::Char('p'), Verb::Up),
        modified(KeyModifiers::CONTROL, KeyCode::Char('n'), Verb::Down),
        modified(KeyModifiers::CONTROL, KeyCode::Char('b'), Verb::Left),
        modified(KeyModifiers::CONTROL, KeyCode::Char('f'), Verb::Right),
        modified(KeyModifiers::CONTROL, KeyCode::Char('a'), Verb::SelectAll),
        modified(KeyModifiers::CONTROL, KeyCode::Char('k'), Verb::Cut),
        modified(KeyModifiers::CONTROL, KeyCode::Char('x'), Verb::Cut),
        modified(KeyModifiers::CONTROL, KeyCode::Char('y'), Verb::Yank),
        modified(KeyModifiers::CONTROL, KeyCode::Char('v'), Verb::Paste),
        modified(KeyModifiers::CONTROL, KeyCode::Char('s'), Verb::Find),
        modified(KeyModifiers::CONTROL, KeyCode::Char('h'), Verb::Filter),
        modified(KeyModifiers::CONTROL, KeyCode::Char('t'), Verb::NewTab),
        modified(KeyModifiers::CONTROL, KeyCode::Char('w'), Verb::CloseTab),
        modified(KeyModifiers::CONTROL, KeyCode::Char('z'), Verb::Undo),
        modified(KeyModifiers::CONTROL, KeyCode::Char('l'), Verb::Palette),
        modified(KeyModifiers::ALT, KeyCode::Left, Verb::HistoryBack),
        modified(KeyModifiers::ALT, KeyCode::Right, Verb::HistoryForward),
        modified(KeyModifiers::SHIFT, KeyCode::F(3), Verb::PrevMatch),
        plain(KeyCode::F(1), Verb::Help),
        plain(KeyCode::F(2), Verb::Rename),
        plain(KeyCode::F(3), Verb::NextMatch),
        plain(KeyCode::F(5), Verb::Frecency),
        plain(KeyCode::F(8), Verb::ToggleDualPane),
        plain(KeyCode::Char('/'), Verb::Filter),
        plain(KeyCode::Char('r'), Verb::Rename),
        plain(KeyCode::Char('a'), Verb::Create),
        plain(KeyCode::Char('x'), Verb::Delete),
        plain(KeyCode::Char('.'), Verb::ToggleHidden),
        plain(KeyCode::Char('T'), Verb::Transfer),
    ]);
    bindings.extend(digit_tabs(KeyModifiers::ALT));
    bindings
}

fn windows_bindings() -> Vec<(KeyBinding, Verb)> {
    let mut bindings = arrows();
    bindings.extend([
        plain(KeyCode::Char('q'), Verb::Quit),
        plain(KeyCode::Enter, Verb::EnterDir),
        plain(KeyCode::Backspace, Verb::Parent),
        plain(KeyCode::Delete, Verb::Trash),
        plain(KeyCode::Esc, Verb::Cancel),
        plain(KeyCode::Char(' '), Verb::ToggleSelect),
        plain(KeyCode::Char(':'), Verb::Command),
        plain(KeyCode::Char('?'), Verb::Help),
        plain(KeyCode::Char('.'), Verb::ToggleHidden),
        modified(KeyModifiers::SHIFT, KeyCode::Delete, Verb::Delete),
        modified(KeyModifiers::CONTROL, KeyCode::Char('c'), Verb::Yank),
        modified(KeyModifiers::CONTROL, KeyCode::Char('x'), Verb::Cut),
        modified(KeyModifiers::CONTROL, KeyCode::Char('v'), Verb::Paste),
        modified(KeyModifiers::CONTROL, KeyCode::Char('a'), Verb::SelectAll),
        modified(KeyModifiers::CONTROL, KeyCode::Char('n'), Verb::Create),
        modified(KeyModifiers::CONTROL, KeyCode::Char('t'), Verb::NewTab),
        modified(KeyModifiers::CONTROL, KeyCode::Char('w'), Verb::CloseTab),
        modified(KeyModifiers::CONTROL, KeyCode::Char('f'), Verb::Find),
        modified(KeyModifiers::CONTROL, KeyCode::Char('h'), Verb::Filter),
        modified(KeyModifiers::CONTROL, KeyCode::Char('z'), Verb::Undo),
        modified(KeyModifiers::CONTROL, KeyCode::Char('p'), Verb::Palette),
        modified(KeyModifiers::CONTROL, KeyCode::Char('m'), Verb::Transfer),
        modified(KeyModifiers::CONTROL, KeyCode::Tab, Verb::NextTab),
        modified(KeyModifiers::CONTROL, KeyCode::BackTab, Verb::PrevTab),
        modified(KeyModifiers::ALT, KeyCode::Left, Verb::HistoryBack),
        modified(KeyModifiers::ALT, KeyCode::Right, Verb::HistoryForward),
        modified(KeyModifiers::SHIFT, KeyCode::F(3), Verb::PrevMatch),
        plain(KeyCode::F(1), Verb::Help),
        plain(KeyCode::F(2), Verb::Rename),
        plain(KeyCode::F(3), Verb::NextMatch),
        plain(KeyCode::F(5), Verb::Refresh),
        plain(KeyCode::F(8), Verb::ToggleDualPane),
    ]);
    bindings.extend(digit_tabs(KeyModifiers::ALT));
    bindings
}

fn macos_bindings() -> Vec<(KeyBinding, Verb)> {
    let command = KeyModifiers::SUPER;
    let mut bindings = arrows();
    bindings.extend([
        plain(KeyCode::Char('q'), Verb::Quit),
        plain(KeyCode::Enter, Verb::EnterDir),
        plain(KeyCode::Delete, Verb::Trash),
        plain(KeyCode::Esc, Verb::Cancel),
        plain(KeyCode::Char(' '), Verb::ToggleSelect),
        plain(KeyCode::Char('v'), Verb::Visual),
        plain(KeyCode::Char(':'), Verb::Command),
        plain(KeyCode::Char('?'), Verb::Help),
        modified(command, KeyCode::Up, Verb::Parent),
        modified(command, KeyCode::Left, Verb::HistoryBack),
        modified(command, KeyCode::Right, Verb::HistoryForward),
        modified(command, KeyCode::Char('c'), Verb::Yank),
        modified(command, KeyCode::Char('x'), Verb::Cut),
        modified(command, KeyCode::Char('v'), Verb::Paste),
        modified(command, KeyCode::Char('a'), Verb::SelectAll),
        modified(command, KeyCode::Backspace, Verb::Trash),
        modified(
            command | KeyModifiers::SHIFT,
            KeyCode::Backspace,
            Verb::Delete,
        ),
        modified(command, KeyCode::Char('n'), Verb::Create),
        modified(command, KeyCode::Char('t'), Verb::NewTab),
        modified(command, KeyCode::Char('w'), Verb::CloseTab),
        modified(command, KeyCode::Char('f'), Verb::Find),
        modified(command, KeyCode::Char('g'), Verb::NextMatch),
        modified(
            command | KeyModifiers::SHIFT,
            KeyCode::Char('g'),
            Verb::PrevMatch,
        ),
        modified(command, KeyCode::Char('k'), Verb::Filter),
        modified(command, KeyCode::Char('z'), Verb::Undo),
        modified(command, KeyCode::Char('p'), Verb::Palette),
        modified(command, KeyCode::Char('m'), Verb::Transfer),
        modified(
            command | KeyModifiers::SHIFT,
            KeyCode::Char('.'),
            Verb::ToggleHidden,
        ),
        plain(KeyCode::F(1), Verb::Help),
        plain(KeyCode::F(2), Verb::Rename),
        plain(KeyCode::F(5), Verb::Frecency),
        plain(KeyCode::F(8), Verb::ToggleDualPane),
        plain(KeyCode::Char('r'), Verb::Rename),
        plain(KeyCode::Char('a'), Verb::Create),
        plain(KeyCode::Char('x'), Verb::Delete),
    ]);
    bindings.extend(digit_tabs(command));
    bindings
}
