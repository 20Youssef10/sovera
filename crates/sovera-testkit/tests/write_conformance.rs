// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Write-conformance tests: the same suite runs against the local backend,
//! the in-memory fake, the scripted wrapper and (under `--features saf`)
//! the SAF backend.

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

/// The shared write suite against SAF, through the fake in testkit.
///
/// Runs only under `--features saf` on Unix (the CI `android-contract`
/// SAF step). Two documented SAF adaptations apply, both explicit:
/// `SafConformanceBackend` composes create-on-`open_write` from
/// `SafBackend::create_file` because SAF has no open-and-create mode, and
/// `rename_replaces_occupied` is off because `renameDocument` refuses an
/// occupied name instead of replacing it (see `SafBackend::rename`).
#[cfg(all(feature = "saf", unix))]
#[tokio::test]
async fn saf_backend_passes_write_conformance() {
    use sovera_testkit::{
        SafConformanceBackend, WriteContractOptions, assert_write_contract_with_options,
        saf_conformance_backend, saf_root,
    };

    let backend = SafConformanceBackend::new(saf_conformance_backend());
    let failures = assert_write_contract_with_options(
        &backend,
        &saf_root(),
        WriteContractOptions {
            rename_replaces_occupied: false,
        },
    )
    .await;
    assert!(
        failures.is_empty(),
        "SAF backend write-conformance failures: {failures:#?}"
    );
}

/// The seeded trash contract against SAF: with the fake's staging bin
/// implemented in `MemoryJni`, `SafBackend::remove(Trash)` stages a
/// copy before deleting the origin, so the full list → restore →
/// verify-bytes flow must hold exactly as for the memory backend.
#[cfg(all(feature = "saf", unix))]
#[tokio::test]
async fn saf_backend_passes_trash_contract() {
    use sovera_testkit::{
        SafConformanceBackend, assert_trash_contract, saf_conformance_backend, saf_root,
    };

    let backend = SafConformanceBackend::new(saf_conformance_backend());
    let failures = assert_trash_contract(&backend, &saf_root()).await;
    assert!(
        failures.is_empty(),
        "SAF backend trash-conformance failures: {failures:#?}"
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
