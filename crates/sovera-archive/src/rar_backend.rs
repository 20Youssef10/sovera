// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! RAR driver (ADR-0017 D3): read-only, behind the opt-in `rar` feature.
//!
//! With the feature off this module is a stub whose every operation refuses
//! with [`ArchiveError::UnsupportedFormat`], so portable and Android builds
//! never compile `unrar`/`unrar_sys` (the sole native/FFI boundary in this
//! crate, and the reason the feature exists). With it on, listing uses
//! `open_for_listing` and reading re-opens with `open_for_processing`,
//! skipping entries until the requested one is reached.

use crate::guard::Limits;
use crate::{ArchiveError, ArchiveFormat, FormatDriver};

#[cfg(feature = "rar")]
mod imp {
    use super::{ArchiveError, ArchiveFormat, FormatDriver, Limits};
    use crate::guard::{normalize_entry_name, validate_entry_name};
    use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};
    use std::path::Path;

    /// RAR container driver (read-only).
    pub(crate) struct RarDriver;

    fn map_error(error: impl std::fmt::Display) -> ArchiveError {
        // Encrypted detection proper is typed at index time via
        // `FileHeader::is_encrypted` (see `index`); this conversion only
        // covers open/header/read failures, where the unrar error surface
        // used here exposes no typed encrypted signal to match on, so the
        // substring test is a documented last-resort fallback (audit L-11).
        let detail = error.to_string();
        let lower = detail.to_lowercase();
        if lower.contains("password") || lower.contains("encrypt") {
            ArchiveError::Encrypted
        } else {
            ArchiveError::Io(detail)
        }
    }

    /// Decodes a RAR DOS `file_time` (date in the high 16 bits) to Unix time.
    fn dos_to_unix(file_time: u32) -> Option<i64> {
        if file_time == 0 {
            return None;
        }
        let date = (file_time >> 16) as i64;
        let time = (file_time & 0xFFFF) as i64;
        let year = ((date >> 9) & 0x7F) + 1980;
        let month = (date >> 5) & 0xF;
        let day = date & 0x1F;
        let hour = (time >> 11) & 0x1F;
        let minute = (time >> 5) & 0x3F;
        let second = (time & 0x1F) * 2;
        Some(crate::civil_to_unix(year, month, day, hour, minute, second))
    }

    impl FormatDriver for RarDriver {
        fn format(&self) -> ArchiveFormat {
            ArchiveFormat::Rar
        }

        fn index(&self, source: &Path, limits: &Limits) -> Result<ArchiveIndex, ArchiveError> {
            let archive = unrar::Archive::new(source)
                .open_for_listing()
                .map_err(map_error)?;
            let mut index = ArchiveIndex::new();
            for (i, header) in archive.enumerate() {
                limits.check_entry_count(i + 1)?;
                let header = header.map_err(map_error)?;
                if header.is_encrypted() {
                    return Err(ArchiveError::Encrypted);
                }
                let raw_name = header.filename.to_string_lossy().replace('\\', "/");
                validate_entry_name(&raw_name)?;
                let inner = normalize_entry_name(&raw_name);
                if inner.is_empty() {
                    index
                        .warnings
                        .push(format!("skipped rar entry with empty name {raw_name:?}"));
                    continue;
                }
                limits.check_entry_size(header.unpacked_size)?;
                let kind = if header.is_directory() {
                    ArchiveEntryKind::Dir
                } else {
                    ArchiveEntryKind::File
                };
                index.insert(ArchiveEntry {
                    inner,
                    kind,
                    size: header.unpacked_size,
                    modified: dos_to_unix(header.file_time),
                    codec: "rar".to_owned(),
                    offset: i as u64,
                    read_only: true,
                    // RAR is read-only here and the driver does not
                    // surface POSIX modes or link targets.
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
            // Refuse before the (whole-entry allocating) unrar read.
            if entry.size > max_bytes {
                return Err(ArchiveError::BombLimit(format!(
                    "entry of {} bytes exceeds the buffered-read limit of {max_bytes} bytes",
                    entry.size
                )));
            }
            let mut archive = unrar::Archive::new(source)
                .open_for_processing()
                .map_err(map_error)?;
            // Read by recorded position (the listing index), so duplicate
            // names read the last, index-winning occurrence (audit H-4).
            let mut position: u64 = 0;
            loop {
                let Some(current) = archive.read_header().map_err(map_error)? else {
                    return Err(ArchiveError::NotFound(entry.inner.clone()));
                };
                let is_target = position == entry.offset;
                position += 1;
                if is_target {
                    if current.entry().is_directory() {
                        return Err(ArchiveError::Io(format!(
                            "indexed rar entry '{}' at position {} is a directory",
                            entry.inner, entry.offset
                        )));
                    }
                    let raw_name = current
                        .entry()
                        .filename
                        .to_string_lossy()
                        .replace('\\', "/");
                    if normalize_entry_name(&raw_name) != entry.inner {
                        return Err(ArchiveError::Io(format!(
                            "indexed rar entry '{}' at position {} now names {raw_name:?} \
                             (archive changed on disk?)",
                            entry.inner, entry.offset
                        )));
                    }
                    if current.entry().unpacked_size != entry.size {
                        return Err(ArchiveError::Io(format!(
                            "entry size mismatch: index promised {} bytes, \
                             header claims {} bytes",
                            entry.size,
                            current.entry().unpacked_size
                        )));
                    }
                    let (data, _rest) = current.read().map_err(map_error)?;
                    if data.len() as u64 != entry.size {
                        return Err(ArchiveError::Io(format!(
                            "entry size mismatch: index promised {} bytes, read {}",
                            entry.size,
                            data.len()
                        )));
                    }
                    return Ok(data);
                }
                archive = current.skip().map_err(map_error)?;
            }
        }
    }
}

#[cfg(feature = "rar")]
pub(crate) use imp::RarDriver;

#[cfg(not(feature = "rar"))]
mod stub {
    use super::{ArchiveError, ArchiveFormat, FormatDriver, Limits};
    use crate::index::{ArchiveEntry, ArchiveIndex};
    use std::path::Path;

    /// RAR driver placeholder used when the `rar` feature is off.
    pub(crate) struct RarDriver;

    const MESSAGE: &str = "rar reading requires the `rar` feature of sovera-archive";

    impl FormatDriver for RarDriver {
        fn format(&self) -> ArchiveFormat {
            ArchiveFormat::Rar
        }

        fn index(&self, _source: &Path, _limits: &Limits) -> Result<ArchiveIndex, ArchiveError> {
            Err(ArchiveError::UnsupportedFormat(MESSAGE.to_owned()))
        }

        fn read_entry(
            &self,
            _source: &Path,
            _entry: &ArchiveEntry,
            _max_bytes: u64,
        ) -> Result<Vec<u8>, ArchiveError> {
            Err(ArchiveError::UnsupportedFormat(MESSAGE.to_owned()))
        }
    }
}

#[cfg(not(feature = "rar"))]
pub(crate) use stub::RarDriver;

#[cfg(test)]
mod tests {
    // A minimal RAR 4.x archive with one STORE-method entry, built by hand
    // from the format spec (no Rust RAR encoder exists — ADR-0017 D7 asks for
    // a committed tiny sample.rar with documented provenance; this test
    // instead synthesises the spec bytes so the fixture's provenance is the
    // builder below). If UnRAR's reader ever rejects these bytes, replace the
    // builder with a `rar a` CLI-produced sample.rar fixture.
    #[cfg(feature = "rar")]
    fn build_rar4_store(name: &str, data: &[u8]) -> Vec<u8> {
        build_rar4_store_multi(&[(name, data)])
    }

    #[cfg(feature = "rar")]
    fn build_rar4_store_multi(entries: &[(&str, &[u8])]) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut table = [0u32; 256];
            for (i, slot) in table.iter_mut().enumerate() {
                let mut crc = i as u32;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        0xEDB8_8320 ^ (crc >> 1)
                    } else {
                        crc >> 1
                    };
                }
                *slot = crc;
            }
            let mut crc = 0xFFFF_FFFFu32;
            for &byte in bytes {
                crc = table[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
            }
            crc ^ 0xFFFF_FFFF
        }

        // One RAR4 block: HEAD_CRC(2 LE) = low16(CRC32(HEAD_TYPE..end of
        // header)), then TYPE(1), FLAGS(2 LE), HEAD_SIZE(2 LE) — the total
        // header size including the CRC field — then the body. There is no
        // ADD_SIZE field in this fixture's blocks (flags 0x0000 throughout).
        fn block(block_type: u8, flags: u16, body: &[u8]) -> Vec<u8> {
            let head_size = 7 + body.len();
            let mut header: Vec<u8> = Vec::with_capacity(head_size);
            header.push(block_type);
            header.extend_from_slice(&flags.to_le_bytes());
            header.extend_from_slice(&(head_size as u16).to_le_bytes());
            header.extend_from_slice(body);
            let crc = (crc32(&header) & 0xFFFF) as u16;
            let mut out = crc.to_le_bytes().to_vec();
            out.extend_from_slice(&header);
            out
        }

        let mut bytes = vec![0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x00];
        // MAIN_HEAD (0x73), HEAD_SIZE=13: 6 reserved body bytes
        // (RESERVED1 u16 + RESERVED2 u32, both zero).
        bytes.extend(block(0x73, 0x0000, &[0u8; 6]));
        for (name, data) in entries {
            // FILE_HEAD (0x74), HEAD_FLAGS=0x0000, HEAD_SIZE = 7 + 25 + name_len:
            // PACK_SIZE(4), UNP_SIZE(4), HOST_OS(1)=2 (Unix), FILE_CRC(4),
            // FTIME(4)=0, UNP_VER(1)=0x1D, METHOD(1)=0x30 (store),
            // NAME_SIZE(2), ATTR(4)=0, filename bytes (no NUL terminator).
            let mut body: Vec<u8> = Vec::new();
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.push(2);
            body.extend_from_slice(&crc32(data).to_le_bytes());
            body.extend_from_slice(&0u32.to_le_bytes());
            body.push(0x1D);
            body.push(0x30);
            body.extend_from_slice(&(name.len() as u16).to_le_bytes());
            body.extend_from_slice(&0u32.to_le_bytes());
            body.extend_from_slice(name.as_bytes());
            debug_assert_eq!(body.len(), 25 + name.len());
            bytes.extend(block(0x74, 0x0000, &body));
            // Stored payload follows the file header immediately.
            bytes.extend_from_slice(data);
        }
        // END_ARCH_HEAD (0x7B), HEAD_SIZE=7, empty body.
        bytes.extend(block(0x7B, 0x0000, &[]));
        bytes
    }

    #[cfg(feature = "rar")]
    #[test]
    fn rar_driver_lists_and_reads_hand_built_store_archive() {
        use crate::guard::Limits;
        use crate::rar_backend::RarDriver;
        use crate::FormatDriver;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sample.rar");
        std::fs::write(&path, build_rar4_store("hello.txt", b"hello rar\n"))
            .expect("write rar fixture");

        let index = RarDriver
            .index(&path, &Limits::default())
            .expect("index rar");
        let entry = index.lookup("hello.txt").expect("hello entry");
        assert_eq!(entry.size, 10);
        let data = RarDriver
            .read_entry(&path, entry, Limits::default().max_entry_bytes)
            .expect("read rar entry");
        assert_eq!(data, b"hello rar\n");
        // Buffered cap refuses before UnRAR allocates the entry.
        assert!(matches!(
            RarDriver.read_entry(&path, entry, 3),
            Err(crate::ArchiveError::BombLimit(_))
        ));
    }

    #[cfg(feature = "rar")]
    #[test]
    fn rar_duplicate_names_read_the_last_occurrence() {
        use crate::guard::Limits;
        use crate::rar_backend::RarDriver;
        use crate::FormatDriver;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dup.rar");
        std::fs::write(
            &path,
            build_rar4_store_multi(&[("a.txt", b"first"), ("a.txt", b"second-longer")]),
        )
        .expect("write rar fixture");
        let index = RarDriver
            .index(&path, &Limits::default())
            .expect("index rar");
        assert_eq!(index.entries.len(), 1);
        let entry = index.lookup("a.txt").expect("a entry");
        assert_eq!(
            RarDriver
                .read_entry(&path, entry, Limits::default().max_entry_bytes)
                .expect("read last"),
            b"second-longer"
        );
    }

    #[test]
    fn rar_stub_refuses_without_the_feature() {
        #[cfg(not(feature = "rar"))]
        {
            use crate::guard::Limits;
            use crate::rar_backend::RarDriver;
            use crate::FormatDriver;

            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("sample.rar");
            std::fs::write(&path, b"Rar!\x1a\x07\x00").expect("write stub fixture");
            assert!(matches!(
                RarDriver.index(&path, &Limits::default()),
                Err(crate::ArchiveError::UnsupportedFormat(_))
            ));
        }
        #[cfg(feature = "rar")]
        {
            // With the feature on, the hand-built archive test above covers
            // the driver; there is nothing stub-shaped to assert.
        }
    }
}
