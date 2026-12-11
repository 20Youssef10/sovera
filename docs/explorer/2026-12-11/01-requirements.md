---
date: 2026-12-11
category: episodes
tags: [explorer, requirements]
status: draft
---

# SOVERA Explorer — requirements contract (Workstream 1)

This document turns the owner specification in
`00-explorer-plan.md` into a testable requirements baseline for the
Explorer surfaces, the navigation contract, the permissions model,
responsive behaviour, and the non-functional constraints. Visual design
is Workstream 3 (`03-ux-responsive-design.md`); backend architecture is
Workstream 2 (`02-backend-architecture.md`); Android platform detail is
Workstream 4 (`04-android-saf-design.md`); CI architecture coverage is
Workstream 5 and is out of scope here except where acceptance evidence
depends on it.

Priorities use MoSCoW: **Must** (release-blocking), **Should** (expected
unless a recorded reason says otherwise), **Could** (accepted if cheap).
Every functional requirement carries an ID (`FR-<group>-<nn>`); every
acceptance criterion carries an ID (`AC-<group>-<nn>`) and an evidence
tag: `[CI]` means verifiable by automated headless/unit/snapshot tests
in CI, `[DEVICE]` means it needs a physical device or emulator run and
manual evidence. Section 8.9 summarises the split.

## 1. Verified current state

Claims below were verified by reading the code on 2026-12-11 (static
reading only; no builds were run). They are the baseline the Explorer
requirements build on, and the gap list in §1.5 drives the requirement
IDs that follow.

### 1.1 Desktop face today

- `AppWindow` is a single-window shell: `TitleBar` + `Sidebar` +
  `WorkArea` + `PreviewPane` + `StatusBar`
  (`gui/app/ui/app.slint:1053-1120`). There is no Home landing surface;
  the default browsing root is `/` (`gui/app/src/state.rs:104-105`).
- The `Sidebar` (`gui/app/ui/app.slint:212-279`) has a `QUICK ACCESS`
  heading (`:235`) with four entries — Desktop, Downloads, Documents,
  Recent (`:240-243`) — then a `BOOKMARKS` heading with two hard-coded
  entries, Projects and Archive (`:245-252`); a `MOUNTS` heading with a
  single entry, "Local disk · connected", which opens `/` (`:254-260`);
  `TAGS` entries `work`/`important` (`:262-269`); and a `DEVICES` entry
  "Camera · connected" (`:271-277`). None of Partitions, Pictures,
  Music, Videos, Home, Network, or a recycle-bin entry exists.
- Sidebar activation sends a bare identifier (`section("Desktop")`,
  `gui/app/ui/app.slint:240-243`) through `request-open` (`:1070`,
  `:1109`) into `resolve_open_target`, which **joins the bare name onto
  the current root** (`gui/app/src/lib.rs:234-260`, wired at
  `:526-543`). At the startup root `/` this opens `/Desktop`,
  `/Downloads`, etc. — not the user's XDG folders. There is no
  user-directory resolver anywhere in `crates/` (the only `dirs::` use
  in core is `dirs::config_dir()` for the config file,
  `crates/sovera-core/src/config.rs:149`).
- Bookmarks are stored but never shown: the `bookmarks` table and
  `Store::add_bookmark` / `list_bookmarks`
  (`crates/sovera-core/src/store.rs:46-51`, `:234-280`) exist, but the
  GUI crate contains no reference to `Bookmark` at all, and the sidebar
  `BOOKMARKS` section is the hard-coded Projects/Archive pair above.
- Navigation state (back/forward stacks, tabs, selection, marks,
  search) lives in `GuiApp` (`gui/app/src/state.rs:68-93`) with
  `Open`/`Up`/`Back`/`Forward` semantics at `:248-287` and
  `navigate_to` at `:398-416`. Breadcrumb is an editable path field
  (`gui/app/ui/app.slint:311-325`); invalid opens report
  `Cannot open '…': …` in the status line and leave the root unchanged
  (`gui/app/src/state.rs:250-258`).
- Listings run off the UI thread through a single-flight worker with
  generation-based stale-result dropping (`gui/app/src/lib.rs:841-864`,
  `:968-1088`); rows are materialised on the worker
  (`gui/app/src/preview.rs:199-216`) and capped at `MAX_ROWS = 10_000`
  with truncation logged to stderr only (`:23-27`, `:207-210`).
  Empty folders render "This folder is empty"
  (`gui/app/ui/app.slint:523-537`); listing errors surface as
  `Cannot list …` in the status line and are deliberately distinct from
  an empty folder (`gui/app/src/preview.rs:10-11`, `:197-198`).
- There is no recent-files history in `sovera-core` (no recent/history
  store; the only "recent" matches are undo-journal comments in
  `crates/sovera-core/src/ops.rs`). `Entry` carries `modified`
  (Unix seconds) and `extension`, so a most-recently-modified listing is
  computable from existing fields (`crates/sovera-vfs/src/entry.rs:41-57`).
- `GuiApp::new()` loads no user `Config`
  (`gui/app/src/state.rs:99-122`), so the Explorer must decide how
  `trash_by_default` / `confirm_permanent_delete` (defaults `true`/`true`,
  `crates/sovera-core/src/config.rs:65-79`) reach the GUI.

### 1.2 Android / mobile face today

- `MobileWindow` (`gui/app/ui/app.slint:1247-1607`) is a single-listing
  face: header with Back / Commands / breadcrumb (`:1302-1383`), a
  directory tab strip shown only when `tabs.length > 1` (`:1388-1414`),
  a swipeable `ListView` (`:1416-1444`), a preview bar (`:1496-1539`),
  a search field (`:1541-1585`), and a slim status bar (`:1587-1605`).
  There are no Local / Library / Network top-level tabs and no Library
  concept anywhere in the tree.
- Mobile dispatch recognises `back`, `forward`, `parent`, `open`,
  `search:<q>`, `toggle-mark:<i>`, palette/extensions stubs,
  `saf-pick-tree`, and `interacted` (`gui/android/src/mobile.rs:549-579`),
  all funnelling into the shared `GuiApp` state machine.
- The empty listing offers a "Choose a folder" button
  (`gui/app/ui/app.slint:1466-1491`) which fires `saf-pick-tree`
  (`gui/android/src/mobile.rs:571`) and is launched by the command pump
  via `bridge.request_tree_explicit()`
  (`gui/android/src/mobile.rs:328-334`, `gui/android/src/bridge.rs:271-284`).
- First-run behaviour: the app-owned default root is resolved through
  `SoveraBridge.defaultRootPath()` — `getExternalFilesDir(null)`, else
  `getFilesDir()` (`android/app/src/main/java/com/exapps/sovera/SoveraBridge.java:93-104`)
  — and seeded instead of `/` (`gui/android/src/bridge.rs:380-410`),
  with `/` only as a logged last resort (`:317-332`). The SAF picker
  auto-launches at most once per grant cycle, only after the user has
  interacted and permissions have been reconciled
  (`gui/android/src/bridge.rs:216-254`); cancelling leaves the hint
  `NO_FOLDER_HINT` ("No folder picked: browsing the app folder only",
  `:59-61`) and the app folder browsable (`:626-637`).
- Listing errors on SAF roots are reported with the generic label
  `SAF root` — opaque `content://` URIs are never printed into status
  text (`gui/android/src/mobile.rs:680-689`; same rule on desktop,
  `gui/app/src/lib.rs:1090-1097`). `listing_for` returns typed failures
  rather than a silent empty model, and caps listings at
  `MAX_MOBILE_ENTRIES = 10_000` with a stderr log
  (`gui/android/src/mobile.rs:87-91`, `:636-667`).
- The manifest declares **zero** `<uses-permission>` elements and sets
  `usesCleartextTraffic="false"` (`android/app/src/main/AndroidManifest.xml:1-41`);
  the network security config records that the shell declares no
  `INTERNET` permission (`android/app/src/main/res/xml/network_security_config.xml:2-4`).
  `minSdk = 26`, `targetSdk = 36`
  (`android/app/build.gradle.kts:192-198`). There are no MediaStore
  references in `android/app/src/main/java/com/exapps/sovera/` (the
  only `query(` calls are `DocumentsContract` child queries in
  `SafBridge.java`, e.g. `:705`).

### 1.3 VFS and core backends today

- Parseable URI schemes are exactly `local`, `saf`, `archive`
  (`crates/sovera-vfs/src/path.rs:10-12`); any other scheme is rejected
  with `VfsError::Unsupported` (`:133-137`, `:157-161`). There is no
  SMB, NFS, FTP, SFTP, WebDAV, or other network backend in `crates/`;
  the only non-local production backends are `SafBackend`
  (`crates/sovera-vfs/src/saf.rs`) and the archive backend
  (`crates/sovera-archive/src/backend.rs:237-238`, scheme `"archive"`).
  The in-memory backend exists only in `sovera-testkit`
  (`crates/sovera-testkit/src/memory.rs:271-272`, `725`).
- `MountTable::with_local_backend()` registers only the local backend
  (`crates/sovera-core/src/mount.rs:66-79`); `Session::open` always
  builds a `LocalBackend` (`crates/sovera-core/src/lib.rs:113-115`).
  The scheme registry / mount-table seam exists for future remote
  backends (`crates/sovera-vfs/src/lib.rs:199-253`,
  `crates/sovera-core/src/mount.rs:35-47`) but nothing network-shaped
  is mounted through it. ADR-0006 already records that remote/cloud
  implementation starts after the 1.0 code freeze
  (`docs/adr/ADR-0006-universal-vfs-architecture.md:34`).
- SAF: roots enter the allow-list only from the Activity Result picker
  path via `register_root` (`crates/sovera-vfs/src/saf.rs:377-396`);
  every operation re-checks the root subtree (`:437-464`);
  `persist_grant` accepts exact registered roots only (`:507-530`);
  capabilities are `write`/`persist`/`list_tree` (`:197-232`).
  Persisted grants are a finite system resource with an explicit
  release path (`:253-264`, `:411-435`). Nothing in the SAF backend
  special-cases `Android/data`, `Android/obb`, per-app directories, or
  secondary volumes.
- Trash: desktop `LocalBackend` deletes via the `trash` crate on
  `spawn_blocking` (`crates/sovera-vfs/src/local.rs:143-157`); on
  Android it degrades `Trash` to permanent removal (`:159-167`).
  `SafBackend::remove` degrades **both** modes to a permanent
  `DocumentsContract.deleteDocument` (`crates/sovera-vfs/src/saf.rs:853-867`,
  documented degradation at `:350-355`). The `VfsBackend` trait has no
  list/restore/empty operations for a bin (`crates/sovera-vfs/src/lib.rs:86-96`,
  `:123-197`), so no surface can currently *display* a recycle bin.
- `Entry` has `name`, `kind`, `size`, `modified`, `read_only`,
  `hidden`, `extension` — no MIME type (`crates/sovera-vfs/src/entry.rs:41-57`).
  Media classification today is extension-based and desktop-only
  (`gui/app/src/preview.rs:232-252`); the mobile row label is only
  Folder/Link/Other/File (`gui/android/src/mobile.rs:745-752`).
- Typed errors are `NotFound`, `PermissionDenied`, `Io`,
  `Unsupported`, `InvalidPath` (`crates/sovera-vfs/src/error.rs:10-26`);
  an expired SAF grant (`SecurityException`) must map to
  `PermissionDenied` (`crates/sovera-vfs/src/saf.rs:58-61`).
- Capability grants for extensions/core already exist
  (`fs.read`, `fs.write`, `fs.trash`, `mount.manage`, `net.fetch`
  (extensions only), …) in `crates/sovera-core/src/grants.rs:68-90`,
  with `fs.trash` at `:75-77`. Face browsing via `Session` does not
  consult `GrantStore`; the Explorer requirements below keep those two
  models distinct (see FR-PERM-12).

### 1.4 Responsive, accessibility and i18n today

- Two faces exist (`AppWindow` desktop, `MobileWindow` mobile) selected
  by host binary, not by window width; there is no width-driven
  breakpoint logic in `app.slint`. The desktop window is fixed at
  1280×800 with the note that minimum-size policy is deferred to the
  native host (`gui/app/ui/app.slint:991-1000`). The Android activity
  declares `configChanges="orientation|screenSize|screenLayout|smallestScreenSize|…"`
  (`android/app/src/main/AndroidManifest.xml:25`), so the process (and
  its `GuiApp` state) survives rotation/resize.
- Accessibility pattern to reuse: `NavButton` carries
  `accessible-role: button` + `accessible-label: caption`
  (`gui/app/ui/app.slint:89-90`); the sidebar is `complementary`
  (`:220-221`); mobile rows are labelled `File {name}` (`:1186-1187`);
  status text reaches both the GUI snapshot and the a11y tree via
  `GuiApp::set_status` (`gui/app/src/state.rs:224-235`); TalkBack
  intents are range-validated before mapping to shared actions
  (`gui/android/src/seams.rs:127-159`, `gui/app/src/lib.rs:206-224`).
- i18n: the GUI inventory is frozen at **74 msgids** across six
  catalogues (en, de, fr, es, zh-CN, pseudo); adding a string requires
  a break-glass entry (`docs/i18n-strings.md:12-15`, `:60-61`).
  Frozen Rust-face literal ceilings are term 1211 / tui 283 / gui 341
  (`docs/i18n-strings.md:209-213`). Shipped locales are
  `en, de, fr, es, zh-CN` (`gui/app/src/i18n.rs:26`).
- Performance budgets already gated in CI: product targets P-G1 cold
  TTI 300 ms, P-G3 warm relaunch 100 ms, P-G4 100k-row apply 2000 ms,
  with shared-runner CI ceilings at 5×/5×/3×
  (`gui/app/tests/budgets.rs:13-14`, `:36-41`).

### 1.5 Gaps the Explorer must close

| Gap | Evidence | Closed by |
|---|---|---|
| GAP-01 Sidebar sections are bare names joined onto the current root, so they open wrong directories (e.g. `/Desktop`) | `app.slint:240-243`; `lib.rs:242-260` | FR-GEN-02, FR-DSK-03…14 |
| GAP-02 No Home landing; startup drops the user into a `/` listing | `state.rs:104-105`; `app.slint:1053-1120` | FR-DSK-01 |
| GAP-03 No volume/partition enumeration; `MOUNTS` is one hard-coded `/` entry | `app.slint:254-260`; no mount enumeration in core | FR-DSK-02, FR-MOB-08 |
| GAP-04 Bookmarks stored but never displayed; `BOOKMARKS` section is decorative | `store.rs:234-280`; no GUI references | FR-DSK-04, FR-DSK-14 |
| GAP-05 Dummy entries (Projects, Archive, tags, Camera) open root-joined literals | `app.slint:251-277` | FR-GEN-01, FR-DSK-04 |
| GAP-06 No user-directory resolution (XDG / Android volumes) in core | `config.rs:149` only | FR-GEN-02 |
| GAP-07 No recent-files service on either platform | §1.1 | FR-DSK-12, FR-LIB-06 |
| GAP-08 No Library concept; no MediaStore use; no MIME field on `Entry` | §1.2, §1.3 | FR-LIB-01…06 |
| GAP-09 No Network surface and no network backend; only local/saf/archive schemes parse | `path.rs:10-12` | FR-NET-01…05, D-05 |
| GAP-10 No Android recycle bin; SAF `Trash` silently degrades to permanent delete | `saf.rs:853-867`; `local.rs:159-167` | FR-MOB-07, FR-DSK-13, D-06 |
| GAP-11 No per-root grant UX beyond one global picker; no Android/data, obb, per-app, secondary-volume handling | §1.2, §1.3 | FR-PERM-01…12, FR-MOB-02…08 |
| GAP-12 No width-based responsive behaviour; face chosen by host binary | §1.4 | FR-RESP-01…07 |
| GAP-13 Listing truncation (10,000 rows) is log-only, invisible to the user | `preview.rs:207-210`; `mobile.rs:662-665` | FR-NFR-02 |
| GAP-14 GUI does not load `Config`, so trash/confirm preferences cannot be honoured by Explorer actions | `state.rs:99-122`; `config.rs:65-79` | FR-PERM-12, FR-DSK-13 |

## 2. Scope and definitions

The owner specification (00-plan §1–6) is decomposed into four
surfaces. "Every button opens its intended directory" is the governing
rule and is formalised as FR-GEN-01 plus the navigation contract in §3.

| Surface | Platforms | Landing content |
|---|---|---|
| Home | Desktop | Sections: Partitions/volumes, Desktop ("Desks"), Quick Access, Network, user folders, Recent, Recycle Bin (FR-DSK) |
| Local tab | Android | Main storage, dual-app storage, Downloads, System, Apps, Recycle Bin, secondary volumes (FR-MOB) |
| Library tab | Android | Images, Audio, Videos, Documents, Recent/"new files" (FR-LIB) |
| Network (section/tab) | Both | Saved network locations, mounted/registered remote backends, discovered neighbours if ever approved (FR-NET) |

Definitions used normatively below:

- **Entry point**: a tappable/clickable/activatable item on a landing
  surface (Home section item, Local-tab item, Library category,
  Network location). Entry points are not files and not directory
  rows; activating one navigates (FR-NAV-01).
- **Resolved root**: the concrete `VfsPath` an entry point opens,
  produced by the central resolver (FR-GEN-02), never by joining a
  display string onto the current directory.
- **Surface stack**: the back/forward history scoped to one top-level
  surface (Home, Local, Library, Network, or a desktop directory tab).
- **Denied state**: a labelled non-listing state shown when a resolved
  root exists but the platform refuses access; it is distinct from the
  empty state and from not-found (FR-NAV-05…07).

## 3. Navigation contract (all surfaces)

These rules apply to every entry point on every surface. They are
behavioural requirements; layout is WS3's concern.

| ID | Requirement | Priority |
|---|---|---|
| FR-NAV-01 | Activating an entry point (tap, click, Enter, screen-reader activate) navigates **directly** to the listing of its resolved root in a single navigation action — no intermediate blank, no picker, and no second tap — unless access is denied, in which case FR-NAV-06's grant flow is part of the same activation and cancelling it returns to the landing surface with the current directory unchanged. | Must |
| FR-NAV-02 | Each successful navigation pushes the previous directory onto the active surface's back stack and clears its forward stack (existing `navigate_to` semantics, `state.rs:398-406`). Back returns to the previous directory in the same surface; Forward mirrors it. At a surface root, Back returns to that surface's landing (Home / Local / Library / Network); at the landing, Back is a no-op that announces the existing "Nothing to go back to" / "Already at the top level" status (`state.rs:266-278`) and never exits the app or jumps to a different surface. | Must |
| FR-NAV-03 | The breadcrumb/path display always shows the **resolved** current location: on desktop an editable absolute path (existing control, `app.slint:311-325`) where each ancestor is activatable and invalid input reports `Cannot open …` without changing the root (`state.rs:250-258`); on Android the display name of the current SAF root or directory (never a raw `content://` URI, per §1.2's `SAF root` labelling rule) with truncated middle elision. SAF descendants keep the `!`-trail encoding internally (`crates/sovera-vfs/src/path.rs:24-31`). | Must |
| FR-NAV-04 | Switching top-level surfaces (desktop Home ↔ a directory view; Android Local ↔ Library ↔ Network) preserves each surface's current directory, back stack, selection, marks, and search query. Desktop directory tabs (existing strip, `app.slint:1388-1414`) are distinct from top-level surfaces and keep their current behaviour; the Android Local/Library/Network switch is a destination switch, not a directory-tab change (`mobile.rs:483-514` swipe/tab handling must be re-pointed accordingly by WS2/WS3, without forking `GuiApp` logic — §1.2). | Must |
| FR-NAV-05 | An empty directory/collection renders a labelled empty state reusing the existing msgid `This folder is empty` (`app.slint:531`, `:1453`) — never a blank void — and, where a grant is the remedy (Android), the existing labelled `Choose a folder` action (`app.slint:1476-1491`). Empty, denied, not-found, and offline are four distinct, textually different states (FR-NFR-07). | Must |
| FR-NAV-06 | A permission-denied activation does not navigate and does not show an empty listing. It shows the denied state (FR-PERM-08) naming the missing grant, offering the grant action (SAF picker seeded at the relevant root, or system settings where the platform requires it) and, where a fallback exists (the app-owned folder), a continue-without-grant path. Cancelling the picker leaves the user on the landing surface with a status hint (existing `NO_FOLDER_HINT` precedent, `bridge.rs:59-61`). | Must |
| FR-NAV-07 | A not-found/unmounted activation (ejected SD card, removed share, deleted bookmark target) shows the not-found state with Retry and, for saved locations, Remove actions. The entry point remains listed until the user removes it; the app never silently deletes saved entries or silently substitutes a different directory. | Must |
| FR-NAV-08 | While a listing loads, the UI shows a busy indication and must never display the previous directory's rows under the new breadcrumb. The existing cache-hit rule (rows only apply when the cached root equals the current root, `lib.rs:889-900`; mobile equivalent `mobile.rs:375-391`) is the normative mechanism. Stale generations are dropped, never applied (`lib.rs:1054-1088`). | Must |
| FR-NAV-09 | Inside a listing, activating a directory descends one level; activating a file keeps existing behaviour (desktop: open/preview via `open_action`, `lib.rs:781-792`; mobile: tap selects and the preview bar opens the inspector, `app.slint:1530-1538`). Entry points on landings are always directories or collections, never files. | Must |
| FR-NAV-10 | Configuration change (rotation, resize, fold) preserves the current surface, directory, stacks, selection, marks, and query — the activity already survives these via `configChanges` (§1.4). Restoration after process death to the last top-level surface landing is a Should. | Must (config change) / Should (process death) |

General requirements:

| ID | Requirement | Priority |
|---|---|---|
| FR-GEN-01 | **No dead or decorative entry points.** Every visible button/entry on Home, Local, Library, or Network opens its intended directory or collection (owner spec §3). The current decorative Sidebar entries (Projects, Archive, `work`/`important` tags, Camera — §1.1) must either be backed by real data (bookmarks/tags/devices) or removed from the Explorer surfaces; a placeholder that joins a literal name onto the root (GAP-01/05) fails this requirement. | Must |
| FR-GEN-02 | **Central directory resolution.** A single resolver in core maps each semantic location (user Desktop/Downloads/Documents/Pictures/Music/Videos/Home; Android primary volume, Downloads, per-app dirs per volume; system roots) to a concrete `VfsPath`, using platform user-directory APIs (XDG/`dirs` on desktop; `Environment`/`StorageManager` volumes and SAF tree URIs on Android — exact APIs are WS2/WS4's design choice). Faces must not join display strings onto the current root to reach a semantic location (removes the `resolve_open_target` bare-name path for sections, `lib.rs:242-260`). Unresolvable locations (e.g. a user folder that does not exist) resolve to the not-found state (FR-NAV-07), not to a fabricated path. | Must |
| FR-GEN-03 | **Honest capability labelling.** An entry point whose backend cannot currently fulfil it (e.g. Network discovery before any network backend exists) must either be absent or open a state that says so plainly (FR-NET-04). The UI must never present a degraded operation as its full form — in particular SAF permanent deletion must never be labelled as trashing (§1.3, D-06). | Must |

## 4. Functional requirements by surface

### 4.1 Desktop Home and sections

Desktop launches on **Home** (FR-DSK-01) instead of the current `/`
listing (GAP-02). Home is a landing of sections; each section item is
an entry point governed by §3.

| ID | Requirement | Priority |
|---|---|---|
| FR-DSK-01 | **Home first screen.** On launch (and via a Home entry point always reachable from the sidebar), the desktop face shows the Home landing with sections for Partitions/volumes, Desktop, Quick Access, Network, the user folders (Downloads, Documents, Pictures, Music, Videos, Home), Recent, and Recycle Bin/Trash. Home is a landing, not a directory listing: its content is the section items, and Back from a section listing returns to Home (FR-NAV-02). | Must |
| FR-DSK-02 | **Partitions/volumes section.** Lists the machine's mounted volumes/drives as supplied by the OS mount enumeration (WS2 chooses the mechanism per platform), each labelled with volume name and, where the OS provides it without extra permissions, capacity/free space; each opens that volume's root directory. Unmounted/ejected volumes are not listed (or are listed in the not-found state per FR-NAV-07 if saved). Raw partition-table editing/formatting is out of scope (§10). | Must |
| FR-DSK-03 | **Desktop ("Desks") entry.** Opens the user's Desktop folder resolved per FR-GEN-02 (XDG Desktop on Linux, `%USERPROFILE%\Desktop`/OneDrive-redirected equivalent on Windows, `~/Desktop` on macOS). Replaces the current `/Desktop` defect (GAP-01). | Must |
| FR-DSK-04 | **Quick Access section.** Shows the user's quick-access set: the four semantic folders (Desktop, Downloads, Documents, Recent-as-a-service per FR-DSK-12) **plus** persisted bookmarks from the store (FR-DSK-14), in a stable order with bookmarks after the semantic folders. The hard-coded Projects/Archive pair (§1.1) is removed unless those locations exist as real bookmarks. Every item opens its resolved directory (FR-NAV-01). | Must |
| FR-DSK-05 | **Network section entry.** Opens the Network surface (§4.4) showing saved network locations and mounted remote backends; on a machine with neither, it opens the honest empty state (FR-NET-02), never a fake neighbourhood. | Must |
| FR-DSK-06 | **Downloads entry.** Opens the resolved user Downloads folder (FR-GEN-02). | Must |
| FR-DSK-07 | **Documents entry.** Opens the resolved user Documents folder. | Must |
| FR-DSK-08 | **Pictures entry.** Opens the resolved user Pictures folder. New surface (no Pictures entry exists today). | Must |
| FR-DSK-09 | **Music entry.** Opens the resolved user Music folder. New surface. | Must |
| FR-DSK-10 | **Videos entry.** Opens the resolved user Videos folder. New surface. | Must |
| FR-DSK-11 | **Home entry.** Opens the user's home directory (`$HOME` / `%USERPROFILE%`), resolved per FR-GEN-02. | Must |
| FR-DSK-12 | **Recent entry.** Opens a Recent listing: the most recently modified/opened files across the user's folders, most-recent-first, each row showing its parent location so activation can both open the file and reveal its folder. There is no recent-files store today (GAP-07); WS2 must choose between a bounded home-tree mtime scan (using `Entry.modified`, `entry.rs:48-49`) and a persisted open-history in the store — see D-08. Files that have vanished are skipped or shown per FR-NAV-07, never crash the listing. | Must |
| FR-DSK-13 | **Recycle Bin / Trash entry.** Opens the platform recycle bin as a listing where the backend can enumerate it (desktop `LocalBackend` trash deletion exists today, `local.rs:143-157`, but the trait has no bin-listing operation, §1.3 — WS2 must add the capability or provide an open-in-file-manager handoff). Restore and Empty-bin actions are Shoulds, gated on backend capability. Deleting from Explorer honours `trash_by_default` and `confirm_permanent_delete` once Config reaches the GUI (GAP-14); a permanent delete must be labelled permanent (FR-GEN-03). | Must (entry + honest labelling) / Should (restore/empty) |
| FR-DSK-14 | **Bookmarks drive Quick Access.** The sidebar/Home bookmarks come from `Store::list_bookmarks` (`store.rs:259-280`) instead of hard-coded literals (GAP-04): adding a bookmark for the current directory and removing one from its entry point are Shoulds; a bookmark whose target no longer exists opens the not-found state (FR-NAV-07) and is not auto-deleted. | Must (display from store) / Should (add/remove) |

### 4.2 Mobile Local tab

The Android face gains three top-level tabs — Local, Library, Network —
with Local as the launch tab (D-11). The Local landing lists the entry
points below; each opens its intended directory per §3. Today there is
a single listing face and one app-owned default root (§1.2); the
resolver (FR-GEN-02) must supply concrete roots per volume.

| ID | Requirement | Priority |
|---|---|---|
| FR-MOB-01 | **Local tab landing.** Launching the Android app lands on the Local tab listing its entry points (FR-MOB-02…08 in the order: main storage, dual-app storage, Downloads, System, Apps, Recycle Bin, secondary volumes where present). Switching tabs preserves each tab's directory and stacks (FR-NAV-04). | Must |
| FR-MOB-02 | **Main / primary storage.** Opens the primary external volume root (the `/storage/emulated/0` equivalent) via the access route in FR-PERM-03 — a persisted SAF tree grant on the primary volume where required, MediaStore/SAF for shared content, and the app-owned external files directory (`SoveraBridge.java:93-104`) only as the no-grant fallback landing, never presented as "main storage". D-07 records this default. | Must |
| FR-MOB-03 | **Dual-app storage.** Opens per-app storage browsing: the app-specific directories of installed apps (`Android/data/<pkg>/…` and `Android/obb/<pkg>/…`) on the primary volume, and the same on each secondary volume, gated per FR-PERM-04/05. This is the adopted reading of the owner's term (00-plan defaults; D-02). Listing apps whose dirs are inaccessible shows them in the denied state, not as empty. | Must |
| FR-MOB-04 | **Downloads.** Opens the device Downloads collection (`MediaStore.Downloads` where available, else the volume `Download/` directory via SAF), per FR-PERM-03's route table. Files created by other apps are visible subject to the platform permission for the running API level; denied access shows the denied state with the grant action. | Must |
| FR-MOB-05 | **System.** Opens a read-only listing rooted at the device system directories (e.g. `/system`, `/vendor`, `/data/system` equivalents as the platform exposes them). Writes, deletes, and renames are refused with a read-only explanation, not an error crash; unreadable roots show FR-NAV-06's denied state. Adopted reading; D-03. | Must (listing + read-only enforcement) |
| FR-MOB-06 | **Apps.** Lists installed applications (label + package), each opening that app's external storage/docs where the platform permits (its `Android/data/<pkg>` / `obb` dirs under FR-PERM-05, or an app-info/settings handoff where browsing is denied). Adopted reading; D-04. Launching the app itself from this list is out of scope (§10) unless the owner directs otherwise under D-04. | Must |
| FR-MOB-07 | **Recycle Bin.** Opens the Android recycle-bin listing per D-06's adopted default (MediaStore trash for media files; see FR-GEN-03 and FR-PERM-12 for the SAF-side honesty rule). Restore is a Should where the mechanism supports it; Empty is a Could. On API levels without MediaStore trash (minSdk 26, §1.2) the entry shows the unavailable state (FR-GEN-03) unless WS2 adopts the app-private-bin alternative. | Must (entry + honest state) / Should (restore) |
| FR-MOB-08 | **Secondary volumes.** Each additional mounted volume (SD card, USB storage) appears as its own entry opening that volume's root, with the same grant rules as FR-MOB-02 applied per volume (FR-PERM-06). An ejected volume's saved entry opens the not-found state (FR-NAV-07). | Must |

### 4.3 Mobile Library tab

Library is a collection view over the device media index, not a
directory walk. `Entry` has no MIME field (§1.3), so classification is
a resolver/index service (WS2) — the requirements here are behavioural
and do not prescribe MediaStore vs extension classification, except
that Android media collections must follow FR-PERM-03.

| ID | Requirement | Priority |
|---|---|---|
| FR-LIB-01 | **Library tab landing.** Lists the five categories (Images, Audio, Videos, Documents, Recent/"new files") as entry points; each opens its collection listing (FR-NAV-01). The landing also shows per-category counts once known (counts may arrive asynchronously under FR-NFR-02). | Must |
| FR-LIB-02 | **Images.** Opens the image collection (device-wide, all volumes), newest-first or name-ordered consistently, paged per FR-NFR-02. | Must |
| FR-LIB-03 | **Audio.** Opens the audio collection, same rules as FR-LIB-02. | Must |
| FR-LIB-04 | **Videos.** Opens the video collection, same rules as FR-LIB-02. | Must |
| FR-LIB-05 | **Documents.** Opens the document collection (non-media files: documents, downloads, text/PDF-class files as classified by WS2), same rules as FR-LIB-02. This is a collection, distinct from any single Documents folder; by contrast the desktop Documents entry (FR-DSK-07) is a folder. The asymmetry is recorded as D-13. | Must |
| FR-LIB-06 | **Recent / "new files".** Opens the most recently added files across all collections, newest-first, each row showing its kind and parent location (adopted default D-08: MediaStore date-added on Android). The set is bounded (FR-NFR-02) and labelled as recent additions, not as a history of files opened in SOVERA. | Must |

Per-category permission degradation is normative: a denied category
(e.g. photos permission refused on API 33+) shows its own denied state
with the grant/settings action, while other categories and tabs remain
usable (FR-PERM-08). No category may silently show another category's
contents or an empty listing indistinguishable from "no files".

### 4.4 Network surface (both platforms)

"Network" must be defined against what exists today, honestly:

| Component | Exists today? | Evidence |
|---|---|---|
| Scheme registry / mount table seam for future remote backends | Yes (seam only) | `sovera-vfs/lib.rs:199-253`; `mount.rs:35-47` |
| `local` backend (OS-mounted shares appear here once the OS mounts them) | Yes | `local.rs:62-66`; `mount.rs:66-79` |
| `archive` backend (mounted archives are local objects, not network) | Yes | `archive/backend.rs:237-238` |
| `saf` backend (can browse network roots exposed by other apps' `DocumentsProvider`s once the user picks them) | Yes | `saf.rs`; §1.2 picker flow |
| SMB/NFS/FTP/SFTP/WebDAV client backend | **No** — unknown schemes are rejected | `path.rs:10-12`, `:133-137` |
| LAN neighbour discovery (mDNS/WS-Discovery/SMB browse) | **No**; Android manifest has no `INTERNET`/discovery permissions | `AndroidManifest.xml:1-41` |
| Saved network locations (persisted mounts/bookmarks of remote roots) | Partially — bookmarks store exists, unused by GUI | `store.rs:46-51`, `:259-280`; GAP-04 |

| ID | Requirement | Priority |
|---|---|---|
| FR-NET-01 | **Network landing definition.** The Network surface (desktop section FR-DSK-05; Android tab) has exactly three subsections: **Saved network locations**, **Mounted remote backends**, and — only if D-05 alternative (a) is later approved — **Discovered neighbours**. Each subsection is independently empty-able with its own honest empty state. | Must |
| FR-NET-02 | **Saved network locations.** Locations the user has saved (persisted `VfsPath`s in the store, §1.3 bookmarks table extended by WS2 as needed) open their remote root on activation. Add/remove are Shoulds; remove requires no confirmation dialog beyond the standard pattern WS3 specifies. A saved location that is unreachable opens the offline state (FR-NFR-07), never an empty listing and never auto-deletion (FR-NAV-07). | Must (open saved) / Should (add/remove) |
| FR-NET-03 | **Mounted/registered remote backends.** Every non-local backend currently registered in the mount table (today: `archive` mounts and SAF roots, and any future network scheme WS2 adds) is listed with its scheme-derived display name and opens its root. §1.3's scheme list is the normative "what exists" baseline: `local`, `saf`, `archive` only. OS-mounted network shares surface through the local backend and are listed under Partitions/volumes (FR-DSK-02) and, when saved, under FR-NET-02 — they are not duplicated as "discovered". | Must |
| FR-NET-04 | **Discovered LAN neighbours — deferred.** No neighbour discovery ships until the owner approves D-05 alternative (a). Until then the Network surface must not contain a discovery affordance that pretends to scan the LAN. If approved later, discovery requires explicit opt-in, platform permissions (`INTERNET`, nearby-devices/Wi-Fi as applicable), and a visible scanning state with a stop action (FR-NFR-08). | Must (absence/honesty) |
| FR-NET-05 | **Remote-root picker path.** On Android, a user may add a Saved network location by picking a network-capable `DocumentsProvider` root through the existing SAF tree picker (§1.2); the picked root registers exactly like any SAF root (`saf.rs:377-396`) and thereafter behaves as a saved location. This is the only network-browsing mechanism available without a new backend, and the requirements treat it as such. | Should |

## 5. Permissions model

The owner spec states SOVERA "holds all storage/files permissions
(desktop + Android grant model)". The requirements below make that
precise per platform without assuming permissions the platform does
not grant. Official platform behaviour referenced: scoped storage and
purpose-based access on Android 10+ (API 29+) / 11+ (API 30+), SAF for
shared documents/files, MediaStore for shared media, and
`MANAGE_EXTERNAL_STORAGE` (API 30+) as a special all-files mode most
apps must not use (developer.android.com, "Storage overview" and
"Manage all files"; see Appendix C).

### 5.1 Desktop

| ID | Requirement | Priority |
|---|---|---|
| FR-PERM-01 | **Desktop all-files assumption (precise form).** On desktop, Explorer accesses files directly through the OS filesystem as the signed-in user (`LocalBackend`, `local.rs:20-25`); no app picker or runtime grant is required, and no sandbox limits the reachable set beyond the OS account's own permissions. "All-files" never means bypassing OS permissions: a directory the OS denies shows FR-NAV-06's denied state naming the OS refusal, with no grant action offered (there is none to offer). | Must |
| FR-PERM-02 | **Per-directory denial is local.** A permission-denied directory does not poison siblings, the Home landing, or other sections; each denied root degrades independently (contrast §1.1's current whole-listing error status). | Must |

### 5.2 Android, per root

Android has no single "all files" grant SOVERA may assume: the manifest
today declares no storage permissions (§1.2), and targeting API 36
(`build.gradle.kts:195`) puts the app under scoped storage. Access per
root is:

| Root (entry point) | Access route | Grant needed |
|---|---|---|
| App-owned dirs (fallback landing) | Direct filesystem (`getExternalFilesDir`/`getFilesDir`) | None (§1.2) |
| Primary volume shared storage (FR-MOB-02) | SAF tree grant on the primary volume; MediaStore for media | SAF persistable tree grant; media runtime permission for Library |
| Downloads (FR-MOB-04) | MediaStore Downloads collection, else SAF `Download/` tree | Runtime media permission (API-dependent) or SAF grant |
| Dual-app / per-app dirs (FR-MOB-03, FR-MOB-06) | SAF tree grant scoped to the specific `Android/data/<pkg>` subtree (and `obb` likewise) | One grant per app subtree the user approves |
| Secondary volumes (FR-MOB-08) | SAF tree grant per volume root | One grant per volume |
| System dirs (FR-MOB-05) | Direct read where the platform allows; otherwise denied | None obtainable by a normal app; read-only enforced |
| Library collections (FR-LIB) | MediaStore queries | `READ_MEDIA_IMAGES`/`_VIDEO`/`_AUDIO` on API 33+, `READ_EXTERNAL_STORAGE` below (WS4 to confirm exact gating) |
| Recycle Bin (FR-MOB-07) | MediaStore trash (API 30+) | User consent via `createTrashRequest` for trash/restore of others' files |

| ID | Requirement | Priority |
|---|---|---|
| FR-PERM-03 | **Route follows the table above.** Each Android entry point uses its routed mechanism (SAF tree, MediaStore collection, app-owned direct access); the resolver (FR-GEN-02) records which route a root uses so the denied state can name the right remedy. Direct raw-path listing of `/storage/emulated/0` is never assumed to work under scoped storage (the current `/` fallback failure, `bridge.rs:380-385`, is the evidence). | Must |
| FR-PERM-04 | **`Android/data` and `Android/obb` restrictions.** On API 30+ with targetSdk 36, other apps' `Android/data`/`obb` subtrees are reachable only through a user-granted SAF tree scoped to that subtree; the system picker may refuse or omit protected locations on some OEM builds. Explorer must therefore: (a) request grants scoped per app subtree, never one blanket grant; (b) treat picker refusal as the denied state for that app (FR-MOB-03), not as an empty directory; (c) never use raw file paths into another app's `Android/data` on API 30+. SOVERA's own `Android/data/com.exapps.sovera` is directly accessible (app-owned route). WS4 owns the per-API/OEM verification. | Must |
| FR-PERM-05 | **Per-app directory scope.** Dual-app browsing covers each app's external app-specific dirs (`files/`, `cache/`, `obb/`, shared media dirs as the platform exposes them). Another app's **internal** storage (`/data/data/<pkg>/…`) is not accessible to SOVERA on any supported configuration and must not be presented as browsable; Apps entries for such content show the denied/handoff state (FR-MOB-06). | Must |
| FR-PERM-06 | **Secondary/SD volumes.** Grants, persisted roots, and volume identity are per volume (`primary` vs each secondary volume id). Ejection surfaces FR-NAV-07 for that volume's entries and saved locations; reinsertion under the same identity restores them without re-picking where the persisted grant survives (§1.2 reconciliation). | Must |
| FR-PERM-07 | **System directories are read-only where the OS requires it.** FR-MOB-05's listing enforces read-only at the operation layer: create/write/delete/rename/transfers into system roots are refused before any backend call, with a read-only explanation (reusing the `read_only` entry flag, `entry.rs:50-51`, where the backend reports it). | Must |
| FR-PERM-08 | **First-run and per-root grant UX hand-off points.** Grant prompts occur only at these moments, each an explicit user activation, never spontaneously on launch or tab switch: (1) first interaction after reconciliation with no grant — the existing once-per-grant-cycle auto-pick (`bridge.rs:216-254`), kept but re-pointed so it seeds the **primary volume** root (D-07) rather than an arbitrary folder; (2) the empty/denied state's labelled action (existing `Choose a folder`, `app.slint:1466-1491`); (3) a denied Local/Library entry point's grant action (FR-NAV-06); (4) runtime media-permission request when a Library category is first opened (per-category, FR-LIB degraded rule). Picker cancel/failure always lands on the existing status-hint behaviour (`bridge.rs:59-61`, `:626-637`) with the app-owned folder remaining browsable. | Must |
| FR-PERM-09 | **Revocation and expiry.** On resume, persisted roots are reconciled against the platform's held grants (existing `SafPermissions` path, `bridge.rs:561-618`; `restored_caps` in `seams.rs:251-263`); a revoked root's backend is rebuilt without it and the UI reopens the app-owned default root — never `/` (`bridge.rs:599-607`). Expired-grant operations map `SecurityException` → `PermissionDenied` (`saf.rs:58-61`) and surface FR-NAV-06. | Must |
| FR-PERM-10 | **Persisted-grant budget and failure honesty.** Persisted SAF grants are finite (`saf.rs:253-264`); the Explorer must handle `persist_grant` refusal (`saf.rs:507-530`) by keeping the root session-only and labelling it as needing re-pick after restart, offering the existing "copy into app storage" degradation (`saf.rs:201-202`) where a copy action exists. Releasing a removed saved location returns its grant via `unregister_root` (`saf.rs:411-435`). | Must |
| FR-PERM-11 | **SAF root-scoping safety (inherited, non-negotiable).** Only picker-delivered URIs register roots; user-typed paths and cursor rows never do (`saf.rs:377-380`); every operation re-checks subtree membership (`:437-464`); opaque URIs are never shown in status, labels, or logs (§1.2). Explorer features (saved locations, per-app grants) must reuse this, never a parallel root list. | Must |
| FR-PERM-12 | **Two permission models stay distinct.** Desktop/Android *browsing* follows FR-PERM-01…11 (OS account / platform grants). The `GrantStore` capability model (`grants.rs:68-90`) continues to gate extension and core operations (`fs.write`, `fs.trash`, `mount.manage`, `net.fetch`); Explorer must not invent a third model, and saved-location management (FR-NET-02) is the kind of action `mount.manage` exists for — WS2 must state the seam. Explorer actions that delete/trash must honour `Config` (`trash_by_default`, `confirm_permanent_delete`, `config.rs:65-79`) once loaded into the GUI (GAP-14), and SAF-side permanent deletion must be confirmed as permanent (FR-GEN-03) until D-06 is resolved otherwise. | Must |

`MANAGE_EXTERNAL_STORAGE` (all-files access) is **not** assumed
anywhere above: it is a special-access mode Play restricts to core
use cases, and the requirements are satisfiable without it via the
routes in §5.2's table. If the owner directs otherwise, that is a
change to D-06-adjacent platform posture requiring a manifest,
Play-policy, and WS4 review — flagged in §9.

## 6. Responsive behaviour requirements

These are **behaviour** requirements per device class. Pixel layout,
pane geometry, and visual transitions are WS3's deliverable; the
numeric thresholds below are adopted defaults (D-12) that WS3 may
revise provided the per-class behaviours hold.

| ID | Requirement | Priority |
|---|---|---|
| FR-RESP-01 | **Class by window, not device.** The active class is determined by the current window width (and host face), evaluated at launch and on every resize/rotation crossing a threshold — never by device model. Adopted thresholds: **phone** < 600 dp wide; **tablet** 600–1024 dp; **desktop** ≥ 1024 dp (or the desktop host face at any width ≥ 600 dp, subject to FR-RESP-05/06). Crossing a threshold reflows the surface without losing directory, stacks, selection, marks, or query (FR-NAV-10). | Must |
| FR-RESP-02 | **Phone behaviour.** Single-pane listing; Local/Library/Network destinations always reachable in one activation (persistent tab bar or equivalent — WS3 chooses chrome, the one-activation reachability is normative); breadcrumb shows the current directory display name with up/back affordances (no editable path field required); every entry point is a touch target of at least 44 dp in its short dimension (existing precedents: mobile rows 56 px `app.slint:1181`, picker button 44 px `:1470`); no hover-only or right-click-only action is required to reach any directory; long-press marking (`mobile.rs:526-530`) continues to work. | Must |
| FR-RESP-03 | **Tablet behaviour.** At ≥ 600 dp the entry list and the opened listing are simultaneously visible (two-pane: left = surface entries, right = listing), or list + preview where WS3 so decides — but in either case: activating an entry opens its listing **without replacing** the entry list, selection remains visible in both panes, and Back from a drilled-in directory returns focus to the entry list. Top-level destinations remain one activation away. Touch targets ≥ 44 dp as FR-RESP-02. | Must |
| FR-RESP-04 | **Desktop behaviour.** At ≥ 1024 dp (desktop host): Home landing and directory views follow the existing desktop composition (sidebar navigation, editable breadcrumb, preview pane — `app.slint:1068-1119`); keyboard navigation is preserved verbatim (existing keymap `app.slint:1036-1050`: `h`/`j`/`k`/`l`/Enter, F7/F8, Ctrl-K palette, Esc); Pro dual-pane (F8) continues to work over Explorer listings; the sidebar remains the primary navigation and every Home section is reachable from it without scrolling the sidebar off-screen at 1024×700 logical size (WS3 verifies geometry; reachability is normative here). | Must |
| FR-RESP-05 | **Mid-width degradation (600–1024 dp desktop window).** The sidebar may collapse (rail, overlay, or top strip — WS3's choice), but every entry point must remain reachable in at most two activations from any directory view, the preview pane may become toggleable/overlay, and no entry point may be clipped unreachable by horizontal scrolling. | Must |
| FR-RESP-06 | **Narrow-window degradation (< 600 dp on any host, including a narrowed desktop window).** Phone behaviours (FR-RESP-02) apply in full: single pane, one-activation destinations, ≥ 44 dp targets, no horizontal-scroll-dependent entry points, breadcrumb as display-name + up affordance. The desktop host must remain usable at 360 dp wide (e.g. snapped/tiled windows). | Must |
| FR-RESP-07 | **Rotation and fold transitions.** Rotating or folding across a threshold or class boundary preserves the full navigation state of FR-NAV-10 and re-applies the new class's behaviour to the same directory; the activity's `configChanges` declaration (`AndroidManifest.xml:25`) means this is a layout/state requirement, not a restart requirement. | Must |

## 7. Non-functional requirements

| ID | Requirement | Priority |
|---|---|---|
| FR-NFR-01 | **No filesystem or media-index work on the UI thread.** All listing, preview, MediaStore querying, volume enumeration, and recent-scan work runs on worker threads through the existing single-flight/generation machinery (§1.1–1.2: `lib.rs:841-864`, `mobile.rs:141-189`). UI input must be acknowledged (selection, navigation intent, busy indication) without waiting for the listing; the existing CI budget gates (P-G1/P-G3/P-G4, §1.4) remain the regression tripwire and Explorer additions must not regress them beyond their ceilings. | Must |
| FR-NFR-02 | **Windowed, virtualised listings.** Lists render through virtualised `ListView`s (`app.slint:513-520`, `:1435-1444` — the mobile comment at `:1431-1434` documents why five-figure directories must not instantiate every row). Library and Recent collections are paged: the first window (≤ 100 rows) displays without loading the whole collection, further windows load on scroll (WS2's paging mechanism). The existing 10,000-row materialisation cap (`preview.rs:23-27`; `mobile.rs:87-91`) must become **user-visible**: status text using the new msgid `Showing first {} items` (Appendix B), not stderr-only (GAP-13). Sorting/search filtering of an already-materialised window may stay client-side (existing `rows_for_entries`, `mobile.rs:695-709`); filtering a paged collection re-queries rather than scanning unloaded pages client-side. | Must |
| FR-NFR-03 | **Large media libraries stay interactive.** Opening Images/Audio/Videos with tens of thousands of items: first window interactive within the FR-NFR-01 budgets on the CI/dev-device class (exact device timings are `[DEVICE]` evidence, §8.9); no thumbnail/decode work for off-screen rows; counts and further pages arrive asynchronously without resetting scroll position. The 100k-row apply budget (P-G4, `budgets.rs:27-41`) is the standing rendering gate. | Must |
| FR-NFR-04 | **Accessibility labels for every entry point.** Each Home/Local/Library/Network entry point exposes `accessible-role: button` (or the platform-equivalent tab role for the three top-level destinations) and an `accessible-label` equal to its localised caption, following the `NavButton` pattern (`app.slint:89-90`). Directory rows keep the existing `File {name}` labelling (`app.slint:1186-1187`). Activation via screen reader (TalkBack on Android, VoiceOver/Narrator-class on desktop) must open the same directory as touch/click — the validated intent mapping (`seams.rs:127-159`; `lib.rs:206-224`) is the normative path; a focusable entry point that activates differently for assistive tech fails this requirement. | Must |
| FR-NFR-05 | **Accessibility states and live regions.** Empty, denied, not-found, offline, and loading states are text states (never colour-only), each with its action labelled as a button where one exists (precedent: `Choose a folder`, `app.slint:1475-1476`). Listing errors and grant outcomes are written via `set_status` so they reach both the visible status line and the a11y live region (`state.rs:224-235`). Selected top-level destination is announced as selected; focus order follows visual order in both orientations (FR-RESP-07). At-rest a11y tree stability (no duplicate IDs, stable row IDs) remains gated by the existing contract tests (§1.4). | Must |
| FR-NFR-06 | **Internationalisation via the freeze process.** Every new user-visible string (entry labels, section headings, state texts, actions) enters as an `@tr("…")` msgid with a break-glass entry in `docs/i18n-strings.md` (format at `:103-111`), translations in all five shipped catalogues (en/de/fr/es/zh-CN, `i18n.rs:26`), and pseudo-locale regeneration — the process that produced msgids 73–74 (`i18n-strings.md:25-50`). Appendix B estimates **25 new msgids for MVP slices 0–4** (28 at the Slice 5 ceiling including the Restore/Empty-bin labels): 25 × 6 catalogues = 150 catalogue entries, of which 100 are human translations (4 languages × 25) plus pseudo regeneration (168 entries / 112 translations at the 28-msgid ceiling). New Rust-side status literals additionally count against the frozen `gui/app/src` ceiling of 341 (`i18n-strings.md:209-213`) and need break-glass entries when they raise it. Section-heading capitalisation follows the existing inventory style (e.g. `QUICK ACCESS`, `BOOKMARKS`); callback identifiers (`section("…")` arguments) stay untranslated data, per `i18n-strings.md:200`. | Must |
| FR-NFR-07 | **Offline and error states are distinct and recoverable.** The five `VfsError` variants (`error.rs:10-26`) map to distinct user states: `NotFound` → FR-NAV-07; `PermissionDenied` → FR-NAV-06; `Unsupported` → an "unavailable on this device/build" state naming the missing capability (used by FR-NET-04, FR-MOB-07 pre-API-30); `Io` → error state with Retry that re-issues the listing without changing the breadcrumb; `InvalidPath` → status error, current directory unchanged. A network location that times out is the offline state (FR-NET-02), never an empty listing — the existing rule that "a missing mount must not look like an empty folder" (`preview.rs:197-198`) generalised to all Explorer surfaces. Every error state keeps the user on a known surface with a way back (FR-NAV-02). | Must |
| FR-NFR-08 | **Privacy.** (a) SAF `content://` URIs never appear in status text, a11y labels, logs, or crash reports (§1.1–1.2 labelling rules). (b) LAN discovery, if ever approved (D-05), is opt-in, off by default, and announces itself while scanning. (c) Recent (FR-DSK-12/FR-LIB-06) shows file metadata the user already owns on their device; no usage telemetry is introduced by these surfaces. (d) Per-app storage browsing (FR-MOB-03) shows other apps' external files only under grants the user explicitly approved per subtree (FR-PERM-04). | Must |
| FR-NFR-09 | **Compatibility and degradation.** Android: minSdk 26 / targetSdk 36 (§1.2) — every Explorer feature must degrade by API level (MediaStore trash API 30+, granular media permissions API 33+ per FR-PERM-03's table) rather than requiring a higher floor, unless the owner directs a floor raise (a D-06-adjacent decision). Desktop: Windows/macOS/Linux path semantics remain the local backend's (`local.rs:20-23`); the resolver (FR-GEN-02) must not assume POSIX separators (existing canonical `VfsPath` joining, `lib.rs:249-258`, is the precedent). Features with no backend support on a platform show FR-NFR-07's `Unsupported` state, not a crash or blank. | Must |

## 8. Acceptance criteria

Criteria are written to be executed as written. `[CI]` items must pass
in the existing headless/unit/snapshot/fake-backend harness (no device,
no network); `[DEVICE]` items require the stated physical/emulator
evidence recorded against the criterion ID (§8.9).

### 8.1 Navigation contract

- **AC-NAV-01 [CI]** Given the desktop face at Home, when the tester
  activates Downloads, then the snapshot root equals the resolved
  Downloads `VfsPath` (FR-GEN-02 stub), the back stack contains Home,
  and the breadcrumb text equals the resolved path. Repeat for each
  FR-DSK entry point; no activation performs two navigations.
- **AC-NAV-02 [CI]** Given a directory two levels below a landing,
  when Back is activated twice, then the first Back lands on the
  parent directory and the second on the landing surface; a third Back
  at the landing leaves the root unchanged and sets the status to the
  existing nothing-to-go-back text (`state.rs:277`).
- **AC-NAV-03 [CI]** Given a SAF root on Android, when any descendant
  is opened, then the breadcrumb/status/a11y label contains no
  `content://` substring (regression-pins `mobile.rs:963-975`'s
  assertion style for the new surfaces).
- **AC-NAV-04 [CI]** Given Local → Downloads → (switch to Library) →
  (switch back to Local), when the tester returns to each tab, then
  each tab's directory, selection, and search query are as left
  (FR-NAV-04). The same holds for desktop Home → section → Home.
- **AC-NAV-05 [CI]** Given an empty directory, when it is opened, then
  the empty-state text `This folder is empty` is present and no error
  status is set; given a missing directory, when it is opened, then an
  error status is set and rows are not presented as an empty folder
  (pins `preview.rs:197-198` behaviour at the new entry points).
- **AC-NAV-06 [DEVICE]** Given a denied Android root (grant revoked in
  system settings), when its entry point is activated, then the denied
  state names the grant, the grant action opens the SAF picker
  (seeded at the relevant root), and cancelling returns to the landing
  with the directory unchanged and the app-owned folder still
  browsable. Desktop equivalent `[CI]`: a `PermissionDenied` fake
  backend yields the denied state with no navigation.
- **AC-NAV-07 [CI]** Given a saved location whose target the fake
  backend reports `NotFound`, when it is activated, then the
  not-found state shows Retry and Remove, the entry remains listed,
  and Retry re-issues the listing against the same breadcrumb.
- **AC-NAV-08 [CI]** Given a slow fake backend (listing blocked on a
  latch), when navigating from directory A to B, then A's rows are
  never rendered under B's breadcrumb during the load, a busy
  indication is present, and releasing A's stale completion after B's
  does not overwrite B's rows (generation rule, §1.1).

### 8.2 Desktop Home

- **AC-DSK-01 [CI]** Given a fresh `GuiApp`, when the desktop face is
  created, then the landing surface is Home (not `/`), and Home lists
  sections for Partitions, Desktop, Quick Access, Network, Downloads,
  Documents, Pictures, Music, Videos, Home, Recent, and Recycle Bin —
  asserted over the snapshot/a11y tree, not pixels.
- **AC-DSK-02 [CI]** Given a stub volume enumerator returning two
  volumes, when Home renders, then each volume is an entry point whose
  activation sets the root to that volume's `VfsPath`; given a stub
  returning none, then the Partitions section shows its empty state
  and Home still renders fully.
- **AC-DSK-03 [CI]** Given a stub user-directory resolver returning
  distinct paths per folder, when each of Desktop/Downloads/
  Documents/Pictures/Music/Videos/Home is activated from Home or the
  sidebar, then the root equals that folder's resolved path — never
  `<current-root>/<Name>` (regression test for GAP-01; the old
  `/Desktop` outcome must be impossible).
- **AC-DSK-04 [CI]** Given a store seeded with two bookmarks, when
  Quick Access renders, then both bookmarks appear after the semantic
  folders and activate to their stored paths; given an empty store,
  then Quick Access shows only the semantic folders and no
  Projects/Archive literals.
- **AC-DSK-05 [CI]** Given the Network section entry (FR-DSK-05) with
  no saved locations and no remote mounts, when activated, then the
  Network surface shows the saved-locations empty state and the
  mounted-backends empty state, with no discovery affordance present
  (FR-NET-04).
- **AC-DSK-06 [CI]** Given a temp home tree with files of staggered
  mtimes (some deleted after scan), when Recent opens, then rows are
  most-recent-first, each shows its parent location, deleted files do
  not appear (or appear only as FR-NAV-07 rows), and the listing
  completes without error.
- **AC-DSK-07 [DEVICE]** Given a real desktop install, when the
  tester deletes a file in Explorer with default config, then the
  file appears in the OS recycle bin, the Recycle Bin entry opens the
  bin listing (or the agreed OS handoff, D-14), and restoring from
  there returns the file to its original folder. With
  `trash_by_default=false`, deletion is permanent and labelled
  permanent before confirmation (`confirm_permanent_delete`).
- **AC-DSK-08 [CI]** Given `confirm_permanent_delete=true` (default,
  `config.rs:75-76`), when a permanent delete is requested via any
  Explorer surface, then a confirmation is required before any backend
  `remove` call; given `false`, the delete proceeds. (Asserts the
  GAP-14 Config wiring.)
- **AC-DSK-09 [CI]** Given the full Home entry-point set, when the
  tester enumerates every activatable element in the a11y tree, then
  every element maps to a resolver target or a labelled state action —
  there is no activatable element whose activation is a no-op or a
  root-joined literal (FR-GEN-01; covers the old Projects/Archive/
  tags/Camera set).
- **AC-DSK-10 [CI]** Given a resolver that fails for Pictures (folder
  absent), when Pictures is activated, then the not-found state is
  shown (FR-NAV-07) and no fabricated path is browsed.
- **AC-DSK-11 [DEVICE]** On each of Linux, Windows, macOS (CI runners
  or recorded manual runs per §8.9): when Desktop/Downloads/Documents/
  Pictures/Music/Videos/Home are activated, then each opens the real
  OS user folder for the test account (one screenshot + path assertion
  per OS filed as evidence).
- **AC-DSK-12 [CI]** Given a bookmark whose target was deleted, when
  it is activated, then FR-NAV-07's state shows and the bookmark
  remains in Quick Access until explicitly removed.

### 8.3 Mobile Local tab

- **AC-MOB-01 [CI]** Given the mobile face, when it is created with no
  grants, then the Local tab is the selected destination and its
  landing lists main storage, dual-app storage, Downloads, System,
  Apps, Recycle Bin (plus secondary volumes iff the stub reports any),
  each with button role and localised label (FR-NFR-04).
- **AC-MOB-02 [DEVICE]** Given a fresh install on an API 30+ device,
  when the user activates main storage, then the SAF tree picker opens
  seeded at the primary volume, picking it grants a persisted root,
  and the listing shows the volume root; after killing and relaunching
  the app, the same root opens without re-picking (FR-PERM-09/10).
- **AC-MOB-03 [DEVICE]** Given a device with a second app installed,
  when dual-app storage for that app is activated and its
  `Android/data/<pkg>` subtree is granted, then its `files/` content
  lists; when the grant is refused in the picker, then that app's
  entry shows the denied state (never an empty listing) and other apps
  remain browsable independently.
- **AC-MOB-04 [DEVICE]** Given Downloads opened on API 33+ with the
  media permission granted, then files created by other apps in
  Downloads are listed; when the permission is revoked in settings,
  then re-opening Downloads shows the denied state with the settings
  action and the rest of Local still works.
- **AC-MOB-05 [DEVICE]** Given System opened on a stock device, then
  at least the platform-exposed system roots list read-only, and any
  attempted create/delete/rename from a system root is refused with a
  read-only explanation and no backend mutation.
- **AC-MOB-06 [DEVICE]** Given Apps opened, then installed apps list
  with labels; activating an app with a granted external dir opens it;
  activating an app without one shows the denied state or the
  app-info handoff (D-04), never another app's files.
- **AC-MOB-07 [CI+DEVICE]** `[CI]` Given API < 30 (emulator image or
  Robolectric-style level stub per WS4's harness), the Recycle Bin
  entry shows the `Unsupported`/unavailable state (FR-NFR-07);
  `[DEVICE]` given API 30+, trashing a media file from Library, then
  it appears in SOVERA's Recycle Bin listing and Restore (where
  shipped) returns it to its original location.
- **AC-MOB-08 [DEVICE]** Given an SD/USB volume inserted after launch,
  when Local is revisited, then the volume appears as its own entry,
  opens after its per-volume grant, and ejecting it turns its entry
  into the not-found state without affecting the primary volume.
- **AC-MOB-09 [CI]** Given the mobile dispatch table, when each Local
  entry point is activated via the a11y intent path
  (`seams.rs:127-159`), then the resulting `GuiAction` equals the
  touch/click activation for the same entry point.
- **AC-MOB-10 [DEVICE]** Given SOVERA's own `Android/data` opened via
  dual-app storage for `com.exapps.sovera`, then it lists with no
  picker (app-owned route, FR-PERM-04(c)); another app's internal
  `/data/data/<pkg>` is nowhere offered as browsable (FR-PERM-05).

### 8.4 Library tab

- **AC-LIB-01 [CI]** Given the mobile face, when Library is selected,
  then its landing lists Images, Audio, Videos, Documents, and
  Recent/New files as labelled button entry points, and switching
  away and back preserves the Library stack (FR-NAV-04).
- **AC-LIB-02 [CI]** Given a fake media index stub with known items
  per category, when each category opens, then its listing contains
  exactly that category's items (no cross-category bleed) in the
  documented order, each row carrying kind + parent location.
- **AC-LIB-03 [CI]** Given a stub index of 50,000 images, when Images
  opens, then at most the first window (≤ 100 rows) is materialised,
  the UI remains responsive (FR-NFR-01's harness asserts no listing
  call on the UI thread), and scrolling loads the next window without
  resetting position.
- **AC-LIB-04 [DEVICE]** Given API 33+ with photos permission denied
  but audio granted, when Images is opened, then Images shows its
  denied state with the permission action while Audio lists normally
  (per-category degradation, §4.3).
- **AC-LIB-05 [DEVICE]** Given files added by other apps after
  SOVERA's first Library open, when Library is revisited without app
  restart, then the new items appear in the correct categories (index
  change observed via the platform mechanism WS2 specifies, or on
  next query).
- **AC-LIB-06 [CI]** Given a stub index with staggered `date_added`,
  when Recent/New files opens, then items are newest-first across all
  collections, bounded per FR-NFR-02, and labelled as recent additions.
- **AC-LIB-07 [CI]** Given an empty index, when each category opens,
  then the labelled empty state shows (FR-NAV-05) — distinct in text
  from the denied state of AC-LIB-04.

### 8.5 Network surface

- **AC-NET-01 [CI]** Given the mount table with only `local` registered
  (today's production state, §1.3), when Network opens on either
  platform, then Mounted remote backends shows the archive/SAF mounts
  if any (else its empty state), Saved network locations shows its
  empty state, and no element claims LAN neighbours were scanned.
- **AC-NET-02 [CI]** Given a saved location pointing at a fake remote
  backend whose `read_dir` returns timed-out `Io`, when it is
  activated, then the offline state with Retry shows (never an empty
  listing), and the saved entry remains listed afterwards.
- **AC-NET-03 [CI]** Given a saved location, when Remove is activated,
  then the entry disappears from the Network surface and (Android)
  `unregister_root` releases its grant (`saf.rs:411-435`); removing
  one location does not affect others.
- **AC-NET-04 [CI]** Given an archive mounted via `MountTable`
  (`mount.rs:119-121`), when Network's Mounted subsection renders,
  then the archive appears and activates to its root through the same
  navigation contract as local directories.
- **AC-NET-05 [DEVICE]** Given a network share mounted by the OS
  (desktop) or a network-capable DocumentsProvider (Android), when
  the user saves/picks it as a network location, then it opens through
  Network exactly as through Partitions/Local volumes, and
  disconnecting the share yields AC-NET-02's offline state.
- **AC-NET-06 [CI]** Given an unknown scheme path
  (`sovera://sftp/…`, §1.3), when a saved location carries it, then
  activation shows the `Unsupported` state (FR-NFR-07) — the surface
  must not crash or reinterpret it as a local path (pins
  `path.rs:133-137`).

### 8.6 Permissions and grants

- **AC-PERM-01 [DEVICE]** Given a fresh Android install, when the app
  is launched and merely displayed (no interaction), then no picker
  launches; when the user first interacts, then the auto-pick fires at
  most once and only if no grant is held and reconciliation has run
  (pins `bridge.rs:224-254` gates with the D-07 primary-volume seed).
- **AC-PERM-02 [DEVICE]** Given the picker cancelled at first run,
  then the status hint `NO_FOLDER_HINT` (or its localised successor)
  shows, the app-owned folder lists, and no picker re-launches until
  the next explicit activation (FR-PERM-08).
- **AC-PERM-03 [DEVICE]** Given a persisted SAF grant revoked in
  system settings while SOVERA is backgrounded, when the app resumes,
  then the revoked root is dropped, the app reopens its app-owned
  default root (never `/`), and the revoked entry point shows the
  denied state (FR-PERM-09; pins `bridge.rs:599-617`).
- **AC-PERM-04 [CI]** Given a fake `SafJni` whose `persist` fails,
  when a root is picked, then the root works session-only, is labelled
  as needing re-pick after restart, and `persist_grant`'s refusal is
  not swallowed as success (`saf.rs:509-530`).
- **AC-PERM-05 [CI]** Given a `VfsPath` outside every registered SAF
  root (fake backend), when any Explorer operation targets it, then it
  fails `PermissionDenied` before any JNI call (pins `saf.rs:439-464`)
  — including via saved locations and dual-app entries.
- **AC-PERM-06 [CI]** Given the full Explorer surface set, when the
  tester greps status/a11y/log output produced by every state
  (empty/denied/offline/error), then no string contains `content://`
  (FR-PERM-11/FR-NFR-08; extends `mobile.rs:963-975`).
- **AC-PERM-07 [DEVICE]** Given `Android/data` of a third-party app on
  an API 30+ device where the picker offers no grant for it, when
  dual-app storage for that app is activated, then the denied state
  explains the platform restriction and no raw-path fallback is
  attempted (FR-PERM-04; logcat evidence shows no `File` access into
  that subtree).
- **AC-PERM-08 [CI]** Given a desktop directory the OS denies
  (fixture with mode-000 directory on Linux runners; platform
  equivalent elsewhere), when it is opened from any entry point, then
  only that entry shows the denied state, Home and siblings still
  list, and no grant action is offered (FR-PERM-01/02).

### 8.7 Responsive behaviour

- **AC-RESP-01 [CI]** Given the Slint harness at window widths
  360 / 600 / 1024 / 1280 dp (logical), when the same Explorer
  directory is shown at each width, then the active class follows
  FR-RESP-01's thresholds, every entry point is reachable per its
  class rule (≤1 activation phone/tablet/desktop; ≤2 mid-width,
  FR-RESP-05), and no entry point requires horizontal scrolling to
  activate.
- **AC-RESP-02 [CI]** Given a directory with selection, marks, and a
  search query set, when the window is resized across each threshold
  in both directions, then root, stacks, selection, marks, and query
  are unchanged after each crossing (FR-NAV-10/FR-RESP-01).
- **AC-RESP-03 [DEVICE]** Given a phone in portrait on a drilled-in
  Local directory, when rotated to landscape spanning the tablet
  threshold, then the two-pane tablet behaviour shows the same listing
  with the entry list visible and selection preserved, without app
  restart (FR-RESP-03/07).
- **AC-RESP-04 [CI]** Given the desktop face narrower than 600 dp,
  when Home renders, then phone rules hold: single pane, destinations
  one activation away, targets ≥ 44 dp short dimension (asserted over
  geometry in the harness), breadcrumb as display name.
- **AC-RESP-05 [CI]** Given the desktop face at ≥ 1024 dp, when the
  keyboard sequence `j j l` (existing keymap, `app.slint:1045-1048`)
  is driven over Explorer listings, then selection and opening behave
  exactly as over today's listings, and F7/F8 pane behaviours are
  unaffected (FR-RESP-04 regression).
- **AC-RESP-06 [DEVICE]** Given a tablet-class width, when an entry
  point is activated, then its listing opens beside the entry list
  (not replacing it), and Back from a drilled-in directory returns
  focus to the entry list (FR-RESP-03).

### 8.8 Non-functional

- **AC-NFR-01 [CI]** Given the listing harness with an instrumented
  backend, when any Explorer entry point is activated, then no
  `read_dir`/MediaStore/volume call executes on the UI/event-loop
  thread (thread assertion in the fake), and the P-G1/P-G3/P-G4 budget
  tests (`budgets.rs`) still pass within their existing CI ceilings.
- **AC-NFR-02 [CI]** Given a directory/collection with > 10,000 rows,
  when it opens, then the rendered window is virtualised (delegate
  count bounded independent of total), the status shows
  `Showing first {} items` with the cap value, and scrolling to the
  cap boundary behaves per FR-NFR-02 (no silent truncation, GAP-13).
- **AC-NFR-03 [CI]** Given every Explorer entry point, when the a11y
  snapshot/tree is built, then each entry point has button (or tab)
  role and a non-empty localised label equal to its caption, row IDs
  are stable and duplicate-free (existing `a11y_contract.rs` rules at
  `gui/app/tests/a11y_contract.rs:91-141`), and the selected
  destination is marked selected.
- **AC-NFR-04 [DEVICE]** Given TalkBack (Android) and VoiceOver or
  Narrator (desktop) at rest on each landing, when the tester
  activates each entry point by screen-reader activation alone,
  then the same directories open as touch/click activation
  (FR-NFR-04), each landing's states (empty/denied/offline) are
  announced as text with labelled actions.
- **AC-NFR-05 [CI]** Given the i18n CI job, when Explorer strings land,
  then the freeze check passes with the new break-glass entries: msgid
  count rises only by the Appendix B amount, all six catalogues cover
  the identical msgid set, pseudo-locale regenerates, and Rust-face
  literal counts (term 1211 / tui 283 / gui 341 ceilings,
  `i18n-strings.md:209-213`) either hold or carry recorded raises.
  GUI suite also passes under `SOVERA_GUI_LANG=pseudo`.
- **AC-NFR-06 [CI]** Given fake backends returning each `VfsError`
  variant in turn (`error.rs:10-26`), when the affected entry point is
  activated, then the five FR-NFR-07 states render distinctly, each
  with its specified action (Retry / grant / Remove / none), and the
  breadcrumb directory is unchanged by `InvalidPath`/`Unsupported`.
- **AC-NFR-07 [CI]** Given a listing that fails with `Io` and then
  succeeds on Retry, when Retry is activated, then the same root
  lists and the error status clears (existing recovery semantics,
  `lib.rs:906-910`; mobile `mobile.rs:393-401`).
- **AC-NFR-08 [DEVICE]** Given the Network surface on a device with
  no saved locations, when it is opened, then no discovery scan runs
  (no permission prompt, no network traffic attributable to SOVERA in
  a packet/log capture) — FR-NET-04/FR-NFR-08(b) honesty on device.

### 8.9 Evidence split

| Evidence class | Criteria | Where proved |
|---|---|---|
| `[CI]` automated (headless state machine, fake backends, snapshot/a11y/geometry harness, freeze/budget jobs) | AC-NAV-01…05, 07, 08; AC-DSK-01…06, 08…10, 12; AC-MOB-01, 09; AC-LIB-01…03, 06, 07; AC-NET-01…04, 06; AC-PERM-04…06, 08; AC-RESP-01, 02, 04, 05; AC-NFR-01…03, 05…07 | Existing CI jobs (core, gui-spike, i18n, budgets) extended per §10 slices; no device or network needed |
| `[DEVICE]` manual/emulator (platform grants, OEM picker behaviour, MediaStore, real volumes, screen readers, rotation) | AC-NAV-06; AC-DSK-07, 11; AC-MOB-02…08, 10; AC-LIB-04, 05; AC-NET-05; AC-PERM-01…03, 07; AC-RESP-03, 06; AC-NFR-04, 08 | Recorded per-criterion evidence (API level, OEM where relevant, screen-reader used) attached to the slice's exit checklist in §10; emulator evidence acceptable where it exercises the same provider behaviour, physical device required for SD/USB ejection (AC-MOB-08) and OEM `Android/data` picker variance (AC-PERM-07) |
| Mixed | AC-MOB-07 (CI state + device behaviour), AC-NAV-06 (CI fake + device picker) | Both halves required for slice exit |

No `[DEVICE]` criterion may be signed off from CI evidence alone, and
no `[CI]` criterion may be waived on the strength of manual testing.

## 9. Ambiguity and decision log

Adopted defaults follow `00-explorer-plan.md` §"Defaults adopted".
Items marked **OWNER DECISION** are genuine owner choices: work
proceeds on the adopted default, but overriding the decision changes
scope (impact column) and must be recorded before the affected slice
starts. Items marked DEFAULT are analyst defaults WS2/WS3 may refine
within their workstreams without owner input, provided the normative
behaviour in §§3–7 still holds.

| ID | Term / question | Adopted default | Type | Alternatives | Impact if overridden |
|---|---|---|---|---|---|
| D-01 | "Desks" (desktop Home) | The user's Desktop folder (FR-DSK-03) | DEFAULT | Virtual-desktop workspaces; multiple-monitor "desks" | Low: rename/repoint one resolver entry; no architecture change |
| D-02 | "dual-app storage" (Local tab) | Per-app external storage browsing: `Android/data/<pkg>` + `Android/obb/<pkg>` per volume, grant-scoped per app (FR-MOB-03) | **OWNER DECISION** | (a) Only SOVERA's own app dirs; (b) only user-picked per-app dirs (no app enumeration); (c) internal `/data/data` browsing (impossible without root — would be refused by platform) | High: (a)/(b) shrink Slice 4 materially and drop the Apps→data path (FR-MOB-06); (c) is undeliverable and must never be promised |
| D-03 | "System" (Local tab) | Read-only listing of platform system directories (FR-MOB-05) | **OWNER DECISION** | (a) Settings-style storage breakdown (no browsing); (b) only `/system` + `/vendor`; (c) root/adb-assisted access | Medium–high: (a) changes the entry into a non-directory surface (exception to FR-NAV-01) and needs new content; (c) changes the security posture entirely |
| D-04 | "Apps" (Local tab) | Installed-apps list opening each app's external storage/docs where permitted, else app-info handoff (FR-MOB-06) | **OWNER DECISION** | (a) Launch the app; (b) open system App settings only; (c) list APK files for inspection/extraction | Medium: (a) is trivial but makes "opens its intended directory" false for this entry; (c) adds APK-as-archive browsing (archive backend exists, §1.3) and its own signing/permission questions |
| D-05 | "Network" semantics (both platforms) | MVP = Saved locations + Mounted/registered remote backends only; LAN discovery deferred (FR-NET-01…04). Android saved locations may be network-capable DocumentsProvider roots (FR-NET-05) | **OWNER DECISION** | (a) Add LAN discovery + SMB-class client backend (new VFS backend, `INTERNET`/discovery permissions, credentials UX, cleartext policy — manifest today forbids cleartext, `AndroidManifest.xml:16`); (b) OS-neighbourhood only via SAF/local mounts (subset of adopted) | High: (a) is a new backend workstream plus security review (credentials, cleartext, discovery privacy FR-NFR-08) and contradicts the ADR-0006 post-1.0 remote schedule (§1.3) unless the owner reprioritises |
| D-06 | Android Recycle Bin mechanism | MediaStore trash (API 30+) for media files, with SAF permanent-delete-plus-confirmation elsewhere until WS2/WS4 advise; bin entry shows unavailable pre-API-30 (FR-MOB-07) | **OWNER DECISION** | (a) App-private bin dir (e.g. `<volume>/.SOVERA-Trash` via SAF): all file types, pre-API-30 works, but invisible to system gallery, needs free-space accounting, and diverges from the OS bin; (b) ship no bin on Android (entry absent) | High: (a) changes delete semantics for every SAF operation, retention/cleanup policy, and cross-app visibility; (b) removes a spec item but is the honest fallback if WS4 finds MediaStore consent flows unworkable for this product |
| D-07 | Android "main storage" root | Primary external volume root via persisted SAF tree; app-owned external files dir is only the no-grant fallback landing (FR-MOB-02) | DEFAULT | Keep today's app-owned dir as "main storage" | Medium: keeping the app-owned dir mislabels the entry (FR-GEN-03 violation) and makes Downloads/per-app entries incoherent; adopting the default changes the first-run picker seed (FR-PERM-08) |
| D-08 | "Recent" / "new files" source | Android Library: MediaStore date-added across collections (FR-LIB-06). Desktop: bounded recent-modified scan of user folders (FR-DSK-12) unless WS2 prefers persisted open-history | **OWNER DECISION** (source semantics) | (a) SOVERA open-history only (persisted in store): privacy-clean, but misses files never opened in SOVERA; (b) OS recent-documents providers where they exist | Medium: (a) needs a write path on every open/preview (store writes from GUI — today the GUI never writes bookmarks either, GAP-04) and changes what "Recent" promises on both platforms |
| D-09 | Existing desktop "Recent" sidebar entry | Treated as broken (opens `<root>/Recent`, §1.1) and replaced by FR-DSK-12's service, not preserved | DEFAULT | Keep name, repoint resolver only | Low: only the retained fake would violate FR-GEN-01 |
| D-10 | "Partitions" (desktop Home) | Mounted volumes/drives list from OS enumeration (FR-DSK-02), each opening its root | DEFAULT | Raw partition-table view (disk utility) | Medium: raw partitions imply formatting/resizing — explicitly out of scope (§10); a disk-utility surface would be a separate product decision |
| D-11 | Launch surfaces | Desktop launches on Home; Android launches on the Local tab (FR-DSK-01, FR-MOB-01) | DEFAULT | Android launches on Library; desktop restores last directory | Low: one persisted preference either way |
| D-12 | Responsive thresholds | phone < 600 dp, tablet 600–1024 dp, desktop ≥ 1024 dp (host face may widen desktop class — FR-RESP-01) | DEFAULT (WS3 may revise numbers; §6 behaviours are normative) | Host-binary-only classes (today's model) | Low–medium: thresholds are one constant; but host-only selection cannot satisfy FR-RESP-06 (narrowed desktop windows) |
| D-13 | "Documents" asymmetry | Desktop Documents = user folder (FR-DSK-07); Android Library Documents = media-index collection (FR-LIB-05) | DEFAULT | Android Documents = `Documents/` folder via SAF only | Medium: folder-only loses Downloads-collection documents and files in app dirs; WS4 to confirm collection completeness |
| D-14 | Desktop bin list/restore mechanism | Entry opens bin listing if WS2 extends the backend with bin enumeration, else an open-OS-file-manager handoff; Restore/Empty are Shoulds either way (FR-DSK-13) | **OWNER DECISION** (accept handoff vs require native list/restore) | (a) Require native list+restore+empty in Slice 1; (b) handoff acceptable indefinitely | Medium: (a) pulls `trash` crate listing APIs (platform-varied) into Slice 1's critical path; (b) keeps Slice 1 on schedule with a labelled handoff |

Genuine owner decisions requiring input before their slices start:
**D-02, D-03, D-04, D-05, D-06, D-08, D-14** (7 items). Everything
else proceeds on the adopted defaults above.

## 10. Out of scope and phased rollout

### 10.1 Out of scope

- Partition editing, formatting, mounting/unmounting OS volumes, and
  `MANAGE_EXTERNAL_STORAGE` all-files mode (§5.2 note).
- LAN neighbour discovery and any SMB/NFS/FTP/SFTP/WebDAV client
  backend, pending D-05(a) (also post-1.0 per ADR-0006, §1.3).
- Cloud storage backends and cloud media providers beyond what SAF
  DocumentsProviders already expose through a user pick (FR-NET-05).
- Accessing other apps' internal storage (`/data/data/<pkg>`) or
  bypassing Android platform restrictions by raw paths (FR-PERM-04/05).
- Writing to system directories (FR-PERM-07 is enforcement, not a
  feature to enable writes).
- Launching apps from the Apps list (D-04 alternative (a)), unless the
  owner directs it.
- CI architecture coverage (owner spec §6) — Workstream 5 owns it;
  this contract only defines which evidence CI must produce (§8.9).
- iOS or any third mobile host: the faces in scope are the desktop
  host and the Android host (§1.1–1.2).

### 10.2 Phased slices (dependency order)

Each slice exits only when its listed acceptance criteria pass at
their stated evidence class (§8.9). Slices 0–2 are the MVP core;
3–6 layer on the same resolver/navigation machinery.

| Slice | Contents | Depends on | Exit criteria |
|---|---|---|---|
| **0 — Foundations** | Central resolver (FR-GEN-02) with stubbed platform roots; retire bare-name section joins (GAP-01); bookmarks-from-store wiring (FR-DSK-14); per-surface stacks (FR-NAV-04); navigation/error-state contracts (FR-NAV-05…08); i18n break-glass batch 1 (Appendix B labels for Home/sections/tabs); Config loading into GUI (GAP-14) | — | AC-NAV-01…05, 07, 08; AC-DSK-03, 04, 09, 12; AC-NFR-05 (batch 1), AC-NFR-06, 07 `[CI]` |
| **1 — Desktop Home MVP** | Home landing (FR-DSK-01); Partitions via OS enumeration (FR-DSK-02); XDG/user folders (FR-DSK-03, 06…11); Quick Access real (FR-DSK-04); Recent via bounded scan (FR-DSK-12); Trash entry + config-honouring deletes (FR-DSK-13, AC-DSK-08); desktop responsive behaviours (FR-RESP-04…06) | Slice 0; D-08, D-14 input | AC-DSK-01, 02, 05, 06, 08…11; AC-RESP-01, 02, 04, 05 `[CI]` (+ AC-DSK-07/11 device evidence per OS) |
| **2 — Android Local MVP** | Local tab + landing (FR-MOB-01); primary storage via seeded SAF tree (FR-MOB-02, D-07); Downloads (FR-MOB-04); secondary volumes (FR-MOB-08); per-root grant UX + revocation (FR-PERM-03, 06, 08…11); phone responsive behaviour (FR-RESP-02) | Slice 0; WS4 picker-seeding design | AC-MOB-01, 02, 04, 08, 09; AC-PERM-01…06; AC-NAV-06 `[DEVICE]` half |
| **3 — Android Library MVP** | Library tab (FR-LIB-01…06) over MediaStore with paging (FR-NFR-02/03), per-category permission degradation, i18n batch 2 | Slice 2 (tab shell, grant UX); D-08, D-13 input | AC-LIB-01…07; AC-NFR-02 `[CI]`, AC-LIB-04/05 `[DEVICE]` |
| **4 — App storage & System** | Dual-app browsing (FR-MOB-03, FR-PERM-04/05); Apps list (FR-MOB-06); read-only System (FR-MOB-05, FR-PERM-07); tablet two-pane behaviour (FR-RESP-03) | Slice 2; **D-02, D-03, D-04 input**; WS4 Android/data verification | AC-MOB-03, 05, 06, 10; AC-PERM-07; AC-RESP-03, 06 |
| **5 — Recycle Bin everywhere** | Android MediaStore trash + restore (FR-MOB-07); desktop native bin list/restore/empty if D-14(a), else hardened handoff; Slice-5 i18n labels (Appendix B) | Slices 1–3; **D-06, D-14 input**; WS4 trash-flow verification | AC-MOB-07; AC-DSK-07 `[DEVICE]` |
| **6 — Network surface** | Saved locations CRUD-lite (FR-NET-02); mounted-remote listing incl. archives (FR-NET-03/04); Android DocumentsProvider network roots (FR-NET-05); desktop Network section (FR-DSK-05) | Slices 1–2; **D-05 input** only if discovery (a) is chosen — discovery itself would be a further slice 7 with its own backend requirements | AC-NET-01…06; AC-NFR-08 |

## Appendix A — Traceability (requirement → acceptance)

| Requirements | Acceptance criteria |
|---|---|
| FR-NAV-01…10 | AC-NAV-01…08 |
| FR-GEN-01…03 | AC-DSK-09 (01); AC-DSK-03/10 (02); AC-NET-01, AC-MOB-07 (03) |
| FR-DSK-01…14 | AC-DSK-01…12 (14→AC-DSK-04/12; 13→AC-DSK-07/08) |
| FR-MOB-01…08 | AC-MOB-01…10 (03→AC-MOB-03/10; 07→AC-MOB-07) |
| FR-LIB-01…06 | AC-LIB-01…07 |
| FR-NET-01…05 | AC-NET-01…06; AC-DSK-05 |
| FR-PERM-01…12 | AC-PERM-01…08; AC-DSK-08 (12); AC-MOB-02 (08…10) |
| FR-RESP-01…07 | AC-RESP-01…06 |
| FR-NFR-01…09 | AC-NFR-01…08 (01→AC-NFR-01; 02/03→AC-NFR-01/02 + AC-LIB-03; 04/05→AC-NFR-03/04; 06→AC-NFR-05; 07→AC-NFR-06/07; 08→AC-NFR-08 + AC-PERM-06; 09→AC-MOB-07, AC-NET-06) |

Requirement count: FR-NAV 10 + FR-GEN 3 + FR-DSK 14 + FR-MOB 8 +
FR-LIB 6 + FR-NET 5 + FR-PERM 12 + FR-RESP 7 + FR-NFR 9 = **74
requirements**. Acceptance criteria: AC-NAV 8 + AC-DSK 12 + AC-MOB 10 +
AC-LIB 7 + AC-NET 6 + AC-PERM 8 + AC-RESP 6 + AC-NFR 8 = **65
criteria**. Decision-log items: **14** (D-01…D-14), of which **7**
require owner input (D-02, D-03, D-04, D-05, D-06, D-08, D-14).

## Appendix B — i18n impact estimate (FR-NFR-06)

New `@tr` msgids required by §§4–7 (existing reusable msgids —
`Desktop`, `Downloads`, `Documents`, `Recent`, `QUICK ACCESS`,
`BOOKMARKS`, `This folder is empty`, `Choose a folder` — are not
counted):

| # | New msgid | First slice |
|---|---|---|
| 1 | `Home` | 0 |
| 2 | `Partitions` | 1 |
| 3 | `Pictures` | 1 |
| 4 | `Music` | 1 |
| 5 | `Videos` | 1 |
| 6 | `Network` | 1 |
| 7 | `Recycle Bin` | 1 |
| 8 | `Local` | 2 |
| 9 | `Library` | 3 |
| 10 | `New files` | 3 |
| 11 | `Apps` | 4 |
| 12 | `System` | 4 |
| 13 | `App storage` | 4 |
| 14 | `Internal storage` | 2 |
| 15 | `Secondary storage` | 2 |
| 16 | `Permission needed` | 0 |
| 17 | `Grant access` | 0 |
| 18 | `Access denied` | 0 |
| 19 | `Location not found` | 0 |
| 20 | `Unavailable` | 0 |
| 21 | `Retry` | 0 |
| 22 | `No saved network locations` | 1 |
| 23 | `No network locations found` | 1 |
| 24 | `Showing first {} items` | 0 |
| 25 | `Read-only` | 4 |
| 26 | `Recycle Bin is empty` | 5 |
| 27 | `Restore` | 5 |
| 28 | `Empty Recycle Bin` | 5 |

MVP slices 0–4 need items 1–25 (**25 new msgids**, as estimated in
FR-NFR-06); Slice 5 adds items 26–28 (ceiling **28**); Slice 6 adds
none (its empty-state labels land with the Network section in
Slice 1). Impact per msgid: 1 entry in each of 6 catalogues (en +
de/fr/es/zh-CN translations + pseudo regeneration) = 150 catalogue
entries at 25 msgids (168 at the 28-msgid ceiling), and 100 human
translations (112 at ceiling). Each batch lands as one break-glass entry
(or a few, per batch) in `docs/i18n-strings.md` following the
msgid-73/74 precedent (`:25-50`); Rust-side status literals for the
new states count against the 341 `gui/app/src` ceiling
(`:209-213`) and are the likeliest source of a further recorded raise.

## Appendix C — Sources

Code evidence is cited inline as `path:line` throughout; the claims
in §1 were verified against the working tree on 2026-12-11.

Platform facts (fetched from official Android documentation,
2026-12-11):

- Android storage overview — app-specific vs shared storage, scoped
  storage on API 29+, purpose-based access on API 30+,
  `MANAGE_EXTERNAL_STORAGE` as special all-files access, SAF for
  shared documents/files: <https://developer.android.com/training/data-storage>
- `MediaStore` reference — `createTrashRequest` (user-consent trash
  intent), `QUERY_ARG_MATCH_TRASHED`, volume names
  (`VOLUME_EXTERNAL_PRIMARY`, `getExternalVolumeNames`):
  <https://developer.android.com/reference/android/provider/MediaStore>

Per-API/OEM verification of the `Android/data` picker behaviour
(FR-PERM-04), granular media-permission gating (FR-PERM-03 table),
and MediaStore trash consent flows (D-06) is assigned to Workstream 4
(`04-android-saf-design.md`), which must confirm or amend those rows
with device evidence before Slices 2–5 exit.
