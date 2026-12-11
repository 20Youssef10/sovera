// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Minimal ISO9660 reader (ADR-0017 D3): Primary Volume Descriptor,
//! directory records/extents, Rock Ridge `NM` names. Joliet is ignored.
//!
//! Deliberately a subset: single-extent files only (a multi-extent flag
//! refuses the mount rather than silently truncating the file),
//! directory recursion capped, names decoded as ISO9660 unless a Rock
//! Ridge `NM` field (with `CONTINUED` concatenation) supplies the real
//! name. Enough for ordinary installer/data images; revisit if a corpus
//! beyond this subset matters (ADR-0017 reversal note).
//!
//! Directory extents are streamed one bounded 2 KiB sector at a time and
//! validated against the actual image length before any read: a header
//! claiming a multi-gibibyte directory in a tiny image is refused
//! without allocating from the claimed size (audit H3/M-10). Visited
//! extents are tracked so self-referential directory cycles terminate
//! with a warning instead of re-reading the same extent per visit.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::guard::{Limits, VerifiedReader, normalize_entry_name, validate_entry_name};
use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
use crate::{ArchiveError, ArchiveFormat, FormatDriver, civil_to_unix, read_capped_limited};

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
    /// Whether the multi-extent flag (record byte 25, bit 7) is set.
    multi_extent: bool,
    /// Absolute byte offset of the extent in the image.
    offset: u64,
    size: u64,
    modified: Option<i64>,
}

/// Reads `len` bytes at `offset` from the image, refusing extents that
/// run past the actual image length before allocating anything. Callers
/// pass small constant lengths (one sector); the length is also checked
/// against `file_len` so a future caller cannot size an allocation from
/// an untrusted header field.
fn read_at(
    file: &mut File,
    offset: u64,
    len: usize,
    file_len: u64,
) -> Result<Vec<u8>, ArchiveError> {
    let len = len as u64;
    if offset > file_len || len > file_len - offset {
        return Err(ArchiveError::Io(format!(
            "ISO read at {offset} of {len} bytes exceeds image size {file_len}"
        )));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len as usize];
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
        multi_extent: record[25] & 0x80 != 0,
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
    ///
    /// The extent is validated against the image length and streamed
    /// sector by sector (records never cross a sector boundary; a zero
    /// length byte pads to it), so no allocation is ever sized by the
    /// header-claimed directory length. `visited` tracks
    /// `(offset, size)` extents already walked in this mount, breaking
    /// directory cycles with a warning.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        file: &mut File,
        file_len: u64,
        dir_offset: u64,
        dir_size: u64,
        prefix: &str,
        depth: u32,
        limits: &Limits,
        index: &mut ArchiveIndex,
        visited: &mut HashSet<(u64, u64)>,
    ) -> Result<(), ArchiveError> {
        if depth > MAX_DIR_DEPTH {
            index.warnings.push(format!(
                "ISO directory nesting beyond {MAX_DIR_DEPTH} skipped at {prefix}"
            ));
            return Ok(());
        }
        if !visited.insert((dir_offset, dir_size)) {
            index.warnings.push(format!(
                "ISO directory cycle at {prefix} (extent {dir_offset}+{dir_size}) skipped"
            ));
            return Ok(());
        }
        if dir_offset > file_len || dir_size > file_len - dir_offset {
            return Err(ArchiveError::Io(format!(
                "ISO directory at {dir_offset} with size {dir_size} \
                 exceeds image size {file_len}"
            )));
        }
        file.seek(SeekFrom::Start(dir_offset))?;
        let mut remaining = dir_size;
        let mut extent_pos: u64 = 0;
        while remaining > 0 {
            let to_read = remaining.min(SECTOR);
            let mut sector = [0u8; 2048];
            file.read_exact(&mut sector[..to_read as usize])?;
            remaining -= to_read;
            let sector_len = to_read as usize;
            let mut pos = 0usize;
            while pos < sector_len {
                let record_len = sector[pos] as usize;
                if record_len == 0 {
                    break; // padding to the next sector boundary
                }
                let end = (pos + record_len).min(sector_len);
                let parsed = parse_record(&sector[pos..end]);
                pos += record_len;
                let Some(record) = parsed else {
                    continue;
                };
                let inner = if prefix.is_empty() {
                    record.name.clone()
                } else {
                    format!("{prefix}/{}", record.name)
                };
                validate_entry_name(&inner)?;
                let normalised = normalize_entry_name(&inner);
                if normalised.is_empty() {
                    index
                        .warnings
                        .push(format!("skipped ISO entry with empty name {inner:?}"));
                    continue;
                }
                if !record.is_dir {
                    if record.multi_extent {
                        // Refuse rather than silently truncating to the
                        // first extent (audit L-2 in report 02).
                        return Err(ArchiveError::UnsupportedFormat(format!(
                            "ISO multi-extent file {normalised} is not supported"
                        )));
                    }
                    limits.check_entry_size(record.size)?;
                }
                limits.check_entry_count(index.entries.len() + 1)?;
                let subdir = record.is_dir.then_some((record.offset, record.size));
                index.insert(ArchiveEntry {
                    inner: normalised,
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
                    // ISO9660/Rock Ridge modes are not parsed by this
                    // minimal reader; entries carry no mode or link.
                    mode: None,
                    link_target: None,
                    link_is_hard: false,
                });
                if let Some((offset, size)) = subdir {
                    Self::walk(
                        file,
                        file_len,
                        offset,
                        size,
                        &inner,
                        depth + 1,
                        limits,
                        index,
                        visited,
                    )?;
                }
            }
            extent_pos += to_read;
            if remaining > 0 {
                // The recursive walk moved the shared cursor.
                file.seek(SeekFrom::Start(dir_offset + extent_pos))?;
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
        let file_len = file.metadata()?.len();
        // Primary Volume Descriptor at sector 16; root record at +156.
        let pvd = read_at(&mut file, 16 * SECTOR, SECTOR as usize, file_len)?;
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
            multi_extent: false,
            offset: u64::from(u32::from_le_bytes(root_record[2..6].try_into().map_err(
                |_| ArchiveError::Io("ISO root directory record is malformed".into()),
            )?)) * SECTOR,
            size: u64::from(u32::from_le_bytes(root_record[10..14].try_into().map_err(
                |_| ArchiveError::Io("ISO root directory record is malformed".into()),
            )?)),
            modified: None,
        };
        let mut index = ArchiveIndex::new();
        let mut visited = HashSet::new();
        Self::walk(
            &mut file,
            file_len,
            root.offset,
            root.size,
            "",
            0,
            limits,
            &mut index,
            &mut visited,
        )?;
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
        let stream = self.open_entry_read(source, entry)?;
        read_capped_limited(stream, entry.size, max_bytes)
    }

    fn open_entry_read(
        &self,
        source: &Path,
        entry: &ArchiveEntry,
    ) -> Result<Box<dyn Read + Send>, ArchiveError> {
        let mut file = File::open(source)?;
        let file_len = file.metadata()?.len();
        if entry.offset > file_len || entry.size > file_len - entry.offset {
            return Err(ArchiveError::Io(format!(
                "ISO entry '{}' at {} of {} bytes exceeds image size {file_len}",
                entry.inner, entry.offset, entry.size
            )));
        }
        file.seek(SeekFrom::Start(entry.offset))?;
        // Bound the stream at the extent: reading the raw file would run
        // past the entry into the next extent, and the counting probe
        // byte would (correctly) report overproduction. The verified
        // wrapper turns any total mismatch into a read error at EOF.
        // Reads address the recorded extent offset, so duplicate names
        // read the last (index-winning) occurrence.
        Ok(Box::new(VerifiedReader::new(
            file.take(entry.size),
            entry.size,
        )))
    }

    fn supports_streaming_read(&self) -> bool {
        true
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
            IsoDriver
                .read_entry(&path, hello, Limits::default().max_entry_bytes)
                .expect("read hello"),
            b"hello iso\n"
        );

        let nested = index.lookup("sub/nested.txt").expect("nested file");
        assert_eq!(
            IsoDriver
                .read_entry(&path, nested, Limits::default().max_entry_bytes)
                .expect("read nested"),
            b"nested bytes"
        );
        assert!(index.is_dir_path("sub/deep"));
        let x = index.lookup("sub/deep/x.bin").expect("deep file");
        assert_eq!(
            IsoDriver
                .read_entry(&path, x, Limits::default().max_entry_bytes)
                .expect("read x"),
            [1u8, 2, 3, 4]
        );
    }

    /// First offset of `needle` in `haystack` (test fixture patching).
    fn find_subslice(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
            .expect("needle present in fixture image")
    }

    #[test]
    fn iso_index_refuses_header_sized_directory_extent() {
        // Regression (audit H3/M-10): the root directory size in the PVD
        // is an untrusted u32; claiming ~4 GiB in a tiny image must be
        // refused by bounds-checking against the image length, not by
        // allocating the claimed size.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("huge.iso");
        let mut image = sovera_testkit::build_minimal_iso(&[("hello.txt", b"hello iso\n")]);
        // PVD at sector 16 (offset 32768); root record at +156, its
        // little-endian size field at +10 within the record.
        let root_size_at = 16 * 2048 + 156 + 10;
        image[root_size_at..root_size_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(&path, image).expect("write iso");
        match IsoDriver.index(&path, &Limits::default()) {
            Err(crate::ArchiveError::Io(detail)) => {
                assert!(detail.contains("exceeds image size"), "{detail}");
            }
            other => panic!("expected Io bounds refusal, got {other:?}"),
        }
    }

    #[test]
    fn iso_duplicate_names_read_the_last_occurrence() {
        // Two records whose Rock Ridge names collide after patching the
        // second to the first's name: index keeps the last and reads
        // follow its extent offset to the second file's bytes.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dup.iso");
        let mut image =
            sovera_testkit::build_minimal_iso(&[("a.txt", b"first"), ("b.txt", b"second-longer")]);
        let at = find_subslice(&image, b"b.txt");
        image[at..at + 5].copy_from_slice(b"a.txt");
        std::fs::write(&path, image).expect("write iso");
        let index = IsoDriver
            .index(&path, &Limits::default())
            .expect("index iso");
        let entry = index.lookup("a.txt").expect("a entry");
        assert_eq!(entry.size, b"second-longer".len() as u64);
        assert_eq!(
            IsoDriver
                .read_entry(&path, entry, Limits::default().max_entry_bytes)
                .expect("read last"),
            b"second-longer"
        );
    }

    #[test]
    fn iso_multi_extent_file_refuses_the_mount() {
        // A file record with the multi-extent flag (byte 25, bit 7) must
        // refuse loudly instead of silently serving the first extent.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("multi.iso");
        let mut image = sovera_testkit::build_minimal_iso(&[("hello.txt", b"hello iso\n")]);
        // The Rock Ridge NM payload for hello.txt sits 49 bytes into its
        // record (33-byte fixed part + 11-byte ISO name + 5-byte NM
        // header) in the testkit layout; the flags byte is at +25.
        let payload = find_subslice(&image, b"hello.txt");
        let record_start = payload - 49;
        image[record_start + 25] |= 0x80;
        std::fs::write(&path, image).expect("write iso");
        assert!(matches!(
            IsoDriver.index(&path, &Limits::default()),
            Err(crate::ArchiveError::UnsupportedFormat(_))
        ));
    }
}
