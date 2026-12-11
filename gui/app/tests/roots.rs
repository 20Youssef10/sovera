// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! Explorer slice 1: storage-root navigation through the public API.
//!
//! The sidebar/Home defect this slice fixes sent bare labels such as
//! "Desktop" through the ordinary open channel, where they were joined
//! onto the current root. These tests drive the replacement contract —
//! a seeded catalogue plus typed `OpenRoot` actions and the string keys
//! the Slint models carry — entirely through `GuiApp`, with no Slint
//! rendering and no filesystem access (fixture paths are inert strings
//! the state machine never lists).

use sovera_core::roots::{RootAvailability, RootEntry, RootId};
use sovera_gui::{GuiAction, GuiApp, root_id_key};

fn entry(id: RootId, label: &str, path: Option<&str>, availability: RootAvailability) -> RootEntry {
    RootEntry {
        id,
        label: String::from(label),
        path: path.map(|path| path.to_owned()),
        availability,
        capacity_bytes: None,
        free_bytes: None,
        bookmarked: false,
    }
}

#[test]
fn ready_root_opens_its_resolved_path_not_a_joined_label() {
    let mut app = GuiApp::new().unwrap();
    assert!(app.home_open(), "launch lands on Home");
    app.set_roots(vec![entry(
        RootId::Desktop,
        "Desktop",
        Some("/home/test/Desktop"),
        RootAvailability::Ready,
    )]);

    app.handle_action(GuiAction::OpenRoot(RootId::Desktop));

    assert_eq!(app.snapshot_state().root, "/home/test/Desktop");
    assert!(!app.home_open());
}

#[test]
fn needs_grant_and_missing_roots_explain_instead_of_opening() {
    let mut app = GuiApp::new().unwrap();
    app.set_roots(vec![
        entry(
            RootId::Downloads,
            "Downloads",
            Some("/home/test/Downloads"),
            RootAvailability::NeedsGrant,
        ),
        entry(
            RootId::Pictures,
            "Pictures",
            Some("/home/test/Pictures"),
            RootAvailability::Missing,
        ),
    ]);

    app.handle_action(GuiAction::OpenRoot(RootId::Downloads));
    let denied = app.snapshot_state();
    assert_eq!(denied.root, "/", "grant-needed must not navigate");
    assert!(denied.status.contains("needs access granted"), "{denied:?}");

    app.handle_action(GuiAction::OpenRoot(RootId::Pictures));
    let missing = app.snapshot_state();
    assert_eq!(missing.root, "/");
    assert!(missing.status.contains("not found"), "{missing:?}");
    assert!(
        app.home_open(),
        "both explanations leave the landing showing"
    );
}

#[test]
fn volume_root_id_survives_the_key_round_trip() {
    let volume = RootId::Volume {
        mount_point: String::from("/mnt/data"),
    };
    let mut app = GuiApp::new().unwrap();
    app.set_roots(vec![entry(
        volume.clone(),
        "Data",
        Some("/mnt/data"),
        RootAvailability::Ready,
    )]);

    // Every built-in key is stable, and the volume key carries its
    // mount point so distinct volumes never collapse onto one row.
    for (id, key) in [
        (RootId::Home, "home"),
        (RootId::Desktop, "desktop"),
        (RootId::Documents, "documents"),
        (RootId::Downloads, "downloads"),
        (RootId::Pictures, "pictures"),
        (RootId::Music, "music"),
        (RootId::Videos, "videos"),
        (RootId::Trash, "trash"),
        (RootId::Network, "network"),
    ] {
        assert_eq!(root_id_key(&id), key);
    }
    assert_eq!(root_id_key(&volume), "volume:/mnt/data");

    app.open_root_by_key(&root_id_key(&volume));
    assert_eq!(app.snapshot_state().root, "/mnt/data");

    app.handle_action(GuiAction::Back);
    assert!(app.home_open(), "Back returns to the Home landing");
    app.handle_action(GuiAction::OpenRoot(volume));
    assert_eq!(app.snapshot_state().root, "/mnt/data");
}

#[test]
fn home_keyboard_order_matches_the_section_order() {
    let mut volume_entry = entry(
        RootId::Volume {
            mount_point: String::from("/mnt/data"),
        },
        "Data",
        Some("/mnt/data"),
        RootAvailability::Ready,
    );
    volume_entry.bookmarked = true;
    let mut app = GuiApp::new().unwrap();
    app.set_roots(vec![
        entry(
            RootId::Desktop,
            "Desktop",
            Some("/home/test/Desktop"),
            RootAvailability::Ready,
        ),
        entry(
            RootId::Home,
            "Home",
            Some("/home/test"),
            RootAvailability::Ready,
        ),
        volume_entry,
        entry(RootId::Network, "Network", None, RootAvailability::Ready),
        entry(RootId::Trash, "Recycle Bin", None, RootAvailability::Ready),
    ]);

    // Quick Access (bookmarked volume) first, then Partitions (the same
    // volume again as a partition row), then primary folders in fixed
    // order, then Network and Trash — the order the Home view renders.
    let ids = app.home_root_ids();
    let volume = RootId::Volume {
        mount_point: String::from("/mnt/data"),
    };
    assert_eq!(
        ids,
        vec![
            volume.clone(),
            volume,
            RootId::Home,
            RootId::Desktop,
            RootId::Network,
            RootId::Trash,
        ]
    );
}
