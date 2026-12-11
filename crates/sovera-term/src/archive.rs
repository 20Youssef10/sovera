// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Minimal `sovera archive list|extract` CLI (ADR-0017 D5).
//!
//! Mounts the local archive with workstream A's
//! [`ArchiveRegistry::mount`](sovera_archive::ArchiveRegistry::mount),
//! registers the mounted backend in a core `MountTable`, and walks it
//! through that table with the `VfsBackend::read_dir`/`open_read` pair
//! (audit H1: the face resolves backends via the Layer-1 facade seam):
//! listing reports every entry in
//! the tree, extraction copies files to local paths under the destination
//! directory. Entry names are re-validated with [`safe_join`] before any
//! write, so a hostile archive can never escape the destination even if a
//! backend bug let an unsafe name through; in practice A's mount guard
//! already refuses unsafe entries before indexing. Symlink entries are
//! listed but never materialised (counted as skipped on extract).
//!
//! Extraction additionally (audit H-14/M-16): streams every entry to
//! disk through the backend's capped readers instead of buffering whole
//! entries in memory, enforces a total-bytes budget across the whole
//! extraction, resolves containment against the canonicalised
//! destination (refusing symlink components anywhere under it, not just
//! lexical `..`), preflights every entry — names, containment, budget
//! and overwrite conflicts — before writing anything, and refuses to
//! overwrite existing files unless the caller passes `--overwrite`.
//! A failure mid-extraction is reported with the counts completed so
//! far and never as a success summary. Residual limit: containment is
//! checked component-by-component with `std` metadata, so a local
//! attacker swapping a component for a symlink between the check and
//! the create/write (TOCTOU) is not excluded; that needs no-follow
//! opens in the filesystem layer.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use sovera_archive::{ArchiveError, ArchiveRegistry};
use sovera_core::MountTable;
use sovera_vfs::{EntryKind, VfsBackend, VfsPath};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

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
    /// Existing files replaced under `--overwrite`.
    overwritten: usize,
}

/// Maps archive errors through the VFS error table A already maintains, so
/// CLI exit codes match the rest of the binary (mount refusal of unsafe
/// entries surfaces as usage 2, missing files as 6, unsupported/encrypted
/// formats as backend 5).
fn archive_to_cli(error: ArchiveError) -> CliError {
    CliError::from(sovera_vfs::VfsError::from(error))
}

/// Mounts `file` in a fresh registry and returns the mount plus a
/// core mount table dispatching archive paths to its backend.
///
/// Mounting itself necessarily goes through the archive crate (core
/// deliberately does not depend on it), but every subsequent read
/// resolves through the `MountTable` seam like any other facade path.
/// The registry may be dropped: the mounted backend keeps the mount
/// alive inside the table.
async fn mount_backend(
    file: &str,
) -> Result<(Arc<sovera_archive::ArchiveMount>, MountTable), CliError> {
    let registry = ArchiveRegistry::new();
    let mount = registry.mount(file).await.map_err(archive_to_cli)?;
    let mut mounts = MountTable::with_local_backend();
    mounts.mount_archive(
        mount.oid().to_string(),
        mount.backend() as Arc<dyn VfsBackend>,
    );
    Ok((mount, mounts))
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
    mounts: &'a MountTable,
    dir: &'a VfsPath,
    prefix: &'a str,
    out: &'a mut Vec<(String, sovera_vfs::Entry)>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CliError>> + Send + 'a>> {
    Box::pin(async move {
        let backend = mounts.backend_for(dir).map_err(CliError::from)?;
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
                collect_entries(mounts, &child, &inner, out).await?;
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
    let (mount, mounts) = mount_backend(file).await?;
    let root = VfsPath::archive(mount.oid(), "");
    let mut collected = Vec::new();
    collect_entries(&mounts, &root, "", &mut collected).await?;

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

/// Total uncompressed-bytes budget for one extraction: the archive
/// mount's own total cap, re-enforced here against claimed sizes in
/// preflight and against bytes actually streamed (audit H-14), so a
/// lying backend header cannot put more than this many bytes on disk.
fn extract_total_budget() -> u64 {
    sovera_archive::Limits::default().max_total_uncompressed_bytes
}

/// Refuses a claimed extraction total above [`extract_total_budget`].
fn ensure_within_extract_budget(claimed_total: u64) -> Result<(), CliError> {
    let budget = extract_total_budget();
    if claimed_total > budget {
        return Err(CliError::Io(format!(
            "extraction refused: {claimed_total} uncompressed bytes exceeds the \
             total extraction budget of {budget} bytes"
        )));
    }
    Ok(())
}

/// Checks that `target` (lexically under `dest`, via [`safe_join`])
/// stays under the canonicalised destination: every existing component
/// below the destination must not be a symbolic link, and an existing
/// target must canonicalise inside the destination (audit M-16 — the
/// pre-seeded symlink escape that purely lexical checks miss).
fn ensure_contained(canonical_dest: &Path, dest: &Path, target: &Path) -> Result<(), CliError> {
    let relative = target.strip_prefix(dest).map_err(|_| {
        CliError::Usage(format!(
            "archive entry path '{}' escapes the destination",
            target.display()
        ))
    })?;
    let mut current = canonical_dest.to_path_buf();
    for component in relative.components() {
        let name = match component {
            Component::Normal(name) => name,
            Component::CurDir => continue,
            _ => {
                return Err(CliError::Usage(format!(
                    "archive entry path '{}' escapes the destination",
                    target.display()
                )));
            }
        };
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(CliError::Usage(format!(
                    "archive entry path '{}' passes through a symbolic link \
                     in the destination ('{}')",
                    target.display(),
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(CliError::Io(format!("{}: {error}", current.display())));
            }
        }
    }
    if current.exists() {
        let canonical = std::fs::canonicalize(&current)
            .map_err(|error| CliError::Io(format!("{}: {error}", current.display())))?;
        if !canonical.starts_with(canonical_dest) {
            return Err(CliError::Usage(format!(
                "archive entry path '{}' escapes the destination",
                target.display()
            )));
        }
    }
    Ok(())
}

/// Creates `target` (a directory at or below `dest`) component by
/// component, refusing symbolic-link or non-directory components
/// instead of following them the way `create_dir_all` would.
fn ensure_dir_path(canonical_dest: &Path, dest: &Path, target: &Path) -> Result<(), CliError> {
    let relative = target.strip_prefix(dest).map_err(|_| {
        CliError::Usage(format!(
            "archive entry path '{}' escapes the destination",
            target.display()
        ))
    })?;
    let mut current = canonical_dest.to_path_buf();
    for component in relative.components() {
        let name = match component {
            Component::Normal(name) => name,
            Component::CurDir => continue,
            _ => {
                return Err(CliError::Usage(format!(
                    "archive entry path '{}' escapes the destination",
                    target.display()
                )));
            }
        };
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(CliError::Usage(format!(
                    "archive entry path '{}' passes through a symbolic link \
                     in the destination ('{}')",
                    target.display(),
                    current.display()
                )));
            }
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(CliError::Io(format!(
                    "{}: exists and is not a directory",
                    current.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current)
                    .map_err(|error| CliError::Io(format!("{}: {error}", current.display())))?;
            }
            Err(error) => {
                return Err(CliError::Io(format!("{}: {error}", current.display())));
            }
        }
    }
    Ok(())
}

/// Wraps a mid-extraction failure with its partial-progress summary,
/// so a late error is never reported as the success document (audit
/// M-16: no silent partial results).
fn stopped_at(inner: &str, error: CliError, extracted: usize, bytes: u64) -> CliError {
    CliError::Io(format!(
        "extraction stopped at '{inner}': {error} \
         (extracted {extracted} file(s), {bytes} bytes so far; \
         the destination may hold a partial tree)"
    ))
}

/// One preflighted extraction step.
struct PlannedEntry {
    inner: String,
    kind: EntryKind,
    target: PathBuf,
    size: u64,
    replace_existing: bool,
}

/// `sovera archive extract <local-file> <dest-dir> [--overwrite]`.
///
/// Creates `dest` when missing and copies every regular file entry
/// under it, streaming each entry to disk within a total-bytes budget
/// (see the module docs). Directory entries create directories;
/// symlink and other non-file entries are skipped (counted, never
/// materialised). Every entry is preflighted — safe name, canonical
/// containment, budget, overwrite conflicts — before anything is
/// written; without `overwrite` an existing destination file is a
/// refusal, never a silent truncation.
pub async fn run_archive_extract(
    file: &str,
    dest: &str,
    overwrite: bool,
    json: bool,
) -> Result<String, CliError> {
    let (mount, mounts) = mount_backend(file).await?;
    let dest_path = Path::new(dest);
    std::fs::create_dir_all(dest_path).map_err(|error| CliError::Io(format!("{dest}: {error}")))?;
    let canonical_dest = std::fs::canonicalize(dest_path)
        .map_err(|error| CliError::Io(format!("{dest}: {error}")))?;

    let root = VfsPath::archive(mount.oid(), "");
    let mut collected = Vec::new();
    collect_entries(&mounts, &root, "", &mut collected).await?;

    // Preflight: fail before writing anything when a name escapes, a
    // component is a planted symlink, the claimed total breaches the
    // budget, or a target file already exists without `--overwrite`.
    let mut planned_entries: Vec<PlannedEntry> = Vec::with_capacity(collected.len());
    let mut claimed_total = 0u64;
    for (inner, entry) in &collected {
        let target = safe_join(dest_path, inner)?;
        ensure_contained(&canonical_dest, dest_path, &target)?;
        let mut replace_existing = false;
        match entry.kind {
            EntryKind::File => {
                claimed_total = claimed_total.saturating_add(entry.size);
                match std::fs::symlink_metadata(&target) {
                    Ok(metadata) if metadata.is_dir() => {
                        return Err(CliError::Io(format!(
                            "{}: cannot overwrite a directory with a file entry",
                            target.display()
                        )));
                    }
                    Ok(_) => {
                        if !overwrite {
                            return Err(CliError::Usage(format!(
                                "refusing to overwrite existing file '{}' \
                                 (pass --overwrite to replace it)",
                                target.display()
                            )));
                        }
                        replace_existing = true;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(CliError::Io(format!("{}: {error}", target.display())));
                    }
                }
            }
            EntryKind::Dir => match std::fs::symlink_metadata(&target) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(CliError::Io(format!(
                        "{}: exists and is not a directory",
                        target.display()
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(CliError::Io(format!("{}: {error}", target.display())));
                }
            },
            _ => {}
        }
        planned_entries.push(PlannedEntry {
            inner: inner.clone(),
            kind: entry.kind.clone(),
            target,
            size: entry.size,
            replace_existing,
        });
    }
    ensure_within_extract_budget(claimed_total)?;

    let mut extracted = 0usize;
    let mut skipped = 0usize;
    let mut overwritten = 0usize;
    let mut total_bytes = 0u64;
    for planned in &planned_entries {
        match planned.kind {
            EntryKind::Dir => {
                ensure_dir_path(&canonical_dest, dest_path, &planned.target)
                    .map_err(|error| stopped_at(&planned.inner, error, extracted, total_bytes))?;
            }
            EntryKind::File => {
                if let Some(parent) = planned.target.parent() {
                    ensure_dir_path(&canonical_dest, dest_path, parent).map_err(|error| {
                        stopped_at(&planned.inner, error, extracted, total_bytes)
                    })?;
                }
                let entry_path = VfsPath::archive(mount.oid(), &planned.inner);
                let entry_backend = match mounts.backend_for(&entry_path) {
                    Ok(backend) => backend,
                    Err(error) => {
                        return Err(stopped_at(
                            &planned.inner,
                            CliError::from(error),
                            extracted,
                            total_bytes,
                        ));
                    }
                };
                let reader = entry_backend
                    .open_read(&entry_path)
                    .await
                    .map_err(|error| {
                        stopped_at(
                            &planned.inner,
                            CliError::from(error),
                            extracted,
                            total_bytes,
                        )
                    })?;
                let mut options = tokio::fs::OpenOptions::new();
                options.write(true);
                if planned.replace_existing {
                    options.create(true).truncate(true);
                } else {
                    // Exclusive create: preflight said the path was
                    // absent, and this keeps it that way even if a
                    // file races in afterwards.
                    options.create_new(true);
                }
                let mut output = options.open(&planned.target).await.map_err(|error| {
                    stopped_at(
                        &planned.inner,
                        CliError::Io(format!("{}: {error}", planned.target.display())),
                        extracted,
                        total_bytes,
                    )
                })?;
                // Stream, never buffer: read at most one byte past the
                // claimed size (and past the remaining budget), then
                // require the exact claimed size, so an understated
                // header cannot write past its claim unnoticed.
                let remaining = extract_total_budget().saturating_sub(total_bytes);
                let limit = planned.size.min(remaining).saturating_add(1);
                let mut limited = reader.take(limit);
                let copied = tokio::io::copy(&mut limited, &mut output).await;
                let copied = match copied {
                    Ok(copied) => copied,
                    Err(error) => {
                        let _ = std::fs::remove_file(&planned.target);
                        return Err(stopped_at(
                            &planned.inner,
                            CliError::Io(format!("{}: {error}", planned.inner)),
                            extracted,
                            total_bytes,
                        ));
                    }
                };
                if let Err(error) = output.flush().await {
                    let _ = std::fs::remove_file(&planned.target);
                    return Err(stopped_at(
                        &planned.inner,
                        CliError::Io(format!("{}: {error}", planned.target.display())),
                        extracted,
                        total_bytes,
                    ));
                }
                if copied != planned.size {
                    let _ = std::fs::remove_file(&planned.target);
                    return Err(stopped_at(
                        &planned.inner,
                        CliError::Io(format!(
                            "entry size mismatch: archive claims {} bytes, \
                             extraction wrote {copied}",
                            planned.size
                        )),
                        extracted,
                        total_bytes,
                    ));
                }
                extracted += 1;
                total_bytes = total_bytes.saturating_add(copied);
                if planned.replace_existing {
                    overwritten += 1;
                }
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
        overwritten,
    };
    if json {
        render_command_json("archive.extract", false, &result)
    } else {
        Ok(format!(
            "extracted {} file(s) ({} bytes, {} skipped, {} overwritten) to {}\n",
            result.extracted, result.bytes, result.skipped, result.overwritten, result.dest
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        ensure_within_extract_budget, extract_total_budget, run_archive_extract, run_archive_list,
        safe_join,
    };
    use crate::CliError;

    /// Writes a stored-entry ZIP fixture with the real `zip` crate writer,
    /// so the bytes are exactly what the backend's reader accepts.
    fn write_fixture(dir: &tempfile::TempDir, name: &str, files: &[(&str, &[u8])]) -> String {
        use std::io::Write as _;

        let path = dir.path().join(name);
        let file = std::fs::File::create(&path).expect("create zip fixture");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (entry_name, data) in files {
            writer
                .start_file(entry_name.to_owned(), options)
                .expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip fixture");
        path.to_str().expect("UTF-8 path").to_owned()
    }

    /// Writes a ZIP whose single entry name traverses upwards. The writer
    /// validates names on write, so a same-length placeholder name is
    /// written first and patched in place afterwards — entry names are
    /// stored verbatim in the local and central headers, so lengths,
    /// offsets and CRCs (over data, not names) stay valid.
    fn write_traversal_fixture(dir: &tempfile::TempDir) -> String {
        let path = write_fixture(dir, "evil.zip", &[("aa/evil.txt", b"pwned")]);
        let mut bytes = std::fs::read(&path).expect("read zip fixture");
        const FROM: &[u8] = b"aa/evil.txt";
        const TO: &[u8] = b"../evil.txt";
        assert_eq!(FROM.len(), TO.len());
        let mut at = 0;
        while at + FROM.len() <= bytes.len() {
            if &bytes[at..at + FROM.len()] == FROM {
                bytes[at..at + FROM.len()].copy_from_slice(TO);
            }
            at += 1;
        }
        std::fs::write(&path, &bytes).expect("patch traversal name");
        path
    }

    #[tokio::test]
    async fn stored_zip_lists_and_extracts_through_the_backend() {
        let dir = tempfile::tempdir().expect("temp dir");
        let zip = write_fixture(
            &dir,
            "sample.zip",
            &[("a.txt", b"hello"), ("dir/b.txt", b"world!")],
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

        let extracted = run_archive_extract(&zip, dest_str, false, true)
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
        let zip = write_traversal_fixture(&dir);
        let dest = dir.path().join("out");
        let error = run_archive_extract(&zip, dest.to_str().expect("UTF-8"), false, false)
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

    #[tokio::test]
    async fn extract_refuses_existing_files_before_writing_anything() {
        let dir = tempfile::tempdir().expect("temp dir");
        let zip = write_fixture(
            &dir,
            "sample.zip",
            &[("a.txt", b"hello"), ("dir/b.txt", b"world!")],
        );
        let dest = dir.path().join("out");
        std::fs::create_dir_all(dest.join("dir")).expect("create dest dir");
        std::fs::write(dest.join("dir/b.txt"), b"keep me").expect("pre-existing file");

        let error = run_archive_extract(&zip, dest.to_str().expect("UTF-8"), false, true)
            .await
            .expect_err("existing target must be refused without --overwrite");
        assert!(matches!(error, CliError::Usage(_)), "{error:?}");
        // Preflight runs before any write: even the uncontested first
        // entry must not have been extracted.
        assert!(!dest.join("a.txt").exists());
        assert_eq!(
            std::fs::read(dest.join("dir/b.txt")).expect("read pre-existing"),
            b"keep me".to_vec()
        );
    }

    #[tokio::test]
    async fn extract_with_overwrite_replaces_existing_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let zip = write_fixture(
            &dir,
            "sample.zip",
            &[("a.txt", b"hello"), ("dir/b.txt", b"world!")],
        );
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).expect("create dest");
        std::fs::write(dest.join("a.txt"), b"old").expect("pre-existing file");

        let extracted = run_archive_extract(&zip, dest.to_str().expect("UTF-8"), true, true)
            .await
            .expect("overwrite extract succeeds");
        let document: serde_json::Value = serde_json::from_str(&extracted).expect("valid JSON");
        assert_eq!(document["result"]["extracted"], 2);
        assert_eq!(document["result"]["overwritten"], 1);
        assert_eq!(
            std::fs::read(dest.join("a.txt")).expect("read a"),
            b"hello".to_vec()
        );
        assert_eq!(
            std::fs::read(dest.join("dir/b.txt")).expect("read b"),
            b"world!".to_vec()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn extract_refuses_symlinked_destination_components() {
        let dir = tempfile::tempdir().expect("temp dir");
        let zip = write_fixture(&dir, "linked.zip", &[("link/evil.txt", b"pwned")]);
        let dest = dir.path().join("out");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&dest).expect("create dest");
        std::fs::create_dir_all(&outside).expect("create outside");
        std::os::unix::fs::symlink(&outside, dest.join("link")).expect("plant symlink");

        let error = run_archive_extract(&zip, dest.to_str().expect("UTF-8"), false, true)
            .await
            .expect_err("symlinked component must be refused");
        assert!(matches!(error, CliError::Usage(_)), "{error:?}");
        assert!(!outside.join("evil.txt").exists());
    }

    #[test]
    fn extract_budget_refuses_overclaimed_totals() {
        let budget = extract_total_budget();
        assert!(ensure_within_extract_budget(budget).is_ok());
        let error = ensure_within_extract_budget(budget + 1)
            .expect_err("over-budget claim must be refused");
        assert!(matches!(error, CliError::Io(_)), "{error:?}");
        assert_eq!(error.exit_code(), 3);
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
