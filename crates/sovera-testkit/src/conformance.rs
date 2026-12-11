// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Backend conformance suite v1.
//!
//! [`assert_read_dir_contract`] exercises the observable `read_dir` contract
//! every backend must satisfy and returns human-readable failures rather than
//! panicking. Callers can therefore attach context (backend name, root path)
//! to the assertion that eventually fails, and can run several backends in
//! one test to compare their behaviour.
//!
//! The suite also takes [`FixtureWriter`], a small seeding surface kept from
//! the read-only days of [`VfsBackend`](sovera_vfs::VfsBackend) so the v1
//! checks stay unchanged. Its checks cover the caller-seeded tree, derived
//! entry metadata, directory probing, unknown paths, file sizes, a 1,000-entry
//! listing and a unicode round trip. Backends whose content is fixed at
//! mount time (archives) run [`assert_read_only_contract`] instead, which
//! performs no seeding. For the write contract itself see
//! [`crate::write_conformance`].

// The write operations now live on VfsBackend too, so every call to the
// seeding surface uses UFCS to keep the two same-named methods unambiguous.

use std::collections::BTreeSet;
use std::path::Path;

use sovera_vfs::{Entry, EntryKind, LocalBackend, VfsBackend, VfsError, VfsPath};

use crate::memory::MemoryVfs;

const BULK_ENTRIES: usize = 1_000;
const BULK_DIRECTORY: &str = "sovera-conformance-bulk";
const MISSING_NAME: &str = "sovera-conformance-missing-9f3c1a";
const SIZED_NAME: &str = "sovera-conformance-sized.txt";
const EMPTY_NAME: &str = "sovera-conformance-empty.bin";
const UNICODE_NAME: &str = "café-α.txt";
const UNICODE_CONTENT: &[u8] = b"unicode";

/// The minimal seeding surface the read conformance suite needs.
///
/// This companion trait predates the write operations on `VfsBackend`; it is
/// retained so the v1 suite and its fixtures remain source-compatible.
/// Implementations create or overwrite the named child of `parent` and
/// tolerate an existing directory.
#[async_trait::async_trait]
pub trait FixtureWriter: Send + Sync {
    /// Creates `parent/name` as a directory, tolerating an existing one.
    async fn create_dir(&self, parent: &VfsPath, name: &str) -> Result<(), VfsError>;

    /// Creates or overwrites `parent/name` as a file containing `content`.
    async fn write_file(
        &self,
        parent: &VfsPath,
        name: &str,
        content: &[u8],
    ) -> Result<(), VfsError>;
}

#[async_trait::async_trait]
impl FixtureWriter for LocalBackend {
    async fn create_dir(&self, parent: &VfsPath, name: &str) -> Result<(), VfsError> {
        let path = Path::new(parent.as_str()).join(name);
        tokio::fs::create_dir_all(&path)
            .await
            .map_err(|error| VfsError::Io(format!("{}: {error}", path.display())))
    }

    async fn write_file(
        &self,
        parent: &VfsPath,
        name: &str,
        content: &[u8],
    ) -> Result<(), VfsError> {
        let path = Path::new(parent.as_str()).join(name);
        tokio::fs::write(&path, content)
            .await
            .map_err(|error| VfsError::Io(format!("{}: {error}", path.display())))
    }
}

#[async_trait::async_trait]
impl FixtureWriter for MemoryVfs {
    async fn create_dir(&self, parent: &VfsPath, name: &str) -> Result<(), VfsError> {
        let path = join(parent, name)?;
        self.write_dir(path.as_str());
        Ok(())
    }

    async fn write_file(
        &self,
        parent: &VfsPath,
        name: &str,
        content: &[u8],
    ) -> Result<(), VfsError> {
        let path = join(parent, name)?;
        self.write_file(path.as_str(), content);
        Ok(())
    }
}

/// Seeds the standard fixture tree in a [`MemoryVfs`].
///
/// The tree is:
///
/// - `alpha.txt` — `alpha`
/// - `beta.rs` — `fn main() {}`
/// - `.hidden` — `hidden`
/// - `nested/gamma.md` — `# gamma`
/// - `empty/` — an empty directory
/// - `café-α.txt` — `unicode`
///
/// The local suite seeds the same tree with [`std::fs`] so both backends see
/// identical input.
pub fn memory_fixture() -> MemoryVfs {
    let mut backend = MemoryVfs::new();
    backend.insert_file("/alpha.txt", b"alpha");
    backend.insert_file("/beta.rs", b"fn main() {}");
    backend.insert_file("/.hidden", b"hidden");
    backend.insert_dir("/nested");
    backend.insert_file("/nested/gamma.md", b"# gamma");
    backend.insert_dir("/empty");
    backend.insert_file("/café-α.txt", UNICODE_CONTENT);
    backend
}

/// Runs the `read_dir` contract against `backend` at `root`.
///
/// `expected` lists the exact names the caller seeded at the root before the
/// suite starts writing its own fixtures. The returned vector is empty when
/// every check passes.
pub async fn assert_read_dir_contract<B>(
    backend: &B,
    root: VfsPath,
    expected: &[&str],
) -> Vec<String>
where
    B: VfsBackend + FixtureWriter + ?Sized,
{
    let mut failures = Vec::new();

    match backend.read_dir(&root).await {
        Ok(entries) => {
            check_expected_names(&root, &entries, expected, &mut failures);
            check_hidden_flags(&root, &entries, &mut failures);
            check_extensions(&root, &entries, &mut failures);
            check_modified_present(&root, &entries, &mut failures);
            check_directory_kinds(backend, &root, &entries, &mut failures).await;
        }
        Err(error) => failures.push(format!("read_dir({root}) failed: {error}")),
    }

    check_unknown_path(backend, &root, &mut failures).await;
    check_file_sizes(backend, &root, &mut failures).await;
    check_bulk_listing(backend, &root, &mut failures).await;
    check_unicode_round_trip(backend, &root, &mut failures).await;

    failures
}

/// Runs the read-only subset of the contract against `backend` at `root`.
///
/// This is the shared suite for backends that cannot be seeded through the
/// trait — principally `ArchiveBackend`, whose content is fixed when the
/// archive is mounted (seeding through `open_write` would repack the whole
/// archive per file). The caller seeds the archive by other means and this
/// subset performs no mutating calls at all:
///
/// - the seeded root listing has exactly `expected` names, with POSIX
///   hidden flags, extensions and file modification times present;
/// - every entry's directory kind agrees with `read_dir` listability;
/// - an unknown path is [`VfsError::NotFound`];
/// - `probe` (a `path`-style child of `root`, `/`-separated) reports the
///   seeded size through `metadata` and streams exactly `probe_content`
///   through `open_read`;
/// - every recycle-bin operation the backend's caps do not claim reports
///   `Unsupported` (the trash degradation probes — non-mutating for
///   honestly-reporting backends, which is all a read-only subset may do).
///
/// The returned vector is empty when every check passes.
pub async fn assert_read_only_contract<B>(
    backend: &B,
    root: VfsPath,
    expected: &[&str],
    probe: &str,
    probe_content: &[u8],
) -> Vec<String>
where
    B: VfsBackend + ?Sized,
{
    let mut failures = Vec::new();

    match backend.read_dir(&root).await {
        Ok(entries) => {
            check_expected_names(&root, &entries, expected, &mut failures);
            check_hidden_flags(&root, &entries, &mut failures);
            check_extensions(&root, &entries, &mut failures);
            check_modified_present(&root, &entries, &mut failures);
            check_directory_kinds(backend, &root, &entries, &mut failures).await;
        }
        Err(error) => failures.push(format!("read_dir({root}) failed: {error}")),
    }

    check_unknown_path(backend, &root, &mut failures).await;
    check_probe(backend, &root, probe, probe_content, &mut failures).await;
    failures.extend(
        crate::write_conformance::assert_trash_degradation_contract(backend).await,
    );

    failures
}

/// A seeded file must report a modification time if it reports one at all.
///
/// Directories are exempt: synthesised directories (archive prefixes, SAF
/// roots) legitimately carry no timestamp because no stored record has one.
fn check_modified_present(root: &VfsPath, entries: &[Entry], failures: &mut Vec<String>) {
    for entry in entries {
        if entry.kind == EntryKind::File && entry.modified.is_none() {
            let name = &entry.name;
            failures.push(format!(
                "read_dir({root}): '{name}' is a file with no modification time"
            ));
        }
    }
}

/// The probe file must agree with its seeded size and stream its content.
async fn check_probe<B>(
    backend: &B,
    root: &VfsPath,
    probe: &str,
    probe_content: &[u8],
    failures: &mut Vec<String>,
) where
    B: VfsBackend + ?Sized,
{
    use tokio::io::AsyncReadExt;

    let Ok(path) = join(root, probe) else {
        failures.push(format!("could not build the probe path under {root}"));
        return;
    };

    match backend.metadata(&path).await {
        Ok(entry) => {
            if entry.kind != EntryKind::File {
                failures.push(format!("metadata({path}) is not a file"));
            }
            let expected_size = probe_content.len() as u64;
            if entry.size != expected_size {
                failures.push(format!(
                    "metadata({path}) has size {}, expected {expected_size}",
                    entry.size
                ));
            }
        }
        Err(error) => failures.push(format!("metadata({path}) failed: {error}")),
    }

    match backend.open_read(&path).await {
        Ok(mut reader) => {
            let mut bytes = Vec::new();
            match reader.read_to_end(&mut bytes).await {
                Ok(_) if bytes.as_slice() == probe_content => {}
                Ok(_) => failures.push(format!(
                    "open_read({path}) returned {bytes:?}, expected {probe_content:?}"
                )),
                Err(error) => failures.push(format!("reading {path} failed: {error}")),
            }
        }
        Err(error) => failures.push(format!("open_read({path}) failed: {error}")),
    }
}

/// Checks that the seeded root listing has exactly the expected names.
fn check_expected_names(
    root: &VfsPath,
    entries: &[Entry],
    expected: &[&str],
    failures: &mut Vec<String>,
) {
    let seen: BTreeSet<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    let expected: BTreeSet<&str> = expected.iter().copied().collect();

    if seen != expected {
        for name in expected.difference(&seen) {
            failures.push(format!("read_dir({root}) is missing '{name}'"));
        }
        for name in seen.difference(&expected) {
            failures.push(format!("read_dir({root}) returned unexpected '{name}'"));
        }
    }
}

/// Checks that `hidden` agrees with the POSIX dot convention.
fn check_hidden_flags(root: &VfsPath, entries: &[Entry], failures: &mut Vec<String>) {
    for entry in entries {
        let expected = entry.name.starts_with('.');
        if entry.hidden != expected {
            let name = &entry.name;
            let hidden = entry.hidden;
            failures.push(format!(
                "read_dir({root}): '{name}' has hidden = {hidden}, expected {expected}"
            ));
        }
    }
}

/// Checks that `extension` is the suffix without the leading dot, or `None`.
fn check_extensions(root: &VfsPath, entries: &[Entry], failures: &mut Vec<String>) {
    for entry in entries {
        let expected = Path::new(&entry.name)
            .extension()
            .and_then(|extension| extension.to_str());
        if entry.extension.as_deref() != expected {
            let name = &entry.name;
            let extension = &entry.extension;
            failures.push(format!(
                "read_dir({root}): '{name}' has extension {extension:?}, expected {expected:?}"
            ));
        }
    }
}

/// A directory must be listable; a non-directory must not claim to be one.
async fn check_directory_kinds<B>(
    backend: &B,
    root: &VfsPath,
    entries: &[Entry],
    failures: &mut Vec<String>,
) where
    B: VfsBackend + ?Sized,
{
    for entry in entries {
        let name = &entry.name;
        let Ok(child) = join(root, name) else {
            failures.push(format!("could not build a child path for '{name}'"));
            continue;
        };
        let listable = backend.read_dir(&child).await.is_ok();
        let is_directory = entry.kind == EntryKind::Dir;

        if listable && !is_directory {
            failures.push(format!(
                "read_dir({child}) succeeded but '{name}' is not reported as a directory"
            ));
        }
        if is_directory && !listable {
            failures.push(format!(
                "'{name}' is reported as a directory but read_dir({child}) failed"
            ));
        }
    }
}

/// A path that was never seeded must be reported as [`VfsError::NotFound`].
async fn check_unknown_path<B>(backend: &B, root: &VfsPath, failures: &mut Vec<String>)
where
    B: VfsBackend + ?Sized,
{
    let Ok(missing) = join(root, MISSING_NAME) else {
        failures.push(format!(
            "could not build the missing-path fixture under {root}"
        ));
        return;
    };
    match backend.read_dir(&missing).await {
        Err(VfsError::NotFound(_)) => {}
        Err(error) => failures.push(format!(
            "read_dir({missing}) returned '{error}', expected NotFound"
        )),
        Ok(entries) => failures.push(format!(
            "read_dir({missing}) unexpectedly listed {} entries",
            entries.len()
        )),
    }
}

/// Size must reflect content: five bytes for `hello`, zero for an empty file.
async fn check_file_sizes<B>(backend: &B, root: &VfsPath, failures: &mut Vec<String>)
where
    B: FixtureWriter + VfsBackend + ?Sized,
{
    let sized = seed_file(backend, root, SIZED_NAME, b"hello", failures).await;
    let empty = seed_file(backend, root, EMPTY_NAME, b"", failures).await;
    if !sized || !empty {
        return;
    }

    match backend.read_dir(root).await {
        Ok(entries) => {
            check_size(root, &entries, SIZED_NAME, 5, failures);
            check_size(root, &entries, EMPTY_NAME, 0, failures);
        }
        Err(error) => failures.push(format!(
            "read_dir({root}) failed after seeding sizes: {error}"
        )),
    }
}

/// Checks the size of one seeded file.
fn check_size(
    root: &VfsPath,
    entries: &[Entry],
    name: &str,
    expected: u64,
    failures: &mut Vec<String>,
) {
    match entries.iter().find(|entry| entry.name == name) {
        Some(entry) => {
            if entry.kind != EntryKind::File {
                failures.push(format!("read_dir({root}): '{name}' is not a file"));
            }
            if entry.size != expected {
                let size = entry.size;
                failures.push(format!(
                    "read_dir({root}): '{name}' has size {size}, expected {expected}"
                ));
            }
        }
        None => failures.push(format!("read_dir({root}) is missing '{name}'")),
    }
}

/// A listing of 1,000 synthetic files must return each name exactly once.
async fn check_bulk_listing<B>(backend: &B, root: &VfsPath, failures: &mut Vec<String>)
where
    B: FixtureWriter + VfsBackend + ?Sized,
{
    if let Err(error) = FixtureWriter::create_dir(backend, root, BULK_DIRECTORY).await {
        failures.push(format!(
            "could not create '{BULK_DIRECTORY}' in {root}: {error}"
        ));
        return;
    }
    let Ok(bulk) = join(root, BULK_DIRECTORY) else {
        failures.push(format!(
            "could not build the bulk directory path under {root}"
        ));
        return;
    };

    let mut seeded = BTreeSet::new();
    for index in 0..BULK_ENTRIES {
        let name = format!("entry-{index:04}.dat");
        if let Err(error) = backend.write_file(&bulk, &name, b"x").await {
            failures.push(format!("could not write {bulk}/{name}: {error}"));
            return;
        }
        seeded.insert(name);
    }

    match backend.read_dir(&bulk).await {
        Ok(entries) => {
            let seen: BTreeSet<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
            let expected: BTreeSet<&str> = seeded.iter().map(String::as_str).collect();

            if entries.len() != BULK_ENTRIES {
                failures.push(format!(
                    "read_dir({bulk}) returned {} entries, expected {BULK_ENTRIES}",
                    entries.len()
                ));
            }
            if seen.len() != entries.len() {
                failures.push(format!(
                    "read_dir({bulk}) returned duplicate names: {} entries, {} unique",
                    entries.len(),
                    seen.len()
                ));
            }
            if seen != expected {
                failures.push(format!(
                    "read_dir({bulk}) listing does not match the {BULK_ENTRIES} seeded names"
                ));
            }
            for entry in &entries {
                if entry.kind != EntryKind::File {
                    let name = &entry.name;
                    failures.push(format!(
                        "read_dir({bulk}): '{name}' is not reported as a file"
                    ));
                }
            }
        }
        Err(error) => failures.push(format!("read_dir({bulk}) failed: {error}")),
    }
}

/// A unicode name must round-trip byte-for-byte through the listing.
async fn check_unicode_round_trip<B>(backend: &B, root: &VfsPath, failures: &mut Vec<String>)
where
    B: FixtureWriter + VfsBackend + ?Sized,
{
    if !seed_file(backend, root, UNICODE_NAME, UNICODE_CONTENT, failures).await {
        return;
    }

    match backend.read_dir(root).await {
        Ok(entries) => match entries.iter().find(|entry| entry.name == UNICODE_NAME) {
            Some(entry) => {
                if entry.kind != EntryKind::File {
                    failures.push(format!("read_dir({root}): '{UNICODE_NAME}' is not a file"));
                }
                if entry.hidden {
                    failures.push(format!(
                        "read_dir({root}): '{UNICODE_NAME}' must not be hidden"
                    ));
                }
                if entry.extension.as_deref() != Some("txt") {
                    let extension = &entry.extension;
                    failures.push(format!(
                        "read_dir({root}): '{UNICODE_NAME}' has extension {extension:?}, \
                         expected 'txt'"
                    ));
                }
                let size = UNICODE_CONTENT.len() as u64;
                if entry.size != size {
                    let actual = entry.size;
                    failures.push(format!(
                        "read_dir({root}): '{UNICODE_NAME}' has size {actual}, expected {size}"
                    ));
                }
            }
            None => failures.push(format!("read_dir({root}) is missing '{UNICODE_NAME}'")),
        },
        Err(error) => failures.push(format!(
            "read_dir({root}) failed after seeding unicode: {error}"
        )),
    }
}

/// Writes one fixture file and reports whether seeding succeeded.
async fn seed_file<B>(
    backend: &B,
    root: &VfsPath,
    name: &str,
    content: &[u8],
    failures: &mut Vec<String>,
) -> bool
where
    B: FixtureWriter + ?Sized,
{
    if let Err(error) = backend.write_file(root, name, content).await {
        failures.push(format!("could not write '{name}' in {root}: {error}"));
        return false;
    }
    true
}

/// Builds a child path without assuming anything about the backend's scheme.
///
/// `VfsPath::join` uses `/` for local paths and `!` for SAF paths, whose
/// opaque `content://` URIs already contain slashes.
fn join(parent: &VfsPath, name: &str) -> Result<VfsPath, VfsError> {
    parent.join(name)
}
