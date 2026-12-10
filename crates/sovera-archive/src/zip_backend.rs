// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! ZIP driver (ADR-0017 D3): reads by central-directory index (zip64
//! included), writes fresh archives with deflate for new entries.
//!
//! Encrypted entries refuse the whole mount ([`ArchiveError::Encrypted`]).
//! Repacking recompresses untouched entries with deflate rather than copying
//! their compressed bytes; byte-for-byte compressed identity is not promised.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc::SyncSender;

use zip::read::ZipArchive;
use zip::write::{SimpleFileOptions, ZipWriter};
use zip::CompressionMethod;

use crate::guard::{normalize_entry_name, validate_entry_name, CountingReader, Limits};
use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
use crate::write::WriteEntry;
use crate::{
    civil_to_unix, read_capped_limited, ArchiveError, ArchiveFormat, ChannelReader, FormatDriver,
};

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

/// Producer thread body for [`FormatDriver::open_entry_read`]: owns the
/// archive and entry stream together (the stream borrows the archive),
/// sends counted chunks, and stops quietly if the consumer goes away.
fn produce_zip_entry(
    source: &Path,
    entry: &ArchiveEntry,
    tx: &SyncSender<io::Result<Vec<u8>>>,
) -> Result<(), ArchiveError> {
    use std::io::Read as _;
    let file = File::open(source)?;
    let mut archive = ZipArchive::new(file)?;
    let mut zip_file = archive.by_index(entry.offset as usize)?;
    if zip_file.encrypted() {
        return Err(ArchiveError::Encrypted);
    }
    let raw_name = zip_file.name()?.into_owned();
    if normalize_entry_name(&raw_name) != entry.inner {
        return Err(ArchiveError::Io(format!(
            "indexed zip entry '{}' at index {} now names {raw_name:?} (archive changed on disk?)",
            entry.inner, entry.offset
        )));
    }
    let mut counting = CountingReader::new(&mut zip_file, entry.size);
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
    Ok(())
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
                let inner = normalize_entry_name(&raw_name);
                if inner.is_empty() {
                    // Names like "." or "./" normalise to the root: skip
                    // with a warning instead of indexing a phantom entry.
                    index
                        .warnings
                        .push(format!("skipped zip entry with empty name {raw_name:?}"));
                    continue;
                }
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
                    inner,
                    kind,
                    size: file.size(),
                    modified,
                    codec: codec_label(file.compression()),
                    offset: i as u64,
                    read_only: false,
                }
            };
            limits.check_entry_size(entry.size)?;
            index.insert(entry);
        }
        Ok(index)
    }

    fn read_entry(
        &self,
        source: &Path,
        entry: &ArchiveEntry,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ArchiveError> {
        // Refuse before opening anything when the buffered cap bites.
        if entry.size > max_bytes {
            return Err(ArchiveError::BombLimit(format!(
                "entry of {} bytes exceeds the buffered-read limit of {max_bytes} bytes",
                entry.size
            )));
        }
        // Reads by central-directory index (the recorded locator), which
        // is the last occurrence for duplicate names (index last-wins).
        let stream = self.open_entry_read(source, entry)?;
        read_capped_limited(stream, entry.size, max_bytes)
    }

    fn open_entry_read(
        &self,
        source: &Path,
        entry: &ArchiveEntry,
    ) -> Result<Box<dyn io::Read + Send>, ArchiveError> {
        let (tx, rx) = ChannelReader::channel();
        let source = source.to_path_buf();
        let entry = entry.clone();
        std::thread::Builder::new()
            .name("sovera-zip-entry".to_owned())
            .spawn(move || {
                if let Err(error) = produce_zip_entry(&source, &entry, &tx) {
                    let _ = tx.send(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        error.to_string(),
                    )));
                }
            })
            .map_err(|error| {
                ArchiveError::Io(format!("spawn zip entry producer thread: {error}"))
            })?;
        Ok(Box::new(ChannelReader::new(rx)))
    }

    fn supports_streaming_read(&self) -> bool {
        true
    }

    fn write_archive(&self, dest: &Path, entries: &[WriteEntry]) -> Result<(), ArchiveError> {
        // create_new: never write through a pre-planted symlink at dest.
        let file = OpenOptions::new().write(true).create_new(true).open(dest)?;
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
    use crate::guard::Limits;
    use crate::index::ArchiveEntryKind;
    use crate::write::WriteEntry;
    use crate::FormatDriver;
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
        let read_back = ZipDriver
            .read_entry(&path, blob, Limits::default().max_entry_bytes)
            .expect("read blob");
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
            ZipDriver
                .read_entry(&path, entry, Limits::default().max_entry_bytes)
                .expect("read"),
            b"stored bytes"
        );
    }

    #[test]
    fn zip_duplicate_names_read_the_last_occurrence() {
        // Duplicate policy (crate-wide): index keeps the last occurrence
        // and the reader follows its central-directory locator to it.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dup.zip");
        let entries = vec![
            WriteEntry {
                name: "a.txt".into(),
                data: b"first".to_vec(),
                is_dir: false,
            },
            WriteEntry {
                name: "a.txt".into(),
                data: b"second-longer".to_vec(),
                is_dir: false,
            },
        ];
        ZipDriver
            .write_archive(&path, &entries)
            .expect("write dup zip");
        let index = ZipDriver.index(&path, &Limits::default()).expect("index");
        assert_eq!(index.entries.len(), 1);
        let entry = index.lookup("a.txt").expect("a entry");
        assert_eq!(entry.size, b"second-longer".len() as u64);
        assert_eq!(
            ZipDriver
                .read_entry(&path, entry, Limits::default().max_entry_bytes)
                .expect("read last"),
            b"second-longer"
        );
        // Buffered reads refuse entries over the cap before buffering.
        assert!(matches!(
            ZipDriver.read_entry(&path, entry, 3),
            Err(crate::ArchiveError::BombLimit(_))
        ));
        // Index-time per-entry cap refuses header-claimed sizes early.
        let tight = Limits {
            max_entry_bytes: 3,
            ..Limits::default()
        };
        assert!(matches!(
            ZipDriver.index(&path, &tight),
            Err(crate::ArchiveError::BombLimit(_))
        ));
    }
}
