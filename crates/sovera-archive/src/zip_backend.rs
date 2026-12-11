// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! ZIP driver (ADR-0017 D3): reads by central-directory index (zip64
//! included), writes fresh archives with deflate for new entries.
//!
//! Encrypted entries refuse the whole mount ([`ArchiveError::Encrypted`]).
//! Repacking recompresses untouched entries with deflate rather than copying
//! their compressed bytes; byte-for-byte compressed identity is not promised.
//! Repacks preserve per-entry modification times (DOS 2-second resolution)
//! and Unix modes where recorded, and symlink entries are rewritten as
//! symlinks (target taken from the recorded entry bytes). Hard links have
//! no zip representation and are rewritten as regular files (audit M-23).

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc::SyncSender;

use zip::CompressionMethod;
use zip::read::ZipArchive;
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::guard::{CountingReader, Limits, normalize_entry_name, validate_entry_name};
use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
use crate::write::WriteEntry;
use crate::{
    ArchiveError, ArchiveFormat, ChannelReader, FormatDriver, civil_to_unix, read_capped_limited,
};

/// ZIP container driver.
pub(crate) struct ZipDriver;

impl From<zip::result::ZipError> for ArchiveError {
    fn from(error: zip::result::ZipError) -> Self {
        // Typed first: genuine I/O failures pass through as Io carrying
        // the io error text. Encrypted detection proper is typed via
        // `ZipFile::encrypted()` at index and read time; the substring
        // test below is only a last-resort fallback for archive-level
        // errors raised before any entry handle exists, where the zip
        // crate exposes no typed encrypted signal to match on (audit L-11).
        match error {
            zip::result::ZipError::Io(io_error) => ArchiveError::Io(io_error.to_string()),
            other => {
                let detail = other.to_string();
                let lower = detail.to_lowercase();
                if lower.contains("password") || lower.contains("encrypt") {
                    ArchiveError::Encrypted
                } else {
                    ArchiveError::Io(detail)
                }
            }
        }
    }
}

/// Converts Unix seconds to civil `(year, month, day, hour, minute,
/// second)` fields, restricted to the DOS date range zip can store
/// (1980–2107); `None` outside it. Inverse of [`crate::civil_to_unix`]
/// (Howard Hinnant's algorithms, euclid form for negative inputs).
fn civil_from_unix(unix_seconds: i64) -> Option<(i32, u8, u8, u8, u8, u8)> {
    let days = unix_seconds.div_euclid(86_400);
    let seconds_of_day = unix_seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    if !(1980..=2107).contains(&year) {
        return None;
    }
    Some((
        year as i32,
        month as u8,
        day as u8,
        (seconds_of_day / 3_600) as u8,
        ((seconds_of_day % 3_600) / 60) as u8,
        (seconds_of_day % 60) as u8,
    ))
}

/// Zip DOS timestamp for `unix_seconds`, when in range.
fn zip_date_time(unix_seconds: i64) -> Option<zip::DateTime> {
    let (year, month, day, hour, minute, second) = civil_from_unix(unix_seconds)?;
    zip::DateTime::from_date_and_time(year as u16, month, day, hour, minute, second).ok()
}

/// Full Unix mode (with file-type bits) for a regular-file entry whose
/// recorded mode may be permission bits only (e.g. carried from tar).
fn zip_regular_mode(mode: u32) -> u32 {
    if mode & 0o170000 == 0 {
        0o100000 | mode
    } else {
        mode
    }
}

/// Full Unix mode for a directory entry.
fn zip_dir_mode(mode: u32) -> u32 {
    0o040000 | (mode & 0o7777)
}

/// Full Unix symlink mode for a link entry.
fn zip_link_mode(mode: Option<u32>) -> u32 {
    match mode {
        Some(mode) if mode & 0o170000 == 0o120000 => mode,
        Some(mode) => 0o120000 | (mode & 0o7777),
        None => 0o120777,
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
                    mode: file.unix_mode(),
                    // Zip symlink targets are the entry bytes; converted
                    // to a link target at repack time.
                    link_target: None,
                    link_is_hard: false,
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
        // Stamp Unix system on every entry: zip defaults to Dos on
        // Windows hosts, whose readers then ignore the stored Unix
        // mode (synthesising 0o664), losing recorded permissions.
        let file_options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(true)
            .system(zip::System::Unix);
        for entry in entries {
            // Restore recorded mtime/mode where known; unknown entries
            // keep the previous defaults (audit M-23).
            let mut options = file_options;
            if let Some(modified) = entry.modified
                && let Some(date_time) = zip_date_time(modified)
            {
                options = options.last_modified_time(date_time);
            }
            if entry.is_dir {
                if let Some(mode) = entry.mode {
                    options = options.unix_permissions(zip_dir_mode(mode));
                }
                let name = entry.name.trim_end_matches('/');
                writer.add_directory(name, options)?;
            } else if let Some(target) = &entry.link_target
                && !entry.link_is_hard
            {
                // unix_permissions masks file-type bits off, so go
                // through add_symlink, which re-adds S_IFLNK itself.
                options = options.unix_permissions(zip_link_mode(entry.mode));
                writer.add_symlink(entry.name.clone(), target.as_str(), options)?;
            } else {
                if let Some(mode) = entry.mode {
                    options = options.unix_permissions(zip_regular_mode(mode));
                }
                writer.start_file(entry.name.clone(), options)?;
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
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
            WriteEntry {
                name: "dir/blob.bin".into(),
                data: payload.clone(),
                is_dir: false,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
            WriteEntry {
                name: "dir".into(),
                data: Vec::new(),
                is_dir: true,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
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
        // zip 9's ZipWriter refuses duplicate names (its file map is
        // keyed by name), so write the second entry under an equally
        // long placeholder name, then rename it in both headers.
        {
            let file = std::fs::File::create(&path).expect("create dup zip");
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file("a.txt", options).expect("write first");
            writer.write_all(b"first").expect("write first data");
            writer.start_file("c.txt", options).expect("write second");
            writer
                .write_all(b"second-longer")
                .expect("write second data");
            writer.finish().expect("finish dup zip");
        }
        let mut bytes = std::fs::read(&path).expect("read dup zip");
        let mut patched = 0;
        let mut at = 0;
        while at + 5 <= bytes.len() {
            if bytes[at..at + 5] == *b"c.txt" {
                bytes[at..at + 5].copy_from_slice(b"a.txt");
                patched += 1;
                at += 5;
            } else {
                at += 1;
            }
        }
        assert_eq!(patched, 2);
        std::fs::write(&path, &bytes).expect("write patched dup zip");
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

    #[test]
    fn civil_from_unix_matches_known_datetimes() {
        use super::civil_from_unix;
        // DOS epoch and a known even-second timestamp (DOS stores
        // seconds / 2, so round-trip assertions use even seconds).
        assert_eq!(civil_from_unix(315_532_800), Some((1980, 1, 1, 0, 0, 0)));
        assert_eq!(
            civil_from_unix(1_700_000_000),
            Some((2023, 11, 14, 22, 13, 20))
        );
        assert_eq!(
            civil_from_unix(1_704_112_214),
            Some((2024, 1, 1, 12, 30, 14))
        );
        // Before the DOS range there is no zip timestamp to restore.
        assert_eq!(civil_from_unix(0), None);
    }

    #[test]
    fn zip_round_trip_preserves_mode_mtime_and_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("meta.zip");
        let entries = vec![
            WriteEntry {
                name: "run.sh".into(),
                data: b"#!/bin/sh\n".to_vec(),
                is_dir: false,
                modified: Some(1_700_000_000),
                mode: Some(0o100755),
                link_target: None,
                link_is_hard: false,
            },
            WriteEntry {
                name: "link".into(),
                data: Vec::new(),
                is_dir: false,
                modified: None,
                mode: None,
                link_target: Some("run.sh".to_owned()),
                link_is_hard: false,
            },
        ];
        ZipDriver.write_archive(&path, &entries).expect("write zip");
        let index = ZipDriver.index(&path, &Limits::default()).expect("index");
        let run = index.lookup("run.sh").expect("run entry");
        assert_eq!(run.modified, Some(1_700_000_000));
        assert_eq!(run.mode.map(|mode| mode & 0o7777), Some(0o755));
        let link = index.lookup("link").expect("link entry");
        assert_eq!(link.kind, ArchiveEntryKind::Symlink);
        assert_eq!(
            ZipDriver
                .read_entry(&path, link, Limits::default().max_entry_bytes)
                .expect("read link target bytes"),
            b"run.sh"
        );
    }
}
