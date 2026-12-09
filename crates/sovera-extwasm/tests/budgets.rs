// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! P-B3 published budget: `sovera-extwasm` companion binary size and
//! `--help` cold-start latency.
//!
//! Ceiling philosophy (ADR-0018 D4): the size is *published*
//! (`BUDGET name=P-B3 ...`). The spec target is < 15 MB for the *stripped
//! release* binary; this job's test binary is whatever profile CI asked
//! for, so the only gate is a 64 MiB sanity ceiling — and that applies in
//! release profile only. In debug profile the artefact carries full
//! debuginfo and its size is meaningless against a release budget, so it
//! is published labelled `unit=MiB_debug` and not gated (mirroring the
//! debug-binary treatment of P-B1 in the `budgets` CI job). The
//! authoritative P-B3 release measurement ships with
//! `packaging/release/budget_sizes.sh` on the release job.

use std::process::Command;
use std::time::{Duration, Instant};

const MIB: f64 = 1024.0 * 1024.0;
const RELEASE_SANITY_MIB: f64 = 64.0;

#[test]
fn p_b3_companion_binary_size_is_published() {
    let binary = env!("CARGO_BIN_EXE_sovera-extwasm");
    let bytes = std::fs::metadata(binary)
        .expect("companion binary metadata")
        .len();
    let mib = bytes as f64 / MIB;

    if cfg!(debug_assertions) {
        eprintln!("BUDGET name=P-B3 value={mib:.2} unit=MiB_debug");
        eprintln!(
            "budgets: debug-profile companion size is published as MiB_debug \
             and is non-gating; the release-profile sanity ceiling applies \
             under `--release`"
        );
    } else {
        eprintln!("BUDGET name=P-B3 value={mib:.2} unit=MiB");
        assert!(
            mib < RELEASE_SANITY_MIB,
            "release companion is {mib:.2} MiB; {RELEASE_SANITY_MIB} MiB sanity ceiling \
             exceeded (spec target: < 15 MB stripped, release job)"
        );
    }
    assert!(bytes > 0, "companion binary must be non-empty");
}

#[test]
fn p_b3_companion_help_cold_start_latency_is_published() {
    let binary = env!("CARGO_BIN_EXE_sovera-extwasm");
    let started = Instant::now();
    let output = Command::new(binary)
        .arg("--help")
        .output()
        .expect("spawn companion --help");
    let elapsed = started.elapsed();

    eprintln!(
        "BUDGET name=P-B3-help value={} unit=ms",
        elapsed.as_millis()
    );
    assert!(
        output.status.success(),
        "companion --help must exit 0, got {:?}",
        output.status.code()
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Usage: sovera-extwasm"),
        "--help output must carry the usage line, got: {stdout}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "--help cold start took {elapsed:?}; 5 s sanity ceiling exceeded \
         (published measurement only)"
    );
}
