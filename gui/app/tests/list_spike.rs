// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! M0 renderer spike: does a Slint `ListView` virtualise a 100k-row model?
//!
//! The probe is deliberately headless. CI has no display server on Linux,
//! macOS or Windows runners, so `i-slint-backend-testing` simulates a windowing
//! system without one: no pixels are rendered and text is measured with a fixed
//! font size. That makes the assertion portable - it is about how many model
//! rows the view instantiates, not about GPU frame time or raster quality.
//! Frame-time budgets (P-G4) remain a later, hardware-backed gate.
//!
//! `init_integration_test_with_system_time()` may only be called once per
//! process, so just the windowed test initialises the backend. The model-only
//! test never touches the Slint platform.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model as _, ModelRc};

const ROW_COUNT: usize = 100_000;

slint::slint! {
    #[edition = "1.19"]

    import { ListView } from "std-widgets.slint";

    export component SpikeWindow inherits Window {
        in property <[int]> rows;
        // The testing backend never runs a render pass, so the ListView needs
        // an explicit viewport height before its repeater is instantiated.
        width: 320px;
        height: 480px;

        ListView {
            width: 320px;
            height: 480px;

            for row in rows: Rectangle {
                height: 24px;
                Text { text: row; }
            }
        }
    }
}

/// A constant model that counts every `row_data` call made by the view.
struct CountingModel {
    len: usize,
    accesses: Arc<AtomicUsize>,
}

impl CountingModel {
    fn new(len: usize, accesses: Arc<AtomicUsize>) -> Self {
        Self { len, accesses }
    }
}

impl slint::Model for CountingModel {
    type Data = i32;

    fn row_count(&self) -> usize {
        self.len
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        if row >= self.len {
            return None;
        }
        self.accesses.fetch_add(1, Ordering::Relaxed);
        i32::try_from(row).ok()
    }

    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        // The model never changes, so the documented no-op tracker is enough.
        &()
    }
}

#[test]
fn list_view_instantiates_only_visible_rows() {
    let started = Instant::now();

    i_slint_backend_testing::init_integration_test_with_system_time();

    let accesses = Arc::new(AtomicUsize::new(0));
    let rows = ModelRc::new(CountingModel::new(ROW_COUNT, Arc::clone(&accesses)));

    let window = SpikeWindow::new().expect("SpikeWindow must construct");
    window.set_rows(rows);
    window
        .show()
        .expect("the testing backend must show the window");
    slint::platform::update_timers_and_animations();

    assert_eq!(window.get_rows().row_count(), ROW_COUNT);

    let row_data_calls = accesses.load(Ordering::Relaxed);
    assert!(
        row_data_calls > 0,
        "the view must query the model for visible rows"
    );
    assert!(
        row_data_calls < 1_000,
        "expected windowed instantiation, got {row_data_calls} row_data calls for {ROW_COUNT} rows",
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the 100k-row spike took {:?}",
        started.elapsed(),
    );
}

#[test]
fn model_reports_full_length() {
    // No backend init: this test only exercises the counting model itself.
    let model = CountingModel::new(ROW_COUNT, Arc::new(AtomicUsize::new(0)));

    assert_eq!(model.row_count(), 100_000);
    assert_eq!(model.row_data(0), Some(0));
    assert_eq!(model.row_data(ROW_COUNT - 1), Some(99_999));
    assert_eq!(model.row_data(ROW_COUNT), None);
}
