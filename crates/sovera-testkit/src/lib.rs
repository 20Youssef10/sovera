// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Shared fixtures for SOVERA's test suites.
//!
//! Everything here materialises real files in a temporary directory, so tests
//! exercise the local backend instead of a hand-rolled stub. The directory is
//! removed when the returned [`tempfile::TempDir`] is dropped.

#![forbid(unsafe_code)]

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
