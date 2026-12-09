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

use std::path::Path;

use crate::guard::Limits;
use crate::index::ArchiveIndex;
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
                let kind = if header.is_directory() {
                    ArchiveEntryKind::Dir
                } else {
                    ArchiveEntryKind::File
                };
                index.insert(ArchiveEntry {
                    inner: normalize_entry_name(&raw_name),
                    kind,
                    size: header.unpacked_size,
                    modified: dos_to_unix(header.file_time),
                    codec: "rar".to_owned(),
                    offset: i as u64,
                    read_only: true,
                });
            }
            Ok(index)
        }

        fn read_entry(&self, source: &Path, entry: &ArchiveEntry) -> Result<Vec<u8>, ArchiveError> {
            let mut archive = unrar::Archive::new(source)
                .open_for_processing()
                .map_err(map_error)?;
            loop {
                let Some(current) = archive.read_header().map_err(map_error)? else {
                    return Err(ArchiveError::NotFound(entry.inner.clone()));
                };
                let raw_name = current
                    .entry()
                    .filename
                    .to_string_lossy()
                    .replace('\\', "/");
                if normalize_entry_name(&raw_name) == entry.inner && !current.entry().is_directory()
                {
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

        fn block(block_type: u8, flags: u16, body: &[u8], add_size: Option<u32>) -> Vec<u8> {
            // HEAD_SIZE counts CRC(2)+TYPE(1)+FLAGS(2)+SIZE(2)+ADD_SIZE?(4)+body.
            let head_size = 7 + add_size.map_or(0, |_| 4) + body.len();
            let mut header: Vec<u8> = Vec::with_capacity(head_size);
            header.push(block_type);
            header.extend_from_slice(&flags.to_le_bytes());
            header.extend_from_slice(&(head_size as u16).to_le_bytes());
            if let Some(add) = add_size {
                header.extend_from_slice(&add.to_le_bytes());
            }
            header.extend_from_slice(body);
            let crc = (crc32(&header) & 0xFFFF) as u16;
            let mut out = crc.to_le_bytes().to_vec();
            out.extend_from_slice(&header);
            out
        }

        let mut bytes = vec![0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x00];
        // MAIN_HEAD (0x73): high pack/unpack sizes, volume flag, reserved.
        bytes.extend(block(0x73, 0x0000, &[0, 0, 0, 0, 0, 0, 0], None));
        // FILE_HEAD (0x74) with 0x8000 (data follows): pack/unpack size, host
        // OS 2 (Unix), file CRC32, DOS time 2024-01-01, version 20, method
        // 0x30 (store), name size, unix mode attr, then the name.
        let dos_date: u16 = ((2024 - 1980) << 9) | (1 << 5) | 1;
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.push(2);
        body.extend_from_slice(&crc32(data).to_le_bytes());
        body.extend_from_slice(&u32::from(dos_date).to_le_bytes());
        body.push(20);
        body.push(0x30);
        body.extend_from_slice(&(name.len() as u16).to_le_bytes());
        body.extend_from_slice(&0o100_644u32.to_le_bytes());
        body.extend_from_slice(name.as_bytes());
        bytes.extend(block(0x74, 0x8000, &body, Some(data.len() as u32)));
        bytes.extend_from_slice(data);
        // END_ARCH_HEAD (0x7B), empty.
        bytes.extend(block(0x7B, 0x0000, &[], None));
        bytes
    }

    #[cfg(feature = "rar")]
    #[test]
    fn rar_driver_lists_and_reads_hand_built_store_archive() {
        use crate::FormatDriver;
        use crate::guard::Limits;
        use crate::rar_backend::RarDriver;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sample.rar");
        std::fs::write(&path, build_rar4_store("hello.txt", b"hello rar\n"))
            .expect("write rar fixture");

        let index = RarDriver
            .index(&path, &Limits::default())
            .expect("index rar");
        let entry = index.lookup("hello.txt").expect("hello entry");
        assert_eq!(entry.size, 10);
        let data = RarDriver.read_entry(&path, entry).expect("read rar entry");
        assert_eq!(data, b"hello rar\n");
    }

    #[test]
    fn rar_stub_refuses_without_the_feature() {
        #[cfg(not(feature = "rar"))]
        {
            use crate::FormatDriver;
            use crate::guard::Limits;
            use crate::rar_backend::RarDriver;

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
