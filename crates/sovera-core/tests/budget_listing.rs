// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! P-L2 published budget: `Session::list` over a `MountTable` fallback
//! backend holding 100,000 entries.
//!
//! Ceiling philosophy (ADR-0018 D4): same as P-L1 — the elapsed time is
//! published (`BUDGET name=P-L2 ...`), only correctness (entry count) and a
//! generous 5 s sanity ceiling are asserted. The spec target (< 150 ms
//! cold) is a reference-hardware number and is not gated here.

use std::sync::Arc;
use std::time::{Duration, Instant};

use sovera_core::{MountTable, Session, VfsPath};
use sovera_testkit::MemoryVfs;
use sovera_vfs::VfsBackend;

const ENTRY_COUNT: usize = 100_000;

#[tokio::test]
async fn p_l2_session_list_over_mount_table_one_hundred_thousand_entries() {
    let mut memory = MemoryVfs::new();
    for index in 0..ENTRY_COUNT {
        memory.insert_file(&format!("/entry-{index:06}.txt"), b"x");
    }
    let backend: Arc<dyn VfsBackend> = Arc::new(memory);

    // The fallback backend serves the local root because no scheme backend
    // is registered — exactly the `MountTable` seam `Session::list`
    // re-resolves through on every call.
    let mounts = MountTable::with_default_backend(backend);
    let session = Session::with_mounts(VfsPath::parse("/").expect("root path"), mounts);

    let started = Instant::now();
    let entries = session.list().await.expect("list session root");
    let elapsed = started.elapsed();

    eprintln!("BUDGET name=P-L2 value={} unit=ms", elapsed.as_millis());
    assert_eq!(
        entries.len(),
        ENTRY_COUNT,
        "Session::list must return every seeded entry"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "100k-entry Session::list took {elapsed:?}; 5 s sanity ceiling exceeded \
         (published measurement only, spec target is on reference hardware)"
    );
}
