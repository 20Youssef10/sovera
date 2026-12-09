// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Mount guards: entry-name validation, bombs/entry-count limits and the
//! counting reader applied to every entry read (ADR-0017 D3).

use std::io::{self, Read};

use crate::ArchiveError;

/// Limits enforced at mount time and on every entry read.
///
/// The defaults are the ADR-0017 D3 values: at most 200,000 entries, and a
/// decompression bomb is refused when the total uncompressed size exceeds
/// both 100x the compressed size *and* 1 GiB in absolute terms (small highly
/// compressible archives stay mountable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Maximum number of entries (files, dirs and links) in one archive.
    pub max_entries: usize,
    /// Bomb ratio: uncompressed must exceed this multiple of compressed.
    pub max_ratio: u64,
    /// Bomb floor: the ratio test only applies above this many uncompressed
    /// bytes.
    pub bomb_min_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 200_000,
            max_ratio: 100,
            bomb_min_bytes: 1 << 30,
        }
    }
}

impl Limits {
    /// Refuses an archive with more than [`Limits::max_entries`] entries.
    pub fn check_entry_count(&self, count: usize) -> Result<(), ArchiveError> {
        if count > self.max_entries {
            return Err(ArchiveError::BombLimit(format!(
                "{count} entries exceeds the limit of {}",
                self.max_entries
            )));
        }
        Ok(())
    }

    /// Refuses a decompression bomb: uncompressed size above
    /// [`Limits::bomb_min_bytes`] *and* above [`Limits::max_ratio`] times the
    /// compressed size.
    pub fn check_bomb(&self, compressed: u64, uncompressed: u64) -> Result<(), ArchiveError> {
        if uncompressed <= self.bomb_min_bytes {
            return Ok(());
        }
        let exceeded_ratio =
            compressed == 0 || uncompressed > self.max_ratio.saturating_mul(compressed);
        if exceeded_ratio {
            return Err(ArchiveError::BombLimit(format!(
                "{uncompressed} uncompressed bytes from {compressed} compressed bytes \
                 exceeds {}x above {} bytes",
                self.max_ratio, self.bomb_min_bytes
            )));
        }
        Ok(())
    }
}

/// Validates a raw archive entry name before it is indexed.
///
/// Rejects empty names, NUL bytes, absolute paths (`/...`, `\...`), Windows
/// drive letters (`C:...`) and any `..` component when splitting on both `/`
/// and `\` (backslash traversal). Anything else is accepted; callers store
/// the normalised form from [`normalize_entry_name`].
pub fn validate_entry_name(name: &str) -> Result<(), ArchiveError> {
    if name.is_empty() {
        return Err(ArchiveError::UnsafeEntry("empty entry name".to_owned()));
    }
    if name.contains('\0') {
        return Err(ArchiveError::UnsafeEntry(format!(
            "entry name contains a NUL byte: {name:?}"
        )));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(ArchiveError::UnsafeEntry(format!(
            "absolute entry name: {name:?}"
        )));
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ArchiveError::UnsafeEntry(format!(
            "drive-letter entry name: {name:?}"
        )));
    }
    for component in name.split(['/', '\\']) {
        if component == ".." {
            return Err(ArchiveError::UnsafeEntry(format!(
                "entry name traverses upwards: {name:?}"
            )));
        }
    }
    Ok(())
}

/// Normalises an already-validated entry name for the index: backslashes
/// become `/`, empty and `.` components are dropped, and any trailing
/// separator (the directory marker) is removed — directory-ness is carried
/// by [`crate::ArchiveEntryKind`], not by the name.
pub fn normalize_entry_name(name: &str) -> String {
    name.split(['/', '\\'])
        .filter(|component| !component.is_empty() && *component != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// A reader that caps the bytes produced at the indexed entry size and
/// verifies the exact total on [`CountingReader::finish`].
///
/// Wrap every entry stream in one of these: production is capped at the
/// indexed size, one probe byte past the cap detects an over-producing
/// decoder, and [`CountingReader::finish`] reports any mismatch (short,
/// over-long, or both) as an error.
#[derive(Debug)]
pub struct CountingReader<R: Read> {
    inner: R,
    expected: u64,
    seen: u64,
    overproduced: bool,
}

impl<R: Read> CountingReader<R> {
    /// Wraps `inner`, allowing at most `expected` bytes through.
    pub fn new(inner: R, expected: u64) -> Self {
        Self {
            inner,
            expected,
            seen: 0,
            overproduced: false,
        }
    }

    /// Bytes produced so far.
    pub fn seen(&self) -> u64 {
        self.seen
    }

    /// The wrapped reader.
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// Verifies the produced total equals the indexed size.
    pub fn finish(&self) -> Result<(), ArchiveError> {
        if self.overproduced || self.seen != self.expected {
            return Err(ArchiveError::Io(format!(
                "entry size mismatch: index promised {} bytes, read {}{}",
                self.expected,
                self.seen,
                if self.overproduced { " (or more)" } else { "" }
            )));
        }
        Ok(())
    }
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.seen >= self.expected {
            if !self.overproduced {
                let mut probe = [0u8; 1];
                if self.inner.read(&mut probe)? > 0 {
                    self.overproduced = true;
                }
            }
            return Ok(0);
        }
        let remaining = self.expected - self.seen;
        let cap = usize::try_from(remaining).unwrap_or(usize::MAX);
        let cap = buf.len().min(cap);
        let n = self.inner.read(&mut buf[..cap])?;
        self.seen += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::{CountingReader, Limits, normalize_entry_name, validate_entry_name};
    use crate::ArchiveError;
    use std::io::Read;

    #[test]
    fn bomb_rule_requires_ratio_and_size() {
        let limits = Limits::default();
        // Small but highly compressible: allowed.
        limits.check_bomb(10, 500).expect("tiny archive");
        // Large but modest ratio: allowed.
        limits
            .check_bomb(1 << 30, (1 << 30) + (1 << 29))
            .expect("ratio 1.5");
        // Large and >100x: refused.
        assert!(matches!(
            limits.check_bomb(1024, 200 << 30),
            Err(ArchiveError::BombLimit(_))
        ));
        // Empty compressed stream expanding past the floor: refused.
        assert!(matches!(
            limits.check_bomb(0, (1 << 30) + 1),
            Err(ArchiveError::BombLimit(_))
        ));
        limits.check_entry_count(200_000).expect("at limit");
        assert!(matches!(
            limits.check_entry_count(200_001),
            Err(ArchiveError::BombLimit(_))
        ));
    }

    #[test]
    fn entry_name_validation_rejects_traversal_and_friends() {
        for bad in [
            "",
            "/etc/passwd",
            "\\windows\\system32",
            "C:\\evil.txt",
            "c:relative.txt",
            "../evil.txt",
            "a/../../evil.txt",
            "a\\..\\evil.txt",
            "bad\0name.txt",
        ] {
            assert!(
                matches!(validate_entry_name(bad), Err(ArchiveError::UnsafeEntry(_))),
                "{bad:?} must be rejected"
            );
        }
        for good in ["a.txt", "dir/sub/file.rs", ".hidden", "a..b.txt", "dir/"] {
            validate_entry_name(good).expect("valid name");
        }
    }

    #[test]
    fn normalize_collapses_separators_and_dots() {
        assert_eq!(normalize_entry_name("a/b/c.txt"), "a/b/c.txt");
        assert_eq!(normalize_entry_name("a\\b\\c.txt"), "a/b/c.txt");
        assert_eq!(normalize_entry_name("./a//b/"), "a/b");
        assert_eq!(normalize_entry_name("dir/"), "dir");
    }

    #[test]
    fn counting_reader_caps_and_verifies() {
        // Exact: passes finish.
        let mut reader = CountingReader::new(&b"hello"[..], 5);
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).expect("read");
        assert_eq!(buf, b"hello");
        reader.finish().expect("exact size");

        // Overproducing source: capped at the indexed size, finish refuses.
        let mut reader = CountingReader::new(&b"hello world"[..], 5);
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).expect("read");
        assert_eq!(buf, b"hello");
        assert_eq!(reader.seen(), 5);
        assert!(matches!(reader.finish(), Err(ArchiveError::Io(_))));

        // Short source: finish reports the mismatch.
        let mut reader = CountingReader::new(&b"hi"[..], 5);
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).expect("read");
        assert!(matches!(reader.finish(), Err(ArchiveError::Io(_))));
    }
}
