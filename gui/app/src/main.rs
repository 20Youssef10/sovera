// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! SOVERA desktop GUI entry point.
//!
//! At M0 this binary only reports its build configuration. The Slint 1.19
//! application (compiled `.slint` markup, models over the core change feed)
//! lands at M3 (docs/06-gui-spec.md, ADR-0009). No window or display is
//! required to run it. The M0 renderer spike lives in `tests/list_spike.rs`
//! and probes `ListView` virtualisation under the headless testing backend.

fn main() {
    #[cfg(feature = "gui")]
    println!("sovera-gui: Slint enabled (UI at M3); ListView spike: tests/list_spike.rs");

    #[cfg(not(feature = "gui"))]
    println!("sovera-gui: scaffold (M3); use --features gui for the ListView spike");
}
