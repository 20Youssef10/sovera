// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Conformance tests: the same suite runs against the local backend and the
//! in-memory fake, followed by the scripted-wrapper behaviour checks.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use sovera_testkit::conformance::{assert_read_dir_contract, memory_fixture};
use sovera_testkit::{OperationScripts, Script, ScriptedVfs};
use sovera_vfs::{LocalBackend, VfsBackend, VfsError, VfsPath};

/// Names the shared fixture tree seeds at the root.
const EXPECTED: &[&str] = &[
    "alpha.txt",
    "beta.rs",
    ".hidden",
    "nested",
    "empty",
    "café-α.txt",
];

/// Seeds the same tree as [`memory_fixture`] on a temporary directory.
fn seed_local_tree(root: &Path) -> io::Result<()> {
    fs::create_dir(root.join("nested"))?;
    fs::create_dir(root.join("empty"))?;
    fs::write(root.join("alpha.txt"), "alpha")?;
    fs::write(root.join("beta.rs"), "fn main() {}")?;
    fs::write(root.join(".hidden"), "hidden")?;
    fs::write(root.join("nested").join("gamma.md"), "# gamma")?;
    fs::write(root.join("café-α.txt"), "unicode")?;
    Ok(())
}

fn root_path() -> VfsPath {
    VfsPath::parse("/").expect("root path")
}

#[tokio::test]
async fn local_backend_passes_conformance() {
    let directory = tempfile::tempdir().expect("temporary directory");
    seed_local_tree(directory.path()).expect("seed local fixture tree");
    let root = VfsPath::local(directory.path());

    let failures = assert_read_dir_contract(&LocalBackend::new(), root, EXPECTED).await;
    assert!(
        failures.is_empty(),
        "local backend conformance failures: {failures:#?}"
    );
}

#[tokio::test]
async fn memory_backend_passes_conformance() {
    let backend = memory_fixture();
    let failures = assert_read_dir_contract(&backend, root_path(), EXPECTED).await;
    assert!(
        failures.is_empty(),
        "memory backend conformance failures: {failures:#?}"
    );
}

/// The shared read suite against SAF, through the fake in testkit.
///
/// Runs only under `--features saf` on Unix, which is exactly the CI
/// `android-contract` step's SAF command (`-p sovera-testkit --features
/// saf`); without the feature the suite is compiled out rather than
/// silently passing.
#[cfg(all(feature = "saf", unix))]
#[tokio::test]
async fn saf_backend_passes_conformance() {
    use sovera_testkit::{SafFixtureWriter, saf_conformance_backend, saf_root};

    let backend: SafFixtureWriter = saf_conformance_backend();
    let failures = assert_read_dir_contract(&backend, saf_root(), EXPECTED).await;
    assert!(
        failures.is_empty(),
        "SAF backend conformance failures: {failures:#?}"
    );
}

#[tokio::test]
async fn scripted_error_is_returned_once() {
    let script = [
        Script::Error(VfsError::NotFound("/injected".to_owned())),
        Script::Ok,
    ];
    let backend = ScriptedVfs::new(memory_fixture(), script);
    let root = root_path();

    let error = backend
        .read_dir(&root)
        .await
        .expect_err("the first call is scripted to fail");
    assert_eq!(error, VfsError::NotFound("/injected".to_owned()));

    let entries = backend
        .read_dir(&root)
        .await
        .expect("the next call delegates");
    assert!(entries.iter().any(|entry| entry.name == "alpha.txt"));
}

#[tokio::test]
async fn scripted_delay_completes() {
    let backend = ScriptedVfs::new(memory_fixture(), [Script::DelayMillis(50)]);
    let started = Instant::now();
    let entries = backend
        .read_dir(&root_path())
        .await
        .expect("a delayed call delegates");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(50),
        "scripted delay of 50ms elapsed in {elapsed:?}; the sleep is not happening"
    );
    assert!(entries.iter().any(|entry| entry.name == "alpha.txt"));
}

#[tokio::test]
async fn scripted_errors_apply_per_operation() {
    use sovera_vfs::ConflictPolicy;

    let backend = ScriptedVfs::with_scripts(
        memory_fixture(),
        OperationScripts {
            metadata: vec![Script::Error(VfsError::NotFound(
                "/injected-meta".to_owned(),
            ))],
            copy_file: vec![Script::Error(VfsError::Io("injected copy".to_owned()))],
            open_write: vec![Script::Error(VfsError::Io("injected write".to_owned()))],
            ..OperationScripts::default()
        },
    );
    let root = root_path();
    let alpha = VfsPath::parse("/alpha.txt").expect("alpha path");

    let error = backend
        .metadata(&alpha)
        .await
        .expect_err("the first metadata call is scripted to fail");
    assert_eq!(error, VfsError::NotFound("/injected-meta".to_owned()));
    assert_eq!(
        backend.metadata(&alpha).await.expect("delegates").name,
        "alpha.txt"
    );

    let target = VfsPath::parse("/copy.txt").expect("copy path");
    let error = backend
        .copy_file(&alpha, &target, ConflictPolicy::Overwrite)
        .await
        .expect_err("the first copy is scripted to fail");
    assert_eq!(error, VfsError::Io("injected copy".to_owned()));
    assert_eq!(
        backend
            .copy_file(&alpha, &target, ConflictPolicy::Overwrite)
            .await
            .expect("delegates after the scripted failure"),
        5
    );

    match backend.open_write(&target).await {
        Ok(_) => panic!("the first open_write is scripted to fail"),
        Err(error) => assert_eq!(error, VfsError::Io("injected write".to_owned())),
    }
    assert!(backend.open_write(&target).await.is_ok());

    // Unscripted operations keep delegating throughout.
    assert!(backend.read_dir(&root).await.is_ok());
}

#[tokio::test]
async fn scripted_wrapper_is_generic_over_the_inner_backend() {
    let directory = tempfile::tempdir().expect("temporary directory");
    fs::write(directory.path().join("alpha.txt"), "alpha").expect("seed file");
    let backend = ScriptedVfs::with_scripts(
        LocalBackend::new(),
        OperationScripts {
            metadata: vec![Script::Error(VfsError::Io("injected".to_owned()))],
            ..OperationScripts::default()
        },
    );
    let alpha = VfsPath::local(directory.path().join("alpha.txt"));

    let error = backend
        .metadata(&alpha)
        .await
        .expect_err("scripted metadata failure against LocalBackend");
    assert_eq!(error, VfsError::Io("injected".to_owned()));
    assert_eq!(backend.metadata(&alpha).await.expect("delegates").size, 5);
    assert_eq!(backend.inner().scheme(), "local");
}
