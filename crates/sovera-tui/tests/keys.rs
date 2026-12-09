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
use sovera_tui::{
    AppState, DialogKind, ExtAction, ExtStatus, KEYMAP_PRESETS, Keymap, TuiApp, TuiOutcome,
    render_state,
};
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

fn fake_extensions() -> Vec<ExtStatus> {
    vec![
        ExtStatus {
            id: "dev.example.alpha".to_owned(),
            name: "Alpha".to_owned(),
            version: "0.1.0".to_owned(),
            tier: sovera_ext::ExtensionTier::Script,
            enabled: true,
            needs_regrant: false,
            capabilities: vec![sovera_ext::Capability::FsRead(
                "sovera://local/**".to_owned(),
            )],
        },
        ExtStatus {
            id: "dev.example.beta".to_owned(),
            name: "Beta".to_owned(),
            version: "1.2.0".to_owned(),
            tier: sovera_ext::ExtensionTier::Wasm,
            enabled: false,
            needs_regrant: true,
            capabilities: Vec::new(),
        },
    ]
}

/// Types `:extensions` into the command bar and runs it.
fn open_extensions_via_command(app: &mut TuiApp) {
    app.handle_key(press(KeyCode::Char(':'))).unwrap();
    for character in "extensions".chars() {
        app.handle_key(press(KeyCode::Char(character))).unwrap();
    }
    app.handle_key(press(KeyCode::Enter)).unwrap();
}

#[test]
fn colon_extensions_opens_panel_and_space_toggles_selected_row() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::new(root).unwrap();
    app.set_extensions(fake_extensions());

    open_extensions_via_command(&mut app);
    assert_eq!(app.state().dialog(), Some(&DialogKind::Extensions));
    assert_eq!(
        app.state().selected_extension().map(|ext| ext.id.as_str()),
        Some("dev.example.alpha")
    );

    // `j` moves to the disabled Beta row; space enables it in the snapshot
    // and queues the matching action for the embedding face.
    app.handle_key(press(KeyCode::Char('j'))).unwrap();
    app.handle_key(press(KeyCode::Char(' '))).unwrap();

    let beta = &app.extensions()[1];
    assert!(
        beta.enabled,
        "space must flip the highlighted row: {beta:?}"
    );
    assert!(
        beta.needs_regrant,
        "toggling must not clear the regrant flag"
    );
    assert_eq!(
        app.drain_ext_actions(),
        vec![ExtAction::Enable("dev.example.beta".to_owned())]
    );
    assert!(app.state().status().contains("dev.example.beta"));

    // Toggling again disables it; the queue drains in key order.
    app.handle_key(press(KeyCode::Char(' '))).unwrap();
    assert!(!app.extensions()[1].enabled);
    assert_eq!(
        app.drain_ext_actions(),
        vec![ExtAction::Disable("dev.example.beta".to_owned())]
    );
}

#[test]
fn extensions_panel_x_removes_row_and_queues_remove_action() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::new(root).unwrap();
    app.set_extensions(fake_extensions());
    open_extensions_via_command(&mut app);

    app.handle_key(press(KeyCode::Char('x'))).unwrap();

    assert_eq!(app.extensions().len(), 1);
    assert_eq!(app.extensions()[0].id, "dev.example.beta");
    assert_eq!(app.state().extensions_selected, 0);
    assert_eq!(
        app.drain_ext_actions(),
        vec![ExtAction::Remove("dev.example.alpha".to_owned())]
    );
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
