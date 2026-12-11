---
date: 2026-12-11
category: episodes
tags: [explorer, android, saf]
status: draft
---

# SOVERA Explorer — Android SAF and storage design (Workstream 4)

Deep-dive for the Android half of `00-explorer-plan.md`: Local destinations
(main storage, dual-app storage, Downloads, System, Apps, Recycle Bin), the
MediaStore Library, and the grant flows behind them. Every platform claim
below was verified against official `developer.android.com` documentation
fetched for this draft; the source key is in §10. Where a claim could not be
verified from official docs it is marked as a device-verification item, not
stated as fact. No code was changed for this workstream.

## 0. Corrections to the brief's assumptions (read first)

Three premises in the workstream brief do not survive verification against
official docs for an app targeting API 30 or higher (SOVERA targets 36). The
design below is built on the corrected facts; the owner should note the
wording change in acceptance criteria:

1. **There is no "all-files tree grant" on the primary volume root.**
   On Android 11 (API 30) and higher, `ACTION_OPEN_DOCUMENT_TREE` cannot be
   used to request the root directory of the internal storage volume, the
   root of a "reliable" SD volume, or the `Download` directory [S2][S3].
   Users grant subtrees (a top-level folder, or a folder below one), never
   the volume root. Any UI copy promising "grant access to device storage"
   must instead say "choose a folder".
2. **`Android/data` is not grantable as a whole, and individual files inside
   it cannot be picker-selected at all.** Direct-path access to other apps'
   app-specific external directories is blocked from API 30 [S2][S5], and
   `ACTION_OPEN_DOCUMENT` / tree selection of individual files from
   `Android/data/` and `Android/obb/` (and all subdirectories) is likewise
   unavailable from API 30 [S2][S3]. What remains *attemptable* — and what
   this design uses — is a tree grant rooted at one package's own subfolder
   (`Android/data/<pkg>`, `Android/obb/<pkg>`), launched with the picker
   opened at that subfolder via `DocumentsContract.EXTRA_INITIAL_URI`
   [S3][S7]. Whether a given OEM DocumentsUI greys out even that subfolder
   root is **not** settled by the official text provided; §8 makes it a
   device-verification gate, and §3.2 designs the honest denied state for
   when it is greyed. The design must therefore never promise that
   `Android/data` browsing will always succeed.
3. **`MANAGE_EXTERNAL_STORAGE` ("all files access") does not unlock other
   apps' `Android/data`.** The official guide states that apps granted this
   permission "still can't access the app-specific directories that belong
   to other apps, because these directories appear as subdirectories of
   `Android/data/`", and that via SAF an app can only access what it could
   access without the permission [S4]. Declaring it buys broad direct-path
   access elsewhere (including volume roots) at significant distribution
   cost (§6); it is **not** a shortcut to §3.2. Recommendation: do not
   declare it in the Explorer v1; keep it as an owner-gated Phase 2 option.

## 1. Current state (evidence from the tree)

- Manifest declares **zero** `<uses-permission>` elements today
  (`android/app/src/main/AndroidManifest.xml`); `targetSdk 36`, `minSdk 26`
  (`android/app/build.gradle.kts:189-195`).
- `SafBridge.java` implements the full SAF-1..8 contract: Activity Result
  pickers (`REQ_OPEN_DOCUMENT_TREE = 0x5A02`), persist-only-held-flags in
  `deliver()`, per-operation live re-checks in `grantedFlags()`
  (persisted lookup **plus** `checkUriPermission` probe, URI and tree
  ancestor), `reconcilePermissions()` reporting retained URIs with live
  READ/WRITE bits, and a headless `ResultFragment` that survives process
  death behind the picker. Tree grants only; no volume, MediaStore,
  package, or permission APIs exist in Java today.
- `SoveraBridge.defaultRootPath()` returns `getExternalFilesDir(null)` with
  `getFilesDir()` fallback — the only volume/app-dir knowledge in the app.
- `crates/sovera-vfs/src/saf.rs`: `SafBackend` allow-lists registered roots
  (`within_root` authority + document-id prefix, lines 1194-1208), maps
  cursor rows via `SafChild` (writable/deletable only — no rename/trash
  capability bits), degrades `RemoveMode::Trash` to permanent
  `deleteDocument` (lines 863-866, documented at 350-355), rejects
  cross-parent renames, and refuses ambiguous display names. `SafCaps` is
  `{write, persist, list_tree}`.
- `crates/sovera-vfs/src/local.rs:159-167`: on Android, `Trash` degrades to
  permanent removal (no Android backend in the `trash` crate) — so today
  **no Android recycle bin exists on either backend**, and with
  `trash_by_default` defaulting to true (`crates/sovera-core/src/config.rs`)
  a SAF "delete" the user believes is recoverable is permanent. Explorer
  must fix this at the Android layer (§5), not inherit it.
- `gui/android/src/bridge.rs`: `maybe_auto_pick()` + `AutoPickGuard`
  already implement a once-per-grant-cycle, interaction-gated first-run
  tree picker; `SafPermissions` reconciliation rebuilds the backend from
  retained roots and drops revoked ones (releasing grants off-thread).
  `mobile.rs` lists through a single-flight background `ListingCache`
  capped at 10,000 entries. `seams.rs` carries JNI-free mirrors
  (`SafRequest{mode,mime}`, `SAF_GRANT_READ/WRITE`, `restored_caps`).
- JNI entry points (Java→Rust) number seven today (`gui/native/src/android/
  mod.rs`: `jni_entry_points()`); Rust→Java SAF calls go through the
  `AndroidSafBridge` adapter in `jni.rs` calling static `SafBridge`
  methods by signature.

Two latent defects matter for Explorer and are designed fixes in §7:

- **`SafBridge.treeAncestor()` (lines 958-974) derives the ancestor from
  the first `/`-segment of the document id.** For a nested tree root such
  as document id `primary:Android/data/com.example.app`, the first segment
  is `primary:Android`, which is not the granted tree — so the persisted
  lookup and the ancestor live-probe both miss, and access then depends on
  the provider honouring `checkUriPermission` on descendant URIs. Rust's
  `within_root` already does correct prefix matching; Java must mirror it
  (match against `getPersistedUriPermissions()` by document-id prefix).
- **`SafChild`/list envelope carries no rename/trash/move capability.**
  `DocumentsContract.renameDocument` requires
  `Document.FLAG_SUPPORTS_RENAME`, `moveDocument` requires
  `FLAG_SUPPORTS_MOVE`, `trashDocument` requires `FLAG_SUPPORTS_TRASH`
  [S7]. The UI cannot honestly enable Rename/Trash on SAF rows until these
  bits cross the envelope (§7, slice J2/R1).

## 2. Volume and root enumeration on Android

Enumeration is a Java-side read (`StorageManager`), surfaced to Rust as
plain data through `gui/android` seams; Rust never sees a `StorageVolume`
object. `StorageManager.getStorageVolumes()` returns volumes "currently
available to the calling user", including the primary shared volume plus
attached SD/USB volumes, each with `getState()` mount state [S8];
`getPrimaryStorageVolume()` returns the primary shared/external volume
backed by `Environment.getExternalStorageDirectory()` [S8][S9]. Per-volume
facts available without any permission: description (`getDescription`),
mount directory (`getDirectory` — note the reference warns direct-path use
has emulation overhead and confers no extra access [S9]), primary/removable/
emulated flags, UUID (`getStorageUuid`, null for unadopted portable media
[S9]), owner user (`getOwner` [S9]), and the MediaStore volume name
(`getMediaStoreVolumeName` [S9]) for per-volume MediaStore queries (§4).

App-specific directories need no permission on any supported API:
internal `getFilesDir()`/`getCacheDir()` are sandbox-private, and external
`getExternalFilesDir(s)` requires no storage permission on API 19+
[S5][S12]. `getExternalFilesDirs(null)` returns one directory per volume
(first element is the primary external volume [S5]) — this is how SOVERA's
own folder on an SD card is found, and it works on adopted storage without
special handling. External app-specific dirs are **not** always available
(removable media [S5]); listings must tolerate absence.

| Destination row | Source (no permission unless stated) | Honest limits / denied state |
|---|---|---|
| Device storage (primary shared) | `getPrimaryStorageVolume()` + `getExternalFilesDirs()[0]` parent label | Root itself is not grantable (API 30+, §0.1) and not directly listable for other apps' files under scoped storage (API 29+ [S1]); row opens the *granted folders / own app folder* view, labelled as such |
| Own app storage, per volume | `getExternalFilesDirs(null)` array; `getFilesDir()` | Removed on uninstall [S1]; external entries may be absent when media is ejected (`Environment.getExternalStorageState()` != mounted [S5]) |
| SD card / adoptable / USB-OTG volumes | `getStorageVolumes()` filtered `!isPrimary`, state checked | Unmounted/ejected volumes render disabled with state text; portable volume UUID may be null [S9]; no direct-path browsing granted by enumeration alone — each needs a SAF subtree grant (§3) or is shown read-only-empty |
| Internal storage (private) | `getFilesDir()` only | Other apps' `/data/data/<pkg>` is inaccessible — from API 28 apps could no longer make it world-accessible, and API 30+ targets cannot read it even world-readable [S2]. The "System" row must never imply otherwise (§3.6) |
| Other-user/profile volumes | `getStorageVolumes()` is current-user only; `getStorageVolumesIncludingSharedProfiles()` requires `MANAGE_EXTERNAL_STORAGE` [S8] | Without that permission we can only show volumes whose `getOwner()` ≠ current user as disabled "owned by another profile" rows when they appear; profile-specific media of other users is out of reach |

Volume-change handling: register `StorageManager.registerStorageVolumeCallback`
[S8] (or simply re-enumerate on resume — v1, simpler and sufficient) and
re-run enumeration; a volume that disappears turns its rows disabled and its
SAF listings fail closed through the existing `PERMISSION_DENIED` /
`NOT_FOUND` mapping — never fall back to a direct path.

## 3. SAF grant strategy per destination

Master table. "Grant" means a persisted SAF tree/document grant taken
through the existing `deliver()` → `takePersistableUriPermission(held flags
only)` path; revocation reconciliation already exists in `bridge.rs`.

| Destination | No-grant access | Grant needed for more | First-run trigger |
|---|---|---|---|
| Own app storage (internal + external, all volumes) | Full read/write via `LocalBackend` direct paths, zero permissions [S5] | — | — |
| Main storage folders (DCIM, Pictures, Music, Documents, Movies…) | Own attributed media via MediaStore (§4); nothing else | Per-folder tree grant (`ACTION_OPEN_DOCUMENT_TREE` rooted at that folder) | Tap folder row → explainer → picker (§6 sequencing) |
| `Android/data/<pkg>`, `Android/obb/<pkg>` | Own package only (`getExternalFilesDir`) | Attempted per-package tree grant via `EXTRA_INITIAL_URI` (§3.2); may be greyed by DocumentsUI → denied state | Tap Apps row / app-data row, at moment of need |
| Downloads | Own downloads via `MediaStore.Downloads` (API 29+, no permission [S6]) | SAF subtree inside Download, or other apps' downloads only via SAF [S6] | Tap Downloads → if empty of others' files, offer "choose a Download subfolder" |
| System | Curated read-only catalogue attempts (§3.6) | None exists; no grant can unlock it | — |
| Apps | Installed list needs `QUERY_ALL_PACKAGES` (§3.4, §6) | Per-app data grant as `Android/data/<pkg>` above | Apps tab open (declaration is install-time, no prompt) |
| Library (Media) | Own media only, zero permissions [S6] | `READ_MEDIA_*` runtime grant per type (§4) | First Library open per type |
| Recycle Bin | Staging bin in own app dir (§5) | Per-type `READ_MEDIA_*` for others' trashed media | Recycle Bin open |

### 3.1 Main storage

What needs no grant: SOVERA's own app-specific dirs on every volume via
`getExternalFilesDirs()` [S5], and SOVERA-attributed media files in
MediaStore (app attribution on API 29+ scoped storage [S6]). Everything
else useful — browsing `DCIM/`, `Documents/`, a folder on an SD card —
needs a subtree tree grant, because the volume-root grant is unavailable
to API 30+ targets (§0.1) [S2][S3] and direct-path reads of other apps'
files fail under scoped storage for API 29+ targets [S1]. Direct file
paths for *media* files are permitted from API 30 without `File`-API
restrictions for media the app may access [S6], but Explorer should still
route main-storage browsing through SAF/MediaStore so the same rows work
for non-media files and for revocation hygiene.

Grant acquisition: `ACTION_OPEN_DOCUMENT_TREE` with
`DocumentsContract.EXTRA_INITIAL_URI` set to the target folder's tree URI
— the extra "sets the desired initial location" for
`ACTION_OPEN_DOCUMENT_TREE` and "should specify a document URI or a tree
URI" [S7], and the guide's pattern is exactly this extra on the tree
intent [S3]. For a volume-root start, `StorageVolume.
createOpenDocumentTreeIntent()` builds a tree intent initially showing
that volume's root [S9]; the user then navigates to the folder they mean
to grant. The returned location is authoritative — "callers must respect
the user's chosen location, even if it is different from the originally
requested location" [S9] — so Rust registers whatever root actually
arrives and labels the destination from it, never from the request.

First-run UX: keep today's guard shape (`AutoPickGuard`: reconciled +
user-interacted + once per grant cycle) but retarget it — the automatic
picker should no longer fire generically on first interaction. Instead:
app start shows Local with own storage usable immediately; tapping a
destination that needs a grant shows a one-line explainer sheet ("Android
requires you to choose each folder SOVERA may open") with the system picker
behind it. This matches the platform rule to ask in context, when the user
starts the task needing the access [S13].

### 3.2 `Android/data` and `Android/obb` — the heart of the spec

Facts (API levels): on Android 9 (API 28) and lower, an app with storage
permissions could access other apps' external app-specific dirs; scoped
storage (API 29 targets) removed that [S5]; from Android 11 (API 30),
apps targeting 30+ cannot access other apps' app-specific external dirs by
path at all [S2], cannot picker-select individual files from
`Android/data/`/`Android/obb/` [S2][S3], and even
`MANAGE_EXTERNAL_STORAGE` does not restore access [S4]. `requestLegacy-
ExternalStorage` is ignored when targeting Android 11+ [S2], so it is not
an escape hatch for targetSdk 36.

Design (per-package subtree attempt):

1. **Resolve before prompting.** On entering App data for `<pkg>` on volume
   V: scan retained persisted grants (already reconciled into Rust) for a
   tree root whose document id is a prefix of `<V>:Android/data/<pkg>` or
   of `<V>:Android/obb/<pkg>` (prefix test at a `/` boundary, mirroring
   `within_root`). Hit → open `SafBackend` there. If the retained root is
   the package folder itself, navigation starts at its children.
2. **Prompt rooted at the package folder.** Launch the tree picker with
   `EXTRA_INITIAL_URI` = `DocumentsContract.buildTreeDocumentUri(
   external-storage authority, "<volumeId>:Android/data/<pkg>")`. The
   volume id is the `StorageVolume` UUID string for SD/USB volumes and
   `primary` for the primary volume (ExternalStorageProvider document-id
   convention — provider-detail, device-verify per §8; fall back to
   opening at the volume root via `createOpenDocumentTreeIntent()` [S9]
   and letting the user navigate if the initial URI is ignored).
   `SafBridge.requestTree(Uri)` already accepts an initial URI in Java;
   only the Rust→Java `requestOpenTree()` no-arg call exists today (§7).
3. **Handle the greyed-out outcome as a first-class state.** If the user
   cancels, or DocumentsUI refuses/grants nothing (deliver() already
   reports cancel when no live permission exists), show: "Android didn't
   let SOVERA open this app's folder." Offer, in order: *Choose manually*
   (same picker without initial URI), *Open app info* (§3.4), *Back*.
   Never retry-loop (consume the auto-pick shot semantics already in
   `bridge.rs`). On API ≤ 29 devices — where a whole-`Android/data` tree
   grant may still be obtainable — the same code path simply succeeds
   wider; `within_root` already covers all packages under such a root.
4. **Per-package roots are the normal case.** Each grant registers one
   root; the Rust destination layer (gui/android, §7) presents a virtual
   "App data" list merging all retained per-package roots across volumes.
   Persisted grants are a finite per-app budget (`SafBridge.release`
   exists precisely to hand budget back [code, WS8 MEDIUM-4]) — grant
   only on demand, one package at a time, and release on "forget folder".
5. **Operations inside the subtree** use the existing SAF surface:
   `createDocument` (files and `MIME_TYPE_DIR` dirs), `deleteDocument`,
   `renameDocument` (display-name only, same parent — cross-parent is a
   copy+verify+delete at the service layer, consistent with `SafBackend`'s
   documented refusal [saf.rs rename docs]), and stream copy. Provider
   auto-renaming on collision is already guarded (`verify_created`).
   Row-level honesty: enable Rename only when `FLAG_SUPPORTS_RENAME`,
   Delete only with `FLAG_SUPPORTS_DELETE`, write only with
   `FLAG_SUPPORTS_WRITE` (§1 defect 2) — `DocumentFile.canWrite()` must
   never be used as the write signal [S3].
6. **Performance.** The guide warns that iterating many files through a
   tree grant reduces performance [S3]. Provider listings are Binder IPC
   per directory, and `SafBackend::resolve_step` re-lists every level of
   a path trail, so `Android/data/<pkg>` listings cost O(depth × siblings)
   IPCs. Mitigations already present and retained: single-flight listings
   off the UI thread (`mobile.rs ListingCache`), 10,000-entry cap with a
   logged truncation. Explorer adds: a per-root listing cache keyed by
   root URI, invalidated on any mutation through `SafBackend` and on
   resume reconciliation; no synchronous listing from the a11y tree
   (existing `cached_entries_for` discipline).
7. **`Android/obb/<pkg>`** follows the identical flow. Browsing an `.obb`
   file is not mounting it: `StorageManager.mountObb` only works for OBBs
   whose package matches the caller's own UID [S8], so Explorer offers
   file operations only — never "mount" actions on other apps' OBBs.

### 3.3 Dual-app storage — interpretation

Adopted interpretation (from `00-explorer-plan.md` defaults): (a) per-app
data browsing for other packages via §3.2 on the primary volume; (b) the
same on secondary volumes (the `<volumeId>:` prefix differs; enumeration
in §2 supplies the volumes and `getExternalFilesDirs()` shows where our
own per-volume folder sits); (c) cloned/dual apps and secondary users.

Honest limits for (c): secondary Android users have separate storage
views; `getStorageVolumes()` returns only the calling user's volumes
[S8], and the shared-profile variant needs `MANAGE_EXTERNAL_STORAGE`
[S8] (not declared, §0.3). Samsung Dual Messenger-style clones run under
the same user with OEM-specific package handling — no public API
distinguishes "the clone" from the original package, and no private OEM
APIs will be used. Design: if a volume's `getOwner()` is not the current
user [S9], render it disabled ("Owned by another profile — switch profile
in Android Settings"); dual-app rows that *are* visible packages flow
through §3.2 like any other package. This is the complete honest answer
available without privileged APIs.

### 3.4 Apps entry

Listing: `PackageManager` results are filtered for apps targeting API 30+
— `getInstalledApplications()` returns a filtered list by default [S11]
[S14]. Two sanctioned ways to widen visibility: `<queries>` declarations
for specific packages/intents/authorities, or the `QUERY_ALL_PACKAGES`
permission for the rare cases that need every app [S11]. A file manager's
Apps tab is precisely the "query all apps" use case (the declaring guide
names browsers, device-management and security apps as examples [S11]);
`<queries>` cannot enumerate unknown future packages. **Recommendation:
declare `QUERY_ALL_PACKAGES`** (§6) — it is install-time (no runtime
dialog), and with store-free distribution per ADR-0010 there is no Play
approval gate in the path (§6.2). The alternative — an Apps tab silently
showing only auto-visible packages — would be dishonest UI.

Row actions: (i) *Browse app folder* → §3.2 flow for
`Android/data/<pkg>` (and `Android/obb/<pkg>` where a grant exists or is
attempted); (ii) *App info* → system settings detail screen for the
package (standard `ACTION_APPLICATION_DETAILS_SETTINGS` intent; device-
verify the chooser behaviour per §8); (iii) if SOVERA later declares
`MANAGE_EXTERNAL_STORAGE`, `StorageManager.getManageSpaceActivityIntent`
becomes available to API 31+ apps holding both that permission and
`QUERY_ALL_PACKAGES` [S4][S8] — out of scope unless §0.3 is revisited.

### 3.5 Downloads

`MediaStore.Downloads` (API 29+) holds downloaded files; own downloads
need no permission, but "to access a file within the `MediaStore.Downloads`
collection that your app didn't create, you must use the Storage Access
Framework" [S6]. Direct `/sdcard/Download` paths work for own media files
(API 30+ direct-path media access [S6]) but not as a general listing of
other apps' downloads under scoped storage [S1]. Tree-granting the
`Download` root itself is blocked from API 30 [S2][S3].

Design: Downloads destination = `MediaStore.Downloads` query (own items,
no permission) merged with the contents of any SAF-granted subtree inside
Download (typically granted via a subfolder or an incidental parent the
picker allowed). If neither yields others' files, show the honest empty
state with a *Choose a Download subfolder* button (tree picker rooted at
Download via `EXTRA_INITIAL_URI`; if DocumentsUI greys the root, the user
picks a subfolder inside it). Legacy branch for API 26–28 devices:
`READ_EXTERNAL_STORAGE` (declared with `maxSdkVersion="32"`, §6) plus
direct listing, since `Downloads` collection does not exist below API 29
[S6].

### 3.6 System

A curated, read-only catalogue rendered by `LocalBackend` attempts, each
row probed on a worker thread with its real outcome shown:

- `/storage/emulated/0` (primary shared volume directory [S9]) — listable
  only as far as scoped storage permits (§3.1); presented as "Device
  storage", not as a grantable root.
- `/sdcard` — the conventional symlink to the primary volume; shown only
  as an alias row pointing at the same destination, never as separate
  storage.
- `/system`, `/vendor`, `/product` — names may list; contents are
  read-only for an unprivileged app and writes must be disabled in UI
  (`read_only` forced true regardless of probed mode bits).
- `/data` — the directory itself is not listable by an unprivileged app;
  the only readable part is our own sandbox (`getFilesDir()` under
  `/data/data/<pkg>/` [S5]). Show one row: *This app's private storage*
  (fully usable) and *Other apps' private storage — not accessible*
  (denied state, citing the API 28/30 restrictions [S2]).

No SAF grant exists for these paths (the external-storage documents
provider does not expose them), and no root/privileged APIs will be used.
Mutating actions are disabled for every System row.

## 4. Library via MediaStore

Collections (system-scanned [S6]): `MediaStore.Images`, `.Video`,
`.Audio`, `.Downloads` (API 29+), and the broad `MediaStore.Files` (under
scoped storage it shows only own media unless `READ_EXTERNAL_STORAGE`
held [S6]). Query design per tab — images/video/audio use their typed
collections; *Documents* is served from `MediaStore.Files` filtered by
non-media MIME types plus SAF-granted trees (§3.1), honestly labelled
"documents in granted folders" when the media permission is absent;
*Recent* merges collections ordered by `DATE_ADDED` descending with a
bounded window (e.g. `DATE_ADDED >= now − 30 days`, limit 500), dates
normalised to Unix seconds at the Java boundary exactly as `SafBridge`
already converts `COLUMN_LAST_MODIFIED` milliseconds→seconds.

Projection (API 29+ columns [S10]): `_ID`, `DISPLAY_NAME`, `MIME_TYPE`,
`SIZE`, `DATE_ADDED`, `DATE_MODIFIED`, `RELATIVE_PATH` (relative path
within the volume [S10]; replaces legacy `BUCKET_DISPLAY_NAME` grouping —
group by the first `RELATIVE_PATH` segment on API 29+, bucket column only
on the API 26–28 legacy branch), `VOLUME_NAME` [S10] mapped through
`MediaStore.getExternalVolumeNames()` [S6] for per-volume tabs, plus
type extras (`DURATION` for audio/video, `WIDTH`/`HEIGHT` for images).
Item URIs are built as `ContentUris.withAppendedId(collectionUri, id)`
per the guide's pattern [S6]. Queries run on worker threads with cached
column indices [S6]; cache validity uses `MediaStore.getVersion()` /
`getGeneration()` [S6] checked at process start and on Library entry.

Permission model: own media needs none [S6]. Other apps' media needs
`READ_MEDIA_IMAGES` / `READ_MEDIA_VIDEO` / `READ_MEDIA_AUDIO` — dangerous
permissions enforced from API 33 (Tiramisu) for apps targeting 33+;
`READ_EXTERNAL_STORAGE` has **no effect from API 33** and is the pre-33
requirement for targets ≤ API 32 [S12]. Google Play restricts
`READ_MEDIA_IMAGES`/`READ_MEDIA_VIDEO` to specific use cases and
recommends the photo picker [S6] — but ADR-0010 distribution is store-free
(GitHub Releases + IzzyOnDroid), so there is no Play declaration to file;
the cost lands as curation/trust scrutiny instead (§6.2). Note targetSdk
36 behaviour: users may grant *selected* photos only, via
`READ_MEDIA_VISUAL_USER_SELECTED` (auto-added to the manifest when
`READ_MEDIA_IMAGES`/`VIDEO` is requested [S12]) — the Library must detect
partial access and say "showing selected photos only", never a silent
short list. Audio has no partial-access analogue.

**Options considered:**

- **A — Zero-permission Library.** Declare nothing. Library shows own
  attributed media, SAF-granted folder contents, and items the user picks
  one-by-one through `ACTION_OPEN_DOCUMENT`/photo picker. Honest but the
  Images/Audio/Video tabs would be near-empty for a file manager — fails
  the owner spec ("Library (images, audio, videos…)").
- **B — Declare the three `READ_MEDIA_*` (+ legacy shim), request per type
  in context. (Recommended.)** Full catalogue enumeration as the spec
  requires; denials degrade per-type to Option A behaviour for that tab.

Writes/deletes inside Library are *not* backend operations: other apps'
media cannot be modified under scoped storage without user consent —
either per-item `RecoverableSecurityException` handling or the batch
consent intents (§5) [S6]. Library rows therefore open/read freely but
carry `read_only = true` in the VFS model (§7, slice R2); destructive
actions go through the consent service layer.

## 5. Recycle Bin on Android

Two disjoint bins, presented as one destination with per-item origin
labels. Core `trash_by_default = true` must become truthful on Android:
`GuiApp` delete with `RemoveMode::Trash` routes to this service, never to
`SafBackend::remove(Trash)`'s current permanent degradation.

**Bin 1 — MediaStore trash (media files only, API 30+).** Trashed items
carry `IS_TRASHED = 1` [S10]; query them with a `Bundle` carrying
`MediaStore.QUERY_ARG_MATCH_TRASHED = MATCH_ONLY` (trashed items are
filtered out by default [S10]). Trash/restore: `MediaStore.
createTrashRequest(resolver, uris, value)` returns a `PendingIntent` the
app launches with `startIntentSenderForResult`; on approval
`IS_TRASHED` is set to `value` (so `value = false` is the restore path),
and "the requested operation will have completely finished before this
activity result is delivered" [S10]. Permanent delete:
`createDeleteRequest` follows the same consent pattern, after which
`ContentResolver.delete` has run [S10]; batch requests are capped (2,000
URIs per request when targeting API 36 [S10]) — chunk larger selections.
These batch APIs are the Android 11+ mechanism [S6]. The consent dialog
appears per batch unless the app holds the special media-management
permission (`MANAGE_MEDIA`, requestable from API 31 via
`Settings.ACTION_REQUEST_MANAGE_MEDIA` [S6][S12]) — not recommended for
v1: another sensitive declaration to avoid consent friction we should
keep. Items auto-expire after a system-defined period [S6]; the UI must
say so ("system trash empties automatically").

**Bin 2 — SAF/local staging bin (everything else).** A `.sovera-trash`
directory inside our own external app-specific dir
(`getExternalFilesDir(null)/.sovera-trash` — writable with no permission
[S5]) plus a JSON sidecar per item `{originalBackend, originalUriOrPath,
displayName, size, trashedAtUnix}`. Trash operation by source:
local file on same volume → rename into staging (atomic, cheap);
SAF document → stream copy into staging via `SafBackend::copy_file`
(its size-verified, partial-cleanup semantics already exist), verify,
then delete the SAF original — copy failure leaves the original intact;
MediaStore item → Bin 1, never staging. Restore reverses the flow
(copy back + verify + remove staging payload and sidecar; name conflicts
use the existing Rename policy). Permanent delete from Bin 2 is an
in-app confirmation over our own files (no system consent needed).
Empty-bin reports recovered bytes from sidecars. v1 does no automatic
expiry for Bin 2; the bin lives inside app storage so it is removed on
uninstall — stated in UI copy.

Provider trash (`DocumentsContract.trashDocument` /
`restoreDocumentFromTrash`, requiring `FLAG_SUPPORTS_TRASH` [S7]) is a
possible later optimisation for SAF rows; v1 staging is uniform across
providers and testable. API-level guard for trashDocument to be confirmed
at implementation (minSdk 26).

## 6. Permissions, manifest changes, and sequencing

### 6.1 Exact declarations (recommended set)

```xml
<!-- Library: other apps' media, API 33+ granular permissions [S12] -->
<uses-permission android:name="android.permission.READ_MEDIA_IMAGES" />
<uses-permission android:name="android.permission.READ_MEDIA_VIDEO" />
<uses-permission android:name="android.permission.READ_MEDIA_AUDIO" />
<!-- Legacy shim: no effect from API 33 [S12]; needed for other apps'
     media on API 26-32 devices where READ_MEDIA_* are not enforced -->
<uses-permission android:name="android.permission.READ_EXTERNAL_STORAGE"
    android:maxSdkVersion="32" />
<!-- Apps tab: enumerate installed packages on API 30+ [S11] -->
<uses-permission android:name="android.permission.QUERY_ALL_PACKAGES" />
```

Explicitly **not** declared: `MANAGE_EXTERNAL_STORAGE` (§0.3 — buys no
`Android/data` access [S4]; would add a Settings-page grant flow via
`ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION` + `isExternalStorageManager()`
[S4] and the heaviest scrutiny), `MANAGE_MEDIA` (§5), `WRITE_EXTERNAL_STORAGE`
(no effect for API 30+ targets [S2]; legacy write on API ≤28 is covered by
SAF/MediaStore consent flows in this design), `ACCESS_MEDIA_LOCATION`
(no EXIF-location feature in Explorer scope [S6]).

Runtime requests: permission requests happen in context at the moment the
feature is first used [S13], one media type at a time (requesting images +
video together shows a single combined dialog [S6]). Use the AndroidX
`RequestMultiplePermissions` Activity Result contract through the existing
headless-fragment registry pattern in `SafBridge` — NativeActivity has no
overridable `onRequestPermissionsResult`. Check grants on every use [S13];
on denial degrade that tab only, show rationale via
`shouldShowRequestPermissionRationale` where the system offers it [S13],
and never re-prompt unasked (two denials ⇒ "don't ask again" behaviour
[S13]).

### 6.2 Distribution impact (ADR-0010 store-free)

No Play review, declaration form, or approval gate applies to GitHub
Release APKs or IzzyOnDroid-sourced builds — the Play-specific restrictions
noted in [S4]/[S6]/[S11] are therefore non-blocking. The real costs are:
(a) sideload trust — permission lists are visible to users before install
and to Play Protect heuristics (already anticipated in ADR-0010);
(b) IzzyOnDroid curation may flag `QUERY_ALL_PACKAGES`/`READ_MEDIA_*` in
the listing metadata — mitigated by documenting each declaration's reason
in the README/release notes and the app's own About screen; (c) if a
future Play listing is ever wanted, `READ_MEDIA_IMAGES`/`VIDEO`,
`MANAGE_EXTERNAL_STORAGE`, and `QUERY_ALL_PACKAGES` each need a policy
justification/approval [S4][S6][S11] — another reason `MANAGE_EXTERNAL_
STORAGE` stays undeclared now. F-Droid (not a current ADR-0010 channel)
typically requires source-build reproducibility and may surface these as
anti-features; out of scope.

### 6.3 First-run sequencing

| Moment | Prompt shown | Notes |
|---|---|---|
| Cold start | None | Own storage browsable immediately; persisted grants reconciled silently (existing path) |
| First interaction, no SAF grant yet | Nothing automatic | Replaces generic auto-pick: no picker until a destination needs one (keeps `AutoPickGuard` one-shot semantics for the first *needed* grant) |
| Tap a Local folder without grant | Explainer sheet → system tree picker rooted at that folder | `EXTRA_INITIAL_URI` [S7]; picker result registers whatever root was chosen [S9] |
| First Library tab open (per type) | Rationale (if offered) → runtime dialog for that one permission | Denial ⇒ own-media-only state + explicit Retry button |
| First Apps tab open | None (`QUERY_ALL_PACKAGES` is install-time [S11]) | Rows show; data browsing still per-package grant |
| Tap an app's data folder | Explainer → tree picker rooted at `Android/data/<pkg>` (§3.2) | Greyed/cancel ⇒ denied state with App-info fallback |
| Trash/delete a media item | System consent dialog via `PendingIntent` (§5) | Never simultaneous with a permission dialog; serialize via the Java consent launcher |

### 6.4 Denial and offline states (never silent)

Every destination renders one of: content; *not granted yet* (with the
grant button); *denied* (with what is missing and a Settings route the
user can choose, offered once, not nagged [S13]); *volume unavailable*
(ejected SD/USB [S8]); *grant revoked* (backend rebuilt, rows fall back to
own storage — existing `bridge.rs` behaviour); *Android refused this
folder* (§3.2 greyed picker). SAF/MediaStore URIs are never printed in UI
or logs (SAF-3, existing `listing_status` generic labelling). Network
destinations are WS2/UX scope; on Android they share this denied-state
vocabulary with an "offline" variant owned by that workstream.

## 7. Implementation slices (no builds in this workstream)

**Java (`android/app/src/main/java/com/exapps/sovera/`)**

- J1 `SafBridge`: prefix-match `treeAncestor` fix (§1) — match persisted
  tree roots by document-id prefix at `/` boundaries, mirroring Rust
  `within_root`; keep first-segment logic only as fallback.
- J2 `SafBridge.list`: extend flattened envelope with renameable/trashable
  (appended fields; Rust parser changes in lockstep, slice R1). Add
  `grantLabel(uri)` (single-row `DISPLAY_NAME` query) for destination
  naming; add `move(uri, sourceParent, targetParent)` behind
  `FLAG_SUPPORTS_MOVE` [S7] — optional, only if WS2 wants cross-parent
  SAF moves (currently copy+delete at service layer).
- J3 `SoveraBridge`: `volumes()` returning flattened string rows
  {description, directory, uuid, primary, removable, emulated, state,
  mediaStoreVolumeName, ownerIsCurrentUser} via `StorageManager` [S8][S9]
  (SDK-guarded for minSdk 26); `externalFilesDirs()` (existing
  `defaultRootPath` generalised); `installedApps()` flattened
  {package, label, versionName, systemFlag} via `PackageManager` [S14];
  `openAppInfo(pkg)`; `checkMediaPermissions()` /
  `requestMediaPermissions(types)` using a registered
  `RequestMultiplePermissions` contract; all Rust→Java statics following
  the `default_root_path` pattern (no new native exports for these).
- J4 new `MediaBridge.java`: `queryImages/Video/Audio/Downloads/Trashed`
  with the §4 projection returning flattened rows {id, uri, name, mime,
  size, dateAdded, dateModified, relativePath, volumeName, duration?};
  `open(uri, mode)` reusing `SafBridge`'s detach-fd pattern; consent
  builders `trashRequest(uris[], value)` / `deleteRequest(uris[])`
  returning `PendingIntent`s [S10], launched through a
  `StartIntentSenderForResult` contract registered beside the SAF
  launchers; results delivered via one new native callback (below).
- J5 picker-at-URI: Rust already can call `SafBridge.requestTree(Uri)` in
  Java; expose it (slice N1). Verify the AndroidX `OpenDocumentTree`
  contract forwards the URI as `EXTRA_INITIAL_URI` (implementation check
  against androidx.activity 1.9.3 pinned in `build.gradle.kts`).

**Rust — `crates/sovera-vfs/`**

- R1 `saf.rs`: `SafChild` gains `renameable`/`trashable`; `remove(Trash)`
  stops silently degrading to permanent delete — returns
  `VfsError::Unsupported` unless the provider row is trashable, in which
  case a new `SafJni::trash` (default `Unsupported`, mirroring `release`)
  applies. **This changes documented behaviour and conformance tests**
  (`remove_degrades_trash_to_delete…`); update together, with the Android
  staging service (§5) as the trash-by-default path above the backend.
- R2 new `media.rs`: `MediaJni` trait (host-testable fake, mirroring
  `SafJni`) + `MediaBackend` implementing `VfsBackend` read subset:
  synthetic collections as roots, bucket = `RELATIVE_PATH` first segment
  as virtual dirs, `open_read` via detached fd (`owned_fd_from_jint`
  reuse), `read_only = true` rows, mutations `Unsupported` (consent flows
  live in the service layer, §5). Scheme decision: new
  `sovera://media/<collection>/<id>` paths require a `path.rs` change —
  WS2 owns roots/paths; this design recommends the new scheme over
  shoehorning MediaStore URIs into the SAF allow-list.
- Host tests for R1/R2 envelopes and capability mapping (no device needed,
  following `MemoryJni` precedent); Java envelope changes are compile-
  checked only in CI (`android-build`).

**Rust — `gui/native/src/android/`**

- N1 `jni.rs`: `request_open_tree_at(initial_uri: Option<&str>)` calling
  `SafBridge.requestTree(String)`; `MediaJni` adapter methods calling
  `MediaBridge` statics; `volumes()`/`installedApps()` wrappers.
- N2 `contract.rs`: `JniFacade::on_consent_result(kind, granted)` and
  `on_permissions_result(grants)`; consent kinds {Trash, Restore,
  DeleteMedia, WriteMedia} with new request codes `0x5A04..0x5A06`
  beside `SAF_REQ_*`; `jni_entry_points()` grows 7 → 9 (two new
  Java→Rust exports: `nativeOnConsentResult`, `nativeOnPermissionsResult`
  in `SafBridge.java`, delivered through the same process-death-safe
  `ResultFragment` dispatch). No new exports are needed for volumes,
  apps, or MediaStore queries — those are Rust→Java calls like
  `defaultRootPath` today.

**Rust — `gui/android/`**

- G1 `seams.rs`: JNI-free `VolumeInfo`, `InstalledApp`, `MediaQuery`
  shapes; `SafRequest` gains `initial_uri: Option<String>`; new
  `UiCommand`s `MediaConsent{outcome}`, `PermissionsResult`.
- G2 `bridge.rs`: destination routing (Local rows, per-package grant
  resolution §3.2 step 1, Apps rows, Library permission gating §4,
  staging-bin service §5 Bin 2 with sidecar IO in app storage), Trash
  interception before any backend `remove(Trash)`.
- G3 `mobile.rs`: `listing_for` dispatches `media` scheme to an installed
  `MediaBackend` (parallel to `SAF_BACKEND`); per-root listing cache key
  generalised from root string to scheme+root; destination button strings
  are WS3's contract — this design proposes names only (`dest-local`,
  `dest-appdata:<pkg>`, `dest-library:images`, `dest-downloads`,
  `dest-system`, `dest-apps`, `dest-recycle`) for the UX workstream to
  adopt or replace.

## 8. Device-test evidence plan

Existing CI: `android-ui` runs an API 35 x86_64 `google_apis` emulator
(`.github/workflows/ci.yml:1026-1032`) for tree/label/TTI smoke.

**Emulator (API 35) can prove:** volume enumeration (primary only);
own app dirs on the emulated volume; MediaStore queries against seeded
media (push files + media scan, verify Recent ordering and `RELATIVE_PATH`
grouping); `READ_MEDIA_*` runtime dialog + denial degradation + partial
(selected-photos) state via UIAutomator dumps; `QUERY_ALL_PACKAGES`
listing including adb-installed helper packages; the per-package picker
attempt flow end-to-end (initial URI lands on `Android/data/<pkg>`, and
the emulator DocumentsUI's greyed/enabled button state is captured as
screenshot evidence for §0.2); Bin 2 staging round-trip; process-death
picker restore regression.

**Emulator cannot prove:** SD/adoptable/USB volume behaviour, eject and
remount, OEM DocumentsUI variance (Samsung/Xiaomi picker skins frequently
differ), Samsung dual-app/secondary-user behaviour, low-end storage
performance, TalkBack speech. Those need physical devices: one Pixel-class
(API 33+ and one API 30–32 for the legacy permission branch), one Samsung
OneUI (API 34/35), one low-end API 26–28 device, one with SD + USB-OTG
media attached. Evidence per device: picker screenshots (root greyed,
package folder state), `dumpsys package` permission states, listing
latency for a large `Android/data/<pkg>`, and a grant→revoke→re-grant
cycle. No Explorer Android claim ships on emulator evidence alone.

## 9. Risks, blockers, and owner decisions

1. **Blocker (wording):** if DocumentsUI on mainstream OEMs greys out even
   per-package `Android/data/<pkg>` tree roots, "Apps → app data" degrades
   to App-info + staging copies of *granted* folders only. §8 must answer
   this before acceptance criteria promise data browsing. (Official docs
   block individual-file selection [S3]; the per-package tree case is the
   open empirical question.)
2. **Owner decision — `MANAGE_EXTERNAL_STORAGE`:** recommended *no* (§0.3,
   §6.1). If the owner wants direct-path volume-root browsing regardless,
   it becomes a Phase 2 opt-in settings flow [S4] with its own consent UX;
   it still will not unlock `Android/data` [S4].
3. **Owner decision — `QUERY_ALL_PACKAGES` + `READ_MEDIA_*` declarations**
   (§6): recommended *yes* (store-free removes the Play gate [S4][S6][S11]),
   accepting IzzyOnDroid/user-trust scrutiny, documented in release notes.
4. **Safety:** fixing R1 changes `SafBackend` trash semantics — until it
   lands, Android Explorer must intercept Trash in `gui/android` (G2) so
   no path reaches the permanent degradation under `trash_by_default`.
5. **Scale:** per-package grants multiply persisted-grant consumption;
   listings of large app-data trees are IPC-heavy [S3]. Caps, caching
   (§3.2.6), and release-on-forget are mitigations, not cures.
6. **Partial media access** (selected photos, API 34+ via
   `READ_MEDIA_VISUAL_USER_SELECTED` [S12]) complicates Library state
   modelling; treat "limited library" as a first-class UI state (§4).

## 10. Sources (official, fetched 2026-12-11)

- S1 Scoped storage & storage options — https://developer.android.com/training/data-storage (scoped storage API 29+; permission table)
- S2 Android 11 storage changes — https://developer.android.com/about/versions/11/privacy/storage (API 30: other-app data-dir and `Android/data` restrictions, tree-root/Download grant blocks, `MANAGE_EXTERNAL_STORAGE` introduction)
- S3 Documents & files (SAF guide) — https://developer.android.com/training/data-storage/shared/documents-files (API 30 `OPEN_DOCUMENT`/`OPEN_DOCUMENT_TREE` restrictions; `EXTRA_INITIAL_URI` pattern; large-tree performance caution; `FLAG_SUPPORTS_WRITE` vs `canWrite()`)
- S4 Manage all files — https://developer.android.com/training/data-storage/manage-all-files (`MANAGE_EXTERNAL_STORAGE` flow via `ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION`; still cannot access other apps' `Android/data`; SAF interaction rule; Play policy notice)
- S5 App-specific storage — https://developer.android.com/training/data-storage/app-specific (no-permission app dirs; `getExternalFilesDirs` first=primary; API 29+ scoped limits; volume availability)
- S6 MediaStore guide — https://developer.android.com/training/data-storage/shared/media (collections incl. `Downloads` API 29+; own vs other apps' permissions; SAF required for others' downloads; Android 11+ batch consent APIs incl. `createTrashRequest`; media-management permission API 31+; `getVersion`/`getGeneration`)
- S7 `DocumentsContract` reference — https://developer.android.com/reference/android/provider/DocumentsContract (`EXTRA_INITIAL_URI`; `renameDocument`/`FLAG_SUPPORTS_RENAME`, `moveDocument`/`FLAG_SUPPORTS_MOVE`, `trashDocument`/`restoreDocumentFromTrash`/`FLAG_SUPPORTS_TRASH`, `deleteDocument`, `createDocument`)
- S8 `StorageManager` reference — https://developer.android.com/reference/android/os/storage/StorageManager (`getStorageVolumes`, `getPrimaryStorageVolume`, `getStorageVolumesIncludingSharedProfiles` requires `MANAGE_EXTERNAL_STORAGE`, `getManageSpaceActivityIntent`, `mountObb` own-UID scoping, volume callbacks)
- S9 `StorageVolume` reference — https://developer.android.com/reference/android/os/storage/StorageVolume (`createOpenDocumentTreeIntent` + respect-chosen-location rule, `getDirectory` caveat, `getOwner`, `getStorageUuid`, `getMediaStoreVolumeName`)
- S10 `MediaStore` reference — https://developer.android.com/reference/android/provider/MediaStore (`createTrashRequest`/`createDeleteRequest`/`createWriteRequest` PendingIntent consent semantics, 2,000-URI cap at target API 36, `QUERY_ARG_MATCH_TRASHED`); `MediaColumns` — https://developer.android.com/reference/android/provider/MediaStore.MediaColumns (`IS_TRASHED`, `RELATIVE_PATH`, `VOLUME_NAME`, `DATE_ADDED`/`DATE_MODIFIED`)
- S11 Package visibility — https://developer.android.com/training/package-visibility and https://developer.android.com/training/package-visibility/declaring (API 30+ filtering; `<queries>`; `QUERY_ALL_PACKAGES` rare-case guidance and Play approval note)
- S12 `Manifest.permission` reference — https://developer.android.com/reference/android/Manifest.permission (`READ_MEDIA_IMAGES`/`VIDEO`/`AUDIO` enforced API 33 for Tiramisu+ targets; `READ_EXTERNAL_STORAGE` no effect from API 33; `READ_MEDIA_VISUAL_USER_SELECTED` auto-added partial access; `QUERY_ALL_PACKAGES`; `MANAGE_EXTERNAL_STORAGE`; `MANAGE_MEDIA`)
- S13 Request permissions — https://developer.android.com/training/permissions/requesting (ask in context; check every time; rationale; graceful degradation on denial)
- S14 `PackageManager` reference — https://developer.android.com/reference/android/content/pm/PackageManager (API 30+ filtered results note)
