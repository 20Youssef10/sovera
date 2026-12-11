---
date: 2026-12-11
category: episodes
tags: [explorer, architecture]
status: draft
---

# SOVERA Explorer — backend architecture (workstream 2)

Scope: the storage-roots catalogue, library aggregation, recycle bin,
network catalogue, Android SAF routing, and the core/VFS API contracts
behind the Explorer home/library/network experience. Responsive UI is
workstream 3, Android platform mechanics are workstream 4, CI
architectures are workstream 5. This document designs contracts and
data flow; it does not implement them.

Sources read for the current-state inventory: `crates/sovera-core`
(`lib.rs` `Session`, `config.rs`, `store.rs`, `mount.rs`, `grants.rs`,
`ops.rs`), `crates/sovera-vfs` (`lib.rs` trait, `local.rs`, `saf.rs`,
`entry.rs`, `path.rs`, `error.rs`), `crates/sovera-search/src/lib.rs`,
`gui/app/src/{lib,state,preview}.rs`, `gui/app/ui/app.slint` sidebar,
`gui/android/src/{mobile,bridge,seams}.rs`, and
`android/app/src/main/java/com/exapps/sovera/SafBridge.java`.
Platform facts are cited inline and collected in §12.

## 0. Decisions at a glance

| # | Decision |
|---|---|
| D1 | Roots are a typed catalogue owned by `sovera-core` (`roots` module), enumerated by platform *providers* behind traits. Android enumeration data crosses JNI as plain values from Java, exactly as the existing `SafJni` seam works; core stays portable and gains no Android dependency. |
| D2 | Every catalogue entry has a stable `RootId`. Faces navigate by `RootId`, never by bare sidebar labels. This fixes today's sidebar behaviour, where `section("Desktop")` is joined onto the current root by `resolve_open_target`. |
| D3 | Bookmarks remain user data in the existing `bookmarks` table and are *merged* with catalogue roots (pinned first); pinning is a new additive table, not a migration of bookmarks. |
| D4 | Library aggregation is a core service (`library` module) over provider traits: filesystem walk on desktop, MediaStore queries on Android, SAF-tree walk only inside already-granted trees. Results are windowed pages with per-root diagnostics, never an unbounded `Vec` of the whole tree. |
| D5 | "Recent/new files" is one definition everywhere: regular files whose modified time is inside a caller-supplied window (default 7 days), newest first. No per-platform "recently added" semantics. |
| D6 | The recycle bin is a trait extension with default `Unsupported` implementations (`list_trash` / `restore_trash` / `discard_trash` plus a separate `trash_caps()`, deliberately not new `BackendCaps` fields). Desktop Linux/Windows implement fully via the `trash` crate; macOS, archives and memory backends degrade honestly. |
| D7 | `trash_by_default` (today defined in config but read by no face or engine) is wired into one core policy function. Where a backend cannot recycle, `Trash` must not silently become permanent deletion: the policy returns a needs-confirmation outcome unless the user has explicitly chosen permanent deletion. |
| D8 | Android has two different recycle mechanisms and the design keeps them separate: MediaStore trash for media (user-consent `PendingIntent`, API 30+ batch API), and app-private staging for SAF/local files (copy-or-move into SOVERA-owned staging plus a persisted sidecar record). |
| D9 | Network locations are a catalogue of saved entries and mounted backends with explicit failure states. No SMB/NFS/SFTP client is designed or implied; LAN discovery is a deferred spike, not a v1 feature. |
| D10 | The direct-path-versus-SAF routing decision lives in one core resolver fed by the roots catalogue. `LocalBackend` and `SafBackend` stay dumb: local paths and opaque URIs respectively. Java owns all framework-object construction (URIs, volume objects); Rust owns state. |
| D11 | Android `Android/data` defaults to *one persisted tree grant per volume* for `Android/data` itself (and likewise `Android/obb`), acquired lazily on first entry — not per-package grants, which would exhaust the finite persisted-grant budget. Per-package browsing then happens inside the granted tree. |
| D12 | Roots, library roots and persisted SAF grants are three different things. Layer-2 extension grants (`GrantStore`) do not gate core-face browsing or library aggregation, and the library service is not exposed to extensions in v1. |

## 1. Current state (inventory)

What exists today, and the gaps this design must close:

- **Session and mounts.** `Session` holds one root plus one
  `Arc<dyn VfsBackend>`, or resolves per call through a `MountTable`
  (`Session::with_mounts`, `crates/sovera-core/src/lib.rs`,
  `mount.rs`). `MountTable` dispatches by scheme (`local`, `saf`) and
  by archive oid. There is no notion of a named catalogue of places.
- **Config.** `BehaviourConfig { trash_by_default: true,
  confirm_permanent_delete: true }` exists with serde defaults
  (`config.rs`) but no face or engine reads either field; faces choose
  `RemoveMode` explicitly (TUI `Verb::Trash`, term mappings). The
  defaults are currently inert policy data.
- **Store.** SQLite with `meta`, `bookmarks` (id/path/label/created_at)
  and the hash-chained `audit` table (`store.rs`). Bookmarks are
  written and listed by core tests only — no face reads them. The
  schema is applied with `IF NOT EXISTS` on open, so additive tables
  are the established migration shape. Note `PRAGMA user_version` is
  already used by the grants migration (`grants.rs`, version 1); new
  tables must not fight over it (see §3.5).
- **Grants.** Layer-2 `GrantStore` (subject/capability/scope) gates
  extension subjects and the core subject for extension-gateway
  checks (`grants.rs`). It is unrelated to Android SAF grants and to
  OS permissions; §7 keeps the three layers explicitly separate.
- **VFS trait.** Seven operations (`read_dir`, `metadata`,
  `create_dir`, `remove`, `rename`, `copy_file`, `open_read`,
  `open_write`), `BackendCaps { watch, random_write, atomic_rename,
  symlink, hardlink }`, `RemoveMode::{Trash, Permanent}` with a
  documented licence for backends without a bin to degrade `Trash` to
  permanent removal. `LocalBackend` (desktop) calls `trash::delete`
  on a blocking thread; on Android it degrades `Trash` to permanent
  removal (`local.rs`, `#[cfg(target_os = "android")]`). `SafBackend`
  degrades both modes to `DocumentsContract.deleteDocument`
  (`saf.rs`). Archive and memory backends degrade likewise. There is
  no list/restore/discard surface anywhere; `ops.rs` documents
  "`Remove(Trash)` has **no** inverse" for exactly this reason.
- **Search.** `sovera-search` provides fuzzy scoring, a streaming
  depth-first walk (`WalkIter`) with skip-and-report diagnostics,
  `.git` pruning, no symlink following, and bounded content grep.
  There is no recent-files or media-category query; the GUI "search"
  filters only the current directory listing by name substring.
- **Desktop GUI.** The sidebar (`app.slint` `Sidebar`) has hard-coded
  QUICK ACCESS / BOOKMARKS / MOUNTS / TAGS / DEVICES buttons whose
  string payloads flow to `request-open` and are joined onto the
  current root (`resolve_open_target`, `gui/app/src/lib.rs`), so
  "Desktop" opens `<current-root>/Desktop`, not the desktop folder.
  Listings run on worker threads into a generation-stamped cache
  truncated at 10,000 rows (`MAX_ROWS` in `preview.rs`); previews
  resolve through a locally built `MountTable::with_local_backend()`
  per call, while listings use `Session::open` (local-only). The
  desktop face therefore cannot browse SAF or archive roots today
  despite the mount machinery existing.
- **Android face.** `mobile.rs` lists through `Session::with_backend`
  with the bridge-installed SAF backend for `saf` scheme roots and
  `Session::open` otherwise, truncated at 10,000 entries, with the
  same generation-cache pattern. `bridge.rs` owns SAF root
  registration, caps merging, persisted-grant reconciliation and
  backend rebuild-on-revoke; `seams.rs` carries per-URI grant bits
  (`restored_caps` unions them into one global `SafCaps`). The default
  root is SOVERA's own app-specific external files dir (falling back
  to internal files dir) resolved in Java
  (`SoveraBridge.defaultRootPath`) — direct-path access to *own*
  app-specific storage already works via `LocalBackend`, which is the
  precedent for slice S4's routing rules. `SafBridge.java` implements
  the exact `SafJni` surface, per-operation live permission rechecks,
  `takePersistableUriPermission` with only the actually-held flags,
  and `releasePersistableUriPermission` hand-back. There is no
  MediaStore code anywhere, and no special handling of
  `Android/data`, `Android/obb`, per-app dirs or secondary volumes.
- **Budgets already in force.** 10,000-row listing truncation in both
  faces; a 100,000-name fuzzy-filter budget test in `sovera-search`
  (< 500 ms guard); bounded grep file size; 500 ms per-hook timeouts
  (`HOOK_BUDGET`). §4.5 sets library bounds in the same spirit.

## 2. Principles and capacity assumptions

1. **Faces stay I/O-free.** `GuiApp` is a pure state machine; all roots,
   library and trash data is gathered by face wiring on worker
   threads and mirrored in (the existing `ExtView`/`set_extensions`
   pattern is the precedent). The TUI may await core services
   directly because it already runs an async engine.
2. **Library and roots enumeration never block on a whole disk.**
   Enumeration is metadata-only and cheap; library scans are budgeted,
   cancellable and partial-with-diagnostics (the `SearchDiagnostic`
   pattern from `sovera-search`).
3. **Absence of permission is a state, not an error.** Every root and
   every library section carries an availability enum; a denied root
   contributes an explained empty section, never poisoned results
   and never an abort.
4. **No fabricated platform behaviour.** Where an OS refuses (SAF
   picker will not grant a folder, macOS trash listing is not
   available through the `trash` crate, MediaStore needs consent),
   the design surfaces that state instead of simulating the feature.
5. **Capacity assumptions.** One user profile per process; library
   scan budget 100,000 inspected entries per provider pass (§4.5);
   pages of at most a few hundred entries materialised to a face at
   once; no persistent library index in v1 (in-memory caches keyed by
   provider generation). These are deliberate v1 bounds, revisit only
   with measurements.

## 3. StorageRoots registry (`sovera-core::roots`)

### 3.1 Types (illustrative shapes)

```rust
pub struct RootId(pub String); // stable, see §3.4

pub enum RootKind {
    Home, Desktop, Documents, Downloads, Pictures, Music, Videos,
    Volume,            // a whole filesystem/volume (desktop partition, Android volume)
    AndroidData,       // <volume>/Android/data (see §7)
    AndroidObb,        // <volume>/Android/obb (see §7)
    PerApp,            // Android/data/<pkg> or <volume>/Android/data/<pkg>
    AppSpecific,       // SOVERA's own app-specific dirs (Android)
    System,            // OS system directories, read-only catalogue entries
    Trash,             // the recycle-bin virtual root (§5)
    Network,           // network catalogue entry: mounted, saved or OS-mounted (§6)
    SafTree,           // a persisted SAF tree root not otherwise classified
    Bookmark,          // a user bookmark row (merged view only)
    LibraryCollection, // Images/Audio/Video/Documents/Recent virtual roots
    AppsRoot,          // Android installed-apps virtual root
}

pub enum RootAvailability {
    Ready,
    Missing,           // path does not exist (dirs may return non-existent XDG dirs)
    NeedsGrant,        // Android: exists conceptually, no SAF/MediaStore permission yet
    Revoked,           // grant existed, reconciliation dropped it
    Unmounted,         // volume present in catalogue but not mounted
    ReadOnly,          // mounted read-only / system
    UnsupportedBackend,// network entry with no client in this build
    NotConnected,      // saved network entry never verified / currently unreachable
}

pub struct RootRecord {
    pub id: RootId,
    pub kind: RootKind,
    pub label: String,              // face-localisable msgid or provider label
    pub path: Option<VfsPath>,      // None for virtual roots (Library, Trash, Apps)
    pub section: RootSection,       // Home | QuickAccess | Volumes | Library | Network | System
    pub icon: &'static str,         // icon *name* only; assets are WS3
    pub capacity: Option<Capacity>, // None = unknown, never a fabricated 0
    pub availability: RootAvailability,
    pub writable: bool,
    pub pinned: bool,
    pub order: i32,                 // merge/order key, see §3.5
    pub grant: Option<RootGrant>,   // Android SAF/MediaStore state, §7.3
}

pub struct Capacity { pub total_bytes: Option<u64>, pub free_bytes: Option<u64> }
```

`RootSection` is a grouping hint for the faces (WS3 decides final
presentation); the backend guarantees only that every record has
exactly one section and a deterministic order within it.

### 3.2 Catalogue contents

Desktop (Linux/Windows/macOS):

- `home`, `desktop`, `documents`, `downloads`, `pictures`, `music`,
  `videos` from the `dirs` crate (workspace pins `dirs = "6"`;
  functions `home_dir`, `desktop_dir`, `document_dir`,
  `download_dir`, `picture_dir`, `audio_dir`, `video_dir` — XDG user
  dirs on Linux, Known Folders on Windows, standard dirs on macOS
  [dirs docs, §12]).
- Volumes/partitions (see §3.3 for the honest enumeration limits).
- `trash` virtual root opening the recycle-bin service (§5).
- Network section: mounted backends from the session `MountTable`
  (archive mounts today) plus saved network locations (§6).
- Library collections as virtual roots (`library:images` etc.) whose
  "open" action runs a library query instead of a directory listing.

Android:

- Primary volume root (`/storage/emulated/0` equivalent), secondary
  volumes (`volume:<uuid-or-name>`, §3.4), each volume's standard
  dirs (DCIM, Pictures, Music, Movies, Download, Documents under that
  volume) as quick roots.
- `Android/data` and `Android/obb` per volume, per-app children
  (`per-app:<volume>:<package>`), SOVERA's own app-specific dirs
  (external files dirs on *all* volumes via `getExternalFilesDirs`,
  internal files dir), Apps virtual root, System entries supplied by
  the bridge (e.g. the root directory returned by
  `Environment.getRootDirectory()`), Trash, Library collections,
  Network.

### 3.3 Enumeration per platform

**Desktop provider (in `sovera-core`, std + `dirs` only).** XDG/Known
Folder roots: take the `dirs` value if `Some`, existence-check with
`std::fs::metadata` (a `dirs` path that does not exist is
`Missing`, never created implicitly), label from the kind. Volumes:
there is no std mount enumeration, so v1 is deliberately approximate
and provider-swappable:

- Linux: parse `/proc/self/mounts` (kernel interface, std-only),
  keep real filesystems (`ext4`, `vfat`, `ntfs3`, …), dedupe by mount
  point, skip pseudo/network filesystems (`proc`, `sysfs`, `tmpfs`,
  `cgroup*`, `fuse*`, `nfs`, `smb`…). Even mounted-in-OS network
  shares appear here as ordinary local paths — that is correct: the
  OS mounted them, `LocalBackend` can list them.
- Windows: probe drive letters `A:`–`Z:` for an existing root via
  `std::fs::metadata`; empty removable drives will read as missing
  (documented v1 limit; a `GetLogicalDrives` FFI is a later provider
  upgrade behind the same trait).
- macOS: filesystem root plus the distinct ancestors of the `dirs`
  roots; no fuller partition list in v1.

Capacity/free space "where cheap": Rust std exposes no free-space
query. v1 therefore returns `capacity: None` on desktop unless the
provider slice adds small `cfg` platform calls (`statvfs` on Unix,
`GetDiskFreeSpaceEx` on Windows) inside `sovera-vfs` next to the
existing `fcntl` precedent — a dependency decision for that slice,
never a guessed zero. Android capacity comes from the Java bridge
(`StorageStatsManager` free/total bytes per volume UUID [Android
docs, §12]) cached with a TTL, because those queries can be slow.

**Android provider (Java bridge → plain values → core merge).**
Following the `SafJni` rule "Java owns framework objects; Rust owns
state", a new bridge entry returns a flattened snapshot: for each
`StorageManager.getStorageVolumes()` entry — description
(`getDescription`), directory (`getDirectory`, null when unmounted),
state (`getState`), `isPrimary`, `isRemovable`, `isEmulated`,
`getUuid`/`getStorageUuid`, MediaStore volume name
(`getMediaStoreVolumeName`) [StorageManager/StorageVolume docs,
§12] — plus app-specific dirs and system dirs. The same bridge call
reports, per volume, whether a persisted SAF tree grant already
covers the volume root / `Android/data` / `Android/obb` (matched
against `getPersistedUriPermissions`, never by constructing URIs in
Rust). Core converts the snapshot into `RootRecord`s, applies
ordering/pinning/bookmark merge, and serves faces. Volume-mount
changes re-run enumeration; `registerStorageVolumeCallback` exists
for push notification and is a WS4 optimisation, not required for
the contract.

### 3.4 Stable IDs

- Built-ins: fixed slugs (`home`, `desktop`, `volume:primary`, …).
- Desktop volumes: mount point path (`volume:/mnt/data`, `volume:C:/`)
  — stable across runs on the same machine, which is all pinning and
  bookmarks need.
- Android volumes: `volume:<uuid>` from `getUuid()`/`getStorageUuid()`
  when present, else `volume:<media-store-volume-name>`, else
  `volume:primary:<index>`. Never the directory path alone (it
  changes shape across Android versions less often than UUIDs, but
  UUID survives remounts and slot moves).
- Android volumes' standard dirs and Android/data/obb:
  `volume:<id>/dcim`, `…/android-data`, `…/android-obb`;
  per-app: `…/android-data/<package>`.
- SAF tree roots not otherwise classified: `saf:<sha256(uri)
  truncated>` — computed in core (it already has `sha2`), so logs and
  face state never carry raw `content://` URIs (the existing SAF-3
  no-log rule). The human label is supplied by the bridge (decoded
  document id), never derived in Rust from the URI.
- Bookmarks: `bookmark:<rowid>` (§3.5).
- Library collections: `library:images|audio|video|documents|recent`;
  trash: `trash`; apps: `apps`; network: `network:<rowid>`.

IDs are opaque to faces: they round-trip, compare, and sort — nothing
else. Renaming a label never changes an ID.

### 3.5 Ordering, pinning, bookmark merge (store additions)

New additive tables in the existing `IF NOT EXISTS` schema style
(no `user_version` bump; the grants migration owns version 1 and
only ever writes it when `< 1`):

```sql
CREATE TABLE IF NOT EXISTS root_pins (
    root_id    TEXT PRIMARY KEY,
    pinned     INTEGER NOT NULL,   -- 1 = pinned section entry
    position   INTEGER NOT NULL,   -- user order within pinned set
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS network_locations (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    label      TEXT NOT NULL,
    target     TEXT NOT NULL,      -- user-typed host/path/protocol string, opaque
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS trash_staging (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    origin_backend TEXT NOT NULL,  -- "saf" in v1 (local-android staging uses in-dir .meta sidecars, §5.3)
    origin_uri     TEXT NOT NULL,  -- app-private DB only; never logged
    origin_path    TEXT,           -- VfsPath string for local-android staging
    staged_path    TEXT NOT NULL,  -- path inside SOVERA staging dir
    display_name   TEXT NOT NULL,
    size           INTEGER NOT NULL,
    deleted_at     INTEGER NOT NULL
);
```

Merge rule for a `RootsSnapshot`: catalogue roots in provider order;
bookmarks whose path equals a catalogue root's path *annotate* that
root (label override + `pinned = true`) instead of duplicating it;
remaining bookmarks appear as their own records in insertion order
(the existing `list_bookmarks` order). Duplicate bookmark paths are
already allowed by the store and stay allowed; merge dedupes only
against catalogue roots, first bookmark wins the annotation. Pinned
records sort first within their section by `position`, then label.
Bookmarks pointing at now-missing paths stay visible with
`Missing` availability (user data is never silently dropped).

### 3.6 Icon names

Records carry only an icon *name* string (`folder-home`, `drive`,
`folder-download`, `trash-empty`, `network`, `app-grid`, …). Asset
creation and glyph choice are WS3's deliverable; the backend
guarantees the name is stable and present for every record.

## 4. Library aggregation service (`sovera-core::library`)

### 4.1 Query model

```rust
pub enum LibraryKind { Images, Audio, Video, Documents, Recent }

pub struct LibraryQuery {
    pub kind: LibraryKind,
    pub roots: Vec<RootId>,        // empty = all Ready roots for the kind
    pub since_secs: u64,           // Recent window; default 7 days
    pub include_hidden: bool,      // default false
    pub page_size: usize,          // clamped to [1, MAX_LIBRARY_PAGE]
}

pub struct LibraryEntry {
    pub path: VfsPath,             // openable via the owning backend
    pub name: String,
    pub kind: LibraryKind,
    pub size: u64,
    pub modified: Option<i64>,
    pub root_id: RootId,
    pub source: LibrarySource,     // Walk | MediaStore | SafWalk
}

pub struct LibraryPage {
    pub entries: Vec<LibraryEntry>,
    pub next_cursor: Option<LibraryCursor>, // None = exhausted
    pub diagnostics: Vec<LibraryDiagnostic>, // per-root: denied/unmounted/truncated/provider-down
    pub truncated: bool,           // scan budget hit; results are partial
    pub generation: u64,           // cache generation this page came from
}
```

`LibraryService::query(query, cursor, cancel) -> Result<LibraryPage,
CoreError>` is async and cooperative-cancellable (§4.4). GUI faces
call it from their existing worker threads (blocking on the shared
runtime, as `rows_for`/`listing_for` do) and mirror pages into
`GuiApp`; the TUI awaits it directly. Sorting: media kinds newest
first by modified time (missing times last, then name); Recent
strictly by modified descending. Ordering must be total and stable
across pages of one generation, which the cursor encodes
(`offset` + generation + query fingerprint); a changed generation
invalidates outstanding cursors (`Err(Cancelled)`-style typed
`LibraryError::StaleCursor`, face restarts the query).

Classification: MediaStore rows classify by collection (authoritative
MIME grouping [Android media docs, §12]). Walk classification uses
one core-owned extension→kind table (lowercased extension; images
`jpg jpeg png gif webp bmp svg avif…`, audio `mp3 flac ogg wav m4a
aac opus…`, video `mp4 mkv webm avi mov…`, documents `pdf doc docx
xls xlsx ppt pptx odt txt md rtf csv…`). Unknown extensions appear
only in Recent. The table is data in core, unit-tested, and is the
single place WS1 can later adjust the "Documents" definition.

### 4.2 Providers

```rust
pub trait LibraryProvider: Send + Sync {
    fn source(&self) -> LibrarySource;
    async fn query(&self, q: &LibraryQuery, roots: &[RootRecord],
                   cursor: &LibraryCursor, budget: &mut ScanBudget,
                   cancel: &CancelFlag)
        -> Result<ProviderPage, LibraryError>;
    fn generation(&self, roots: &[RootRecord]) -> u64; // cheap change counter
}
```

- **DesktopWalkProvider.** Walks the requested roots (typically the
  `dirs` media roots plus Home) through the session `MountTable`
  backends, reusing the `sovera-search` walk rules: depth-first,
  `.git` pruned, symlinks not followed, single-component name
  validation, skip-and-report diagnostics. No Spotlight/Windows
  Search/tracker dependency in v1 — the walk is the index, bounded
  by §4.5. Default depth 4 generations (DCIM-style nesting without
  descending whole home trees by accident); callers may lower it.
  Overlapping roots (Home ⊃ Pictures) dedupe by canonical `VfsPath`
  string within the scan.
- **MediaStoreProvider (Android).** Queries `MediaStore.Images`,
  `.Video`, `.Audio` collections per volume
  (`MediaStore.<Kind>.Media.getContentUri(volumeName)` on API 29+,
  `EXTERNAL_CONTENT_URI` before [Android media docs]) through a JNI
  seam mirroring `SafJni`: Java runs the cursor query on a worker
  thread and returns one window of flattened rows
  (`["ok", id, mediaUri, documentUri, displayName,
  relativePath, mimeType, size, dateModifiedSecs, …]`), so JNI
  payloads stay page-sized. `dateModified` is converted from
  milliseconds to the project's Unix-seconds convention at the Java
  boundary (the existing `SafBridge.list` precedent). Documents on
  Android do **not** come from `MediaStore.Files`: under scoped
  storage that collection shows other apps' media only with
  `READ_EXTERNAL_STORAGE`, and other apps' downloads require SAF
  [Android media docs] — so Documents on Android is walk-based
  (below), MediaStore supplies Images/Audio/Video plus the media
  share of Recent, and Recent is the deduped union of both sources
  (§4.3). That split also determines the permission story: per-kind
  `READ_MEDIA_*` grants gate each media collection; without the
  relevant grant the provider returns an empty page with a
  `Denied{permission}` diagnostic, never an exception.
- **SafWalkProvider (Android, Documents/Recent).** Walks only trees
  the user has granted (persisted SAF roots, `Android/data` tree),
  through `SafBackend`. Honest limits, inherited from the backend:
  every level is a binder-IPC `list` call; display-name trails are
  the addressing scheme, so same-name siblings in one directory
  surface as diagnostics (existing WS8 HIGH-5 semantics) and their
  subtrees are skipped rather than guessed. Entry budgets (§4.5)
  matter most here. Media kinds are *not* sourced from this provider
  when MediaStore is available, to avoid double lists (see dedup).
- **LocalWalkProvider (Android).** Direct-path walk for the places
  `LocalBackend` may legally touch without SAF: SOVERA's own
  app-specific dirs on every volume, and — on API 30+ — media files
  via direct paths where the relevant `READ_MEDIA_*` permission is
  held [Android media docs, "Direct file paths"]. Used for Recent
  over own storage; never used to reach other apps' `Android/data`
  (that is SAF only, §6).

### 4.3 Incremental results, caching, dedup

- **Cache.** In-memory, per `(kind, root-set fingerprint)`, keyed by
  provider **generation**. Android media generation derives from
  `MediaStore.getVersion(context, volumeName)` (changes when the
  store changes substantially; check at startup and on query
  [Android media docs]) plus `getGeneration()` monotonicity for
  detecting new media between full syncs. Walk generation is a
  scan-sequence counter bumped on explicit refresh, on any
  `OpsEngine` mutation through the same session, and on SAF-grant
  reconciliation (the bridge already rebuilds the SAF backend on
  revoke — the library cache must subscribe to that same event and
  drop affected entries immediately, §7).
- **No persisted library index in v1.** Persisting media metadata
  across restarts is a privacy and staleness liability (deleted
  files, revoked grants) for no required benefit; a SQLite-backed
  index table is a named future slice if measurements demand it.
- **Dedup across roots and providers.** Within a walk: canonical
  `VfsPath`. Across MediaStore vs SAF/local for the same Android
  file: the Java provider returns both `mediaUri` and the equivalent
  documents `documentUri` (`MediaStore.getMediaUri` /
  `getDocumentUri` conversions exist for exactly this pairing
  [Android API reference, §12]); the dedup key is the document URI
  when available, else the media URI, else `(volume,
  relativePath, displayName)`. Provider scoping (MediaStore owns
  media kinds; walks own Documents/Recent) makes cross-provider
  duplicates rare by construction; the key rule cleans up the
  remainder (e.g. Recent merging media + walk hits).
- **Privacy.** A root contributes entries only if it is `Ready` *and*
  its provider-side permission/grant currently holds. Denied,
  revoked, unmounted and budget-truncated roots each produce exactly
  one diagnostic with a machine-readable reason; faces render
  "permission needed — tap to grant" from that, not from string
  matching.

### 4.4 Cancellation

Two mechanisms, both already idiomatic in this codebase:

1. Dropping the future: walk steps are short `read_dir` awaits, so
   abandoning the query (GUI generation superseded) stops promptly.
2. A cooperative `CancelFlag` (`Arc<AtomicBool>` wrapper in core,
   checked between directory listings and between MediaStore
   windows) for the TUI and for explicit Cancel actions. Android JNI
   calls run on `spawn_blocking` like `SafBackend::call` and cannot
   be interrupted mid-call; their results are discarded if the flag
   or generation moved on (the same accept-and-discard semantics as
   the SAF `open` fd handling).

### 4.5 Memory bounds

Lessons applied: listings truncate at 10,000 rows in both faces; the
search crate budget-tests 100,000 names; grep bounds file bytes.
Library bounds (consts in core, tests assert them):

- `MAX_SCAN_ENTRIES = 100_000` inspected entries per provider pass
  (all roots of one query); hitting it sets `truncated = true` and
  stops, with already-collected entries still paged out.
- `MAX_LIBRARY_PAGE = 512` entries returned per query call
  (caller may ask less).
- Diagnostics capped at 100 per page (`diagnostics_truncated` flag
  beyond that).
- Default walk depth 4; SAF walk depth default 2 (IPC cost).
- Sorting happens over collected scan results (bounded above), never
  over an unbounded tree.

100k `LibraryEntry`s with owned `VfsPath`/`String`s is a few tens of
MB worst case — acceptable on desktop, and on Android the MediaStore
provider pages from cursors so the cap binds the walk providers
mainly. If device measurements disagree, the consts are the single
adjustment point.

## 5. Recycle bin

### 5.1 Trait extension (additive, default-degrading)

New types live in `sovera-vfs` (`trash.rs` module, re-exported):

```rust
pub struct TrashId(pub String); // opaque, backend-namespaced; faces never parse it

pub struct TrashEntry {
    pub id: TrashId,
    pub name: String,
    pub original_path: Option<VfsPath>, // None where the platform cannot say
    pub deleted_at: Option<i64>,        // Unix secs; None if unnormalisable (see below)
    pub size: Option<u64>,              // only where cheap (metadata call)
    pub backend_scheme: &'static str,
}

pub struct TrashCaps {
    pub list: bool,
    pub restore: bool,
    pub discard: bool,      // purge selected items
    pub empty: bool,        // purge all listed items
}
```

New `VfsBackend` default methods (existing implementations —
`LocalBackend`, `SafBackend`, archive, `MemoryVfs`, test fakes —
compile unchanged):

```rust
fn trash_caps(&self) -> TrashCaps { TrashCaps::unsupported() }
async fn list_trash(&self) -> Result<Vec<TrashEntry>, VfsError>
    { Err(VfsError::Unsupported("…".into())) }
async fn restore_trash(&self, _id: &TrashId) -> Result<(), VfsError>
    { Err(VfsError::Unsupported("…".into())) }
async fn discard_trash(&self, _ids: &[TrashId]) -> Result<(), VfsError>
    { Err(VfsError::Unsupported("…".into())) }
async fn empty_trash(&self) -> Result<(), VfsError>
    { Err(VfsError::Unsupported("…".into())) }
```

Deliberately **not** new `BackendCaps` fields: `BackendCaps` is
constructed by literal in every backend and test fake, so adding
fields breaks all of them for no benefit; a separate `trash_caps()`
mirrors the existing `SafCaps` precedent. `empty_trash` has no
default implementation built on list+discard: defaulting a
destructive "purge everything" onto a backend that only overrode
listing would be a footgun. Backends that implement discard may
implement empty as list-then-discard themselves.

Degradation rules (binding contract):

| Backend | `remove(Trash)` today | list / restore / discard |
|---|---|---|
| Local, Linux & Windows | `trash::delete` | **Full**: `trash::os_limited::{list, restore_all, purge_all}` [trash docs, §12] |
| Local, macOS | `trash::delete` (works) | `Unsupported`: `os_limited` is Windows/Linux-only in `trash` 5.x; no hand-rolled `~/.Trash` parsing in v1 |
| Local, Android | permanent (today) | **Staging implementation** (§5.3) — changes today's degradation |
| SafBackend | permanent `deleteDocument` | `Unsupported` in-backend; staging lives in the core service above it (§5.3) |
| Archive | permanent (repack-exclude) | `Unsupported` (items are inside a container file; no bin semantics) |
| Memory/testkit | permanent | `Unsupported` |

The `trash` crate's `TrashItem` carries
`{ id: OsString, name: OsString, original_parent: PathBuf,
time_deleted: i64 }` with `original_path()` joining parent+name
[trash docs]. Two mapping rules from that: (1) `TrashId` for the
desktop local backend is the crate's own system id (Windows parsing
name; Linux `.trashinfo` path) lossily stringified — opaque to
faces, sufficient to round-trip through `restore_all`/`purge_all`
within a session, and re-listing after restart re-derives the same
ids; (2) `time_deleted` on Linux without the `jiff` feature may be
negative [trash docs], so `deleted_at` is `Some` only when
`>= 0`, else `None` — never a nonsense 1969 date in the UI. All
`os_limited` calls are synchronous and, on Linux, touch mount-point
queries the crate itself flags as needing care around concurrent
`getmntent` users; they run on `spawn_blocking`, serialised, like
the existing `trash::delete` path [trash docs, "Potential UB"].

### 5.2 Core policy: wiring `trash_by_default`

One function in `sovera-core` resolves user intent before any
backend sees a removal:

```rust
pub enum RemoveResolution {
    Mode(RemoveMode),                 // Trash (backend can recycle) or Permanent (user chose / confirmed)
    NeedsConfirmation { degraded: bool }, // face must ask; degraded=true means "trash unavailable here, this will be permanent"
}
pub fn resolve_remove_mode(
    requested: Option<RemoveMode>,   // explicit face choice wins
    config: &BehaviourConfig,
    caps: TrashCaps,
) -> RemoveResolution;
```

Rules: explicit `Permanent` always honoured. Explicit or
config-default `Trash` + backend `trash_caps().list` (i.e. a real
bin exists) → `Mode(Trash)`. `Trash` requested but the backend has
no bin → `degredaded.permanent` only after confirmation
(`confirm_permanent_delete`); if the user disabled that
confirmation, the *explicit* user action (pressing Delete on a face
that asked for Trash) is itself the confirmation — but a bare
config default with no explicit request and no bin must still ask,
because `trash_by_default = true` on a SAF root must never again
mean silent destruction (the audit M-15 hazard). Faces that already
present their own confirmation dialog pass the outcome in as the
explicit request. `OpsEngine::plan_remove` gains a sibling that
takes `&Config` and uses this resolver; existing call sites keep
their signatures. Where restore is supported,
`Op::Remove{Trash}` gains the inverse `Op::RestoreTrash{id}`
recorded in the journal — closing the documented undo gap in
`ops.rs` for exactly the backends that can honour it.

### 5.3 Android recycle bin

Two disjoint populations, two mechanisms (WS4 details the platform
mechanics; this is the backend contract):

**(a) MediaStore media (Images/Video/Audio rows).** Android 11
(API 30)+ offers batch consent APIs: `createTrashRequest(resolver,
uris, trash)` returns a `PendingIntent` whose dialog the system
shows; trashing and *restoring* are the same call with the boolean
flipped, permanently-deleting uses `createDeleteRequest`
[Android media docs]. Trashed items are queryable via
`IS_TRASHED` / `QUERY_ARG_MATCH_TRASHED` [API reference] and are
permanently deleted by the system after a system-defined period;
only the preinstalled gallery app may set `IS_TRASHED` directly
without the dialog. Backend contract: a `MediaTrashGateway` JNI
seam (Java side) with `request_trash(uris, value) -> PendingIntent
token` and `query_trashed(kind, window) -> rows`. Rust cannot
complete these operations synchronously: `restore_trash` /
`discard_trash` for media return a typed `ConsentRequired` outcome
carrying the token id; the Android face launches it through the
existing Activity-Result/fragment machinery (`SafBridge` pattern),
and the result returns as a `UiCommand`-style event that clears or
retains the cache entries. Pre-API-30: no batch trash; own media may
be deleted directly, others' media needs `RecoverableSecurityException`
consent per item — v1 on pre-30 returns `Unsupported` for media
restore and explains "recycle bin needs Android 11+", permanent
delete remains available via the existing SAF/local paths.
`VfsBackend` is not involved: MediaStore items are not a tree.

**(b) SAF-tree files and Android-local files (everything else).**
The DocumentsProvider contract has no trash. Design: **app-private
staging**. Trashing copies (SAF) or moves (same-volume local) the
item into SOVERA's staging area — `<externalFilesDir>/
.sovera-trash/<id>/…` on the origin volume where possible, else the
primary volume's staging dir — and records origin URI/path, display
name, size and deletion time in a sidecar: a `trash_staging` store
row (§3.5) for SAF origins (written by the core service, below), or
a self-describing `.meta` file beside the staged payload for
Android-local origins (written by `LocalBackend`, which must not
depend on the core store — `sovera-vfs` sits below `sovera-core`).
Restore copies back to the recorded parent (numbered sibling on
collision, following `ConflictPolicy::Rename` conventions),
verifies size like `SafBackend::copy_file` does, then deletes the
staged copy and the sidecar. Discard deletes staged bytes and
sidecar. Limits, stated in the UI contract:

- Requires a writable staging volume with enough free space for a
  copy (SAF has no cross-directory move; `SafBackend::rename` is
  same-parent only by design). Copy-then-delete-original ordering:
  original is deleted only after the staged copy verifies; if the
  provider refuses delete (`FLAG_SUPPORTS_DELETE` absent) the trash
  operation fails with `PermissionDenied` and nothing is staged —
  we never claim "trashed" for a file still in place.
- Staged files are invisible to other apps and the system gallery
  (app-specific storage); recovery is possible only through SOVERA.
  That is precisely why (a) exists for media.
- No automatic expiry in v1; Empty Trash is the user's purge. Staged
  bytes count against SOVERA's app storage.
- Process death is safe: SAF sidecars persist in the store DB,
  local sidecars persist as files in the staging dir; staged paths
  are deterministic from the id in both cases.

Implementation placement: staging for **local-Android** lives inside
`LocalBackend`'s new trash methods (same-volume rename is cheap and
local; `list_trash` re-scans the staging dir and its `.meta` files,
so no database is needed in the VFS layer). That requires
`LocalBackend` to learn its staging directory: today it is a
stateless, `Copy` unit struct built by `::new()` everywhere, so
slice S6 adds an optional staging-path field
(`LocalBackend::with_staging_dir(path)` for the Android face;
`::new()` keeps `None`, and with no staging dir configured
`trash_caps()` reports `unsupported` and `Trash` keeps today's
degradation until the §5.2 confirmation policy applies). Losing
`Copy` is acceptable; `Clone`/`Default` and every existing
constructor call site keep working. Staging for **SAF** lives in a
core `RecycleBinService` above the `MountTable`, because it needs
cross-backend copy (SAF → local staging dir) plus store sidecars —
`SafBackend` itself stays a pure documents-contract adapter and
keeps reporting `trash_caps = unsupported`. The two sidecar
mechanisms are deliberately different: each lives in the layer that
owns the operation, and `RecycleBinService::list` merges both
populations behind one `TrashEntry` shape.

### 5.4 Core `RecycleBinService`

Faces talk to one service, not to backends directly:

```rust
pub struct RecycleBinService<'a> { /* mounts, store, staging dir, media gateway */ }
impl RecycleBinService<'_> {
    pub async fn list(&self, scheme: Option<&str>) -> Result<Vec<TrashEntry>, CoreError>;
    pub async fn restore(&self, id: &TrashId) -> Result<RestoreOutcome, CoreError>;
    pub async fn discard(&self, ids: &[TrashId]) -> Result<(), CoreError>;
    pub async fn empty(&self, scheme: &str) -> Result<(), CoreError>;
}
pub enum RestoreOutcome { Restored, ConsentRequired(MediaConsentToken) }
```

List merges three populations behind the one `TrashEntry` shape:
per-backend `list_trash` results (desktop native trash, Android
local staging), the service's own SAF staging rows (§5.3b), and —
on Android — the media gateway's trashed-items query (§5.3a).
Partial failure degrades to diagnostics per population (same pattern
as library), never to an empty-looking bin. Restore/discard audit-log
synchronously (`Store::append_audit`, not the queued writer: these
are user-initiated destructive-adjacent actions, like grant writes).
The virtual `trash` root's "open" runs `list` and renders entries;
opening a `TrashEntry` restores or discards by id — never by
reconstructed path.

## 6. Network locations (honest scope)

There is no SMB, NFS, SFTP or WebDAV client in the tree, and
`VfsPath::parse` rejects unknown schemes by design. The network
catalogue therefore lists exactly three kinds of entry, each with an
explicit state:

| Entry | Source | State model |
|---|---|---|
| Mounted backends | `MountTable` schemes + archive mounts registered in the session | `Mounted` — openable now through the normal backend path |
| OS-mounted shares | Desktop mount enumeration (§3.3) / Android SAF providers the user grants | ordinary `local`/`saf` roots; the OS owns the protocol |
| Saved locations | `network_locations` table (§3.5), user-typed label + target string | `SavedUnverified` → user chooses "connect" → if a backend for the target's scheme is registered, mount attempt; else `UnsupportedProtocol` |

Failure states a face must render distinctly (no fake empty folder —
the existing "listing errors surface in the status line" rule):
`UnsupportedProtocol` ("SOVERA has no client for smb://… yet"),
`NotConnected` (saved, never verified or last attempt failed),
`Unmounted` (archive oid not mounted), `NeedsGrant` (SAF network
provider not granted). Opening an entry without a backend produces
that explanation via the status/a11y channel, and the entry stays in
the catalogue.

Saved targets are stored as opaque strings and are **never** parsed
into `VfsPath` until a backend exists for the scheme; adding a
future `smb` scheme to `VfsPath` is a separate, deliberate change.
Credentials are out of scope entirely (no secret storage designed
here; the existing `secrets.use` capability is for extensions).

LAN discovery (mDNS/WS-Discovery/SSDP browsing): **deferred spike,
not v1.** It needs multicast UDP, Android multicast lock handling,
runtime permissions and per-OEM captive-network behaviour; none of
that is verified, and the catalogue works without it. If WS1/owner
later prioritises discovery, it arrives as a provider behind the
same `NetworkLocation` states (`DiscoveredUnverified`), never as a
protocol client smuggled in through the roots service.

## 7. Android SAF flows: routing, grants, `Android/data`

Payload mechanics (picker oddities per OEM/API level) are WS4's;
this section fixes the backend/API contract.

### 7.1 Where the routing decision lives

One resolver in `sovera-core::roots`, fed by the catalogue:

```
LogicalTarget { root_id, relative }  --RootRouter-->
  OwnAppDirect(path)      -> Session::open (LocalBackend)
  VolumeDirect(path)      -> Session::open (LocalBackend)   [API30+ media, READ_MEDIA_* held]
  SafTree(uri)            -> Session::with_backend / MountTable (SafBackend)
  MediaStoreQuery         -> LibraryService only (not browsable as a tree)
  NeedsGrant{root_id}     -> face launches picker (§7.2), then re-resolves
  Denied{reason}          -> explained empty state
```

`LocalBackend` keeps rejecting `://` paths; `SafBackend` keeps
requiring registered roots and per-op checks. The mobile face's
today's scheme branch (`listing_for`: saf → installed SAF backend,
else local) generalises into registering **both** backends in one
`MountTable` (the bridge already registers SAF into a
`BackendRegistry` via `register_android_saf`) and resolving every
root through it — the same table the desktop extension gateway
builds, minus the desktop's local-only limitation (§1).

### 7.2 Grant acquisition triggers

Lazy, on first entry, one grant per need:

- **Volume root / standard dirs:** `ACTION_OPEN_DOCUMENT_TREE`
  seeded at the volume (`StorageVolume.createOpenDocumentTreeIntent`
  starts the picker at that volume [StorageVolume docs]), or at the
  specific standard dir when only that dir is wanted. Official
  restrictions to surface, not fight: on API 30+ the tree picker
  cannot be used to request the internal-storage root, reliable
  SD-card roots, or `Download` itself, nor individual files inside
  `Android/data`/`Android/obb` via `ACTION_OPEN_DOCUMENT`
  [SAF docs, §12]. Where the picker refuses, the root shows
  `NeedsGrant` with the platform explanation and offers the nearest
  grantable ancestor — never a silent direct-path attempt.
- **`Android/data` / `Android/obb` (per volume):** first entry
  prompts for a *tree grant of the `Android/data` folder itself*
  (initial URI built in Java via `DocumentsContract` tree helpers,
  `EXTRA_INITIAL_URI`). Per-package entries then resolve by joining
  names inside that granted tree — package discovery is a listing
  of the granted tree, not a `PackageManager` scan. Rationale: one
  persisted grant per volume vs one per app; persisted grants are a
  finite per-app system budget and `SafBridge` already treats
  release-on-revoke as budget hand-back. WS4 must device-verify
  that the picker accepts `Android/data` as a tree target across
  API levels/OEMs; if an OEM refuses, the fallback state is an
  explained `NeedsGrant` naming the limitation, with per-package
  tree grants as the manual alternative (still one picker, rooted
  at the package dir) — the contract supports both because each
  granted tree is just another `SafTree` catalogue entry.
- **`Apps` root:** enumeration of *labels/packages* is a Java-bridge
  `PackageManager` snapshot (WS4); opening an app resolves to its
  `Android/data/<pkg>` entry under §7.1 (grant state inherited from
  the volume's `Android/data` grant) or, for SOVERA itself, its own
  app-specific dirs directly. App *internal* storage
  (`/data/data/<pkg>`) is never a catalogue target: no permission
  model grants it to a third-party app.
- **Secondary volumes:** same flow per volume; the bridge supplies
  `createOpenDocumentTreeIntent`-equivalent seeding. Volume removal
  flips records to `Unmounted` and their cached library entries are
  dropped (generation bump), bookmarks retained.

### 7.3 Persisted grants and per-root caps

Today `SafCaps` is one global union envelope (`seams::merge_saf_caps`,
`restored_caps`): a write bit on any root makes the whole backend
claim write. The catalogue needs per-root truth. Design: the bridge
already delivers per-URI live grant bits at reconciliation
(`SafPermissions { retained, granted_flags }`); extend `seams` from
the union function to a per-root map
`BTreeMap<RootId, RootGrant { read, write, persisted, list_tree }>`
built from exactly those bits (missing entry = unknown = no claim,
the existing conservative rule). `RootRecord.grant` carries it;
faces gate write actions per root from it. Evolving `SafBackend`
itself to per-root caps (replacing the global envelope with a map
keyed by registered root) is the clean long-term shape and is
listed as its own slice (S4) because it touches the backend's
`require_write` checks; until then the global envelope remains the
backend's safety floor and the catalogue is the UI's truth — the
backend must never be *more* permissive than the catalogue says.

Reconciliation events (grant revoked in system settings, volume
unmounted, app uninstalled) already flow through
`on_saf_permissions_changed` → backend rebuild. Contract addition:
the same event bumps roots/library generations and purges cached
entries for dropped roots. A revoked root's catalogue record moves
to `Revoked`; its bookmark/pin survive; opening it re-enters the
`NeedsGrant` flow instead of erroring.

### 7.4 System directories

Catalogue `System` records (desktop `/`, `/etc` style entries are
*not* enumerated as roots on desktop — the volume root plus `dirs`
roots suffice; Android system dirs come from the bridge) are forced
`writable = false`, `availability = ReadOnly` where the OS mounts
them read-only. Enforcement is defence-in-depth: faces hide
mutations (WS3), `OpsEngine` per-action failures remain the floor,
and the router marks system targets so a future
`Session`-level check can reject mutations with `PermissionDenied`
before the first action. No v1 attempt is made to make system dirs
writable (root, `MANAGE_EXTERNAL_STORAGE`, or shizuku-style paths
are all out of scope).

## 8. API contracts summary

### 8.1 `sovera-vfs` changes (additive)

- New `trash` module types (§5.1) and five default trait methods.
  Default impls return `Unsupported`, so `LocalBackend` (desktop
  full, Android staging), `SafBackend`, archive, `MemoryVfs`,
  `ScriptedVfs` and every test fake compile unmodified; conformance
  suites in `sovera-testkit` gain a trash section that *pins* each
  backend's documented degradation (extending the existing
  `RemoveMode::Trash` conformance expectations rather than replacing
  them).
- No `BackendCaps` field additions, no `VfsError` variant additions
  (faces already map the five variants; `ConsentRequired` for OR
  Android media trash lives above the VFS layer in
  `RestoreOutcome`, §5.4, precisely to avoid a new variant rippling
  into CLI exit-code mappings).
- `SafJni` gains no methods in v1 for trash (staging is core-level);
  `MediaTrashGateway` and the MediaStore query seam are new traits
  defined in `sovera-core::library`/`recycle`, implemented in the
  Android JNI layer beside `SafJni` — new JNI surface is WS4/native
  work, listed in slice S5/S6.

### 8.2 `sovera-core` additions

| Module | Public surface |
|---|---|
| `roots` | `RootId`, `RootKind`, `RootSection`, `RootAvailability`, `RootRecord`, `Capacity`, `RootGrant`, `RootsSnapshot`, `StorageRoots` service (`snapshot()`, `open_target(id) -> LogicalTarget`), `RootProvider` trait, `DesktopRootProvider`, `AndroidRootProvider` (data supplied by face/bridge), `RootRouter` |
| `library` | `LibraryKind`, `LibraryQuery`, `LibraryEntry`, `LibraryPage`, `LibraryCursor`, `LibraryDiagnostic`, `LibraryService`, `LibraryProvider`, `MediaLibraryGateway` trait, `CancelFlag`, bound consts |
| `recycle` | `TrashEntry`/`TrashId` re-exports, `TrashCaps` re-export, `RecycleBinService`, `RestoreOutcome`, `resolve_remove_mode`, `MediaTrashGateway` trait |
| `store` | additive tables (§3.5) + `add_root_pin`/`list_root_pins`, network-location add/list, trash-staging insert/list/delete — following the bookmarks add/list pattern |
| `config` | `BehaviourConfig` gains `library_recent_window_days: u32` (default 7) and `library_include_hidden: bool` (default false), both `serde(default)`-safe; `trash_by_default`/`confirm_permanent_delete` unchanged but now honoured (§5.2) |
| `ops` | `plan_remove` sibling using `resolve_remove_mode`; `Op::RestoreTrash` inverse where `trash_caps().restore` |
| `lib` | re-exports in the existing style; `Session` unchanged (routing happens before construction, §7.1) |

### 8.3 Face consumption

- **GUI (desktop & mobile).** Face wiring owns the providers'
  platform halves (desktop: none needed beyond core; Android: JNI
  snapshots). A `StorageRoots`/`LibraryService` call runs on the
  existing worker-thread + generation-cache machinery
  (`DirectoryCache`/`ListingCache` patterns); results mirror into
  `GuiApp` through value-free view structs like `ExtView`
  (`RootView`, `LibraryPageView` in state, `GuiApp` stays I/O-free).
  Sidebar/quick-access actions dispatch `OpenRoot(RootId)` — a new
  `GuiAction` handled by setting the root from the mirrored
  snapshot's `path`, never by joining a label. Truncation and
  diagnostics render from the typed fields, not status strings.
  The desktop face must thread its real `MountTable` (with SAF
  registered where the platform provides it) into listings and
  previews alike, replacing both `Session::open` in `rows_for` and
  the per-call local table in `preview_with_backend`.
- **TUI.** Awaits the same core services in its engine; menus list
  `RootsSnapshot` sections, Library view pages `LibraryService`
  results, trash view drives `RecycleBinService`. No new backend
  types are named by any face (audit H1/H2 discipline preserved:
  faces hold `MountTable`s and core services, never `LocalBackend`/
  `SafBackend` values — except the existing Android bridge, which
  constructs `SafBackend` as the JNI seam owner, unchanged).

### 8.4 Extension-grant implications (D12, expanded)

`GrantStore` scopes are paths, subjects are extensions or
`CORE_SUBJECT`. Three separations, enforced by construction:

1. **Core faces are not gated by Layer-2 grants** for browsing or
   library (they are gated by the OS and by SAF/MediaStore
   permissions). A root's presence in the catalogue therefore means
   "this place exists and here is its availability", nothing about
   extension access.
2. **Extensions get no library/roots API in v1.** If a future slice
   exposes one through `CapabilityGateway`, it must check
   `check_subject(ext, FsRead, root_path)` per root *before* that
   root's provider runs, with denied roots degrading to diagnostics
   exactly like OS-denied roots — and results must be filtered to
   granted roots only, since aggregation across ungranted roots
   would leak filenames across the grant boundary even if file
   contents stayed closed. Roots themselves are not grant scopes:
   granting `fs.read` on `/home/sam/Documents/**` does not make the
   `documents` *root* special, and the catalogue must never be used
   as a scope shortcut.
3. **SAF persisted grants and Layer-2 grants are independent.**
   Revoking a SAF grant in system settings shrinks what core faces
   and library can see (§7.3); revoking an extension's Layer-2 grant
   changes nothing for core faces. UI copy (WS3) must not conflate
   "grant folder access" (Android system picker) with extension
   permissions.

## 9. Data-flow diagrams

```mermaid
flowchart LR
    subgraph Providers["Platform providers (faces / JNI)"]
        DP["DesktopRootProvider<br/>(dirs + mounts, in core)"]
        AP["Android bridge snapshot<br/>(StorageManager volumes)"]
        MP["MediaStore gateway (JNI)"]
        MW["Walk via MountTable<br/>(Local / Saf / Archive)"]
    end
    subgraph Core["sovera-core"]
        ROOTS["StorageRoots<br/>catalogue + pins + bookmarks"]
        LIB["LibraryService<br/>walk + MediaStore, cached pages"]
        BIN["RecycleBinService<br/>native trash + staging + media consent"]
        OPS["OpsEngine / Session via MountTable"]
    end
    subgraph Faces["Faces (no backend types)"]
        GUI["GUI state machine<br/>(mirrored views)"]
        TUI["TUI engine"]
    end
    DP --> ROOTS
    AP --> ROOTS
    ROOTS --> LIB
    MP --> LIB
    MW --> LIB
    ROOTS --> BIN
    BIN --> OPS
    ROOTS --> GUI
    LIB --> GUI
    BIN --> GUI
    ROOTS --> TUI
    LIB --> TUI
    BIN --> TUI
```

```mermaid
sequenceDiagram
    participant U as User
    participant F as Face wiring
    participant C as core: StorageRoots/Router
    participant J as Java bridge (SafBridge)
    participant S as SafBackend
    U->>F: open Android/data volume root
    F->>C: open_target(root_id)
    C-->>F: NeedsGrant{volume}
    F->>J: ACTION_OPEN_DOCUMENT_TREE (initial URI: Android/data)
    J-->>F: persisted tree URI + live grant bits
    F->>C: ingest grant (per-root RootGrant), bump generation
    C-->>F: SafTree(uri) + listings of package dirs
    F->>S: read_dir via MountTable (per-op recheck applies)
    S-->>F: entries (or PermissionDenied -> Revoked state)
```

## 10. Phased implementation slices

Order respects dependencies; each slice is independently reviewable
and leaves the tree green. CI job names are indicative — WS5 owns
the real workflow matrix; the "verifies" column states what must be
exercised where.

| Slice | Content | Depends on | CI verification | Device-only evidence |
|---|---|---|---|---|
| S0 | `sovera-vfs` trash types + default trait methods + testkit conformance pins; no behaviour change | — | core/vfs/testkit legs on all desktop OSes; Android compile leg (Android cfg paths) | none |
| S1 | `roots` module + `DesktopRootProvider` + store tables (pins, network) + bookmark merge; GUI sidebar → `OpenRoot(RootId)` (with WS3); desktop real `MountTable` threading | S0 not required; WS3 for UI surfaces | core unit tests (merge/order/pin), GUI headless state tests; ubuntu/windows/macos legs for `dirs` variance | none (dirs behaviour is CI-coverable) |
| S2 | Desktop recycle: LocalBackend Linux/Windows via `os_limited`, macOS degradation, `resolve_remove_mode` + config wiring, `Op::RestoreTrash` journal inverse | S0, (S1 for the `trash` virtual root) | ubuntu + windows legs exercising real trash in temp HOME; macOS leg asserts `Unsupported` listing but working `Trash` remove | none expected; Finder-visible trash on macOS spot-check optional |
| S3 | `library` walk service (desktop) + budgets/caps/dedup + GUI/TUI pages | S1 | core budget tests (100k scan cap), search-crate regression legs, GUI headless page/cursor tests | none |
| S4 | Android roots: bridge volume snapshot, per-root caps map, `RootRouter`, both-backends `MountTable` in mobile listing, `SafBackend` per-root caps evaluation | S1; WS4 mechanics | Android build legs compile (JNI shapes); host unit tests for merge/router/seams logic | **Device/emulator**: volume enumeration on dual-slot devices, picker seeding per volume, `Android/data` + `Android/obb` tree-grant acceptance per API level/OEM, revoke-in-settings reconciliation |
| S5 | Android MediaStore library provider (images/audio/video, generation cache, documentUri dedup) + SAF/local walk for Documents/Recent | S3, S4 | Android compile; host tests for cursor flattening/dedup with recorded fixtures | **Device**: per-kind `READ_MEDIA_*` grant/deny matrix, scoped-storage Documents behaviour, volume switching, generation change on media add/delete |
| S6 | Android recycle: MediaStore consent trash/restore gateway + SAF/local staging service + sidecar store | S0, S2 (policy), S4 | Android compile; host tests for staging state machine with `ScriptedVfs`/fake SAF | **Device**: consent dialog round-trip, restore collision, process-death-during-picker recovery, staged-copy quota behaviour, pre-API-30 fallbacks |
| S7 | Network catalogue completion (saved entries, states, mounted-backend listing; no protocol, no discovery) | S1 | core store tests; GUI headless tests for state rendering inputs | none |

Residual device-only list (consolidated): SAF picker acceptance of
`Android/data`/`Android/obb`/volume-root targets per API level and
OEM; persisted-grant budget behaviour at scale and after release;
MediaStore permission dialogs and partial-media-access behaviour;
`createTrashRequest` dialog + restore round-trip; secondary-volume
insert/remove cycles; app-specific dir availability on removable
volumes (`getExternalFilesDirs` nulls). Everything else above is
CI-verifiable with the existing headless/host test styles; per the
owner rule, verification happens in CI, not on this machine.

## 11. Risks and open questions

| Risk | Impact / mitigation |
|---|---|
| SAF display-name addressing makes walk-based library over granted trees lossy (same-name siblings skipped) | Accepted, documented (§4.2); MediaStore path carries real URIs for media. A future `VfsPath` carrying document ids (noted as out of scope in `path.rs`/`saf.rs`) would fix this properly — flag for the owner, don't half-fix here. |
| Android picker refuses `Android/data` tree grants on some API levels/OEMs | WS4 device verification gates S4; contract already supports per-package fallback grants and an explained `NeedsGrant` state (§7.2). |
| Persisted-grant budget exhaustion if users grant many trees | One grant per volume/`Android/data`/`Android/obb` by design (D11); release-on-revoke already implemented; catalogue shows grant state per root so budget pressure is visible, not mysterious. |
| `READ_MEDIA_*` Play/policy restrictions for a file manager | Declare only the kinds queried; core-use-case justification is a release task for the owner (WS4/WS1). Photo picker rejected as the library mechanism: it returns user-selected items, not a browsable library. |
| Desktop volume enumeration approximations (Windows empty drives, macOS thin list) | Provider trait isolates them; `Missing`/`Unmounted` states keep UI honest. Upgrade path is per-platform FFI behind the same trait. |
| `trash` crate Linux mount-query thread-safety caveat | All `os_limited` calls serialised on `spawn_blocking` (§5.1); no concurrent calls from multiple threads. |
| SAF staging copies double storage usage and can fail mid-copy | Verify-before-delete ordering, sidecar only written after staged copy verifies; Empty Trash reclaims. Quota errors surface as `Io` diagnostics, never silent loss. |
| Library walk cost on huge home trees / slow SAF providers | Hard scan caps + depth defaults + `truncated` honesty (§4.5); MediaStore avoids walks for media entirely. |
| Global `SafCaps` union over-claims write until S4 lands per-root caps | Catalogue/root gating is stricter than the backend floor in the interim (§7.3); backend never exceeds catalogue claims in UI. |
| Recent = mtime window may mismatch owner expectation ("new files" as date-added) | Single definition decision (D5) flagged for WS1/owner override; changing it later is a query-parameter change, not a redesign. |

Open questions for WS1/owner: exact Documents extension set;
Recent default window (7 days proposed); whether the desktop Home
landing should surface Library collections as roots or only via the
sidebar (WS3); macOS trash restore via a future crate capability
vs permanent "use Finder" copy.

## 12. Sources (platform facts verified 2026-12-11)

- Android MediaStore guide — collections (Images/Video/Audio/
  Downloads from API 29/Files), `READ_MEDIA_IMAGES|VIDEO|AUDIO`
  requirements, SAF required for other apps' downloads, direct
  file paths on API 30+, `getVersion`/`getGeneration` cache checks,
  Android 11+ batch `createTrashRequest`/`createDeleteRequest`
  consent APIs, `IS_TRASHED` note:
  <https://developer.android.com/training/data-storage/shared/media>
- Android MediaStore API reference — `createTrashRequest`,
  `QUERY_ARG_MATCH_TRASHED`, `getMediaUri`/`getDocumentUri`
  conversions, volume names:
  <https://developer.android.com/reference/android/provider/MediaStore>
- Android SAF guide — `ACTION_OPEN_DOCUMENT_TREE` use, API 30+
  restrictions (volume roots, `Download`, individual files in
  `Android/data`/`Android/obb`), persistable permissions:
  <https://developer.android.com/training/data-storage/shared/documents-files>
- Android app-specific storage — other apps' external app-specific
  dirs inaccessible under scoped storage (API 29+), multi-volume
  `getExternalFilesDirs`, `StorageStatsManager` free/total bytes:
  <https://developer.android.com/training/data-storage/app-specific>
- `StorageManager` / `StorageVolume` references —
  `getStorageVolumes`, `getPrimaryStorageVolume`, volume state,
  `getDirectory`, `getUuid`, `isPrimary`/`isRemovable`/`isEmulated`,
  `createOpenDocumentTreeIntent`:
  <https://developer.android.com/reference/android/os/storage/StorageManager>,
  <https://developer.android.com/reference/android/os/storage/StorageVolume>
- `dirs` crate (workspace pins `dirs = "6"`) — `home_dir`,
  `desktop_dir`, `document_dir`, `download_dir`, `picture_dir`,
  `audio_dir`, `video_dir`; XDG/Known Folders/macOS mechanisms:
  <https://docs.rs/dirs/latest/dirs/>
- `trash` crate 5.4 (workspace pins `trash = "5"`) — `os_limited`
  availability (Windows/Linux/freedesktop), `list`/`restore_all`/
  `purge_all`, `TrashItem { id, name, original_parent,
  time_deleted }` and the negative-`time_deleted` Linux caveat,
  `getmntent` thread-safety note:
  <https://docs.rs/trash/latest/trash/>,
  <https://docs.rs/trash/latest/trash/os_limited/>,
  <https://docs.rs/trash/latest/trash/struct.TrashItem.html>

Internal references are cited inline by file and symbol; line-level
claims about today's behaviour were taken from the working tree at
the time of writing.
