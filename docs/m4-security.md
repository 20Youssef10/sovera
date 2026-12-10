# M4 security — design review and acceptance checklist

Status: **design review (pre-implementation)** | 2026-12-05 | Scope: M4's **new** boundaries only

> **Superseded in part (2026-12-11 honesty refresh):** this is the pre-implementation M4 record. The alpha it describes as "prepared, not published" has since been published (alpha.1–alpha.4, 2026-12-10) via the gated `publish=true` release step, superseding REL-4's "no `gh release create`" line; the CI-1 SHA-pinning mitigation in §4 is still unmet (`uses:` are tags/moving refs, not commit SHAs); and Android signing truth is now recorded in [`release-signing.md`](release-signing.md) / [`m6-security.md`](m6-security.md) (published APKs use the GA-labelled keystore; the Gradle build silently debug-signs without secrets). The STRIDE rows below stand as the M4 design record; current state is in the M6 documents. The TalkBack item is still open there (M6-A11Y-01).
STRIDE method. Baseline: the security baseline in the local research suite (doc 10, not committed), [ADR-0016](adr/ADR-0016-android-m4-architecture.md). Owner decisions: alpha **prepared, not published**; self-signed gitignored key; iOS non-gating; TalkBack sign-off manual; CI asserts the tree, not speech. No secret value appears here or belongs in a log. L/I = likelihood/impact; "Where" = file or step where the control must appear at code review.

## 1. Android SAF JNI bridge (foreign `content://` URI → `JniFacade` → `SafBackend`)

| ID | Threat (STRIDE) | L/I | Mitigation | Where |
|---|---|---|---|---|
| SAF-1 | Foreign app supplies a tree URI; app is a confused deputy, persists a broad grant and mutates unintended docs (S/E) | Med/High | Accept URIs only from the Activity Result callback (request code + caller package); validate scheme/authority and confirm an existing permission via `checkUriPermission`/persisted grants **before** `takePersistableUriPermission`; store the minimal subtree, show root in UI, revoke on removal | `SafBridge.java`; `sovera-vfs/src/saf.rs` (`SafPath::from_uri`) |
| SAF-2 | URI from a JNI call, Intent extra or log replay is trusted as a root (S/E) | Med/High | Never: roots are an allow-list from SAF-1, re-checked per operation; reject unknown schemes; parsing is not authorisation | `sovera-vfs/src/path.rs`; `gui/native/src/android/contract.rs` |
| SAF-3 | Bidi/control characters or path-like strings in provider names spoof labels/paths/audit (T/I) | Med/Med | Sanitise directional/control characters before labels; cap name/URI length; never split a URI with path logic; redact URIs in logs/audit | `sovera-a11y/src/lib.rs`; `sovera-vfs/src/path.rs` |
| SAF-4 | `detachFd` result mishandled: negative fd, double close, cross-thread reuse → leak or wrong-file access (T/D/E) | Low/High | Sole-owner `OwnedFd` at the **one** unsafe site; `// SAFETY:` sole-owner + CLOEXEC comment; reject fd < 0; raw `i32` never crosses threads; host lifetime test | `saf.rs`; ADR-0016 D5 site 1 |
| SAF-5 | Cached `JNIEnv` used on a tokio/native thread → crash or invalid reference (D) | Med/Med | No cached env; attach/detach via `JavaVM` on the calling thread; marshal all callbacks to the UI thread via `slint::invoke_from_event_loop`; no state on listener threads | `gui/native/src/android/jni.rs`; `gui/android/src/lib.rs` |
| SAF-6 | TOCTOU: list then open a stale document ID that was swapped or revoked (T/E) | Med/High | Stable document IDs, never display names; re-check grant and authority on **every** open/write/delete; never cache a listing-time decision; `SecurityException` = denial | `saf.rs`; facade grant checks in `sovera-core` |
| SAF-7 | Virtual documents lie about size/cost or expose no fd → unbounded reads, decode abuse (D/I) | Low/Med | Treat metadata as untrusted; reject virtual-document opens with a documented unsupported error; apply doc 10 §6 caps; no automatic thumbnail fetch | `saf.rs`; preview decode path |
| SAF-8 | Persisted grant survives a system-side revocation; dead root still offered (E/I) | Med/Med | On resume reconcile stored roots against `getPersistedUriPermissions`; drop and surface revoked roots; honour grant-freeze | `SafBridge.java`; `saf.rs` |

## 2. AccessKit injected adapter (intent → `A11yIntent` → facade)

| ID | Threat (STRIDE) | L/I | Mitigation | Where |
|---|---|---|---|---|
| A11-1 | Another service injects actions; forged/stale `NodeId`s hijack focus or dispatch operations (S/E) | Med/High | Actions only from our `ActionHandler`; validate ID against the **current** tree; allow-listed `intent_from_action`; ignore unknown IDs; no a11y→backend path | `sovera-a11y/src/lib.rs`; `gui/native/src/android/a11y.rs`; `gui/android/src/lib.rs` |
| A11-2 | Labelled nodes leak filenames, full paths or metadata to any tree reader (I) | Med/High | Labels only from UI-visible data (name, kind, size/date); no paths, URIs or secrets; no node outside a granted root; assert in tests | `gui/app/src/lib.rs` (`From<&GuiSnapshot>`); `sovera-a11y/src/lib.rs` |
| A11-3 | A11y action bypasses the facade to reach a backend (E) | Low/High | All intents via `GuiApp::handle_action` → facade, per-call grant re-check; keep `#![forbid(unsafe_code)]` and the no-backend-link build test | `gui/android/src/lib.rs`; `gui/app`; `android-contract` CI |
| A11-4 | Spoofed announcements / deprecated `announceForAccessibility` (S) | Med/Med | Live-region properties only; never call `announceForAccessibility`; spoken strings from sanitised labels | `gui/native/src/android/a11y.rs`; `A11yBridge.java` |
| A11-5 | Double injection or hostile pre-existing delegate intercepts the tree (T/I) | Low/Med | Skip if `View.getAccessibilityDelegate() != null`; inject once on attach; `useEmbeddedDex="true"`, `useLegacyPackaging = false` | `A11yBridge.java`; `android/app/build.gradle.kts` |

## 3. Release and signing (prepare-only alpha)

| ID | Threat (STRIDE) | L/I | Mitigation | Where |
|---|---|---|---|---|
| REL-1 | Self-signed key gives integrity, not authenticity; mistaken for trusted identity (S) | High/Med | Say "self-signed alpha, unknown-source install" in notes; verify certificate fingerprint with `apksigner verify --print-certs`; never reuse for GA | `docs/release-signing.md`; alpha notes; `release.yml` |
| REL-2 | Secret leakage: base64 keystore in `env`, xtrace, log echo, fork PR access (I/E) | Med/High | Secrets only in protected dispatch job; **no** secrets on `pull_request`/forks (unsigned debug only); `set -euo pipefail`, **never `set -x`** with secrets in scope; `umask 077`, decode to `$RUNNER_TEMP`, verify `SHA256`, export only the file path to `$GITHUB_ENV` (never passwords), no `-P` properties; never print pre-registered values | `release.yml` keystore step; `build.gradle.kts` signing config; `release-signing.md` §CI |
| REL-3 | Artefact swapped/truncated between build and download (T) | Low/High | `app-release.apk.sha256` for the APK (`SHA256SUMS` for desktop archives) from final bytes in the same job; `apksigner` v1+v2 and signer-digest assertion; re-verify on download | `release.yml`; `release-signing.md` §Verification |
| REL-4 | Accidental publish/tag or write-scoped token exposure (E) | Med/High | Dispatch-only; no `gh release create`, tag or publish step; global `contents: read`; write scope only via protected Environment; **owner approval recorded** before any future publication | `release.yml` triggers/permissions; `ci.yml` (`permissions`) |
| REL-5 | Artefact set drifts (e.g. iOS slips into alpha) (T) | Low/Med | Assert prepared set is Windows/macOS/Linux/Android only; iOS nightly excluded from every gate | `release.yml` manifest; `m4-acceptance.md` §4 |

## 4. CI supply chain

| ID | Threat (STRIDE) | L/I | Mitigation | Where |
|---|---|---|---|---|
| CI-1 | Moving tags (`dtolnay/rust-toolchain@master`) or third-party actions change underneath us (T/E) | Med/High | Pin every `uses:` to a full commit SHA with a version comment; Dependabot review; least-privilege `permissions` | `ci.yml`; `release.yml` |
| CI-2 | Drift from an unlocked manifest (T) | Low/High | `--locked` on **all** cargo commands including android jobs and `cargo install cargo-ndk --locked`; committed `Cargo.lock`; `cargo audit` + `cargo deny` green | `android-contract`/`android-build`; `ci.yml` |
| CI-3 | Cache poisoning across PR/release trust levels (T/E) | Med/Med | Key caches on lockfile hash + toolchain + target; no PR-cache restore in release; never cache signing material or signed `jniLibs`; validate Gradle wrapper | `Swatinem/rust-cache`, `setup-gradle` steps; `android-build` |
| CI-4 | Emulator image provenance / runtime download (T) | Low/Med | Pin API 35 x86_64 from Google's channel only; no third-party images; emulator is tree/UI evidence, **not** TalkBack sign-off | `android-ui`; `m4-acceptance.md` §1 |
| CI-5 | Silent NDK/AGP/Rust/Slint downgrade (T) | Low/Med | Pin NDK r30, AGP 8.7, Rust 1.100.0, Slint 1.19.1; fail fast, never silently downgrade | `android-build`; `build.gradle.kts`; root `Cargo.toml` |

## Sign-off checklist — alpha artefacts safe to prepare

- [ ] SAF roots only from Activity Result callbacks; grants validated, reconciled on resume, revocable; no foreign URI accepted.
- [ ] `OwnedFd` sole-owner comment + host test; no cached `JNIEnv`; callbacks marshalled to UI thread.
- [ ] A11y labels free of secrets/full paths; actions allow-listed through facade; live regions only.
- [ ] Secrets only in protected dispatch job; no xtrace; fork PRs unsigned; `SHA256SUMS` + `apksigner` green.
- [ ] Release dispatch-only, no tag/publish, owner approval recorded; four artefacts only, no iOS.
- [ ] Actions SHA-pinned; all cargo commands `--locked`; dependency audit green; emulator image pinned.
- [ ] TalkBack two-device sign-off **OPEN/manual**; CI does not claim speech verified.
- [ ] Artefacts prepared, **not published**.

This is a **design review**; findings close only by verification in the code review that follows implementation.
