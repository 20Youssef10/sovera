// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! The in-memory index built once per mount (ADR-0017 D1/D2).
//!
//! Entries are stored under normalised inner paths (`/`-separated, no
//! trailing slash on directories). Directories exist in two forms: explicit
//! directory entries recorded by the container, and synthesised directories
//! implied by file prefixes (`a/b/c.txt` implies `a` and `a/b`). Duplicate
//! names — including distinct raw names that collide after normalisation
//! (`a//b` vs `a/b`, `./a` vs `a`) — keep the last occurrence and record a
//! warning. That is the crate-wide duplicate policy: the surviving
//! entry's [`ArchiveEntry::offset`] locator identifies the winning
//! occurrence, and every driver reads by that locator, so the bytes
//! served are always the last occurrence's, never the first name match
//! (audit H-4/M8).

use std::collections::{BTreeMap, HashMap};

/// The kind of an indexed archive entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveEntryKind {
    /// A regular file.
    File,
    /// A directory (explicit or synthesised from a prefix).
    Dir,
    /// A symbolic link. Targets are surfaced by some drivers but never
    /// followed or materialised by this crate (ADR-0017 D3).
    Symlink,
}

/// One indexed entry inside an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// Normalised inner path (`/`-separated, no trailing slash).
    pub inner: String,
    /// Entry kind.
    pub kind: ArchiveEntryKind,
    /// Uncompressed size in bytes (0 for directories).
    pub size: u64,
    /// Last modification time as Unix seconds, when the container reports one.
    pub modified: Option<i64>,
    /// Codec label reported by the driver (`deflate`, `gzip`, `lzma2`, ...).
    pub codec: String,
    /// Format-specific locator: the zip entry index, the tar header offset,
    /// the 7z/rar entry index, or the ISO data byte offset. Only the owning
    /// driver interprets it.
    pub offset: u64,
    /// Whether writes to this entry are refused (always true in read-only
    /// formats).
    pub read_only: bool,
    /// POSIX permission/type bits when the driver reports them (zip unix
    /// mode, tar header mode); `None` where the container has no such
    /// field or the driver does not surface it (7z/rar/iso). Internal:
    /// carried so a repack can preserve modes without widening the
    /// public entry shape further (audit M-23).
    pub(crate) mode: Option<u32>,
    /// Link target for symlink/hardlink entries when the container
    /// records one as text (tar); `None` for regular files and for
    /// containers that store the target as entry bytes (zip — converted
    /// at repack time) or do not surface it.
    pub(crate) link_target: Option<String>,
    /// Whether a link entry is a hard link rather than a symbolic link
    /// (tar records both; the public kind collapses them to `Symlink`).
    pub(crate) link_is_hard: bool,
}

/// A direct child of an indexed directory.
///
/// `entry` is `None` for a directory synthesised from file prefixes, which
/// has no explicit record in the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexChild {
    /// Final path component.
    pub name: String,
    /// The explicit entry, when the container records one.
    pub entry: Option<ArchiveEntry>,
}

/// The full entry index of one mounted archive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveIndex {
    /// Indexed entries in container order (duplicates already resolved).
    pub entries: Vec<ArchiveEntry>,
    /// Non-fatal findings from indexing (duplicate names, skipped items).
    /// Mounts surface these as [`crate::ArchiveMount`] warnings.
    pub warnings: Vec<String>,
    /// Side index from inner path to position in `entries`, maintained by
    /// [`ArchiveIndex::insert`] so indexing and lookup are not quadratic
    /// in the entry count (audit H-6). `entries` is public, so lookups
    /// verify a hit against `entries` and fall back to a scan if a caller
    /// mutated the vector directly.
    positions: HashMap<String, usize>,
}

impl ArchiveIndex {
    /// Creates an empty index.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts `entry`, applying last-wins duplicate handling: an existing
    /// entry with the same inner path is replaced (keeping its position,
    /// taking the new entry's locator) and a warning recorded. Drivers
    /// must then read the surviving occurrence by its locator — see the
    /// module docs for the crate-wide duplicate policy.
    pub fn insert(&mut self, entry: ArchiveEntry) {
        // Verify the side index still describes `entries` (the vector is
        // public); fall through to a scan if it was mutated directly.
        if let Some(&position) = self.positions.get(&entry.inner)
            && self
                .entries
                .get(position)
                .is_some_and(|existing| existing.inner == entry.inner)
        {
            self.warnings.push(format!(
                "duplicate entry '{}': last occurrence wins",
                entry.inner
            ));
            self.entries[position] = entry;
            return;
        }
        if let Some(existing) = self.entries.iter_mut().find(|e| e.inner == entry.inner) {
            self.warnings.push(format!(
                "duplicate entry '{}': last occurrence wins",
                entry.inner
            ));
            *existing = entry;
            self.rebuild_positions();
        } else {
            self.positions
                .insert(entry.inner.clone(), self.entries.len());
            self.entries.push(entry);
        }
    }

    /// Rebuilds the side index from `entries` (first occurrence wins for
    /// position purposes; duplicates should not exist outside direct
    /// mutation of the public vector).
    fn rebuild_positions(&mut self) {
        self.positions.clear();
        for (position, entry) in self.entries.iter().enumerate() {
            self.positions
                .entry(entry.inner.clone())
                .or_insert(position);
        }
    }

    /// Looks up an explicit entry by normalised inner path.
    pub fn lookup(&self, inner: &str) -> Option<&ArchiveEntry> {
        if let Some(&position) = self.positions.get(inner)
            && let Some(entry) = self.entries.get(position)
            && entry.inner == inner
        {
            return Some(entry);
        }
        self.entries.iter().find(|e| e.inner == inner)
    }

    /// Whether `inner` is an existing directory path, explicit or synthesised.
    pub fn is_dir_path(&self, inner: &str) -> bool {
        let inner = inner.trim_end_matches('/');
        if inner.is_empty() {
            return true;
        }
        if matches!(
            self.lookup(inner).map(|e| e.kind),
            Some(ArchiveEntryKind::Dir)
        ) {
            return true;
        }
        let prefix = format!("{inner}/");
        self.entries.iter().any(|e| e.inner.starts_with(&prefix))
    }

    /// Whether `inner` names anything at all (entry or synthesised dir).
    pub fn exists(&self, inner: &str) -> bool {
        self.lookup(inner).is_some() || self.is_dir_path(inner)
    }

    /// Direct children of `prefix` (`""` for the archive root), sorted by
    /// name. Explicit entries win over synthesised directories of the same
    /// name.
    pub fn children(&self, prefix: &str) -> Vec<IndexChild> {
        let prefix = prefix.trim_end_matches('/');
        let mut by_name: BTreeMap<String, Option<ArchiveEntry>> = BTreeMap::new();
        for entry in &self.entries {
            let relative = if prefix.is_empty() {
                entry.inner.as_str()
            } else if let Some(rest) = entry.inner.strip_prefix(prefix) {
                match rest.strip_prefix('/') {
                    Some(rest) => rest,
                    None => continue,
                }
            } else {
                continue;
            };
            if relative.is_empty() {
                continue; // the prefix directory itself
            }
            let child_name = relative.split('/').next().unwrap_or(relative);
            if relative.contains('/') {
                by_name.entry(child_name.to_owned()).or_insert(None);
            } else {
                match by_name.get(child_name) {
                    Some(Some(_)) => {}
                    _ => {
                        by_name.insert(child_name.to_owned(), Some(entry.clone()));
                    }
                }
            }
        }
        by_name
            .into_iter()
            .map(|(name, entry)| IndexChild { name, entry })
            .collect()
    }

    /// Total uncompressed size of all entries (bomb accounting).
    ///
    /// Every recorded entry size counts, whatever its kind: file
    /// payloads and symlink target payloads alike (zip records a
    /// symlink's size as its target length; tar symlink headers carry
    /// 0 with the target in the link name, so they contribute 0).
    /// Repack retains every entry's bytes, so the retained sum —
    /// not just the file sum — is what the mount-time bomb total
    /// must bound. Per-entry caps are unaffected.
    pub fn total_uncompressed(&self) -> u64 {
        self.entries
            .iter()
            .fold(0u64, |total, e| total.saturating_add(e.size))
    }
}

#[cfg(test)]
mod tests {
    use super::{ArchiveEntry, ArchiveEntryKind, ArchiveIndex};

    fn entry(inner: &str, kind: ArchiveEntryKind, size: u64) -> ArchiveEntry {
        ArchiveEntry {
            inner: inner.to_owned(),
            kind,
            size,
            modified: None,
            codec: "test".to_owned(),
            offset: 0,
            read_only: false,
            mode: None,
            link_target: None,
            link_is_hard: false,
        }
    }

    #[test]
    fn children_synthesise_directories_and_prefer_explicit_entries() {
        let mut index = ArchiveIndex::new();
        index.insert(entry("a.txt", ArchiveEntryKind::File, 1));
        index.insert(entry("dir/b.txt", ArchiveEntryKind::File, 2));
        index.insert(entry("dir/sub/c.txt", ArchiveEntryKind::File, 3));

        let root = index.children("");
        let names: Vec<&str> = root.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a.txt", "dir"]);
        // `dir` is synthesised here: no explicit entry.
        assert!(root[1].entry.is_none());
        assert!(index.is_dir_path("dir/sub"));
        assert!(!index.is_dir_path("a.txt"));

        // An explicit directory record upgrades the synthesised child.
        index.insert(entry("dir", ArchiveEntryKind::Dir, 0));
        let root = index.children("");
        let dir = root.iter().find(|c| c.name == "dir").expect("dir child");
        assert_eq!(
            dir.entry.as_ref().expect("explicit dir").kind,
            ArchiveEntryKind::Dir
        );
        let sub = index.children("dir");
        assert_eq!(sub.len(), 2);
        assert_eq!(index.total_uncompressed(), 6);
    }

    #[test]
    fn duplicate_names_last_wins_with_warning() {
        let mut index = ArchiveIndex::new();
        index.insert(entry("a.txt", ArchiveEntryKind::File, 1));
        index.insert(entry("a.txt", ArchiveEntryKind::File, 99));
        assert_eq!(index.lookup("a.txt").expect("entry").size, 99);
        assert_eq!(index.entries.len(), 1);
        assert_eq!(index.warnings.len(), 1);
        assert!(index.warnings[0].contains("a.txt"));
    }

    #[test]
    fn total_uncompressed_includes_symlink_and_dir_sizes() {
        let mut index = ArchiveIndex::new();
        index.insert(entry("a.txt", ArchiveEntryKind::File, 10));
        index.insert(entry("link", ArchiveEntryKind::Symlink, 700));
        index.insert(entry("dir", ArchiveEntryKind::Dir, 5));
        assert_eq!(index.total_uncompressed(), 715);
    }

    #[test]
    fn large_symlink_entries_trip_the_bomb_total() {
        use crate::guard::Limits;

        let limits = Limits::default();
        let mut index = ArchiveIndex::new();
        index.insert(entry(
            "big-link",
            ArchiveEntryKind::Symlink,
            limits.max_total_uncompressed_bytes + 1,
        ));
        let total = index.total_uncompressed();
        assert!(limits.check_bomb(1, total).is_err());
        assert!(limits.check_total_uncompressed(total).is_err());
    }

    #[test]
    fn duplicate_last_occurrence_supplies_the_locator() {
        // The crate-wide policy: readers read by the surviving entry's
        // locator, so the last occurrence's offset must replace the first.
        let mut index = ArchiveIndex::new();
        let mut first = entry("a.txt", ArchiveEntryKind::File, 5);
        first.offset = 10;
        let mut last = entry("a.txt", ArchiveEntryKind::File, 6);
        last.offset = 20;
        index.insert(first);
        index.insert(last);
        let surviving = index.lookup("a.txt").expect("entry");
        assert_eq!(surviving.offset, 20);
        assert_eq!(surviving.size, 6);
    }
}
