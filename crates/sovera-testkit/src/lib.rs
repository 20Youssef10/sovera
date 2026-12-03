// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Shared fixtures and fakes for SOVERA's test suites.
//!
//! This crate provides three VFS fakes and two contract suites:
//!
//! - [`MemoryVfs`] — an in-memory [`VfsBackend`](sovera_vfs::VfsBackend) with
//!   an implicit root, deterministic listings and metadata derived from the
//!   stored path. Use it for tests that must not touch the disk.
//! - [`ScriptedVfs`] — wraps a [`MemoryVfs`] and replays a [`Script`] of
//!   outcomes, so a test can inject a typed failure or a small delay into the
//!   next `read_dir` call without a mock framework.
//! - [`sample_tree`] — a real directory tree in a [`tempfile::TempDir`] for
//!   tests that need the local backend.
//!
//! [`conformance`] contains the backend conformance suite v1 and
//! [`write_conformance`] the write-contract suite v2.
//! [`assert_read_dir_contract`] returns human-readable failures instead of
//! panicking, so callers can attach backend-specific context to whichever
//! assertion eventually fails. The suite is written once and inherited by
//! every backend: a new backend is only considered supported once it passes
//! the same checks as [`LocalBackend`](sovera_vfs::LocalBackend).

#![forbid(unsafe_code)]

pub mod conformance;
mod memory;
mod scripted;
pub mod write_conformance;

pub use conformance::{FixtureWriter, assert_read_dir_contract, memory_fixture};
pub use memory::MemoryVfs;
pub use scripted::{Script, ScriptedVfs};
pub use write_conformance::assert_write_contract;

use std::fs;
use std::io;

/// Creates a small, deterministic directory tree for tests.
///
/// The tree contains:
///
/// - `alpha.txt` — `alpha`
/// - `beta.rs` — `fn main() {}`
/// - `nested/gamma.md` — `# gamma`
/// - `.hidden` — `hidden`
///
/// The caller owns the returned [`tempfile::TempDir`] and keeps it alive for as
/// long as the fixture is needed.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when the temporary directory or any of
/// its files cannot be created.
pub fn sample_tree() -> io::Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;

    fs::write(root.path().join("alpha.txt"), "alpha")?;
    fs::write(root.path().join("beta.rs"), "fn main() {}")?;

    let nested = root.path().join("nested");
    fs::create_dir(&nested)?;
    fs::write(nested.join("gamma.md"), "# gamma")?;

    fs::write(root.path().join(".hidden"), "hidden")?;

    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::sample_tree;
    use std::collections::BTreeSet;

    #[test]
    fn sample_tree_contains_the_expected_entries() {
        let tree = sample_tree().expect("build sample tree");
        let root = tree.path();

        let names: BTreeSet<String> = std::fs::read_dir(root)
            .expect("read fixture root")
            .map(|entry| {
                entry
                    .expect("read fixture entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();

        for expected in ["alpha.txt", "beta.rs", "nested", ".hidden"] {
            assert!(names.contains(expected), "missing {expected} in {names:?}");
        }

        assert_eq!(
            std::fs::read_to_string(root.join("alpha.txt")).expect("read alpha"),
            "alpha"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("nested").join("gamma.md")).expect("read gamma"),
            "# gamma"
        );
    }
}
