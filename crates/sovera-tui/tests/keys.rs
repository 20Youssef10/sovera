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

#[test]
fn picker_mutation_verbs_open_no_invisible_dialog_or_input() {
    let (directory, root) = fixture_root();
    let mut app = TuiApp::picker(root).unwrap();

    // `x` would open the permanent-delete confirmation, `r` the rename
    // dialog and `a` the create input in normal mode; the picker renders
    // none of those, so every one must be refused.
    for key in [
        KeyCode::Char('x'),
        KeyCode::Char('r'),
        KeyCode::Char('a'),
        KeyCode::Char('?'),
        KeyCode::Char(':'),
        KeyCode::Char('p'),
    ] {
        let outcome = app.handle_key(press(key)).unwrap();
        assert!(
            matches!(outcome, TuiOutcome::Continue),
            "mutation keys must not leave the picker loop: {key:?}"
        );
        assert_eq!(
            app.state().dialog(),
            None,
            "no dialog may open in picker mode ({key:?})"
        );
        assert_eq!(
            app.state().mode(),
            sovera_tui::Mode::Normal,
            "no input/command mode may open in picker mode ({key:?})"
        );
    }
    assert!(
        directory.path().join("alpha.txt").exists() && directory.path().join("beta.rs").exists(),
        "gated picker keys must not delete or rename fixture files"
    );

    // The selection contract is intact: Enter still selects.
    let outcome = app.handle_key(press(KeyCode::Enter)).unwrap();
    assert!(
        matches!(outcome, TuiOutcome::Selected(_)),
        "Enter in picker mode must still return Selected"
    );
}

#[test]
fn picker_marks_are_rendered_and_returned_together() {
    let (_directory, root) = fixture_root();
    let mut app = TuiApp::picker(root).unwrap();

    app.handle_key(press(KeyCode::Char(' '))).unwrap();
    app.handle_key(press(KeyCode::Char('j'))).unwrap();
    app.handle_key(press(KeyCode::Char(' '))).unwrap();

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| render_state(frame, app.state()))
        .unwrap();
    let text = flatten(terminal.backend());
    assert!(
        text.contains('*'),
        "marked picker rows must render a mark glyph: {text}"
    );

    let TuiOutcome::Selected(paths) = app.handle_key(press(KeyCode::Enter)).unwrap() else {
        panic!("Enter in picker mode must return Selected");
    };
    assert_eq!(paths.len(), 2, "both marks must be returned, got {paths:?}");
}

#[test]
fn marks_follow_entry_identity_across_hidden_toggle() {
    let directory = FixtureDir::new();
    directory.write("alpha.txt", "alpha");
    directory.write("beta.rs", "fn main() {}");
    directory.write(".hidden", "secret");
    let mut app = TuiApp::new(directory.vfs_root()).unwrap();

    // Mark beta.rs (second visible entry with dotfiles hidden).
    app.handle_key(press(KeyCode::Char('j'))).unwrap();
    app.handle_key(press(KeyCode::Char(' '))).unwrap();
    let marked_before = app.selected_paths();
    assert!(
        marked_before
            .iter()
            .any(|path| path.as_str().ends_with("beta.rs")),
        "expected beta.rs marked, got {marked_before:?}"
    );

    // Showing dotfiles inserts .hidden at the top and shifts every index;
    // the mark must still denote beta.rs, not whichever file lands on
    // beta's old row.
    app.handle_key(press(KeyCode::Char('.'))).unwrap();
    let marked_after = app.selected_paths();
    assert_eq!(
        marked_after, marked_before,
        "marks must follow entry identity across the hidden toggle"
    );
}

#[test]
fn marks_follow_identity_across_sort_and_filter() {
    let mut pane = sovera_tui::PaneState::new(
        VfsPath::local("/fixture"),
        vec![
            seeded_entry("alpha.txt", EntryKind::File),
            seeded_entry("beta.rs", EntryKind::File),
            seeded_entry("gamma.md", EntryKind::File),
        ],
    );
    pane.selected = 1; // beta.rs
    pane.toggle_mark();
    assert_eq!(pane.marked_paths().len(), 1);

    // Re-sort the unfiltered listing in reverse and re-derive the view:
    // beta.rs moves row, the mark must move with it.
    pane.all_entries.reverse();
    pane.apply_view();
    let paths = pane.marked_paths();
    assert!(
        paths.iter().any(|path| path.as_str().ends_with("beta.rs")),
        "mark must follow beta.rs after re-sorting, got {paths:?}"
    );

    // Filtering the marked entry out makes it unresolvable (never a
    // substitute) until the filter clears, when the mark reappears.
    pane.filter = "alpha".to_owned();
    pane.apply_view();
    assert!(
        pane.marked_paths().is_empty(),
        "a filtered-out mark must not resolve to a visible neighbour"
    );
    pane.filter.clear();
    pane.apply_view();
    assert!(
        pane.marked_paths()
            .iter()
            .any(|path| path.as_str().ends_with("beta.rs")),
        "clearing the filter must restore the mark"
    );
}

#[test]
fn navigation_is_not_recorded_when_the_listing_fails() {
    let directory = FixtureDir::new();
    directory.write("alpha.txt", "alpha");
    let root = directory.vfs_root();
    let mut app = TuiApp::new(root.clone()).unwrap();
    let root_before = app.state().active_pane().root.clone();

    // Remove the directory, then refresh via the command bar: the pane
    // must keep showing its previous listing with the failure explained,
    // not wipe to an empty view.
    std::fs::remove_dir_all(directory.path()).unwrap();
    app.handle_key(press(KeyCode::Char(':'))).unwrap();
    for character in "refresh".chars() {
        app.handle_key(press(KeyCode::Char(character))).unwrap();
    }
    app.handle_key(press(KeyCode::Enter)).unwrap();

    assert_eq!(
        app.state().active_pane().root,
        root_before,
        "a failed refresh must not replace the pane root"
    );
    assert!(
        !app.state().active_pane().entries().is_empty(),
        "a failed refresh must not wipe the previous listing to empty"
    );
    assert!(
        app.state().status().contains("Cannot read"),
        "the failure must be explained in the status, got '{}'",
        app.state().status()
    );
}

#[test]
fn entering_a_directory_records_frecency() {
    let directory = FixtureDir::new();
    std::fs::create_dir(directory.path().join("sub")).unwrap();
    let mut app = TuiApp::new(directory.vfs_root()).unwrap();

    // Directories sort first, so Enter on the highlighted row enters sub/.
    let outcome = app.handle_key(press(KeyCode::Enter)).unwrap();
    assert!(matches!(outcome, TuiOutcome::Continue));
    assert!(
        app.state()
            .frecency
            .keys()
            .any(|path| path.ends_with("sub")),
        "frecency must record the visit, got {:?}",
        app.state().frecency
    );
}

#[test]
fn background_transfer_completes_through_the_dialog() {
    let source = FixtureDir::new();
    source.write("payload.txt", "payload");
    let destination = FixtureDir::new();
    let mut app = TuiApp::new(source.vfs_root()).unwrap();
    app.state_mut().dual_pane = true;
    app.state_mut().panes[1].root = destination.vfs_root();

    app.handle_key(press(KeyCode::Char('T'))).unwrap();
    assert_eq!(app.state().dialog(), Some(&DialogKind::Transfer));
    app.handle_key(press(KeyCode::Enter)).unwrap();
    assert!(
        app.state().transfer.running,
        "Enter must start the transfer without blocking on it"
    );

    // Keys stay reachable while the worker runs (the event loop polls in
    // exactly this way); settle background updates until completion lands.
    for _ in 0..500 {
        if app.state().transfer.finished {
            break;
        }
        app.poll_background();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        app.state().transfer.finished,
        "the background transfer must finish through dialog keys"
    );
    assert!(
        destination.path().join("payload.txt").exists(),
        "the transferred file must land in the other pane's directory"
    );
}

// Linux only: the fixture creates a file with invalid-UTF-8 name
// bytes, which APFS (macOS) rejects outright (and Windows has no
// Unix OsStringExt names at all). The omission behaviour itself is
// platform-independent and stays covered here on Linux.
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_entries_are_omitted_not_mangled() {
    use std::os::unix::ffi::OsStringExt;

    let directory = FixtureDir::new();
    directory.write("good.txt", "good");
    let bad = std::ffi::OsString::from_vec(b"bad\xff.txt".to_vec());
    std::fs::write(directory.path().join(bad), "bad").unwrap();

    let app = TuiApp::new(directory.vfs_root()).unwrap();
    let names: Vec<&str> = app
        .state()
        .active_pane()
        .entries()
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert!(names.contains(&"good.txt"), "got {names:?}");
    assert!(
        names.iter().all(|name| !name.contains('\u{fffd}')),
        "lossy-mangled names must never become entry identities: {names:?}"
    );
}

#[test]
fn mounted_app_lists_navigates_and_returns_through_the_table() {
    let directory = FixtureDir::new();
    directory.write("top.txt", "top");
    std::fs::create_dir(directory.path().join("sub")).unwrap();
    std::fs::write(directory.path().join("sub/inner.txt"), "inner").unwrap();
    let root = directory.vfs_root();

    // Mounts injected: listings (initial, enter, parent) resolve through
    // the table instead of the local-only default session.
    let mounts = sovera_tui::MountTable::with_local_backend();
    let mut app = TuiApp::with_mounts(root.clone(), mounts).unwrap();
    assert!(
        app.mounts().is_some(),
        "the injected table must be retained"
    );
    let names: Vec<String> = app
        .state()
        .active_pane()
        .entries()
        .iter()
        .map(|entry| entry.name.clone())
        .collect();
    assert!(
        names.iter().any(|name| name == "top.txt") && names.iter().any(|name| name == "sub"),
        "initial mounted listing must show both entries, got {names:?}"
    );

    // Directories sort first: Enter descends into sub/ through the table.
    app.handle_key(press(KeyCode::Enter)).unwrap();
    assert!(
        app.state().active_pane().root.as_str().ends_with("sub"),
        "Enter must descend into sub/, root is {}",
        app.state().active_pane().root
    );
    assert!(
        app.state()
            .active_pane()
            .entries()
            .iter()
            .any(|entry| entry.name == "inner.txt"),
        "the mounted subdirectory listing must show inner.txt"
    );

    // Parent returns to the fixture root (scheme preserved by the join).
    app.handle_key(press(KeyCode::Char('h'))).unwrap();
    assert_eq!(
        app.state().active_pane().root.as_str(),
        root.as_str(),
        "parent of a mounted subdirectory must be the mounted root"
    );
}

#[test]
fn picker_with_mounts_lists_through_the_table() {
    let (directory, root) = fixture_root();
    let mounts = sovera_tui::MountTable::with_local_backend();
    let mut app = TuiApp::picker_with_mounts(root, mounts).unwrap();
    assert!(app.state().is_picker());
    assert!(
        !app.state().active_pane().entries().is_empty(),
        "the mounted picker must list the fixture entries"
    );
    assert!(matches!(
        app.handle_key(press(KeyCode::Esc)).unwrap(),
        TuiOutcome::Cancelled
    ));
    drop(directory);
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
