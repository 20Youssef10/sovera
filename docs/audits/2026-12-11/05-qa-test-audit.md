---
date: 2026-12-11
category: episodes
tags: [audit, qa]
status: draft
---

# SOVERA QA / test-system audit (workstream 5) — static review

Owner: QA Lead (quality/qa-lead). Date: 2026-12-11. Tree at audit:
clean `main` @ `6cf8f14`, workspace `0.1.0-alpha.5`
(`Cargo.toml:42`). This report is the quality-gate view for the
full-codebase audit orchestrated in
`docs/audits/2026-12-11/00-orchestrator-plan-and-log.md`.

**Headline verdict: FAIL for GA sign-off; PASS-WARN as an internal
alpha.** The test estate is unusually broad for an alpha file manager
(365 `#[test]`/`#[tokio::test]` source occurrences in `crates/` +
`gui/`), the hard CI gates that do run are real (`--locked`,
`-D warnings`, `fail-fast: false`, no `#[ignore]` anywhere), and
several suites are genuinely well designed (VFS conformance,
companion-host subprocess tests, search result-set equality). But
four findings stop a QA sign-off: the SAF and archive VFS backends
never run the conformance suites that CI and CONTRIBUTING claim they
run; `gui/android`'s tests are never executed by CI at all; the one
true terminal end-to-end test can silently skip itself green; and
M6 is declared "complete" in the roadmap while M6's own exit
criteria (manual screen-reader journeys, TalkBack on two physical
devices, device performance numbers) are recorded unevidenced or
waived. No Critical-severity defect in the test system itself was
found; the High findings are false-green and false-claim risks,
which for a quality gate are the failures that matter.

Severity counts: **Critical 0, High 4, Medium 7, Low 6.**

## Scope

Inspected statically (read / grep / count only; no builds, no test
runs, no `clippy`, no `cargo` anything, per the orchestrator
constraints):

- All test code: inline `#[cfg(test)]` modules and `tests/`
  directories in the 13 `crates/` portable crates plus `gui/app`,
  `gui/native`, `gui/android` (`Cargo.toml:3-20` members); test
  counts by `#[test]` / `#[tokio::test]` grep per crate.
- `crates/sovera-testkit` in full: `src/lib.rs`, `src/conformance.rs`,
  `src/write_conformance.rs`, `src/memory.rs`, `src/scripted.rs`,
  `src/iso.rs`, `tests/conformance.rs`, `tests/write_conformance.rs`.
- Snapshot usage: all `insta::assert_snapshot!` sites
  (`crates/sovera-tui/tests/snapshots.rs`, `gui/app/tests/snapshot.rs`,
  `crates/sovera-tui/src/lib.rs:1549`); searched for `.snap` files,
  `insta.yaml`, `INSTA_*` environment settings (none found).
- `examples/` as fixtures: Rust WASM examples
  (`git-status-column`, `image-converter`), Lua examples
  (`lua-archive-lister`, `lua-bulk-tagger`, `lua-rename-planner`),
  TS example (`webdav-url-copier`), and where each is (or is not)
  exercised as a test fixture.
- CI gates: every job in `.github/workflows/ci.yml` (923 lines) and
  `.github/workflows/nightly.yml` (80 lines), including
  `continue-on-error`, `needs`, matrices, timeouts, and masked
  failures (`|| true`).
- Documentation claims: `docs/validation-2026-12-10.md`,
  `docs/validation-platforms-2026-12-10.md`, `docs/m6-performance.md`,
  `docs/m6-a11y-matrix.md`, `docs/m6-security.md` (fuzzing rows),
  `docs/roadmap.md` M0–M7 exit criteria, `README.md` platform/status
  claims, and the CI-gate table in `CONTRIBUTING.md:200-228`.
- Budget/timing tests in `crates/*/tests/budget_*.rs`,
  `crates/sovera-tui/tests/budgets.rs`, `gui/app/tests/budgets.rs`,
  and the inline timing assertions in `sovera-search`, `sovera-hash`,
  `sovera-a11y`, `sovera-core` hooks, `sovera-extwasm` companion tests.

Not read: `secrets/` contents (per constraints; presence only was
confirmed untracked upstream). `release.yml` was grep-checked for
test invocations only (0 `cargo test` hits); its deep audit belongs
to workstream 6.

## Method and counting rules

- Static review only. Every `path:line` below was verified by
  reading the cited lines (or the grep output showing them) at
  `6cf8f14`.
- Test counts are **source occurrences** of `#[test]` plus
  `#[tokio::test]` in `src/` and `tests/`, exactly the method of the
  prior validation audit (`docs/validation-2026-12-10.md:23-29`).
  They are not executed-test counts: feature-gated
  (`#![cfg(feature = "gui")]`, `--features saf`, `--features rar`),
  platform-gated (`#![cfg(unix)]`, `#[cfg(target_os = "android")]`)
  and silently-skipping tests are counted where they appear. The
  delta between occurrences and executions is itself a finding
  theme below.
- Estimated test-LOC ratio splits each file at its first
  `#[cfg(test)]` (the prior audit's stated approximation,
  `docs/validation-2026-12-10.md:30-33`) and counts `tests/` files
  wholly as test code. It is a depth heuristic, not coverage —
  there is no coverage tooling in the tree (see F-08/F-17).
- One library-behaviour fact was checked against primary docs:
  insta's snapshot-update semantics (cited at F-14).
- Prior validation counts (355 total at `baa6437`,
  `docs/validation-2026-12-10.md:114-132`) reconcile exactly with
  this audit's 365 at `6cf8f14`: the whole +10 delta is GUI crates
  (`gui/android` 10→15, `gui/app` 26→27, `gui/native` 13→17). The
  prior audit's *structural* findings (preview `pdf` never built,
  `gui/android` tests unexecuted, clippy blind spots) were
  re-verified at HEAD and still hold unless noted.

## Per-crate test inventory

| Crate | `#[test]` | `#[tokio::test]` | Total | `tests/` files | Est. test LOC % | Execution notes |
|---|---|---|---|---|---|---|
| sovera-a11y | 20 | 0 | 20 | — | 44% | inline only; runs in `core` + `android-contract` |
| sovera-archive | 18 | 5 | 23 | — | 23% | inline only, 10 modules; `rar` tests only in `archives-rar` job |
| sovera-core | 30 | 23 | 53 | budget_copy, budget_listing, budget_search | 43% | budgets re-run in `budgets-published` |
| sovera-ext | 42 | 19 | 61 | budget_invoke | 35% | Lua examples executed as fixtures (see Positives) |
| sovera-extwasm | 10 | 0 | 10 | budgets, companion | 40% | excluded from `core`; own job; no clippy (F-09) |
| sovera-hash | 6 | 2 | 8 | — | 30% | known-answer vectors except xxh3 (F-15) |
| sovera-preview | 10 | 0 | 10 | budget_preview | 21% | default features only in CI (F-09) |
| sovera-search | 7 | 5 | 12 | — | 38% | 2 doctests also run in `core` (`src/lib.rs:51,135`) |
| sovera-term | 11 | 19 | 30 | — | 28% | `src/main.rs` dispatch has **0** tests (F-10) |
| sovera-testkit | 4 | 12 | 16 | conformance, write_conformance | 14%* | *low % is expected: the "production" code is itself a fake |
| sovera-theme | 3 | 0 | **3** | contrast_lint | 63% | thinnest crate by count (F-15) |
| sovera-tui | 21 | 0 | 21 | budgets, keys, pty, snapshots | 21% | pty test can silently skip (F-04) |
| sovera-vfs | 22 | 17 | 39 | budget_listing | 38% | SAF tests (18 of the 39) only with `--features saf` |
| gui/android | 15 | 0 | 15 | — | 16% | **never executed in CI** (F-02) |
| gui/app | 27 | 0 | 27 | a11y, a11y_contract, budgets, extensions, keys, list_spike, snapshot | 45% | all 7 `tests/` files gated `#![cfg(feature = "gui")]` |
| gui/native | 17 | 0 | 17 | — | 10% | host seams tested; real JNI code is compile-only (F-02/F-07) |
| **Total** | | | **365** | 22 files + 1 support module | | +6 in `examples/` Rust WASM crates (never run, F-09 note) |

Thinnest coverage, risk-adjusted (not merely by count):

1. **sovera-theme (3 tests)** — the whole crate is 94 production
   lines of token data (`crates/sovera-theme/src/lib.rs:41-71`), so
   3 tests is proportionate to *today's* code; the risk is roadmap
   debt landing here untested: serde round-trip of `ThemeTokens`
   (`src/lib.rs:15-23`) is untested, and the 1.0 criteria promise
   "eight bundled themes" (`docs/roadmap.md:48`) against 3 bundled
   (F-15).
2. **sovera-preview (10 tests, 2 dead features)** — the `pdf` and
   `archives` features are never compiled in CI and never enabled
   by the GUI (F-09); effective coverage of shipped code is thinner
   than the count suggests.
3. **sovera-hash (8 tests)** — small surface, mostly well pinned by
   known-answer vectors; gaps are specific (xxh3 vector, BLAKE3
   checksum ambiguity, F-15).
4. **sovera-extwasm (10 tests)** — companion e2e tests are strong
   (see Positives) but the crate has no clippy gate and its
   `--release` size budget gates at 64 MiB against a 15 MB spec
   (F-09, F-11 context).
5. **gui/android (15 tests, 0 executed)** — by *executed* count this
   is the thinnest crate in the workspace: zero (F-02).
6. **sovera-archive per backend** — 23 tests spread over 5 format
   backends + guard/index/mount/write: `sevenz_backend` 1 test,
   `iso_backend` 1 test, `zip_backend` 2, `tar_backend` 2 (grep of
   `crates/sovera-archive/src/*_backend.rs`). The hostile-input
   guard tests are good (F-13, Positives); parser depth per format
   is the thinnest risk surface (F-08).

No crate is test-less. There are no `#[ignore]` attributes anywhere
in `crates/` or `gui/` (grep: 0 hits) — skipped tests are skipped
by feature/platform cfg or by silent `return`, not by attribute;
the silent-`return` cases are F-04 and the `rg` comparison in
`crates/sovera-core/tests/budget_search.rs:179-181,207-213`
(mitigated there by an always-on naive-scan gate,
`budget_search.rs:150-160`).

## CI gate inventory (job → hard / advisory)

"Hard" below means: failure fails the workflow conclusion in
`.github/workflows/ci.yml` as written. Whether a job is additionally
a *required status check* in branch protection is **not evidenced
in the tree** (no branch-protection configuration is checked in;
`CONTRIBUTING.md:202-204` says PRs are "judged on CI" and "the
workflow file wins"). 23 job instances in total (counting matrix
legs), matching the prior audit's run accounting
(`docs/validation-2026-12-10.md:13-18`).

| Job (legs) | Gates | Hard / advisory |
|---|---|---|
| `core` (5: ubuntu-latest, ubuntu-24.04-arm, windows-latest, windows-11-arm, macos-15-intel) | `cargo fmt --all --check` (`ci.yml:60`); clippy `-D warnings` over portable workspace (`ci.yml:75`); `cargo test … --all-targets` (`ci.yml:78`); doc tests (`ci.yml:81`); aarch64-apple-darwin `cargo check` on Intel leg (`ci.yml:83-87`) | **Hard**, `fail-fast: false` (`ci.yml:33`). Excludes sovera-gui, -gui-native, -gui-android, -extwasm (`ci.yml:75-78`) |
| `smoke` (1 ubuntu) | CLI JSON contracts via binary: `ls` schema/exit 6, `ext list`, `doctor`, `archive list` (`ci.yml:108-146`) | **Hard**; `needs: core` (`ci.yml:94`) |
| `gui-spike` (3: ubuntu, macos-15-intel, windows) | headless Slint tests incl. `list_spike` first (`ci.yml:189`), GUI clippy (`ci.yml:196`), full GUI suite (`ci.yml:199`), preview tests default-features (`ci.yml:202`) | **Hard**; `needs: core` |
| `i18n` (1 ubuntu) | pseudo-locale generation + string-freeze check (`ci.yml:214-217`), GUI suite twice incl. `SOVERA_GUI_LANG=pseudo` (`ci.yml:227,231`) | **Hard**; `needs: core` |
| `packaging` (2: ubuntu, windows) | shell syntax, YAML lint, renderer dry-runs, deb/rpm dry-runs, NSIS compile smoke (`ci.yml:243-286`) | **Hard** for workflow conclusion, but shallow: dummy binaries (F-12); no `needs:` (`ci.yml:233-240`) |
| `docs` (1 ubuntu) | lychee `--offline`, `fail: true` (`ci.yml:297-303`) | **Hard**; `needs: core` |
| `budgets` (1 ubuntu) | CLI breadth smoke (`ci.yml:325-367`), P-F1 (`ci.yml:370`), P-H1 (`ci.yml:373`), P-C1/P-C2 median `ls` < 300 ms (`ci.yml:375-394`) | **Hard**, including absolute timing asserts (F-11) |
| `security` (1 ubuntu) | `cargo deny check advisories licenses bans sources` (`ci.yml:422-423`) | **Hard**, deliberately blocking (comment `ci.yml:396-403`) |
| `budgets-published` (1 ubuntu) | 8 budget/contrast test binaries `--nocapture` tee'd to step summary (`ci.yml:450-468`); debug P-B1 size print (`ci.yml:474-505`) | **Mixed**: correctness + 5 s sanity asserts hard; absolute spec numbers published only; P-B1 debug step explicitly non-gating (`if: always()`, `\|\| true`, `ci.yml:474-492`) |
| `tui` (1 ubuntu) | `cargo test -p sovera-tui` (`ci.yml:529`) + clippy (`ci.yml:532`) | **Hard**, except the pty test inside it can silently skip green (F-04) |
| `extwasm` (2: ubuntu, windows) | companion tests (`ci.yml:568`), release build + `--help` exit 0 (`ci.yml:570-581`), Rust WASM examples built + artefact asserted (`ci.yml:583-593`), TS example via pinned Javy (Linux required, Windows leg skips, `ci.yml:598-618`) | **Hard**; no clippy step (F-09) |
| `archives-rar` (1 ubuntu) | `cargo test -p sovera-archive --features rar` (`ci.yml:648-651`) | **Hard** when the crate dir exists; self-skips otherwise (`ci.yml:650-654`); no clippy (F-09) |
| `android-contract` (1 ubuntu) | host tests + clippy for a11y/vfs/gui-native/testkit (`ci.yml:700-704`); `--features saf` tests + clippy (`ci.yml:710-714`) | **Hard**; the SAF *conformance* claim in its comments is false (F-01) |
| `android-build` (1 ubuntu) | NDK cross-compile 3 ABIs (`ci.yml:782`), Gradle APK assembly, checksum/sign when secrets present (`ci.yml:787-850`) | **Hard**; signing steps conditional on secret presence by design |
| `android-ui` (1 ubuntu) | emulator API 35 x86_64 tree/label/role smoke (`ci.yml:890-896`), budget-harness unit tests (`ci.yml:898`) | **Hard** for the smoke itself; the sample budget report step is `continue-on-error: true` (`ci.yml:904-910`) and artefact upload is `if-no-files-found: warn` (`ci.yml:922`) — both honestly labelled informational |
| `ios-nightly` (nightly.yml, 1 macos-15-intel) | `cargo check` aarch64-apple-darwin (`nightly.yml:58-61`) and best-effort aarch64-apple-ios probe (`nightly.yml:69-72`) | **Advisory by design**: job-level `continue-on-error: true` (`nightly.yml:28`) plus per-step `continue-on-error: true` (`nightly.yml:60,71`); header states it never gates (ADR-0014) |

Platform coverage vs the four GA platforms
(`README.md:44-47`: Windows 10/11 x86_64+aarch64, macOS 12+
universal, Linux kernel 5/glibc 2.31+ x86_64+aarch64, Android
API 26+ arm64-v8a/armeabi-v7a/x86_64):

- **Linux**: x86_64 and aarch64 both *test* in `core`
  (`ci.yml:36-37`). GUI/TUI legs are x86_64-only.
- **Windows**: x86_64 and ARM64 both *test* in `core`
  (`ci.yml:38,44`). GUI leg x86_64 only.
- **macOS**: x86_64 *tests*; **aarch64-apple-darwin is
  compile-only** (`cargo check`, `ci.yml:83-87`) — no test executes
  on Apple Silicon anywhere in CI (F-07).
- **Android**: 3 ABIs *compile* (`ci.yml:736,782`); runtime
  evidence is one API 35 x86_64 emulator smoke (`ci.yml:893-896`).
  No API 26 leg (the documented minimum), no ARM emulator/device
  leg (F-07).
- **iOS**: optional per ADR-0014; nightly check-only and
  continue-on-error (correctly non-gating).

## Findings (severity-ordered)

### F-01 — High: SAF and archive VFS backends never run the conformance suites CI claims they run

`crates/sovera-testkit/src/lib.rs:44-94` implements a complete
SAF seeding surface (`saf_fixture::SafFixtureWriter`, gated
`#[cfg(all(feature = "saf", unix))]`, `lib.rs:44-61`) expressly so
"the same contract checks run against SAF, local and in-memory
backends" (`lib.rs:55-57`). **No call site exists**: grep for
`assert_read_dir_contract` / `assert_write_contract` finds only
`LocalBackend` and `MemoryVfs` invocations
(`crates/sovera-testkit/tests/conformance.rs:47,57`,
`tests/write_conformance.rs:16,28`, plus the trivially-delegating
scripted wrapper at `write_conformance.rs:37`). The SAF
`FixtureWriter` impl is dead code — compiled with `--features saf`,
never called.

Yet the CI comment asserts the opposite —
"Enable it explicitly … so the Java-free SAF contracts actually
run on every PR" (`.github/workflows/ci.yml:706-709`), the step is
named "Test SAF backend and conformance (feature saf)"
(`ci.yml:710-711`), and `CONTRIBUTING.md:222` repeats "including
the `saf` feature conformance suite". What `--features saf`
actually runs is `sovera-vfs`'s own SAF unit tests (which are
good — see Positives) and the unchanged Local/Memory conformance
tests. The same gap applies to `ArchiveBackend`
(`crates/sovera-archive/src/backend.rs:111`, the fifth production
`VfsBackend` impl): it has no `FixtureWriter` impl and no
conformance invocation at all; its coverage is 3 backend tests
(`backend.rs:530,573,632`) plus per-format unit tests.

Why it matters: SAF is the Android GA platform's storage path
(`README.md:47`) and the archive backend is a mounted user-facing
backend. Trait-contract drift in either (Compare policy, rename
replacement, hidden/extension derivation, NotFound mapping) passes
CI green today, and the in-tree documentation actively assures a
reviewer that it cannot. This is a false-green documentation bug
compounded by dead test infrastructure that looks load-bearing.

Mitigating evidence (why High, not Critical): `SafBackend` has 18
tests against an in-memory JNI fake with fault injection —
revoke/deny/unsupported paths included
(`crates/sovera-vfs/src/saf.rs:1436-1462,1464-1501`,
fake at `saf.rs:1004-1205`). The contract surface is tested; it is
just not tested *by the shared suite*, so cross-backend divergence
is exactly what escapes.

### F-02 — High: `gui/android` tests are never executed by any CI job

`gui/android` contains 15 test functions (`seams.rs` 6, `mobile.rs`
7, `lib.rs` 2 by grep) and is excluded from every portable job
(`ci.yml:75,78,81`) and only *compiled* (release lib, via
`cargo ndk … build --release --lib`, `ci.yml:782`) in
`android-build`. There is no `cargo test -p sovera-gui-android`
anywhere in `ci.yml` (grep: 0 hits) — the prior audit found the
same at `baa6437` (`docs/validation-2026-12-10.md:165-170`) and it
is unchanged at `6cf8f14`, with 5 more tests added since.

Consequences: (a) the tests can bit-rot undetected — `cargo build
--lib` does not even type-check `#[cfg(test)]` code, so a compile
break in them is invisible; (b) the portable "seams" half of the
crate (the part designed to be host-testable,
`gui/android/src/seams.rs`) gets no host regression signal; (c)
the real JNI-adjacent code (`#[cfg(target_os = "android")]`,
`gui/android/src/lib.rs:16,38`) is compile-only on the host and
runtime-exercised only by the emulator tree smoke. Android is a
GA platform (`README.md:47`); its Rust test suite should not be
the one suite in the workspace that CI never runs.

### F-03 — High: M6 declared complete while its own exit criteria are unevidenced

`docs/roadmap.md:3` opens "M6 — Hardening, complete (with recorded
waivers)" and `README.md:13` repeats "M6 — Hardening complete,
with recorded waivers (pre-alpha)". The M6 exit criteria themselves
require "**Full accessibility matrix pass on all GA platforms; full
performance suite sign-off against every budget**"
(`docs/roadmap.md:19`). The evidence documents record:

- Manual desktop screen-reader journeys (Narrator/JAWS, VoiceOver,
  Orca, terminal SR): "**Not evidenced** — owner to execute",
  owner waiver "*none recorded*"
  (`docs/m6-a11y-matrix.md:86-88`).
- Android TalkBack journeys 1–7 on two physical devices: "**OPEN
  (carried from M4)**", no device evidence exists, WCAG 2.2 AA for
  mobile explicitly "not granted"
  (`docs/m6-a11y-matrix.md:31,41-51`), with the sign-off block
  concluding "sign-off not granted" (`m6-a11y-matrix.md:92-94`).
  The M4 exit criterion requiring TalkBack "at least two physical
  devices" (`docs/roadmap.md:17`) is likewise still open.
- Physical-device performance (D1/D2/M1): deferred under waiver
  M6-PERF-01 (`docs/m6-performance.md:34`); the hardware handoff
  checklist is entirely unchecked (`m6-performance.md:97-120`),
  including the manual GUI RSS procedure (`m6-performance.md:72-88`).

The evidence docs are commendably honest — the failure is at the
milestone-claim layer. "Complete with waivers" in the roadmap
banner has collapsed three different states (CI-evidenced,
waived-with-date, unevidenced-without-waiver) into one word, and
the a11y matrix's own definition of done requires every manual row
to be evidenced *or explicitly waived with a date* — "silence is
not a waiver" (`docs/m6-a11y-matrix.md:74-79`) — yet no waiver is
recorded at `m6-a11y-matrix.md:88`. As QA gatekeeper I cannot sign
an exit criterion whose evidence file says "sign-off not granted".
This also propagates: `README.md:13` tells external readers the
M6 items "are green in GitHub Actions", which is true of CI
publication and false as a reading of the exit criteria.

### F-04 — High: the PTY end-to-end test can skip itself green inside a named gate

`crates/sovera-tui/tests/pty.rs` is the only test that launches
the real `sovera tui` binary in a pseudo-terminal. It returns
success (pass) in two situations: the binary was not built
(`pty.rs:63-66`, "skipping PTY test"), and the built binary does
not expose the `tui` subcommand (`pty.rs:101-106`, the
"transition guard"). The `tui` CI job runs only
`cargo test -p sovera-tui` (`ci.yml:529`) — it never builds
`sovera-term` first. The binary the test looks for
(`./target/debug/sovera`, `pty.rs:22-35`) can therefore only
appear via the shared rust-cache restored from the `core` job
(`ci.yml:526`); on a cache miss the sole terminal e2e test
silently passes without running. Worse, the transition guard
converts a real regression (extra field — "tui subcommand removed")
into a pass: clap's "unrecognized subcommand" output triggers the
skip path.

`CONTRIBUTING.md:219` meanwhile lists "pty … tests" as what the
`tui` job gates. A gate that can be green without the test
executing is worse than no gate, because it manufactures
confidence. (The in-test `#[cfg(unix)]` at `pty.rs:11` is a
legitimate platform gate; the two `return` skips are not.)

### F-05 — Medium: `MemoryVfs` fidelity gaps mask real-backend bugs; write-conformance Compare check is tautological

`MemoryVfs` is the default fake across the workspace
(`sovera-core` budgets, `sovera-ext` Lua/JS/gateway tests,
`sovera-ext/tests/budget_invoke.rs:22`). Its divergences from
`LocalBackend` are documented in-code but consequential:

- `modified` is always `None` (`crates/sovera-testkit/src/memory.rs:535,548`)
  vs Local's real mtime (`crates/sovera-vfs/src/local.rs:313-317`).
  Any consumer bug in time-sorting or in the Compare conflict
  policy is invisible behind the fake.
- Writers commit buffered bytes on flush, shutdown **or drop**
  (`memory.rs:477-506`, with an explicit test pinning drop-commit
  at `memory.rs:731-747`); a real `File` truncates on open and
  loses unflushed data. Caller bugs that forget to flush pass
  against Memory and lose data against Local.
- `RemoveMode::Trash` behaves as permanent removal
  (`memory.rs:273-276`) vs Local's recycle-bin path
  (`local.rs:142-168`).
- Listings are always name-sorted (`memory.rs:241`); Local returns
  raw `readdir` order (`local.rs:78-98`). A face that forgets to
  sort passes Memory-backed tests and renders nondeterministically
  in production.

The conformance suite inherits the blind spot: the Compare check
derives its expectation from the backend's *own* reported metadata
(`existing.size != source_meta.size || existing.modified !=
source_meta.modified`, `crates/sovera-testkit/src/write_conformance.rs:326-358`).
Against Memory (both mtimes `None`, same size) the expected result
is "skip", and the suite passes — encoding the fake's missing
timestamps as contract. Against Local, whose mtimes are
second-resolution (`local.rs:317`), the same self-derived
expectation usually also lands on "skip". A backend that always
reported equal metadata would pass the Compare check while never
copying. The check proves policy *dispatch*, not policy
*correctness*.

### F-06 — Medium: conformance-suite and `ScriptedVfs` coverage holes

The read suite checks exactly: expected names (set-compared, order
free), POSIX hidden flags, extensions, dir-kind/listability,
unknown-path `NotFound`, two file sizes, a 1,000-entry unique
listing, and a unicode round-trip
(`crates/sovera-testkit/src/conformance.rs:129-155`). The write
suite checks: create-dir (incl. orphan non-recursive → `NotFound`),
metadata kind/size/name/extension/hidden, binary round-trip,
rename + rename-replaces-occupied, all four copy policies,
copy-to-missing-destination, permanent remove
(`write_conformance.rs:43-54`). That is a solid core — and these
holes remain:

- **No `RemoveMode::Trash` check** in either suite (only
  `check_remove_permanent`, `write_conformance.rs:391-419`), so
  the Trash/Permanent distinction — the most user-visible remove
  semantic — has no cross-backend contract.
- **No symlink, permission-denied, `read_only`, or
  modified-presence check** in the read suite. Local's symlink
  reporting (`local.rs:294-306`, tested only in Local's own unit
  test at `local.rs:403-441`, Unix-only) and its
  `PermissionDenied` mapping (`local.rs:339`, untested anywhere —
  no chmod-based test exists in the tree) have no contract.
- **No error-path checks** for copy from a missing source, rename
  of a directory subtree, `open_write` on a directory or under a
  missing parent, or `open_read` on a directory.
- **`ScriptedVfs` scripts only `read_dir`** (`crates/sovera-testkit/src/scripted.rs:28-30,62-79`);
  every other operation delegates silently (`scripted.rs:81-118`).
  It cannot inject the metadata/write/copy failures that transfer
  and ops-engine error paths need tested. It also wraps only
  `MemoryVfs` (`scripted.rs:39`), so scripted behaviour can never
  be exercised against Local/SAF/Archive.
- **The delay script is unasserted**: `scripted_delay_completes`
  (`crates/sovera-testkit/tests/conformance.rs:87-94`) uses
  `DelayMillis(1)` and asserts only completion + listing — a
  no-op sleep implementation passes.

### F-07 — Medium: platform execution gaps against the four GA platforms

- **macOS aarch64 (GA, `README.md:45` "Universal: aarch64 +
  x86_64")**: compile-checked only (`ci.yml:83-87`); no test
  binary executes on Apple Silicon in any job. The `gui-spike`
  comment still claims "Apple Silicon is still covered by the
  core matrix's macos-latest leg" (`ci.yml:164-166`) — there is no
  `macos-latest` leg in the matrix (`ci.yml:35-44`); the leg it
  refers to was replaced by `macos-15-intel` + the cross-check.
- **GUI on ARM**: `gui-spike` runs x86_64 legs only
  (`ci.yml:161-168`) — no Windows-ARM or Linux-aarch64 GUI test
  execution, though both arches test in `core`.
- **Android runtime**: one API 35 x86_64 emulator
  (`ci.yml:893-896`) vs documented minimum API 26 and three ABI
  targets (`README.md:47`, compile legs `ci.yml:736`). No API 26
  or ARM runtime leg exists; physical-device evidence is the
  manual TalkBack item in F-03.
- **TUI pty**: Unix-only by construction (`pty.rs:11`); the
  Windows terminal face has scripted-key/snapshot coverage but no
  pty round-trip leg. Acceptable if recorded as a waiver; it is
  currently unrecorded.

The Intel-macOS runner choice is explained in-tree (arm64 runners
were queue-cancelled, `ci.yml:39-42`) — the gap is operational,
but the *claim* layer (F-16) has not caught up.

### F-08 — Medium: no fuzzing, property testing, mutation testing, or coverage measurement anywhere

Grep across all manifests and workflows: 0 hits for
`cargo-fuzz`/`libfuzzer`, `proptest`, `quickcheck`, `cargo-mutants`,
`tarpaulin`/`llvm-cov`/`codecov`, `nextest`. There is no `fuzz/`
directory and no coverage step. The project records this honestly
as partial — "Continuous fuzzing in nightly CI … **Not yet
implemented** as fuzz targets: `nightly.yml` is informational (iOS)
today and carries no fuzz jobs" (`docs/m6-security.md:88`), and
"a dedicated hostile-corpus fixture run … is not yet a CI
artefact" (`m6-security.md:86`).

Proportionality for an alpha file manager: full mutation testing
and 90% coverage gates would be disproportionate; fuzzing three
specific surfaces would not be. The archive parsers
(zip/tar/7z/rar/iso under `crates/sovera-archive/src/`), the
`VfsPath` parser (`crates/sovera-vfs/src/path.rs`), and the
companion JSONL protocol (`crates/sovera-ext/src/protocol.rs`,
`crates/sovera-extwasm/tests/companion.rs`) all consume
attacker-shaped bytes and are the classic fuzz-first targets;
the in-tree `nightly.yml` is the natural (currently iOS-only,
continue-on-error) home, mirroring its existing advisory pattern
without making it a merge gate. Property tests are similarly
cheap wins for `VfsPath` parse/join round-trips, the archive
entry-name guard (`guard.rs:72-87`), and fuzzy-score ordering
invariants (`crates/sovera-search/src/lib.rs:141-147`). Without
any coverage tooling, additionally, no coverage percentage can be
quoted for M7 — the prior audit already flagged that quoting one
would be unevidenced (`docs/validation-2026-12-10.md:569-571`).

### F-09 — Medium: feature-flag blind spots — preview features never compiled; three crates lack any clippy gate

- **`sovera-preview`**: the `archives` feature's only
  implementation (`crates/sovera-preview/src/render.rs:222-237`)
  is never compiled in CI — both preview invocations run with
  default features (`ci.yml:202`, `ci.yml:460`) — and the GUI
  depends on `sovera-preview` with no features enabled
  (`gui/app/Cargo.toml:28` → workspace dep `Cargo.toml:95`), so
  shipped ZIP previews always take the empty-list fallback
  (`render.rs:240-243`). The crate docs state this honestly
  (`crates/sovera-preview/src/lib.rs:23-24`), but the code path is
  dead in every build that matters and its tests (there are none
  for `archive_entries`) cannot catch a zip-9 API break. The
  **`pdf` feature is declaration-only**: it pulls
  `pdfium-render` (`crates/sovera-preview/Cargo.toml:20,25`) but
  no code references it; the crate docs confirm "no version of
  this crate links libpdfium" (`src/lib.rs:20-22`). Roadmap M3
  still describes the preview pane as "(pdfium-render, syntect,
  pulldown-cmark, native player bridge)" (`docs/roadmap.md:16`) —
  the M3 criterion as written is met only for the descriptor, not
  for PDF rendering.
- **Clippy blind spots**: `sovera-extwasm` has no clippy step in
  any job (its job runs test + release build + `--help` only,
  `ci.yml:567-581`); `archives-rar` runs tests without clippy
  (`ci.yml:648-651`), so the `unrar` FFI feature code is not
  lint-gated; `sovera-gui-android` has no clippy step anywhere.
  `cargo fmt --all --check` (`ci.yml:60`) covers formatting for
  all of them; lint does not.
- **Rust WASM examples**: `examples/extensions/git-status-column`
  and `image-converter` carry 6 unit tests between them (grep),
  but CI only *builds* them for `wasm32-wasip1` and asserts the
  `.wasm` exists (`ci.yml:583-593`); their host tests never run
  anywhere. (The Lua examples, by contrast, are executed as
  fixtures — see Positives.)

### F-10 — Medium: CLI binary dispatch (`main.rs`) has no tests; binary e2e lives only as YAML shell scripts covering a subset

`crates/sovera-term/src/main.rs` (507 lines, 18 top-level
subcommands from `Ls` at `main.rs:51` through `Pick` at
`main.rs:303`) contains no `#[cfg(test)]` module at all (grep: 0).
The 30 `sovera-term` tests exercise library functions
(`ls_json`, ext/library helpers) below the argv layer. The only
binary-level coverage is inline bash/python in two CI jobs:
`smoke` (`ci.yml:108-146`: `ls`, `ext list`, `doctor`,
`archive list`, missing-path exit 6) and the `budgets` breadth
smoke (`ci.yml:325-367`: `mkdir`, `cp`, `hash`, `find`, `grep`,
`rm`, `tui --help`, `pick --help`, no-subcommand exit 2). Top-level
commands never exercised through the binary in CI include `tree`,
`stat`, `du`, `mv`, `rename`, `verify`, and `archive extract` —
their clap wiring, JSON field names, and exit codes can regress
while every test stays green. Because the e2e assertions exist
only inside YAML, they cannot be run via `cargo test` locally,
are duplicated in spirit across the two jobs, and mix contract
assertions with timing budgets in one script.

### F-11 — Medium: wall-clock timing gates run under the parallel test harness on shared runners

Hard timing asserts (all in debug profile, all shared-runner):

- CLI: median of 10 `ls` invocations < 300 ms
  (`.github/workflows/ci.yml:382-393`).
- Fuzzy filter 100k names < 500 ms
  (`crates/sovera-search/src/lib.rs:448`, gated via `ci.yml:370`).
- Hash 16 MiB < 3 s (`crates/sovera-hash/src/lib.rs:363`, gated via
  `ci.yml:373`).
- TUI state creation and 60 keys each < 500 ms
  (`crates/sovera-tui/tests/budgets.rs:24-25,59-62`).
- GUI budgets < 1500/500/6000 ms (`gui/app/tests/budgets.rs:37-41`),
  with the honest single-thread workaround documented at
  `budgets.rs:8-11`.
- Companion epoch timeout window: ≥ 4 s and < 10 s for a ~5 s
  epoch (`crates/sovera-extwasm/tests/companion.rs:168-175`).
- Hook budget enforcement: elapsed < 1400 ms against a 500 ms
  budget (`crates/sovera-core/src/hooks.rs:301-304`).

Mitigations already present: bounds are generous multiples of
spec targets, the P-F1/P-H1 gates run as single-test invocations
(`ci.yml:369-373`), the GUI budgets co-locate probes in one
thread (`gui/app/tests/budgets.rs:8-11`), and the `budgets`
job's median sampling is preceded by an untimed warm run
(`ci.yml:381`). Residual risk: no CI job sets `--test-threads=1`,
so the remaining budget tests measure wall-clock while sibling
tests contend for the same runner — the exact contamination the
TUI budget file itself cites when avoiding RSS sampling
(`crates/sovera-tui/tests/budgets.rs:103-107`). These gates will
flake eventually; when they do, the likely human response is to
raise the bound or retry — either quietly devalues the gate. The
published-budgets philosophy
(`docs/m6-performance.md:9-26`, sanity ceilings "must never be
quoted as the targets being met") is the right model; the
pre-existing absolute gates (P-C/P-F/P-H/TUI/GUI) sit outside it
by historical accident rather than by recorded decision.

### F-12 — Low: packaging gate validates structure with dummy binaries

The `packaging` job's deb/rpm dry-runs feed the builders stub
shell-script binaries (`#!/bin/sh` written to `/tmp/bin/sovera`,
`ci.yml:262-264`) and its NSIS smoke compiles empty placeholder
executables (`'' | Set-Content staging/sovera{,-extwasm,-gui}.exe`,
`ci.yml:283-286`). The job honestly describes itself as
"validation"/"dry-runs" (`CONTRIBUTING.md:214`), and the prior
artefact audit showed what this cannot catch: the published
alpha.1 desktop archives contained no GUI binary at all while
every structural gate was green
(`docs/validation-platforms-2026-12-10.md:116-128`). A content
assertion (expected binary set per artefact) would close the
class; the deep packaging findings belong to workstream 6.

### F-13 — Low: ISO reader is tested only against a same-project ISO writer

`crates/sovera-testkit/src/iso.rs` builds minimal ISO9660 images
for the archive tests (header `iso.rs:4-11` is candid that "this
module emits just enough of the format for the reader in
`sovera-archive` to exercise"). The builder's own test asserts
only PVD magic bytes and substring presence (`iso.rs:288-297`).
All three archive-side consumers build fixtures with the same
function (`crates/sovera-archive/src/backend.rs:637`,
`mount.rs:458`, `iso_backend.rs:252`). Reader and writer share
one author's interpretation: a mutual misconception (e.g. Rock
Ridge `NM` handling, `iso.rs:272-280`) passes both sides while
failing on real-world images. One externally-produced ISO fixture
(xorriso/osirrox, or a checked-in reference image with a recorded
provenance) would break the circularity. The other formats do
not have this problem — zip/tar/7z tests round-trip through the
upstream libraries (`zip_backend.rs`, `tar_backend.rs`,
`sevenz_backend.rs` tests).

### F-14 — Low: snapshot rigour — adaptive GUI signature, single-viewport TUI matrix

Insta usage itself is sound: 10 inline `assert_snapshot!` sites
(4 in `crates/sovera-tui/tests/snapshots.rs:80,124,170,239`, 5 in
`gui/app/tests/snapshot.rs:108,135,157,172,211`, 1 in
`crates/sovera-tui/src/lib.rs:1549`), no `.snap` files in the tree
(find: none), no `INSTA_*` overrides anywhere (grep: 0). Per the
insta documentation, the default update mode is `auto`, which
becomes `no` "for CI environments", so a changed snapshot fails
CI rather than self-accepting (docs.rs, *insta crate
documentation*, "Updating snapshots":
<https://docs.rs/insta/latest/insta/>). The TUI snapshots are full
80×24 buffer dumps accompanied by semantic assertions
(`crates/sovera-tui/tests/snapshots.rs:8-15,67-73`) — a positive
pattern. Weaknesses:

- The GUI "snapshot" is a 7-field signature that elides `root` and
  `status` (`gui/app/tests/snapshot.rs:73-82`) and maps the theme
  id onto a coarse class (`snapshot.rs:47-58`); the high-contrast
  test *searches* six candidate ids until one is accepted
  (`snapshot.rs:34-41,188-203`) instead of pinning the contract
  id `sovera.high-contrast`
  (`crates/sovera-theme/src/lib.rs:62`). The test adapts to the
  implementation; a theme-id rename regression would pass.
- TUI snapshots cover exactly one viewport (80×24,
  `snapshots.rs:25-26`): no narrow-terminal, resize, or
  wide-Unicode rendering cases, where ratatui layout bugs
  typically live.

### F-15 — Low: small-crate known-answer and contract gaps

- **xxh3 has no known-answer vector**: SHA-256/MD5/SHA-1/BLAKE3
  are pinned to published vectors
  (`crates/sovera-hash/src/lib.rs:267-291`), but xxh3 is checked
  only for length and self-stability (`lib.rs:292-294`). An
  endianness bug in the `to_be_bytes` finish path (`lib.rs:132`)
  would pass. One published xxh3-64 vector closes this.
- **Checksum-file algorithm ambiguity untested**:
  `parse_checksum_file` infers SHA-256 for any 64-hex digest
  (`lib.rs:216-222`); BLAKE3 is also 64 hex (`lib.rs:67`) and can
  never be inferred. The behaviour is undocumented in the test
  suite (`lib.rs:330-352` covers SHA-256 lines only) and a
  mislabelled BLAKE3 checksum file would silently verify as
  SHA-256-shaped. At minimum this needs a pinning test and a doc
  sentence.
- **Theme serde contract untested**: `ThemeTokens`/`Theme`
  derive `Serialize`/`Deserialize` (`crates/sovera-theme/src/lib.rs:15,27`)
  with no round-trip or malformed-input test; the contrast lint's
  hex parser (`crates/sovera-theme/tests/contrast_lint.rs:25-39`)
  is the only consumer-side validation and it lives in the test.

### F-16 — Low: CI/documentation comment drift (claims layer)

- `ci.yml:164-166` claims Apple Silicon GUI coverage via a
  `macos-latest` core leg that no longer exists (now
  `macos-15-intel` + compile-only cross-check, `ci.yml:35-44,83-87`).
- `ci.yml:628-630` describes `archives-rar` as self-skipping
  "until sovera-archive (M5-A) exists" — the crate exists; the
  step's directory check (`ci.yml:650`) is vestigial.
- `ci.yml:536-540` describes the Windows extwasm leg as "build +
  `--help`" smoke, but the step runs the full companion test
  suite there (`cargo test -p sovera-extwasm`, `ci.yml:568`)
  — drift in the harmless direction, still drift.
- `README.md:48` promises iOS "simulator builds in nightly CI";
  `nightly.yml:58-72` performs only `cargo check` probes (one for
  `aarch64-apple-darwin`, one best-effort `aarch64-apple-ios`),
  all `continue-on-error`. There is no simulator build artefact.
  Impact is low (iOS is explicitly optional, ADR-0014) but the
  README overstates even the advisory coverage.

### F-17 — Low: `budgets-published` single-step design loses later measurements on first failure; no coverage baseline exists to trend against

All eight published-budget binaries run in one bash step under
`set -euo pipefail` (`ci.yml:452-468`): the first failing test
aborts the step, so the step-summary publication
(`ci.yml:494-505`) shows a prefix of the budget set and the
remaining `BUDGET` lines — the job's entire purpose — are lost
for that run. Splitting per-binary steps (or appending
`|| true` per line with an aggregate failure flag) preserves the
evidence. Separately, with no coverage tooling anywhere (F-08),
there is no baseline against which M7 could quote or trend
coverage; the first coverage run should be informational in
nightly, mirroring the iOS pattern.

## Positive controls (keep these)

1. **Conformance-suite architecture**: shared suites return
   failures as contextual strings instead of panicking, so several
   backends can be compared in one test
   (`crates/sovera-testkit/src/conformance.rs:6-10,129-155`;
   `write_conformance.rs:21-61`). The *design* is right; F-01/F-06
   are about its deployment, not its concept.
2. **Write-contract breadth**: all four conflict policies, binary
   round-trip (`\0binary\xffpayload`), rename-replaces-occupied,
   copy-to-missing-destination under Skip
   (`write_conformance.rs:142-419`).
3. **Companion-host end-to-end tests**: real subprocess spawned
   via `CARGO_BIN_EXE` with a background reader thread and
   receive timeouts instead of unbounded blocking
   (`crates/sovera-extwasm/tests/companion.rs:30-94`), an
   infinite-loop guest proving the epoch trap fires and the host
   survives (`companion.rs:139-192`), and protocol-v2 host-call
   interleaving (`companion.rs:257-372`). This is the model the
   PTY test (F-04) should follow.
4. **Search correctness over search speed**: result-set equality
   against an independent naive scan always, and against `rg`
   when present (`crates/sovera-core/tests/budget_search.rs:150-206`)
   — correctness gates, timings published, exactly the ADR-0018
   D4 philosophy (`docs/m6-performance.md:16-18`).
5. **Examples as executable fixtures**: the three Lua examples are
   run through real hosts built from their own manifests with
   exactly their declared grants, including a read-only denial
   assertion (`crates/sovera-ext/src/lua.rs:684-830`). Example
   rot is caught by the ext suite.
6. **Honest budget labelling**: shared-runner numbers are labelled
   as such everywhere they appear — job comments
   (`ci.yml:425-432,499-501`), test headers
   (`crates/sovera-extwasm/tests/budgets.rs:7-16`), and the
   waiver text itself (`docs/m6-performance.md:34`). The contrast
   lint prints every ratio it asserts
   (`crates/sovera-theme/tests/contrast_lint.rs:66-90`).
7. **Hostile-archive unit tests**: bomb ratio+size rule, traversal
   name rejection, tar traversal at the header level, counting
   reader caps (`crates/sovera-archive/src/guard.rs:194-251`,
   `tar_backend.rs:251-260`).
8. **SAF fault-injection fake**: the in-tree `MemoryJni` supports
   deny/revoke/unsupported injection and the tests assert typed
   error mapping per operation (`crates/sovera-vfs/src/saf.rs:1004-1205,1436-1622`)
   — the strongest single-backend suite in the tree; F-01 asks
   only that the shared suite also run against it.
9. **CI hygiene**: `--locked` on every cargo invocation,
   `fail-fast: false` on all matrices, per-job `timeout-minutes`,
   formatting checked before compilation (`ci.yml:58-60`),
   clippy `-D warnings` in five jobs, pinned Javy CLI with a
   verified asset name (`ci.yml:595-608`), zero `#[ignore]`
   attributes in the tree.
10. **Self-critical evidence docs**: `m6-security.md:86-89` and
    `m6-a11y-matrix.md:39-51` record partial/open items plainly.
    The QA failures in F-03/F-08 are at the claim layer, not
    because the underlying records hide anything.

## Not verified (needs execution, devices, or out-of-tree state)

Everything below is a *claim in docs or config* that this static
audit could not execute, per the no-build constraint:

- **All green-CI claims**: `README.md:13` ("are green in GitHub
  Actions"), `docs/roadmap.md:3` ("GitHub Actions is green across
  all 23 jobs"), and the historical run cited by the prior audit
  (`docs/validation-2026-12-10.md:13-18`, run `48374947318` at
  `baa6437`). No `gh` run was inspected and no test was executed
  for this report; whether the tree at `6cf8f14` is green, and
  *which* tests execute inside it (feature/platform cfg subsets,
  cache-dependent PTY behaviour per F-04, runner-dependent `rg`
  presence per `budget_search.rs:179-181`), cannot be determined
  statically.
- **Executed-test counts**: the 365 figure is source occurrences.
  The executed subset per job (e.g. SAF tests only under
  `--features saf`, GUI tests only under `--features gui` on the
  gui-spike/i18n legs, `rar` tests only in `archives-rar`) was
  mapped from config, not observed.
- **Snapshot outcomes**: whether the 10 inline insta snapshots
  currently match their implementations (the CI-mode behaviour
  cited in F-14 is from upstream docs, not from a run here).
- **Doctests**: 2 real doctests exist in `sovera-search`
  (`src/lib.rs:51,135`); whether they pass is execution-only.
- **Performance numbers**: every `BUDGET` line, the P-C1/P-C2
  median gate, and all D1/D2/M1 device targets (waived,
  `docs/m6-performance.md:34`). Nothing in this audit validates
  or refutes any timing claim.
- **Accessibility runtime behaviour**: spoken output, focus
  traps, and live-region announcements on Narrator/JAWS/
  VoiceOver/Orca/TalkBack are manual evidence by design
  (`docs/m6-a11y-matrix.md:8-17`); emulator tree smoke was not
  re-run. Physical-device TalkBack journeys 1–7 remain open
  (F-03).
- **Android runtime**: APK install/launch on API 26 or ARM
  hardware, SAF grant flows against a real Storage Access
  Framework, and the `gui/android` test suite's compilability
  (F-02) all require a device/emulator or a CI run.
- **macOS aarch64 runtime**: compile-only coverage (`ci.yml:83-87`);
  no execution.
- **Branch-protection required checks**: which of the 23 job
  instances actually block merge lives in GitHub repository
  settings, not in the tree (see gate-inventory header).
- **Release-artefact contents** for alpha.4/alpha.5: the
  validation-platforms audit covers alpha.1 downloads only
  (`docs/validation-platforms-2026-12-10.md:3-7`); current
  artefacts were not downloaded or executed.
- **Fuzz/mutation/coverage absence** is grep-verified for the
  tree and workflows at HEAD; absence in *scheduled* external CI
  (if any exists outside `.github/workflows/`) cannot be seen
  from the repo.

## Top-10 remediation list (priority order)

Effort: S ≈ hours–1 day, M ≈ days, L ≈ week+. Ordered by
false-green risk removed per unit effort, not by severity alone.

1. **Wire SAF (and a read-only subset for Archive) into the shared
   conformance suites; delete or use the dead `SafFixtureWriter`.**
   Move/duplicate the `MemoryJni` fake into testkit (or add the
   conformance invocation inside `sovera-vfs` tests under
   `--features saf`), and fix the false claims at `ci.yml:706-714`
   and `CONTRIBUTING.md:222` to match whatever actually runs.
   (F-01) — **M**
2. **Run `gui/android` tests in CI**: add a host
   `cargo test -p sovera-gui-android` step (seams are portable by
   design) plus clippy `-D warnings`; if any test is genuinely
   device-only, gate it `#[cfg(target_os = "android")]` explicitly
   so the host suite is green-by-construction. (F-02, F-09) — **S**
3. **Make the PTY test incapable of silent green**: build
   `sovera-term` in the `tui` job before `cargo test`, and remove
   both skip-`return`s (binary missing / subcommand missing must
   fail, or be gated behind an explicit documented env opt-out
   that CI does not set). (F-04) — **S**
4. **Reconcile the M6 claim with the evidence**: either record
   dated owner waivers in the a11y sign-off block
   (`docs/m6-a11y-matrix.md:88`) and downgrade the roadmap banner
   to "M6 CI-complete; a11y/perf sign-off pending", or execute the
   manual journeys. Do not carry "complete" over unevidenced exit
   criteria into M7. (F-03) — **S** (doc) / **L** (device work)
5. **Close the conformance holes that matter**: Trash-mode check,
   missing-source copy error, directory-subtree rename,
   `open_write`-on-directory; make the Compare expectation
   independent — seed destinations with explicitly different
   mtimes (give `MemoryVfs` settable `modified`, or assert the
   policy outcome from seeded *content*, not reported metadata).
   (F-05, F-06) — **M**
6. **Generalise `ScriptedVfs`**: generic over the wrapped backend,
   scriptable per-operation outcomes (metadata/open_read/
   open_write/copy/rename/remove), and assert elapsed ≥ scripted
   delay in the delay test. (F-06) — **M**
7. **Add a feature-matrix CI leg**: compile+test
   `sovera-preview --features archives` (and add the missing
   `archive_entries` test); decide the `pdf` feature —
   implement it or delete the dependency and fix the roadmap M3
   wording; add clippy `-D warnings` for `sovera-extwasm` and
   `sovera-archive --features rar`. Run the Rust WASM examples'
   host tests (`cargo test` per example manifest) in the
   `extwasm` job. (F-09) — **S–M**
8. **Land the recorded fuzzing item, scoped**: cargo-fuzz targets
   for archive entry parsing (zip/tar/7z magic + guard),
   `VfsPath::parse`, and companion frame decode, run short
   advisory batches in `nightly.yml` (continue-on-error, like
   iOS); property tests for path join/parse round-trips and the
   entry-name guard. Keep mutation testing and coverage gates
   out of scope until these land. (F-08) — **M–L**
9. **Promote CLI contract coverage from YAML to a Rust e2e test**:
   a `tests/cli_contract.rs` in `sovera-term` driving
   `CARGO_BIN_EXE_sovera` over all 18 subcommands (or a recorded
   subset with reasons), asserting JSON `schema_version` and exit
   codes; reduce the CI shell smokes to invoking it. (F-10) — **M**
10. **De-flake the timing gates structurally**: run budget-test
    binaries with `--test-threads=1` in the `budgets` /
    `budgets-published` jobs (or split each timing test into its
    own single-test invocation, the existing P-F1/P-H1 pattern);
    widen the companion epoch window's lower bound logic to
    tolerate loaded runners; split `budgets-published` into
    per-binary steps so one failure cannot suppress the remaining
    published measurements. (F-11, F-17) — **S**

Honourable mentions beyond the ten: an Apple-Silicon test runner
when capacity allows and an API 26 Android emulator leg (F-07);
one externally-produced ISO fixture (F-13); known-answer xxh3
vector + BLAKE3-checksum pinning test + theme serde round-trip
(F-15); comment-drift fixes at `ci.yml:164-166,628-630,536-540`
and `README.md:48` (F-16); a packaging content assertion on
expected binaries per artefact (F-12); informational coverage
baseline in nightly before any percentage is quoted (F-08/F-17).

## Readiness verdict

**Not ready for GA (M7) sign-off. Ready to continue as a
pre-alpha with the waivers made explicit.**

Evidence relied on: source test counts (365 occurrences, mapped
per crate above); the CI configuration as written in
`.github/workflows/ci.yml` and `nightly.yml` at `6cf8f14`; the
testkit/conformance implementation read in full; and the project's
own evidence documents (`m6-a11y-matrix.md`, `m6-performance.md`,
`m6-security.md`), whose honesty is what makes F-01–F-04 provable
from the tree alone.

The blocking items for a future PASS are, in order: (1) make the
gates incapable of false green — SAF/archive conformance actually
running (F-01), `gui/android` tests executing (F-02), PTY test
unable to skip (F-04); (2) align milestone claims with criterion
evidence or record dated waivers where the owner has decided to
defer (F-03); (3) close the platform-execution gap for macOS
aarch64 and Android API 26/ARM, or waive them explicitly (F-07).
Items (1) and the doc half of (2) are days of work, not weeks;
until they land, every "green in CI" statement about SOVERA
should be read as "green for the tests CI actually executes",
which today excludes at least one full crate's suite, two VFS
backends' shared contract, and — on a cache miss — the only
terminal end-to-end test.
