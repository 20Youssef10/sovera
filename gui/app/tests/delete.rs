// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! Explorer slice 2 follow-up: delete-from-listing recycle policy.
//!
//! Headless like `tests/trash.rs`: no Slint rendering and no filesystem
//! access. The state machine owns the policy resolution (backend caps
//! plus the seeded behaviour toggles, planned through core's
//! `plan_remove_with_policy`), the permanent-deletion confirmation
//! arming, and the resolved-command queue; the desktop face wiring
//! executes the queued commands on the shared ops engine and feeds
//! the outcomes back through `apply_remove_result`, which is exactly
//! the seam these tests drive.

use sovera_core::BehaviourConfig;
use sovera_gui::{GuiAction, GuiApp, RemoveCommand, RemoveConfirm};
use sovera_vfs::{RemoveMode, TrashCaps};

const TARGET: &str = "/home/test/alpha.txt";

fn behaviour(trash_by_default: bool, confirm_permanent_delete: bool) -> BehaviourConfig {
    BehaviourConfig {
        trash_by_default,
        confirm_permanent_delete,
        ..BehaviourConfig::default()
    }
}

/// An app in the directory view (Home cleared by `set_root`) with the
/// given behaviour toggles seeded, as the desktop face seeds them
/// from the on-disk config.
fn app_in_folder(behaviour: BehaviourConfig) -> GuiApp {
    let mut app = GuiApp::new().unwrap();
    app.set_behaviour(behaviour);
    app.set_root("/home/test").unwrap();
    app
}

#[test]
fn supported_bin_fast_path_queues_trash_without_asking() {
    let mut app = app_in_folder(behaviour(true, true));

    app.request_remove(vec![String::from(TARGET)], TrashCaps::full());

    assert_eq!(
        app.take_remove_commands(),
        vec![RemoveCommand::Remove {
            paths: vec![String::from(TARGET)],
            mode: RemoveMode::Trash,
        }],
        "a listable bin resolves straight to a queued trash removal"
    );
    assert!(
        app.remove_confirm().is_none(),
        "the trash fast path must not arm the permanent dialog"
    );
    assert!(
        app.snapshot_state()
            .status
            .contains("Moving alpha.txt to Recycle Bin"),
        "the status names the recycle destination: {}",
        app.snapshot_state().status
    );
}

#[test]
fn unsupported_bin_unconfirmed_arms_dialog_and_queues_nothing() {
    let mut app = app_in_folder(behaviour(true, true));

    app.request_remove(vec![String::from(TARGET)], TrashCaps::unsupported());

    assert!(
        app.take_remove_commands().is_empty(),
        "the policy refusal must execute nothing"
    );
    assert_eq!(
        app.remove_confirm(),
        Some(&RemoveConfirm::Permanent {
            paths: vec![String::from(TARGET)],
            name: String::from("alpha.txt"),
            caps: TrashCaps::unsupported(),
        }),
        "the refusal arms the permanent-deletion confirmation instead"
    );
    assert_eq!(
        app.snapshot_state().status,
        "Permanently delete alpha.txt?",
        "the armed dialog is framed as a permanent deletion"
    );
}

#[test]
fn confirming_the_dialog_replans_and_queues_permanent() {
    let mut app = app_in_folder(behaviour(true, true));
    app.request_remove(vec![String::from(TARGET)], TrashCaps::unsupported());
    assert!(app.remove_confirm().is_some());

    app.handle_action(GuiAction::ConfirmTrash);

    assert!(app.remove_confirm().is_none(), "confirmation is consumed");
    assert_eq!(
        app.take_remove_commands(),
        vec![RemoveCommand::Remove {
            paths: vec![String::from(TARGET)],
            mode: RemoveMode::Permanent,
        }],
        "confirming re-plans with permanent_confirmed and queues permanent"
    );
    assert!(
        app.snapshot_state().status.contains("Permanently deleting"),
        "the status must label the deletion permanent: {}",
        app.snapshot_state().status
    );
}

#[test]
fn cancelling_the_dialog_queues_nothing() {
    let mut app = app_in_folder(behaviour(true, true));
    app.request_remove(vec![String::from(TARGET)], TrashCaps::unsupported());
    assert!(app.remove_confirm().is_some());

    app.handle_action(GuiAction::CancelTrash);

    assert!(app.remove_confirm().is_none());
    assert!(app.take_remove_commands().is_empty());
}

#[test]
fn trash_by_default_opt_out_degrades_without_asking() {
    let mut app = app_in_folder(behaviour(false, true));

    app.request_remove(vec![String::from(TARGET)], TrashCaps::unsupported());

    assert!(
        app.remove_confirm().is_none(),
        "opting out of the trash needs no degraded-deletion dialog"
    );
    assert_eq!(
        app.take_remove_commands(),
        vec![RemoveCommand::Remove {
            paths: vec![String::from(TARGET)],
            mode: RemoveMode::Permanent,
        }],
        "trash_by_default=false preserves the permanent outcome"
    );
}

#[test]
fn confirm_preference_off_is_folded_into_the_policy_confirmation() {
    let mut app = app_in_folder(behaviour(true, false));

    app.request_remove(vec![String::from(TARGET)], TrashCaps::unsupported());

    assert!(
        app.remove_confirm().is_none(),
        "confirm_permanent_delete=false has already answered yes"
    );
    assert_eq!(
        app.take_remove_commands(),
        vec![RemoveCommand::Remove {
            paths: vec![String::from(TARGET)],
            mode: RemoveMode::Permanent,
        }],
        "the folded preference resolves to a queued permanent removal"
    );
}

#[test]
fn delete_request_off_the_directory_view_queues_nothing() {
    // Fresh app: the Home landing is showing, so no file is selected.
    let mut app = GuiApp::new().unwrap();
    assert!(app.home_open());

    app.request_remove(vec![String::from(TARGET)], TrashCaps::full());

    assert!(app.take_remove_commands().is_empty());
    assert!(app.remove_confirm().is_none());
    assert_eq!(app.snapshot_state().status, "No file selected to delete");

    // An empty batch in a folder is the same honest refusal.
    let mut app = app_in_folder(behaviour(true, true));
    app.request_remove(Vec::new(), TrashCaps::full());
    assert!(app.take_remove_commands().is_empty());
    assert_eq!(app.snapshot_state().status, "No file selected to delete");
}

#[test]
fn trash_result_with_recorded_inverse_names_the_restore() {
    let mut app = app_in_folder(behaviour(true, true));
    app.request_remove(vec![String::from(TARGET)], TrashCaps::full());
    let commands = app.take_remove_commands();

    app.apply_remove_result(&commands[0], Ok(true));

    let status = app.snapshot_state().status;
    assert!(
        status.contains("Moved alpha.txt to Recycle Bin") && status.contains("Ctrl+Z"),
        "a recorded RestoreTrash inverse must name its affordance: {status}"
    );

    app.apply_remove_result(&commands[0], Ok(false));
    assert_eq!(
        app.snapshot_state().status,
        "Moved alpha.txt to Recycle Bin",
        "without an inverse the status must not promise a restore"
    );
}

#[test]
fn permanent_result_says_permanently_deleted_and_failure_names_the_entry() {
    let mut app = app_in_folder(behaviour(false, true));
    app.request_remove(vec![String::from(TARGET)], TrashCaps::unsupported());
    let commands = app.take_remove_commands();

    app.apply_remove_result(&commands[0], Ok(false));
    assert_eq!(
        app.snapshot_state().status,
        "Permanently deleted alpha.txt",
        "permanent success must be labelled permanent"
    );

    app.apply_remove_result(&commands[0], Err(String::from("permission denied")));
    let status = app.snapshot_state().status;
    assert!(
        status.contains("Cannot delete alpha.txt") && status.contains("permission denied"),
        "failure surfaces entry name plus backend error: {status}"
    );
}
