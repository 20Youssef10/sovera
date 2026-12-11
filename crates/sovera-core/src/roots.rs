// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! The storage-roots catalogue: the named places faces offer to open.
//!
//! [`discover_roots`] enumerates the places this machine exposes — the
//! XDG/Known Folders on desktop, mounted volumes, and the virtual
//! trash and network entries — plus, on Android, the static
//! app-storage entries. Every entry carries a stable [`RootId`] and an
//! honest [`RootAvailability`]: a folder the `dirs` crate names but
//! that does not exist is `Missing`, never silently created, and an
//! Android location with no grant yet is `NeedsGrant`, never an error
//! and never a fabricated path.
//!
//! Paths are plain local path strings (`None` for virtual roots such
//! as trash and network). Faces navigate by [`RootId`] and open the
//! entry's path, never by joining a sidebar label onto the current
//! root. Labels are short English fallback display text; faces
//! localise their own rendering where they use translated message
//! ids, so renaming a label must never change an id.
//!
//! Capacity and free space are `None` in this version on every
//! platform: the Rust standard library exposes no free-space query,
//! and a guessed zero would be a lie. Enumeration also never shells
//! out — Linux reads `/proc/self/mounts`, Windows probes drive
//! letters, and macOS lists `/Volumes`.
//!
//! Bookmarks are user data kept in the store (see
//! [`crate::store::Bookmark`]). [`annotate_bookmarks`] only flags the
//! catalogue entries a bookmark points at; it never adds, removes or
//! renames entries. Pinning a root is store state keyed by
//! [`RootId::as_storage_key`].

use std::fmt;

#[cfg(target_os = "windows")]
use std::path::Path;
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;

use crate::store::Bookmark;

/// Stable identifier of a catalogue entry.
///
/// Faces navigate and persist pins by this id, never by label. The
/// `Volume` identity is the mount-point string, which is stable
/// across runs on the same machine — all pinning and bookmark
/// matching need.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RootId {
    /// The user's home directory (`dirs::home_dir`).
    Home,
    /// The desktop folder (`dirs::desktop_dir`).
    Desktop,
    /// The documents folder (`dirs::document_dir`).
    Documents,
    /// The downloads folder (`dirs::download_dir`).
    Downloads,
    /// The pictures folder (`dirs::picture_dir`).
    Pictures,
    /// The music folder (`dirs::audio_dir`).
    Music,
    /// The videos folder (`dirs::video_dir`).
    Videos,
    /// The recycle-bin virtual root; its path is `None`.
    Trash,
    /// The network catalogue placeholder; its path is `None` in v1.
    Network,
    /// A mounted volume, identified by its mount-point string.
    Volume {
        /// Mount point, for example `/mnt/data` or `C:/`.
        mount_point: String,
    },
    /// Android primary (main) storage; needs a grant in v1.
    AndroidPrimary,
    /// SOVERA's own app-specific storage on Android.
    AndroidAppStorage,
    /// `<volume>/Android/data` on Android; needs a grant in v1.
    AndroidData,
    /// `<volume>/Android/obb` on Android; needs a grant in v1.
    AndroidObb,
}

impl RootId {
    /// Returns the stable storage key persisted for this root, for
    /// example by the `root_pins` table in the store.
    ///
    /// Built-ins use their plain slug (`home`, `desktop`, …), volumes
    /// use `volume:<mount_point>`, and the Android entries use their
    /// kebab-case slugs (`android-primary`, …). Renaming a display
    /// label never changes a key.
    pub fn as_storage_key(&self) -> String {
        match self {
            Self::Home => "home".to_owned(),
            Self::Desktop => "desktop".to_owned(),
            Self::Documents => "documents".to_owned(),
            Self::Downloads => "downloads".to_owned(),
            Self::Pictures => "pictures".to_owned(),
            Self::Music => "music".to_owned(),
            Self::Videos => "videos".to_owned(),
            Self::Trash => "trash".to_owned(),
            Self::Network => "network".to_owned(),
            Self::Volume { mount_point } => format!("volume:{mount_point}"),
            Self::AndroidPrimary => "android-primary".to_owned(),
            Self::AndroidAppStorage => "android-app-storage".to_owned(),
            Self::AndroidData => "android-data".to_owned(),
            Self::AndroidObb => "android-obb".to_owned(),
        }
    }
}

impl fmt::Display for RootId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.as_storage_key())
    }
}

/// Whether a catalogue entry can currently be opened.
///
/// Absence of permission is a state, not an error: a denied or
/// unmounted root contributes an explained empty section in a face,
/// never a poisoned result and never an abort.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RootAvailability {
    /// The entry can be opened now.
    Ready,
    /// The named path does not exist (the `dirs` crate may name XDG
    /// directories that were never created).
    Missing,
    /// The entry exists conceptually, but the platform permission or
    /// grant needed to open it has not been given yet (Android).
    NeedsGrant,
    /// A grant existed and reconciliation has dropped it (Android).
    Revoked,
    /// The volume was present in the catalogue but is not mounted.
    Unmounted,
    /// The entry is mounted read-only, for example a system location.
    ReadOnly,
}

/// One entry in the storage-roots catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootEntry {
    /// Stable identifier faces navigate and pin by.
    pub id: RootId,
    /// Short English fallback display text. Faces may localise their
    /// own rendering; this label is never used as an identifier.
    pub label: String,
    /// Local path string, or `None` for virtual roots (trash,
    /// network, and the Android entries until a Java snapshot
    /// supplies real paths).
    pub path: Option<String>,
    /// Whether the entry can currently be opened.
    pub availability: RootAvailability,
    /// Total capacity in bytes, when the platform reports it.
    /// `None` means unknown — never a fabricated zero. Always `None`
    /// in v1: the standard library has no free-space query.
    pub capacity_bytes: Option<u64>,
    /// Free space in bytes, when the platform reports it. Always
    /// `None` in v1, for the same reason as `capacity_bytes`.
    pub free_bytes: Option<u64>,
    /// Whether a stored bookmark points at this entry's path. Set by
    /// [`annotate_bookmarks`]; `false` from [`discover_roots`].
    pub bookmarked: bool,
}

impl RootEntry {
    fn new(id: RootId, label: &str, path: Option<String>, availability: RootAvailability) -> Self {
        Self {
            id,
            label: label.to_owned(),
            path,
            availability,
            capacity_bytes: None,
            free_bytes: None,
            bookmarked: false,
        }
    }
}

/// Enumerates the storage-roots catalogue for this machine.
///
/// Order is deterministic: first the platform places (desktop
/// XDG/Known Folders, or the Android entries on Android), then the
/// volumes, then the virtual trash (`Recycle Bin`) and network
/// entries. Enumeration is metadata-only and cheap, and never
/// panics: a missing `/proc/self/mounts`, an unreadable `/Volumes`
/// or a malformed mounts line simply yields fewer entries.
///
/// On Android the catalogue is the four static entries
/// (`AndroidPrimary` as `NeedsGrant`, `AndroidAppStorage` as
/// `Ready` — SOVERA's own directories need no grant — and
/// `AndroidData`/`AndroidObb` as `NeedsGrant`), all with `path:
/// None` until the Java snapshot slice lands. Android entries never
/// appear on desktop builds, and desktop XDG entries never appear
/// on Android.
pub fn discover_roots() -> Vec<RootEntry> {
    let mut roots = platform_roots();
    roots.push(RootEntry::new(
        RootId::Trash,
        "Recycle Bin",
        None,
        RootAvailability::Ready,
    ));
    roots.push(RootEntry::new(
        RootId::Network,
        "Network",
        None,
        RootAvailability::Ready,
    ));
    roots
}

/// Flags every entry a stored bookmark points at.
///
/// Matching is exact string equality between the bookmark's stored
/// path and the entry's `path`; there is no canonicalisation, no
/// trimming and no slash normalisation in v1. Entries with `path:
/// None` (trash, network, Android) are never flagged. Labels are
/// left untouched — the bookmark records are still listed
/// separately by the faces, and this annotation only merges the
/// "this root is bookmarked" fact. The flag is rewritten on every
/// call (set when matched, cleared when not), so re-annotating with
/// a fresh bookmark list is idempotent and cannot leak stale flags.
pub fn annotate_bookmarks(roots: &mut [RootEntry], bookmarks: &[Bookmark]) {
    for root in roots.iter_mut() {
        root.bookmarked = match &root.path {
            Some(path) => bookmarks.iter().any(|bookmark| bookmark.path == *path),
            None => false,
        };
    }
}

#[cfg(target_os = "android")]
fn platform_roots() -> Vec<RootEntry> {
    android_roots()
}

#[cfg(not(target_os = "android"))]
fn platform_roots() -> Vec<RootEntry> {
    let mut roots = xdg_roots();
    roots.extend(volume_roots());
    roots
}

/// The four static Android entries.
///
/// `AndroidAppStorage` is `Ready` with `path: None`: SOVERA's own
/// app-specific directories are directly accessible with no grant,
/// and the real path arrives with the Java snapshot in the next
/// slice. The other three honestly report `NeedsGrant` until then.
#[cfg(target_os = "android")]
fn android_roots() -> Vec<RootEntry> {
    vec![
        RootEntry::new(
            RootId::AndroidPrimary,
            "Main storage",
            None,
            RootAvailability::NeedsGrant,
        ),
        RootEntry::new(
            RootId::AndroidAppStorage,
            "App storage",
            None,
            RootAvailability::Ready,
        ),
        RootEntry::new(
            RootId::AndroidData,
            "Android/data",
            None,
            RootAvailability::NeedsGrant,
        ),
        RootEntry::new(
            RootId::AndroidObb,
            "Android/obb",
            None,
            RootAvailability::NeedsGrant,
        ),
    ]
}

/// The desktop XDG/Known Folder roots, probed for existence.
///
/// A `dirs` path that does not exist is `Missing` and is never
/// created implicitly; a `None` from `dirs` (no such folder is
/// defined for this user) is likewise `Missing` with `path: None`.
#[cfg(not(target_os = "android"))]
fn xdg_roots() -> Vec<RootEntry> {
    let mut roots = Vec::new();
    push_xdg_root(&mut roots, RootId::Home, "Home", dirs::home_dir());
    push_xdg_root(&mut roots, RootId::Desktop, "Desktop", dirs::desktop_dir());
    push_xdg_root(
        &mut roots,
        RootId::Documents,
        "Documents",
        dirs::document_dir(),
    );
    push_xdg_root(
        &mut roots,
        RootId::Downloads,
        "Downloads",
        dirs::download_dir(),
    );
    push_xdg_root(
        &mut roots,
        RootId::Pictures,
        "Pictures",
        dirs::picture_dir(),
    );
    push_xdg_root(&mut roots, RootId::Music, "Music", dirs::audio_dir());
    push_xdg_root(&mut roots, RootId::Videos, "Videos", dirs::video_dir());
    roots
}

#[cfg(not(target_os = "android"))]
fn push_xdg_root(roots: &mut Vec<RootEntry>, id: RootId, label: &str, path: Option<PathBuf>) {
    let (path, availability) = match &path {
        Some(path) => {
            let availability = if path.exists() {
                RootAvailability::Ready
            } else {
                RootAvailability::Missing
            };
            (Some(path.to_string_lossy().into_owned()), availability)
        }
        None => (None, RootAvailability::Missing),
    };
    roots.push(RootEntry::new(id, label, path, availability));
}

#[cfg(target_os = "linux")]
fn volume_roots() -> Vec<RootEntry> {
    // A missing or unreadable mounts file is an empty volume list,
    // never an error: enumeration must not panic on weird hosts.
    parse_mounts(&std::fs::read_to_string("/proc/self/mounts").unwrap_or_default())
}

#[cfg(target_os = "windows")]
fn volume_roots() -> Vec<RootEntry> {
    // Probe C:..Z: for an existing drive root. Empty removable
    // drives read as missing (the documented v1 limit); a drive-bitmap
    // FFI is a later provider upgrade behind this same function.
    let mut roots = Vec::new();
    for letter in b'C'..=b'Z' {
        let mount_point = format!("{}:/", char::from(letter));
        if Path::new(&mount_point).exists() {
            roots.push(volume_entry(mount_point));
        }
    }
    roots
}

#[cfg(target_os = "macos")]
fn volume_roots() -> Vec<RootEntry> {
    // Thin v1: list /Volumes. The filesystem root and the `dirs`
    // ancestors are already covered by the XDG entries and by the
    // volume the home directory lives on.
    let Ok(entries) = std::fs::read_dir("/Volumes") else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            roots.push(volume_entry(path.to_string_lossy().into_owned()));
        }
    }
    roots.sort_by(|left, right| left.path.cmp(&right.path));
    roots
}

#[cfg(not(target_os = "android"))]
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn volume_roots() -> Vec<RootEntry> {
    Vec::new()
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos", test))]
fn volume_entry(mount_point: String) -> RootEntry {
    let label = volume_label(&mount_point);
    RootEntry::new(
        RootId::Volume {
            mount_point: mount_point.clone(),
        },
        &label,
        Some(mount_point),
        RootAvailability::Ready,
    )
}

/// Derives a short volume label from its mount point: the last path
/// component (`/mnt/data` → `data`, `C:/` → `C:`, `/Volumes/USB` →
/// `USB`), or the mount point itself for the filesystem root `/`.
///
/// On Unix the only separator is `/`: a backslash is a perfectly
/// ordinary filename byte there, and `/proc/self/mounts` encodes a
/// literal backslash in a mount point as `\134`, which
/// `unescape_mount_field` faithfully decodes back to `\` (for
/// example `/mnt/back\slash` must label as `back\slash`, not
/// `slash`). Splitting on `\` as well would mangle such labels and
/// also truncate a verbatim truncated escape such as
/// `incomplete\04` to `04`. Windows keeps treating both `/` and `\`
/// as separators, since drive mount points there may use either.
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos", test))]
fn volume_label(mount_point: &str) -> String {
    #[cfg(windows)]
    let trimmed = mount_point.trim_end_matches(['/', '\\']);
    #[cfg(not(windows))]
    let trimmed = mount_point.trim_end_matches('/');
    if trimmed.is_empty() {
        return mount_point.to_owned();
    }
    #[cfg(windows)]
    let last = trimmed.rsplit(['/', '\\']).next();
    #[cfg(not(windows))]
    let last = trimmed.rsplit('/').next();
    match last {
        Some(label) if !label.is_empty() => label.to_owned(),
        _ => trimmed.to_owned(),
    }
}

/// Parses `/proc/self/mounts` content into volume entries, in file
/// order, deduplicated by mount point.
///
/// Each line is `source target fstype options dump pass`. Malformed
/// lines (too few fields, empty lines) are skipped. Pseudo
/// filesystems and non-real mounts are filtered out by
/// `is_real_mount`; OS-mounted shares with a real filesystem type
/// are kept, because the local backend can list them — the OS owns
/// the protocol. This helper never panics on malformed content.
#[cfg(any(target_os = "linux", test))]
fn parse_mounts(content: &str) -> Vec<RootEntry> {
    let mut seen = std::collections::HashSet::new();
    let mut roots = Vec::new();
    for line in content.lines() {
        let mut fields = line.split_whitespace();
        let (Some(source), Some(raw_target), Some(fstype)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let mount_point = unescape_mount_field(raw_target);
        if !is_real_mount(source, fstype, &mount_point) {
            continue;
        }
        if !seen.insert(mount_point.clone()) {
            continue;
        }
        roots.push(volume_entry(mount_point));
    }
    roots
}

/// Decodes the kernel's octal escapes in a mounts field (`\040`
/// space, `\011` tab, `\012` newline, `\134` backslash).
///
/// Works on bytes and falls back to copying bytes verbatim, so a
/// truncated or non-octal escape — or non-UTF-8 content — can never
/// panic; undecodable bytes become replacement characters.
#[cfg(any(target_os = "linux", test))]
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let is_octal_escape = bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && (b'0'..=b'7').contains(&bytes[index + 1])
            && (b'0'..=b'7').contains(&bytes[index + 2])
            && (b'0'..=b'7').contains(&bytes[index + 3]);
        if is_octal_escape {
            let value = u32::from(bytes[index + 1] - b'0') * 64
                + u32::from(bytes[index + 2] - b'0') * 8
                + u32::from(bytes[index + 3] - b'0');
            match u8::try_from(value) {
                Ok(byte) => decoded.push(byte),
                Err(_) => decoded.push(b'?'),
            }
            index += 4;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Whether a mounts row describes a real, listable filesystem.
///
/// Excludes pseudo filesystems by type (`proc`, `sysfs`, `devpts`,
/// `tmpfs`, `cgroup*`, `debugfs`, …), FUSE filesystems other than
/// `fuseblk` (block-backed, for example NTFS-3G drives), squashfs
/// images and loop devices (snap mounts), and the pseudo mount
/// points `/proc`, `/sys`, `/dev`, `/run` and `/snap` themselves.
#[cfg(any(target_os = "linux", test))]
fn is_real_mount(source: &str, fstype: &str, mount_point: &str) -> bool {
    const PSEUDO_FILESYSTEMS: &[&str] = &[
        "autofs",
        "bpf",
        "configfs",
        "debugfs",
        "devpts",
        "devtmpfs",
        "fusectl",
        "mqueue",
        "nsfs",
        "proc",
        "pstore",
        "rpc_pipefs",
        "securityfs",
        "squashfs",
        "sysfs",
        "tmpfs",
        "tracefs",
    ];
    const PSEUDO_MOUNT_POINTS: &[&str] = &["/proc", "/sys", "/dev", "/run", "/snap"];

    if PSEUDO_FILESYSTEMS.contains(&fstype) {
        return false;
    }
    if fstype.starts_with("cgroup") || source.starts_with("/dev/loop") {
        return false;
    }
    if fstype.starts_with("fuse") && fstype != "fuseblk" {
        return false;
    }
    if !mount_point.starts_with('/') {
        return false;
    }
    !PSEUDO_MOUNT_POINTS
        .iter()
        .any(|&prefix| has_path_prefix(mount_point, prefix))
}

/// Whether `path` equals `prefix` or sits underneath it, on a path
/// separator boundary (`/run` matches `/run/user`, not `/runner`).
#[cfg(any(target_os = "linux", test))]
fn has_path_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::{
        RootAvailability, RootEntry, RootId, annotate_bookmarks, discover_roots, parse_mounts,
    };
    use crate::store::Bookmark;

    fn fixture_root(id: RootId, path: Option<&str>) -> RootEntry {
        RootEntry::new(
            id,
            "Fixture",
            path.map(|path| path.to_owned()),
            RootAvailability::Ready,
        )
    }

    fn bookmark(path: &str) -> Bookmark {
        Bookmark {
            id: 1,
            path: path.to_owned(),
            label: "Fixture bookmark".to_owned(),
            created_at: 1,
        }
    }

    #[test]
    fn root_id_storage_keys_are_stable() {
        assert_eq!(RootId::Home.as_storage_key(), "home");
        assert_eq!(RootId::Desktop.as_storage_key(), "desktop");
        assert_eq!(RootId::Documents.as_storage_key(), "documents");
        assert_eq!(RootId::Downloads.as_storage_key(), "downloads");
        assert_eq!(RootId::Pictures.as_storage_key(), "pictures");
        assert_eq!(RootId::Music.as_storage_key(), "music");
        assert_eq!(RootId::Videos.as_storage_key(), "videos");
        assert_eq!(RootId::Trash.as_storage_key(), "trash");
        assert_eq!(RootId::Network.as_storage_key(), "network");
        assert_eq!(
            RootId::Volume {
                mount_point: "/mnt/data".to_owned(),
            }
            .as_storage_key(),
            "volume:/mnt/data"
        );
        assert_eq!(RootId::AndroidPrimary.as_storage_key(), "android-primary");
        assert_eq!(
            RootId::AndroidAppStorage.as_storage_key(),
            "android-app-storage"
        );
        assert_eq!(RootId::AndroidData.as_storage_key(), "android-data");
        assert_eq!(RootId::AndroidObb.as_storage_key(), "android-obb");
        assert_eq!(format!("{}", RootId::Home), "home");
    }

    #[test]
    fn volume_identity_is_the_mount_point() {
        let first = RootId::Volume {
            mount_point: "/mnt/data".to_owned(),
        };
        let same = RootId::Volume {
            mount_point: "/mnt/data".to_owned(),
        };
        let other = RootId::Volume {
            mount_point: "/mnt/other".to_owned(),
        };

        assert_eq!(first, same);
        assert_ne!(first, other);
    }

    #[test]
    fn annotate_bookmarks_flags_exact_path_matches_only() {
        let mut roots = vec![
            fixture_root(RootId::Home, Some("/home/sam")),
            fixture_root(RootId::Desktop, Some("/home/sam/Desktop")),
            fixture_root(RootId::Trash, None),
        ];
        let bookmarks = vec![
            bookmark("/home/sam"),
            // A duplicate bookmark for the same path is harmless.
            bookmark("/home/sam"),
            bookmark("/elsewhere"),
        ];

        annotate_bookmarks(&mut roots, &bookmarks);

        assert!(roots[0].bookmarked, "home must be flagged");
        assert_eq!(roots[0].label, "Fixture", "labels are never rewritten");
        assert!(!roots[1].bookmarked, "desktop has no bookmark");
        assert!(!roots[2].bookmarked, "pathless entries are never flagged");

        // Re-annotating with no bookmarks clears stale flags.
        annotate_bookmarks(&mut roots, &[]);
        assert!(!roots[0].bookmarked, "stale flags must be cleared");
    }

    // Linux only: `parse_mounts` runs in production solely on Linux
    // (it is compiled elsewhere only under `cfg(test)`), and the
    // label expectations below are the Unix `/`-only ones — Windows
    // drive labels legitimately split on `\` as well.
    #[cfg(target_os = "linux")]
    #[test]
    fn parse_mounts_skips_pseudo_filesystems_and_dedupes() {
        let content = "\
sysfs /sys sysfs rw,nosuid,nodev,noexec,relatime 0 0
proc /proc proc rw,nosuid,nodev,noexec,relatime 0 0
/dev/sda1 / ext4 rw,relatime 0 1
/dev/sda1 / ext4 rw,relatime 0 1
tmpfs /run tmpfs rw,nosuid,nodev,size=800k 0 0
devpts /dev/pts devpts rw,nosuid,noexec 0 0
/dev/loop0 /snap/core/1234 squashfs ro,nodev 0 0
/dev/sdb1 /media/sam/My\\040USB vfat rw,fmask=0022 0 0
/dev/sdc1 /mnt/back\\134slash ext4 rw,relatime 0 0
garbage-line
/dev/sdd1 /mnt/incomplete\\04 ext4 rw,relatime 0 0
";
        let roots = parse_mounts(content);

        let mount_points: Vec<String> = roots
            .iter()
            .map(|entry| match &entry.id {
                RootId::Volume { mount_point } => mount_point.clone(),
                id => panic!("expected a volume entry, got {id:?}"),
            })
            .collect();
        assert_eq!(
            mount_points,
            vec![
                "/".to_owned(),
                "/media/sam/My USB".to_owned(),
                "/mnt/back\\slash".to_owned(),
                "/mnt/incomplete\\04".to_owned(),
            ]
        );

        let labels: Vec<&str> = roots.iter().map(|entry| entry.label.as_str()).collect();
        assert_eq!(labels, vec!["/", "My USB", "back\\slash", "incomplete\\04"]);
        assert!(
            roots
                .iter()
                .all(|entry| entry.availability == RootAvailability::Ready)
        );
    }

    #[test]
    fn parse_mounts_tolerates_empty_and_garbage_content() {
        assert!(parse_mounts("").is_empty());
        assert!(parse_mounts("nonsense\n\nonly two\n").is_empty());
        assert!(parse_mounts("\\").is_empty());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn discover_roots_builtin_entries_are_coherent() {
        let roots = discover_roots();

        for id in [
            RootId::Home,
            RootId::Desktop,
            RootId::Documents,
            RootId::Downloads,
            RootId::Pictures,
            RootId::Music,
            RootId::Videos,
        ] {
            let matching: Vec<&RootEntry> = roots.iter().filter(|entry| entry.id == id).collect();
            assert_eq!(matching.len(), 1, "expected exactly one entry for {id:?}");
            let entry = matching[0];
            assert!(!entry.bookmarked, "discovery never flags bookmarks");
            assert_eq!(
                entry.capacity_bytes, None,
                "capacity is honestly unknown in v1"
            );
            assert_eq!(
                entry.free_bytes, None,
                "free space is honestly unknown in v1"
            );
            match (&entry.path, entry.availability) {
                (Some(path), RootAvailability::Ready) => {
                    assert!(
                        std::path::Path::new(path).exists(),
                        "Ready entry {id:?} must exist at {path}"
                    );
                }
                (Some(path), RootAvailability::Missing) => {
                    assert!(
                        !std::path::Path::new(path).exists(),
                        "Missing entry {id:?} must not exist at {path}"
                    );
                }
                (None, RootAvailability::Missing) => {}
                (path, availability) => {
                    panic!(
                        "incoherent entry for {id:?}: path={path:?} availability={availability:?}"
                    )
                }
            }
        }

        for (index, entry) in roots.iter().enumerate() {
            assert!(
                roots[index + 1..].iter().all(|other| other.id != entry.id),
                "duplicate root id {:?}",
                entry.id
            );
        }

        let trash = roots
            .iter()
            .find(|entry| entry.id == RootId::Trash)
            .expect("trash entry");
        assert_eq!(trash.label, "Recycle Bin");
        assert_eq!(trash.path, None);
        assert_eq!(trash.availability, RootAvailability::Ready);

        let network = roots
            .iter()
            .find(|entry| entry.id == RootId::Network)
            .expect("network entry");
        assert_eq!(network.label, "Network");
        assert_eq!(network.path, None);
        assert_eq!(network.availability, RootAvailability::Ready);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn desktop_catalogue_has_no_android_entries() {
        let roots = discover_roots();

        assert!(roots.iter().all(|entry| !matches!(
            entry.id,
            RootId::AndroidPrimary
                | RootId::AndroidAppStorage
                | RootId::AndroidData
                | RootId::AndroidObb
        )));
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_catalogue_is_static_and_honest() {
        let roots = discover_roots();

        let primary = roots
            .iter()
            .find(|entry| entry.id == RootId::AndroidPrimary)
            .expect("android primary entry");
        assert_eq!(primary.label, "Main storage");
        assert_eq!(primary.path, None);
        assert_eq!(primary.availability, RootAvailability::NeedsGrant);

        let app_storage = roots
            .iter()
            .find(|entry| entry.id == RootId::AndroidAppStorage)
            .expect("android app storage entry");
        assert_eq!(app_storage.path, None);
        assert_eq!(app_storage.availability, RootAvailability::Ready);

        for id in [RootId::AndroidData, RootId::AndroidObb] {
            let entry = roots
                .iter()
                .find(|entry| entry.id == id)
                .unwrap_or_else(|| panic!("android entry {id:?}"));
            assert_eq!(entry.path, None);
            assert_eq!(entry.availability, RootAvailability::NeedsGrant);
        }

        assert!(
            roots
                .iter()
                .all(|entry| entry.id != RootId::Home && entry.id != RootId::Desktop)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_volume_entries_are_mounted_real_filesystems() {
        for entry in discover_roots() {
            if let RootId::Volume { mount_point } = &entry.id {
                assert!(
                    mount_point.starts_with('/'),
                    "volume mount point must be absolute: {mount_point}"
                );
                assert_eq!(entry.path.as_deref(), Some(mount_point.as_str()));
                assert_eq!(entry.availability, RootAvailability::Ready);
                assert!(!entry.label.is_empty());
                for prefix in ["/proc", "/sys", "/dev", "/run", "/snap"] {
                    assert!(
                        mount_point != prefix && !mount_point.starts_with(&format!("{prefix}/")),
                        "pseudo mount point leaked into the catalogue: {mount_point}"
                    );
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_volume_entries_use_drive_letter_mount_points() {
        for entry in discover_roots() {
            if let RootId::Volume { mount_point } = &entry.id {
                assert_eq!(mount_point.len(), 3, "mount point is C:/ shaped");
                assert!(mount_point.ends_with(":/"));
                assert_eq!(entry.path.as_deref(), Some(mount_point.as_str()));
                assert_eq!(entry.availability, RootAvailability::Ready);
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_volume_entries_live_under_volumes() {
        for entry in discover_roots() {
            if let RootId::Volume { mount_point } = &entry.id {
                assert!(mount_point.starts_with("/Volumes/"));
                assert_eq!(entry.path.as_deref(), Some(mount_point.as_str()));
                assert_eq!(entry.availability, RootAvailability::Ready);
            }
        }
    }
}
