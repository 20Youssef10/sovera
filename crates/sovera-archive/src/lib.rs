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
//! Rewriting needs free space at least the size of the source
//! ([`ArchiveError::NoSpace`]).
//!
//! Every entry read is counted through [`guard::CountingReader`] and must
//! produce exactly the indexed size. Mounts refuse unsafe entry names
//! (absolute, `..`, drive letters, NUL, backslash traversal), more than
//! [`guard::Limits::max_entries`] entries, and decompression bombs
//! (uncompressed > 100x compressed *and* > 1 GiB).
//!
//! Reading an entry buffers it fully in memory before handing back a cursor;
//! that is the deliberate M5 tradeoff (no streaming pipe out of the blocking
//! pool) and is documented on [`ArchiveBackend`].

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

use std::io::Read;
use std::path::Path;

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
    fn read_entry(&self, source: &Path, entry: &IndexEntryView) -> Result<Vec<u8>, ArchiveError>;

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

/// Reads `reader` to the end, capped at exactly `expected` bytes.
///
/// Any shortfall or surplus is an error (ADR-0017 D3: every read counted via
/// [`CountingReader`], size mismatch = error).
pub(crate) fn read_capped(reader: impl Read, expected: u64) -> Result<Vec<u8>, ArchiveError> {
    let mut counting = CountingReader::new(reader, expected);
    let mut bytes = Vec::new();
    counting.read_to_end(&mut bytes)?;
    counting.finish()?;
    Ok(bytes)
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
    use super::{ArchiveFormat, civil_to_unix, oid_from_bytes};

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
