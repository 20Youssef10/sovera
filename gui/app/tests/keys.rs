// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! Scripted `GuiAction` coverage for the Slint face.
//!
//! No real terminal, window or event loop is needed: `GuiApp` owns the state
//! machine and `snapshot_state()` is its observable contract. The fixture root
//! is this crate's own directory, which always exists under Cargo and contains
//! `Cargo.toml` and `src/`, so the suite needs no temporary filesystem and no
//! machine-specific path literals.
//!
//! Assertions follow the agreed action semantics: `Open` describes the opened
//! path in the snapshot, `Select` sets the selected index, `TogglePro` is
//! reversible, `NewTab`/`CloseTab` change the tab count in opposite directions,
//! and `Help`/`Quit` leave a readable snapshot behind.

use sovera_gui::{GuiAction, GuiApp};

/// A deterministic root that exists on every CI runner running this crate.
fn fixture_root() -> &'static str {
    env!("CARGO_MANIFEST_DIR")
}

/// Builds an app rooted at the fixture directory.
fn app_with_fixture() -> GuiApp {
    let mut app = GuiApp::new().unwrap();
    app.set_root(fixture_root()).unwrap();
    app
}

#[test]
fn new_app_starts_light_and_non_pro() {
    let app = app_with_fixture();
    let snapshot = app.snapshot_state();

    assert!(
        snapshot.theme.to_ascii_lowercase().contains("light") || snapshot.theme.is_empty(),
        "default theme must be light, got '{}'",
        snapshot.theme
    );
    assert!(!snapshot.pro, "Pro mode must be off by default");
    assert!(!snapshot.rtl, "RTL must be off by default");
    assert!(!snapshot.root.is_empty(), "the fixture root must be stored");
}

#[test]
fn open_and_select_update_the_snapshot() {
    let mut app = app_with_fixture();

    app.handle_action(GuiAction::Open("Cargo.toml".to_owned()));
    let opened = app.snapshot_state();
    assert!(
        opened.root.contains("Cargo.toml") || opened.status.contains("Cargo.toml"),
        "Open must describe the opened path in root or status: root='{}', status='{}'",
        opened.root,
        opened.status
    );

    app.handle_action(GuiAction::Select(0));
    let selected = app.snapshot_state();
    assert_eq!(selected.selected, 0, "Select(0) must select the first row");
    assert!(!selected.theme.is_empty(), "the theme must survive actions");
}

#[test]
fn toggle_pro_is_reversible() {
    let mut app = app_with_fixture();
    let before = app.snapshot_state().pro;

    app.handle_action(GuiAction::TogglePro);
    let toggled = app.snapshot_state().pro;
    assert_ne!(toggled, before, "TogglePro must flip the pro flag");

    app.handle_action(GuiAction::TogglePro);
    assert_eq!(
        app.snapshot_state().pro,
        before,
        "a second TogglePro must restore the original mode"
    );
}

#[test]
fn new_tab_and_close_tab_move_the_tab_count_in_opposite_directions() {
    let mut app = app_with_fixture();
    let before = app.snapshot_state().tab_count;

    app.handle_action(GuiAction::NewTab);
    let after_new = app.snapshot_state().tab_count;
    assert_eq!(after_new, before + 1, "NewTab must add exactly one tab");

    app.handle_action(GuiAction::CloseTab);
    assert_eq!(
        app.snapshot_state().tab_count,
        before,
        "CloseTab must undo the NewTab count change"
    );
}

#[test]
fn help_and_quit_leave_a_readable_snapshot() {
    let mut app = app_with_fixture();

    app.handle_action(GuiAction::Help);
    let helped = app.snapshot_state();
    assert!(
        !helped.status.is_empty(),
        "Help must put a message in the status bar"
    );

    app.handle_action(GuiAction::Quit);
    let after_quit = app.snapshot_state();
    assert!(
        !after_quit.theme.is_empty(),
        "the snapshot must stay readable after Quit"
    );
    assert_eq!(
        after_quit.tab_count, helped.tab_count,
        "Quit must not change the tab strip"
    );
}

#[test]
fn a_full_action_journey_runs_without_a_terminal() {
    let mut app = app_with_fixture();

    let journey = [
        GuiAction::Open("src".to_owned()),
        GuiAction::Select(0),
        GuiAction::ToggleMark(0),
        GuiAction::Up,
        GuiAction::Back,
        GuiAction::Forward,
        GuiAction::Search("so".to_owned()),
        GuiAction::NextView,
        GuiAction::TogglePro,
        GuiAction::NewTab,
        GuiAction::Help,
        GuiAction::CloseTab,
        GuiAction::Quit,
    ];

    for action in journey {
        app.handle_action(action);
        let snapshot = app.snapshot_state();
        assert!(
            !snapshot.theme.is_empty(),
            "every action must keep a valid theme"
        );
        assert!(
            snapshot.tab_count <= 64,
            "tab count {} is implausible after a short journey",
            snapshot.tab_count
        );
    }
}
