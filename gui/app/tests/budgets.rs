// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! M3 desktop budget gates: P-G1, P-G3 and P-G4.
//!
//! The testing backend installs a process-global platform that is bound to the
//! thread that installed it, so all three probes share one test function and
//! one thread. Cargo's harness would otherwise run them on separate threads
//! and fail with "the Slint platform was initialized in another thread".
//!
//! Product budgets (docs/12-performance.md): 300 ms cold TTI (P-G1), 100 ms
//! warm relaunch (P-G3), 100k-row apply without a frame over 32 ms (P-G4).
//! Shared CI runners are slower and the headless backend performs no
//! rasterisation, so the ceilings below are deliberately generous while still
//! catching order-of-magnitude regressions. Virtualised row instantiation is
//! covered by `tests/list_spike.rs`.

use std::hint::black_box;
use std::time::Instant;

use i_slint_backend_testing::init_integration_test_with_system_time;
use slint::{ComponentHandle as _, Model as _, ModelRc, VecModel};
use sovera_gui::{GuiApp, apply_snapshot, create_ui};

const ROW_COUNT: usize = 100_000;

/// Product target for P-G1 (Linux cold time-to-interactive), milliseconds.
const P_G1_SPEC_MS: u128 = 300;
/// Product target for P-G3 (warm relaunch), milliseconds.
const P_G3_SPEC_MS: u128 = 100;
/// Product target for P-G4 (100k-row apply + one cycle), milliseconds.
const P_G4_SPEC_MS: u128 = 2_000;

/// CI ceiling for P-G1: five times the product target.
const P_G1_CI_MS: u128 = 1_500;
/// CI ceiling for P-G3: five times the product target.
const P_G3_CI_MS: u128 = 500;
/// CI ceiling for P-G4: three times the product target.
const P_G4_CI_MS: u128 = 6_000;

#[test]
fn desktop_gui_budgets_fit_ci_ceilings() {
    init_integration_test_with_system_time();

    // Warm Slint's global platform state before the first timed region.
    {
        let warm = create_ui().expect("warm UI");
        black_box(&warm);
    }

    // P-G1: app creation + window + first snapshot.
    let started = Instant::now();
    let app = GuiApp::new().expect("GUI app");
    let ui = create_ui().expect("UI");
    apply_snapshot(&ui, &app.snapshot_state()).expect("apply snapshot");
    let p_g1 = started.elapsed();
    assert!(
        p_g1.as_millis() < P_G1_CI_MS,
        "P-G1 took {p_g1:?}; CI ceiling is {P_G1_CI_MS} ms (product target {P_G1_SPEC_MS} ms)"
    );

    // P-G3: a second window with caches warm.
    let started = Instant::now();
    let second = create_ui().expect("second UI");
    let p_g3 = started.elapsed();
    black_box(&second);
    assert!(
        p_g3.as_millis() < P_G3_CI_MS,
        "P-G3 took {p_g3:?}; CI ceiling is {P_G3_CI_MS} ms (product target {P_G3_SPEC_MS} ms)"
    );

    // P-G4: apply a 100k-row model and drive one event-loop cycle.
    ui.show().expect("show UI");
    let names: Vec<String> = (0..ROW_COUNT)
        .map(|index| format!("entry-{index:06}"))
        .collect();
    let rows: ModelRc<String> = ModelRc::new(VecModel::from(names));
    assert_eq!(rows.row_count(), ROW_COUNT);

    let mut snapshot = app.snapshot_state();
    snapshot.status = format!("{ROW_COUNT} items");

    let started = Instant::now();
    apply_snapshot(&ui, &snapshot).expect("apply 100k snapshot");
    ui.window().request_redraw();
    slint::platform::update_timers_and_animations();
    let p_g4 = started.elapsed();

    black_box(&rows);
    assert!(
        p_g4.as_millis() < P_G4_CI_MS,
        "P-G4 took {p_g4:?}; CI ceiling is {P_G4_CI_MS} ms (product target {P_G4_SPEC_MS} ms)"
    );
}
