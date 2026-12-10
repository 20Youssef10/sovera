# SOVERA whole-codebase validation — 2026-12-10

Status: **read-only M7-prep audit (workstream C)** | Codebase at HEAD
`baa6437` (M6 complete) | CI run `48374947318`

> **Superseded in part (banner added 2026-12-11):** this snapshot is pinned to HEAD `baa6437` / alpha.1-era state. Several P0s it records (workspace version `0.0.0`, release-workflow default version) have since been fixed — the workspace is now `0.1.0-alpha.5` and alpha.4 is the last published tag — and its ADR-range/links observations have been addressed in the Wave 4 docs pass. Read findings against the current tree ([architecture.md](architecture.md), [roadmap.md](roadmap.md)) before acting on them.

## 0. Scope and methodology

- Anchor: `git rev-parse --short HEAD` → `baa6437`. File claims are
  checked against HEAD (`git show HEAD:<path>` where the working tree
  had concurrent edits by other workstreams at audit time — root
  `README.md` modified and untracked brand templates were present;
  they are excluded from the counts below).
- CI evidence: `gh run view 48374947318 --json conclusion,jobs`
  succeeded: `conclusion=success`, 23 jobs, every job `success`
  (android-build, android-contract, android-ui, archives-rar,
  budgets ×2, core ×5 legs, docs, extwasm ×2, gui-spike ×3, i18n,
  packaging ×2, security, smoke, tui). No local `cargo build` or
  `cargo test` was run (maintainer rule: CI only).
- LOC: Python line count of `src/**/*.rs` per crate (equivalent to
  `wc -l` on those files). Excludes `tests/`, `examples/`,
  `build.rs`, `.slint` and docs. `tests/**/*.rs` total is reported
  separately (3,398 lines).
- Tests: `grep`-equivalent count of `#[test]` plus `#[tokio::test]`
  in `src/` and `tests/` per crate. This is a source-occurrence
  count, not an executed-test count; feature/target-gated tests are
  counted where they appear. No coverage percentage is claimed: no
  coverage tool (tarpaulin/llvm-cov/codecov) exists in
  `.github/workflows/ci.yml` (grep: no hits beyond the word
  "coverage" for the i18n catalogue step at `ci.yml:205,216`).
- Unsafe / unwrap / expect: regex on `src/**/*.rs`, split at the
  first `#[cfg(test)]` per file into production vs in-file test
  modules (a stated approximation — a file whose first test module
  is not its only test module is still classified consistently).
  Word-`unsafe` grep hits in comments/strings are distinguished
  from actual `unsafe {` / `unsafe fn` / `unsafe extern` /
  `#[unsafe(...)]` constructs.
- Links: every `](…)` relative link extracted from HEAD
  `README.md`, `SECURITY.md` and `docs/**/*.md` (34 files), URL
  fragments stripped, targets resolved relative to the linking
  file and checked for existence.
- Secrets: names only, via `gh secret list --repo 20Youssef10/sovera
  --json name,updatedAt`. Contents of `secrets/*` were not read;
  filenames are listed in §7 only because the brief required a
  release-gate cross-check.
- No code, CI, packaging or other docs were changed by this audit.

Headline verdict: **not ready for a first public (GA) release;
ready as a prepare-only/internal alpha bundle once the §9 P0 items
are delegated and closed.** The core, CLI/TUI, archives, extensions
and supply-chain gates are genuinely green in CI run `48374947318`;
the blockers are version/signing identity, two explicitly open
evidence waivers (TalkBack, device performance), and the
unrar licence placeholders — not failing tests.

---

## 1. Workspace map

16 `[workspace] members` in root `Cargo.toml:5-22`; 13 are in
`default-members` (`Cargo.toml:27-41`, the portable crates).
`gui/android`, `gui/app` and `gui/native` are members but excluded
from default/local builds (SDK-bound; CI only).

| Crate (path) | src LOC / files | Target | Features (from its `Cargo.toml`) | `publish=false` |
|---|---|---|---|---|
| `sovera-a11y` (`crates/sovera-a11y`) | 1,066 / 1 | lib (`src/lib.rs`) | none (no `[features]`) | yes |
| `sovera-archive` | 3,700 / 11 | lib | `default=[]`, `rar=["dep:unrar"]` | yes |
| `sovera-core` | 4,094 / 8 | lib | none | yes |
| `sovera-ext` | 5,871 / 9 | lib | `default=["lua","js","registry-http"]` → `mlua`, `rquickjs`, `ureq` (all `optional=true`) | **absent** |
| `sovera-extwasm` | 752 / 2 | bin (`src/main.rs`, implicit; CI uses `target/release/sovera-extwasm`, `ci.yml:570`) | none; depends on `sovera-ext` with `default-features=false` | **absent** |
| `sovera-hash` | 368 / 1 | lib | none | yes |
| `sovera-preview` | 936 / 4 | lib | `default=[]`, `pdf=["dep:pdfium-render"]`, `archives=["dep:zip"]` | yes |
| `sovera-search` | 583 / 1 | lib | none | yes |
| `sovera-term` | 4,453 / 4 | lib + explicit `[[bin]] sovera` (`src/main.rs`) | none | **absent** |
| `sovera-testkit` | 2,251 / 6 | lib | `default=[]`, `saf=["sovera-vfs/saf"]` | yes |
| `sovera-theme` | 94 / 1 | lib | none | yes |
| `sovera-tui` | 3,368 / 6 | lib | none | **absent** |
| `sovera-vfs` | 3,236 / 6 | lib | `default=[]`, `saf=[]` | **absent** |
| `sovera-gui-android` (`gui/android`) | 1,445 / 4 | **cdylib** `sovera_android` (`[lib] crate-type=["cdylib"]`, `gui/android/Cargo.toml:14-18`) + `build.rs` | none; sole user of `slint` `backend-android-activity-06` | yes |
| `sovera-gui` (`gui/app`) | 1,470 / 5 (+ `ui/app.slint`, 1,379 lines, + `build.rs`) | lib + bin (`src/main.rs`, implicit) | `default=[]`, `gui=[]` (documented no-op alias, kept for CI compatibility) | **absent** |
| `sovera-gui-native` (`gui/native`) | 2,307 / 7 | lib | none; target-gated deps only (see §5) | **absent** |

Totals: **35,994 src LOC** across 16 crates; 3 crates have a single
source file (`sovera-a11y`, `sovera-hash`, `sovera-search`,
`sovera-theme` — four files of 94–1,066 lines; `sovera-theme` at
94 lines is the smallest crate in the workspace). Binary targets:
`sovera` (explicit, `crates/sovera-term/Cargo.toml:12-14`),
`sovera-extwasm` and `sovera-gui` (implicit via `src/main.rs`).
Library targets: implicit `src/lib.rs` in the other 13 crates plus
the `cdylib` above. Every crate inherits
`version.workspace = true`, `edition` 2024 and
`rust-version` 1.100 from root `Cargo.toml:42-46`.

Feature-matrix notes evidenced in the manifests:

- `sovera-ext` is the only crate whose *default* features pull
  native code: `mlua` (vendored Lua 5.4), `rquickjs` (C JS engine)
  and `ureq`+rustls are all on by default
  (`crates/sovera-ext/Cargo.toml:13-31`). The core CI job therefore
  builds/tests all three on five OS legs.
- `gui/app/Cargo.toml:24-28` still carries a stale comment claiming
  "`sovera-ext` ships no feature gates yet (mlua is an unconditional
  dependency there…)". That is no longer true (the gates exist and
  `gui/app` uses `default-features=false` correctly); the comment,
  not the dependency graph, is wrong.
- `sovera-preview`'s `pdf`/`archives` features are off by default
  and — see §2 — never enabled in CI.

## 2. Test inventory and CI mapping

Source-occurrence counts (`#[test]` + `#[tokio::test]`, `src/` +
`tests/`):

| Crate | `#[test]` | `#[tokio::test]` | Total | Integration files under `tests/` |
|---|---|---|---|---|
| sovera-a11y | 20 | 0 | 20 | — |
| sovera-archive | 18 | 5 | 23 | — |
| sovera-core | 30 | 23 | 53 | budget_copy, budget_listing, budget_search |
| sovera-ext | 42 | 19 | 61 | budget_invoke |
| sovera-extwasm | 10 | 0 | 10 | budgets, companion |
| sovera-hash | 6 | 2 | 8 | — |
| sovera-preview | 10 | 0 | 10 | budget_preview |
| sovera-search | 7 | 5 | 12 | — |
| sovera-term | 11 | 19 | 30 | — |
| sovera-testkit | 4 | 12 | 16 | conformance, write_conformance |
| sovera-theme | 3 | 0 | 3 | contrast_lint |
| sovera-tui | 21 | 0 | 21 | budgets, keys, pty, snapshots (+ `support/mod.rs` helper) |
| sovera-vfs | 22 | 17 | 39 | budget_listing |
| gui/android | 10 | 0 | 10 | — |
| gui/app | 26 | 0 | 26 | a11y, a11y_contract, budgets, extensions, keys, list_spike, snapshot |
| gui/native | 13 | 0 | 13 | — |
| **Total** | | | **355** | 22 test files + 1 support module (23 paths) |

No crate is test-less, but depth is uneven: `sovera-theme` (3),
`sovera-hash` (8), `sovera-extwasm` (10) and `sovera-preview` (10)
are the thinnest relative to their role — a coverage *risk* flag,
not a measurable percentage (no coverage tooling, §0).

CI mapping (`ci.yml` → run `48374947318`, 23 jobs all success):

| Job (legs) | Cargo / gate invocations (ci.yml lines) |
|---|---|
| `core` (5: ubuntu-latest, ubuntu-24.04-arm, windows-latest, windows-11-arm, macos-15-intel) | `cargo fmt --all --check` (:60); `cargo clippy --workspace --exclude sovera-gui --exclude sovera-gui-native --exclude sovera-gui-android --exclude sovera-extwasm --all-targets --locked -- -D warnings` (:75); `cargo test … --all-targets --locked` (:78); doc tests (:81); aarch64-apple-darwin `cargo check` on the Intel macOS leg (:87) |
| `smoke` (1) | `cargo run -p sovera-term` JSON contracts: `ls` (schema 1, exit 6 on missing path), `ext list`, `doctor` (`wasm_host ∈ {available,absent}`), `archive list` on an in-test ZIP |
| `gui-spike` (3: ubuntu, macos-15-intel, windows) | `cargo test -p sovera-gui --features gui --test list_spike` (:189, headless, "without opening a window"); GUI clippy `-D warnings` (:196); full GUI suite (:199); `cargo test -p sovera-preview` (:202, **no features**) |
| `i18n` (1) | `pseudo_localize.py`, `check_string_freeze.py`, then GUI suite twice (default + `SOVERA_GUI_LANG=pseudo`, :227/:231) |
| `packaging` (2) | shell syntax, renderer dry-runs, deb/rpm dry-runs (Linux), NSIS compile smoke (Windows) — no cargo |
| `docs` (1) | lychee `--offline README.md docs`, `fail: true` |
| `budgets` (1) | `cargo build -p sovera-term` (:322), CLI breadth smoke, P-F1 fuzzy (:369), P-H1 hashing (:372), P-C1/P-C2 median `ls` < 300 ms |
| `security` (1) | `cargo deny check advisories licenses bans sources` (:422) |
| `budgets (published measurements, M6)` (1) | 8 `--test budget_*`/`contrast_lint` runs `--nocapture` (:455-467) + non-gating debug `sovera` size |
| `tui` (1) | `cargo test -p sovera-tui` (:528) + clippy `-D warnings` (:531) |
| `extwasm` (2: ubuntu, windows) | `cargo test -p sovera-extwasm` (:567), release build + `--help` exit 0, Rust WASM examples to `wasm32-wasip1`, pinned Javy TS example (Linux only) |
| `archives-rar` (1) | `cargo test -p sovera-archive --features rar` (:650) — the only place `rar` is built |
| `android-contract` (1) | `cargo test -p sovera-a11y -p sovera-vfs -p sovera-gui-native -p sovera-testkit` (:700) + clippy (:703); SAF leg `--features saf` + clippy (:710/:713) |
| `android-build` (1) | `cargo ndk … build --release --lib -p sovera-gui-android` (:781), 3 per-ABI APKs (debug on PRs, release otherwise) |
| `android-ui` (1) | emulator (API 35 x86_64) tree/label/role + TTI/PSS **smoke only**, plus mobile budget-harness unit tests |

Coverage gaps that can be evidenced (not inferred):

1. **`sovera-preview` `pdf` feature is never compiled in CI.**
   Both preview invocations (`ci.yml:202`, `:459`) run with default
   features; `pdfium-render` (`crates/sovera-preview/Cargo.toml:20`)
   and the `archives` feature have no CI leg.
2. **`gui/android` unit tests are never executed by CI.** There is
   no `cargo test -p sovera-gui-android` anywhere in `ci.yml`
   (grep: 0 hits); the crate is only *excluded* in `core` and
   *compiled* (release, via cargo-ndk) in `android-build`. Its 10
   `#[test]`s run, at best, inside the emulator smoke as app code
   paths were exercised during development — not as a gate.
3. **Real JNI code is compile-only on host.** `gui/native`'s real
   bridge modules are `#[cfg(target_os = "android")]`
   (`gui/native/src/android/mod.rs:18-23`); `android-contract`
   tests the portable seams on Ubuntu, `android-build` compiles
   the real code for three ABIs, and only `android-ui` (emulator,
   tree/label smoke) exercises it at runtime.
4. **GUI desktop evidence is headless-only.** `gui-spike` uses
   `i-slint-backend-testing` (=1.19.1, `gui/app/Cargo.toml:41`) and
   the comment at `ci.yml:166-168` states it runs "without opening
   a window"; there is no screenshot, windowed or manual SR leg
   (§8).
5. **Android runtime evidence is emulator-only** (job name
   `android-ui (tree/label smoke only)`; `m4-acceptance.md` §2:
   both physical devices "to be supplied", journeys `NT`).

## 3. Lint and format

Enforced in CI, verified against `ci.yml`:

- `core`: `cargo fmt --all --check` (`ci.yml:60`) then clippy with
  warnings denied over the portable workspace (`:75`, exact
  invocation in §2). Formatting is workspace-wide (`--all`), so
  GUI/Android files are at least rustfmt-checked.
- `gui-spike`: `cargo clippy -p sovera-gui --features gui --all-targets --locked -- -D warnings` (`ci.yml:196`).
- `tui`: same `-D warnings` pattern (`ci.yml:531`).
- `android-contract`: clippy `-D warnings` for
  a11y/vfs/gui-native, and again with `--features saf` (`ci.yml:703,713`).

Gaps (evidenced by absence in `ci.yml`):

- `sovera-extwasm` has **no clippy step in any job** (grep:
  `clippy -p sovera-extwasm` → 0 hits; it appears only in the
  `core` *exclusion* list). Its job runs tests + release build +
  `--help` only.
- `archives-rar` has no clippy step (test only, `ci.yml:650`), so
  the `rar` feature code (`unrar` FFI path) is not lint-gated.
- `sovera-gui-android` has no clippy step in any job.
- `sovera-preview --features pdf` is neither tested nor linted (§2).

`#[allow(...)]` clusters (12 grep hits in `crates/` + `gui/`):

| Kind | Count | Locations |
|---|---|---|
| `unsafe_code` | 8 | `crates/sovera-vfs/src/saf.rs:102,109,270`; `gui/native/src/android/mod.rs:19,22`; `gui/native/src/android/jni.rs:19` (`#!` inner); `gui/native/src/android/a11y.rs:20` (`#!` inner); `gui/android/src/lib.rs:39` |
| `clippy::too_many_arguments` | 3 | `crates/sovera-ext/src/js.rs:157,261`; `crates/sovera-archive/src/mount.rs:291` |
| `dead_code` | 1 | `crates/sovera-tui/tests/support/mod.rs:10` (`#!` inner, test helper) |

Top offender is `sovera-vfs/src/saf.rs` (3). Every `unsafe_code`
allow is local (function/module), none is crate-wide except the
two `#!` inner allows inside the already Android-gated JNI modules
(`jni.rs:19`, `a11y.rs:20`), which sit under a crate root
`#![deny(unsafe_code)]` (`gui/native/src/lib.rs:35`). No
`#[allow(warnings)]`, `#[allow(clippy::all)]` or similar blanket
suppression exists (grep: 0 hits).

## 4. Safety, `unsafe`, panic paths

Crate-root policy (grep on crate roots): **11 crates
`#![forbid(unsafe_code)]`** (a11y, archive, core, ext, hash,
preview, search, term, testkit, theme, tui); **4 crates
`#![deny(unsafe_code)]`** (vfs, gui/app, gui/native, gui/android —
deny rather than forbid precisely so the sanctioned sites below
can carry a local `allow`); **1 crate with neither**:
`sovera-extwasm` (`src/main.rs`/`src/guest.rs` carry no
`unsafe_code` lint) — currently harmless (0 actual unsafe
constructs) but the only crate not lint-pinned.

Actual unsafe constructs in production `src/` (production =
before first `#[cfg(test)]`; doc-comment false positives at
`gui/android/src/lib.rs:35` and `gui/native/src/android/mod.rs:52`
excluded): **15**, all in three crates, each with a `SAFETY`
comment or an explicit ADR-0016 D5 site justification:

- `crates/sovera-vfs/src/saf.rs` (3 production + 1 test-only):
  `unsafe extern "C"` fcntl declaration (:103), `unsafe { fcntl(F_SETFD…) }` (:280, SAFETY :277), `unsafe { OwnedFd::from_raw_fd }` (:290, SAFETY :285). The test-only `fd_flags` site (:112, SAFETY :111) sits under its own `#[allow]` documented as test-only. This is the crate's self-described "single production unsafe site" (one function, `owned_fd_from_jint`).
- `gui/native/src/android/a11y.rs` (4): `unsafe fn construct_injecting_adapter` (:199, documented invariant :192-198), its call (:225, SAFETY :222), and two `#[unsafe(no_mangle)]` JNI exports (:241, :269). SAFETY also at :178 (event raise on UI thread).
- `gui/native/src/android/jni.rs` (7): `unsafe { JNIEnv::from_raw }` (:58, SAFETY :55), `unsafe { JavaVM/JObject::from_raw }` block (:687, SAFETY :678 "site 1b"), and five `#[unsafe(no_mangle)]` exports (:835, :855, :883, :933, :954).
- `gui/android/src/lib.rs` (1): `#[unsafe(no_mangle)] android_main` (:40), documented :33-37 as the crate's only unsafe construct (Edition 2024 requirement). The rest of the crate is safe typed seams (`seams.rs` carries no JNI types).

All other 13 crates: **0** unsafe constructs (word-grep hits are
comments/error strings such as "unsafe archive entry",
`crates/sovera-archive/src/lib.rs:71`). `tests/` dirs: 0 unsafe.

Unwrap/expect density (production split as defined in §0):

- **Production `src/`: `unwrap()` = 0; `expect(` = 3.**
  `gui/android/src/mobile.rs:57` (bundled light-theme fallback —
  a startup invariant; a panic here aborts Android launch, see
  below), `crates/sovera-ext/src/registry.rs:107` ("split
  guarantees 64 signature bytes" — length-checked by construction),
  `crates/sovera-ext/src/wasm_client.rs:209` ("session just
  ensured" — locally established invariant).
- In-file test modules: `unwrap()` = 4, `expect(` = 784. Top files:
  `crates/sovera-term/src/lib.rs` 86, `crates/sovera-term/src/ext.rs`
  74, `crates/sovera-core/src/grants.rs` 67,
  `crates/sovera-ext/src/manager.rs` 59,
  `crates/sovera-vfs/src/saf.rs` 56. These are test-code densities,
  not production risk.
- `tests/` dirs: `unwrap()` = 60, `expect(` = 76 (test code).

Panic paths (production): `panic!`/`todo!`/`unimplemented!` = **0**
across all `src/`. `unreachable!` = 1, at
`crates/sovera-archive/src/write.rs:174` in `rename_retries`,
where every loop iteration returns within `MAX_ATTEMPTS` — a
benign bounded-loop unreachable. Qualitative JNI notes:

- Asymmetric unwind protection: `nativeInjectA11y` wraps its work
  in `catch_unwind` and reports failure to Java
  (`gui/native/src/android/a11y.rs:247-265`, returns `JNI_FALSE`).
  The five `jni.rs` exports (`nativeAttach`, `nativeDetach`,
  `nativeOnSafResult`, `nativeOnSafPermissions`,
  `nativeOnSafFailure`, :835-970) instead use `Result` closures +
  `log_bridge_error` with **no `catch_unwind`**: a panic inside
  the facade (e.g. in SAF result handling) would unwind across an
  `extern "system"` boundary. Worth aligning — the pattern exists
  in the same crate.
- `owned_fd_from_jint` panics via `assert!` on a negative fd
  (`crates/sovera-vfs/src/saf.rs:273`) and on `fcntl` failure
  (:281) rather than returning `Err`, by documented design
  ("Negative descriptors are errors, not values"). A hostile or
  buggy Java caller therefore crashes the process instead of
  receiving a typed error — acceptable only while the sole caller
  is the trusted in-tree bridge.
- Lock-poison handling in the JNI bridge consistently uses
  `unwrap_or_else(|e| e.into_inner())` (e.g. `jni.rs:676,706`),
  i.e. poison is recovered, not propagated as a panic.

## 5. Dependency health

- `Cargo.lock`: present at repo root, 246,974 bytes, **951**
  `[[package]]` entries (grep count). All CI cargo commands use
  `--locked` (§2), so the graph is reproducible.
- Wildcards: **no `version = "*"` anywhere** in any `Cargo.toml`
  (grep over all 17 manifests incl. workspace: 0 hits). Registry
  pins are ordinary caret pins, with exact `=` pins where the API
  is version-bound: `accesskit = "=0.25.2"` (`sovera-a11y`,
  `gui/android`, `gui/native` target dep), `accesskit_android =
  "=0.9.1"` (`embedded-dex`), `jni = "=0.21.1"`,
  `i-slint-backend-testing = "=1.19.1"`. However, `deny.toml:120`
  sets `wildcards = "warn"` (with `allow-wildcard-paths = true`,
  :121) — deliberately warn-only because cargo-deny flags path
  deps as wildcards — while `docs/m6-security.md:67` (SUP-1)
  claims "wildcards = deny". The doc overstates the gate.
- Native/captive deps by feature: `mlua` vendored Lua 5.4
  (`sovera-ext`, default `lua`); `rquickjs` C engine (`sovera-ext`,
  default `js`); `wasmtime` 51 + Cranelift + `wasmtime-wasi`
  (`sovera-extwasm` only, excluded from `core` by design,
  `ci.yml:69-74`); `slint` 1.19 (unconditional dep of `gui/app`
  despite the no-op `gui` feature; `backend-android-activity-06`
  only in `gui/android`); `rusqlite` with `bundled` SQLite
  (workspace dep, used by `sovera-core`); `pdfium-render` 0.8
  (optional, `sovera-preview/pdf`, never CI-built, §2);
  `unrar`/`unrar_sys` vendored C++ (optional `sovera-archive/rar`,
  `archives-rar` job only); archive codecs `zip` 9 (post-
  RUSTSEC-2026 remediation, root `Cargo.toml:88`), `sevenz-rust2`,
  `bzip2`, `xz2`, `zstd` (`sovera-archive`); `accesskit_android`
  embedded-dex + `jni` (`gui/native`, Android target only).
- `deny.toml` gated exceptions (open triage):
  1. **lzma-sys build bypass** — `[[bans.build.bypass]] crate =
     "lzma-sys", allow-globs = ["**/*"]`: the bundled xz test
     programs trip cargo-deny's detected-executable check;
     justification recorded in-file (only liblzma is built via
     `xz2`). Narrowly scoped to one crate; acceptable, recorded.
  2. **unrar / unrar_sys licence placeholders** — two
     `[[licenses.exceptions]]` entries allowing `LicenseRef-Unrar`
     with `version = "*"`, both commented `PLACEHOLDER (M6 first
     run): pin to the exact crates.io licence expression and
     record the commercial-use restriction assessment`. The
     `security` job is now green in run `48374947318`, so the
     placeholder is *accepted by the tool*, but the pinning and
     the UnRAR commercial-use assessment required by
     `docs/m6-security.md` §3 step 3 are still outstanding. This
     must close before `rar` ships in any public build.
  3. Warn-level (not deny) settings to note: `unmaintained =
     "workspace"` (direct deps only), `yanked = "warn"`,
     `multiple-versions = "warn"`, `[bans.build] executables =
     "warn"` (`deny.toml:35-45,113-125`). `docs/m6-security.md` §3
     is written as a *first-run* procedure although the first run
     has now happened — the doc has not been updated with the
     outcome.

## 6. Docs integrity

- Internal links: **67 relative links checked across 34 files
  (HEAD `README.md`, `SECURITY.md`, `docs/**/*.md`), 67 resolve,
  0 broken.** This agrees with the `docs (link check)` CI job
  (lychee, offline) being green in run `48374947318`.
- Gitignored `sovera-docs/`: **0 links** to it remain in
  README/docs (link-regex grep: 0 hits). The only mention is
  plain text in `docs/adr/ADR-0017-m5-archives-extensions.md:135`
  ("promoting gitignored `sovera-docs` specs (table above is the
  public record)" — out of scope), and `.gitignore:8` (`/sovera-docs/`)
  plus `:9-11` (`/secrets/`, `*.jks`, `secrets/*.env`). The M6
  de-linking claim holds; `docs/m6-*.md` themselves are tracked
  files and their relative links (e.g. to `adr/ADR-0018-…`) resolve.
- Status consistency: `docs/roadmap.md:3` ("M6 — Hardening,
  complete (with recorded waivers)… 23 jobs… M7 (GA) is next") and
  the HEAD `README.md` status banner agree with HEAD `baa6437`
  and run `48374947318`. Roadmap M6 exit criteria (`roadmap.md:19`)
  are, however, stated more strongly than the evidence docs
  support (full a11y matrix pass / full perf sign-off vs the
  waivers in §8) — the waivers are recorded in the M6 docs, and
  the roadmap banner references them, so this is a
  precision issue, not a contradiction.
- Stale counts (WARN — links fine, facts wrong):
  - HEAD `README.md:61` "nine portable workspace members" and
    `:69` "9 portable crates + 2 GUI crates" — actual: 13
    `default-members`, 16 workspace members (§1). `:65` "contain
    the M0 scaffold" is likewise pre-M1 wording.
  - HEAD `README.md:78,102` and `docs/README.md:14` cite
    "ADR-0001 .. ADR-0014" — `docs/adr/` now contains ADR-0001 to
    ADR-0018 (18 files).
  - `docs/README.md:5` still says "Status: M0 — scaffold
    (pre-alpha)" and its verification-gate paragraph describes
    face/mobile workflows as future work, although `ci.yml` now
    contains all of them.
  - `docs/architecture.md` (crate map) has **0 mentions** of
    `sovera-archive`, `sovera-hash`, `sovera-tui` or
    `gui/android` (grep) — the map predates the M5/M2/M4 crates.

## 7. Release readiness gaps

Version identity (FAIL for a tagged public release as-is):

- Single source of truth: root `Cargo.toml:42`
  `version = "0.0.0"` in `[workspace.package]`, inherited by all
  16 crates (`version.workspace = true` in every manifest).
  Consequently the `sovera` binary's `doctor` version field
  (asserted only for presence in the `smoke` job) and the Android
  `versionName` both resolve to `0.0.0`:
  `android/app/build.gradle.kts:10-17` derives `versionName` by
  regexing the root manifest, falling back to `"0.0.0"`.
- `android/app/build.gradle.kts:28`: `versionCode = 1` hardcoded —
  must become a per-release bump strategy (the fastlane
  `changelogs/1.txt` is an explicit placeholder).
- `.github/workflows/release.yml:19`: `inputs.version` default
  `'0.1.0-alpha.1'` is **independent** of the workspace version —
  a prepared bundle would be named for 0.1.0-alpha.1 while the
  binaries inside report 0.0.0. The release input, not a package
  edit, drives the packaging templates, which are already
  parameterised (`__VERSION__` in `packaging/homebrew/*.tmpl`,
  `packaging/flatpak/sovera.yml:37,41`, `sovera.metainfo.xml:28`;
  `@VERSION@` in `packaging/debian/control.tmpl`,
  `packaging/aur/PKGBUILD.tmpl`; NSIS `-DVERSION` at
  `release.yml:383`) — templates need no edit, but the version
  *decision* must be made once and propagated to `Cargo.toml:42`
  (and thereby APK `versionName`) before tagging.
- `publish = false` is absent on 7 of 16 crates (`sovera-ext`,
  `sovera-extwasm`, `sovera-term`, `sovera-tui`, `sovera-vfs`,
  `sovera-gui`, `sovera-gui-native`. `README.md:45` advertises
  `cargo install sovera`, so `sovera-term` may be intentionally
  publishable — but at version 0.0.0 a stray `cargo publish`
  would succeed. Clarify intent per crate when bumping.

Signing gates vs availability (`release.yml` secret names;
availability by `gh secret list --json name,updatedAt`, names
only, 2026-12-10 — all seven `updatedAt` values are
`2026-12-10T10:15:40Z`–`10:15:51Z`, i.e. uploaded today):

| Gate (`release.yml`) | Secrets required | Present in GitHub | Consequence if run today |
|---|---|---|---|
| `android-apks` (:252-269) + `ci.yml` android-build push path | `ANDROID_KEYSTORE_BASE64/PASSWORD/SHA256`, `ANDROID_KEY_ALIAS/PASSWORD` (5) | **5/5 present** | APKs signed + SHA-256-verified, **provided** the uploaded keystore is the intended one (local filenames show both `sovera-alpha.jks` and `sovera-ga.jks` exist in `secrets/` — filenames only, contents not read; which was uploaded is not verifiable from names, cf. `docs/m6-security.md` KEY-3 alpha-vs-GA custody) |
| apt/rpm repos (:538, :615) | `GPG_SIGNING_KEY`, `GPG_PASSPHRASE` | key **present**, passphrase **absent** | Detect steps test only the key (`release.yml:558`, `:633`) → `HAVE_GPG=true`, then apt signing uses the passphrase (`:599`) — expect failure at sign time. Gate and usage disagree (P0, §9) |
| Registry artefact Ed25519 (:874-883) | `REGISTRY_ED25519_PEM` | **present** | `.sig` + signed `SHA256SUMS` generated |
| macOS codesign/notarise (:80-99, :177) | `APPLE_ID`, `APPLE_APP_PASSWORD`, `APPLE_TEAM_ID`, `MACOS_CERT_P12`, `MACOS_CERT_PASSWORD` | **0/5** | Unsigned prepare-only macOS artefacts |
| Windows Azure signing (:116-161, installer :390-423) | `AZURE_ARTIFACT_SIGNING_ENDPOINT/TENANT_ID/CLIENT_ID/CLIENT_SECRET/DLIB_PATH` | **0/5** | Unsigned Windows binaries + installer |
| winget (:439-461) | `WINGET_PAT` | absent | No winget submission (manifest artefact only) |
| Homebrew tap (:699-739) | `HOMEBREW_TAP_PAT`, `HOMEBREW_TAP_REPO` | **0/2** | No tap push (rendered formula artefact only) |

Unsigned/skipped platform list for a release run today: **macOS
(unsigned, unnotarised), Windows (unsigned installer/binaries),**
Linux .deb/.rpm artefacts themselves unsigned (repos gated on
the passphrase mismatch above), winget and Homebrew channels not
submitted. Android (signed, subject to keystore-choice
confirmation) and Ed25519 artefact signatures are the exceptions.
`GITHUB_TOKEN` is automatic and excluded from this count.

Process shape: `release.yml` is `workflow_dispatch` prepare-only
by default (`inputs.publish` default `false`, :20-24); the final
`gh release create` step is gated on `inputs.publish == true`
(:918-925). The header comment (:3-6, "It never runs
`gh release create`") is therefore stale relative to the gated
step — minor doc drift, worth correcting when the version work
lands. `dist-workspace.toml` is still intent-only (its own header
says M7 `dist init` generates the real workflow; `release.yml:41-43`
says plain cargo archives are used until then).

## 8. i18n / accessibility / performance evidence status

Summarised from `docs/m6-a11y-matrix.md`, `docs/m6-performance.md`,
`docs/m6-security.md`, `docs/i18n-strings.md` and `docs/m4-acceptance.md`:

| Area | Item | Status | Evidence pointer |
|---|---|---|---|
| i18n | GUI catalogues en/de/fr/es/zh-CN + pseudo-locale generation | **Done** | `i18n` job green (`ci.yml:205-231`); `docs/i18n-strings.md:3-8` |
| i18n | String freeze | **Done (frozen)** | 72 msgids frozen 2026-12-09 (`docs/i18n-strings.md:12-15`); Rust-face ceilings term 868 / tui 222 / gui 279 (`:129-133`) enforced by `check_string_freeze.py` in CI; one documented break-glass (term 813→868, `:19-24`) |
| i18n | Rust-face literals fully externalised | **Open by design** | Frozen counts are ceilings, not zero (868 literals remain in `sovera-term/src`) |
| a11y | CI tree/label/role/contrast/scripted-key rows (desktop, Android contract, TUI) | **Done** | `gui-spike`, `android-contract`, `tui` jobs; `contrast_lint` in budgets-published (`docs/m6-a11y-matrix.md:23-35`) |
| a11y | Manual desktop SR journeys (Narrator/JAWS, VoiceOver, Orca, terminal SR) | **Open — not evidenced** | `docs/m6-a11y-matrix.md:86-88` ("Not evidenced — owner to execute"; owner waiver: *none recorded*) |
| a11y | Android TalkBack two-device journeys 1–7 | **OPEN (carried from M4)** | `docs/m6-a11y-matrix.md:31,41-51,87`; `docs/m4-acceptance.md:27-37` (devices "to be supplied", journeys NT). Until closed: "WCAG 2.2 AA for the mobile GUI is **not granted**" |
| perf | CI-published budget measurements (P-L/P-S/P-P/P-X/P-E/P-B3 etc.) | **Done as publication** | `budgets (published measurements, M6)` job green; philosophy `docs/m6-performance.md:9-26`. Correctness gates (P-S1 equality, P-X byte equality) block; absolute numbers do not |
| perf | Pre-existing absolute gates (P-C1/C2 <300 ms median, P-F1, P-H1, TUI/GUI constructions) | **Done (CI bounds only)** | `budgets`/`tui`/`gui-spike` jobs — sanity ceilings, explicitly "must never be quoted as the targets being met" (`m6-performance.md:19-23`) |
| perf | D1/D2/M1 physical-device numbers vs spec targets | **Waived — M6-PERF-01** | Owner waiver 2026-12 (`docs/m6-performance.md:34`): deferred to M7 RC; hardware handoff checklist (`:97-120`) entirely unchecked, incl. P-M2 manual RSS procedure (`:72-88`) and stripped-release sizes P-B1/P-B2 |
| security (context) | External review; continuous fuzzing | **Handoff / Partial** | `docs/m6-security.md:85-89` (external review owner-arranged; fuzzing "not yet implemented" — `nightly.yml` is iOS-check only, `nightly.yml:25-72`, no fuzz targets in tree) |

## 9. Verdict and prioritised fix list

### Per-area verdict

| Area | Verdict | One-line evidence |
|---|---|---|
| 1. Workspace & feature map | **PASS** | 16 members / 13 default, 35,994 src LOC, features read from manifests (§1); stale README counts are a §6 doc issue |
| 2. Tests & CI gates | **PASS, with WARN gaps** | Run `48374947318`: 23/23 green, 355 test occurrences wired per job (§2); WARN: preview-`pdf`, `gui/android` tests and real-JNI runtime have no CI execution |
| 3. Lint/format | **PASS, with WARN gaps** | `fmt --all --check` + clippy `-D warnings` in core/gui-spike/tui/android-contract (`ci.yml:60,75,196,531,703`); WARN: no clippy for extwasm, archives-rar, gui-android |
| 4. Safety / unsafe / panics | **PASS** | 11× `forbid` + 4× `deny(unsafe_code)`; 15 real unsafe constructs, all ADR-0016-sanctioned with SAFETY comments; prod `unwrap()` = 0, `expect(` = 3 justified sites (§4); WARN: JNI unwind asymmetry + `saf.rs` asserts |
| 5. Dependencies | **WARN** | `Cargo.lock` present (951 pkgs), zero `*` wildcard pins, `security` job green — but unrar placeholders open, wildcards warn-only vs doc's "deny", doc first-run section stale (§5) |
| 6. Docs integrity | **WARN** | 67/67 links resolve, 0 `sovera-docs` links; stale crate/ADR/M0 counts in `README.md`, `docs/README.md`, `docs/architecture.md` (§6) |
| 7. Release readiness | **FAIL for public release** | Version `0.0.0` (`Cargo.toml:42`) vs release default `0.1.0-alpha.1`; macOS/Windows unsigned; GPG passphrase gate mismatch (§7). Prepare-only bundle: PASS |
| 8. i18n/a11y/perf evidence | **WARN** | i18n freeze + CI a11y/perf publication done; TalkBack OPEN, manual SR unevidenced, device perf waived M6-PERF-01 (§8) |

**Overall: FAIL (public GA release) / PASS-WARN (prepare-only
alpha).** No failing CI gate blocks delegation; every P0 below is
a decision/evidence/propagation task, not a code repair.

### P0 — blockers for a first public release (delegate-ready)

1. **Set the release version once, everywhere.** Bump root
   `Cargo.toml:42` (`0.0.0`) to the chosen version (all 16 crates
   inherit; APK `versionName` follows via
   `android/app/build.gradle.kts:10-17`), align `release.yml:19`
   default input, and define the `versionCode` bump
   (`build.gradle.kts:28`, currently `1`). Verify via the `smoke`
   job's `doctor` version field and the Android manifest in CI —
   no local build.
2. **Close the signing gaps deliberately.** (a) Confirm which
   Android keystore was uploaded today (alpha vs GA — names
   only are visible) and record custody per `m6-security.md`
   KEY-3; (b) either add `GPG_PASSPHRASE` or tighten
   `release.yml:558,633` to require both secrets — today the apt
   gate passes then fails at signing (`:599`); (c) decide:
   procure Apple/Azure signing, or explicitly ship macOS/Windows
   unsigned for alpha with user-facing warnings in the release
   notes.
3. **TalkBack and manual SR evidence, or a dated owner waiver.**
   Execute `docs/m4-acceptance.md` journeys 1–7 on two physical
   devices (or record the explicit waiver in
   `docs/m6-a11y-matrix.md:88-90` — signature block is currently
   blank, "sign-off not granted"). No WCAG 2.2 AA mobile claim
   until then.
4. **Pin the unrar licence exceptions.** Replace both
   `LicenseRef-Unrar` / `version="*"` placeholders in `deny.toml`
   with the exact crates.io expressions for the locked
   `unrar`/`unrar_sys` versions and record the commercial-use
   assessment (`docs/m6-security.md` §3 step 3) — before `rar`
   is enabled in any shipped artefact. Refresh the stale
   first-run section of `m6-security.md` now that the `security`
   job is green.
5. **(GA, not alpha) Retire or renew waiver M6-PERF-01.**
   Run the `docs/m6-performance.md:97-120` hardware handoff
   (D1/D2/M1, incl. P-M2 RSS procedure and stripped-release
   P-B1/P-B2 sizes) for the M7 RC, or record a renewed dated
   waiver — spec targets must not be quoted from shared-runner
   numbers.

### P1 — should close during M7 RC

6. Give `sovera-preview --features pdf` (and `archives`) a CI
   test+clippy leg; add clippy `-D warnings` for `sovera-extwasm`,
   `sovera-archive --features rar`, and `sovera-gui-android`;
   run `cargo test -p sovera-gui-android` somewhere (host seams)
   or document emulator-only execution as accepted.
7. Align JNI panic handling: wrap the five `jni.rs` exports in
   `catch_unwind` as `a11y.rs:247` already does; consider
   returning `Result` from `owned_fd_from_jint` instead of
   `assert!` (`saf.rs:273,281`), or record the trusted-caller
   assumption at the call site. Add `#![deny(unsafe_code)]` to
   `sovera-extwasm` for uniformity.
8. Fix the stale docs (§6): README crate counts and ADR range,
   `docs/README.md` M0 status, `docs/architecture.md` crate map,
   `docs/m6-security.md` SUP-1 "wildcards = deny" vs
   `deny.toml:120` warn, `release.yml:3-6` header vs the gated
   publish step (`:918`), and the stale mlua comment in
   `gui/app/Cargo.toml:24-28`.
9. Fuzzing: add the archive/path/protocol fuzz targets recorded
   as partial in `docs/m6-security.md:88` (nightly is iOS-only
   today), plus a hostile-archive corpus run (item 3d).

### P2 — hygiene

10. Decide per-crate `publish=false` intent for the 7 crates
    lacking it (§7) at version-bump time.
11. Reduce the three `clippy::too_many_arguments` allows
    (`js.rs:157,261`, `mount.rs:291`) by parameter objects when
    next touching those APIs; drop the `dead_code` allow in
    `sovera-tui/tests/support/mod.rs:10` if the helper shrinks.
12. Execute the `dist-workspace.toml` intent at M7
    (`dist init`) so the hand-written release archives converge
    with cargo-dist, per `release.yml:41-43`.
13. Decide on test-coverage measurement (tooling absent, §0) if
    M7 exit criteria will quote coverage; deepen the thinnest
    suites (`sovera-theme` 3, `sovera-hash` 8) opportunistically.

---

*Audit generated read-only from HEAD `baa6437`; the only file
written by this workstream is this report. CI evidence: run
`48374947318` (23/23 success, verified via `gh run view`).
Secret values were never read or printed; only secret names and
timestamps are reported.*
