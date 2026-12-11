// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Tar driver with gz/xz/zst/bz2 outer compression (ADR-0017 D3).
//!
//! Indexing is a sequential scan recording each entry's raw header offset;
//! compressed streams cannot be seeked, so reads re-scan from the start
//! to the recorded header offset. That is the documented O(n) read path
//! for tar (ADR-0017 D2). Matching by offset (not name) is what makes
//! duplicate names read the index-winning last occurrence. Uncompressed
//! tar could seek by offset, but one code path for every codec keeps the
//! semantics identical. Entry names must be valid UTF-8: lossy decoding
//! can collapse distinct names onto one index entry, so non-UTF-8 names
//! refuse the mount with [`ArchiveError::UnsafeEntry`].
//!
//! Repacks preserve per-entry mtime and POSIX mode from the indexed
//! headers, and symlink/hardlink entries are rewritten as link records
//! when their target was recorded as UTF-8 at index time; a link whose
//! target was not valid UTF-8 falls back to a regular file carrying its
//! recorded (empty) bytes, as before (audit M-23).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::mpsc::SyncSender;

use tar::{Archive, Builder, EntryType, Header};

use crate::guard::{CountingReader, Limits, normalize_entry_name, validate_entry_name};
use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
use crate::write::WriteEntry;
use crate::{ArchiveError, ArchiveFormat, ChannelReader, FormatDriver, read_capped_limited};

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
            // MultiGzDecoder decodes concatenated members; a plain
            // GzDecoder reads only the first and can silently truncate
            // multi-member .tar.gz files (audit M-26).
            TarCodec::Gzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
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
        // Restore the recorded mtime/mode where the source entry carried
        // them; unknown entries keep the previous defaults (mtime 0,
        // header-default mode) rather than inventing values (audit M-23).
        header.set_mtime(
            entry
                .modified
                .filter(|mtime| *mtime > 0)
                .map_or(0, |mtime| mtime as u64),
        );
        if let Some(mode) = entry.mode {
            header.set_mode(mode & 0o7777);
        }
        if entry.is_dir {
            header.set_size(0);
            header.set_entry_type(EntryType::Directory);
            let path = format!("{}/", entry.name.trim_end_matches('/'));
            builder.append_data(&mut header, path, io::empty())?;
        } else if let Some(target) = &entry.link_target {
            header.set_size(0);
            header.set_entry_type(if entry.link_is_hard {
                EntryType::Link
            } else {
                EntryType::Symlink
            });
            header.set_link_name(target.as_str())?;
            builder.append_data(&mut header, entry.name.clone(), io::empty())?;
        } else {
            header.set_size(entry.data.len() as u64);
            builder.append_data(&mut header, entry.name.clone(), entry.data.as_slice())?;
        }
    }
    builder.finish()?;
    builder.into_inner()?;
    Ok(())
}

/// Producer thread body for [`FormatDriver::open_entry_read`]: scans to
/// the recorded header offset (the last occurrence for duplicate names),
/// then sends counted chunks. Stops quietly if the consumer goes away.
fn produce_tar_entry(
    codec: TarCodec,
    source: &Path,
    entry: &ArchiveEntry,
    tx: &SyncSender<io::Result<Vec<u8>>>,
) -> Result<(), ArchiveError> {
    use std::io::Read as _;
    let driver = TarDriver { codec };
    let reader = driver.reader(source)?;
    let mut archive = Archive::new(reader);
    for candidate in archive.entries()? {
        let mut candidate = candidate?;
        if candidate.raw_header_position() != entry.offset {
            continue;
        }
        let raw_bytes = candidate.path_bytes().into_owned();
        let raw_name = String::from_utf8(raw_bytes).map_err(|error| {
            ArchiveError::UnsafeEntry(format!(
                "entry name is not valid UTF-8: {:?}",
                String::from_utf8_lossy(error.as_bytes())
            ))
        })?;
        if normalize_entry_name(&raw_name) != entry.inner {
            return Err(ArchiveError::Io(format!(
                "indexed tar entry '{}' at offset {} now names {raw_name:?} \
                 (archive changed on disk?)",
                entry.inner, entry.offset
            )));
        }
        let mut counting = CountingReader::new(&mut candidate, entry.size);
        let mut chunk = [0u8; 32 * 1024];
        loop {
            let n = counting.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            if tx.send(Ok(chunk[..n].to_vec())).is_err() {
                return Ok(()); // consumer dropped the reader
            }
        }
        counting.finish()?;
        return Ok(());
    }
    Err(ArchiveError::Io(format!(
        "indexed tar entry '{}' at offset {} not found (archive changed on disk?)",
        entry.inner, entry.offset
    )))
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
            // Strict UTF-8 (audit M-26): lossy decoding collapses
            // distinct non-UTF-8 names onto the same index entry.
            let raw_bytes = entry.path_bytes().into_owned();
            let raw_name = String::from_utf8(raw_bytes).map_err(|error| {
                ArchiveError::UnsafeEntry(format!(
                    "entry name is not valid UTF-8: {:?}",
                    String::from_utf8_lossy(error.as_bytes())
                ))
            })?;
            validate_entry_name(&raw_name)?;
            let inner = normalize_entry_name(&raw_name);
            if inner.is_empty() {
                index
                    .warnings
                    .push(format!("skipped tar entry with empty name {raw_name:?}"));
                continue;
            }
            limits.check_entry_size(entry.size())?;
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
            let mode = entry.header().mode().ok();
            let link_is_hard = entry.header().entry_type() == EntryType::Link;
            let link_target = entry
                .header()
                .link_name_bytes()
                .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok());
            index.insert(ArchiveEntry {
                inner,
                kind,
                size: entry.size(),
                modified,
                codec: self.codec.label().to_owned(),
                offset: entry.raw_header_position(),
                read_only: false,
                mode,
                link_target,
                link_is_hard,
            });
        }
        Ok(index)
    }

    fn read_entry(
        &self,
        source: &Path,
        entry: &ArchiveEntry,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ArchiveError> {
        if entry.size > max_bytes {
            return Err(ArchiveError::BombLimit(format!(
                "entry of {} bytes exceeds the buffered-read limit of {max_bytes} bytes",
                entry.size
            )));
        }
        // The producer scans to the recorded header offset, so duplicate
        // names read the last (index-winning) occurrence, not the first
        // name match (audit H-4).
        let stream = self.open_entry_read(source, entry)?;
        read_capped_limited(stream, entry.size, max_bytes)
    }

    fn open_entry_read(
        &self,
        source: &Path,
        entry: &ArchiveEntry,
    ) -> Result<Box<dyn Read + Send>, ArchiveError> {
        let (tx, rx) = ChannelReader::channel();
        let source = source.to_path_buf();
        let entry = entry.clone();
        let codec = self.codec;
        std::thread::Builder::new()
            .name("sovera-tar-entry".to_owned())
            .spawn(move || {
                if let Err(error) = produce_tar_entry(codec, &source, &entry, &tx) {
                    let _ = tx.send(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        error.to_string(),
                    )));
                }
            })
            .map_err(|error| {
                ArchiveError::Io(format!("spawn tar entry producer thread: {error}"))
            })?;
        Ok(Box::new(ChannelReader::new(rx)))
    }

    fn supports_streaming_read(&self) -> bool {
        true
    }

    fn write_archive(&self, dest: &Path, entries: &[WriteEntry]) -> Result<(), ArchiveError> {
        // create_new: never write through a pre-planted symlink at dest.
        let file = OpenOptions::new().write(true).create_new(true).open(dest)?;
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
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
            WriteEntry {
                name: "x/y.bin".into(),
                data: vec![7u8; 5000],
                is_dir: false,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
            WriteEntry {
                name: "x".into(),
                data: Vec::new(),
                is_dir: true,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
        ];
        driver.write_archive(&path, &entries).expect("write tar");

        let index = driver.index(&path, &Limits::default()).expect("index tar");
        assert_eq!(index.entries.len(), 3, "codec {codec:?}");
        let y = index.lookup("x/y.bin").expect("y entry");
        assert_eq!(y.kind, ArchiveEntryKind::File);
        assert_eq!(
            driver
                .read_entry(&path, y, Limits::default().max_entry_bytes)
                .expect("read y"),
            vec![7u8; 5000]
        );
        let a = index.lookup("a.txt").expect("a entry");
        assert_eq!(
            driver
                .read_entry(&path, a, Limits::default().max_entry_bytes)
                .expect("read a"),
            b"alpha"
        );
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

    /// Hand-builds a one-entry plain tar with raw name bytes (the Builder
    /// will not emit non-UTF-8 or traversal names).
    fn crafted_tar(name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut header = [0u8; 512];
        header[0..name.len()].copy_from_slice(name);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_field = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size_field.as_bytes());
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
        bytes.extend_from_slice(data);
        bytes.resize(bytes.len() + (512 - bytes.len() % 512), 0);
        bytes.extend_from_slice(&[0u8; 1024]);
        bytes
    }

    #[test]
    fn tar_duplicate_names_read_the_last_occurrence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dup.tar");
        let driver = TarDriver {
            codec: TarCodec::Plain,
        };
        let entries = vec![
            WriteEntry {
                name: "a.txt".into(),
                data: b"first".to_vec(),
                is_dir: false,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
            WriteEntry {
                name: "a.txt".into(),
                data: b"second-longer".to_vec(),
                is_dir: false,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
        ];
        driver
            .write_archive(&path, &entries)
            .expect("write dup tar");
        let index = driver.index(&path, &Limits::default()).expect("index");
        assert_eq!(index.entries.len(), 1);
        let entry = index.lookup("a.txt").expect("a entry");
        assert_eq!(
            driver
                .read_entry(&path, entry, Limits::default().max_entry_bytes)
                .expect("read last"),
            b"second-longer"
        );
        // Buffered cap refuses before buffering; index-time cap too.
        assert!(matches!(
            driver.read_entry(&path, entry, 3),
            Err(ArchiveError::BombLimit(_))
        ));
        let tight = Limits {
            max_entry_bytes: 3,
            ..Limits::default()
        };
        assert!(matches!(
            driver.index(&path, &tight),
            Err(ArchiveError::BombLimit(_))
        ));
    }

    #[test]
    fn tar_index_rejects_non_utf8_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nonutf8.tar");
        std::fs::write(&path, crafted_tar(&[0xFF, b'.', b't', b'x', b't'], b"data"))
            .expect("write crafted tar");
        let driver = TarDriver {
            codec: TarCodec::Plain,
        };
        match driver.index(&path, &Limits::default()) {
            Err(ArchiveError::UnsafeEntry(_)) => {}
            other => panic!("expected UnsafeEntry for non-UTF-8 name, got {other:?}"),
        }
    }

    #[test]
    fn tar_gzip_reads_multi_member_streams() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let plain_path = dir.path().join("plain.tar");
        let plain = TarDriver {
            codec: TarCodec::Plain,
        };
        plain
            .write_archive(
                &plain_path,
                &[WriteEntry {
                    name: "a.txt".into(),
                    data: b"multi-member".to_vec(),
                    is_dir: false,
                    modified: None,
                    mode: None,
                    link_target: None,
                    link_is_hard: false,
                }],
            )
            .expect("write plain tar");
        let tar_bytes = std::fs::read(&plain_path).expect("plain tar bytes");
        // Two concatenated gzip members whose decompressed concatenation
        // is the tar stream; a single-member decoder would truncate it.
        let split = tar_bytes.len() / 2;
        let mut gzipped = Vec::new();
        for part in [&tar_bytes[..split], &tar_bytes[split..]] {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(part).expect("gzip part");
            gzipped.extend_from_slice(&encoder.finish().expect("finish gzip"));
        }
        let path = dir.path().join("multi.tar.gz");
        std::fs::write(&path, gzipped).expect("write multi-member gzip");
        let driver = TarDriver {
            codec: TarCodec::Gzip,
        };
        let index = driver.index(&path, &Limits::default()).expect("index");
        let entry = index.lookup("a.txt").expect("a entry");
        assert_eq!(
            driver
                .read_entry(&path, entry, Limits::default().max_entry_bytes)
                .expect("read a"),
            b"multi-member"
        );
    }

    #[test]
    fn tar_round_trip_preserves_mode_mtime_and_links() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("meta.tar");
        let driver = TarDriver {
            codec: TarCodec::Plain,
        };
        let entries = vec![
            WriteEntry {
                name: "run.sh".into(),
                data: b"#!/bin/sh\n".to_vec(),
                is_dir: false,
                modified: Some(1_700_000_000),
                mode: Some(0o755),
                link_target: None,
                link_is_hard: false,
            },
            WriteEntry {
                name: "sym".into(),
                data: Vec::new(),
                is_dir: false,
                modified: Some(1_700_000_000),
                mode: Some(0o777),
                link_target: Some("run.sh".to_owned()),
                link_is_hard: false,
            },
            WriteEntry {
                name: "hard".into(),
                data: Vec::new(),
                is_dir: false,
                modified: None,
                mode: None,
                link_target: Some("run.sh".to_owned()),
                link_is_hard: true,
            },
        ];
        driver.write_archive(&path, &entries).expect("write tar");
        let index = driver.index(&path, &Limits::default()).expect("index tar");
        let run = index.lookup("run.sh").expect("run entry");
        assert_eq!(run.kind, ArchiveEntryKind::File);
        assert_eq!(run.modified, Some(1_700_000_000));
        assert_eq!(run.mode, Some(0o755));
        let sym = index.lookup("sym").expect("symlink entry");
        assert_eq!(sym.kind, ArchiveEntryKind::Symlink);
        assert_eq!(sym.link_target.as_deref(), Some("run.sh"));
        assert!(!sym.link_is_hard);
        let hard = index.lookup("hard").expect("hardlink entry");
        assert_eq!(hard.kind, ArchiveEntryKind::Symlink);
        assert_eq!(hard.link_target.as_deref(), Some("run.sh"));
        assert!(hard.link_is_hard);
    }
}
