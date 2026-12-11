// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Archive mounts and the mount registry (ADR-0017 D2).
//!
//! [`ArchiveRegistry::mount`] takes a local filesystem path, cleans orphan
//! `*.sovera-tmp-*` journal files beside it, detects the format from content
//! magic, and indexes the archive on the blocking pool. The mount id is the
//! first 32 hex chars of the SHA-256 of the canonical source path.
//!
//! Nested mounts address an entry of an already-mounted archive: the entry
//! bytes are materialised to a private temp file (kept for the life of the
//! mount), the id is `sha256(parent_oid ‖ inner)[:32]`, and nesting deeper
//! than 3 is refused with [`crate::ArchiveError::DepthExceeded`]. Temp files
//! of nested mounts live under the OS temp directory and are reclaimed by
//! the usual temp sweep/OS restart; they are never written through the
//! parent mount's journal (nested mounts are writable only for their own
//! materialised copy — see [`crate::write`]).

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::SystemTime;

use tokio::task;

use crate::guard::{Limits, normalize_entry_name, validate_entry_name};
use crate::index::ArchiveIndex;
use crate::{ArchiveBackend, ArchiveError, ArchiveFormat, driver_for, oid_from_bytes};

/// Maximum archive nesting depth (ADR-0017 D2). A top-level mount is depth
/// 1; mounting inside a depth-3 mount is refused.
pub const MAX_DEPTH: u32 = 3;

/// Per-process counter making each nested materialisation directory
/// unique (`<oid>-<pid>-<n>`), so a stale temp file from an earlier
/// process never blocks a fresh mount.
static NESTED_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `(length, modified)` of a mount's source file when its index was
/// built; compared on later reads/repacks so an externally replaced
/// archive fails loudly instead of serving wrong-entry reads from a
/// stale index (audit M-29). This is deliberately the whole stamp: std
/// exposes no portable inode-change time (`Metadata::modified` is
/// portable; ctime exists only behind `std::os::unix` extensions and
/// `Metadata::created` is a birth time some filesystems cannot report),
/// so a stronger stamp would need platform-specific code for marginal
/// gain. A same-length replacement landing within the filesystem's
/// mtime resolution can still evade it — revalidation is fail-loud for
/// ordinary external repacks, not a content hash.
type SourceStamp = (u64, Option<SystemTime>);

/// Snapshot stamp for `path`, if it can be stat'ed.
fn stamp_for(path: &Path) -> Option<SourceStamp> {
    std::fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.len(), metadata.modified().ok()))
}

/// One mounted archive: its index, source location and warning log.
pub struct ArchiveMount {
    oid: String,
    source_path: PathBuf,
    format: ArchiveFormat,
    index: RwLock<ArchiveIndex>,
    warnings: Vec<String>,
    depth: u32,
    limits: Limits,
    /// Stamp of the source as indexed; refreshed by `replace_index`,
    /// invalidated when a post-swap reindex fails (index then describes
    /// no known file and reads must fail until remount).
    source_stamp: Mutex<Option<SourceStamp>>,
    /// Serialises repacks of this mount (snapshot to index install), so
    /// concurrent writers cannot lose updates or install an index
    /// describing the wrong archive (audit H-5).
    write_lock: Mutex<()>,
}

impl ArchiveMount {
    /// The 32-hex mount id used in `sovera://archive/<oid>/...` paths.
    pub fn oid(&self) -> &str {
        &self.oid
    }

    /// Local filesystem path this mount reads from (for nested mounts, the
    /// materialised temp copy).
    pub fn source_path(&self) -> &Path {
        &self.source_path
    }

    /// Container format detected at mount time.
    pub fn format(&self) -> ArchiveFormat {
        self.format
    }

    /// Nesting depth: 1 for a top-level mount, +1 per nested level.
    pub fn depth(&self) -> u32 {
        self.depth
    }

    /// Non-fatal findings recorded while indexing (duplicates, skipped
    /// items). Index warnings are refreshed on every rebuild.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Whether this format accepts journaled repack writes.
    pub fn writable(&self) -> bool {
        self.format.writable()
    }

    /// A snapshot clone of the current index.
    pub fn snapshot(&self) -> ArchiveIndex {
        self.index
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Replaces the index after a successful repack and refreshes the
    /// source stamp to the file the new index was built from.
    pub(crate) fn replace_index(&self, index: ArchiveIndex) {
        *self
            .index
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = index;
        *self
            .source_stamp
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = stamp_for(&self.source_path);
    }

    /// Acquires this mount's write lock (held across a whole repack:
    /// snapshot, swap and index install).
    pub(crate) fn lock_writes(&self) -> MutexGuard<'_, ()> {
        self.write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Fails if the source file no longer matches the stamp taken when
    /// the current index was built (externally replaced or modified, or
    /// a post-swap reindex failed and the stamp was invalidated).
    pub(crate) fn verify_source_unchanged(&self) -> Result<(), ArchiveError> {
        let recorded = *self
            .source_stamp
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match recorded {
            Some(recorded) if stamp_for(&self.source_path) == Some(recorded) => Ok(()),
            Some(_) => Err(ArchiveError::Io(format!(
                "archive source {} changed on disk since mount; remount required",
                self.source_path.display()
            ))),
            None => Err(ArchiveError::Io(format!(
                "archive source {} has no valid mount stamp; remount required",
                self.source_path.display()
            ))),
        }
    }

    /// Invalidates the source stamp (used when a repack swapped the
    /// source file but reindexing it failed, so the mounted index
    /// describes no current file).
    pub(crate) fn invalidate_source_stamp(&self) {
        *self
            .source_stamp
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// The guard limits this mount was indexed under.
    pub(crate) fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Builds the VFS backend serving this mount under the `archive` scheme.
    pub fn backend(self: &Arc<Self>) -> Arc<ArchiveBackend> {
        Arc::new(ArchiveBackend::new(Arc::clone(self)))
    }
}

/// Registry of live archive mounts, keyed by mount id.
#[derive(Default)]
pub struct ArchiveRegistry {
    mounts: Arc<Mutex<HashMap<String, Arc<ArchiveMount>>>>,
}

impl std::fmt::Debug for ArchiveRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mounts = self
            .mounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut oids: Vec<&str> = mounts.keys().map(String::as_str).collect();
        oids.sort_unstable();
        formatter
            .debug_struct("ArchiveRegistry")
            .field("oids", &oids)
            .finish()
    }
}

impl ArchiveRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of registered mounts.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether no mounts are registered.
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<ArchiveMount>>> {
        self.mounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Mounts the archive at local filesystem path `locator`.
    ///
    /// Orphan `*.sovera-tmp-*` journal files beside the source are deleted
    /// first (crash leftovers, ADR-0017 D2), the format is detected from
    /// content magic, and the archive is indexed on the blocking pool.
    /// Mounting an already-mounted locator returns the existing mount.
    /// Guard breaches (unsafe entries, too many entries, decompression
    /// bomb) fail the mount.
    pub async fn mount(&self, locator: &str) -> Result<Arc<ArchiveMount>, ArchiveError> {
        let path = PathBuf::from(locator);
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let oid = oid_from_bytes(canonical.as_os_str().as_encoded_bytes());
        if let Some(existing) = self.resolve(&oid) {
            existing.verify_source_unchanged()?;
            return Ok(existing);
        }

        clean_orphan_temps(&canonical);
        let format = detect_format(&canonical)?;
        let index = index_blocking(canonical.clone(), format, Limits::default()).await?;
        checked_mount(self, oid, canonical, format, index, 1, Limits::default())
    }

    /// Mounts the archive stored as entry `inner` of mount `parent_oid`.
    ///
    /// The entry bytes are materialised to a temp file so every driver keeps
    /// its seekable-file contract. Depth is the parent's depth + 1; beyond
    /// [`MAX_DEPTH`] the call fails with [`ArchiveError::DepthExceeded`].
    /// Mounting the same nested entry twice returns the existing mount.
    pub async fn mount_nested(
        &self,
        parent_oid: &str,
        inner: &str,
    ) -> Result<Arc<ArchiveMount>, ArchiveError> {
        let parent = self
            .resolve(parent_oid)
            .ok_or_else(|| ArchiveError::NotFound(format!("archive mount {parent_oid}")))?;
        if parent.depth() >= MAX_DEPTH {
            return Err(ArchiveError::DepthExceeded);
        }
        validate_entry_name(inner)?;
        let inner = normalize_entry_name(inner);
        let mut oid_bytes = parent_oid.as_bytes().to_vec();
        oid_bytes.extend_from_slice(inner.as_bytes());
        let oid = oid_from_bytes(&oid_bytes);
        if let Some(existing) = self.resolve(&oid) {
            existing.verify_source_unchanged()?;
            return Ok(existing);
        }

        let entry = parent
            .snapshot()
            .lookup(&inner)
            .cloned()
            .ok_or_else(|| ArchiveError::NotFound(inner.clone()))?;
        if entry.kind != crate::ArchiveEntryKind::File {
            return Err(ArchiveError::Io(format!(
                "nested mount entry {inner} is not a file"
            )));
        }
        parent.verify_source_unchanged()?;
        let parent_source = parent.source_path().to_path_buf();
        let format = parent.format();
        // Materialisation buffers the entry, so the buffered-read cap
        // applies; larger nested archives are refused, not buffered.
        let max_bytes = parent.limits().max_buffered_entry_bytes;
        let bytes = task::spawn_blocking(move || {
            driver_for(format).read_entry(&parent_source, &entry, max_bytes)
        })
        .await
        .map_err(join_error)??;

        let unique_dir = format!(
            "{oid}-{}-{}",
            std::process::id(),
            NESTED_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir()
            .join("sovera-archive-nested")
            .join(unique_dir);
        std::fs::create_dir_all(&dir)?;
        // Refuse a pre-planted symlinked temp directory escaping the
        // temp root, and create the file with create_new (0600 on Unix)
        // instead of writing through a predictable path (audit H-10/M7).
        let canonical_temp =
            std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let canonical_dir = std::fs::canonicalize(&dir)?;
        if !canonical_dir.starts_with(&canonical_temp) {
            return Err(ArchiveError::Io(format!(
                "nested archive temp directory {} escapes the temp root",
                dir.display()
            )));
        }
        let file_name = inner
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or("archive.bin");
        let source_path = dir.join(file_name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut temp_file = options.open(&source_path)?;
        temp_file.write_all(&bytes)?;
        drop(temp_file);

        let format = detect_format(&source_path)?;
        let limits = parent.limits().clone();
        let index = index_blocking(source_path.clone(), format, limits.clone()).await?;
        let mount = checked_mount(
            self,
            oid,
            source_path,
            format,
            index,
            parent.depth() + 1,
            limits,
        )?;
        Ok(mount)
    }

    /// Returns the mount registered under `oid`, if any.
    pub fn resolve(&self, oid: &str) -> Option<Arc<ArchiveMount>> {
        self.lock().get(oid).cloned()
    }

    /// Builds the backend for `oid`, if that mount is registered.
    pub fn backend_for(&self, oid: &str) -> Option<Arc<ArchiveBackend>> {
        self.resolve(oid).map(|mount| mount.backend())
    }

    fn register(&self, mount: Arc<ArchiveMount>) -> Arc<ArchiveMount> {
        let mut mounts = self.lock();
        Arc::clone(mounts.entry(mount.oid.clone()).or_insert(mount))
    }
}

fn join_error(error: task::JoinError) -> ArchiveError {
    ArchiveError::Io(format!("archive indexing task failed: {error}"))
}

/// Indexes `path` on the blocking pool.
async fn index_blocking(
    path: PathBuf,
    format: ArchiveFormat,
    limits: Limits,
) -> Result<ArchiveIndex, ArchiveError> {
    task::spawn_blocking(move || {
        let index = driver_for(format).index(&path, &limits)?;
        enforce_limits(&path, &index, &limits)?;
        Ok(index)
    })
    .await
    .map_err(join_error)?
}

/// Mount-time limit enforcement: entry count and the separate bomb
/// thresholds (absolute total cap, then ratio above its floor) against
/// the compressed source size. Per-entry sizes were already refused
/// during indexing, before any entry bytes are read.
fn enforce_limits(
    source: &Path,
    index: &ArchiveIndex,
    limits: &Limits,
) -> Result<(), ArchiveError> {
    limits.check_entry_count(index.entries.len())?;
    let compressed = std::fs::metadata(source).map(|m| m.len()).unwrap_or(0);
    limits.check_bomb(compressed, index.total_uncompressed())
}

/// Applies read-only flags for read-only formats, builds the mount and
/// registers it (returning any pre-existing mount for the same id).
#[allow(clippy::too_many_arguments)]
fn checked_mount(
    registry: &ArchiveRegistry,
    oid: String,
    source_path: PathBuf,
    format: ArchiveFormat,
    mut index: ArchiveIndex,
    depth: u32,
    limits: Limits,
) -> Result<Arc<ArchiveMount>, ArchiveError> {
    if !format.writable() {
        for entry in &mut index.entries {
            entry.read_only = true;
        }
    }
    let warnings = index.warnings.clone();
    let mount = Arc::new(ArchiveMount {
        source_stamp: Mutex::new(stamp_for(&source_path)),
        oid,
        source_path,
        format,
        index: RwLock::new(index),
        warnings,
        depth,
        limits,
        write_lock: Mutex::new(()),
    });
    Ok(registry.register(mount))
}

/// Indexes an archive file synchronously. Used by the async mount path (via
/// the blocking pool) and by the journaled repack in [`crate::write`].
pub(crate) fn index_archive(
    source: &Path,
    format: ArchiveFormat,
    limits: &Limits,
) -> Result<ArchiveIndex, ArchiveError> {
    let index = driver_for(format).index(source, limits)?;
    enforce_limits(source, &index, limits)?;
    Ok(index)
}

/// Deletes this source's own `*.sovera-tmp-*` journal leftovers beside
/// `source`: only names starting with `<file name>.sovera-tmp-` (the
/// journal naming scheme in [`crate::write`]) are removed, never an
/// unrelated user file that merely mentions the marker (audit H-9).
fn clean_orphan_temps(source: &Path) {
    let Some(parent) = source.parent() else {
        return;
    };
    let Some(stem) = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return;
    };
    let prefix = format!("{stem}.sovera-tmp-");
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Detects the container format from content magic, falling back to the
/// file extension for tar variants whose compressed magic is ambiguous.
pub(crate) fn detect_format(source: &Path) -> Result<ArchiveFormat, ArchiveError> {
    let mut file = File::open(source).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => ArchiveError::NotFound(source.display().to_string()),
        _ => ArchiveError::Io(error.to_string()),
    })?;
    let mut head = [0u8; 512];
    let read = file.read(&mut head)?;
    let head = &head[..read];

    if starts_with(head, b"PK\x03\x04")
        || starts_with(head, b"PK\x05\x06")
        || starts_with(head, b"PK\x07\x08")
    {
        return Ok(ArchiveFormat::Zip);
    }
    if starts_with(head, b"7z\xbc\xaf\x27\x1c") {
        return Ok(ArchiveFormat::SevenZ);
    }
    if starts_with(head, b"Rar!\x1a\x07\x00") || starts_with(head, b"Rar!\x1a\x07\x01\x00") {
        return Ok(ArchiveFormat::Rar);
    }
    if starts_with(head, &[0x28, 0xB5, 0x2F, 0xFD]) {
        return Ok(ArchiveFormat::TarZstd);
    }
    if starts_with(head, &[0xFD, b'7', b'z', b'X', b'Z', 0x00]) {
        return Ok(ArchiveFormat::TarXz);
    }
    if starts_with(head, b"BZh") {
        return Ok(ArchiveFormat::TarBzip2);
    }
    if starts_with(head, &[0x1F, 0x8B]) {
        return Ok(ArchiveFormat::TarGzip);
    }
    // ISO9660: "CD001" at offset 32769 (sector 16 + 1).
    if file.seek(SeekFrom::Start(32_769)).is_ok() {
        let mut magic = [0u8; 5];
        if file.read_exact(&mut magic).is_ok() && &magic == b"CD001" {
            return Ok(ArchiveFormat::Iso);
        }
    }
    if head.len() >= 262 && &head[257..262] == b"ustar" {
        return Ok(ArchiveFormat::Tar);
    }

    let lower = source.to_string_lossy().to_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        return Ok(ArchiveFormat::TarGzip);
    }
    if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        return Ok(ArchiveFormat::TarXz);
    }
    if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        return Ok(ArchiveFormat::TarZstd);
    }
    if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") {
        return Ok(ArchiveFormat::TarBzip2);
    }
    if lower.ends_with(".tar") {
        return Ok(ArchiveFormat::Tar);
    }
    if lower.ends_with(".zip") {
        return Ok(ArchiveFormat::Zip);
    }
    if lower.ends_with(".7z") {
        return Ok(ArchiveFormat::SevenZ);
    }
    if lower.ends_with(".rar") {
        return Ok(ArchiveFormat::Rar);
    }
    if lower.ends_with(".iso") {
        return Ok(ArchiveFormat::Iso);
    }
    Err(ArchiveError::UnsupportedFormat(format!(
        "unrecognised archive at {}",
        source.display()
    )))
}

fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && &bytes[..prefix.len()] == prefix
}

#[cfg(test)]
mod tests {
    use super::{ArchiveRegistry, detect_format};
    use crate::ArchiveFormat;
    use crate::FormatDriver;
    use crate::write::WriteEntry;
    use crate::zip_backend::ZipDriver;
    use std::path::Path;

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let write_entries: Vec<WriteEntry> = entries
            .iter()
            .map(|(name, data)| WriteEntry {
                name: (*name).to_owned(),
                data: (*data).to_vec(),
                is_dir: false,
                modified: None,
                mode: None,
                link_target: None,
                link_is_hard: false,
            })
            .collect();
        ZipDriver
            .write_archive(path, &write_entries)
            .expect("write zip");
    }

    #[test]
    fn detect_format_by_magic_and_extension() {
        let dir = tempfile::tempdir().expect("tempdir");
        let iso = dir.path().join("disc.iso");
        std::fs::write(&iso, sovera_testkit::build_minimal_iso(&[("a.txt", b"a")]))
            .expect("write iso");
        assert_eq!(detect_format(&iso).expect("iso"), ArchiveFormat::Iso);

        let tar = dir.path().join("plain.tar");
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        builder
            .append_data(&mut header, "a.txt", &b"x"[..])
            .expect("tar entry");
        builder.finish().expect("finish");
        let bytes = builder.into_inner().expect("tar bytes");
        std::fs::write(&tar, bytes).expect("write tar");
        assert_eq!(detect_format(&tar).expect("tar"), ArchiveFormat::Tar);

        let mystery = dir.path().join("mystery.bin");
        std::fs::write(&mystery, b"not an archive").expect("write");
        assert!(detect_format(&mystery).is_err());
    }

    #[tokio::test]
    async fn mount_is_idempotent_and_resolves() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pack.zip");
        write_zip(&path, &[("a.txt", b"alpha")]);
        // A leftover journal orphan must be cleaned by mount.
        let orphan = dir.path().join("pack.zip.sovera-tmp-deadbeef-1-0");
        std::fs::write(&orphan, b"junk").expect("orphan");

        let registry = ArchiveRegistry::new();
        let locator = path.to_string_lossy().into_owned();
        let mount = registry.mount(&locator).await.expect("mount");
        assert!(!orphan.exists(), "orphan journal file cleaned");
        let again = registry.mount(&locator).await.expect("remount");
        assert_eq!(mount.oid(), again.oid());
        assert_eq!(registry.len(), 1);
        assert!(registry.resolve(mount.oid()).is_some());
        assert!(
            registry
                .resolve("00000000000000000000000000000000")
                .is_none()
        );
        assert_eq!(mount.format(), ArchiveFormat::Zip);
        assert_eq!(mount.depth(), 1);
    }

    #[tokio::test]
    async fn nested_mounts_stop_at_depth_three() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layer = |name: &str, entries: Vec<(String, Vec<u8>)>| -> Vec<u8> {
            let path = dir.path().join(name);
            let write_entries: Vec<WriteEntry> = entries
                .into_iter()
                .map(|(n, data)| WriteEntry {
                    name: n,
                    data,
                    is_dir: false,
                    modified: None,
                    mode: None,
                    link_target: None,
                    link_is_hard: false,
                })
                .collect();
            ZipDriver
                .write_archive(&path, &write_entries)
                .expect("layer zip");
            std::fs::read(&path).expect("layer bytes")
        };
        let leaf = layer("leaf.zip", vec![("leaf.txt".into(), b"leaf".to_vec())]);
        let l3 = layer("l3.zip", vec![("l4.zip".into(), leaf)]);
        let l2 = layer("l2.zip", vec![("l3.zip".into(), l3)]);
        let outer_path = dir.path().join("outer.zip");
        write_zip(&outer_path, &[("l2.zip", &l2)]);

        let registry = ArchiveRegistry::new();
        let outer = registry
            .mount(&outer_path.to_string_lossy())
            .await
            .expect("outer mount");
        let m2 = registry
            .mount_nested(outer.oid(), "l2.zip")
            .await
            .expect("depth 2");
        assert_eq!(m2.depth(), 2);
        let m3 = registry
            .mount_nested(m2.oid(), "l3.zip")
            .await
            .expect("depth 3");
        assert_eq!(m3.depth(), 3);
        let too_deep = registry.mount_nested(m3.oid(), "l4.zip").await;
        assert!(matches!(too_deep, Err(crate::ArchiveError::DepthExceeded)));
    }

    #[test]
    fn enforce_limits_refuses_total_over_the_absolute_cap() {
        use super::enforce_limits;
        use crate::guard::Limits;
        use crate::index::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("claims.zip");
        std::fs::write(&path, b"x").expect("write placeholder");
        let mut index = ArchiveIndex::new();
        index.insert(ArchiveEntry {
            inner: "a.bin".to_owned(),
            kind: ArchiveEntryKind::File,
            size: 100,
            modified: None,
            codec: "test".to_owned(),
            offset: 0,
            read_only: false,
            mode: None,
            link_target: None,
            link_is_hard: false,
        });
        // Ratio is 100x over a 1-byte file — over the ratio threshold —
        // and the tightened total cap refuses it independently anyway.
        let tight_total = Limits {
            max_total_uncompressed_bytes: 50,
            bomb_min_bytes: 0,
            ..Limits::default()
        };
        assert!(matches!(
            enforce_limits(&path, &index, &tight_total),
            Err(crate::ArchiveError::BombLimit(_))
        ));
    }
}
