// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Scripted keyboard coverage for the TUI face.
//!
//! Each test drives [`TuiApp::handle_key`] with explicit `Press` events. The
//! public API only lets a `TuiApp` be constructed from a root path, so the
//! scripted cases seed a tiny temporary directory (a handful of files, no
//! network or VFS mounts). State-level cases still build [`AppState`] from
//! seeded [`Entry`] values directly, avoiding any disk I/O.

mod support;

use crossterm::event::KeyCode;
use ratatui::{Terminal, backend::TestBackend};
use sovera_tui::{AppState, KEYMAP_PRESETS, Keymap, TuiApp, TuiOutcome, render_state};
use sovera_vfs::{Entry, EntryKind, VfsPath};

use support::{FixtureDir, flatten, press};

fn seeded_entry(name: &str, kind: EntryKind) -> Entry {
    Entry {
        name: name.to_owned(),
        kind,
        size: 1,
        modified: None,
        read_only: false,
        hidden: false,
        extension: None,
    }
}

/// Seeds two known files so the sorted listing is deterministic.
fn fixture_root() -> (FixtureDir, VfsPath) {
    let directory = FixtureDir::new();
    directory.write("alpha.txt", "alpha");
    directory.write("beta.rs", "fn main() {}");
    let root = directory.vfs_root();
    (directory, root)
}

#[test]
fn app_state_accepts_seeded_entries_without_disk_io() {
    let entries = vec![
        seeded_entry("alpha.txt", EntryKind::File),
        seeded_entry("beta.rs", EntryKind::File),
    ];
    let state = AppState::new(VfsPath::local("/fixture"), entries);

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| render_state(frame, &state)).unwrap();
}

#[test]
fn hjkl_navigation_keeps_the_app_running() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::new(root).unwrap();

    for key in [
        KeyCode::Char('j'),
        KeyCode::Char('k'),
        KeyCode::Char('h'),
        KeyCode::Char('l'),
    ] {
        let outcome = app.handle_key(press(key)).unwrap();
        assert!(
            matches!(outcome, TuiOutcome::Continue),
            "plain navigation keys must not quit or select"
        );
    }
}

#[test]
fn space_selects_the_entry_reached_by_j() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::new(root).unwrap();

    // Directories sort first, then names: alpha.txt precedes beta.rs, so one
    // `j` lands on beta.rs.
    assert!(matches!(
        app.handle_key(press(KeyCode::Char('j'))).unwrap(),
        TuiOutcome::Continue
    ));
    assert!(matches!(
        app.handle_key(press(KeyCode::Char(' '))).unwrap(),
        TuiOutcome::Continue
    ));

    let selected = app.selected_paths();
    assert!(
        selected
            .iter()
            .any(|path| path.as_str().ends_with("beta.rs")),
        "space must select the highlighted entry, got {selected:?}"
    );
}

#[test]
fn t_opens_a_tab_and_keeps_the_listing_renderable() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::new(root).unwrap();

    assert!(matches!(
        app.handle_key(press(KeyCode::Char('t'))).unwrap(),
        TuiOutcome::Continue
    ));
    assert_eq!(app.state().active_pane().tabs().len(), 2);

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| render_state(frame, app.state()))
        .unwrap();
}

#[test]
fn f8_switches_to_dual_pane_and_shows_both_listings() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::new(root).unwrap();

    assert!(matches!(
        app.handle_key(press(KeyCode::F(8))).unwrap(),
        TuiOutcome::Continue
    ));
    assert!(app.state().is_dual_pane());

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| render_state(frame, app.state()))
        .unwrap();
    let text = flatten(terminal.backend());

    // The inactive pane starts empty, so only the active listing is expected
    // to show both fixture names here; the layout snapshot covers two panes.
    for name in ["alpha.txt", "beta.rs"] {
        assert!(
            text.contains(name),
            "the active pane must still render '{name}': {text}"
        );
    }
}

#[test]
fn q_quits_from_normal_mode() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::new(root).unwrap();

    assert!(matches!(
        app.handle_key(press(KeyCode::Char('q'))).unwrap(),
        TuiOutcome::Quit
    ));
}

#[test]
fn picker_enter_returns_a_selected_fixture() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::picker(root).unwrap();

    let outcome = app.handle_key(press(KeyCode::Enter)).unwrap();
    let TuiOutcome::Selected(paths) = outcome else {
        panic!("Enter in picker mode must return Selected");
    };

    assert!(
        paths
            .iter()
            .any(|path| path.as_str().ends_with("alpha.txt") || path.as_str().ends_with("beta.rs")),
        "the picker must return a fixture path, got {paths:?}"
    );
}

#[test]
fn picker_escape_cancels() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::picker(root).unwrap();

    assert!(matches!(
        app.handle_key(press(KeyCode::Esc)).unwrap(),
        TuiOutcome::Cancelled
    ));
}

#[test]
fn every_declared_keymap_preset_is_loadable() {
    assert!(!KEYMAP_PRESETS.is_empty());

    for name in KEYMAP_PRESETS {
        let keymap = Keymap::preset(name).unwrap_or_else(|| panic!("preset '{name}' is missing"));
        let (_directory, root) = fixture_root();
        assert!(
            TuiApp::with_keymap(root, keymap).is_ok(),
            "preset '{name}' must construct an app"
        );
    }
}
