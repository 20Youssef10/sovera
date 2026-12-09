// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Minimal ISO9660 reader (ADR-0017 D3): Primary Volume Descriptor,
//! directory records/extents, Rock Ridge `NM` names. Joliet is ignored.
//!
//! Deliberately a subset: single-extent files only (multi-extent flag
//! ignored), directory recursion capped, names decoded as ISO9660 unless a
//! Rock Ridge `NM` field (with `CONTINUED` concatenation) supplies the real
//! name. Enough for ordinary installer/data images; revisit if a corpus
//! beyond this subset matters (ADR-0017 reversal note).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::guard::{Limits, normalize_entry_name, validate_entry_name};
use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
use crate::{ArchiveError, ArchiveFormat, FormatDriver, civil_to_unix, read_capped};

/// Bytes per ISO9660 sector.
const SECTOR: u64 = 2048;
/// Maximum directory recursion depth accepted while indexing.
const MAX_DIR_DEPTH: u32 = 32;

/// ISO9660 container driver (read-only).
pub(crate) struct IsoDriver;

/// One parsed directory record.
struct IsoRecord {
    name: String,
    is_dir: bool,
    /// Absolute byte offset of the extent in the image.
    offset: u64,
    size: u64,
    modified: Option<i64>,
}

/// Reads `len` bytes at `offset` from the image.
fn read_at(file: &mut File, offset: u64, len: usize) -> Result<Vec<u8>, ArchiveError> {
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

/// Parses one directory record; `None` for the `.`/`..` self/parent records.
fn parse_record(record: &[u8]) -> Option<IsoRecord> {
    if record.len() < 34 {
        return None;
    }
    let name_len = record[32] as usize;
    if 33 + name_len > record.len() {
        return None;
    }
    let iso_name = &record[33..33 + name_len];
    if iso_name == [0x00] || iso_name == [0x01] {
        return None; // "." and ".."
    }
    let extent_sector = u32::from_le_bytes(record[2..6].try_into().ok()?);
    let size = u32::from_le_bytes(record[10..14].try_into().ok()?);
    let modified = record_date(&record[18..25]);
    let name =
        rock_ridge_name(&record[33 + name_len..]).unwrap_or_else(|| iso_display_name(iso_name));
    Some(IsoRecord {
        name,
        is_dir: record[25] & 0x02 != 0,
        offset: u64::from(extent_sector) * SECTOR,
        size: u64::from(size),
        modified,
    })
}

/// Decodes the 7-byte record date (little-endian fields, UTC assumed; the
/// signed timezone byte at offset 6 has 15-minute units and is ignored).
fn record_date(date: &[u8]) -> Option<i64> {
    if date.len() < 7 {
        return None;
    }
    Some(civil_to_unix(
        i64::from(date[0]) + 1900,
        i64::from(date[1]),
        i64::from(date[2]),
        i64::from(date[3]),
        i64::from(date[4]),
        i64::from(date[5]),
    ))
}

/// Extracts the Rock Ridge `NM` name from a record's system-use area,
/// concatenating `CONTINUED` (flag bit 0) fields.
fn rock_ridge_name(system_use: &[u8]) -> Option<String> {
    let mut name: Vec<u8> = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= system_use.len() {
        let field_len = system_use[pos + 2] as usize;
        if field_len < 4 || pos + field_len > system_use.len() {
            break;
        }
        if field_len >= 5 && &system_use[pos..pos + 2] == b"NM" {
            let flags = system_use[pos + 4];
            let payload_start = pos + 5;
            let payload_end = pos + field_len;
            if payload_end > payload_start {
                name.extend_from_slice(&system_use[payload_start..payload_end]);
            }
            if flags & 0x01 == 0 {
                break;
            }
        }
        pos += field_len;
    }
    if name.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&name).into_owned())
    }
}

/// ISO9660 display name without Rock Ridge: strip the `;version` suffix and
/// a trailing empty-extension dot (`FILE.;1` -> `FILE`).
fn iso_display_name(iso_name: &[u8]) -> String {
    let text = String::from_utf8_lossy(iso_name).into_owned();
    let stem = text.split(';').next().unwrap_or(&text);
    stem.strip_suffix('.').unwrap_or(stem).to_owned()
}

impl IsoDriver {
    /// Walks one directory extent, inserting entries under `prefix`.
    fn walk(
        file: &mut File,
        dir_offset: u64,
        dir_size: u64,
        prefix: &str,
        depth: u32,
        limits: &Limits,
        index: &mut ArchiveIndex,
    ) -> Result<(), ArchiveError> {
        if depth > MAX_DIR_DEPTH {
            index.warnings.push(format!(
                "ISO directory nesting beyond {MAX_DIR_DEPTH} skipped at {prefix}"
            ));
            return Ok(());
        }
        let len = usize::try_from(dir_size).map_err(|_| {
            ArchiveError::Io(format!(
                "ISO directory at {dir_offset} is implausibly large"
            ))
        })?;
        let data = read_at(file, dir_offset, len)?;
        let mut pos = 0usize;
        while pos < data.len() {
            let record_len = data[pos] as usize;
            if record_len == 0 {
                // Padding to the next sector boundary.
                let in_sector = pos as u64 % SECTOR;
                pos += match SECTOR.checked_sub(in_sector) {
                    Some(remaining) if remaining > 0 => remaining as usize,
                    _ => SECTOR as usize,
                };
                continue;
            }
            let end = (pos + record_len).min(data.len());
            let record_bytes = &data[pos..end];
            pos += record_len;
            let Some(record) = parse_record(record_bytes) else {
                continue;
            };
            let inner = if prefix.is_empty() {
                record.name.clone()
            } else {
                format!("{prefix}/{}", record.name)
            };
            validate_entry_name(&inner)?;
            limits.check_entry_count(index.entries.len() + 1)?;
            let subdir = record.is_dir.then_some((record.offset, record.size));
            index.insert(ArchiveEntry {
                inner: normalize_entry_name(&inner),
                kind: if record.is_dir {
                    ArchiveEntryKind::Dir
                } else {
                    ArchiveEntryKind::File
                },
                size: record.size,
                modified: record.modified,
                codec: "iso".to_owned(),
                offset: record.offset,
                read_only: true,
            });
            if let Some((offset, size)) = subdir {
                Self::walk(file, offset, size, &inner, depth + 1, limits, index)?;
            }
        }
        Ok(())
    }
}

impl FormatDriver for IsoDriver {
    fn format(&self) -> ArchiveFormat {
        ArchiveFormat::Iso
    }

    fn index(&self, source: &Path, limits: &Limits) -> Result<ArchiveIndex, ArchiveError> {
        let mut file = File::open(source)?;
        // Primary Volume Descriptor at sector 16; root record at +156.
        let pvd = read_at(&mut file, 16 * SECTOR, SECTOR as usize)?;
        if pvd.len() < 190 || pvd[0] != 1 || &pvd[1..6] != b"CD001" {
            return Err(ArchiveError::UnsupportedFormat(
                "not an ISO9660 image (no Primary Volume Descriptor)".to_owned(),
            ));
        }
        // The root record's name byte is 0x00 ("."), which parse_record
        // skips as a self-reference, so read its extent/size fields directly.
        let root_record = &pvd[156..190];
        let root = IsoRecord {
            name: String::new(),
            is_dir: true,
            offset: u64::from(u32::from_le_bytes(root_record[2..6].try_into().map_err(
                |_| ArchiveError::Io("ISO root directory record is malformed".into()),
            )?)) * SECTOR,
            size: u64::from(u32::from_le_bytes(root_record[10..14].try_into().map_err(
                |_| ArchiveError::Io("ISO root directory record is malformed".into()),
            )?)),
            modified: None,
        };
        let mut index = ArchiveIndex::new();
        Self::walk(&mut file, root.offset, root.size, "", 0, limits, &mut index)?;
        Ok(index)
    }

    fn read_entry(&self, source: &Path, entry: &ArchiveEntry) -> Result<Vec<u8>, ArchiveError> {
        let mut file = File::open(source)?;
        file.seek(SeekFrom::Start(entry.offset))?;
        // Bound the stream at the extent: reading the raw file would run
        // past the entry into the next extent, and CountingReader's probe
        // byte would (correctly) report overproduction.
        read_capped(file.take(entry.size), entry.size)
    }
}

#[cfg(test)]
mod tests {
    use super::IsoDriver;
    use crate::FormatDriver;
    use crate::guard::Limits;
    use crate::index::ArchiveEntryKind;

    #[test]
    fn iso_reader_indexes_and_reads_testkit_image() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("disc.iso");
        let image = sovera_testkit::build_minimal_iso(&[
            ("hello.txt", b"hello iso\n"),
            ("sub/nested.txt", b"nested bytes"),
            ("sub/deep/x.bin", &[1u8, 2, 3, 4]),
        ]);
        std::fs::write(&path, image).expect("write iso");

        let index = IsoDriver
            .index(&path, &Limits::default())
            .expect("index iso");
        let hello = index.lookup("hello.txt").expect("Rock Ridge name surfaces");
        assert_eq!(hello.kind, ArchiveEntryKind::File);
        assert_eq!(
            IsoDriver.read_entry(&path, hello).expect("read hello"),
            b"hello iso\n"
        );

        let nested = index.lookup("sub/nested.txt").expect("nested file");
        assert_eq!(
            IsoDriver.read_entry(&path, nested).expect("read nested"),
            b"nested bytes"
        );
        assert!(index.is_dir_path("sub/deep"));
        let x = index.lookup("sub/deep/x.bin").expect("deep file");
        assert_eq!(
            IsoDriver.read_entry(&path, x).expect("read x"),
            [1u8, 2, 3, 4]
        );
    }
}
