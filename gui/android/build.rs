// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Compiles the ONE shared Slint tree used by both desktop and mobile.
//!
//! Deliberately no `mobile.slint` exists: `gui/app/ui/app.slint` exports both
//! `AppWindow` (desktop) and `MobileWindow` (ADR-0016 mobile variant), and both
//! host crates compile that same file with `slint_build::compile`. This keeps a
//! single authored accessibility tree and a single set of theme tokens.

fn main() {
    println!("cargo:rerun-if-changed=../app/ui/app.slint");

    if let Err(error) = slint_build::compile("../app/ui/app.slint") {
        eprintln!("sovera-gui-android: failed to compile ../app/ui/app.slint: {error}");
        std::process::exit(1);
    }
}
