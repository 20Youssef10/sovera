// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Companion host for the W-tier (WebAssembly) extension runtime.
//!
//! At M0 this is a scaffold only: it reports that the host is not implemented
//! and exits with the stable extension-error code. The wasmtime component
//! runtime, the JSONL-over-stdio protocol and the fuel/epoch limits land at M5
//! (docs/09-extensions.md, ADR-0012).

/// Exit code for extension errors, including an unavailable companion host
/// (docs/07-terminal-spec.md, section 1).
const EXIT_EXTENSION_ERROR: i32 = 7;

fn main() {
    eprintln!("sovera-extwasm: companion host scaffold (M5); not implemented");
    std::process::exit(EXIT_EXTENSION_ERROR);
}
