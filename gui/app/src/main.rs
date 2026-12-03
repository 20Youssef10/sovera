// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! SOVERA desktop GUI entry point.
//!
//! At M0 this binary only reports its build configuration. The Slint 1.19
//! application (compiled `.slint` markup, models over the core change feed)
//! lands at M3 (docs/06-gui-spec.md, ADR-0009). No window or display is
//! required to run it.

fn main() {
    #[cfg(feature = "gui")]
    println!("sovera-gui: Slint feature enabled (UI lands at M3)");

    #[cfg(not(feature = "gui"))]
    println!("sovera-gui: scaffold (M3); build with --features gui for the Slint shell");
}
