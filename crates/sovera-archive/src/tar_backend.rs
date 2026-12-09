// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Tar driver with gz/xz/zst/bz2 outer compression (ADR-0017 D3).
//!
//! Indexing is a sequential scan recording each entry's raw header offset;
//! compressed streams cannot be seeked, so `read_entry` re-scans from the
//! start to the matching path. That is the documented O(n) read path for tar
//! (ADR-0017 D2). Uncompressed tar could seek by offset, but one code path
//! for every codec keeps the semantics identical.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use tar::{Archive, Builder, EntryType, Header};

use crate::guard::{Limits, normalize_entry_name, validate_entry_name};
use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
use crate::write::WriteEntry;
use crate::{ArchiveError, ArchiveFormat, FormatDriver, read_capped};

/// Outer compression of a tar stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TarCodec {
    /// Plain tar.
    Plain,
    /// Gzip (`flate2`, rust backend).
    Gzip,
    /// XZ (`xz2`).
    Xz,
    /// Zstandard (`zstd`).
    Zstd,
    /// Bzip2 (`bzip2`).
    Bzip2,
}

impl TarCodec {
    fn label(&self) -> &'static str {
        match self {
            Self::Plain => "tar",
            Self::Gzip => "gzip",
            Self::Xz => "xz",
            Self::Zstd => "zstd",
            Self::Bzip2 => "bzip2",
        }
    }

    fn format(&self) -> ArchiveFormat {
        match self {
            Self::Plain => ArchiveFormat::Tar,
            Self::Gzip => ArchiveFormat::TarGzip,
            Self::Xz => ArchiveFormat::TarXz,
            Self::Zstd => ArchiveFormat::TarZstd,
            Self::Bzip2 => ArchiveFormat::TarBzip2,
        }
    }
}

/// Tar container driver for one outer codec.
pub(crate) struct TarDriver {
    codec: TarCodec,
}

impl TarDriver {
    /// The driver for a tar-family `format` (other formats fall back to plain).
    pub(crate) fn for_format(format: ArchiveFormat) -> Self {
        let codec = match format {
            ArchiveFormat::TarGzip => TarCodec::Gzip,
            ArchiveFormat::TarXz => TarCodec::Xz,
            ArchiveFormat::TarZstd => TarCodec::Zstd,
            ArchiveFormat::TarBzip2 => TarCodec::Bzip2,
            _ => TarCodec::Plain,
        };
        Self { codec }
    }

    fn reader(&self, source: &Path) -> Result<Box<dyn Read + Send>, ArchiveError> {
        let file = File::open(source)?;
        let reader: Box<dyn Read + Send> = match self.codec {
            TarCodec::Plain => Box::new(file),
            TarCodec::Gzip => Box::new(flate2::read::GzDecoder::new(file)),
            TarCodec::Xz => Box::new(xz2::read::XzDecoder::new(file)),
            TarCodec::Zstd => Box::new(zstd::stream::read::Decoder::new(file)?),
            TarCodec::Bzip2 => Box::new(bzip2::read::BzDecoder::new(file)),
        };
        Ok(reader)
    }
}

fn write_tar<W: Write>(writer: W, entries: &[WriteEntry]) -> Result<(), ArchiveError> {
    let mut builder = Builder::new(writer);
    for entry in entries {
        let mut header = Header::new_gnu();
        header.set_size(entry.data.len() as u64);
        header.set_mtime(0);
        if entry.is_dir {
            header.set_entry_type(EntryType::Directory);
        }
        let path = if entry.is_dir {
            format!("{}/", entry.name.trim_end_matches('/'))
        } else {
            entry.name.clone()
        };
        builder.append_data(&mut header, path, entry.data.as_slice())?;
    }
    builder.finish()?;
    builder.into_inner()?;
    Ok(())
}

impl FormatDriver for TarDriver {
    fn format(&self) -> ArchiveFormat {
        self.codec.format()
    }

    fn index(&self, source: &Path, limits: &Limits) -> Result<ArchiveIndex, ArchiveError> {
        let reader = self.reader(source)?;
        let mut archive = Archive::new(reader);
        let mut index = ArchiveIndex::new();
        for (count, entry) in archive.entries()?.enumerate() {
            limits.check_entry_count(count + 1)?;
            let entry = entry?;
            let raw_name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
            validate_entry_name(&raw_name)?;
            let kind = match entry.header().entry_type() {
                EntryType::Directory => ArchiveEntryKind::Dir,
                EntryType::Symlink | EntryType::Link => ArchiveEntryKind::Symlink,
                _ if raw_name.ends_with('/') => ArchiveEntryKind::Dir,
                _ => ArchiveEntryKind::File,
            };
            let modified = entry
                .header()
                .mtime()
                .ok()
                .filter(|mtime| *mtime > 0)
                .map(|mtime| mtime as i64);
            index.insert(ArchiveEntry {
                inner: normalize_entry_name(&raw_name),
                kind,
                size: entry.size(),
                modified,
                codec: self.codec.label().to_owned(),
                offset: entry.raw_header_position(),
                read_only: false,
            });
        }
        Ok(index)
    }

    fn read_entry(&self, source: &Path, entry: &ArchiveEntry) -> Result<Vec<u8>, ArchiveError> {
        let reader = self.reader(source)?;
        let mut archive = Archive::new(reader);
        for candidate in archive.entries()? {
            let mut candidate = candidate?;
            let raw_name = String::from_utf8_lossy(&candidate.path_bytes()).into_owned();
            if normalize_entry_name(&raw_name) == entry.inner {
                return read_capped(&mut candidate, entry.size);
            }
        }
        Err(ArchiveError::NotFound(entry.inner.clone()))
    }

    fn write_archive(&self, dest: &Path, entries: &[WriteEntry]) -> Result<(), ArchiveError> {
        let file = File::create(dest)?;
        match self.codec {
            TarCodec::Plain => write_tar(file, entries)?,
            TarCodec::Gzip => {
                let mut encoder =
                    flate2::write::GzEncoder::new(file, flate2::Compression::default());
                write_tar(&mut encoder, entries)?;
                encoder.finish()?;
            }
            TarCodec::Xz => {
                let mut encoder = xz2::write::XzEncoder::new(file, 6);
                write_tar(&mut encoder, entries)?;
                encoder
                    .finish()
                    .map_err(|e| ArchiveError::Io(e.to_string()))?;
            }
            TarCodec::Zstd => {
                let mut encoder = zstd::stream::write::Encoder::new(file, 3)?;
                write_tar(&mut encoder, entries)?;
                encoder.finish()?;
            }
            TarCodec::Bzip2 => {
                let mut encoder = bzip2::write::BzEncoder::new(file, bzip2::Compression::default());
                write_tar(&mut encoder, entries)?;
                encoder
                    .finish()
                    .map_err(|e| ArchiveError::Io(e.to_string()))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{TarCodec, TarDriver};
    use crate::guard::Limits;
    use crate::index::ArchiveEntryKind;
    use crate::write::WriteEntry;
    use crate::{ArchiveError, FormatDriver};

    fn round_trip(codec: TarCodec, extension: &str) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(format!("sample.{extension}"));
        let driver = TarDriver { codec };
        let entries = vec![
            WriteEntry {
                name: "a.txt".into(),
                data: b"alpha".to_vec(),
                is_dir: false,
            },
            WriteEntry {
                name: "x/y.bin".into(),
                data: vec![7u8; 5000],
                is_dir: false,
            },
            WriteEntry {
                name: "x".into(),
                data: Vec::new(),
                is_dir: true,
            },
        ];
        driver.write_archive(&path, &entries).expect("write tar");

        let index = driver.index(&path, &Limits::default()).expect("index tar");
        assert_eq!(index.entries.len(), 3, "codec {codec:?}");
        let y = index.lookup("x/y.bin").expect("y entry");
        assert_eq!(y.kind, ArchiveEntryKind::File);
        assert_eq!(
            driver.read_entry(&path, y).expect("read y"),
            vec![7u8; 5000]
        );
        let a = index.lookup("a.txt").expect("a entry");
        assert_eq!(driver.read_entry(&path, a).expect("read a"), b"alpha");
    }

    #[test]
    fn tar_codecs_round_trip() {
        round_trip(TarCodec::Plain, "tar");
        round_trip(TarCodec::Gzip, "tar.gz");
        round_trip(TarCodec::Xz, "tar.xz");
        round_trip(TarCodec::Zstd, "tar.zst");
        round_trip(TarCodec::Bzip2, "tar.bz2");
    }

    #[test]
    fn tar_index_rejects_traversal_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("evil.tar");
        // tar::Builder refuses `..` paths at craft time, so build the
        // malicious archive by hand: one 512-byte ustar header block for
        // "../evil.txt" (checksum field counted as spaces, then stored as
        // six octal digits + NUL + space), the 4 data bytes padded to a
        // full block, and the two terminating zero blocks.
        let mut header = [0u8; 512];
        header[0..11].copy_from_slice(b"../evil.txt");
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(b"00000000004\0");
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].fill(b' ');
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u64 = header.iter().map(|&byte| u64::from(byte)).sum();
        let chksum = format!("{sum:06o}");
        header[148..154].copy_from_slice(chksum.as_bytes());
        header[154] = 0;
        header[155] = b' ';
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(b"evil");
        bytes.resize(1024, 0);
        bytes.extend_from_slice(&[0u8; 1024]);
        std::fs::write(&path, bytes).expect("write crafted tar");

        let driver = TarDriver {
            codec: TarCodec::Plain,
        };
        match driver.index(&path, &Limits::default()) {
            Err(ArchiveError::UnsafeEntry(_)) => {}
            other => panic!(
                "expected UnsafeEntry, got {other:?} (path: {})",
                path.display()
            ),
        }
    }
}
