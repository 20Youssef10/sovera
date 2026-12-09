// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! P-X1/P-X2 published budgets + P-X3 progress-event count: bulk copy via
//! `TransferManager` against a `std::fs::copy` baseline.
//!
//! Ceiling philosophy (ADR-0018 D4): timings and ratios are *published*
//! (`BUDGET name=P-X1 ...` lines), not gated against the spec targets
//! (>= 95% of `cp` for big files, >= 90% for small files, < 1% CPU progress
//! overhead at 10 Hz) — those need reference hardware. Correctness *is*
//! gated: byte-for-byte equality of every destination. A generous
//! 30 s sanity ceiling guards against a wedged transfer on a loaded runner.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sovera_core::{ConflictPolicy, TransferManager, VfsPath};

const BIG_BYTES: usize = 64 * 1024 * 1024;
const SMALL_FILE_COUNT: usize = 200;
const SMALL_FILE_BYTES: usize = 4 * 1024;

fn pattern_chunk(seed: u8) -> Vec<u8> {
    (0..1024 * 1024)
        .map(|i| seed.wrapping_add((i % 251) as u8))
        .collect()
}

#[tokio::test]
async fn p_x1_big_file_transfer_publishes_timing_vs_std_copy() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = dir.path().join("big.bin");
    let via_manager = dir.path().join("big-via-manager.bin");
    let via_std = dir.path().join("big-via-std.bin");

    let chunk = pattern_chunk(7);
    let mut expected = Vec::with_capacity(BIG_BYTES);
    {
        let mut file = std::fs::File::create(&source).expect("create source");
        use std::io::Write as _;
        while expected.len() < BIG_BYTES {
            file.write_all(&chunk).expect("write chunk");
            expected.extend_from_slice(&chunk);
        }
    }
    assert_eq!(expected.len(), BIG_BYTES);

    // `std::fs::copy` baseline first, so page-cache warmth is comparable.
    let started = Instant::now();
    let std_bytes = std::fs::copy(&source, &via_std).expect("std copy");
    let std_elapsed = started.elapsed();
    assert_eq!(std_bytes as usize, BIG_BYTES);
    eprintln!(
        "BUDGET name=P-X1-std value={} unit=ms",
        std_elapsed.as_millis()
    );

    let events = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&events);
    let manager = TransferManager::new(2);
    let started = Instant::now();
    let report = manager
        .copy_many(
            vec![(
                VfsPath::local(&source),
                VfsPath::local(&via_manager),
                ConflictPolicy::Overwrite,
            )],
            move |_progress| {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .expect("transfer 64 MiB");
    let manager_elapsed = started.elapsed();

    eprintln!(
        "BUDGET name=P-X1 value={} unit=ms",
        manager_elapsed.as_millis()
    );
    if std_elapsed.as_millis() > 0 {
        eprintln!(
            "BUDGET name=P-X1 value={:.3} unit=ratio_vs_std_copy",
            manager_elapsed.as_millis() as f64 / std_elapsed.as_millis() as f64
        );
    }
    // P-X3 (published only): progress callbacks emitted for one big file.
    // The manager emits per file-stage events, not timer ticks, in-process;
    // a CPU-overhead percentage needs a profiler and is a hardware
    // measurement under waiver M6-PERF-01.
    eprintln!(
        "BUDGET name=P-X3 value={} unit=progress_events",
        events.load(Ordering::SeqCst)
    );

    assert!(
        report.failed.is_empty(),
        "transfer failures: {:?}",
        report.failed
    );
    assert_eq!(report.files, 1);
    assert_eq!(report.bytes as usize, BIG_BYTES);
    assert_eq!(
        std::fs::read(&via_manager).expect("read manager copy"),
        expected,
        "TransferManager copy must be byte-identical to the source"
    );
    assert_eq!(
        std::fs::read(&via_std).expect("read std copy"),
        expected,
        "std::fs::copy baseline must be byte-identical to the source"
    );
    assert!(
        manager_elapsed < Duration::from_secs(30),
        "64 MiB transfer took {manager_elapsed:?}; 30 s sanity ceiling exceeded"
    );
    assert!(
        std_elapsed < Duration::from_secs(30),
        "std baseline took {std_elapsed:?}; 30 s sanity ceiling exceeded"
    );
}

#[tokio::test]
async fn p_x2_small_files_transfer_publishes_timing_vs_std_copy() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source_dir = dir.path().join("src");
    let manager_dir = dir.path().join("dst-manager");
    let std_dir = dir.path().join("dst-std");
    for d in [&source_dir, &manager_dir, &std_dir] {
        std::fs::create_dir(d).expect("create dir");
    }

    let payload = vec![0x5au8; SMALL_FILE_BYTES];
    let mut pairs = Vec::new();
    for index in 0..SMALL_FILE_COUNT {
        let name = format!("small-{index:03}.bin");
        let source = source_dir.join(&name);
        std::fs::write(&source, &payload).expect("write small source");
        pairs.push((
            VfsPath::local(&source),
            VfsPath::local(manager_dir.join(&name)),
            ConflictPolicy::Overwrite,
        ));
    }

    let started = Instant::now();
    for index in 0..SMALL_FILE_COUNT {
        let name = format!("small-{index:03}.bin");
        std::fs::copy(source_dir.join(&name), std_dir.join(&name)).expect("std small copy");
    }
    let std_elapsed = started.elapsed();
    eprintln!(
        "BUDGET name=P-X2-std value={} unit=ms",
        std_elapsed.as_millis()
    );

    let manager = TransferManager::new(4);
    let started = Instant::now();
    let report = manager
        .copy_many(pairs, |_progress| {})
        .await
        .expect("transfer small files");
    let manager_elapsed = started.elapsed();

    eprintln!(
        "BUDGET name=P-X2 value={} unit=ms",
        manager_elapsed.as_millis()
    );
    if std_elapsed.as_millis() > 0 {
        eprintln!(
            "BUDGET name=P-X2 value={:.3} unit=ratio_vs_std_copy",
            manager_elapsed.as_millis() as f64 / std_elapsed.as_millis() as f64
        );
    }

    assert!(
        report.failed.is_empty(),
        "transfer failures: {:?}",
        report.failed
    );
    assert_eq!(report.files, SMALL_FILE_COUNT);
    for index in 0..SMALL_FILE_COUNT {
        let name = format!("small-{index:03}.bin");
        assert_eq!(
            std::fs::read(manager_dir.join(&name)).expect("read manager small copy"),
            payload,
            "small-file copy {name} must be byte-identical"
        );
    }
    assert!(
        manager_elapsed < Duration::from_secs(30),
        "small-file transfer took {manager_elapsed:?}; 30 s sanity ceiling exceeded"
    );
}
