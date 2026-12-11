// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! 7z driver (ADR-0017 D3): `sevenz-rust2` 0.27 (the maintained fork of the
//! unmaintained `sevenz-rust`, RUSTSEC-2026-0245/0246) with the `compress`
//! feature only (LZMA2 writes; no AES, and no bzip2 codec, so bzip2-codec
//! entries fail with a clear unsupported error). This driver never calls
//! the crate's decompress-to-path helpers; every entry name is validated
//! by [`crate::guard`] before it is indexed or read.
//!
//! Indexing reads the archive header only (`reader.archive().files`).
//! Reading one entry runs `for_each_entries`, consuming the folder stream in
//! order to the requested entry — for solid archives the bytes before the
//! target must be decompressed to reach it, which the driver does and
//! discards (counted, capped). Writing pushes one archive entry per file
//! (LZMA2, the crate default) with names stored verbatim. This driver does
//! not preserve per-entry mtime/mode/link metadata on repack: sevenz
//! timestamps are not converted at index time and no POSIX mode or link
//! kind is surfaced, so rewritten entries take driver defaults (audit
//! M-23; zip/tar preserve theirs).

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use sevenz_rust2::{ArchiveReader, ArchiveWriter, Password};

use crate::guard::{CountingReader, Limits, normalize_entry_name, validate_entry_name};
use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
use crate::write::WriteEntry;
use crate::{ArchiveError, ArchiveFormat, FormatDriver};

/// 7z container driver.
pub(crate) struct SevenZDriver;

fn map_error(error: sevenz_rust2::Error) -> ArchiveError {
    // Encrypted detection proper is typed at index time via
    // `Archive::is_file_encrypted` (see `index`); this conversion only
    // covers header/open/stream failures, where sevenz-rust2 surfaces no
    // typed encrypted signal this driver can match on, so the substring
    // test is a documented last-resort fallback (audit L-11). The bzip2
    // substring likewise only labels the known unsupported-codec failure
    // from the `compress`-only feature set.
    let detail = error.to_string();
    let lower = detail.to_lowercase();
    if lower.contains("password") || lower.contains("encrypt") {
        ArchiveError::Encrypted
    } else if lower.contains("bzip2") {
        ArchiveError::UnsupportedFormat(format!("7z codec unsupported: {detail}"))
    } else {
        ArchiveError::Io(detail)
    }
}

fn open_reader(source: &Path) -> Result<ArchiveReader<File>, ArchiveError> {
    let file = File::open(source)?;
    // sevenz-rust2 derives the stream length itself; no reader_len needed.
    ArchiveReader::new(file, Password::empty()).map_err(map_error)
}

impl FormatDriver for SevenZDriver {
    fn format(&self) -> ArchiveFormat {
        ArchiveFormat::SevenZ
    }

    fn index(&self, source: &Path, limits: &Limits) -> Result<ArchiveIndex, ArchiveError> {
        let reader = open_reader(source)?;
        let mut index = ArchiveIndex::new();
        for (i, file) in reader.archive().files.iter().enumerate() {
            limits.check_entry_count(i + 1)?;
            if file.is_anti_item() {
                index
                    .warnings
                    .push(format!("skipped 7z anti-item '{}'", file.name()));
                continue;
            }
            if reader.archive().is_file_encrypted(i) {
                return Err(ArchiveError::Encrypted);
            }
            let raw_name = file.name().replace('\\', "/");
            validate_entry_name(&raw_name)?;
            let inner = normalize_entry_name(&raw_name);
            if inner.is_empty() {
                index
                    .warnings
                    .push(format!("skipped 7z entry with empty name {raw_name:?}"));
                continue;
            }
            limits.check_entry_size(file.size())?;
            let kind = if file.is_directory() {
                ArchiveEntryKind::Dir
            } else {
                ArchiveEntryKind::File
            };
            index.insert(ArchiveEntry {
                inner,
                kind,
                size: file.size(),
                // sevenz-rust2 timestamps (NtTime) are not converted here;
                // they stay unknown rather than guessed. The driver does
                // not surface POSIX modes or link targets either, so a
                // repack rewrites 7z entries with driver defaults (M-23).
                modified: None,
                codec: "7z".to_owned(),
                offset: i as u64,
                read_only: false,
                mode: None,
                link_target: None,
                link_is_hard: false,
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
        let mut reader = open_reader(source)?;
        // The recorded locator is the winning occurrence's index into
        // `archive().files`; match that exact entry by identity (the
        // pointer comparison sevenz-rust2's own `read_file` uses).
        // Counting yielded candidates cannot reproduce files-order
        // positions: `for_each_entries` yields block by block, with
        // streamless entries last.
        let target_offset = entry.offset as usize;
        let target_ptr = match reader.archive().files.get(target_offset) {
            Some(file) => file as *const sevenz_rust2::ArchiveEntry,
            None => {
                return Err(ArchiveError::Io(format!(
                    "7z locator {} out of range (archive has {} entries)",
                    target_offset,
                    reader.archive().files.len()
                )));
            }
        };
        let found: RefCell<Option<Vec<u8>>> = RefCell::new(None);
        // First decode/size failure wins and is reported with the entry
        // name; masking it as NotFound sent users to the wrong layer
        // (audit M-9).
        let captured: RefCell<Option<ArchiveError>> = RefCell::new(None);
        // The closure runs once per entry with that entry's byte stream and
        // returns whether to continue. Non-target entries are consumed fully
        // so solid folder streams stay in sync. Only the entry at the
        // recorded locator is captured (the index winner for duplicate
        // names, audit H-4); its normalised name is re-validated, so an
        // archive changed since indexing fails closed instead of
        // serving a different occurrence. Accumulation is bounded by
        // max_bytes throughout; an over-cap target is drained discarding
        // and reported after the walk.
        let result = reader.for_each_entries(|candidate, stream| {
            if candidate.is_directory() || candidate.is_anti_item() {
                return Ok(true);
            }
            if std::ptr::eq(candidate, target_ptr) {
                let name = normalize_entry_name(&candidate.name().replace('\\', "/"));
                if name != entry.inner {
                    *captured.borrow_mut() = Some(ArchiveError::Io(format!(
                        "7z entry at locator {} now names {name:?} (archive changed on disk?)",
                        entry.offset
                    )));
                    return Ok(false);
                }
                let mut counting = CountingReader::new(&mut *stream, candidate.size());
                let mut bytes = Vec::new();
                let mut overflow = false;
                let mut chunk = [0u8; 8192];
                loop {
                    match counting.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            if !overflow {
                                if bytes.len() as u64 + n as u64 > max_bytes {
                                    overflow = true;
                                    bytes = Vec::new();
                                } else {
                                    bytes.extend_from_slice(&chunk[..n]);
                                }
                            }
                        }
                        Err(error) => {
                            *captured.borrow_mut() =
                                Some(ArchiveError::Io(format!("7z entry '{name}': {error}")));
                            return Ok(false);
                        }
                    }
                }
                if let Err(error) = counting.finish() {
                    *captured.borrow_mut() = Some(match error {
                        ArchiveError::Io(detail) => {
                            ArchiveError::Io(format!("7z entry '{name}': {detail}"))
                        }
                        other => other,
                    });
                    return Ok(false);
                }
                if overflow {
                    *captured.borrow_mut() = Some(ArchiveError::BombLimit(format!(
                        "7z entry '{name}' of {} bytes exceeds the buffered-read \
                         limit of {max_bytes} bytes",
                        candidate.size()
                    )));
                } else {
                    *captured.borrow_mut() = None;
                    *found.borrow_mut() = Some(bytes);
                }
                return Ok(true);
            }
            let mut sink = io::sink();
            let mut limited = io::Read::take(&mut *stream, candidate.size());
            match io::copy(&mut limited, &mut sink) {
                Ok(copied) if copied == candidate.size() => Ok(true),
                Ok(copied) => {
                    *captured.borrow_mut() = Some(ArchiveError::Io(format!(
                        "7z entry '{}': drained {copied} of {} bytes (stream desync)",
                        candidate.name(),
                        candidate.size()
                    )));
                    Ok(false)
                }
                Err(error) => {
                    *captured.borrow_mut() = Some(ArchiveError::Io(format!(
                        "7z entry '{}': {error}",
                        candidate.name()
                    )));
                    Ok(false)
                }
            }
        });
        result.map_err(map_error)?;
        if let Some(error) = captured.into_inner() {
            return Err(error);
        }
        let bytes = found
            .into_inner()
            .ok_or_else(|| ArchiveError::NotFound(entry.inner.clone()))?;
        if bytes.len() as u64 != entry.size {
            return Err(ArchiveError::Io(format!(
                "entry size mismatch: index promised {} bytes, read {}",
                entry.size,
                bytes.len()
            )));
        }
        Ok(bytes)
    }

    fn write_archive(&self, dest: &Path, entries: &[WriteEntry]) -> Result<(), ArchiveError> {
        let mut writer = ArchiveWriter::create(dest).map_err(map_error)?;
        for entry in entries {
            // sevenz-rust2 stores entry names verbatim; build the record
            // directly so inner paths round-trip exactly (no staging dir,
            // no source-path prefix surprises).
            let record = sevenz_rust2::ArchiveEntry {
                name: entry.name.clone(),
                is_directory: entry.is_dir,
                has_stream: !entry.is_dir,
                size: entry.data.len() as u64,
                ..Default::default()
            };
            if entry.is_dir {
                writer
                    .push_archive_entry(record, None::<std::io::Empty>)
                    .map_err(map_error)?;
            } else {
                writer
                    .push_archive_entry(record, Some(std::io::Cursor::new(entry.data.clone())))
                    .map_err(map_error)?;
            }
        }
        // ArchiveWriter::finish returns the underlying writer; map either
        // error flavour through Display.
        writer
            .finish()
            .map_err(|error| ArchiveError::Io(error.to_string()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::SevenZDriver;
    use crate::FormatDriver;
    use crate::guard::Limits;
    use crate::write::WriteEntry;

    #[test]
    fn sevenz_round_trip_preserves_content() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("round.7z");
        let entries = vec![
            WriteEntry {
                name: "a.txt".into(),
                data: b"alpha sevenz".to_vec(),
                is_dir: false,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
            WriteEntry {
                name: "d/b.bin".into(),
                data: vec![42u8; 4096],
                is_dir: false,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            },
        ];
        SevenZDriver
            .write_archive(&path, &entries)
            .expect("write 7z");

        let index = SevenZDriver
            .index(&path, &Limits::default())
            .expect("index 7z");
        let a = index.lookup("a.txt").expect("a entry");
        assert_eq!(
            SevenZDriver
                .read_entry(&path, a, Limits::default().max_entry_bytes)
                .expect("read a"),
            b"alpha sevenz"
        );
        let b = index.lookup("d/b.bin").expect("b entry");
        assert_eq!(
            SevenZDriver
                .read_entry(&path, b, Limits::default().max_entry_bytes)
                .expect("read b"),
            vec![42u8; 4096]
        );
    }

    #[test]
    fn sevenz_duplicate_names_read_the_last_occurrence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dup.7z");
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
        SevenZDriver
            .write_archive(&path, &entries)
            .expect("write dup 7z");
        let index = SevenZDriver
            .index(&path, &Limits::default())
            .expect("index");
        assert_eq!(index.entries.len(), 1);
        let entry = index.lookup("a.txt").expect("a entry");
        assert_eq!(
            SevenZDriver
                .read_entry(&path, entry, Limits::default().max_entry_bytes)
                .expect("read last"),
            b"second-longer"
        );
        assert!(matches!(
            SevenZDriver.read_entry(&path, entry, 3),
            Err(crate::ArchiveError::BombLimit(_))
        ));
        let tight = Limits {
            max_entry_bytes: 3,
            ..Limits::default()
        };
        assert!(matches!(
            SevenZDriver.index(&path, &tight),
            Err(crate::ArchiveError::BombLimit(_))
        ));
    }
}
