// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! Explorer slice 2: Recycle Bin view state coverage.
//!
//! Headless like `tests/roots.rs` and `tests/extensions.rs`: no Slint
//! rendering and no filesystem access. The state machine owns the trash
//! mirror, the capability gates and the confirmation flow; the desktop
//! face wiring runs the queued commands on worker threads and feeds the
//! outcomes back through `set_trash_listing` / `apply_trash_result`,
//! which is exactly the seam these tests drive.

use sovera_core::roots::{RootAvailability, RootEntry, RootId};
use sovera_gui::{GuiAction, GuiApp, TrashCommand, TrashConfirm, TrashEntryView};
use sovera_vfs::{TrashCaps, TrashEntry, TrashId, VfsPath};

fn view_entry(id: &str, name: &str) -> TrashEntryView {
    TrashEntryView {
        id: String::from(id),
        name: String::from(name),
        original_path: Some(format!("/home/test/{name}")),
        deleted_at: Some(1_700_000_000),
        size: Some(2048),
        backend_scheme: String::from("local"),
    }
}

/// Opens the bin and seeds it with `entries` under `caps`, as a completed
/// worker listing would.
fn app_with_trash(entries: Vec<TrashEntryView>, caps: TrashCaps) -> GuiApp {
    let mut app = GuiApp::new().unwrap();
    app.handle_action(GuiAction::OpenTrash);
    app.set_trash_listing(entries, caps);
    app
}

fn two_entries() -> Vec<TrashEntryView> {
    vec![
        view_entry("local:/trash/a.trashinfo", "alpha.txt"),
        view_entry("local:/trash/b.trashinfo", "beta.txt"),
    ]
}

#[test]
fn open_trash_from_home_marks_loading_and_back_returns_home() {
    let mut app = GuiApp::new().unwrap();
    assert!(app.home_open(), "launch lands on Home");

    app.handle_action(GuiAction::OpenTrash);

    assert!(app.trash_open(), "OpenTrash shows the bin view");
    assert!(!app.home_open());
    assert!(app.trash_loading(), "the mirror is stale until listed");
    assert!(app.trash_stale(), "the face must list on a worker");

    app.handle_action(GuiAction::Back);
    assert!(app.home_open(), "Back returns to the Home landing");
    assert!(!app.trash_open());
}

#[test]
fn open_trash_from_a_folder_back_returns_to_that_folder() {
    let mut app = GuiApp::new().unwrap();
    app.set_root("/home/test").unwrap();

    app.handle_action(GuiAction::OpenTrash);
    assert!(app.trash_open());

    app.handle_action(GuiAction::Back);
    assert!(!app.trash_open());
    assert!(!app.home_open(), "Back must not land on Home here");
    assert_eq!(app.snapshot_state().root, "/home/test");
}

#[test]
fn open_root_trash_opens_the_bin_view_not_a_directory() {
    let mut app = GuiApp::new().unwrap();
    app.set_roots(vec![RootEntry {
        id: RootId::Trash,
        label: String::from("Recycle Bin"),
        path: None,
        availability: RootAvailability::Ready,
        capacity_bytes: None,
        free_bytes: None,
        bookmarked: false,
    }]);

    app.handle_action(GuiAction::OpenRoot(RootId::Trash));

    assert!(app.trash_open(), "the catalogue trash root opens the bin");
    assert_eq!(
        app.snapshot_state().root,
        "/",
        "the bin is a view, never a navigated root"
    );
}

#[test]
fn unsupported_listing_reports_the_platform_state_not_empty() {
    let mut app = GuiApp::new().unwrap();
    app.handle_action(GuiAction::OpenTrash);

    app.set_trash_listing(Vec::new(), TrashCaps::unsupported());

    let snapshot = app.snapshot_state();
    assert!(!app.trash_supported(), "caps.list=false means unsupported");
    assert!(!app.trash_loading());
    assert_eq!(
        snapshot.status, "Recycle Bin is not available on this platform",
        "unsupported must be honest, not the empty sentence"
    );
    assert!(app.trash_error().is_none(), "unsupported is not an error");
}

#[test]
fn empty_listing_says_empty_and_a_listing_becoming_full_clears_it() {
    let mut app = GuiApp::new().unwrap();
    app.handle_action(GuiAction::OpenTrash);

    app.set_trash_listing(Vec::new(), TrashCaps::full());
    assert_eq!(app.snapshot_state().status, "Recycle Bin is empty");
    assert!(app.trash_supported());

    app.set_trash_listing(two_entries(), TrashCaps::full());
    assert_eq!(app.trash_entries().len(), 2);
    assert_eq!(
        app.snapshot_state().status,
        "Recycle Bin: 2 items",
        "a populated listing must not keep the empty sentence"
    );
}

#[test]
fn listing_error_surfaces_in_status_and_keeps_the_rows() {
    let mut app = app_with_trash(two_entries(), TrashCaps::full());

    app.set_trash_listing_error("permission denied");

    let snapshot = app.snapshot_state();
    assert!(
        snapshot.status.contains("Cannot list Recycle Bin")
            && snapshot.status.contains("permission denied"),
        "the failure must surface with its detail: {}",
        snapshot.status
    );
    assert_eq!(
        app.trash_entries().len(),
        2,
        "a failed refresh must never render as an empty bin"
    );
    assert_eq!(app.trash_error(), Some("permission denied"));
    assert!(!app.trash_loading());
}

#[test]
fn backend_entry_converts_to_the_view_mirror() {
    let entry = TrashEntry {
        id: TrashId::new("local:/home/test/.local/share/Trash/info/old.txt.trashinfo"),
        name: String::from("old.txt"),
        original_path: Some(VfsPath::local("/home/test/old.txt")),
        deleted_at: Some(1_699_000_000),
        size: Some(42),
        backend_scheme: "local",
    };

    let view = TrashEntryView::from(&entry);

    assert_eq!(view.id, entry.id.as_str());
    assert_eq!(view.name, "old.txt");
    assert_eq!(
        view.original_path.as_deref(),
        Some("/home/test/old.txt"),
        "the original path is display data, never an identity"
    );
    assert_eq!(view.deleted_at, Some(1_699_000_000));
    assert_eq!(view.size, Some(42));
    assert_eq!(view.backend_scheme, "local");

    let bare = TrashEntry {
        deleted_at: None,
        size: None,
        original_path: None,
        ..entry
    };
    let bare_view = TrashEntryView::from(&bare);
    assert_eq!(bare_view.deleted_at, None, "unknown stays unknown");
    assert_eq!(bare_view.size, None, "unknown is never zero");
    assert_eq!(bare_view.original_path, None);
}

#[test]
fn restore_queues_a_command_and_the_refresh_removes_the_row() {
    let entries = two_entries();
    let mut app = app_with_trash(entries.clone(), TrashCaps::full());

    app.handle_action(GuiAction::RestoreTrash(0));

    let commands = app.take_trash_commands();
    assert_eq!(
        commands,
        vec![TrashCommand::Restore(entries[0].id.clone())],
        "restore queues exactly one backend command"
    );
    assert_eq!(
        app.trash_entries().len(),
        2,
        "the mirror is untouched until the worker result lands"
    );

    app.apply_trash_result(
        &commands[0],
        Ok(()),
        entries[1..].to_vec(),
        TrashCaps::full(),
    );

    assert_eq!(app.trash_entries(), &entries[1..]);
    assert!(
        app.snapshot_state().status.contains("Restored alpha.txt"),
        "success names the restored entry: {}",
        app.snapshot_state().status
    );
}

#[test]
fn restore_failure_names_the_entry_and_keeps_the_row() {
    let entries = two_entries();
    let mut app = app_with_trash(entries.clone(), TrashCaps::full());
    app.handle_action(GuiAction::RestoreTrash(1));
    let commands = app.take_trash_commands();

    app.apply_trash_result(
        &commands[0],
        Err(String::from("permission denied")),
        entries.clone(),
        TrashCaps::full(),
    );

    assert_eq!(
        app.trash_entries(),
        entries.as_slice(),
        "a failed restore keeps the refreshed rows consistent"
    );
    let status = app.snapshot_state().status;
    assert!(
        status.contains("Cannot restore beta.txt") && status.contains("permission denied"),
        "failure surfaces entry name plus backend error: {status}"
    );
}

#[test]
fn restore_is_gated_by_the_restore_cap() {
    let mut app = app_with_trash(two_entries(), TrashCaps::new(true, false, true, true));

    app.handle_action(GuiAction::RestoreTrash(0));

    assert!(app.take_trash_commands().is_empty());
    assert!(
        app.snapshot_state().status.contains("not available"),
        "an incapable backend must explain itself: {}",
        app.snapshot_state().status
    );
}

#[test]
fn selection_clamps_when_a_refresh_removes_the_last_row() {
    let entries = two_entries();
    let mut app = app_with_trash(entries.clone(), TrashCaps::full());
    app.handle_action(GuiAction::Select(1));
    app.handle_action(GuiAction::RestoreTrash(1));
    let commands = app.take_trash_commands();

    app.apply_trash_result(
        &commands[0],
        Ok(()),
        entries[..1].to_vec(),
        TrashCaps::full(),
    );

    assert_eq!(app.selected(), 0, "selection clamps to the surviving row");
}

#[test]
fn discard_arms_confirmation_then_confirm_queues_and_refreshes() {
    let entries = two_entries();
    let mut app = app_with_trash(entries.clone(), TrashCaps::full());

    app.handle_action(GuiAction::DiscardTrash(1));

    assert_eq!(
        app.trash_confirm(),
        Some(&TrashConfirm::Discard {
            id: entries[1].id.clone(),
            name: entries[1].name.clone(),
        }),
        "discard must ask before it queues anything"
    );
    assert!(
        app.take_trash_commands().is_empty(),
        "nothing reaches the backend before confirmation"
    );

    app.handle_action(GuiAction::ConfirmTrash);
    let commands = app.take_trash_commands();
    assert_eq!(commands, vec![TrashCommand::Discard(entries[1].id.clone())]);
    assert!(app.trash_confirm().is_none(), "confirmation is consumed");

    app.apply_trash_result(
        &commands[0],
        Ok(()),
        entries[..1].to_vec(),
        TrashCaps::full(),
    );
    assert_eq!(app.trash_entries().len(), 1);
    assert!(
        app.snapshot_state()
            .status
            .contains("Permanently deleted beta.txt"),
        "the status must say the deletion was permanent: {}",
        app.snapshot_state().status
    );
}

#[test]
fn discard_cancel_queues_nothing() {
    let mut app = app_with_trash(two_entries(), TrashCaps::full());
    app.handle_action(GuiAction::DiscardTrash(0));
    assert!(app.trash_confirm().is_some());

    app.handle_action(GuiAction::CancelTrash);

    assert!(app.trash_confirm().is_none());
    assert!(app.take_trash_commands().is_empty());
    assert_eq!(app.trash_entries().len(), 2, "cancel changes nothing");
}

#[test]
fn discard_is_gated_by_the_discard_cap() {
    let mut app = app_with_trash(two_entries(), TrashCaps::new(true, true, false, true));

    app.handle_action(GuiAction::DiscardTrash(0));

    assert!(app.trash_confirm().is_none());
    assert!(app.take_trash_commands().is_empty());
}

#[test]
fn empty_arms_confirmation_then_confirm_queues_and_refreshes() {
    let mut app = app_with_trash(two_entries(), TrashCaps::full());

    app.handle_action(GuiAction::EmptyTrash);
    assert_eq!(app.trash_confirm(), Some(&TrashConfirm::Empty));
    assert!(app.take_trash_commands().is_empty());

    app.handle_action(GuiAction::ConfirmTrash);
    let commands = app.take_trash_commands();
    assert_eq!(commands, vec![TrashCommand::Empty]);

    app.apply_trash_result(&commands[0], Ok(()), Vec::new(), TrashCaps::full());
    assert!(app.trash_entries().is_empty());
    assert_eq!(app.snapshot_state().status, "Recycle Bin emptied");
}

#[test]
fn empty_is_gated_by_the_empty_cap_and_by_nonemptiness() {
    // Backend cannot empty: no confirmation, honest status.
    let mut capped = app_with_trash(two_entries(), TrashCaps::new(true, true, true, false));
    capped.handle_action(GuiAction::EmptyTrash);
    assert!(capped.trash_confirm().is_none());
    assert!(capped.take_trash_commands().is_empty());
    assert!(
        capped.snapshot_state().status.contains("not available"),
        "{}",
        capped.snapshot_state().status
    );

    // Empty bin: nothing to purge, say so instead of confirming a no-op.
    let mut empty = app_with_trash(Vec::new(), TrashCaps::full());
    empty.handle_action(GuiAction::EmptyTrash);
    assert!(empty.trash_confirm().is_none());
    assert_eq!(empty.snapshot_state().status, "Recycle Bin is empty");
}
