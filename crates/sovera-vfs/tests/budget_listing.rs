// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! P-L1 published budget: `MemoryVfs::read_dir` over 100,000 entries.
//!
//! Ceiling philosophy (ADR-0018 D4): the elapsed time is *published* to the
//! CI step summary (`BUDGET name=P-L1 ...` lines), not gated against the
//! spec target of < 30 ms from `sovera-docs/docs/12-performance.md` §2.
//! Shared-runner debug builds cannot reproduce reference-hardware numbers,
//! so the only assertions are correctness (entry count) plus a generous
//! 5 s sanity ceiling that catches a pathological (e.g. quadratic) listing
//! without flaking on a loaded runner.

use std::time::{Duration, Instant};

use sovera_testkit::MemoryVfs;
use sovera_vfs::{VfsBackend, VfsPath};

const ENTRY_COUNT: usize = 100_000;

#[tokio::test]
async fn p_l1_memory_vfs_read_dir_over_one_hundred_thousand_entries() {
    let mut backend = MemoryVfs::new();
    for index in 0..ENTRY_COUNT {
        backend.insert_file(&format!("/entry-{index:06}.txt"), b"x");
    }

    let root = VfsPath::parse("/").expect("memory root path");
    let started = Instant::now();
    let entries = backend.read_dir(&root).await.expect("read_dir root");
    let elapsed = started.elapsed();

    eprintln!("BUDGET name=P-L1 value={} unit=ms", elapsed.as_millis());
    assert_eq!(
        entries.len(),
        ENTRY_COUNT,
        "read_dir must return every seeded entry"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "100k-entry read_dir took {elapsed:?}; 5 s sanity ceiling exceeded \
         (published measurement only, spec target is on reference hardware)"
    );
}
