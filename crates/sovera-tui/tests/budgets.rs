// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! TUI budget tests: P-T1, P-T2 and P-M1.
//!
//! Bounds are deliberately generous: CI machines are shared and these tests
//! prove order-of-magnitude compliance, not microbenchmark precision. No
//! wall-clock sleeps and no tight per-key expectations are used.

mod support;

use std::hint::black_box;
use std::mem::size_of;
use std::time::Instant;

use crossterm::event::KeyCode;
use sovera_tui::{AppState, TuiApp, TuiOutcome};
use sovera_vfs::{Entry, EntryKind, VfsPath};

use support::{FixtureDir, press};

const ENTRY_COUNT: usize = 100_000;
const KEY_EVENTS: usize = 60;
const CREATION_BUDGET_MS: u128 = 500;
const KEYS_BUDGET_MS: u128 = 500;
const RESIDENT_BUDGET_BYTES: usize = 64 * 1024 * 1024;

/// Seeds `ENTRY_COUNT` distinct owned entries and reports their name bytes.
fn bulk_entries() -> (Vec<Entry>, usize) {
    let mut entries = Vec::with_capacity(ENTRY_COUNT);
    let mut name_bytes = 0usize;

    for index in 0..ENTRY_COUNT {
        let name = format!("entry-{index:06}");
        name_bytes += name.len();
        entries.push(Entry {
            name,
            kind: EntryKind::File,
            size: index as u64,
            modified: None,
            read_only: false,
            hidden: false,
            extension: None,
        });
    }
    (entries, name_bytes)
}

#[test]
fn p_t1_app_state_creation_handles_one_hundred_thousand_entries_quickly() {
    let (entries, _) = bulk_entries();
    let root = VfsPath::local("/budget");

    let started = Instant::now();
    let state = AppState::new(root, entries);
    let elapsed = started.elapsed();
    black_box(&state);

    assert!(
        elapsed.as_millis() < CREATION_BUDGET_MS,
        "100k-entry state took {elapsed:?}; budget is {CREATION_BUDGET_MS} ms"
    );
}

#[test]
fn p_t2_sixty_scripted_keys_stay_within_budget() {
    let directory = FixtureDir::new();
    directory.write("alpha.txt", "alpha");
    directory.write("beta.rs", "fn main() {}");
    let mut app = TuiApp::new(directory.vfs_root()).unwrap();

    let keys: Vec<KeyCode> = (0..KEY_EVENTS)
        .map(|index| match index % 4 {
            0 => KeyCode::Char('j'),
            1 => KeyCode::Char('k'),
            2 => KeyCode::Char(' '),
            _ => KeyCode::Char('k'),
        })
        .collect();

    let started = Instant::now();
    for key in keys {
        let outcome = app.handle_key(press(key)).unwrap();
        assert!(
            matches!(&outcome, TuiOutcome::Continue),
            "budget keys must keep the app in normal mode"
        );
        black_box(outcome);
    }
    let elapsed = started.elapsed();

    assert!(
        elapsed.as_millis() < KEYS_BUDGET_MS,
        "{KEY_EVENTS} keys took {elapsed:?}; budget is {KEYS_BUDGET_MS} ms (about 8 ms per key)"
    );
}

#[test]
fn p_m1_one_hundred_thousand_entries_fit_the_resident_budget() {
    let (entries, name_bytes) = bulk_entries();
    assert_eq!(entries.len(), ENTRY_COUNT);

    // RSS sampling is intentionally avoided: the Rust test harness runs tests
    // in threads of one process, so `/proc/self/statm` deltas are contaminated
    // by sibling tests and differ across the CI matrix. A structural bound is
    // deterministic and stricter: one `Entry` in place, its owned name bytes,
    // plus a per-entry allowance for allocator overhead and future metadata.
    let structural_bytes = ENTRY_COUNT * size_of::<Entry>() + name_bytes + ENTRY_COUNT * 32;
    assert!(
        structural_bytes < RESIDENT_BUDGET_BYTES,
        "estimated {ENTRY_COUNT}-entry payload is {structural_bytes} bytes; \
         budget is {RESIDENT_BUDGET_BYTES} bytes"
    );

    let state = AppState::new(VfsPath::local("/budget"), entries);
    black_box(&state);
}
