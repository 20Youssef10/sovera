// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! ZIP driver (ADR-0017 D3): reads by central-directory index (zip64
//! included), writes fresh archives with deflate for new entries.
//!
//! Encrypted entries refuse the whole mount ([`ArchiveError::Encrypted`]).
//! Repacking recompresses untouched entries with deflate rather than copying
//! their compressed bytes; byte-for-byte compressed identity is not promised.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use zip::CompressionMethod;
use zip::read::ZipArchive;
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::guard::{Limits, normalize_entry_name, validate_entry_name};
use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
use crate::write::WriteEntry;
use crate::{ArchiveError, ArchiveFormat, FormatDriver, civil_to_unix, read_capped};

/// ZIP container driver.
pub(crate) struct ZipDriver;

impl From<zip::result::ZipError> for ArchiveError {
    fn from(error: zip::result::ZipError) -> Self {
        let detail = error.to_string();
        let lower = detail.to_lowercase();
        if lower.contains("password") || lower.contains("encrypt") {
            ArchiveError::Encrypted
        } else {
            ArchiveError::Io(detail)
        }
    }
}

fn codec_label(method: CompressionMethod) -> String {
    match method {
        CompressionMethod::Stored => "store",
        CompressionMethod::Deflated => "deflate",
        CompressionMethod::Bzip2 => "bzip2",
        CompressionMethod::Zstd => "zstd",
        CompressionMethod::Lzma => "lzma",
        CompressionMethod::Xz => "xz",
        _ => "unknown",
    }
    .to_owned()
}

impl FormatDriver for ZipDriver {
    fn format(&self) -> ArchiveFormat {
        ArchiveFormat::Zip
    }

    fn index(&self, source: &Path, limits: &Limits) -> Result<ArchiveIndex, ArchiveError> {
        let file = File::open(source)?;
        let mut archive = ZipArchive::new(file)?;
        let mut index = ArchiveIndex::new();
        for i in 0..archive.len() {
            limits.check_entry_count(i + 1)?;
            let entry = {
                let file = archive.by_index(i)?;
                if file.encrypted() {
                    return Err(ArchiveError::Encrypted);
                }
                // zip 9.x: name() decodes (UTF-8/CP437) and can fail.
                let raw_name = file.name()?.into_owned();
                validate_entry_name(&raw_name)?;
                let kind = if file.is_symlink() {
                    ArchiveEntryKind::Symlink
                } else if file.is_dir() {
                    ArchiveEntryKind::Dir
                } else {
                    ArchiveEntryKind::File
                };
                let modified = file.last_modified().map(|dt| {
                    civil_to_unix(
                        dt.year() as i64,
                        dt.month() as i64,
                        dt.day() as i64,
                        dt.hour() as i64,
                        dt.minute() as i64,
                        dt.second() as i64,
                    )
                });
                ArchiveEntry {
                    inner: normalize_entry_name(&raw_name),
                    kind,
                    size: file.size(),
                    modified,
                    codec: codec_label(file.compression()),
                    offset: i as u64,
                    read_only: false,
                }
            };
            index.insert(entry);
        }
        Ok(index)
    }

    fn read_entry(&self, source: &Path, entry: &ArchiveEntry) -> Result<Vec<u8>, ArchiveError> {
        let file = File::open(source)?;
        let mut archive = ZipArchive::new(file)?;
        let mut zip_file = archive.by_index(entry.offset as usize)?;
        if zip_file.encrypted() {
            return Err(ArchiveError::Encrypted);
        }
        read_capped(&mut zip_file, entry.size)
    }

    fn write_archive(&self, dest: &Path, entries: &[WriteEntry]) -> Result<(), ArchiveError> {
        let file = File::create(dest)?;
        let mut writer = ZipWriter::new(file);
        let file_options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(true);
        for entry in entries {
            if entry.is_dir {
                let name = entry.name.trim_end_matches('/');
                writer.add_directory(name, file_options)?;
            } else {
                writer.start_file(entry.name.clone(), file_options)?;
                writer.write_all(&entry.data)?;
            }
        }
        writer.finish()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::ZipDriver;
    use crate::FormatDriver;
    use crate::guard::Limits;
    use crate::index::ArchiveEntryKind;
    use crate::write::WriteEntry;
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};

    fn hash(bytes: &[u8]) -> Vec<u8> {
        Sha256::digest(bytes).to_vec()
    }

    #[test]
    fn zip_round_trip_preserves_content_hashes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("round.zip");
        let payload: Vec<u8> = (0..=255u8).cycle().take(10_000).collect();
        let entries = vec![
            WriteEntry {
                name: "top.txt".into(),
                data: b"top".to_vec(),
                is_dir: false,
            },
            WriteEntry {
                name: "dir/blob.bin".into(),
                data: payload.clone(),
                is_dir: false,
            },
            WriteEntry {
                name: "dir".into(),
                data: Vec::new(),
                is_dir: true,
            },
        ];
        ZipDriver.write_archive(&path, &entries).expect("write zip");

        let index = ZipDriver.index(&path, &Limits::default()).expect("index");
        assert_eq!(index.entries.len(), 3);
        let blob = index.lookup("dir/blob.bin").expect("blob entry");
        assert_eq!(blob.kind, ArchiveEntryKind::File);
        assert_eq!(blob.codec, "deflate");
        let read_back = ZipDriver.read_entry(&path, blob).expect("read blob");
        assert_eq!(hash(&read_back), hash(&payload));

        // The archive is also a plain zip for other readers.
        let mut archive =
            zip::ZipArchive::new(std::fs::File::open(&path).expect("open")).expect("open zip");
        let mut names: Vec<String> = archive
            .file_names()
            .filter_map(|name| name.ok())
            .map(|name| name.into_owned())
            .collect();
        names.sort();
        assert!(names.iter().any(|n| n == "top.txt"));
        let mut file = archive.by_name("dir/blob.bin").expect("by name");
        let mut buffer = Vec::new();
        file.read_to_end(&mut buffer).expect("read via zip crate");
        assert_eq!(buffer, payload);
    }

    #[test]
    fn zip_driver_reads_stored_entries_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("stored.zip");
        let file = std::fs::File::create(&path).expect("create");
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file(
                "raw.txt",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .expect("start");
        writer.write_all(b"stored bytes").expect("write");
        writer.finish().expect("finish");

        let index = ZipDriver.index(&path, &Limits::default()).expect("index");
        let entry = index.lookup("raw.txt").expect("entry");
        assert_eq!(entry.codec, "store");
        assert_eq!(
            ZipDriver.read_entry(&path, entry).expect("read"),
            b"stored bytes"
        );
    }
}
