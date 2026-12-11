---
date: 2026-12-11
category: episodes
tags: [audit, android]
status: draft
---

# SOVERA Android app shell and Rust bridge surface — audit (workstream 8)

## Scope and method

Static review only: no Gradle builds, no emulator or device runs, no Cargo
commands, per the orchestrator constraints
(`docs/audits/2026-12-11/00-orchestrator-plan-and-log.md:15-26`). No
`secrets/` contents, keystores, or `.env` files were read; signing material
was assessed only by how the build scripts reference it, and gitignore
coverage was confirmed with `git check-ignore` on synthetic paths.

Files read in full:

- `android/build.gradle.kts` (12 lines), `android/settings.gradle.kts`,
  `android/gradle.properties`, `android/gradle/wrapper/gradle-wrapper.properties`,
  `android/app/build.gradle.kts` (118 lines), `android/.gitignore`,
  `android/README.md`.
- `android/app/src/main/AndroidManifest.xml` and all of `android/app/src/main/res/`
  (strings, themes, adaptive-icon XML, drawable; PNG launcher dimensions checked
  with `file(1)`, not visually inspected).
- `android/app/src/main/java/com/exapps/sovera/SoveraBridge.java` (102 lines),
  `SafBridge.java` (688 lines), `A11yBridge.java` (85 lines).
- `gui/android/Cargo.toml` (manifest only, per scope) and
  `crates/sovera-vfs/src/saf.rs` (complete, 1,663 lines including tests).
- `docs/m6-a11y-matrix.md`, the SAF-8 rows of `docs/m4-security.md`, root
  `Cargo.toml` profile/version lines, and `git log` for `android/`,
  `gui/android/`, and `saf.rs` (heavy fix churn confirmed: 25+ Android commits,
  including 8769ef5 "first-interaction SAF picker, grant restore", e743b9b
  "canonical Ready status", c527f53 launcher density fix).

Limited contract traces (not full audits; gui/native and gui/android internals
belong to workstream 3): `gui/native/src/android/jni.rs` list/open adapters,
`gui/android/src/seams.rs` capability helpers, `gui/android/src/lib.rs`
lifecycle calls (resume reconcile, dispose on exit). Where a finding rests on
a trace, the in-scope evidence is cited first.

Android platform facts were verified against official sources and are cited
inline: Google Play target-API policy (support.google.com), Android Developers
reference via Context7 (`/websites/developer_android`): `ContentResolver`
persistable-permission semantics, `DocumentsContract.Document.COLUMN_LAST_MODIFIED`
units, `ParcelFileDescriptor.detachFd()` ownership, and
`ActivityResultRegistry.register` `@MainThread` status. `websearch` failed
(HTTP 402); verify-by-fetch/Context7 was used instead.

## Permission and manifest inventory

`android/app/src/main/AndroidManifest.xml` declares **no `<uses-permission>`
elements at all** (verified by grep). There is no INTERNET, no storage
permission, and no runtime-permission surface in the shell; file access is
exclusively through user-granted SAF URI permissions. Inventory:

| Element | Value | Lines |
|---|---|---|
| `uses-permission` | *none declared* | whole file |
| `uses-feature` | `android.hardware.touchscreen`, `required=false` | `AndroidManifest.xml:5` |
| `allowBackup` | `false` | `AndroidManifest.xml:8` |
| `extractNativeLibs` | `false` | `AndroidManifest.xml:9` |
| `icon` / `label` / `theme` | `@mipmap/ic_launcher` / `@string/app_name` / `@style/SoveraTheme` | `AndroidManifest.xml:10-13` |
| `supportsRtl` | `true` | `AndroidManifest.xml:12` |
| `useEmbeddedDex` | `true` | `AndroidManifest.xml:14` |
| Activity | `android.app.NativeActivity` (framework, no subclass) | `AndroidManifest.xml:21` |
| `exported` | `true` (explicit, required for launcher at targetSdk ≥ 31) | `AndroidManifest.xml:23` |
| `launchMode` | `singleTask` | `AndroidManifest.xml:24` |
| `configChanges` | `orientation\|screenSize\|screenLayout\|smallestScreenSize\|keyboard\|keyboardHidden\|navigation\|density\|uiMode` | `AndroidManifest.xml:22` |
| `windowSoftInputMode` | `adjustResize` | `AndroidManifest.xml:25` |
| Intent filter | `MAIN` / `LAUNCHER` only | `AndroidManifest.xml:27-30` |
| Meta-data | `android.app.lib_name = sovera_android` (matches `gui/android/Cargo.toml:14`) | `AndroidManifest.xml:33-35` |

Absent by design: services, receivers, providers, `<queries>`,
`networkSecurityConfig`, `usesCleartextTraffic`, `fullBackupContent` /
`dataExtractionRules`, `roundIcon`. With `allowBackup="false"` backup rules are
moot. No cleartext posture is stated explicitly; the shell declares no INTERNET
permission and no network code in scope, so exposure today is nil, but the
posture is implicit rather than declared (LOW-3).

Caveat: this is the authored manifest. AndroidX dependencies can contribute
merged components (for example a startup provider); the merged manifest was
not verified because no build was run (see "Not verified").

SDK levels (`android/app/build.gradle.kts:21,26-27`): `compileSdk = 35`,
`minSdk = 26`, `targetSdk = 35`, `ndkVersion = "30.0.16248370"`. AGP 8.7.0
(`android/build.gradle.kts:7`), Gradle 8.9 wrapper
(`android/gradle/wrapper/gradle-wrapper.properties:3`), Java 17 source level
(`android/app/build.gradle.kts:104-107`). The minSdk 26 claim is consistent
everywhere it appears, including `android/README.md:24`.

## Findings

Severity counts: **Critical 0, High 5, Medium 9, Low 10.**

### High

**HIGH-1 — Release builds silently fall back to debug signing; decoded keystore
is written into the build directory.**
`android/app/build.gradle.kts:87-91` assigns `signingConfigs.getByName("debug")`
whenever any of the four signing environment variables is missing, with no
warning. A "release" APK produced by a misconfigured CI run is therefore
signed with the per-machine Android debug key: it cannot be updated by a
later correctly-signed build (different signing certificate), and Play upload
will reject or misattribute it. The behaviour is documented as intentional
(`android/README.md:73-75`), which makes it a process risk rather than a coding
slip: silence is the defect. Compounding this, `android/app/build.gradle.kts:62-66`
decodes `ANDROID_KEYSTORE_BASE64` to `layout.buildDirectory/release-keystore.jks`
with default file permissions and never deletes it; `android/.gitignore:4,12-14`
keeps it out of git, but build-directory artifacts and caches in CI were not
verified. No keystore was read for this audit; the reference pattern alone is
the finding. Fix direction: fail the release assembly when signing inputs are
absent outside an explicit `allowUnsignedRelease` opt-in; write any decoded
keystore outside the workspace with restrictive permissions and remove it in a
`finally`-style task.

**HIGH-2 — `targetSdk = 35` is no longer submittable to Google Play.**
`android/app/build.gradle.kts:27`. Google Play's target-API policy states that
from 31 August 2026 new apps and app updates must target Android 16 (API 36)
or higher, with extensions only to 1 November 2026 (official Play Console
help, "Target API level requirements for Google Play apps", fetched for this
audit). At the audit date (11 December 2026) the extension window has also
closed. This is a store-submission blocker, not a runtime defect; it also
forces an AGP/Gradle bump (AGP 8.7.0 is the compileSdk 35 generation), which
should be scheduled together with HIGH-3 and LOW-2.

**HIGH-3 — `versionCode` is permanently 1.**
`android/app/build.gradle.kts:28`, while `versionName` tracks the workspace
version (`:29`, `Cargo.toml:42` currently `0.1.0-alpha.5`). Every release —
alpha.4, alpha.5, and any future Play bundle — carries versionCode 1. Play
rejects duplicate versionCodes for successive bundles, and ABI-split updates
cannot be distinguished. Sideloaded alphas with equal versionCode replace in
place, which has masked this so far. Derive versionCode deterministically
(monotonic counter or workspace-version encoding) before any store submission.

**HIGH-4 — SAF picker results can be lost when the process dies while the
system picker is in front.**
`SafBridge` uses a standalone `ActivityResultRegistry` subclass instance
(`SafBridge.java:115,307-338`) driven by a framework `ResultFragment`
(`SafBridge.java:114,262-275`) added with `commitAllowingStateLoss()`
(`SafBridge.java:138-139`). Static evidence: there is no saved-state wiring
anywhere in the file (grep for `onSaveInstanceState`/`SavedState` — no
matches), the registry is never obtained from or registered with the host
Activity's saved-state machinery, and a FragmentManager-restored fragment
instance would have `owner == null` because `bind()` is only called on the
instance constructed in `init()` (`SafBridge.java:116,263-267`); the result
sink then silently drops the result (`SafBridge.java:270-274`). The AndroidX
contract is that registration normally survives process death only through
the Activity-owned registry's saved-state provider; a hand-rolled registry
has no such path. The picker activity is foreground system UI while the app
process is backgrounded — exactly the system-kill scenario — and the recent
commit history (8769ef5 first-interaction picker, c04a2aa, d946db7, ceaa63b)
shows this seam is the most-churned surface in the tree. Consequence on
restore: the user picks a folder, returns, and nothing happens; the persisted
grant exists at system level but Rust is never told. Exact on-device outcome
is listed under "Not verified"; the absence of any restoration path is static
fact.

**HIGH-5 — SAF path resolution selects documents by display name, which is
not a unique key.**
`crates/sovera-vfs/src/saf.rs:451-464` resolves each `!`-separated path
component with `children.into_iter().find(|child| child.name == name)`
(`saf.rs:456-459`); the same pattern recurs in `child_at`
(`saf.rs:475-485`) and recursive `create_dir` (`saf.rs:593-596`). SAF
providers (Drive, USB bridges, media providers) may legitimately return
duplicate display names in one directory — display name is presentation data,
not identity, unlike a POSIX directory entry. With duplicates, open-for-write
truncates, rename renames, and delete deletes whichever row comes first,
which may be the wrong document. Rust correctly authorises URIs by subtree
(`saf.rs:352-370,796-810`), but the name-based descent can still land on a
sibling with the same name. This is the audit's principal data-integrity risk
in the bridge contract. Mitigation direction: carry document IDs (or URIs)
in the path encoding once resolved, and treat name-only resolution as a
legacy fallback that refuses ambiguous matches.

### Medium

**MEDIUM-1 — Picker launches are inconsistently thread-posted and silently
dropped.** `requestTree()` (no-arg) documents main-thread confinement through
the result Fragment and posts via `runOnUiThread`, returning `false` when no
launcher exists (`SafBridge.java:174-207`). Its siblings do neither:
`requestOpen` (`SafBridge.java:161-165`), `requestTree(Uri)`
(`SafBridge.java:168-172`), and `requestCreate` (`SafBridge.java:210-214`)
launch directly on the caller's thread and silently do nothing when the
launcher is null. AndroidX `ActivityResultRegistry.register` is `@MainThread`
(official reference, verified), and the file's own comment records that
Fragment state is main-thread confined (`SafBridge.java:184-191`) — the
no-arg overload was fixed for this; the other three were not. Registration is
itself posted asynchronously in `init()` while `initialised` is set
synchronously (`SafBridge.java:125-142`), so early requests hit the silent-drop
path with no error callback to Rust.

**MEDIUM-2 — Restored grants lose their write capability; capabilities are a
single global envelope, not per-root.** `reconcilePermissions()` copies only
URI strings from `getPersistedUriPermissions()` (`SafBridge.java:220-229`),
discarding each `UriPermission`'s read/write bits, and the JNI signature
`nativeOnSafPermissions(String[])` (`SafBridge.java:347`) has nowhere to put
them. Contract trace (workstream 3 territory, `gui/android/src/seams.rs:212-221`):
restored capabilities hard-code `write = false` because the bits never arrive,
so after process death a persisted read+write tree restores as read-only at
the Rust layer (`SafBackend::require_write`, `saf.rs:526-534`) even though
Java would happily re-check the live grant. Roots also share one `SafCaps`
envelope (`saf.rs:195-202,301-305`) merged by union, so one read-only and one
writable root cannot be represented faithfully.

**MEDIUM-3 — `modified` timestamp unit mismatch: Java milliseconds, Rust
seconds.** `SafBridge.list()` emits `cursor.getLong(COLUMN_LAST_MODIFIED)`
verbatim (`SafBridge.java:438-439`). The official `DocumentsContract.Document`
reference defines that column as milliseconds since the epoch (verified via
Context7). The Rust contract documents Unix seconds twice (`saf.rs:49-50` wire
format, `saf.rs:166-167` field doc; `Entry.modified` likewise,
`crates/sovera-vfs/src/entry.rs:48-49`), and the JNI adapter trace
(`gui/native/src/android/jni.rs:414-418`, workstream 3) passes the value
through unconverted. Displayed dates will be wrong by three orders of
magnitude, and the `Compare` conflict policy (`saf.rs:675-680`) comparing a
SAF entry against local-backend entries will misjudge equality. One-line fix
at the Java or adapter boundary, plus a contract test with a known timestamp.

**MEDIUM-4 — Persisted grants are never released, and persist failure is
masked as success.** No call to `releasePersistableUriPermission` exists
anywhere in the repository (grep: zero matches). Grants therefore accumulate
until the system refuses further takes; revocation has no counterpart, against
the project's own SAF-8 requirement ("grants validated, reconciled on resume,
revocable", `docs/m4-security.md:17,51`). Worse, `deliver()` catches the
`SecurityException` from `takePersistableUriPermission`, reports a failure
hint, and still delivers `RESULT_OK` with the live flags
(`SafBridge.java:252-258`): Rust registers a root it believes is persisted
that in fact dies with the activity. The system enforces a finite persisted-
grant budget per app (official `ContentResolver` reference confirms only
persistable-flagged grants may be taken and describes release semantics);
this code has no accounting for either.

**MEDIUM-5 — Mutating operations demand READ+WRITE as a bundle.**
The no-argument `requirePermission` requires both flags
(`SafBridge.java:599-602`) and is used by `delete`, `create`, `rename`, and
both sides of `copy` (`SafBridge.java:474,489,515,533-534`), while `open`
correctly checks the single needed flag (`SafBridge.java:364-366`). A
write-only grant — legitimate for `ACTION_CREATE_DOCUMENT` results — fails
every mutation. A second, unverified sub-risk: checks run against child
document URIs built by `buildDocumentUriUsingTree` (`SafBridge.java:433-434`),
whereas the persisted grant may live on the tree URI; whether
`checkUriPermission` honours tree-descendant coverage is provider/device
behaviour that static review cannot settle (see "Not verified").

**MEDIUM-6 — One-shot attach guards can strand bridges on a stale Activity.**
Three independent guards refuse re-attachment: `SoveraBridge.attached`
(`SoveraBridge.java:42-51`), `SafBridge.initialised`
(`SafBridge.java:108-111`), and `A11yBridge.injected`
(`A11yBridge.java:41,49-52`). All three are static and survive Activity
replacement within a process. If the Activity instance changes without
`dispose()` running first — dispose is called on graceful `android_main` exit
(trace: `gui/android/src/lib.rs:86-88`), but process death, a missed exit
path, or a configuration recreation outside `configChanges`
(`AndroidManifest.xml:22`, notably `fontScale`, which matters precisely to
low-vision/TalkBack users) breaks the assumption — the new Activity is
silently ignored and SAF/a11y/default-root calls keep targeting the destroyed
instance (`SoveraBridge.defaultRootPath`, `SoveraBridge.java:80-91`). Guards
should key on Activity identity and rebind (or dispose-then-init) on change.

**MEDIUM-7 — Dispose/destroy path races and can throw off the main thread.**
`SafBridge.dispose()` nulls fields immediately (`SafBridge.java:146-158`) but
destruction of the lifecycle is posted asynchronously
(`SafBridge.java:291-299`); re-initialisation in between adds a second
same-tag fragment (`SafBridge.java:73,138-139`) without removing the old one.
The `activity == null` branch of `BridgeLifecycleOwner.destroy()` calls
`LifecycleRegistry.setCurrentState` directly (`SafBridge.java:296-298`),
which enforces main-thread access — `dispose()` is reachable from the native
thread via `SoveraBridge.dispose()` (`SoveraBridge.java:54-60`), so this
branch is a crash path, not a fallback.

**MEDIUM-8 — A11yBridge fails silently; TalkBack sign-off remains open (as
the matrix honestly states).** If the root view already has an accessibility
delegate, `attach()` returns without injection, logging, or any signal to
Rust (`A11yBridge.java:39-52`); the one-shot `injected` guard then also blocks
retry after recreation unless `reset()` was called (see MEDIUM-6). The code
is consistent with `docs/m6-a11y-matrix.md` — no `announceForAccessibility`
use (`A11yBridge.java:13-16`), live regions only via the AccessKit adapter —
and the matrix itself records TalkBack two-device journeys as **OPEN** with
no device evidence (`docs/m6-a11y-matrix.md:30-32,41-51,92-94`). The finding
is therefore narrower than a matrix defect: the *failure mode* of the bridge
is silent, so a TalkBack user whose delegate pre-exists gets an empty
NativeActivity surface with no diagnostic anywhere. A log line (no user data)
and a retry/fallback path are warranted.

**MEDIUM-9 — Success semantics discard returned URIs and byte counts.**
`saf.rs` discards the URI returned by rename (`saf.rs:639-642`, parent
resolution result deliberately unused at `:637`) and by create
(`saf.rs:400-404`), yet `SafBridge.rename/create` return the provider's
(possibly auto-adjusted) URI (`SafBridge.java:504,517-521`). If a provider
renames `x.txt` to `x (1).txt` on conflict, subsequent name-based resolution
(HIGH-5) desynchronises. `copy_file` returns the *source entry's size* as
bytes copied regardless of what the provider wrote (`saf.rs:697-705`), and
Java `copy()` leaves a partial target document in place when streaming fails
mid-copy (`SafBridge.java:545-556`, no cleanup delete).

### Low

**LOW-1 — Deprecated dispatch path.** Pickers ride on
`android.app.Fragment` (deprecated since API 28) and
`Fragment.startActivityForResult` (`SafBridge.java:7,262,324`) beneath the
Activity Result API façade. Works at API 35; sits on a shrinking platform
surface.

**LOW-2 — Repository and dependency hygiene.** `settings.gradle.kts:12` sets
`PREFER_PROJECT` (deliberately, per its comment) and repositories are declared
twice (`settings.gradle.kts:2-16`, `android/app/build.gradle.kts:7-10`), so
project-level injection can silently widen resolution. All repositories are
https-only `google()`/`mavenCentral()`/`gradlePluginPortal()` — no http, no
jitpack, no flatDir (verified by grep) — and the three AndroidX dependencies
are exact-pinned (`android/app/build.gradle.kts:115-117`). Missing: a version
catalogue, Gradle dependency verification metadata, and a lockfile. This
should be revisited together with the AGP bump required by HIGH-2.

**LOW-3 — Cleartext/backup posture is implicit.** No
`networkSecurityConfig`, `usesCleartextTraffic`, or `dataExtractionRules`
anywhere. Current exposure is nil (no INTERNET permission, no network code in
scope), but the posture depends on defaults and future dependencies rather
than a declaration. Prefer explicit `android:usesCleartextTraffic="false"`
plus a deny-all network security config as defence in depth.

**LOW-4 — `workspaceVersion()` is fragile and fails silently.**
`android/app/build.gradle.kts:13-17` takes the *first* `version = "…"` match
in the root `Cargo.toml` and falls back to `"0.0.0"`. It works today only
because the sole match is the workspace version (`Cargo.toml:42`, verified by
grep). Anchor the regex to `[workspace.package]` and fail configuration on no
match.

**LOW-5 — Launcher and theme completeness.** Density PNGs are correct
(mdpi 48² … xxxhdpi 192² legacy; 108dp foreground/background sets — verified
with `file(1)`), and the anydpi-v26 adaptive icon exists
(`res/mipmap-anydpi-v26/ic_launcher.xml`). Gaps: no `android:roundIcon`, no
API-33 `<monochrome>` themed-icon element, and
`res/drawable/ic_launcher_foreground.xml` (a blue oval) is referenced by
nothing (grep-verified dead resource). The theme is light-only
(`res/values/themes.xml:4-8`, `windowLightStatusBar=true`), so dark-mode
devices get a light window flash behind the Slint surface.

**LOW-6 — Virtual-document handling disagrees across the bridge and leaks.**
Rust rejects virtual documents before `open` (`saf.rs:487-500`, test
`saf.rs:1649-1662`), yet Java implements a typed-descriptor path for them
(`SafBridge.java:370-378`) and never closes the `AssetFileDescriptor` after
`detachFd()` (`SafBridge.java:385`). `detachFd()` transfers ownership to the
caller (official reference, verified), so the fd itself is safe; the AFD
wrapper leaks until GC, and the layer disagreement should be resolved
deliberately (either support virtual reads in Rust via streams, or delete
the Java path).

**LOW-7 — `saf.rs` contract table has drifted from the Java implementation.**
The table claims `persist` takes READ|WRITE always (`saf.rs:41`) — Java
persists only granted flags (`SafBridge.java:456-465`, strictly better) — and
that `create` passes "the caller's MIME type" (`saf.rs:43`) — Java's signature
has no MIME parameter and uses `*/*` for files (`SafBridge.java:487-493`).
The table is the contract a future maintainer will code against; correct it.

**LOW-8 — Wrapper timeout and split-output documentation drift.**
`networkTimeout=10000` (`gradle-wrapper.properties:4`) risks flaky wrapper
downloads on slow CI links (`validateDistributionUrl=true` at `:5` is good).
ABI splits are enabled with no universal APK
(`android/app/build.gradle.kts:32-39`), so sideload users must choose a split;
`android/README.md:52-53` still names singular `app-debug.apk`/`app-release.apk`
outputs. The committed wrapper JAR's SHA-256 matches the README claim
(verified: `49849512…484f17`).

**LOW-9 — Null-activity dereferences escape the documented error envelopes.**
Rust→Java entry points dereference the static `activity` without a null check
(`SafBridge.java:588,592` via `grantedFlags`, reached before the try blocks in
`open`/`list` at `:364-366,403-405`), and `Registry.onLaunch` dereferences a
possibly-null fragment (`SafBridge.java:324`). Pre-init/post-dispose calls
surface as `NullPointerException` rather than the typed SAF errors the
contract promises (`saf.rs:47-54`); the Rust adapter maps throwables
coarsely, so impact is error-kind distortion rather than a crash — still
worth a guard at the boundary.

**LOW-10 — JNI surface hygiene.** The three `native…` callbacks are public
static (`SafBridge.java:344-349`, `SoveraBridge.java:98-101`,
`A11yBridge.java:61-64`) — callable by any in-process Java, which matters
little in a single-process app but should be package-private on principle.
`System.loadLibrary("sovera_android")` is duplicated in all three classes
(`SoveraBridge.java:25`, `SafBridge.java:54`, `A11yBridge.java:21`); harmless
but invites initialisation-order confusion. No `UnsatisfiedLinkError` handling
exists on the Java side; mapping is delegated to Rust (workstream 3). In
`gui/android/Cargo.toml:21` the `slint` dependency is an unpinned range
(`"1.19"`) beside an exact-pinned `accesskit = "=0.25.2"` (`:24`); the
documented `--locked` CI build (`android/README.md:43`) currently mitigates
this. `A11yBridge.markLiveRegion` (`A11yBridge.java:71-78`) is dead code
(grep-verified, zero callers) that invites exactly the announcement misuse its
own class comment forbids.

Release-configuration note (context for LOW items): `isMinifyEnabled = false`
(`android/app/build.gradle.kts:79`) with no `shrinkResources`. R8 is currently
protective by accident — enabling it later without keep rules for the JNI
class names Rust looks up (`com.exapps.sovera.*`) would break the bridge.
`isDebuggable` is set only on the debug type (`:76`); release debuggability
defaults correctly.

## Positive controls

Worth keeping, explicitly:

- **Zero permissions.** No `<uses-permission>` at all; file access is purely
  grant-based SAF. This is the strongest possible Play data-safety posture for
  a file manager shell.
- `allowBackup="false"` and `extractNativeLibs="false"`
  (`AndroidManifest.xml:8-9`); explicit `android:exported="true"` only where
  required (`:23`); touchscreen not required (`:5`) for keyboard/TV-class use.
- SAF discipline in Java: only `content://` URIs accepted
  (`SafBridge.java:569-578`); live grant re-checked per operation with
  read/write separated (`SafBridge.java:584-609`); only actually-granted flags
  persisted (`SafBridge.java:456-469`); cursors closed via try-with-resources
  (`SafBridge.java:417-449`); display names sanitised of control/directional
  characters (`SafBridge.java:641-657`); URIs never logged (class contract,
  `SafBridge.java:41-44`).
- Rust-side scoping: subtree allow-list by authority + document-id boundary
  (`saf.rs:352-370,796-810`), exact-root-only `persist_grant` (`saf.rs:410-431`),
  virtual documents rejected pre-open (`saf.rs:491-500`), detached fd wrapped
  once in `OwnedFd` with `FD_CLOEXEC` set (`saf.rs:271-291`), JNI calls on
  `spawn_blocking` (`saf.rs:434-448`), lock-poisoning surfaced as errors.
- Reconciliation actually wired: on init (`SafBridge.java:142`) and on every
  resume (trace: `gui/android/src/lib.rs:56-60`), with revoked roots falling
  back to the app-owned default root rather than `/` (trace:
  `gui/android/src/bridge.rs:491-529`).
- Supply-chain basics: https-only repositories, exact-pinned AndroidX
  versions, Jetifier off (`android/gradle.properties:6`), wrapper checksum
  verified against the README claim, `*.jks`/`*.keystore` gitignored at both
  levels (verified with `git check-ignore`), signing inputs environment-only
  in shape (the fallback behaviour is HIGH-1, the shape is right).
- Honest accessibility evidence: the M6 matrix refuses a TalkBack claim it
  cannot evidence (`docs/m6-a11y-matrix.md:41-51`) and the bridge avoids
  deprecated announcement APIs by design (`A11yBridge.java:13-16`).
- Release profile hygiene on the Rust side: thin LTO and symbol stripping
  (`Cargo.toml:100-103`); `publish = false` and cdylib-only crate type
  (`gui/android/Cargo.toml:9-16`); the `saf` feature enabled only where the
  backend is actually linked (`gui/android/Cargo.toml:29`).

## Not verified

Device/runtime items that static review cannot settle, including all TalkBack
claims:

- TalkBack journeys 1–7 on two physical devices, spoken announcements, focus
  return after dialogs — **OPEN** per `docs/m6-a11y-matrix.md:31,41-51`; a11y
  sign-off is explicitly not granted there. Whether the root-view delegate
  pre-exists on real devices (MEDIUM-8), and AccessKit adapter behaviour
  under TalkBack, Switch Access, and Voice Access, are unobserved.
- Empirical process-death behaviour of the picker (HIGH-4): whether AndroidX
  pending-result delivery partially rescues the standalone registry on some
  OEM builds.
- `checkUriPermission` semantics for tree-descendant document URIs per
  provider (MEDIUM-5); duplicate display names per provider (HIGH-5's
  likelihood, not its mechanism); provider `UnsupportedOperationException`
  behaviour from `createDocument`/`deleteDocument` on the devices that matter.
- Merged manifest contents contributed by AndroidX dependencies.
- 16 KB page-size alignment of the cargo-ndk `.so` on Android 15+ devices and
  behaviour under `extractNativeLibs="false"` zip alignment (CI/packaging,
  workstream 6 territory).
- CI artifact/cache exposure of the decoded keystore (HIGH-1).
- Rust-side JNI behaviour behind the Java surface (exception mapping, fd
  panic paths, callback marshalling deadlines) — workstream 3.
- `getExternalFilesDir(null)` existence/creation guarantees
  (`SoveraBridge.java:85-88`): whether the Rust side `create_dir_all`s before
  use.
- Foldable/tablet resize, dark-mode window behaviour (LOW-5), and font-scale
  recreation empirics (MEDIUM-6).

## Top-10 remediation list

Effort sense: S ≈ hours, M ≈ days, L ≈ more than a week including tests.

1. **Fail release assembly without signing inputs; never silently debug-sign;
   move decoded keystore out of the workspace, chmod 600, delete after use.**
   (`android/app/build.gradle.kts:62-91`) — M. Closes HIGH-1.
2. **Bump to compileSdk/targetSdk 36 with AGP 8.8+ and Gradle to match; derive
   versionCode monotonically.** (`android/app/build.gradle.kts:21,27-28`) — M.
   Closes HIGH-2/HIGH-3; schedule with item 9.
3. **Rebuild picker delivery on a process-death-surviving path:** host-owned
   `ActivityResultRegistry` (via a real ComponentActivity or a saved-state
   provider) or `registerForActivityResult` on a retained androidx Fragment;
   rebind restored fragments; add a kill-process-mid-picker device test.
   (`SafBridge.java:107-143,262-338`) — L. Closes HIGH-4, eases LOW-1.
4. **Stop resolving SAF paths by display name alone:** cache document IDs/URIs
   from listings, refuse ambiguous name matches, carry IDs in the path
   encoding. (`saf.rs:451-464`) — L. Closes HIGH-5, mitigates MEDIUM-9.
5. **Thread-post all four picker entry points and surface launch failure to
   Rust** (single `postToUi` helper; return result or callback error instead
   of silent drops). (`SafBridge.java:160-214`) — S. Closes MEDIUM-1.
6. **Wire persisted-grant bits end-to-end:** extend `nativeOnSafPermissions`
   payload with read/write flags, build per-root caps on restore, and add
   `releasePersistableUriPermission` on root removal plus accounting before
   the system cap; stop masking persist failure as `RESULT_OK`.
   (`SafBridge.java:220-258`) — M. Closes MEDIUM-2/MEDIUM-4.
7. **Fix the timestamp unit at the boundary and add a known-value contract
   test.** (`SafBridge.java:438-439`) — S. Closes MEDIUM-3.
8. **Split the READ|WRITE bundle:** per-operation required flags (write for
   mutations, read for reads), verified on a tree-grant device.
   (`SafBridge.java:599-602`) — S. Closes MEDIUM-5.
9. **Harden identity/lifecycle:** guards keyed on Activity instance with
   dispose-then-rebind; add `fontScale` to `configChanges`; make destroy
   main-thread-only and actually remove the fragment in `dispose()`.
   (`SoveraBridge.java:42-60`, `SafBridge.java:146-158,291-299`,
   `AndroidManifest.xml:22`) — M. Closes MEDIUM-6/MEDIUM-7.
10. **Make a11y failure observable and retryable:** log (data-free) when a
    pre-existing delegate blocks injection, allow re-injection after activity
    change, and execute the two-device TalkBack evidence the M6 matrix
    requires before any claim. (`A11yBridge.java:35-84`) — M, plus device
    time. Closes MEDIUM-8.

Quick wins to fold into the above: anchor `workspaceVersion()` and fail on no
match (LOW-4, S); propagate rename/create URIs and true copied byte counts,
clean up partial copies (MEDIUM-9, S–M); explicit cleartext config and
`FAIL_ON_PROJECT_REPOS` (LOW-2/LOW-3, S); launcher round/monochrome icons and
dead drawable removal (LOW-5, S); correct the `saf.rs` contract table
(LOW-7, S); null guards at the JNI boundary (LOW-9, S); package-private native
methods and removing `markLiveRegion` (LOW-10, S).
