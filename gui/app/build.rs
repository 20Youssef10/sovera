// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Compiles the declarative shell. `slint::include_modules!()` in `src/lib.rs`
//! consumes the generated code; no runtime asset loading is involved.

fn main() {
    println!("cargo:rerun-if-changed=ui/app.slint");

    match slint_build::compile("ui/app.slint") {
        Ok(()) => {}
        Err(error) => {
            eprintln!("sovera-gui: failed to compile ui/app.slint: {error}");
            std::process::exit(1);
        }
    }
}
