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
//! (LZMA2, the crate default) with names stored verbatim.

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
            let kind = if file.is_directory() {
                ArchiveEntryKind::Dir
            } else {
                ArchiveEntryKind::File
            };
            index.insert(ArchiveEntry {
                inner: normalize_entry_name(&raw_name),
                kind,
                size: file.size(),
                // sevenz-rust2 timestamps (NtTime) are not converted here;
                // they stay unknown rather than guessed.
                modified: None,
                codec: "7z".to_owned(),
                offset: i as u64,
                read_only: false,
            });
        }
        Ok(index)
    }

    fn read_entry(&self, source: &Path, entry: &ArchiveEntry) -> Result<Vec<u8>, ArchiveError> {
        let mut reader = open_reader(source)?;
        let target = entry.inner.clone();
        let found: RefCell<Option<Vec<u8>>> = RefCell::new(None);
        // The closure runs once per entry with that entry's byte stream and
        // returns whether to continue. Non-target entries are consumed fully
        // so solid folder streams stay in sync; once the target is captured
        // the walk stops.
        let result = reader.for_each_entries(|candidate, stream| {
            if candidate.is_directory() || candidate.is_anti_item() {
                return Ok(true);
            }
            let name = normalize_entry_name(&candidate.name().replace('\\', "/"));
            if name == target {
                let mut counting = CountingReader::new(&mut *stream, candidate.size());
                let mut bytes = Vec::new();
                if counting.read_to_end(&mut bytes).is_ok() && counting.finish().is_ok() {
                    *found.borrow_mut() = Some(bytes);
                    return Ok(false);
                }
                return Ok(true);
            }
            let mut sink = io::sink();
            let mut limited = io::Read::take(&mut *stream, candidate.size());
            let _ = io::copy(&mut limited, &mut sink);
            Ok(true)
        });
        result.map_err(map_error)?;
        found
            .into_inner()
            .ok_or_else(|| ArchiveError::NotFound(entry.inner.clone()))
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
            },
            WriteEntry {
                name: "d/b.bin".into(),
                data: vec![42u8; 4096],
                is_dir: false,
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
            SevenZDriver.read_entry(&path, a).expect("read a"),
            b"alpha sevenz"
        );
        let b = index.lookup("d/b.bin").expect("b entry");
        assert_eq!(
            SevenZDriver.read_entry(&path, b).expect("read b"),
            vec![42u8; 4096]
        );
    }
}
