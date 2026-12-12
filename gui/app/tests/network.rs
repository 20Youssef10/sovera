// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! Explorer network slice: saved network locations on the desktop face.
//!
//! Headless like `tests/roots.rs` and `tests/trash.rs`: no Slint
//! rendering and no filesystem access through the state machine. The
//! store effects drive a real file-backed `Store` in a per-test temp
//! directory, applying queued commands exactly as the desktop face
//! wiring does (`take_network_commands` → store → `apply_network_result`
//! with the fresh list), so persistence across restarts is the real
//! store round-trip, not a fake.

use std::path::PathBuf;

use sovera_core::Store;
use sovera_core::roots::{
    NetworkLocation, RootAvailability, RootEntry, RootId, merge_network_locations,
};
use sovera_gui::{GuiAction, GuiApp, NetworkCommand, NetworkRemoveConfirm, root_id_key};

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

fn saved(uri: &str, label: &str) -> NetworkLocation {
    NetworkLocation {
        uri: String::from(uri),
        label: String::from(label),
    }
}

/// The discovered-catalogue fixture in core's emission order (Trash
/// before the Network singleton), before any locations are merged.
fn fixture_roots() -> Vec<RootEntry> {
    vec![
        entry(
            RootId::Home,
            "Home",
            Some("/home/test"),
            RootAvailability::Ready,
        ),
        entry(RootId::Trash, "Recycle Bin", None, RootAvailability::Ready),
        entry(RootId::Network, "Network", None, RootAvailability::Ready),
    ]
}

/// An app seeded exactly as the desktop face seeds it: the fixture
/// catalogue with `locations` merged in via core's merge.
fn seeded_app(locations: &[NetworkLocation]) -> GuiApp {
    let mut app = GuiApp::new().unwrap();
    app.set_roots(merge_network_locations(fixture_roots(), locations));
    app
}

/// A real file-backed store in a per-test temp directory (unique by
/// test name and process, so parallel tests never share a database).
fn temp_store(name: &str) -> (Store, PathBuf) {
    let dir =
        std::env::temp_dir().join(format!("sovera-gui-network-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp store dir");
    let store = Store::open(&dir.join("state.db")).expect("open temp store");
    (store, dir)
}

/// Applies the state's queued commands to the store and feeds the
/// outcomes back, mirroring the desktop drain in `lib.rs`.
fn drain(app: &mut GuiApp, store: &Store) {
    for command in app.take_network_commands() {
        let result = match &command {
            NetworkCommand::Add { uri, label } => store.add_network_location(uri, label),
            NetworkCommand::Remove { uri } => store.remove_network_location(uri).map(|_| ()),
        }
        .map_err(|error| error.to_string());
        let locations = if result.is_ok() {
            store.list_network_locations().expect("list locations")
        } else {
            Vec::new()
        };
        app.apply_network_result(&command, result, locations);
    }
}

fn location_id(uri: &str) -> RootId {
    RootId::NetworkLocation {
        uri: String::from(uri),
    }
}

#[test]
fn seeded_locations_keep_network_locations_trash_order_in_the_home_model() {
    let smb = saved("smb://server/share", "Studio NAS");
    let file = saved("file:///srv/share", "Share");
    let mut app = seeded_app(&[smb.clone(), file.clone()]);

    // Core's merge order survives into the GUI Home enumeration: the
    // Network singleton lands first, then the saved locations in
    // stored order, then Trash.
    assert_eq!(
        app.home_root_ids(),
        vec![
            RootId::Home,
            RootId::Network,
            location_id("smb://server/share"),
            location_id("file:///srv/share"),
            RootId::Trash,
        ]
    );
    assert_eq!(
        root_id_key(&location_id("smb://server/share")),
        "network:smb://server/share",
        "location keys keep the core network:<uri> encoding"
    );

    // A re-merge with an empty store list drops the locations and
    // leaves Network immediately before Trash.
    app.set_network_locations(Vec::new());
    assert_eq!(
        app.home_root_ids(),
        vec![RootId::Home, RootId::Network, RootId::Trash]
    );
}

#[test]
fn unsupported_protocol_location_explains_itself_without_navigating() {
    let mut app = seeded_app(&[saved("smb://server/share", "Studio NAS")]);

    app.open_root_by_key(&root_id_key(&location_id("smb://server/share")));

    let snapshot = app.snapshot_state();
    assert_eq!(
        snapshot.status, "Studio NAS: unsupported protocol",
        "core's denied reason is quoted verbatim: {}",
        snapshot.status
    );
    assert_eq!(
        snapshot.root, "/",
        "an unsupported location must not navigate"
    );
    assert!(app.home_open(), "the user stays where they were");

    // The typed action resolves identically.
    app.handle_action(GuiAction::OpenRoot(location_id("smb://server/share")));
    assert_eq!(
        app.snapshot_state().status,
        "Studio NAS: unsupported protocol"
    );
}

#[test]
fn file_location_opens_its_local_path() {
    let mut app = seeded_app(&[saved("file:///srv/share", "Share")]);

    app.handle_action(GuiAction::OpenRoot(location_id("file:///srv/share")));

    assert_eq!(
        app.snapshot_state().root,
        "/srv/share",
        "the file:// prefix is stripped by core and the path opens"
    );
    assert!(!app.home_open(), "opening a location leaves the landing");

    app.handle_action(GuiAction::Back);
    assert!(app.home_open(), "Back returns to the Home landing");
}

#[test]
fn network_singleton_remains_the_landing_entry() {
    let mut app = seeded_app(&[saved("smb://server/share", "Studio NAS")]);

    app.handle_action(GuiAction::OpenRoot(RootId::Network));

    let snapshot = app.snapshot_state();
    assert_eq!(snapshot.status, "Network is not available yet");
    assert_eq!(snapshot.root, "/", "the singleton never navigates");
    assert!(app.home_open());
}

#[test]
fn add_flow_validates_trims_and_persists_through_the_store() {
    let (store, dir) = temp_store("add-flow");
    let mut app = seeded_app(&[]);

    app.handle_action(GuiAction::OpenNetworkAdd);
    assert!(app.network_add_open(), "the add action opens the dialog");

    // Garbage is refused in the status line and never reaches the
    // store; the dialog stays open for correction.
    app.handle_action(GuiAction::SaveNetworkLocation {
        uri: String::from("server/share"),
        label: String::new(),
    });
    assert!(
        app.snapshot_state().status.contains("must contain"),
        "the refusal must say why: {}",
        app.snapshot_state().status
    );
    assert!(
        app.network_add_open(),
        "a refused save keeps the dialog open"
    );
    assert!(
        app.take_network_commands().is_empty(),
        "an invalid URI queues nothing"
    );
    assert!(store.list_network_locations().unwrap().is_empty());

    // A valid save trims both fields and closes the dialog.
    app.handle_action(GuiAction::SaveNetworkLocation {
        uri: String::from("  smb://server/share  "),
        label: String::from("  "),
    });
    assert!(!app.network_add_open(), "a queued save closes the dialog");

    drain(&mut app, &store);

    assert_eq!(
        store.list_network_locations().unwrap(),
        vec![saved("smb://server/share", "share")],
        "an empty label field takes the suggested name from the URI"
    );
    assert_eq!(app.snapshot_state().status, "Saved network location: share");
    assert_eq!(
        app.home_root_ids(),
        vec![
            RootId::Home,
            RootId::Network,
            location_id("smb://server/share"),
            RootId::Trash,
        ],
        "the saved location appears live after the Network singleton"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_uris_queue_nothing_and_keep_the_dialog_open() {
    let mut app = seeded_app(&[]);
    app.handle_action(GuiAction::OpenNetworkAdd);

    for uri in ["", "   ", "server/share", "://share", "smb://", "1smb://x"] {
        app.handle_action(GuiAction::SaveNetworkLocation {
            uri: String::from(uri),
            label: String::from("x"),
        });
        assert!(
            app.snapshot_state()
                .status
                .starts_with("Cannot add network location"),
            "uri {uri:?} must be refused with a status error: {}",
            app.snapshot_state().status
        );
        assert!(app.network_add_open(), "uri {uri:?} keeps the dialog open");
        assert!(
            app.take_network_commands().is_empty(),
            "uri {uri:?} queues nothing"
        );
    }
}

#[test]
fn explicit_label_is_kept_and_a_bare_host_uri_uses_the_host_as_label() {
    let mut app = seeded_app(&[]);

    app.handle_action(GuiAction::SaveNetworkLocation {
        uri: String::from("smb://server/share"),
        label: String::from("Studio NAS"),
    });
    app.handle_action(GuiAction::SaveNetworkLocation {
        uri: String::from("nfs://nas"),
        label: String::new(),
    });
    app.handle_action(GuiAction::CancelNetworkAdd);

    assert_eq!(
        app.take_network_commands(),
        vec![
            NetworkCommand::Add {
                uri: String::from("smb://server/share"),
                label: String::from("Studio NAS"),
            },
            NetworkCommand::Add {
                uri: String::from("nfs://nas"),
                label: String::from("nas"),
            },
        ],
        "an explicit label wins; an empty one falls back to the host segment"
    );
    assert_eq!(
        app.snapshot_state().status,
        "Add network location cancelled"
    );
}

#[test]
fn remove_is_two_step_and_confirming_removes_from_store_and_catalogue() {
    let (store, dir) = temp_store("remove-flow");
    store
        .add_network_location("smb://server/share", "Studio NAS")
        .expect("seed one location");
    let mut app = seeded_app(&store.list_network_locations().unwrap());

    app.handle_action(GuiAction::RequestRemoveNetworkLocation(String::from(
        "smb://server/share",
    )));
    assert_eq!(
        app.network_remove_confirm(),
        Some(&NetworkRemoveConfirm {
            uri: String::from("smb://server/share"),
            label: String::from("Studio NAS"),
        }),
        "the first action only arms the confirmation"
    );
    assert!(app.take_network_commands().is_empty());
    assert_eq!(store.list_network_locations().unwrap().len(), 1);

    // Cancelling keeps the location saved everywhere.
    app.handle_action(GuiAction::CancelRemoveNetworkLocation);
    assert!(app.network_remove_confirm().is_none());
    assert_eq!(store.list_network_locations().unwrap().len(), 1);
    assert!(
        app.home_root_ids()
            .contains(&location_id("smb://server/share"))
    );

    // Re-arming and confirming removes it from the store and, after
    // the drain merges the fresh list, from the catalogue too.
    app.handle_action(GuiAction::RequestRemoveNetworkLocation(String::from(
        "smb://server/share",
    )));
    app.handle_action(GuiAction::ConfirmRemoveNetworkLocation);
    assert!(
        app.network_remove_confirm().is_none(),
        "confirming consumes it"
    );

    drain(&mut app, &store);

    assert!(store.list_network_locations().unwrap().is_empty());
    assert_eq!(
        app.home_root_ids(),
        vec![RootId::Home, RootId::Network, RootId::Trash]
    );
    assert_eq!(
        app.snapshot_state().status,
        "Removed network location: Studio NAS"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_unknown_location_explains_itself_and_queues_nothing() {
    let mut app = seeded_app(&[]);

    app.handle_action(GuiAction::RequestRemoveNetworkLocation(String::from(
        "smb://missing/share",
    )));

    assert!(app.network_remove_confirm().is_none());
    assert!(app.take_network_commands().is_empty());
    assert!(
        app.snapshot_state().status.contains("smb://missing/share")
            && app.snapshot_state().status.contains("not found"),
        "an unknown removal must explain itself: {}",
        app.snapshot_state().status
    );
}

#[test]
fn saved_locations_survive_a_restart_through_the_store() {
    let (store, dir) = temp_store("restart");
    let mut app = seeded_app(&[]);

    app.handle_action(GuiAction::SaveNetworkLocation {
        uri: String::from("file:///srv/share"),
        label: String::from("Share"),
    });
    drain(&mut app, &store);
    drop(store);

    // A restarted shell reopens the same store file, lists the
    // locations and merges them into a freshly discovered catalogue —
    // the exact seeding the desktop face performs before frame one.
    let reopened = Store::open(&dir.join("state.db")).expect("reopen store");
    let locations = reopened.list_network_locations().unwrap();
    assert_eq!(locations, vec![saved("file:///srv/share", "Share")]);

    let mut restarted = GuiApp::new().unwrap();
    restarted.set_roots(merge_network_locations(fixture_roots(), &locations));
    assert_eq!(
        restarted.home_root_ids(),
        vec![
            RootId::Home,
            RootId::Network,
            location_id("file:///srv/share"),
            RootId::Trash,
        ]
    );

    drop(reopened);
    let _ = std::fs::remove_dir_all(&dir);
}
