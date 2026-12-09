// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Minimal `sovera archive list|extract` CLI (ADR-0017 D5).
//!
//! Mounts the local archive with workstream A's
//! [`ArchiveRegistry::mount`](sovera_archive::ArchiveRegistry::mount) and
//! walks its [`ArchiveBackend`](sovera_archive::ArchiveBackend) with the
//! `VfsBackend::read_dir`/`open_read` pair: listing reports every entry in
//! the tree, extraction copies files to local paths under the destination
//! directory. Entry names are re-validated with [`safe_join`] before any
//! write, so a hostile archive can never escape the destination even if a
//! backend bug let an unsafe name through; in practice A's mount guard
//! already refuses unsafe entries before indexing. Symlink entries are
//! listed but never materialised (counted as skipped on extract).

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use sovera_archive::{ArchiveBackend, ArchiveError, ArchiveRegistry};
use sovera_vfs::{EntryKind, VfsBackend, VfsPath};
use tokio::io::AsyncReadExt as _;

use crate::{CliError, render_command_json};

/// One entry in `archive list` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchiveEntryInfo {
    /// Inner archive path (`/`-separated, no trailing slash).
    pub name: String,
    /// Entry kind label: `file`, `dir`, `symlink` or `other`.
    pub kind: &'static str,
    /// Uncompressed size in bytes (0 for directories).
    pub size: u64,
    /// Last modification time as Unix seconds, when known.
    pub modified: Option<i64>,
    /// Whether the entry is read-only.
    pub read_only: bool,
}

/// Result document for `archive list`.
#[derive(Serialize)]
struct ArchiveListResult {
    file: String,
    format: String,
    entries: Vec<ArchiveEntryInfo>,
    total: usize,
}

/// Result document for `archive extract`.
#[derive(Serialize)]
struct ArchiveExtractResult {
    file: String,
    dest: String,
    extracted: usize,
    skipped: usize,
    bytes: u64,
}

/// Maps archive errors through the VFS error table A already maintains, so
/// CLI exit codes match the rest of the binary (mount refusal of unsafe
/// entries surfaces as usage 2, missing files as 6, unsupported/encrypted
/// formats as backend 5).
fn archive_to_cli(error: ArchiveError) -> CliError {
    CliError::from(sovera_vfs::VfsError::from(error))
}

/// Mounts `file` in a fresh registry and returns the mount plus its backend.
/// The registry may be dropped: the backend keeps the mount alive.
async fn mount_backend(
    file: &str,
) -> Result<(Arc<sovera_archive::ArchiveMount>, Arc<ArchiveBackend>), CliError> {
    let registry = ArchiveRegistry::new();
    let mount = registry.mount(file).await.map_err(archive_to_cli)?;
    let backend = mount.backend();
    Ok((mount, backend))
}

/// Joins an archive entry name onto `dest`, rejecting absolute paths, drive
/// prefixes, NUL bytes and any `..` component so extraction can never escape
/// the destination directory.
pub(crate) fn safe_join(dest: &Path, inner: &str) -> Result<PathBuf, CliError> {
    let unsafe_name = || CliError::Usage(format!("unsafe archive entry name '{inner}'"));
    if inner.is_empty() || inner.contains('\0') {
        return Err(unsafe_name());
    }
    let bytes = inner.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return Err(unsafe_name());
    }
    let path = Path::new(inner);
    if path.is_absolute() {
        return Err(unsafe_name());
    }
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => return Err(unsafe_name()),
        }
    }
    Ok(dest.join(path))
}

/// Collects `(inner path, entry)` for the whole tree under `dir`, depth
/// first in backend (sorted) order.
fn collect_entries<'a>(
    backend: &'a ArchiveBackend,
    dir: &'a VfsPath,
    prefix: &'a str,
    out: &'a mut Vec<(String, sovera_vfs::Entry)>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CliError>> + Send + 'a>> {
    Box::pin(async move {
        let mut entries = backend.read_dir(dir).await?;
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        for entry in entries {
            let inner = if prefix.is_empty() {
                entry.name.clone()
            } else {
                format!("{prefix}/{}", entry.name)
            };
            let is_dir = entry.kind == EntryKind::Dir;
            out.push((inner.clone(), entry));
            if is_dir {
                let child = VfsPath::archive(archive_oid(dir), &inner);
                collect_entries(backend, &child, &inner, out).await?;
            }
        }
        Ok(())
    })
}

fn archive_oid(path: &VfsPath) -> &str {
    path.archive_parts().map(|(oid, _)| oid).unwrap_or_default()
}

/// `sovera archive list <local-file>`.
///
/// Mounts the archive (format detected from content; guard breaches fail
/// the mount) and lists every indexed entry, directories included.
pub async fn run_archive_list(file: &str, json: bool) -> Result<String, CliError> {
    let (mount, backend) = mount_backend(file).await?;
    let root = VfsPath::archive(mount.oid(), "");
    let mut collected = Vec::new();
    collect_entries(&backend, &root, "", &mut collected).await?;

    let entries: Vec<ArchiveEntryInfo> = collected
        .iter()
        .map(|(inner, entry)| ArchiveEntryInfo {
            name: inner.clone(),
            kind: entry.kind.as_str(),
            size: entry.size,
            modified: entry.modified,
            read_only: entry.read_only,
        })
        .collect();
    if json {
        let total = entries.len();
        render_command_json(
            "archive.list",
            false,
            &ArchiveListResult {
                file: file.to_owned(),
                format: mount.format().as_str().to_owned(),
                entries,
                total,
            },
        )
    } else {
        let mut output = String::new();
        for entry in &entries {
            let label = if entry.kind == "dir" {
                format!("{}/", entry.name)
            } else {
                entry.name.clone()
            };
            output.push_str(&format!("{:>12} {}\n", entry.size, label));
        }
        Ok(output)
    }
}

/// `sovera archive extract <local-file> <dest-dir>`.
///
/// Creates `dest` when missing and copies every regular file entry under
/// it, creating parent directories. Directory entries create directories;
/// symlink and other non-file entries are skipped (counted, never
/// materialised). Every entry name passes [`safe_join`] before any write.
pub async fn run_archive_extract(file: &str, dest: &str, json: bool) -> Result<String, CliError> {
    let (mount, backend) = mount_backend(file).await?;
    let dest_path = Path::new(dest);
    std::fs::create_dir_all(dest_path).map_err(|error| CliError::Io(format!("{dest}: {error}")))?;

    let root = VfsPath::archive(mount.oid(), "");
    let mut collected = Vec::new();
    collect_entries(&backend, &root, "", &mut collected).await?;

    let mut extracted = 0usize;
    let mut skipped = 0usize;
    let mut total_bytes = 0u64;
    for (inner, entry) in &collected {
        let target = safe_join(dest_path, inner)?;
        match entry.kind {
            EntryKind::Dir => {
                std::fs::create_dir_all(&target)
                    .map_err(|error| CliError::Io(format!("{}: {error}", target.display())))?;
            }
            EntryKind::File => {
                let mut reader = backend
                    .open_read(&VfsPath::archive(mount.oid(), inner))
                    .await?;
                let mut data = Vec::new();
                reader
                    .read_to_end(&mut data)
                    .await
                    .map_err(|error| CliError::Io(format!("{inner}: {error}")))?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|error| CliError::Io(format!("{}: {error}", parent.display())))?;
                }
                std::fs::write(&target, &data)
                    .map_err(|error| CliError::Io(format!("{}: {error}", target.display())))?;
                extracted += 1;
                total_bytes = total_bytes.saturating_add(data.len() as u64);
            }
            _ => skipped += 1,
        }
    }

    let result = ArchiveExtractResult {
        file: file.to_owned(),
        dest: dest.to_owned(),
        extracted,
        skipped,
        bytes: total_bytes,
    };
    if json {
        render_command_json("archive.extract", false, &result)
    } else {
        Ok(format!(
            "extracted {} file(s) ({} bytes, {} skipped) to {}\n",
            result.extracted, result.bytes, result.skipped, result.dest
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{run_archive_extract, run_archive_list, safe_join};
    use crate::CliError;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn push_u16(out: &mut Vec<u8>, value: u16) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn push_u32(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    /// Builds a stored-entry ZIP archive in memory (valid central directory
    /// with correct CRCs, readable by the real `zip` backend).
    fn build_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut locals = Vec::new();
        let mut central = Vec::new();
        for (name, data) in files {
            let crc = crc32(data);
            let local_offset = locals.len() as u32;
            push_u32(&mut locals, 0x0403_4b50);
            push_u16(&mut locals, 20);
            push_u16(&mut locals, 0);
            push_u16(&mut locals, 0);
            push_u16(&mut locals, 0);
            push_u16(&mut locals, 0);
            push_u32(&mut locals, crc);
            push_u32(&mut locals, data.len() as u32);
            push_u32(&mut locals, data.len() as u32);
            push_u16(&mut locals, name.len() as u16);
            push_u16(&mut locals, 0);
            locals.extend_from_slice(name.as_bytes());
            locals.extend_from_slice(data);

            push_u32(&mut central, 0x0201_4b50);
            push_u16(&mut central, 20);
            push_u16(&mut central, 20);
            push_u16(&mut central, 0);
            push_u16(&mut central, 0);
            push_u16(&mut central, 0);
            push_u16(&mut central, 0);
            push_u32(&mut central, crc);
            push_u32(&mut central, data.len() as u32);
            push_u32(&mut central, data.len() as u32);
            push_u16(&mut central, name.len() as u16);
            push_u16(&mut central, 0);
            push_u16(&mut central, 0);
            push_u16(&mut central, 0);
            push_u16(&mut central, 0);
            push_u32(&mut central, 0);
            push_u32(&mut central, 0);
            push_u32(&mut central, local_offset);
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = locals.len() as u32;
        let mut out = locals;
        out.extend_from_slice(&central);
        push_u32(&mut out, 0x0605_4b50);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, files.len() as u16);
        push_u16(&mut out, files.len() as u16);
        push_u32(&mut out, central.len() as u32);
        push_u32(&mut out, cd_offset);
        push_u16(&mut out, 0);
        out
    }

    fn write_fixture(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> String {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).expect("write zip fixture");
        path.to_str().expect("UTF-8 path").to_owned()
    }

    #[tokio::test]
    async fn stored_zip_lists_and_extracts_through_the_backend() {
        let dir = tempfile::tempdir().expect("temp dir");
        let zip = write_fixture(
            &dir,
            "sample.zip",
            &build_zip(&[("a.txt", b"hello"), ("dir/b.txt", b"world!")]),
        );
        let dest = dir.path().join("out");
        let dest_str = dest.to_str().expect("UTF-8 path");

        let listed = run_archive_list(&zip, true).await.expect("list succeeds");
        let document: serde_json::Value = serde_json::from_str(&listed).expect("valid JSON");
        assert_eq!(document["schema_version"], 1);
        assert_eq!(document["command"], "archive.list");
        assert_eq!(document["result"]["format"], "zip");
        let entries = document["result"]["entries"].as_array().expect("entries");
        let names: Vec<&str> = entries
            .iter()
            .map(|entry| entry["name"].as_str().expect("name"))
            .collect();
        // `dir` is synthesised from the file prefix by the index.
        assert_eq!(names, ["a.txt", "dir", "dir/b.txt"]);
        assert_eq!(entries[0]["kind"], "file");
        assert_eq!(entries[1]["kind"], "dir");
        assert_eq!(entries[0]["size"], 5);
        assert_eq!(entries[2]["size"], 6);

        let extracted = run_archive_extract(&zip, dest_str, true)
            .await
            .expect("extract succeeds");
        let document: serde_json::Value = serde_json::from_str(&extracted).expect("valid JSON");
        assert_eq!(document["command"], "archive.extract");
        assert_eq!(document["result"]["extracted"], 2);
        assert_eq!(document["result"]["bytes"], 11);
        assert_eq!(
            std::fs::read(dest.join("a.txt")).expect("read a"),
            b"hello".to_vec()
        );
        assert_eq!(
            std::fs::read(dest.join("dir/b.txt")).expect("read b"),
            b"world!".to_vec()
        );
    }

    #[tokio::test]
    async fn traversing_entries_fail_at_mount_before_any_write() {
        let dir = tempfile::tempdir().expect("temp dir");
        let zip = write_fixture(&dir, "evil.zip", &build_zip(&[("../evil.txt", b"pwned")]));
        let dest = dir.path().join("out");
        let error = run_archive_extract(&zip, dest.to_str().expect("UTF-8"), false)
            .await
            .expect_err("traversal entry must be rejected");
        assert!(matches!(error, CliError::Usage(_)), "{error:?}");
        assert!(!dir.path().join("evil.txt").exists());
    }

    #[tokio::test]
    async fn missing_archive_maps_to_not_found() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("nope.zip");
        let error = run_archive_list(missing.to_str().expect("UTF-8"), true)
            .await
            .expect_err("missing archive must fail");
        assert!(matches!(error, CliError::NotFound(_)), "{error:?}");
        assert_eq!(error.exit_code(), 6);
    }

    #[test]
    fn safe_join_rejects_absolute_drive_and_parent_components() {
        let dest = Path::new("/tmp/sovera-dest");
        assert_eq!(
            safe_join(dest, "dir/a.txt").expect("ordinary nested name"),
            dest.join("dir/a.txt")
        );
        for name in [
            "../evil",
            "a/../../evil",
            "/etc/passwd",
            "C:\\evil",
            "a\0b",
            "",
        ] {
            let error = safe_join(dest, name).expect_err("unsafe name must fail");
            assert!(matches!(error, CliError::Usage(_)), "{name:?}: {error:?}");
            assert_eq!(error.exit_code(), 2);
        }
    }
}
