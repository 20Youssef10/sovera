// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Mount guards: entry-name validation, bombs/entry-count limits and the
//! counting reader applied to every entry read (ADR-0017 D3).

use std::io::{self, Read};

use crate::ArchiveError;

/// Limits enforced at mount time and on every entry read.
///
/// The defaults are separate thresholds, applied independently (audit
/// H3/M-8): at most 200,000 entries; a single entry may claim at most
/// 1 GiB uncompressed; the whole archive may claim at most 4 GiB
/// uncompressed in total, whatever its ratio; and above a modest floor
/// of 16 MiB uncompressed the total must not exceed 100x the compressed
/// size (small highly compressible archives stay mountable). Reads that
/// an API forces into memory are additionally capped at 64 MiB buffered
/// per entry; larger entries are refused with
/// [`ArchiveError::BombLimit`] instead of being buffered, unless the
/// driver can stream them (zip/tar/iso).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Maximum number of entries (files, dirs and links) in one archive.
    pub max_entries: usize,
    /// Bomb ratio: above [`Limits::bomb_min_bytes`] uncompressed bytes,
    /// the total must not exceed this multiple of the compressed size.
    pub max_ratio: u64,
    /// Ratio floor: the ratio test only applies above this many
    /// uncompressed bytes. (Retained field name; the former 1 GiB
    /// conjunction with the ratio test is gone — the absolute caps
    /// below apply at every size.)
    pub bomb_min_bytes: u64,
    /// Absolute cap on the total uncompressed size of all file entries,
    /// independent of ratio.
    pub max_total_uncompressed_bytes: u64,
    /// Absolute cap on one entry's uncompressed size, enforced at index
    /// time before any entry bytes are read.
    pub max_entry_bytes: u64,
    /// Cap for reads that must buffer a whole entry in memory (7z/rar
    /// streams, in-archive copies/renames, nested materialisation).
    pub max_buffered_entry_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 200_000,
            max_ratio: 100,
            bomb_min_bytes: 16 << 20,
            max_total_uncompressed_bytes: 4 << 30,
            max_entry_bytes: 1 << 30,
            max_buffered_entry_bytes: 64 << 20,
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

    /// Refuses a total uncompressed size above
    /// [`Limits::max_total_uncompressed_bytes`], whatever the ratio.
    pub fn check_total_uncompressed(&self, total: u64) -> Result<(), ArchiveError> {
        if total > self.max_total_uncompressed_bytes {
            return Err(ArchiveError::BombLimit(format!(
                "{total} uncompressed bytes exceeds the total limit of {} bytes",
                self.max_total_uncompressed_bytes
            )));
        }
        Ok(())
    }

    /// Refuses one entry claiming more than [`Limits::max_entry_bytes`]
    /// uncompressed bytes. Enforced per entry at index time, before any
    /// entry bytes are read.
    pub fn check_entry_size(&self, size: u64) -> Result<(), ArchiveError> {
        if size > self.max_entry_bytes {
            return Err(ArchiveError::BombLimit(format!(
                "entry of {size} uncompressed bytes exceeds the per-entry limit of {} bytes",
                self.max_entry_bytes
            )));
        }
        Ok(())
    }

    /// Refuses an entry larger than [`Limits::max_buffered_entry_bytes`]
    /// for a read path that must buffer the whole entry in memory.
    /// Checked before the read starts, and again during accumulation by
    /// `read_capped_limited`.
    pub fn check_buffered_size(&self, size: u64) -> Result<(), ArchiveError> {
        if size > self.max_buffered_entry_bytes {
            return Err(ArchiveError::BombLimit(format!(
                "entry of {size} bytes exceeds the buffered-read limit of {} bytes",
                self.max_buffered_entry_bytes
            )));
        }
        Ok(())
    }

    /// Refuses a decompression bomb under separate thresholds: the
    /// total uncompressed size must stay under
    /// [`Limits::max_total_uncompressed_bytes`] at any ratio, and above
    /// [`Limits::bomb_min_bytes`] it must also stay within
    /// [`Limits::max_ratio`] times the compressed size. Either breach
    /// alone refuses the archive (the former rule required both a
    /// \>1 GiB total *and* a >100x ratio, so realistic bombs at e.g.
    /// 900 MiB from a 1 KiB file, or ~2 GiB at just under 100x, mounted
    /// freely and were only refused once buffered).
    pub fn check_bomb(&self, compressed: u64, uncompressed: u64) -> Result<(), ArchiveError> {
        self.check_total_uncompressed(uncompressed)?;
        if uncompressed <= self.bomb_min_bytes {
            return Ok(());
        }
        let exceeded_ratio =
            compressed == 0 || uncompressed > self.max_ratio.saturating_mul(compressed);
        if exceeded_ratio {
            return Err(ArchiveError::BombLimit(format!(
                "{uncompressed} uncompressed bytes from {compressed} compressed bytes \
                 exceeds {}x ratio above {} bytes",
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

/// A streaming reader that verifies the [`CountingReader`] total at EOF
/// and converts a mismatch into a read error instead of a clean EOF, so
/// streamed entry reads fail mid-read rather than silently truncating.
#[derive(Debug)]
pub struct VerifiedReader<R: Read> {
    inner: CountingReader<R>,
    finished: bool,
}

impl<R: Read> VerifiedReader<R> {
    /// Wraps `inner`, expecting exactly `expected` bytes from it.
    pub fn new(inner: R, expected: u64) -> Self {
        Self {
            inner: CountingReader::new(inner, expected),
            finished: false,
        }
    }

    /// Bytes produced so far.
    pub fn seen(&self) -> u64 {
        self.inner.seen()
    }
}

impl<R: Read> Read for VerifiedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        let n = self.inner.read(buf)?;
        if n == 0 {
            self.finished = true;
            self.inner
                .finish()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CountingReader, Limits, VerifiedReader, normalize_entry_name, validate_entry_name,
    };
    use crate::ArchiveError;
    use std::io::Read;

    #[test]
    fn bomb_thresholds_are_separate_and_trip_on_realistic_bombs() {
        let limits = Limits::default();
        // Small but highly compressible: allowed (below the ratio floor).
        limits.check_bomb(10, 500).expect("tiny archive");
        // Large but modest ratio and under the total cap: allowed.
        limits
            .check_bomb(1 << 30, (1 << 30) + (1 << 29))
            .expect("ratio 1.5");
        // ~900 MiB from a 1 KiB file: the former >1 GiB conjunction
        // allowed this; the ratio test above its 16 MiB floor refuses it.
        assert!(matches!(
            limits.check_bomb(1024, 900 << 20),
            Err(ArchiveError::BombLimit(_))
        ));
        // Huge and >100x: refused.
        assert!(matches!(
            limits.check_bomb(1024, 200 << 30),
            Err(ArchiveError::BombLimit(_))
        ));
        // Empty compressed stream expanding past the floor: refused.
        assert!(matches!(
            limits.check_bomb(0, (1 << 30) + 1),
            Err(ArchiveError::BombLimit(_))
        ));
        // Low ratio but over the absolute total cap: refused on the
        // total threshold alone, before any ratio reasoning.
        assert!(matches!(
            limits.check_bomb(5 << 30, 5 << 30),
            Err(ArchiveError::BombLimit(_))
        ));
        limits.check_entry_count(200_000).expect("at limit");
        assert!(matches!(
            limits.check_entry_count(200_001),
            Err(ArchiveError::BombLimit(_))
        ));
        // Per-entry and buffered caps are independent thresholds.
        limits
            .check_entry_size(1 << 30)
            .expect("at per-entry limit");
        assert!(matches!(
            limits.check_entry_size((1 << 30) + 1),
            Err(ArchiveError::BombLimit(_))
        ));
        limits
            .check_buffered_size(64 << 20)
            .expect("at buffered limit");
        assert!(matches!(
            limits.check_buffered_size((64 << 20) + 1),
            Err(ArchiveError::BombLimit(_))
        ));
        assert!(matches!(
            limits.check_total_uncompressed((4 << 30) + 1),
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

    #[test]
    fn verified_reader_reports_mismatch_as_read_error() {
        // Exact: clean EOF.
        let mut reader = VerifiedReader::new(&b"hello"[..], 5);
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).expect("exact read");
        assert_eq!(buf, b"hello");
        // Short: the read that reaches EOF errors instead of ending.
        let mut reader = VerifiedReader::new(&b"hi"[..], 5);
        let mut buf = Vec::new();
        assert!(reader.read_to_end(&mut buf).is_err());
        // Overproducing: capped at the expected size, then errors.
        let mut reader = VerifiedReader::new(&b"hello world"[..], 5);
        let mut buf = Vec::new();
        assert!(reader.read_to_end(&mut buf).is_err());
        assert_eq!(buf, b"hello");
    }
}
