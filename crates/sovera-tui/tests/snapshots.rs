// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Snapshot coverage for the ratatui face.
//!
//! Every case renders [`AppState`] through [`render_state`] into a
//! [`TestBackend`], flattens the buffer to one line per row (trailing spaces
//! trimmed) and asserts an inline insta snapshot. Semantic assertions
//! accompany each snapshot so that harmless whitespace churn cannot hide a
//! regression in the visible file names, the root path or the status message.
//!
//! The inline snapshots are deliberate seeds written before the M2 renderer
//! landed. Once the implementation is stable, refresh them with
//! `cargo insta accept` (or review the `.pending-snap` files). Keep the
//! semantic assertions intact when doing so.

mod support;

use ratatui::{backend::TestBackend, Terminal};
use sovera_tui::{render_state, AppState, DialogKind, ExtStatus, Mode};
use sovera_vfs::{Entry, EntryKind, VfsPath};

use support::flatten;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 24;
const FIXTURE_ROOT: &str = "/fixture";

/// A stable, disk-free root for the state-level snapshots.
fn fixture_root() -> VfsPath {
    VfsPath::local(FIXTURE_ROOT)
}

/// Builds an [`Entry`] directly, so snapshot cases need no filesystem.
fn entry(name: &str, kind: EntryKind) -> Entry {
    let size = if kind == EntryKind::File { 12 } else { 0 };
    Entry {
        name: name.to_owned(),
        kind,
        size,
        modified: Some(1_700_000_000),
        read_only: false,
        hidden: name.starts_with('.'),
        extension: name.rsplit_once('.').map(|(_, ext)| ext.to_owned()),
    }
}

fn fixture_entries() -> Vec<Entry> {
    vec![
        entry("alpha.txt", EntryKind::File),
        entry("beta.rs", EntryKind::File),
        entry("README.md", EntryKind::File),
        entry("nested", EntryKind::Dir),
        entry(".hidden", EntryKind::File),
    ]
}

/// Draws a state at the canonical 80x24 matrix and returns the flattened text.
fn render_state_text(state: &AppState) -> String {
    let backend = TestBackend::new(WIDTH, HEIGHT);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| render_state(frame, state)).unwrap();
    flatten(terminal.backend())
}

/// The status message must survive in the footer whatever the chrome looks like.
fn assert_status_visible(rendered: &str, state: &AppState) {
    assert!(
        !state.status().is_empty() && rendered.contains(state.status()),
        "the status message '{}' must be visible: {rendered}",
        state.status()
    );
}

#[test]
fn empty_directory_snapshot_shows_chrome_without_entries() {
    let state = AppState::new(fixture_root(), Vec::new());
    let rendered = render_state_text(&state);

    insta::assert_snapshot!(rendered.as_str(), @r###"
 SOVERA   /fixture   Normal   keymap:vi
┌ ● │ /fixture ────────────────────────────────────────────────────────────────┐
│ 1 fixture                                                                    │
│ (empty)                                                                      │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
└──────────────────────────────────────────────────────────────────────────────┘
 > Ready
"###);

    assert_eq!(
        rendered.lines().count(),
        usize::from(HEIGHT),
        "the snapshot must cover the whole rendered matrix"
    );
    assert_status_visible(&rendered, &state);
    assert!(
        !rendered.contains("alpha.txt"),
        "an empty directory must not show fixture names: {rendered}"
    );
}

#[test]
fn directory_with_files_snapshot_shows_names_and_status() {
    let state = AppState::new(fixture_root(), fixture_entries());
    let rendered = render_state_text(&state);

    insta::assert_snapshot!(rendered.as_str(), @r###"
 SOVERA   /fixture   Normal   keymap:vi
┌ ● │ /fixture ────────────────────────────────────────────────────────────────┐
│ 1 fixture                                                                    │
│>   alpha.txt                                                                 │
│    beta.rs                                                                   │
│    README.md                                                                 │
│  / nested                                                                    │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
└──────────────────────────────────────────────────────────────────────────────┘
 > Ready
"###);

    for name in ["alpha.txt", "beta.rs", "README.md", "nested"] {
        assert!(
            rendered.contains(name),
            "fixture name '{name}' must be visible: {rendered}"
        );
    }
    assert_status_visible(&rendered, &state);
}

#[test]
fn dual_pane_snapshot_shows_both_listings() {
    let mut state = AppState::new(fixture_root(), fixture_entries());
    state.dual_pane = true;
    // Pane 1 starts empty; seed it directly so both sides show the same
    // deterministic fixture without any temporary paths in the snapshot.
    state.panes[1].entries = fixture_entries();
    state.panes[1].all_entries = state.panes[1].entries.clone();
    let rendered = render_state_text(&state);

    insta::assert_snapshot!(rendered.as_str(), @r###"
 SOVERA   /fixture   Normal   keymap:vi
┌ ● │ /fixture ────────────────────────┐┌ ○ │ /fixture ────────────────────────┐
│ 1 fixture                            ││ 1 fixture                            │
│>   alpha.txt                         ││>   alpha.txt                         │
│    beta.rs                           ││    beta.rs                           │
│    README.md                         ││    README.md                         │
│  / nested                            ││  / nested                            │
│                                      ││    .hidden                           │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
│                                      ││                                      │
└──────────────────────────────────────┘└──────────────────────────────────────┘
 > Ready
"###);

    for name in ["alpha.txt", "beta.rs"] {
        assert!(
            rendered.contains(name),
            "fixture name '{name}' must be visible in dual-pane mode: {rendered}"
        );
    }
    assert!(
        rendered.matches("alpha.txt").count() >= 2,
        "both panes must render the listing: {rendered}"
    );
    assert_status_visible(&rendered, &state);
}

#[test]
fn extensions_panel_snapshot_shows_markers_and_hint() {
    let mut state = AppState::new(fixture_root(), Vec::new());
    state.set_extensions(vec![
        ExtStatus {
            id: "dev.example.alpha-tagger".to_owned(),
            name: "Alpha Tagger".to_owned(),
            version: "0.1.0".to_owned(),
            tier: sovera_ext::ExtensionTier::Script,
            enabled: true,
            needs_regrant: false,
            capabilities: vec![sovera_ext::Capability::FsWrite(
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
    ]);
    state.dialog = Some(DialogKind::Extensions);
    state.mode = Mode::Dialog;
    let rendered = render_state_text(&state);

    insta::assert_snapshot!(rendered.as_str(), @r###"



    ┌ Extensions ──────────────────────────────────────────────────────────┐
    │>[x] Alpha Tagger 0.1.0 script                                        │
    │ [ ] Beta 1.2.0 wasm  [regrant]                                       │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │                                                                      │
    │ arrows/jk: move · space: enable/disable · x: remove · Esc: close     │
    └──────────────────────────────────────────────────────────────────────┘



"###);

    assert_eq!(
        rendered.lines().count(),
        usize::from(HEIGHT),
        "the snapshot must cover the whole rendered matrix"
    );
    for needle in ["Extensions", "[x] Alpha Tagger", "[ ] Beta", "[regrant]"] {
        assert!(
            rendered.contains(needle),
            "the panel must show '{needle}': {rendered}"
        );
    }
}

#[test]
fn cursor_past_one_screenful_stays_visible() {
    // Thirty entries in a 24-row terminal: the stateless list must window
    // around the cursor, or the selected last row is never drawn and the
    // user navigates blind.
    let entries: Vec<_> = (0..30)
        .map(|index| entry(&format!("entry{index:02}.txt"), EntryKind::File))
        .collect();
    let mut state = AppState::new(fixture_root(), entries);
    state.panes[0].selected = 29;
    let rendered = render_state_text(&state);

    assert!(
        rendered.contains("entry29.txt"),
        "the selected last row must be drawn: {rendered}"
    );
    assert!(
        !rendered.contains("entry00.txt"),
        "the first page must scroll away once the cursor passes it: {rendered}"
    );
}
