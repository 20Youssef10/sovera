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
//!
//! Saved network locations are likewise store user data, kept apart
//! from the pure enumeration above: [`network_location_entries`]
//! maps stored [`NetworkLocation`]s to catalogue children of the
//! `Network` singleton (no protocol client exists, so non-`file`
//! schemes are honestly [`RootAvailability::UnsupportedProtocol`]),
//! and [`merge_network_locations`] places them immediately after
//! that singleton, before Trash.
//!
//! On Android, the Java bridge supplies a volumes snapshot (plain
//! JSON data; Rust never sees a `StorageVolume` object).
//! [`android_volume_entries`] parses it into mounted volume
//! entries and [`merge_android_volumes`] merges it into a
//! [`discover_roots`] catalogue. [`route_for_entry`] then decides,
//! per entry, whether a face opens it directly, through a SAF tree
//! grant, or not at all ([`RootRoute`]).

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
    /// Saved locations are its children (see [`RootId::NetworkLocation`]);
    /// this singleton remains the "Network" landing entry itself.
    Network,
    /// A saved network location, identified by its full URI string
    /// (for example `smb://server/share` or `file:///srv/share`). The
    /// URI is opaque user data: it is stored and compared verbatim,
    /// never parsed into a backend path until a client exists for its
    /// scheme (see [`network_location_entries`]).
    NetworkLocation {
        /// The saved location's URI, exactly as stored.
        uri: String,
    },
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
    /// use `volume:<mount_point>`, saved network locations use
    /// `network:<uri>` (distinct from the `network` singleton key),
    /// and the Android entries use their kebab-case slugs
    /// (`android-primary`, …). Renaming a display label never changes
    /// a key.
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
            Self::NetworkLocation { uri } => format!("network:{uri}"),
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
    /// The entry's scheme has no client in this build (a saved
    /// network location such as `smb://…`, or a malformed URI).
    /// Opening it explains the missing protocol; it is never routed
    /// to a backend and never shown as an empty folder.
    UnsupportedProtocol,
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

/// One saved network location, as returned by
/// [`Store::list_network_locations`](crate::store::Store::list_network_locations).
///
/// `uri` is the stable identity (it becomes
/// [`RootId::NetworkLocation`]); `label` is display text only and may
/// be renamed without changing the identity. The order locations were
/// added in lives in the store (`added_at`), not here.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NetworkLocation {
    /// The saved location's URI, exactly as stored.
    pub uri: String,
    /// The user-facing label for this location.
    pub label: String,
}

/// Maps saved network locations onto catalogue entries, in input
/// order.
///
/// This is a pure mapping: it reads no store and performs no I/O, and
/// [`discover_roots`] deliberately stays that way too (it has no store
/// access). A face lists the saved locations from the store
/// ([`Store::list_network_locations`](crate::store::Store::list_network_locations)),
/// maps them here, and merges the result with
/// [`merge_network_locations`]. No protocol client is implied or
/// contacted: the URI is never opened, probed or parsed into a
/// backend path beyond the `file://` rule below.
///
/// Availability by scheme:
///
/// - `file://…` with a non-empty remainder is [`RootAvailability::Ready`]
///   and its `path` is the remainder with the `file://` prefix stripped
///   verbatim (`file:///srv/share` → `/srv/share`; a `localhost`
///   authority is dropped, so `file://localhost/srv/share` →
///   `/srv/share`). Scheme matching is case-insensitive. No existence
///   probe is made — `Ready` here means "locally openable in
///   principle", and a listing of a missing path surfaces its own
///   error in the face, exactly as for a volume.
/// - Every other well-formed scheme (`smb`, `nfs`, `ftp`, `sftp`,
///   `webdav`, and anything else) is
///   [`RootAvailability::UnsupportedProtocol`] with `path: None`:
///   SOVERA has no client for it yet (02 §6), so the entry explains
///   itself and stays in the catalogue instead of pretending to be an
///   empty folder.
/// - A malformed URI — no `://` separator, an empty or invalid scheme
///   (a scheme must start with a letter and continue with letters,
///   digits, `+`, `-` or `.`), or an empty remainder — is likewise
///   `UnsupportedProtocol` with `path: None`.
///
/// The entry `label` is the stored label. When it is empty (or only
/// whitespace), the label falls back to the URI verbatim, and to
/// `"Network location"` when the URI is empty too, so a malformed or
/// unlabelled row is still identifiable in a face.
pub fn network_location_entries(locations: &[NetworkLocation]) -> Vec<RootEntry> {
    locations
        .iter()
        .map(|location| {
            let (path, availability) = network_location_path(&location.uri);
            RootEntry::new(
                RootId::NetworkLocation {
                    uri: location.uri.clone(),
                },
                &network_location_label(location),
                path,
                availability,
            )
        })
        .collect()
}

/// The display label for one saved location: the stored label, else
/// the URI, else a fixed placeholder (see [`network_location_entries`]).
fn network_location_label(location: &NetworkLocation) -> String {
    if !location.label.trim().is_empty() {
        location.label.clone()
    } else if !location.uri.is_empty() {
        location.uri.clone()
    } else {
        "Network location".to_owned()
    }
}

/// Resolves one saved URI to its catalogue `(path, availability)`
/// pair. Only `file://` resolves to a local path; every other scheme
/// and every malformed URI is honestly `UnsupportedProtocol`.
fn network_location_path(uri: &str) -> (Option<String>, RootAvailability) {
    let Some(separator) = uri.find("://") else {
        return (None, RootAvailability::UnsupportedProtocol);
    };
    let scheme = &uri[..separator];
    let mut scheme_chars = scheme.chars();
    let scheme_is_valid = matches!(scheme_chars.next(), Some(first) if first.is_ascii_alphabetic())
        && scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_is_valid {
        return (None, RootAvailability::UnsupportedProtocol);
    }
    let remainder = &uri[separator + "://".len()..];
    if remainder.is_empty() {
        return (None, RootAvailability::UnsupportedProtocol);
    }
    if !scheme.eq_ignore_ascii_case("file") {
        return (None, RootAvailability::UnsupportedProtocol);
    }
    // A `localhost` authority names this machine, so the path after
    // it is already absolute; dropping it keeps `file://localhost/…`
    // from becoming a bogus relative `localhost/…` path. Any other
    // remainder is kept verbatim, i.e. the `file://` prefix stripped.
    let after_localhost = remainder
        .get(.."localhost".len())
        .filter(|host| host.eq_ignore_ascii_case("localhost"))
        .and_then(|_| remainder.get("localhost".len()..));
    let path = after_localhost
        .filter(|after_localhost| after_localhost.starts_with('/'))
        .unwrap_or(remainder);
    if path.is_empty() {
        (None, RootAvailability::UnsupportedProtocol)
    } else {
        (Some(path.to_owned()), RootAvailability::Ready)
    }
}

/// Merges saved network locations into an existing catalogue.
///
/// The supplied locations are authoritative for
/// [`RootId::NetworkLocation`] entries (mirroring
/// [`merge_android_volumes`] for volumes): any such entries already in
/// `roots` are dropped first, so a removed location disappears on
/// re-merge. Duplicate URIs in `locations` keep their first entry.
///
/// Flat-list order (the merge semantics for this slice): the
/// [`RootId::Network`] singleton remains the "Network" landing entry,
/// the saved locations follow it immediately as its children, and the
/// [`RootId::Trash`] singleton follows them. Because
/// [`discover_roots`] currently emits Trash before Network, merging a
/// non-empty location list moves the Trash singleton to after the
/// locations to achieve that order; merging an empty list leaves the
/// catalogue order untouched. When no Network singleton is present,
/// the locations are appended (still before a Trash singleton, when
/// one is present).
pub fn merge_network_locations(
    roots: Vec<RootEntry>,
    locations: &[NetworkLocation],
) -> Vec<RootEntry> {
    let mut seen_uris = std::collections::HashSet::new();
    let deduped: Vec<NetworkLocation> = locations
        .iter()
        .filter(|location| seen_uris.insert(location.uri.clone()))
        .cloned()
        .collect();
    let entries = network_location_entries(&deduped);

    let mut merged: Vec<RootEntry> = roots
        .into_iter()
        .filter(|entry| !matches!(entry.id, RootId::NetworkLocation { .. }))
        .collect();
    if entries.is_empty() {
        return merged;
    }

    // Hold the Trash singleton aside so it can be reinserted after the
    // locations; see the ordering note above.
    let trash = extract_first(&mut merged, &RootId::Trash);
    let insert_at = merged
        .iter()
        .position(|entry| entry.id == RootId::Network)
        .map(|network_index| network_index + 1)
        .unwrap_or(merged.len());
    let entry_count = entries.len();
    for (offset, entry) in entries.into_iter().enumerate() {
        merged.insert(insert_at + offset, entry);
    }
    if let Some(trash) = trash {
        merged.insert(insert_at + entry_count, trash);
    }
    merged
}

/// Removes and returns the first entry with `id`, if one is present.
fn extract_first(roots: &mut Vec<RootEntry>, id: &RootId) -> Option<RootEntry> {
    let position = roots.iter().position(|entry| &entry.id == id)?;
    Some(roots.remove(position))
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
/// Saved network locations are not included here: this function is
/// pure enumeration with no store access. Faces merge them in from
/// the store via [`merge_network_locations`] (see its ordering note
/// for the Network → locations → Trash flat-list order).
///
/// On Android the catalogue is the four static entries
/// (`AndroidPrimary` as `NeedsGrant`, `AndroidAppStorage` as
/// `Ready` — SOVERA's own directories need no grant — and
/// `AndroidData`/`AndroidObb` as `NeedsGrant`), all with `path:
/// None` until the Android face applies [`merge_android_volumes`]
/// with the Java volumes snapshot (`SoveraBridge.volumesJson()`).
/// Android entries never appear on desktop builds, and desktop XDG
/// entries never appear on Android.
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

/// The `fsUuid` value Android reports through
/// `StorageVolume.getUuid()` for the primary physical (public)
/// volume — the primary shared/external storage backed by
/// `Environment.getExternalStorageDirectory()`.
///
/// There is no public SDK constant for this value (the official
/// `StorageVolume` reference lists only `EXTRA_STORAGE_VOLUME`), so
/// it is matched as a literal. The authoritative primary signal is
/// `StorageVolume.isPrimary()`, which the fixed four-key snapshot
/// shape (`uuid`, `label`, `path`, `state`) does not carry; if a
/// device ever reports a different or null primary UUID, the
/// primary path fill in [`merge_android_volumes`] simply does not
/// happen — an honest no-fill, never a guessed volume. Device
/// verification of this value belongs to the Android CI/device
/// matrix.
pub const ANDROID_PRIMARY_VOLUME_UUID: &str = "primary_physical";

/// One raw volume row from the Java snapshot, before catalogue
/// filtering. `label` and `state` default to the empty string when
/// the snapshot omits them or carries JSON `null`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AndroidVolumeSnapshotEntry {
    uuid: Option<String>,
    label: String,
    path: Option<String>,
    state: String,
}

/// Converts a Java volumes snapshot into mounted `Volume` catalogue
/// entries.
///
/// `snapshot_json` is the string returned by
/// `SoveraBridge.volumesJson()`: a JSON array of
/// `{"uuid":String|null,"label":String,"path":String|null,"state":String}`
/// objects. One entry is produced per mounted volume, in snapshot
/// order, deduplicated by mount point (the path): `id` is
/// `Volume { mount_point: path }`, `path` is the same string, and
/// `label` is the snapshot label (falling back to the UUID, then to
/// the last path component, when the label is empty).
///
/// Only mounted volumes are listed, per the Explorer requirements
/// (unmounted/ejected volumes are not listed): an entry is skipped
/// when its `path` is `null` or empty (the Java side emits `null`
/// exactly when `StorageVolume.getDirectory()` is `null`, i.e. the
/// volume is not mounted), or when its `state` is a non-empty value
/// other than `"mounted"` / `"mounted_ro"` (the documented
/// `Environment.MEDIA_*` string values). A `"mounted_ro"` entry is
/// `ReadOnly`; other mounted entries are `Ready`.
///
/// The parser is a small strict hand parser for exactly this shape
/// (`sovera-core` deliberately does not depend on `serde_json`):
/// key order is irrelevant, unknown keys are skipped, and any
/// structural malformation — not an array, an unterminated string
/// or object, a bad escape, trailing garbage — rejects the whole
/// snapshot as an empty list. It never panics. This is a pure
/// function, compiled on every platform; [`discover_roots`] does
/// not call it — the Android face merges the snapshot in via
/// [`merge_android_volumes`].
pub fn android_volume_entries(snapshot_json: &str) -> Vec<RootEntry> {
    android_volume_entries_from_snapshot(&parse_android_volume_snapshot(snapshot_json))
}

/// Merges a Java volumes snapshot into an existing catalogue.
///
/// The snapshot is authoritative for `Volume` entries: any existing
/// `Volume` entries in `roots` are dropped and replaced by the
/// mounted snapshot volumes (see [`android_volume_entries`]),
/// inserted before the first `Trash`/`Network` entry (mirroring
/// [`discover_roots`]' trailing virtual roots), or appended when
/// neither is present. A malformed snapshot therefore yields the
/// non-volume catalogue unchanged, with no volumes.
///
/// The primary volume (UUID [`ANDROID_PRIMARY_VOLUME_UUID`],
/// mounted, with a path) additionally fills the `AndroidPrimary`
/// entry when one is present: its `path` is updated, while its
/// label and `NeedsGrant` availability are left untouched — knowing
/// the mount path grants no access under scoped storage, and
/// browsing primary storage still needs a SAF grant (see
/// [`route_for_entry`]). The primary volume is then represented by
/// `AndroidPrimary` alone and is not duplicated as a `Volume`
/// entry; when no `AndroidPrimary` entry exists it appears as an
/// ordinary `Volume` entry instead. Snapshot volumes whose path
/// already belongs to a retained non-volume entry are likewise not
/// duplicated. `AndroidData`/`AndroidObb` paths are not filled
/// here; per-volume grant handling is a later slice.
pub fn merge_android_volumes(roots: Vec<RootEntry>, snapshot_json: &str) -> Vec<RootEntry> {
    let snapshot = parse_android_volume_snapshot(snapshot_json);
    let mut volumes = android_volume_entries_from_snapshot(&snapshot);
    let mut merged: Vec<RootEntry> = roots
        .into_iter()
        .filter(|entry| !matches!(entry.id, RootId::Volume { .. }))
        .collect();

    let primary_path = snapshot
        .iter()
        .find(|volume| {
            volume.uuid.as_deref() == Some(ANDROID_PRIMARY_VOLUME_UUID)
                && volume.path.as_deref().is_some_and(|path| !path.is_empty())
                && (volume.state.is_empty()
                    || matches!(volume.state.as_str(), "mounted" | "mounted_ro"))
        })
        .and_then(|volume| volume.path.clone());
    if let Some(primary_path) = &primary_path
        && let Some(primary) = merged
            .iter_mut()
            .find(|entry| entry.id == RootId::AndroidPrimary)
    {
        primary.path = Some(primary_path.clone());
        // AndroidPrimary now represents the primary volume; do not
        // also list it as a separate Volume entry.
        volumes.retain(|entry| entry.path.as_deref() != Some(primary_path.as_str()));
    }

    // Never duplicate a mount point a retained entry already owns.
    volumes.retain(|entry| !merged.iter().any(|kept| kept.path == entry.path));

    let insert_at = merged
        .iter()
        .position(|entry| matches!(entry.id, RootId::Trash | RootId::Network))
        .unwrap_or(merged.len());
    for (offset, volume) in volumes.into_iter().enumerate() {
        merged.insert(insert_at + offset, volume);
    }
    merged
}

/// Builds mounted `Volume` entries from already-parsed snapshot rows.
fn android_volume_entries_from_snapshot(snapshot: &[AndroidVolumeSnapshotEntry]) -> Vec<RootEntry> {
    let mut seen = std::collections::HashSet::new();
    let mut entries = Vec::new();
    for volume in snapshot {
        let Some(path) = volume.path.as_deref().filter(|path| !path.is_empty()) else {
            continue;
        };
        if !volume.state.is_empty() && !matches!(volume.state.as_str(), "mounted" | "mounted_ro") {
            continue;
        }
        if !seen.insert(path.to_owned()) {
            continue;
        }
        let label = if volume.label.is_empty() {
            match volume.uuid.as_deref().filter(|uuid| !uuid.is_empty()) {
                Some(uuid) => uuid.to_owned(),
                None => volume_label(path),
            }
        } else {
            volume.label.clone()
        };
        let availability = if volume.state == "mounted_ro" {
            RootAvailability::ReadOnly
        } else {
            RootAvailability::Ready
        };
        entries.push(RootEntry::new(
            RootId::Volume {
                mount_point: path.to_owned(),
            },
            &label,
            Some(path.to_owned()),
            availability,
        ));
    }
    entries
}

/// Parses the Java volumes snapshot, returning an empty list for
/// any malformed input (the envelope is all-or-nothing: a partially
/// parsed snapshot is never guessed at).
fn parse_android_volume_snapshot(snapshot_json: &str) -> Vec<AndroidVolumeSnapshotEntry> {
    let mut parser = SnapshotParser::new(snapshot_json);
    parse_snapshot_entries(&mut parser).unwrap_or_default()
}

fn parse_snapshot_entries(
    parser: &mut SnapshotParser<'_>,
) -> Option<Vec<AndroidVolumeSnapshotEntry>> {
    parser.skip_whitespace();
    parser.expect(b'[')?;
    parser.skip_whitespace();
    let mut entries = Vec::new();
    if parser.expect(b']').is_some() {
        parser.skip_whitespace();
        return parser.at_end().then_some(entries);
    }
    loop {
        entries.push(parser.parse_entry()?);
        parser.skip_whitespace();
        if parser.expect(b',').is_some() {
            continue;
        }
        parser.expect(b']')?;
        break;
    }
    parser.skip_whitespace();
    parser.at_end().then_some(entries)
}

/// Depth cap for skipping unknown snapshot keys, so adversarial or
/// corrupt JSON cannot exhaust the stack (snapshots come from our
/// own Java emitter, but the parser still never panics).
const MAX_SNAPSHOT_SKIP_DEPTH: usize = 16;

/// Minimal strict JSON cursor for the fixed snapshot shape. Every
/// failure is `None` (malformed); strings decode the standard JSON
/// escapes including `\uXXXX` surrogate pairs, and raw control
/// characters inside strings are malformed, as in JSON itself.
struct SnapshotParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SnapshotParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn consume_literal(&mut self, literal: &[u8]) -> Option<()> {
        let rest = self.bytes.get(self.pos..)?;
        if rest.starts_with(literal) {
            self.pos += literal.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_entry(&mut self) -> Option<AndroidVolumeSnapshotEntry> {
        self.skip_whitespace();
        self.expect(b'{')?;
        let mut entry = AndroidVolumeSnapshotEntry {
            uuid: None,
            label: String::new(),
            path: None,
            state: String::new(),
        };
        self.skip_whitespace();
        if self.expect(b'}').is_some() {
            return Some(entry);
        }
        loop {
            self.skip_whitespace();
            let key = self.parse_string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            self.skip_whitespace();
            match key.as_str() {
                "uuid" => entry.uuid = self.parse_string_or_null()?,
                "label" => entry.label = self.parse_string_or_null()?.unwrap_or_default(),
                "path" => entry.path = self.parse_string_or_null()?,
                "state" => entry.state = self.parse_string_or_null()?.unwrap_or_default(),
                _ => self.skip_value(0)?,
            }
            self.skip_whitespace();
            if self.expect(b',').is_some() {
                continue;
            }
            self.expect(b'}')?;
            return Some(entry);
        }
    }

    /// Parses a JSON string or `null`. The outer `None` means
    /// malformed; the inner `None` means an explicit JSON `null`.
    fn parse_string_or_null(&mut self) -> Option<Option<String>> {
        self.skip_whitespace();
        if self.peek() == Some(b'"') {
            self.parse_string().map(Some)
        } else {
            self.consume_literal(b"null")?;
            Some(None)
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut decoded: Vec<u8> = Vec::new();
        loop {
            let byte = self.peek()?;
            self.pos += 1;
            match byte {
                b'"' => return String::from_utf8(decoded).ok(),
                b'\\' => {
                    let escape = self.peek()?;
                    self.pos += 1;
                    match escape {
                        b'"' => decoded.push(b'"'),
                        b'\\' => decoded.push(b'\\'),
                        b'/' => decoded.push(b'/'),
                        b'b' => decoded.push(0x08),
                        b'f' => decoded.push(0x0C),
                        b'n' => decoded.push(b'\n'),
                        b'r' => decoded.push(b'\r'),
                        b't' => decoded.push(b'\t'),
                        b'u' => {
                            let character = self.parse_unicode_escape()?;
                            let mut buffer = [0u8; 4];
                            decoded
                                .extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
                        }
                        _ => return None,
                    }
                }
                0x00..=0x1F => return None,
                _ => decoded.push(byte),
            }
        }
    }

    fn parse_unicode_escape(&mut self) -> Option<char> {
        let first = self.parse_hex4()?;
        if (0xD800..=0xDBFF).contains(&first) {
            // A high surrogate must be followed by a low escape.
            self.expect(b'\\')?;
            self.expect(b'u')?;
            let second = self.parse_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&second) {
                return None;
            }
            let code_point = 0x1_0000 + ((first - 0xD800) << 10) + (second - 0xDC00);
            char::from_u32(code_point)
        } else if (0xDC00..=0xDFFF).contains(&first) {
            None
        } else {
            char::from_u32(first)
        }
    }

    fn parse_hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.peek()?;
            self.pos += 1;
            value = value * 16 + (byte as char).to_digit(16)?;
        }
        Some(value)
    }

    /// Skips any JSON value (for unknown snapshot keys).
    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_SNAPSHOT_SKIP_DEPTH {
            return None;
        }
        self.skip_whitespace();
        match self.peek()? {
            b'"' => {
                self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                self.skip_whitespace();
                if self.expect(b'}').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_whitespace();
                    self.parse_string()?;
                    self.skip_whitespace();
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_whitespace();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b'}')?;
                    return Some(());
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_whitespace();
                if self.expect(b']').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_whitespace();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b']')?;
                    return Some(());
                }
            }
            b't' => self.consume_literal(b"true"),
            b'f' => self.consume_literal(b"false"),
            b'n' => self.consume_literal(b"null"),
            _ => self.skip_number(),
        }
    }

    fn skip_number(&mut self) -> Option<()> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let integer_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == integer_start {
            return None;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let fraction_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == fraction_start {
                return None;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'-' | b'+')) {
                self.pos += 1;
            }
            let exponent_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exponent_start {
                return None;
            }
        }
        Some(())
    }
}

/// How a face opens one catalogue entry (the RootRouter decision).
///
/// Routing is a pure function of the [`RootEntry`]: the same entry
/// always routes the same way, on every platform. The variant
/// payloads are plain data — a direct local path, or the catalogue
/// storage key a SAF tree grant must be obtained for — never a
/// fabricated path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootRoute {
    /// SOVERA's own app storage: open directly through the local
    /// backend with no grant (the face resolves the app-owned path).
    OwnAppDirect,
    /// A volume or known folder with a real local path: open the
    /// path directly. Carries the path string.
    VolumeDirect(String),
    /// An Android location that needs a SAF tree grant before it
    /// can be browsed. Carries the entry's
    /// [`RootId::as_storage_key`], which the grant flow keys on.
    SafTree(String),
    /// A MediaStore library collection query (images/audio/video).
    /// Reserved for the Library collections, which are not
    /// [`RootEntry`] catalogue roots, so [`route_for_entry`] never
    /// returns it; the library slice routes its collections here.
    MediaStoreQuery,
    /// The entry exists but the platform permission or grant it
    /// needs has not been given yet, and it is not an Android SAF
    /// candidate (see [`RootRoute::SafTree`]).
    NeedsGrant,
    /// The entry cannot be opened as a directory route. Carries a
    /// short stable reason string for the face to show.
    Denied(String),
}

/// Routes one catalogue entry to the mechanism that opens it.
///
/// The matrix (availability first, then path):
///
/// - `AndroidAppStorage` always routes [`RootRoute::OwnAppDirect`]:
///   SOVERA's own directories need no grant on any volume.
/// - `AndroidPrimary`/`AndroidData`/`AndroidObb` with
///   [`RootAvailability::NeedsGrant`] route
///   [`RootRoute::SafTree`] keyed by storage key — a known mount
///   path (after [`merge_android_volumes`]) does not change this,
///   because scoped storage still forbids direct browsing.
///   `Ready`/`ReadOnly` with a path route
///   [`RootRoute::VolumeDirect`]; `Ready`/`ReadOnly` without a path
///   still route `SafTree`. `Missing`/`Revoked`/`Unmounted`/
///   `UnsupportedProtocol` route [`RootRoute::Denied`] with the
///   availability as the reason.
/// - Desktop entries (known folders, `Volume`, and saved
///   `NetworkLocation`s) with `Ready`/`ReadOnly` and a path route
///   `VolumeDirect` — a `file://` location therefore opens its
///   stripped local path directly; `NeedsGrant` routes
///   [`RootRoute::NeedsGrant`]; `Missing`, `Revoked`, `Unmounted`
///   and `UnsupportedProtocol` route `Denied` (the last is how an
///   `smb://…` location explains itself: no client exists); a
///   `Ready` entry with no path routes `Denied` (there is nothing
///   to open).
/// - `Trash` and `Network` always route
///   `Denied("handled by catalogue, not a directory route")`:
///   they are catalogue sections, not directories.
///
/// [`RootRoute::MediaStoreQuery`] is never returned here; it is
/// reserved for Library collections, which are not roots.
pub fn route_for_entry(entry: &RootEntry) -> RootRoute {
    match entry.id {
        RootId::Trash | RootId::Network => {
            RootRoute::Denied("handled by catalogue, not a directory route".to_owned())
        }
        RootId::AndroidAppStorage => RootRoute::OwnAppDirect,
        RootId::AndroidPrimary | RootId::AndroidData | RootId::AndroidObb => {
            match entry.availability {
                RootAvailability::NeedsGrant => RootRoute::SafTree(entry.id.as_storage_key()),
                RootAvailability::Ready | RootAvailability::ReadOnly => match &entry.path {
                    Some(path) => RootRoute::VolumeDirect(path.clone()),
                    None => RootRoute::SafTree(entry.id.as_storage_key()),
                },
                RootAvailability::Missing
                | RootAvailability::Revoked
                | RootAvailability::Unmounted
                | RootAvailability::UnsupportedProtocol => {
                    RootRoute::Denied(denied_reason(entry.availability))
                }
            }
        }
        _ => match entry.availability {
            RootAvailability::NeedsGrant => RootRoute::NeedsGrant,
            RootAvailability::Ready | RootAvailability::ReadOnly => match &entry.path {
                Some(path) => RootRoute::VolumeDirect(path.clone()),
                None => RootRoute::Denied("no path for this root".to_owned()),
            },
            RootAvailability::Missing
            | RootAvailability::Revoked
            | RootAvailability::Unmounted
            | RootAvailability::UnsupportedProtocol => {
                RootRoute::Denied(denied_reason(entry.availability))
            }
        },
    }
}

/// Stable short reason for a [`RootRoute::Denied`] availability.
fn denied_reason(availability: RootAvailability) -> String {
    match availability {
        RootAvailability::Missing => "location does not exist".to_owned(),
        RootAvailability::Revoked => "grant revoked".to_owned(),
        RootAvailability::Unmounted => "volume is not mounted".to_owned(),
        RootAvailability::UnsupportedProtocol => "unsupported protocol".to_owned(),
        // Ready/ReadOnly/NeedsGrant never reach here; keep the
        // strings honest summaries rather than a fabricated cause.
        RootAvailability::Ready => "not ready".to_owned(),
        RootAvailability::ReadOnly => "read-only".to_owned(),
        RootAvailability::NeedsGrant => "grant needed".to_owned(),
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
/// and the real path arrives via the app-owned default root, not
/// via the volumes snapshot. The other three honestly report
/// `NeedsGrant` until a grant exists; [`merge_android_volumes`] can
/// fill in `AndroidPrimary`'s real path from the Java snapshot
/// without changing its `NeedsGrant` availability.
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
#[cfg(any(
    target_os = "android",
    target_os = "linux",
    target_os = "windows",
    target_os = "macos",
    test
))]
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
        NetworkLocation, RootAvailability, RootEntry, RootId, RootRoute, android_volume_entries,
        annotate_bookmarks, discover_roots, merge_android_volumes, merge_network_locations,
        network_location_entries, parse_mounts, route_for_entry,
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

    fn fixture_entry(
        id: RootId,
        label: &str,
        path: Option<&str>,
        availability: RootAvailability,
    ) -> RootEntry {
        RootEntry::new(id, label, path.map(|path| path.to_owned()), availability)
    }

    /// The static Android catalogue shape, as `discover_roots`
    /// returns it on Android (built explicitly so host tests can
    /// exercise the merge and router identically).
    fn android_fixture_roots() -> Vec<RootEntry> {
        vec![
            fixture_entry(
                RootId::AndroidPrimary,
                "Main storage",
                None,
                RootAvailability::NeedsGrant,
            ),
            fixture_entry(
                RootId::AndroidAppStorage,
                "App storage",
                None,
                RootAvailability::Ready,
            ),
            fixture_entry(
                RootId::AndroidData,
                "Android/data",
                None,
                RootAvailability::NeedsGrant,
            ),
            fixture_entry(
                RootId::AndroidObb,
                "Android/obb",
                None,
                RootAvailability::NeedsGrant,
            ),
            fixture_entry(RootId::Trash, "Recycle Bin", None, RootAvailability::Ready),
            fixture_entry(RootId::Network, "Network", None, RootAvailability::Ready),
        ]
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
            RootId::NetworkLocation {
                uri: "smb://server/share".to_owned(),
            }
            .as_storage_key(),
            "network:smb://server/share",
            "a saved location keys under the network: prefix, never \
             colliding with the network singleton key"
        );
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
    fn network_location_identity_is_the_uri() {
        let first = RootId::NetworkLocation {
            uri: "smb://server/share".to_owned(),
        };
        let same = RootId::NetworkLocation {
            uri: "smb://server/share".to_owned(),
        };
        let other = RootId::NetworkLocation {
            uri: "smb://server/other".to_owned(),
        };

        assert_eq!(first, same);
        assert_ne!(first, other);
        assert_ne!(first, RootId::Network);
        // The storage key round-trips through Display: pins and face
        // models carry exactly this string.
        assert_eq!(first.as_storage_key(), "network:smb://server/share");
        assert_eq!(format!("{first}"), first.as_storage_key());
    }

    fn saved_location(uri: &str, label: &str) -> NetworkLocation {
        NetworkLocation {
            uri: uri.to_owned(),
            label: label.to_owned(),
        }
    }

    #[test]
    fn network_location_entries_map_schemes_honestly() {
        let entries = network_location_entries(&[
            saved_location("file:///srv/shared", "Shared"),
            saved_location("FILE://localhost/srv/shared", "Local shared"),
            saved_location("smb://server/share", "Server share"),
            saved_location("nfs://server/export", ""),
            saved_location("ftp://server/files", "Files"),
            saved_location("sftp://server/home/sam", "Home"),
            saved_location("gopher://server/old", "Old"),
        ]);

        assert_eq!(entries.len(), 7);

        // file:// is the only locally openable scheme: the prefix is
        // stripped (the localhost authority is dropped) and the entry
        // is Ready with that path. No existence probe is made.
        assert_eq!(
            entries[0].id,
            RootId::NetworkLocation {
                uri: "file:///srv/shared".to_owned(),
            }
        );
        assert_eq!(entries[0].label, "Shared");
        assert_eq!(entries[0].path.as_deref(), Some("/srv/shared"));
        assert_eq!(entries[0].availability, RootAvailability::Ready);
        assert_eq!(entries[1].path.as_deref(), Some("/srv/shared"));
        assert_eq!(entries[1].availability, RootAvailability::Ready);

        // Every other scheme has no client in this build.
        for entry in &entries[2..] {
            assert_eq!(entry.path, None, "{entry:?} must carry no path");
            assert_eq!(
                entry.availability,
                RootAvailability::UnsupportedProtocol,
                "{entry:?} must explain its missing protocol"
            );
        }
        // An empty stored label falls back to the URI.
        assert_eq!(entries[3].label, "nfs://server/export");
        assert!(!entries[0].bookmarked);
        assert_eq!(entries[0].capacity_bytes, None);
        assert_eq!(entries[0].free_bytes, None);
    }

    #[test]
    fn network_location_entries_tolerate_malformed_uris() {
        let entries = network_location_entries(&[
            saved_location("not-a-uri", ""),
            saved_location("://missing-scheme", "Broken"),
            saved_location("smb://", "Empty target"),
            saved_location("file://", "Empty file target"),
            saved_location("", ""),
            saved_location("1bad://server/share", "   "),
        ]);

        assert_eq!(entries.len(), 6);
        for entry in &entries {
            assert_eq!(entry.path, None, "{entry:?} must carry no path");
            assert_eq!(
                entry.availability,
                RootAvailability::UnsupportedProtocol,
                "{entry:?} must not pretend to be openable"
            );
        }
        // Label fallbacks: stored label, else the URI, else the
        // fixed placeholder; a whitespace-only label counts as empty.
        assert_eq!(entries[0].label, "not-a-uri");
        assert_eq!(entries[1].label, "Broken");
        assert_eq!(entries[4].label, "Network location");
        assert_eq!(entries[5].label, "1bad://server/share");
        // Identities are still the verbatim URIs.
        assert_eq!(
            entries[0].id,
            RootId::NetworkLocation {
                uri: "not-a-uri".to_owned(),
            }
        );
        assert_eq!(
            entries[4].id,
            RootId::NetworkLocation { uri: String::new() }
        );
    }

    #[test]
    fn merge_network_locations_places_locations_after_network_before_trash() {
        // `discover_roots` shape: Trash before the Network singleton.
        let roots = vec![
            fixture_entry(
                RootId::Home,
                "Home",
                Some("/home/sam"),
                RootAvailability::Ready,
            ),
            fixture_entry(RootId::Trash, "Recycle Bin", None, RootAvailability::Ready),
            fixture_entry(RootId::Network, "Network", None, RootAvailability::Ready),
            fixture_entry(
                RootId::NetworkLocation {
                    uri: "smb://stale/share".to_owned(),
                },
                "Stale",
                None,
                RootAvailability::UnsupportedProtocol,
            ),
        ];
        let locations = vec![
            saved_location("smb://server/share", "Server share"),
            saved_location("file:///srv/shared", "Shared"),
            // Duplicate URIs keep their first entry.
            saved_location("smb://server/share", "Duplicate"),
        ];

        let merged = merge_network_locations(roots, &locations);
        let ids: Vec<RootId> = merged.iter().map(|entry| entry.id.clone()).collect();
        assert_eq!(
            ids,
            vec![
                RootId::Home,
                RootId::Network,
                RootId::NetworkLocation {
                    uri: "smb://server/share".to_owned(),
                },
                RootId::NetworkLocation {
                    uri: "file:///srv/shared".to_owned(),
                },
                RootId::Trash,
            ],
            "Network landing, then its saved locations, then Trash; \
             the stale location is replaced, not kept"
        );
        assert_eq!(merged[2].label, "Server share");

        // Merging an empty list drops stale locations but leaves the
        // Trash/Network order untouched.
        let unmerged = merge_network_locations(merged.clone(), &[]);
        let ids: Vec<RootId> = unmerged.iter().map(|entry| entry.id.clone()).collect();
        assert_eq!(ids, vec![RootId::Home, RootId::Network, RootId::Trash]);
    }

    #[test]
    fn route_for_entry_network_locations() {
        // A file:// location routes like any Ready local path.
        let file_location =
            network_location_entries(&[saved_location("file:///srv/shared", "Shared")]).remove(0);
        assert_eq!(
            route_for_entry(&file_location),
            RootRoute::VolumeDirect("/srv/shared".to_owned())
        );

        // An unsupported scheme explains itself instead of opening.
        let smb_location =
            network_location_entries(&[saved_location("smb://server/share", "Server share")])
                .remove(0);
        assert_eq!(
            route_for_entry(&smb_location),
            RootRoute::Denied("unsupported protocol".to_owned())
        );

        // The Network singleton itself stays a catalogue section.
        let network = fixture_entry(RootId::Network, "Network", None, RootAvailability::Ready);
        assert_eq!(
            route_for_entry(&network),
            RootRoute::Denied("handled by catalogue, not a directory route".to_owned())
        );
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

    #[test]
    fn android_volume_entries_parse_mounted_volumes() {
        let snapshot = r#"[
            {"uuid":"primary_physical","label":"Internal storage","path":"/storage/emulated/0","state":"mounted"},
            {"state":"mounted","path":"/storage/1234-ABCD","label":"SD card","uuid":"1234-ABCD","unknown":42},
            {"uuid":null,"label":"USB drive","path":"/storage/ high-speed","state":"mounted_ro"}
        ]"#;
        let entries = android_volume_entries(snapshot);

        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries[0].id,
            RootId::Volume {
                mount_point: "/storage/emulated/0".to_owned(),
            }
        );
        assert_eq!(entries[0].label, "Internal storage");
        assert_eq!(entries[0].path.as_deref(), Some("/storage/emulated/0"));
        assert_eq!(entries[0].availability, RootAvailability::Ready);
        assert_eq!(entries[1].label, "SD card");
        assert_eq!(entries[1].path.as_deref(), Some("/storage/1234-ABCD"));
        // A read-only mounted volume is honestly ReadOnly, not Ready.
        assert_eq!(entries[2].availability, RootAvailability::ReadOnly);
        assert_eq!(entries[2].path.as_deref(), Some("/storage/ high-speed"));
    }

    #[test]
    fn android_volume_entries_skip_unmounted_and_dedupe() {
        let snapshot = r#"[
            {"uuid":"AAAA-1111","label":"Gone","path":null,"state":"unmounted"},
            {"uuid":"BBBB-2222","label":"Removed","path":"/storage/BBBB-2222","state":"removed"},
            {"uuid":"CCCC-3333","label":"Card","path":"/storage/CCCC-3333","state":"mounted"},
            {"uuid":"CCCC-3333","label":"Card again","path":"/storage/CCCC-3333","state":"mounted"},
            {"uuid":"DDDD-4444","label":"No path","path":"","state":"mounted"}
        ]"#;
        let entries = android_volume_entries(snapshot);

        assert_eq!(entries.len(), 1, "only the mounted volume survives");
        assert_eq!(entries[0].label, "Card", "first occurrence wins");
        assert_eq!(entries[0].path.as_deref(), Some("/storage/CCCC-3333"));
    }

    #[test]
    fn android_volume_entries_label_fallbacks_and_escapes() {
        let snapshot = r#"[
            {"uuid":"EEEE-5555","label":"","path":"/storage/EEEE-5555","state":"mounted"},
            {"uuid":null,"label":"","path":"/storage/FFFF-6666","state":"mounted"},
            {"uuid":"GGGG-7777","label":"My \"SD\" \\ card\nline","path":"/storage/GGGG-7777","state":"mounted"},
            {"uuid":"HHHH-8888","label":"caf\u00e9 \ud83d\ude00","path":"/storage/HHHH-8888","state":"mounted"}
        ]"#;
        let entries = android_volume_entries(snapshot);

        assert_eq!(entries.len(), 4);
        assert_eq!(
            entries[0].label, "EEEE-5555",
            "empty label falls back to uuid"
        );
        assert_eq!(
            entries[1].label, "FFFF-6666",
            "empty label and uuid fall back to the path component"
        );
        assert_eq!(entries[2].label, "My \"SD\" \\ card\nline");
        assert_eq!(entries[3].label, "café 😀");
    }

    #[test]
    fn android_volume_entries_tolerate_empty_and_malformed_snapshots() {
        assert!(android_volume_entries("").is_empty());
        assert!(android_volume_entries("[]").is_empty());
        assert!(android_volume_entries("  [  ]  ").is_empty());
        assert!(android_volume_entries("not json").is_empty());
        assert!(android_volume_entries("{}").is_empty());
        // Truncated, trailing-garbage and bad-escape snapshots all
        // reject the whole envelope rather than guessing.
        assert!(
            android_volume_entries(r#"[{"uuid":"X","label":"Y","path":"/x","state":"mounted"}"#)
                .is_empty()
        );
        assert!(
            android_volume_entries(
                r#"[{"uuid":"X","label":"Y","path":"/x","state":"mounted"}] junk"#
            )
            .is_empty()
        );
        assert!(
            android_volume_entries(
                r#"[{"uuid":"X","label":"bad \q escape","path":"/x","state":"mounted"}]"#
            )
            .is_empty()
        );
        assert!(android_volume_entries("[1,2,3]").is_empty());
        assert!(
            android_volume_entries(r#"[{"uuid":7,"label":"Y","path":"/x","state":"mounted"}]"#)
                .is_empty(),
            "a wrongly-typed known key rejects the whole snapshot"
        );
    }

    #[test]
    fn merge_android_volumes_fills_primary_path_without_duplicating_it() {
        let snapshot = r#"[
            {"uuid":"primary_physical","label":"Internal storage","path":"/storage/emulated/0","state":"mounted"},
            {"uuid":"1234-ABCD","label":"SD card","path":"/storage/1234-ABCD","state":"mounted"}
        ]"#;
        let merged = merge_android_volumes(android_fixture_roots(), snapshot);

        // Six inputs, plus the SD volume; the primary volume is
        // represented by AndroidPrimary alone.
        assert_eq!(merged.len(), 7);
        let primary = merged
            .iter()
            .find(|entry| entry.id == RootId::AndroidPrimary)
            .expect("android primary entry");
        assert_eq!(primary.path.as_deref(), Some("/storage/emulated/0"));
        assert_eq!(primary.label, "Main storage", "label is untouched");
        assert_eq!(
            primary.availability,
            RootAvailability::NeedsGrant,
            "a known path grants no access under scoped storage"
        );
        assert!(
            merged.iter().all(|entry| !(matches!(
                &entry.id,
                RootId::Volume { mount_point } if mount_point == "/storage/emulated/0"
            ))),
            "primary volume must not be duplicated as a Volume entry"
        );
        // Volumes sit before the trailing virtual roots.
        let sd_index = merged
            .iter()
            .position(|entry| entry.path.as_deref() == Some("/storage/1234-ABCD"))
            .expect("sd volume entry");
        let trash_index = merged
            .iter()
            .position(|entry| entry.id == RootId::Trash)
            .expect("trash entry");
        assert!(sd_index < trash_index, "volumes precede trash/network");
        assert_eq!(
            merged[sd_index].id,
            RootId::Volume {
                mount_point: "/storage/1234-ABCD".to_owned(),
            }
        );
    }

    #[test]
    fn merge_android_volumes_without_primary_leaves_android_primary_alone() {
        let snapshot = r#"[
            {"uuid":"1234-ABCD","label":"SD card","path":"/storage/1234-ABCD","state":"mounted"}
        ]"#;
        let merged = merge_android_volumes(android_fixture_roots(), snapshot);

        let primary = merged
            .iter()
            .find(|entry| entry.id == RootId::AndroidPrimary)
            .expect("android primary entry");
        assert_eq!(primary.path, None);
        assert_eq!(primary.availability, RootAvailability::NeedsGrant);
        assert_eq!(merged.len(), 7, "the SD volume is still added");
    }

    #[test]
    fn merge_android_volumes_replaces_existing_volumes_and_tolerates_malformed() {
        let mut roots = android_fixture_roots();
        roots.insert(
            0,
            fixture_entry(
                RootId::Volume {
                    mount_point: "/old/volume".to_owned(),
                },
                "Old",
                Some("/old/volume"),
                RootAvailability::Ready,
            ),
        );

        // Malformed snapshot: existing Volume entries are dropped
        // (the snapshot is authoritative) and nothing is added.
        let merged = merge_android_volumes(roots.clone(), "not json");
        assert!(
            merged
                .iter()
                .all(|entry| !matches!(entry.id, RootId::Volume { .. }))
        );
        assert_eq!(merged.len(), roots.len() - 1);

        // A well-formed snapshot replaces the stale volume.
        let snapshot = r#"[
            {"uuid":"1234-ABCD","label":"SD card","path":"/storage/1234-ABCD","state":"mounted"},
            {"uuid":"1234-ABCD","label":"SD card","path":"/storage/1234-ABCD","state":"mounted"}
        ]"#;
        let merged = merge_android_volumes(roots, snapshot);
        let volumes: Vec<&RootEntry> = merged
            .iter()
            .filter(|entry| matches!(entry.id, RootId::Volume { .. }))
            .collect();
        assert_eq!(volumes.len(), 1, "duplicate snapshot paths dedupe");
        assert_eq!(volumes[0].path.as_deref(), Some("/storage/1234-ABCD"));
    }

    #[test]
    fn route_for_entry_android_matrix() {
        let own = fixture_entry(
            RootId::AndroidAppStorage,
            "App storage",
            None,
            RootAvailability::Ready,
        );
        assert_eq!(route_for_entry(&own), RootRoute::OwnAppDirect);

        // NeedsGrant wins over a known path: the grant is still due.
        let primary = fixture_entry(
            RootId::AndroidPrimary,
            "Main storage",
            Some("/storage/emulated/0"),
            RootAvailability::NeedsGrant,
        );
        assert_eq!(
            route_for_entry(&primary),
            RootRoute::SafTree("android-primary".to_owned())
        );

        let primary_ready = fixture_entry(
            RootId::AndroidPrimary,
            "Main storage",
            Some("/storage/emulated/0"),
            RootAvailability::Ready,
        );
        assert_eq!(
            route_for_entry(&primary_ready),
            RootRoute::VolumeDirect("/storage/emulated/0".to_owned())
        );

        let primary_ready_no_path = fixture_entry(
            RootId::AndroidPrimary,
            "Main storage",
            None,
            RootAvailability::Ready,
        );
        assert_eq!(
            route_for_entry(&primary_ready_no_path),
            RootRoute::SafTree("android-primary".to_owned())
        );

        let data_grant = fixture_entry(
            RootId::AndroidData,
            "Android/data",
            None,
            RootAvailability::NeedsGrant,
        );
        assert_eq!(
            route_for_entry(&data_grant),
            RootRoute::SafTree("android-data".to_owned())
        );

        let obb_revoked = fixture_entry(
            RootId::AndroidObb,
            "Android/obb",
            Some("/storage/emulated/0/Android/obb"),
            RootAvailability::Revoked,
        );
        assert_eq!(
            route_for_entry(&obb_revoked),
            RootRoute::Denied("grant revoked".to_owned())
        );

        let data_missing = fixture_entry(
            RootId::AndroidData,
            "Android/data",
            None,
            RootAvailability::Missing,
        );
        assert_eq!(
            route_for_entry(&data_missing),
            RootRoute::Denied("location does not exist".to_owned())
        );

        let obb_unmounted = fixture_entry(
            RootId::AndroidObb,
            "Android/obb",
            None,
            RootAvailability::Unmounted,
        );
        assert_eq!(
            route_for_entry(&obb_unmounted),
            RootRoute::Denied("volume is not mounted".to_owned())
        );
    }

    #[test]
    fn route_for_entry_desktop_and_virtual_matrix() {
        let home = fixture_entry(
            RootId::Home,
            "Home",
            Some("/home/sam"),
            RootAvailability::Ready,
        );
        assert_eq!(
            route_for_entry(&home),
            RootRoute::VolumeDirect("/home/sam".to_owned())
        );

        let volume_ro = fixture_entry(
            RootId::Volume {
                mount_point: "/mnt/ro".to_owned(),
            },
            "ro",
            Some("/mnt/ro"),
            RootAvailability::ReadOnly,
        );
        assert_eq!(
            route_for_entry(&volume_ro),
            RootRoute::VolumeDirect("/mnt/ro".to_owned())
        );

        let volume_unmounted = fixture_entry(
            RootId::Volume {
                mount_point: "/mnt/sd".to_owned(),
            },
            "sd",
            Some("/mnt/sd"),
            RootAvailability::Unmounted,
        );
        assert_eq!(
            route_for_entry(&volume_unmounted),
            RootRoute::Denied("volume is not mounted".to_owned())
        );

        let desktop_missing = fixture_entry(
            RootId::Desktop,
            "Desktop",
            Some("/home/sam/Desktop"),
            RootAvailability::Missing,
        );
        assert_eq!(
            route_for_entry(&desktop_missing),
            RootRoute::Denied("location does not exist".to_owned())
        );

        let needs_grant = fixture_entry(
            RootId::Documents,
            "Documents",
            Some("/home/sam/Documents"),
            RootAvailability::NeedsGrant,
        );
        assert_eq!(route_for_entry(&needs_grant), RootRoute::NeedsGrant);

        let no_path = fixture_entry(RootId::Home, "Home", None, RootAvailability::Ready);
        assert_eq!(
            route_for_entry(&no_path),
            RootRoute::Denied("no path for this root".to_owned())
        );

        for id in [RootId::Trash, RootId::Network] {
            let virtual_root = fixture_entry(id.clone(), "Virtual", None, RootAvailability::Ready);
            assert_eq!(
                route_for_entry(&virtual_root),
                RootRoute::Denied("handled by catalogue, not a directory route".to_owned()),
                "{id:?} is a catalogue section, not a directory route"
            );
        }

        // MediaStoreQuery is reserved for Library collections and
        // is never produced for a catalogue root.
        let matrix = [
            home,
            volume_ro,
            volume_unmounted,
            desktop_missing,
            needs_grant,
            no_path,
        ];
        assert!(
            matrix
                .iter()
                .all(|entry| route_for_entry(entry) != RootRoute::MediaStoreQuery)
        );
    }
}
