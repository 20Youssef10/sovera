// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! SOVERA desktop GUI entry point.
//!
//! The Slint shell is now the default implementation (ADR-0015). `main` only
//! starts the native event loop; all state transitions live in the library so
//! headless tests can drive them without a window.

fn main() {
    if let Err(error) = sovera_gui::run_gui() {
        eprintln!("sovera-gui: {error}");
        std::process::exit(1);
    }
}
