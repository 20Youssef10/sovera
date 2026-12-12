// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! The desktop library aggregation service.
//!
//! [`DesktopLibraryProvider`] walks the local paths of the
//! [`RootAvailability::Ready`] entries in a storage-roots catalogue
//! (see [`crate::roots`]) and returns one bounded page of files for a
//! [`LibraryCollection`]. It is the desktop half of the library
//! design in `docs/explorer/2026-12-11/02-backend-architecture.md`
//! (§2 principles, §4.2 walk provider, §4.5 bounds), reduced to the
//! fixed synchronous contract the Android MediaStore provider slice
//! implements against the same [`LibraryProvider`] trait: there is
//! deliberately no cursor, generation or diagnostic list in this
//! version — a page is the items found, whether the scan was cut
//! short, and how many unreadable entries were skipped.
//!
//! The walk is implemented locally with `std::fs` rather than by
//! depending on `sovera-search`: this crate's `Cargo.toml` lists
//! `sovera-search` only as a dev-dependency (for budget tests), and
//! the production library must not link the search crate into every
//! face merely to list directories. The rules mirror the search
//! walk where they matter — depth-first, symlinked directories are
//! not followed, and one bad entry never aborts the query — but
//! nothing here is coupled to that crate.
//!
//! # Which roots are walked
//!
//! Only `Ready` roots with a non-empty path contribute files.
//! Roots with `path: None` (the virtual trash and network entries)
//! and roots in any other availability state (`Missing`,
//! `NeedsGrant`, `Revoked`, `Unmounted`, `ReadOnly`) are skipped
//! silently: absence of permission is a state, not an error, and a
//! skipped root contributes neither items nor `skipped_errors`.
//! A `Ready` root whose path cannot be read (it vanished, or the
//! OS refuses) counts as one skipped error and the query still
//! returns `Ok` with whatever the other roots produced — a single
//! unreadable root never poisons the whole page.
//!
//! # Bounds and ordering
//!
//! - [`MAX_SCAN_ENTRIES`] inspected directory entries per query
//!   (files, directories and symlinks alike); hitting the cap sets
//!   `truncated` and stops the scan. Entries already collected are
//!   still returned.
//! - [`MAX_SCAN_DEPTH`] directory depth below a root (the root
//!   itself is depth 0; a directory at the cap is read, but its
//!   subdirectories are not descended, and pruning them marks the
//!   page `truncated`).
//! - The `limit` argument caps the returned items; `limit == 0`
//!   means [`DEFAULT_LIBRARY_PAGE_LIMIT`]. If more items matched
//!   than the limit admits, the page is `truncated` so a face can
//!   tell the list is partial rather than complete.
//! - Results are deterministic: items are collected, sorted, and
//!   deduplicated by path (overlapping roots such as Home and
//!   Pictures can otherwise report the same file twice). The
//!   sort is by path ascending for the media and document
//!   collections, and for `Recent` by modified time descending
//!   with path ascending as the tie-break (files with no
//!   modified time sort last).
//! - `cancel` is checked before every directory and between
//!   entries; when it is set the scan stops and the items found so
//!   far are returned with `truncated` set.
//!
//! Hidden files and directories are walked like any others: this
//! contract has no hidden-files toggle.
//!
//! # Classification
//!
//! Classification is by the file name's extension — the text after
//! the last `.`, compared case-insensitively — against the tables
//! below, which are the single place the definitions live. A file
//! name with no dot, or a trailing dot, has no extension and
//! appears only in `Recent`. `Recent` itself is purely temporal
//! (a regular file whose `modified` time is strictly after
//! `now - recent_window_days`), whatever its extension, including
//! files with none. The default window is seven days, taken from
//! [`DEFAULT_LIBRARY_RECENT_WINDOW_DAYS`] so the provider and
//! `BehaviourConfig::library_recent_window_days` can never drift
//! apart; pass a different window to
//! [`DesktopLibraryProvider::from_discovered_with_window`] or
//! [`DesktopLibraryProvider::with_recent_window`].
//!
//! # Symlinks
//!
//! Directory symlinks are never followed, so a link cycle cannot
//! loop the scan. A symlink to a regular file is included under
//! the link's own name and extension, with the size and modified
//! time of its target (`std::fs::metadata` follows the link). A
//! broken symlink, or one whose target cannot be read, counts as
//! one skipped error, exactly like any other unreadable file.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sovera_vfs::{VfsError, VfsPath};

use crate::config::DEFAULT_LIBRARY_RECENT_WINDOW_DAYS;
use crate::roots::{RootAvailability, RootEntry, discover_roots};

/// Maximum directory entries inspected by one library query.
///
/// Counting every entry (not only files) bounds the pathological
/// cases too — a tree of empty directories costs the same budget
/// as a tree of files. When the cap is hit the scan stops, the
/// page is marked `truncated`, and the items collected so far are
/// still returned.
pub const MAX_SCAN_ENTRIES: usize = 100_000;

/// Maximum directory depth descended below a root.
///
/// The root itself is depth 0 and is always read. A directory at
/// this depth is read, but its subdirectories are not descended;
/// pruning them marks the page `truncated`. The cap also bounds
/// the recursion depth of the walk.
pub const MAX_SCAN_DEPTH: usize = 32;

/// Page size used when a query passes `limit == 0`.
pub const DEFAULT_LIBRARY_PAGE_LIMIT: usize = 512;

/// Image file extensions (compared case-insensitively).
///
/// Current still and phone formats (`avif`, `heic`, `webp`) sit
/// alongside the long-standing raster formats and `svg`, the one
/// vector format users routinely keep as a picture rather than as
/// a document.
const IMAGE_EXTENSIONS: &[&str] = &[
    "avif", "bmp", "gif", "heic", "jpeg", "jpg", "png", "svg", "webp",
];

/// Audio file extensions (compared case-insensitively).
const AUDIO_EXTENSIONS: &[&str] = &["aac", "flac", "m4a", "mp3", "ogg", "opus", "wav"];

/// Video file extensions (compared case-insensitively).
const VIDEO_EXTENSIONS: &[&str] = &["avi", "m4v", "mkv", "mov", "mp4", "webm"];

/// Document file extensions (compared case-insensitively):
/// office formats, PDF, and the plain-text forms users browse as
/// documents (`txt`, `md`, `rtf`, `csv`).
const DOCUMENT_EXTENSIONS: &[&str] = &[
    "csv", "doc", "docx", "md", "odt", "pdf", "ppt", "pptx", "rtf", "txt", "xls", "xlsx",
];

/// One library collection a face can ask a provider for.
///
/// `Recent` is not classified by extension: it is every regular
/// file modified inside the provider's recent window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LibraryCollection {
    /// Still pictures, by image extension.
    Images,
    /// Sound recordings, by audio extension.
    Audio,
    /// Moving pictures, by video extension.
    Videos,
    /// Office and text files, by document extension.
    Documents,
    /// Files modified within the recent window, newest first.
    Recent,
}

/// One file found by a library query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryItem {
    /// The file's path in [`VfsPath`] string form (the `local`
    /// scheme's stored text), so a face can open it through the
    /// ordinary session machinery without knowing the provider.
    pub path: String,
    /// The file's own name (the last path component), lossily
    /// decoded.
    pub name: String,
    /// Size in bytes, or `None` when the filesystem did not report
    /// one. For a file symlink this is the target's size.
    pub size: Option<u64>,
    /// Modified time in Unix seconds, or `None` when the
    /// filesystem did not report one.
    pub modified: Option<i64>,
    /// The collection this item was queried as. Every item in a
    /// page carries the page's collection; a file that belongs to
    /// several collections is reported again by each query that
    /// matches it.
    pub collection: LibraryCollection,
}

/// One bounded page of library results.
///
/// `items` is always in the provider's deterministic order (see
/// the module docs). `truncated` means the page is partial: the
/// scan cap or the depth cap was hit, the scan was cancelled, or
/// more items matched than `limit` admitted. `skipped_errors`
/// counts entries the provider could not read (unreadable
/// directories or files, broken symlinks, an unreadable root);
/// skipped roots that were never `Ready` are states, not errors,
/// and are not counted here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryPage {
    /// The items in this page, in deterministic order.
    pub items: Vec<LibraryItem>,
    /// Whether the complete result set is larger than this page.
    pub truncated: bool,
    /// How many unreadable entries were skipped while scanning.
    pub skipped_errors: usize,
}

/// A source of library pages: the desktop filesystem walk here,
/// the Android MediaStore queries in the following slice.
///
/// The trait is synchronous and object-safe by construction (no
/// generics, no `async`, no `Self` by value), so faces can hold a
/// provider as `Arc<dyn LibraryProvider>` and call it from a
/// worker thread. Implementations hand back partial pages rather
/// than errors for per-entry failures; `Err` is reserved for
/// failures that mean no page could be produced at all.
pub trait LibraryProvider: Send + Sync {
    /// Returns up to `limit` items of `collection` (the provider's
    /// default page size when `limit` is 0), stopping early when
    /// `cancel` is set and returning what was found so far.
    fn query(
        &self,
        collection: LibraryCollection,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<LibraryPage, VfsError>;
}

/// The desktop library provider: a bounded `std::fs` walk over a
/// storage-roots catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopLibraryProvider {
    /// The catalogue to walk. Only `Ready` entries with a path
    /// contribute (see the module docs).
    pub roots: Vec<RootEntry>,
    /// Age window, in days, for the `Recent` collection. Defaults
    /// to [`DEFAULT_LIBRARY_RECENT_WINDOW_DAYS`] (seven days) via
    /// [`DesktopLibraryProvider::new`] and
    /// [`DesktopLibraryProvider::from_discovered`]; a window of 0
    /// admits only future-dated files, which in practice means an
    /// empty `Recent` collection.
    pub recent_window_days: u32,
}

impl DesktopLibraryProvider {
    /// Builds a provider over `roots` with the default recent
    /// window ([`DEFAULT_LIBRARY_RECENT_WINDOW_DAYS`]).
    pub fn new(roots: Vec<RootEntry>) -> Self {
        Self {
            roots,
            recent_window_days: DEFAULT_LIBRARY_RECENT_WINDOW_DAYS,
        }
    }

    /// Builds a provider over the roots [`discover_roots`] finds
    /// on this machine, with the default recent window.
    pub fn from_discovered() -> Self {
        Self::new(discover_roots())
    }

    /// Builds a provider over the discovered roots with an
    /// explicit recent window, in days — the value a face reads
    /// from `BehaviourConfig::library_recent_window_days`.
    pub fn from_discovered_with_window(days: u32) -> Self {
        Self {
            roots: discover_roots(),
            recent_window_days: days,
        }
    }

    /// Returns the provider with its recent window replaced.
    pub fn with_recent_window(mut self, days: u32) -> Self {
        self.recent_window_days = days;
        self
    }
}

impl Default for DesktopLibraryProvider {
    /// An empty catalogue (no roots walked) with the default
    /// recent window.
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl LibraryProvider for DesktopLibraryProvider {
    fn query(
        &self,
        collection: LibraryCollection,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<LibraryPage, VfsError> {
        let mut scanner = DesktopScanner {
            collection,
            recent_cutoff_secs: recent_cutoff_secs(self.recent_window_days, now_unix_secs()),
            cancel,
            items: Vec::new(),
            visited_entries: 0,
            skipped_errors: 0,
            truncated: false,
            stopped: false,
        };
        for root in &self.roots {
            if scanner.stopped {
                break;
            }
            if scanner.is_cancelled() {
                scanner.truncated = true;
                scanner.stopped = true;
                break;
            }
            if root.availability != RootAvailability::Ready {
                continue;
            }
            let Some(root_path) = root.path.as_deref().filter(|path| !path.is_empty()) else {
                continue;
            };
            scanner.walk_dir(Path::new(root_path), 0);
        }

        let mut items = scanner.items;
        match collection {
            LibraryCollection::Recent => {
                items.sort_by(|left, right| {
                    right
                        .modified
                        .cmp(&left.modified)
                        .then_with(|| left.path.cmp(&right.path))
                });
            }
            // Owned keys, cached once per item: `sort_by_key` cannot
            // borrow `&item.path`. Matches are bounded by the scan cap.
            _ => items.sort_by_cached_key(|item| item.path.clone()),
        }
        // Overlapping roots (Home contains Pictures) must not
        // report the same file twice.
        let mut seen_paths = HashSet::new();
        items.retain(|item| seen_paths.insert(item.path.clone()));

        let mut truncated = scanner.truncated;
        let effective_limit = effective_limit(limit);
        if items.len() > effective_limit {
            items.truncate(effective_limit);
            truncated = true;
        }
        Ok(LibraryPage {
            items,
            truncated,
            skipped_errors: scanner.skipped_errors,
        })
    }
}

/// The page size a `limit` argument means: 0 selects the default.
fn effective_limit(limit: usize) -> usize {
    if limit == 0 {
        DEFAULT_LIBRARY_PAGE_LIMIT
    } else {
        limit
    }
}

/// The current time in Unix seconds, or 0 if the system clock is
/// set before the epoch (the recent cutoff then admits nothing
/// dated after 1970, which is the honest answer for such a clock).
fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// The exclusive lower bound of the recent window: a file is
/// recent when its modified time is strictly after this instant.
/// Strictness is what makes a zero-day window deterministically
/// empty for present files rather than dependent on whether the
/// query happens to run in the same second the file was written.
fn recent_cutoff_secs(window_days: u32, now_secs: i64) -> i64 {
    let window_secs = i64::from(window_days).saturating_mul(86_400);
    now_secs.saturating_sub(window_secs)
}

/// A metadata's modified time in Unix seconds, if it has one.
fn modified_secs(metadata: &std::fs::Metadata) -> Option<i64> {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
}

/// The extension of a file name: the text after the last `.`,
/// lowercased. `None` when the name has no dot or ends with one.
fn file_extension(name: &str) -> Option<String> {
    let (_, extension) = name.rsplit_once('.')?;
    if extension.is_empty() {
        None
    } else {
        Some(extension.to_ascii_lowercase())
    }
}

/// Whether `name` belongs to `collection` by extension. `Recent`
/// has no extension test and always returns `false` here; its
/// temporal test lives in the scanner.
fn extension_matches(collection: LibraryCollection, name: &str) -> bool {
    let extensions = match collection {
        LibraryCollection::Images => IMAGE_EXTENSIONS,
        LibraryCollection::Audio => AUDIO_EXTENSIONS,
        LibraryCollection::Videos => VIDEO_EXTENSIONS,
        LibraryCollection::Documents => DOCUMENT_EXTENSIONS,
        LibraryCollection::Recent => return false,
    };
    match file_extension(name) {
        Some(extension) => extensions.contains(&extension.as_str()),
        None => false,
    }
}

/// Mutable state for one desktop query: the bounded depth-first
/// walk itself. Kept separate from the provider so concurrent
/// queries over the same provider share nothing.
struct DesktopScanner<'a> {
    collection: LibraryCollection,
    recent_cutoff_secs: i64,
    cancel: &'a AtomicBool,
    items: Vec<LibraryItem>,
    visited_entries: usize,
    skipped_errors: usize,
    truncated: bool,
    /// Set when the scan must not resume: cancelled, or the scan
    /// cap was hit. Depth pruning only sets `truncated`.
    stopped: bool,
}

impl DesktopScanner<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Walks one directory depth-first.
    ///
    /// Children are sorted by path before visiting, so the order
    /// in which the scan budget is spent — and therefore which
    /// items survive a truncated scan — is the same on every run,
    /// whatever order the filesystem hands entries back in.
    /// Recursion is bounded by [`MAX_SCAN_DEPTH`].
    fn walk_dir(&mut self, dir: &Path, depth: usize) {
        if self.stopped {
            return;
        }
        if self.is_cancelled() {
            self.truncated = true;
            self.stopped = true;
            return;
        }
        let read_dir = match std::fs::read_dir(dir) {
            Ok(read_dir) => read_dir,
            Err(_) => {
                // Includes an unreadable root: one skipped error,
                // and the query carries on with the other roots.
                self.skipped_errors += 1;
                return;
            }
        };
        let mut entries: Vec<std::fs::DirEntry> = Vec::new();
        for entry in read_dir {
            match entry {
                Ok(entry) => entries.push(entry),
                Err(_) => self.skipped_errors += 1,
            }
        }
        entries.sort_by_key(|left| left.path());

        for entry in entries {
            if self.stopped {
                return;
            }
            if self.is_cancelled() {
                self.truncated = true;
                self.stopped = true;
                return;
            }
            self.visited_entries += 1;
            if self.visited_entries > MAX_SCAN_ENTRIES {
                self.truncated = true;
                self.stopped = true;
                return;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            // `DirEntry::metadata` does not follow symlinks (it is
            // `symlink_metadata` semantics), which is how directory
            // symlinks are detected and left alone below.
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => {
                    self.skipped_errors += 1;
                    continue;
                }
            };
            let file_type = metadata.file_type();
            if file_type.is_symlink() {
                // Follow a file symlink for its target's metadata,
                // never a directory symlink (see the module docs).
                match std::fs::metadata(&path) {
                    Ok(target) if target.is_file() => {
                        self.consider_file(&path, &name, &target);
                    }
                    Ok(_) => {}
                    Err(_) => self.skipped_errors += 1,
                }
            } else if file_type.is_dir() {
                if depth >= MAX_SCAN_DEPTH {
                    self.truncated = true;
                } else {
                    self.walk_dir(&path, depth + 1);
                }
            } else if file_type.is_file() {
                self.consider_file(&path, &name, &metadata);
            }
            // Anything else (fifo, socket, device) is not a
            // regular file and contributes nothing.
        }
    }

    /// Records `path` when it belongs to the queried collection.
    fn consider_file(&mut self, path: &Path, name: &str, metadata: &std::fs::Metadata) {
        let modified = modified_secs(metadata);
        let matches = match self.collection {
            LibraryCollection::Recent => {
                modified.is_some_and(|modified| modified > self.recent_cutoff_secs)
            }
            collection => extension_matches(collection, name),
        };
        if matches {
            self.items.push(LibraryItem {
                path: VfsPath::local(path).to_string(),
                name: name.to_owned(),
                size: Some(metadata.len()),
                modified,
                collection: self.collection,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use sovera_vfs::VfsPath;

    use super::{
        DEFAULT_LIBRARY_PAGE_LIMIT, DesktopLibraryProvider, LibraryCollection, LibraryPage,
        LibraryProvider, MAX_SCAN_DEPTH, MAX_SCAN_ENTRIES,
    };
    use crate::config::DEFAULT_LIBRARY_RECENT_WINDOW_DAYS;
    use crate::roots::{RootAvailability, RootEntry, RootId, discover_roots};

    /// A throwaway fixture tree under the system temp directory.
    ///
    /// Built on `std::env::temp_dir` plus a unique subdir (process
    /// id, an atomic counter and a nanosecond stamp) rather than
    /// assuming a `tempfile` dependency, and removed on drop.
    struct TempTree {
        root: PathBuf,
    }

    impl TempTree {
        fn new(label: &str) -> Self {
            static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let root = std::env::temp_dir().join(format!(
                "sovera-library-{label}-{}-{id}-{stamp}",
                std::process::id()
            ));
            std::fs::create_dir_all(&root).expect("create fixture tree");
            Self { root }
        }

        fn write(&self, relative: &str, contents: &[u8]) -> PathBuf {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create fixture parent");
            }
            std::fs::write(&path, contents).expect("write fixture file");
            path
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.root.join(relative)
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn ready_root(path: &Path) -> RootEntry {
        RootEntry {
            id: RootId::Home,
            label: "Fixture".to_owned(),
            path: Some(path.to_string_lossy().into_owned()),
            availability: RootAvailability::Ready,
            capacity_bytes: None,
            free_bytes: None,
            bookmarked: false,
        }
    }

    fn provider_for(tree: &TempTree) -> DesktopLibraryProvider {
        DesktopLibraryProvider::new(vec![ready_root(&tree.root)])
    }

    fn query(
        provider: &DesktopLibraryProvider,
        collection: LibraryCollection,
        limit: usize,
    ) -> LibraryPage {
        let cancel = AtomicBool::new(false);
        provider
            .query(collection, limit, &cancel)
            .expect("desktop library query must succeed")
    }

    fn item_names(page: &LibraryPage) -> Vec<&str> {
        page.items.iter().map(|item| item.name.as_str()).collect()
    }

    #[test]
    fn images_are_matched_case_insensitively_by_last_extension_and_sorted_by_path() {
        let tree = TempTree::new("images");
        tree.write("b.PNG", b"png");
        tree.write("a.jpg", b"jpeg");
        tree.write("archive.backup.JPG", b"jpeg");
        tree.write("notes.txt", b"text");
        tree.write("song.mp3", b"mp3");
        tree.write("photo.JPG.backup", b"backup");
        tree.write("sub/d.webp", b"web");

        let page = query(&provider_for(&tree), LibraryCollection::Images, 0);

        assert_eq!(
            item_names(&page),
            vec!["a.jpg", "archive.backup.JPG", "b.PNG", "d.webp"]
        );
        assert!(!page.truncated);
        assert_eq!(page.skipped_errors, 0);
        assert!(
            page.items
                .iter()
                .all(|item| item.collection == LibraryCollection::Images)
        );
        let first = &page.items[0];
        assert_eq!(first.path, VfsPath::local(tree.path("a.jpg")).to_string());
        assert_eq!(first.size, Some(4));
        assert!(first.modified.is_some());
    }

    #[test]
    fn each_collection_matches_only_its_own_extensions() {
        let tree = TempTree::new("collections");
        tree.write("pic.heic", b"image");
        tree.write("song.opus", b"audio");
        tree.write("video.webm", b"video");
        tree.write("sheet.xlsx", b"document");
        tree.write("plain", b"no extension");
        tree.write("data.unknown", b"unknown");
        let provider = provider_for(&tree);

        assert_eq!(
            item_names(&query(&provider, LibraryCollection::Images, 0)),
            vec!["pic.heic"]
        );
        assert_eq!(
            item_names(&query(&provider, LibraryCollection::Audio, 0)),
            vec!["song.opus"]
        );
        assert_eq!(
            item_names(&query(&provider, LibraryCollection::Videos, 0)),
            vec!["video.webm"]
        );
        assert_eq!(
            item_names(&query(&provider, LibraryCollection::Documents, 0)),
            vec!["sheet.xlsx"]
        );
    }

    #[test]
    fn recent_includes_every_kind_of_just_written_file() {
        let tree = TempTree::new("recent");
        tree.write("recent.txt", b"text");
        tree.write("noext", b"plain");
        tree.write("pic.jpg", b"image");
        let provider = provider_for(&tree);
        assert_eq!(
            provider.recent_window_days,
            DEFAULT_LIBRARY_RECENT_WINDOW_DAYS
        );

        let page = query(&provider, LibraryCollection::Recent, 0);

        let mut names = item_names(&page);
        names.sort_unstable();
        assert_eq!(names, vec!["noext", "pic.jpg", "recent.txt"]);
        assert!(!page.truncated);
        // Newest first; same-second files tie-break by path.
        for pair in page.items.windows(2) {
            let (left, right) = (&pair[0], &pair[1]);
            let ordered = match (left.modified, right.modified) {
                (Some(left_modified), Some(right_modified)) => {
                    left_modified > right_modified
                        || (left_modified == right_modified && left.path < right.path)
                }
                _ => false,
            };
            assert!(ordered, "recent order violated: {left:?} then {right:?}");
        }
    }

    #[test]
    fn recent_with_a_zero_day_window_excludes_present_files() {
        let tree = TempTree::new("recent-zero");
        tree.write("fresh.txt", b"text");

        let provider = provider_for(&tree).with_recent_window(0);
        let page = query(&provider, LibraryCollection::Recent, 0);

        assert!(
            page.items.is_empty(),
            "a zero-day window admits only future-dated files"
        );
        assert!(!page.truncated);
    }

    #[test]
    fn limit_caps_the_page_and_marks_it_truncated() {
        let tree = TempTree::new("limit");
        for name in [
            "a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg", "f.jpg", "g.jpg", "h.jpg",
        ] {
            tree.write(name, name.as_bytes());
        }
        let provider = provider_for(&tree);

        let page = query(&provider, LibraryCollection::Images, 3);
        assert_eq!(item_names(&page), vec!["a.jpg", "b.jpg", "c.jpg"]);
        assert!(page.truncated, "omitted matches must mark the page");

        let page = query(&provider, LibraryCollection::Images, 0);
        assert_eq!(page.items.len(), 8);
        assert!(!page.truncated);
    }

    #[test]
    fn a_preset_cancel_flag_returns_a_truncated_empty_page() {
        let tree = TempTree::new("cancel");
        tree.write("pic.jpg", b"image");
        let provider = provider_for(&tree);
        let cancel = AtomicBool::new(true);

        let page = provider
            .query(LibraryCollection::Images, 10, &cancel)
            .expect("a cancelled query still returns its partial page");

        assert!(page.items.is_empty());
        assert!(page.truncated);
        assert_eq!(page.skipped_errors, 0);
    }

    #[test]
    fn unavailable_and_pathless_roots_contribute_nothing_without_errors() {
        let tree = TempTree::new("unavailable");
        tree.write("pic.jpg", b"image");

        let mut missing = ready_root(&tree.root);
        missing.availability = RootAvailability::Missing;
        let mut needs_grant = ready_root(&tree.root);
        needs_grant.availability = RootAvailability::NeedsGrant;
        let mut read_only = ready_root(&tree.root);
        read_only.availability = RootAvailability::ReadOnly;
        let mut pathless = ready_root(&tree.root);
        pathless.path = None;

        let provider = DesktopLibraryProvider::new(vec![missing, needs_grant, read_only, pathless]);
        let page = query(&provider, LibraryCollection::Images, 0);

        assert!(page.items.is_empty());
        assert!(!page.truncated);
        assert_eq!(
            page.skipped_errors, 0,
            "unavailable roots are states, not errors"
        );
    }

    #[test]
    fn an_unreadable_ready_root_counts_one_skipped_error_and_still_succeeds() {
        let tree = TempTree::new("missing-root");
        let provider = DesktopLibraryProvider::new(vec![ready_root(&tree.path("does-not-exist"))]);

        let page = query(&provider, LibraryCollection::Images, 0);

        assert!(page.items.is_empty());
        assert!(!page.truncated);
        assert_eq!(page.skipped_errors, 1);
    }

    #[test]
    fn overlapping_roots_do_not_duplicate_items() {
        let tree = TempTree::new("overlap");
        tree.write("sub/pic.jpg", b"image");
        let provider = DesktopLibraryProvider::new(vec![
            ready_root(&tree.root),
            ready_root(&tree.path("sub")),
        ]);

        let page = query(&provider, LibraryCollection::Images, 0);

        assert_eq!(item_names(&page), vec!["pic.jpg"]);
    }

    #[cfg(unix)]
    #[test]
    fn directory_symlinks_are_not_followed_but_file_symlinks_are_included() {
        let tree = TempTree::new("symlinks");
        tree.write("actual/pic.jpg", b"image");
        std::os::unix::fs::symlink(tree.path("actual"), tree.path("linkdir"))
            .expect("plant directory symlink");
        std::os::unix::fs::symlink(tree.path("actual/pic.jpg"), tree.path("link.jpg"))
            .expect("plant file symlink");

        let page = query(&provider_for(&tree), LibraryCollection::Images, 0);

        assert_eq!(item_names(&page), vec!["pic.jpg", "link.jpg"]);
        assert!(
            page.items.iter().all(|item| !item.path.contains("linkdir")),
            "no item may be reached through the directory symlink"
        );
        let linked = &page.items[1];
        assert_eq!(linked.size, Some(5), "a file symlink reports its target");
    }

    #[test]
    fn provider_is_object_safe_and_the_bounds_are_pinned() {
        assert_eq!(MAX_SCAN_ENTRIES, 100_000);
        assert_eq!(MAX_SCAN_DEPTH, 32);
        assert_eq!(DEFAULT_LIBRARY_PAGE_LIMIT, 512);
        assert_eq!(DEFAULT_LIBRARY_RECENT_WINDOW_DAYS, 7);

        let provider: Arc<dyn LibraryProvider> = Arc::new(DesktopLibraryProvider::new(Vec::new()));
        let cancel = AtomicBool::new(false);
        let page = provider
            .query(LibraryCollection::Documents, 0, &cancel)
            .expect("query through a trait object");

        assert!(page.items.is_empty());
        assert!(!page.truncated);
        assert_eq!(page.skipped_errors, 0);
    }

    #[test]
    fn discovered_constructors_use_the_config_default_window() {
        let discovered = DesktopLibraryProvider::from_discovered();
        assert_eq!(discovered.roots, discover_roots());
        assert_eq!(
            discovered.recent_window_days,
            DEFAULT_LIBRARY_RECENT_WINDOW_DAYS
        );

        let windowed = DesktopLibraryProvider::from_discovered_with_window(3);
        assert_eq!(windowed.recent_window_days, 3);

        let default = DesktopLibraryProvider::default();
        assert!(default.roots.is_empty());
        assert_eq!(
            default.recent_window_days,
            DEFAULT_LIBRARY_RECENT_WINDOW_DAYS
        );
    }
}
