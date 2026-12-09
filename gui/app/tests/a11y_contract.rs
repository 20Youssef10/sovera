// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! Pure contract tests for the desktop adapter between `GuiSnapshot`/`GuiApp`
//! and the canonical `sovera-a11y` tree.
//!
//! These tests deliberately avoid `ElementHandle` and the Slint testing backend:
//! installing a platform backend is process-global and thread-sensitive, while
//! a snapshot conversion and an AccessKit `TreeUpdate` are pure data. The Slint
//! authored-label contract is covered by `tests/a11y.rs`; this file covers the
//! state-to-tree mapping that the Android bridge also relies on.

use std::collections::HashSet;

use sovera_a11y::{
    A11yIntent, A11ySnapshot, DIALOG_ID, LIST_ID, ROOT_ID, STATUS_ID, TAB_ID_BASE,
    tree_for_snapshot,
};
use sovera_gui::{GuiAction, GuiApp, GuiSnapshot, a11y_intent_for_gui_action};
use sovera_vfs::{Entry, EntryKind};

fn file(name: &str) -> Entry {
    Entry {
        name: String::from(name),
        kind: EntryKind::File,
        size: 0,
        modified: None,
        read_only: false,
        hidden: false,
        extension: None,
    }
}

#[test]
fn gui_snapshot_to_a11y_snapshot_preserves_labels_and_state() {
    let gui = GuiSnapshot {
        theme: String::from("sovera.light"),
        pro: false,
        rtl: false,
        root: String::from("/home/shin"),
        tab_count: 3,
        selected: 2,
        status: String::from("Ready"),
        extensions: Vec::new(),
    };

    let a11y = A11ySnapshot::from(&gui);

    assert_eq!(a11y.root, gui.root, "window label must be carried across");
    assert_eq!(a11y.tab_count, gui.tab_count);
    assert_eq!(a11y.selected, gui.selected);
    assert_eq!(a11y.status, gui.status, "live region text must be exact");

    // Fields absent from the frozen GuiSnapshot shape take neutral defaults;
    // GuiApp::a11y_snapshot() is the richer entry point.
    assert_eq!(a11y.active_tab, 0);
    assert!(!a11y.dialog_open);
    assert!(a11y.dialog_label.is_empty());
    assert!(a11y.preview_label.is_empty());
    assert!(!a11y.status_assertive);
}

#[test]
fn gui_app_snapshot_adds_active_tab_and_visible_dialog_state() {
    let mut app = GuiApp::new().unwrap();
    app.handle_action(GuiAction::NewTab);
    app.handle_action(GuiAction::NewTab);

    let a11y = app.a11y_snapshot();
    assert_eq!(a11y.active_tab, 2, "the real active tab must be included");
    assert_eq!(a11y.tab_count, 3);
    assert_eq!(a11y.root, app.snapshot_state().root);
    assert!(!a11y.dialog_open, "no overlay is open at rest");

    // Help is a visible modal surface, so it becomes the canonical dialog.
    app.handle_action(GuiAction::Help);
    let with_help = app.a11y_snapshot();
    assert!(with_help.dialog_open);
    assert_eq!(with_help.dialog_label, "Help");

    // snapshot_state() keeps its value-free shape and values.
    let plain = app.snapshot_state();
    assert_eq!(plain.tab_count, 3);
    assert_eq!(plain.status, String::from("Help"));
    assert_eq!(plain.root, a11y.root);
}

#[test]
fn tree_update_from_a_gui_app_snapshot_has_stable_ids_and_no_duplicates() {
    let app = GuiApp::new().unwrap();
    let entries = vec![file("alpha.txt"), file("beta.rs")];

    let snapshot = app.a11y_snapshot();
    let tree = tree_for_snapshot(&snapshot, &entries);
    let update = tree.to_tree_update();

    let ids: HashSet<u64> = update.nodes.iter().map(|(id, _)| u64::from(*id)).collect();
    assert_eq!(
        ids.len(),
        update.nodes.len(),
        "duplicate NodeIds in the desktop tree update"
    );
    assert!(ids.contains(&ROOT_ID), "stable Window root id missing");
    assert!(ids.contains(&LIST_ID), "stable file-list id missing");
    assert!(ids.contains(&3), "first row must keep its stable id");
    assert!(ids.contains(&4), "second row must keep its stable id");
    assert!(ids.contains(&TAB_ID_BASE), "first tab id missing");
    assert!(ids.contains(&STATUS_ID), "polite status node missing");
    assert!(!ids.contains(&DIALOG_ID), "no overlay is open at rest");

    // Rebuilding from the same snapshot must not renumber anything.
    let rebuilt = tree_for_snapshot(&snapshot, &entries).to_tree_update();
    let rebuilt_ids: HashSet<u64> = rebuilt.nodes.iter().map(|(id, _)| u64::from(*id)).collect();
    assert_eq!(ids, rebuilt_ids);

    // Labels and state from the adapter survive into the AccessKit nodes.
    let node = |wanted: u64| {
        update
            .nodes
            .iter()
            .find(|(id, _)| u64::from(*id) == wanted)
            .map(|(_, node)| node)
            .unwrap_or_else(|| panic!("no node with id {wanted}"))
    };
    assert_eq!(node(ROOT_ID).label(), Some("/"));
    assert_eq!(node(LIST_ID).label(), Some("Files"));
    assert_eq!(node(3).label(), Some("alpha.txt"));
    assert_eq!(node(4).label(), Some("beta.rs"));
    assert_eq!(node(4).is_selected(), Some(false));
    assert_eq!(node(TAB_ID_BASE).label(), Some("Tab 1"));
    assert_eq!(node(TAB_ID_BASE).is_selected(), Some(true));
    assert_eq!(node(STATUS_ID).label(), Some("Ready"));

    assert_eq!(
        update.tree.as_ref().map(|info| u64::from(info.root)),
        Some(ROOT_ID)
    );
    assert_eq!(u64::from(update.focus), 3, "the selected row owns focus");
}

#[test]
fn a11y_intents_map_back_to_gui_actions() {
    let mut app = GuiApp::new().unwrap();
    app.handle_action(GuiAction::Help);
    let entries = vec![file("alpha.txt"), file("beta.rs")];
    let tree = tree_for_snapshot(&app.a11y_snapshot(), &entries);
    let update = tree.to_tree_update();

    // Harvest NodeIds from the update itself so the test needs no direct
    // accesskit dependency; the ids are already the canonical ones.
    let node_id = |wanted: u64| {
        update
            .nodes
            .iter()
            .find(|(id, _)| u64::from(*id) == wanted)
            .map(|(id, _)| *id)
            .unwrap_or_else(|| panic!("no node id {wanted}"))
    };

    assert!(matches!(
        a11y_intent_for_gui_action(A11yIntent::Activate(node_id(LIST_ID)), "alpha.txt"),
        Some(GuiAction::Open(path)) if path == "alpha.txt"
    ));
    assert!(matches!(
        a11y_intent_for_gui_action(A11yIntent::Select(node_id(4)), "beta.rs"),
        Some(GuiAction::Select(1))
    ));
    assert!(matches!(
        a11y_intent_for_gui_action(A11yIntent::Focus(node_id(3)), "alpha.txt"),
        Some(GuiAction::Select(0))
    ));
    assert!(matches!(
        a11y_intent_for_gui_action(A11yIntent::Dismiss(node_id(TAB_ID_BASE)), ""),
        Some(GuiAction::CloseTab)
    ));
    assert!(matches!(
        a11y_intent_for_gui_action(A11yIntent::Dismiss(node_id(DIALOG_ID)), ""),
        Some(GuiAction::Help)
    ));
    assert!(
        a11y_intent_for_gui_action(A11yIntent::Focus(node_id(STATUS_ID)), "Ready").is_none(),
        "a live region carries no GUI action"
    );
}
