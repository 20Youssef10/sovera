// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Archive formats mounted as a SOVERA VFS backend (ADR-0017 D1/D2/D3).
//!
//! Mounting an archive indexes it once (off the async runtime, on the
//! blocking pool) and serves entries under the `sovera://archive/<oid>/...`
//! scheme declared in `sovera-vfs`. A mount id is the first 32 hex chars of a
//! SHA-256 (of the canonical source path for top-level mounts, of
//! `parent_oid ‖ inner` for nested ones, depth at most 3).
//!
//! Supported formats: zip (read, zip64 included; create/repack on write),
//! tar with gz/xz/zst/bz2 compression (read/create/repack), 7z (read/create,
//! LZMA2), rar (read-only, behind the opt-in `rar` feature) and ISO9660 with
//! Rock Ridge names (read-only, a minimal in-tree reader). Encrypted entries
//! are refused with [`ArchiveError::Encrypted`].
//!
//! Writes are journaled repacks, never in-place edits: new data lands in a
//! `*.sovera-tmp-<oid>-<pid>-<n>` sibling of the source, the replacement
//! archive is fsynced (file and parent directory) and rename-swapped over
//! the source, and the index is rebuilt. A crash therefore leaves either the
//! old archive intact or an orphan temp file that the next mount cleans up.
//! Rewriting needs free space at least the size of the source beside it;
//! short space surfaces as [`ArchiveError::NoSpace`] during the rewrite
//! (available bytes are not pre-verified — see [`crate::write`]).
//!
//! Every entry read is counted through [`guard::CountingReader`] and must
//! produce exactly the indexed size. Mounts refuse unsafe entry names
//! (absolute, `..`, drive letters, NUL, backslash traversal), more than
//! [`guard::Limits::max_entries`] entries, an entry claiming more than
//! [`guard::Limits::max_entry_bytes`], a total uncompressed size over
//! [`guard::Limits::max_total_uncompressed_bytes`], and — above
//! [`guard::Limits::bomb_min_bytes`] uncompressed — a total over
//! [`guard::Limits::max_ratio`]x the compressed size. Those thresholds
//! are independent: any one breach refuses the mount (audit H3).
//!
//! `open_read` streams entries where the driver can produce a blocking
//! byte stream (zip, tar, iso) through a bounded producer channel; it
//! never buffers the whole entry. Drivers whose libraries only expose a
//! whole-entry read (7z, RAR) and the internal copy/rename/repack paths,
//! whose write API takes whole entries, buffer instead — capped at
//! [`guard::Limits::max_buffered_entry_bytes`] (or the per-entry cap for
//! repack) with the limit enforced during accumulation and refused
//! before any allocation sized by the header. Duplicate entry names
//! resolve last-wins in the index, and every reader reads the winning
//! occurrence by its recorded locator (zip/7z/rar index, tar header
//! offset, iso extent offset), never the first name match.

#![forbid(unsafe_code)]

pub mod backend;
pub mod guard;
pub mod index;
pub mod iso_backend;
pub mod mount;
pub mod rar_backend;
pub mod sevenz_backend;
pub mod tar_backend;
pub mod write;
pub mod zip_backend;

pub use backend::ArchiveBackend;
pub use guard::Limits;
pub use index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
pub use mount::{ArchiveMount, ArchiveRegistry};

use std::io::{self, Read};
use std::path::Path;
use std::sync::mpsc::Receiver;

use sha2::{Digest, Sha256};
use sovera_vfs::VfsError;

use crate::guard::CountingReader;
use crate::index::ArchiveEntry as IndexEntryView;
use crate::write::WriteEntry;

/// Errors produced by archive mounting, indexing, reading and repacking.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// Nested archive depth would exceed 3 (ADR-0017 D2).
    #[error("archive nesting depth exceeded (maximum 3)")]
    DepthExceeded,
    /// An entry name is absolute, traverses upwards, or is otherwise unsafe.
    #[error("unsafe archive entry: {0}")]
    UnsafeEntry(String),
    /// Entry-count or decompression-bomb limits refused the archive.
    #[error("archive bomb limit exceeded: {0}")]
    BombLimit(String),
    /// An entry (or the whole archive) is encrypted; encrypted archives are
    /// out of scope for M5.
    #[error("encrypted archive entries are not supported")]
    Encrypted,
    /// The format, codec or feature is not available in this build.
    #[error("unsupported archive format: {0}")]
    UnsupportedFormat(String),
    /// Not enough free space beside the source for a journaled repack.
    #[error("insufficient free space for archive rewrite")]
    NoSpace,
    /// The named entry does not exist in the archive.
    #[error("archive entry not found: {0}")]
    NotFound(String),
    /// Any other I/O failure, with a human-readable description.
    #[error("archive I/O error: {0}")]
    Io(String),
}

impl From<std::io::Error> for ArchiveError {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => ArchiveError::NotFound(error.to_string()),
            std::io::ErrorKind::StorageFull => ArchiveError::NoSpace,
            _ => ArchiveError::Io(error.to_string()),
        }
    }
}

impl From<ArchiveError> for VfsError {
    fn from(error: ArchiveError) -> Self {
        match error {
            ArchiveError::DepthExceeded => {
                VfsError::InvalidPath("archive nesting depth exceeded (maximum 3)".to_owned())
            }
            ArchiveError::UnsafeEntry(name) => VfsError::InvalidPath(name),
            ArchiveError::BombLimit(detail) => VfsError::Io(format!("archive limit: {detail}")),
            ArchiveError::Encrypted => {
                VfsError::Unsupported("encrypted archive entries are not supported".to_owned())
            }
            ArchiveError::UnsupportedFormat(detail) => VfsError::Unsupported(detail),
            ArchiveError::NoSpace => {
                VfsError::Io("insufficient free space for archive rewrite".to_owned())
            }
            ArchiveError::NotFound(name) => VfsError::NotFound(name),
            ArchiveError::Io(detail) => VfsError::Io(detail),
        }
    }
}

/// An archive container format recognised by [`ArchiveRegistry::mount`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    /// ZIP (including zip64 on read).
    Zip,
    /// Uncompressed tar.
    Tar,
    /// Gzip-compressed tar.
    TarGzip,
    /// XZ-compressed tar.
    TarXz,
    /// Zstandard-compressed tar.
    TarZstd,
    /// Bzip2-compressed tar.
    TarBzip2,
    /// 7z (LZMA2 compression on write).
    SevenZ,
    /// RAR (read-only; requires the `rar` feature).
    Rar,
    /// ISO9660 with Rock Ridge names (read-only).
    Iso,
}

impl ArchiveFormat {
    /// Stable lowercase label used in diagnostics and mount metadata.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGzip => "tar.gz",
            Self::TarXz => "tar.xz",
            Self::TarZstd => "tar.zst",
            Self::TarBzip2 => "tar.bz2",
            Self::SevenZ => "7z",
            Self::Rar => "rar",
            Self::Iso => "iso",
        }
    }

    /// Whether entries of this format can be created/repacked (ADR-0017 D3).
    pub fn writable(&self) -> bool {
        matches!(
            self,
            Self::Zip
                | Self::Tar
                | Self::TarGzip
                | Self::TarXz
                | Self::TarZstd
                | Self::TarBzip2
                | Self::SevenZ
        )
    }
}

/// Internal per-format driver. Implementations are synchronous and are always
/// called from the blocking pool; they never touch the async runtime.
pub(crate) trait FormatDriver: Send + Sync {
    /// The format this driver handles.
    fn format(&self) -> ArchiveFormat;

    /// Indexes `source`, validating every entry name against `limits`.
    ///
    /// On error the whole mount fails: unsafe names, encrypted entries and
    /// limit breaches are never indexed partially.
    fn index(&self, source: &Path, limits: &Limits) -> Result<ArchiveIndex, ArchiveError>;

    /// Reads one indexed file entry fully into memory, counted against the
    /// indexed size so a size mismatch is an error.
    ///
    /// `max_bytes` bounds the accumulation: an entry whose indexed size
    /// exceeds it is refused with [`ArchiveError::BombLimit`] before any
    /// bytes are read (drivers must not allocate from the header-claimed
    /// size), and a decoder producing more than the indexed size is an
    /// error. The entry read is the occurrence recorded in the index
    /// (identified by [`IndexEntryView::offset`]), which for duplicate
    /// names is the last occurrence.
    fn read_entry(
        &self,
        source: &Path,
        entry: &IndexEntryView,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ArchiveError>;

    /// Opens a blocking streaming reader over one indexed entry's
    /// *uncompressed* bytes, counted against the indexed size.
    ///
    /// The default serves entries whose driver library exposes only a
    /// whole-entry read (7z, RAR): it buffers via
    /// [`FormatDriver::read_entry`] capped at the indexed size and
    /// returns a cursor. Such drivers must report
    /// [`FormatDriver::supports_streaming_read`] as `false` so callers
    /// apply the buffered-read cap instead of treating the cursor as a
    /// stream. Streaming drivers (zip, tar, iso) override this and
    /// produce bytes chunk by chunk. The returned reader must error
    /// (not silently end) when the produced total differs from the
    /// indexed size.
    fn open_entry_read(
        &self,
        source: &Path,
        entry: &IndexEntryView,
    ) -> Result<Box<dyn Read + Send>, ArchiveError> {
        let bytes = self.read_entry(source, entry, entry.size)?;
        Ok(Box::new(std::io::Cursor::new(bytes)))
    }

    /// Whether [`FormatDriver::open_entry_read`] truly streams instead
    /// of buffering the whole entry.
    fn supports_streaming_read(&self) -> bool {
        false
    }

    /// Writes a complete new archive to `dest` from `entries`.
    ///
    /// Directory entries carry `is_dir` and no data. The default refuses:
    /// read-only formats (rar, iso) never override this.
    fn write_archive(&self, _dest: &Path, _entries: &[WriteEntry]) -> Result<(), ArchiveError> {
        Err(ArchiveError::UnsupportedFormat(format!(
            "{} archives are read-only",
            self.format().as_str()
        )))
    }
}

/// Returns the driver for `format`.
pub(crate) fn driver_for(format: ArchiveFormat) -> Box<dyn FormatDriver> {
    use crate::iso_backend::IsoDriver;
    use crate::sevenz_backend::SevenZDriver;
    use crate::tar_backend::TarDriver;
    use crate::zip_backend::ZipDriver;

    match format {
        ArchiveFormat::Zip => Box::new(ZipDriver),
        ArchiveFormat::Tar
        | ArchiveFormat::TarGzip
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZstd
        | ArchiveFormat::TarBzip2 => Box::new(TarDriver::for_format(format)),
        ArchiveFormat::SevenZ => Box::new(SevenZDriver),
        ArchiveFormat::Rar => Box::new(crate::rar_backend::RarDriver),
        ArchiveFormat::Iso => Box::new(IsoDriver),
    }
}

/// First 32 hex chars (16 bytes) of the SHA-256 of `bytes`: the mount-id form.
pub(crate) fn oid_from_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut oid = String::with_capacity(32);
    for byte in &digest[..16] {
        oid.push_str(&format!("{byte:02x}"));
    }
    oid
}

/// Reads `reader` to the end, capped at exactly `expected` bytes and at
/// most `max_bytes` accumulated bytes.
///
/// The `max_bytes` refusal happens *before* anything is read or
/// allocated from the (attacker-controlled) `expected` size, and the
/// accumulation itself is chunk-bounded through [`CountingReader`], so
/// an over-producing decoder can never grow the buffer past `max_bytes`
/// (audit H3/M-8). Any shortfall or surplus against `expected` is an
/// error (ADR-0017 D3: size mismatch = error).
pub(crate) fn read_capped_limited(
    reader: impl Read,
    expected: u64,
    max_bytes: u64,
) -> Result<Vec<u8>, ArchiveError> {
    if expected > max_bytes {
        return Err(ArchiveError::BombLimit(format!(
            "entry of {expected} bytes exceeds the buffered-read limit of {max_bytes} bytes"
        )));
    }
    let mut counting = CountingReader::new(reader, expected);
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        // CountingReader caps production at `expected` (<= max_bytes),
        // so this accumulation is bounded by max_bytes throughout.
        let n = counting.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    counting.finish()?;
    Ok(bytes)
}

/// Bounded producer channel pair for [`ChannelReader`]: the producer
/// thread sends chunks (or a terminal error), the reader receives them.
pub(crate) type ChunkChannel = (
    std::sync::mpsc::SyncSender<io::Result<Vec<u8>>>,
    Receiver<io::Result<Vec<u8>>>,
);

/// A blocking [`Read`] fed by a producer thread over a bounded channel.
///
/// Drivers whose entry streams borrow their archive (zip `ZipFile`, tar
/// `Entry`) cannot hand back an owned reader directly; instead a
/// producer thread owns the archive and stream together, sends chunks
/// of at most 32 KiB over a bounded channel, and this reader serves
/// them. Dropping the reader ends the producer at its next send. An
/// error item from the producer surfaces as this reader's `Err`.
pub(crate) struct ChannelReader {
    receiver: Receiver<io::Result<Vec<u8>>>,
    current: Vec<u8>,
    position: usize,
}

impl ChannelReader {
    /// Builds a reader over `receiver` (chunks are served in order).
    pub(crate) fn new(receiver: Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            receiver,
            current: Vec::new(),
            position: 0,
        }
    }

    /// The bounded channel pair for a producer thread (capacity 4
    /// chunks, so the producer is at most ~128 KiB ahead of the reader).
    pub(crate) fn channel() -> ChunkChannel {
        std::sync::mpsc::sync_channel(4)
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.position >= self.current.len() {
            match self.receiver.recv() {
                Ok(Ok(chunk)) => {
                    self.current = chunk;
                    self.position = 0;
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => return Ok(0),
            }
        }
        let available = &self.current[self.position..];
        let n = buf.len().min(available.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.position += n;
        Ok(n)
    }
}

/// Days-from-civil (Howard Hinnant's algorithm) converted to Unix seconds.
///
/// Used for DOS zip timestamps and ISO9660 record dates so this crate needs
/// no date/time dependency of its own. Out-of-range fields are not validated;
/// callers only feed values decoded from archive headers.
pub(crate) fn civil_to_unix(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
) -> i64 {
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = if shifted_year >= 0 {
        shifted_year
    } else {
        shifted_year - 399
    } / 400;
    let year_of_era = shifted_year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    days * 86_400 + hour * 3_600 + minute * 60 + second
}

#[cfg(test)]
mod tests {
    use super::{ArchiveError, ArchiveFormat, civil_to_unix, oid_from_bytes, read_capped_limited};

    #[test]
    fn oid_is_32_lowercase_hex_chars() {
        let oid = oid_from_bytes(b"sovera");
        assert_eq!(oid.len(), 32);
        assert!(
            oid.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(oid, oid_from_bytes(b"other"));
    }

    #[test]
    fn civil_conversion_matches_known_epochs() {
        assert_eq!(civil_to_unix(1970, 1, 1, 0, 0, 0), 0);
        assert_eq!(civil_to_unix(1980, 1, 1, 0, 0, 0), 315_532_800);
        assert_eq!(civil_to_unix(2024, 1, 1, 12, 30, 15), 1_704_112_215);
    }

    #[test]
    fn capped_read_refuses_before_buffering_past_the_limit() {
        // Indexed size over the buffered limit: refused up front.
        assert!(matches!(
            read_capped_limited(&b"hello"[..], 5, 4),
            Err(ArchiveError::BombLimit(_))
        ));
        // At the limit: served exactly.
        assert_eq!(
            read_capped_limited(&b"hello"[..], 5, 5).expect("at limit"),
            b"hello"
        );
        // Over-producing decoder: counted mismatch, not a silent grow.
        assert!(matches!(
            read_capped_limited(&b"hello!"[..], 5, 64),
            Err(ArchiveError::Io(_))
        ));
        // Short decoder: counted mismatch.
        assert!(matches!(
            read_capped_limited(&b"hi"[..], 5, 64),
            Err(ArchiveError::Io(_))
        ));
    }

    #[test]
    fn writable_formats_match_adr_d3() {
        for format in [
            ArchiveFormat::Zip,
            ArchiveFormat::Tar,
            ArchiveFormat::TarGzip,
            ArchiveFormat::TarXz,
            ArchiveFormat::TarZstd,
            ArchiveFormat::TarBzip2,
            ArchiveFormat::SevenZ,
        ] {
            assert!(format.writable(), "{format:?} must be writable");
        }
        assert!(!ArchiveFormat::Rar.writable());
        assert!(!ArchiveFormat::Iso.writable());
    }
}
