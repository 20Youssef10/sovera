// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Write-conformance tests: the same suite runs against the local backend,
//! the in-memory fake and the scripted wrapper (whose scripts only affect
//! `read_dir`).

use sovera_testkit::{MemoryVfs, Script, ScriptedVfs, assert_write_contract};
use sovera_vfs::{LocalBackend, VfsPath};

#[tokio::test]
async fn local_backend_passes_write_conformance() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = VfsPath::local(directory.path());

    let failures = assert_write_contract(&LocalBackend::new(), &root).await;
    assert!(
        failures.is_empty(),
        "local backend write-conformance failures: {failures:#?}"
    );
}

#[tokio::test]
async fn memory_backend_passes_write_conformance() {
    let backend = MemoryVfs::new();
    let root = VfsPath::parse("/").expect("root path");

    let failures = assert_write_contract(&backend, &root).await;
    assert!(
        failures.is_empty(),
        "memory backend write-conformance failures: {failures:#?}"
    );
}

#[tokio::test]
async fn scripted_backend_delegates_write_operations() {
    let backend = ScriptedVfs::new(MemoryVfs::new(), [Script::Ok, Script::DelayMillis(1)]);
    let root = VfsPath::parse("/").expect("root path");

    let failures = assert_write_contract(&backend, &root).await;
    assert!(
        failures.is_empty(),
        "scripted backend write-conformance failures: {failures:#?}"
    );
}
