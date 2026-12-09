// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! M5 extensions-panel state coverage (ADR-0017 D5).
//!
//! Headless like `tests/keys.rs`: no Slint backend, no `ElementHandle` and
//! no `ExtensionManager` are needed. `GuiApp` owns the value-free mirror;
//! the desktop face wiring seeds it via `set_extensions` and drains the
//! commands queued by `handle_action` via `take_ext_commands`, so both
//! sides of that seam are asserted here against the snapshot.

use sovera_gui::{ExtCommand, ExtView, GuiAction, GuiApp};

fn view(id: &str, enabled: bool) -> ExtView {
    ExtView {
        id: String::from(id),
        name: format!("Extension {id}"),
        version: String::from("1.0.0"),
        tier: String::from("wasm"),
        enabled,
        needs_regrant: false,
        capability_count: 2,
    }
}

fn app_with_extensions() -> GuiApp {
    let mut app = GuiApp::new().unwrap();
    app.set_extensions(vec![
        view("dev.example.alpha", true),
        view("dev.example.beta", false),
    ]);
    app
}

#[test]
fn mirror_starts_empty_and_round_trips_through_snapshot() {
    let mut app = GuiApp::new().unwrap();
    assert!(
        app.snapshot_state().extensions.is_empty(),
        "GuiApp::new() must start with an empty extensions mirror"
    );

    let seeded = vec![view("dev.example.alpha", true)];
    app.set_extensions(seeded.clone());
    assert_eq!(app.snapshot_state().extensions, seeded);
}

#[test]
fn disable_flips_the_mirror_and_queues_a_command() {
    let mut app = app_with_extensions();

    app.handle_action(GuiAction::DisableExtension(String::from(
        "dev.example.alpha",
    )));
    let snapshot = app.snapshot_state();
    let alpha = snapshot
        .extensions
        .iter()
        .find(|entry| entry.id == "dev.example.alpha")
        .expect("alpha must stay in the mirror after disable");
    assert!(!alpha.enabled, "disable must flip the mirror immediately");

    assert_eq!(
        app.take_ext_commands(),
        vec![ExtCommand::Disable(String::from("dev.example.alpha"))],
        "disable must queue exactly one manager command"
    );
    assert!(
        app.take_ext_commands().is_empty(),
        "the command queue must be drained by the first take"
    );
}

#[test]
fn enable_flips_the_mirror_and_queues_a_command() {
    let mut app = app_with_extensions();

    app.handle_action(GuiAction::EnableExtension(String::from("dev.example.beta")));
    let snapshot = app.snapshot_state();
    let beta = snapshot
        .extensions
        .iter()
        .find(|entry| entry.id == "dev.example.beta")
        .expect("beta must stay in the mirror after enable");
    assert!(beta.enabled, "enable must flip the mirror immediately");

    assert_eq!(
        app.take_ext_commands(),
        vec![ExtCommand::Enable(String::from("dev.example.beta"))]
    );
}

#[test]
fn remove_drops_the_entry_and_queues_a_command() {
    let mut app = app_with_extensions();

    app.handle_action(GuiAction::RemoveExtension(String::from(
        "dev.example.alpha",
    )));
    let snapshot = app.snapshot_state();
    assert_eq!(
        snapshot.extensions.len(),
        1,
        "remove must drop exactly one mirror entry"
    );
    assert_eq!(snapshot.extensions[0].id, "dev.example.beta");

    assert_eq!(
        app.take_ext_commands(),
        vec![ExtCommand::Remove(String::from("dev.example.alpha"))]
    );
}

#[test]
fn open_extensions_leaves_the_mirror_untouched() {
    let mut app = app_with_extensions();
    let before = app.snapshot_state().extensions;

    app.handle_action(GuiAction::OpenExtensions);

    let snapshot = app.snapshot_state();
    assert_eq!(snapshot.extensions, before);
    assert_eq!(snapshot.status, "Extensions");
    assert!(
        app.take_ext_commands().is_empty(),
        "opening the panel must not queue a manager command"
    );
}

#[test]
fn unknown_extension_ids_queue_nothing() {
    let mut app = app_with_extensions();
    let before = app.snapshot_state().extensions;

    for action in [
        GuiAction::EnableExtension(String::from("dev.example.missing")),
        GuiAction::DisableExtension(String::from("dev.example.missing")),
        GuiAction::RemoveExtension(String::from("dev.example.missing")),
    ] {
        app.handle_action(action);
        let snapshot = app.snapshot_state();
        assert_eq!(snapshot.extensions, before);
        assert!(
            snapshot.status.contains("Unknown extension"),
            "unknown ids must be reported in the status line, got '{}'",
            snapshot.status
        );
    }
    assert!(
        app.take_ext_commands().is_empty(),
        "unknown ids must not reach the manager"
    );
}
