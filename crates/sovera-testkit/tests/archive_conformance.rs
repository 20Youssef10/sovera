// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Archive read-only conformance: the shared read-only subset of the
//! conformance suite runs against a real `ArchiveBackend` mounted from a
//! zip fixture written by this test.
//!
//! The full read/write suites cannot run here: they seed through
//! `FixtureWriter`, and every archive write is a journaled repack of the
//! whole archive, so the bulk-listing seed alone would mean a thousand
//! repacks. The read-only subset therefore seeds the zip directly and
//! performs no mutation through the backend.

use std::error::Error;
use std::fs::File;
use std::io::Write;

use sovera_archive::ArchiveRegistry;
use sovera_testkit::assert_read_only_contract;
use sovera_vfs::VfsPath;

/// Names the zip fixture seeds at the archive root.
const EXPECTED: &[&str] = &[
    "alpha.txt",
    "beta.rs",
    ".hidden",
    "nested",
    "empty",
    "café-α.txt",
];

/// Writes the standard fixture tree as a zip archive at `path`.
fn seed_zip(path: &std::path::Path) -> Result<(), Box<dyn Error>> {
    let mut writer = zip::ZipWriter::new(File::create(path)?);
    let add_file = |writer: &mut zip::ZipWriter<File>,
                        name: &str,
                        content: &[u8]|
     -> Result<(), Box<dyn Error>> {
        writer.start_file(name, zip::write::SimpleFileOptions::default())?;
        writer.write_all(content)?;
        Ok(())
    };
    add_file(&mut writer, "alpha.txt", b"alpha")?;
    add_file(&mut writer, "beta.rs", b"fn main() {}")?;
    add_file(&mut writer, ".hidden", b"hidden")?;
    add_file(&mut writer, "nested/gamma.md", b"# gamma")?;
    add_file(&mut writer, "café-α.txt", b"unicode")?;
    writer.add_directory("empty", zip::write::SimpleFileOptions::default())?;
    writer.finish()?;
    Ok(())
}

#[tokio::test]
async fn archive_backend_passes_read_only_conformance() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let zip_path = directory.path().join("pack.zip");
    seed_zip(&zip_path).expect("write zip fixture");

    let registry = ArchiveRegistry::new();
    let mount = registry
        .mount(&zip_path.to_string_lossy())
        .await
        .expect("mount zip fixture");
    let backend = mount.backend();
    let root = VfsPath::archive(mount.oid(), "");

    let failures =
        assert_read_only_contract(&*backend, root, EXPECTED, "nested/gamma.md", b"# gamma").await;
    assert!(
        failures.is_empty(),
        "archive backend read-only conformance failures: {failures:#?}"
    );
}
