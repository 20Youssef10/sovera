// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Conformance tests: the same suite runs against the local backend and the
//! in-memory fake, followed by the scripted-wrapper behaviour checks.

use std::fs;
use std::io;
use std::path::Path;

use sovera_testkit::conformance::{assert_read_dir_contract, memory_fixture};
use sovera_testkit::{Script, ScriptedVfs};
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
    let backend = ScriptedVfs::new(memory_fixture(), [Script::DelayMillis(1)]);
    let entries = backend
        .read_dir(&root_path())
        .await
        .expect("a delayed call delegates");
    assert!(entries.iter().any(|entry| entry.name == "alpha.txt"));
}
