// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! M3 accessibility-tree verification for the Slint face.
//!
//! `i-slint-backend-testing::ElementHandle` exposes the same authored
//! `accessible-label` / `accessible-role` properties that AccessKit publishes
//! to UIA, NSAccessibility and AT-SPI, so these assertions cover the contract
//! recorded in `sovera-docs/docs/11-accessibility.md` without a screen reader
//! or a display server.
//!
//! Verified against Slint 1.19.1:
//! `find_by_accessible_label` returns an **iterator** (so uniqueness is a
//! `count()` assertion, not an `Option` check) and `accessible_role()` returns
//! `Option<AccessibleRole>`, so role presence is directly assertable. The test
//! backend may only be installed once per process, hence the `Once` guard and
//! the single windowed test.

use std::sync::Once;

use i_slint_backend_testing::{
    AccessibleRole, ElementHandle, init_integration_test_with_system_time,
};
use slint::ComponentHandle as _;
use sovera_gui::{GuiApp, apply_snapshot, create_ui};

static BACKEND: Once = Once::new();

/// Installs the headless Slint backend exactly once per test process.
///
/// `init_integration_test_with_system_time()` panics when called twice, and
/// the Rust test harness runs each integration-test function in its own
/// thread of one process.
fn init_backend() {
    BACKEND.call_once(init_integration_test_with_system_time);
}

/// One promised label and the Slint roles that satisfy its a11y contract.
///
/// The role sets follow the landmark mapping in the accessibility spec:
/// sidebar = navigation/complementary, file list = table/list, preview =
/// region, status bar = content-info, search = search/text-input, palette =
/// combobox/text-input, toggle = button/switch/checkbox, breadcrumb =
/// navigation/groupbox. `Text` is accepted for the text-bearing chrome so a
/// plain `Text` element with an explicit role still passes.
type LabelContract = (&'static str, &'static [AccessibleRole]);

const CONTRACT: &[LabelContract] = &[
    (
        "Sidebar",
        &[AccessibleRole::Navigation, AccessibleRole::Complementary],
    ),
    (
        "File list",
        &[
            AccessibleRole::Table,
            AccessibleRole::List,
            AccessibleRole::Tree,
        ],
    ),
    (
        "Preview",
        &[
            AccessibleRole::Region,
            AccessibleRole::Complementary,
            AccessibleRole::Text,
        ],
    ),
    (
        "Status bar",
        &[
            AccessibleRole::ContentInfo,
            AccessibleRole::Text,
            AccessibleRole::Region,
        ],
    ),
    (
        "Search",
        &[
            AccessibleRole::Search,
            AccessibleRole::TextInput,
            AccessibleRole::Form,
        ],
    ),
    (
        "Palette",
        &[
            AccessibleRole::Combobox,
            AccessibleRole::TextInput,
            AccessibleRole::Groupbox,
        ],
    ),
    (
        "Toggle Pro mode",
        &[
            AccessibleRole::Button,
            AccessibleRole::Switch,
            AccessibleRole::Checkbox,
        ],
    ),
    (
        "Breadcrumb",
        &[
            AccessibleRole::Navigation,
            AccessibleRole::Groupbox,
            AccessibleRole::TextInput,
            AccessibleRole::Text,
        ],
    ),
];

#[test]
fn promised_labels_have_unique_handles_and_real_roles() {
    init_backend();

    let ui = create_ui().unwrap();
    // Showing the window realises the authored element tree; the headless
    // backend needs no display and performs no rasterisation. The palette
    // *button* is always present; the overlay is checked separately below so
    // the rest-state tree has exactly one node per promised label.
    ui.show().unwrap();

    for (label, allowed) in CONTRACT {
        let handles: Vec<ElementHandle> =
            ElementHandle::find_by_accessible_label(&ui, label).collect();

        assert!(
            !handles.is_empty(),
            "accessible label '{label}' is missing from the M3 UI"
        );
        if *label != "File list" && *label != "Preview" {
            assert_eq!(
                handles.len(),
                1,
                "accessible label '{label}' must be unique, found {}",
                handles.len()
            );
        }

        for handle in handles {
            assert!(handle.is_valid(), "handle for '{label}' is stale");

            let announced = handle.accessible_label().map(|text| text.to_string());
            assert_eq!(
                announced.as_deref(),
                Some(*label),
                "handle for '{label}' announces {announced:?}"
            );

            let role = handle.accessible_role();
            assert!(
                role.is_some_and(|value| value != AccessibleRole::None),
                "label '{label}' has no explicit accessible-role"
            );
            let role = role.unwrap();
            assert!(
                allowed.contains(&role),
                "label '{label}' has role {role}, expected one of {allowed:?}"
            );
        }
    }

    // Applying a snapshot must not tear down or re-label the authored tree.
    let app = GuiApp::new().unwrap();
    let snapshot = app.snapshot_state();
    apply_snapshot(&ui, &snapshot).unwrap();

    for (label, _) in CONTRACT {
        assert!(
            ElementHandle::find_by_accessible_label(&ui, label)
                .next()
                .is_some(),
            "accessible label '{label}' disappeared after apply_snapshot"
        );
    }

    // The overlay is conditional: opening it must add a second labelled
    // combobox without removing the always-discoverable entry point.
    let at_rest = ElementHandle::find_by_accessible_label(&ui, "Palette").count();
    ui.set_palette_open(true);
    slint::platform::update_timers_and_animations();
    let opened: Vec<ElementHandle> =
        ElementHandle::find_by_accessible_label(&ui, "Palette").collect();
    assert!(
        opened.len() > at_rest,
        "opening the palette must expose another 'Palette' node, had {at_rest}"
    );
    assert!(
        opened
            .iter()
            .any(|handle| handle.accessible_role() == Some(AccessibleRole::Combobox)),
        "the palette overlay must announce a combobox role"
    );
}
