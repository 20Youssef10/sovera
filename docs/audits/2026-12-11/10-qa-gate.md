---
date: 2026-12-11
category: episodes
tags: [audit, qa-gate]
status: draft
---

# SOVERA QA verification gate — test-system sign-off review

Owner: QA Lead. Date: 2026-12-11. Tree: `main` @ `025b3d9`
(HEAD is a docs-only commit on top of `ee25697`; `git diff ee25697..HEAD`
touches only `docs/audits/2026-12-11/`, so the code CI tested is the code
reviewed here). Baseline for all deltas: `6cf8f14` (the tree the original
audit, `05-qa-test-audit.md`, reviewed). Method: static review only —
read / grep / `git diff` / `git grep` at both revisions, plus read-only
`gh run view 48751921193` (job conclusions and logs). No local
builds, tests or compilations were run, per owner instruction; the
GitHub Actions run is the execution evidence.

## Verdict

**PASS-WITH-ISSUES — for GA-sign-off-readiness of the TEST SYSTEM
specifically.**

The four false-green wiring defects from the original QA audit are
genuinely fixed in code and demonstrably execute in CI: SAF and
archive conformance now run (`05` F-01 closed), `gui/android` host
tests now run (F-02 closed), the PTY test can no longer skip green
inside the `tui` job (F-04 closed in CI conditions), and the
`MemoryVfs` / `ScriptedVfs` / Compare fidelity gaps are real fixes,
not cosmetic ones (F-05/F-06 substantially closed). No budget
threshold was weakened, no test was deleted, ignored or
`should_panic`'d into silence, and the smoke and i18n-freeze
assertions are stronger than at baseline, not weaker.

What holds this back from a clean PASS is not dishonesty but
margin: the timing gates that failed three times during this very
engagement on shared runners still run unisolated against unchanged
thresholds, with exactly one fully-green run as evidence (M-1), and
the hook budget's effective window silently doubled while its named
value stayed at 500 ms (M-2). Four Low issues follow.

Severity counts (test-system findings only):
**Critical 0, High 0, Medium 2, Low 4.** This verdict says nothing
about whole-product GA readiness: the manual accessibility and
physical-device evidence remains OPEN under M6-A11Y-01 /
M6-PERF-01 (`docs/m6-a11y-matrix.md:43-61,97-105;
docs/roadmap.md:5-8`), which no automated test system can evidence.

## Evidence inventory

- CI run **48751921193** (`ee25697`, push): `gh run view` reports
  **23 jobs, 23 success, 0 failure** — core ×5, gui-spike ×3,
  extwasm ×2, android-contract, android-build, android-ui, tui,
  smoke, i18n, budgets ×2, archives-rar, docs, packaging ×2,
  security.
- Job logs inspected read-only: `android-contract`
  (job 149876161090) and `tui` (job 149876161165) logs show the
  named conformance/host/PTY tests executing and passing (details
  per claim below); `core (ubuntu-latest)` log (job 149869547048)
  shows the archive conformance test passing there too.
- Source counts by `git grep '#\[(tokio::)?test\]'` per crate at
  both revisions (method of `05`, §Method): **365 → 450 (+85)**.
  No crate decreased. Largest rises: `sovera-archive/src` 23→42,
  `sovera-tui/tests` 19→30, `sovera-term/src` 30→41,
  `sovera-vfs/src` 38→46, `sovera-testkit/tests` 7→12,
  `gui/android` 15→17, `gui/app` 27→30. `git diff --diff-filter=D
  6cf8f14..HEAD` deletes **no file at all** in the tree.
- `#[ignore]`: 0 hits at both revisions (`git grep` over
  `crates/ gui/ examples/`). `should_panic`: 0 hits at both
  revisions. Nothing was silenced by attribute.

## Claim-by-claim verification

### 1. SAF + archive conformance execute in CI — VERIFIED

Test-to-CI trace, SAF (read): `saf_backend_passes_conformance`
(`crates/sovera-testkit/tests/conformance.rs:71-81`, gated
`#[cfg(all(feature = "saf", unix))]`) calls
`assert_read_dir_contract` against `saf_conformance_backend()`
(`crates/sovera-testkit/src/lib.rs:78,114-115`, a real `SafBackend`
over an in-memory JNI fake; the `saf` feature forwards to
`sovera-vfs/saf` at `crates/sovera-testkit/Cargo.toml:13-15`).
Test-to-CI trace, SAF (write): `saf_backend_passes_write_conformance`
(`crates/sovera-testkit/tests/write_conformance.rs:43-63`) runs the
full write suite with one explicit, documented option —
`rename_replaces_occupied: false` (`write_conformance.rs:52-58`;
rationale at `crates/sovera-testkit/src/write_conformance.rs:37-44`)
— so the divergence is declared, not silently skipped. Both tests
are compiled only under `--features saf` on Unix, which is exactly
the `android-contract` step `cargo test -p sovera-vfs -p
sovera-testkit --features saf --locked`
(`.github/workflows/ci.yml:804-805`, clippy twin at `:807-808`) on
`ubuntu-latest` (`:751`). The android-contract log shows both test
names `... ok` (read file: 7 tests; write file: 4 tests).

Archive: `archive_backend_passes_read_only_conformance`
(`crates/sovera-testkit/tests/archive_conformance.rs:53-72`) mounts
a real `ArchiveBackend` from a zip fixture and runs
`assert_read_only_contract` (`crates/sovera-testkit/src/conformance.rs:177-204`:
expected names, hidden flags, extensions, modified-presence, dir
kinds, unknown-path, probe content). It carries **no cfg gate**, so
it executes in the `core` workspace step (`ci.yml:82`) on all five
legs and in both `android-contract` testkit steps (`ci.yml:785,805`);
the core (ubuntu-latest) and android-contract logs both show it
`... ok`. The read-only scope is honestly delimited in-code:
write seeding would mean ~1,000 journaled repacks
(`archive_conformance.rs:8-12`). A stale comment contradicting all
of this remains at `ci.yml:794-803` — see L-1.

### 2. gui/android host tests and PTY e2e execute; no silent-skip reachable in CI — VERIFIED (in CI conditions)

`gui/android`: the `android-contract` job now runs
`cargo test -p sovera-gui-android --locked` (`ci.yml:818-819`) plus
clippy `-D warnings` (`:821-822`), with the rationale at `:810-817`.
The crate holds 17 `#[test]` functions; the log shows
`running 17 tests … ok. 17 passed`. What remains host-invisible is
unchanged by design and honestly scoped: the Android-only JNI
bridge/entry stay `#[cfg(target_os = "android")]`, compile-verified
by `android-build` (`ci.yml:894`, `cargo ndk … build --release`)
and smoke-exercised by `android-ui`, not by the host step.

PTY: the test itself still contains both original skip-`return`s
— binary-not-built (`crates/sovera-tui/tests/pty.rs:85-88`) and
missing-`tui`-subcommand transition guard (`pty.rs:123-128`) —
but in CI conditions neither is reachable:

1. the job builds the binary every run (`cargo build -p
   sovera-term`, `ci.yml:585-586`; the cache-reliance comment is at
   `:580-584`);
2. a hard verification step requires `./target/debug/sovera` to be
   executable **and** `sovera tui --help` to succeed (`ci.yml:588-592`),
   so a binary without the `tui` subcommand fails before the test
   suite starts;
3. after the main test step (`ci.yml:594-595`), a guard step
   re-runs exactly `tui_shows_fixture_and_terminates_on_q` with
   `--nocapture` and exits 1 if the output contains
   `skipping PTY test` (`ci.yml:597-605`) — both skip paths print
   that prefix (`pty.rs:86,126`).

The `tui` log shows the test passing in the suite and again in the
guard step, with no skip message. The binary resolution itself is
now absolute-first and canonicalised (`pty.rs:39-58`), fixing the
relative-path spawn failure seen mid-engagement. Residual exposure
outside the `tui` job is L-2.

### 3. Budget thresholds NOT weakened — VERIFIED

No `*budget*` file appears in `git diff --name-only 6cf8f14..HEAD`
at all. Spot-verified values, HEAD vs `6cf8f14` (`git show`):

| Gate | HEAD | Baseline |
|---|---|---|
| TUI 100k creation / 60 keys | `crates/sovera-tui/tests/budgets.rs:24-25` = 500/500 ms, asserted `:60,93` | identical (`:24-25` then) |
| GUI P-G1/P-G3/P-G4 CI ceilings | `gui/app/tests/budgets.rs:37-41` = 1500/500/6000 ms | identical |
| Search 100k names | `crates/sovera-search/src/lib.rs:663` `< 500` ms | `:448` `< 500` ms |
| Hash 16 MiB | `crates/sovera-hash/src/lib.rs:363` `< 3 s` | identical |
| Companion epoch window | `crates/sovera-extwasm/tests/companion.rs:169,173` ≥4 s, <10 s | identical |
| Published-budget sanity ceilings | 5 s (`crates/sovera-core/tests/budget_listing.rs:46`, `budget_search.rs:218`, `crates/sovera-ext/tests/budget_invoke.rs:72`, `crates/sovera-extwasm/tests/budgets.rs:75`); 30 s copy (`budget_copy.rs:115,119,192`) | identical line-for-line |
| CLI median `ls` | `ci.yml:432-433` `< 300` ms | `< 300` ms |
| Hook budget constant / slow-hook assert | `HOOK_BUDGET` 500 ms (`crates/sovera-core/src/hooks.rs:30`); elapsed `< 1400` ms (`hooks.rs:315`) | 500 ms; `< 1400` ms (then `:302`) |

The one semantic change inside a budget is the hook queue-wait
exclusion — M-2 below. It is a product-semantics change with the
thresholds untouched, not a threshold weakening.

### 4. MemoryVfs / ScriptedVfs / Compare fixes real; nothing silenced — VERIFIED

- **Settable modified.** `MemoryVfs::set_modified`
  (`crates/sovera-testkit/src/memory.rs:115-138`) writes the entry's
  timestamp and reports whether the path existed; entries now carry
  real clock times by default (`memory.rs:638,651` via
  `now_secs()` `:624-630`) instead of always-`None`, replacing the
  `05` F-05 blind spot. Supplied timestamps survive insertion
  (`derive_entry` spreads `..entry`, `memory.rs:611-622`); the old
  `modified: None` fixture test is retained
  (`memory.rs:822-838`).
- **Insertion order.** An `order` sequence map (`memory.rs:61-63`)
  is assigned on first insert (`assign_order`, `:140-151`) and
  `read_dir` sorts by it, deliberately not by name (`:306-324`).
  Pinned by `lists_root_in_insertion_order_and_derives_metadata`
  (`:745-756`) asserting the unsorted sequence
  `[beta.rs, alpha.txt, nested, .hidden]` plus `modified.is_some()`.
  Writer fidelity also fixed as documented (`memory.rs:15-20`):
  `open_write` truncates immediately, unflushed bytes are lost on
  drop — pinned at `:860-891`, with the flushed counterpart at
  `:841-857`. This is the old drop-commit test
  (`writes_are_visible_when_the_writer_is_dropped`) correctly
  inverted and split, i.e. the fake now matches `File` semantics
  instead of encoding the bug.
- **Compare independence.** The tautological self-derived
  expectation (`05` F-05) is gone. `check_copy_compare`
  (`crates/sovera-testkit/src/write_conformance.rs:398-490`) derives
  expectations from seeded content/lengths/order only (rationale
  `:400-406`): leg 1 differing-size must copy (`:415-432`), leg 2
  same-size with source seeded strictly later must copy (`:434-459`).
  Leg 3 (byte-identical destination) accepts either legal outcome
  (`:461-483`) — see L-3 — while the equal-metadata skip is pinned
  per backend: `compare_uses_settable_modified_times`
  (`memory.rs:894-933`, both directions via `set_modified`) and
  SAF's `copy_file_honours_all_conflict_policies`
  (`crates/sovera-vfs/src/saf.rs:1820-1826`, Compare → 0).
- **ScriptedVfs generalised.** Generic over the wrapped backend
  with `MemoryVfs` merely the default type parameter
  (`crates/sovera-testkit/src/scripted.rs:65-84`), per-operation
  script queues for all eight operations (`scripted.rs:46-63`),
  applied in every `VfsBackend` method (`:156-205`), lock never
  held across the delay sleep (`:122-143`). Tests pin per-operation
  errors (`crates/sovera-testkit/tests/conformance.rs:122-172`),
  genericity over `LocalBackend` (`:174-194`), and — the previously
  unasserted delay (`05` F-06) — now assert
  `elapsed >= 50ms` for a 50 ms script (`conformance.rs:106-120`).
- **No silencing.** Test occurrences rose in every crate (inventory
  above); no file was deleted. The only "gone" test names in the
  diff are the two renames above and two production refactors
  (`ensure_openable` in `saf.rs`, `walk_entries` → `WalkIter` in
  `sovera-search`), verified present under their new names.
  `#[ignore]` and `should_panic` counts are zero at both revisions.

### 5. Smoke / i18n assertions not weakened — VERIFIED

Smoke (`ci.yml:116-164`): every baseline assertion survives and
the envelope assertions grew. `ls` now asserts `command` and
`dry_run` and reads entries from `result.entries`, while keeping
`schema_version == 1`, the `Cargo.toml` name check, the per-entry
field-set check (`name/kind/size/hidden/read_only`), and missing
path exit 6 (`:121-138`). `ext list` asserts the enveloped
`result.extensions` list (`:150`). `doctor` is the one deliberate
tolerance change and it is bounded, not gutted: the exit code is
captured and must be 0 or 5 (`:151-155`, with the reason — absent
companion gates scripts — at `:144-146`), after which the full
enveloped shape is still asserted (`command`, `dry_run`,
`result.wasm_host` ∈ {available, absent}, `result.version`,
`:157`). A `git diff` grep for removed `assert` lines in `ci.yml`
finds only the old flat doctor line, replaced by the stronger
enveloped one. Archive entries are still asserted by exact list
equality (`:164`).

i18n freeze: `packaging/i18n/check_string_freeze.py` is
**byte-unchanged** since baseline (empty diff). It counts every
`"…"` token in every `.rs` file under the three `src/` trees
(`check_string_freeze.py:26-31,105-116`) — production literals,
in-file `#[cfg(test)]` literals and strings in comments alike,
exactly as the break-glass note states
(`docs/i18n-strings.md:62-67`) — fails iff current exceeds frozen
(`:163-179`), and leaves the msgid/catalogue checks untouched
(`:141-161`). The ceilings were raised once, by documented
break-glass, to 1187/272/341 (`docs/i18n-strings.md:51-53`,
appendix `:187-189`; recount via `--print-counts` matches), with
the 74-msgid inventory and all six catalogues explicitly unchanged
(`docs/i18n-strings.md:60-61`). That is a sanctioned tripwire
raise with zero remaining headroom — L-4 — not a counting-method
weakening: the script still trips on the next unrecorded literal.

### 6. New flake risks — see M-1, M-2, L-3

Catalogued under Issues. In short: no new timing threshold was
loosened anywhere, but three *new or newly-exercised* timing
dependencies were introduced — the hook start-then-execute double
window (M-2), the Compare 1.1 s sleep leg (L-3), and a second
execution of the PTY test in the guard step (`ci.yml:600`), whose
spawn/read path is byte-bounded rather than sleep-based
(`pty.rs:8-9,64-81`) but still doubles exposure to a slow spawn.
The scripted-delay assertion (`elapsed >= 50ms`,
`conformance.rs:115-118`) relies on the timer not returning early;
directionally safe on the ubuntu runner used.

## Issues (severity-ordered)

### M-1 — Medium: timing gates still single-sample on shared runners; one green run is the whole margin evidence

Thresholds are unchanged (claim 3), but the engagement itself
demonstrated these gates failing on runner variance three times
before product fixes landed: macOS 100k-entry TUI creation at
1.08 s against the 500 ms budget (`00-orchestrator-plan-and-log.md:369-374`),
the 500 ms hook timeout on ubuntu (`00…md:417-422`), and the
on-jitter mkdir hook timeout inside execution (`00…md:440-443`).
The subsequent product fixes (live-set guard, hook accounting,
queued audit) addressed proven root causes, and run 48751921193
is fully green — but it is **one sample**. No structural
de-flaking from `05` F-11 was added: `grep test-threads ci.yml`
finds nothing, budget binaries still run under the parallel
harness sharing runners with sibling tests, and the 100k/500 ms
gates (`crates/sovera-tui/tests/budgets.rs:24,60`;
`crates/sovera-search/src/lib.rs:663`) retain sub-2× headroom on
the slowest leg (macOS Intel). Recommendation before GA: run the
budget binaries with `--test-threads=1` or as single-test
invocations (the existing P-F1/P-H1 pattern), and treat a second
consecutive fully-green run on the same tree as the margin
evidence, not the first.

### M-2 — Medium: hook budget now bounds queue-wait and execution separately — effective worst case ~1000 ms against a constant still named/documented as 500 ms

`HOOK_BUDGET` remains 500 ms (`crates/sovera-core/src/hooks.rs:30`)
and the enforcement test is unchanged (`< 1400` ms, `:315`; slow
hook 1500 ms fails closed with "timed out" and writes nothing,
`:293-320`), so nothing was weakened in the test. But
`run_hook` now applies `HOOK_BUDGET` twice in sequence — waiting
for the task to start (`hooks.rs:131`), then budgeting execution
(`hooks.rs:136`) — so a hook that queues just under 500 ms and
then runs just under 500 ms returns a decision at ~1000 ms, twice
the named budget, with the timeout message still reporting
"timed out after 500ms" (`hooks.rs:130`). The change is deliberate
and documented in-code (`hooks.rs:112-119`) and fail-closed in
both legs, which is why this is Medium and not High; but any
caller reasoning "hooks decide within 500 ms" is now wrong by up
to 2×, and the `< 1400` ms assertion is the only test catching
gross non-enforcement. Timed-out blocking tasks also cannot be
killed and linger (`hooks.rs:112-114` area), so under load the
queue leg can be consumed by predecessors from earlier decisions
in the same process. Recommendation: rename/document the bound as
"500 ms to start + 500 ms execution", or budget both legs against
one deadline, and add a test asserting total elapsed < ~600 ms
for a fast hook behind a saturated pool.

### L-1 — Low: `android-contract` SAF comment now contradicts the wiring it describes

`ci.yml:794-803` still asserts that the SAF step "does NOT run the
shared conformance suites against SafBackend", that
`SafFixtureWriter` "is presently unused by any test", and warns
readers not to claim SAF/archive conformance coverage from the
job. All three statements are now false (claim 1; the comment
predates testkit slice `9106a2d`). The error understates coverage
rather than manufacturing it, so it creates no false green — but
the comment is the kind of text a future editor trusts when
"cleaning up" the supposedly dead `SafFixtureWriter`. Update it to
describe the `SafConformanceBackend` composition and the
read-only archive subset.

### L-2 — Low: PTY silent-skip returns remain in source; unreachable only inside the `tui` job

Both skip paths survive at `crates/sovera-tui/tests/pty.rs:85-88`
and `:125-128`. They are unreachable in the gated `tui` job
(claim 2), but `cargo test --workspace` in the `core` legs
(`ci.yml:82`) also compiles this test on Unix legs without the
build/verify/guard steps, where an absent binary still passes
green, and local `cargo test -p sovera-tui` retains the original
trap. The CI guard also depends on the exact string
`skipping PTY test` (`ci.yml:602`) matching both `eprintln!`s —
true today, brittle to rewording. The clean fix from `05` remains
available: make a missing binary a failure unless an explicit
env opt-out is set, and delete the transition guard now that CI
proves the subcommand exists (`ci.yml:592`).

### L-3 — Low: Compare leg 3 accepts either outcome; leg 2 adds a fixed 1.1 s sleep to every write-conformance invocation

Leg 3 (byte-identical destination) asserts only that the byte
count is 0 or full and the content is intact
(`crates/sovera-testkit/src/write_conformance.rs:461-489`), so the
shared suite still does not pin the equal-metadata skip
cross-backend; the pinning lives per-backend (Memory at
`memory.rs:894-933`, SAF at `crates/sovera-vfs/src/saf.rs:1820-1826`).
This is documented in-code and legs 1–2 genuinely prove copy
dispatch, hence Low. Leg 2's `sleep(1100ms)` (`:442`) is
directionally safe (oversleep only widens the mtime gap; the bug
it could hide is a backend that copies on *older* mtimes, which
leg 2 would still catch) but it costs ~1.1 s in every
write-conformance execution — Local and Memory in `core` ×5 legs,
plus SAF and Scripted in `android-contract` — and assumes the
backend clock never steps backwards mid-test. Acceptable;
`set_modified` per-backend tests are the better long-term shape
if a trait-level setter ever exists.

### L-4 — Low: i18n freeze ceilings now sit exactly at the current counts (zero headroom)

The break-glass raise absorbed +319/+50/+56 literals in one step
to 1187/272/341 (`docs/i18n-strings.md:51-53,187-189`). The
counting method, the msgid inventory (74) and catalogue coverage
checks are unchanged (claim 5), and the raise followed the
project's own break-glass process with a candid justification
(`docs/i18n-strings.md:62-78`). The residual risk is purely
mechanical: the tripwire now fires on the very next literal in
any of the three trees, so the next contributor either files
another break-glass or — the failure mode the note itself names —
games the counter. Fine for GA; trend the ceilings per release
so the raise rate stays visible.

## Residual risks / not verified

- **Single-sample green.** One fully-green run (48751921193) on the
  current code tree. M-1 records why that is necessary but not
  sufficient margin evidence for the timing gates. No flake-rate
  data exists in-tree for any gate.
- **Manual evidence is still manual.** TalkBack two-device
  journeys and desktop screen-reader journeys remain OPEN with no
  owner waiver recorded (`docs/m6-a11y-matrix.md:97-99`); device
  performance remains waived under M6-PERF-01. The test system
  cannot close these, and this PASS-WITH-ISSUES must not be read
  as covering them — overall GA sign-off remains blocked there,
  independent of this gate.
- **Archive conformance is read-only and zip-only** by deliberate
  design (`archive_conformance.rs:8-12`); archive *write* paths
  (repack, rename, policies) have per-backend unit tests in
  `sovera-archive` but no shared-suite coverage, and SAF write
  conformance runs with `rename_replaces_occupied: false`
  (declared divergence). Cross-backend drift in those specific
  clauses remains structurally invisible to the shared suites.
- **Branch protection is out-of-tree.** Which of the 23 jobs are
  required status checks is GitHub settings, not evidenced in the
  repo (`05` §CI gate inventory). This gate verified the workflow
  *as written* cannot false-green on claims 1–2; it cannot verify
  that merges are actually blocked on red.
- **Newly introduced background work.** Hook audit rows now flush
  through a FIFO writer before chain verification, with queued
  rows losable on process death documented at
  `crates/sovera-ext/src/manager.rs:833-836`. No correctness
  objection found statically; listed because any future audit-path
  test that forgets the flush-first rule will flake or, worse,
  pass vacuously — worth one pinning test if not already covered
  by the ext suite's green run.
- **Execution counts beyond the inspected logs.** I grepped the
  android-contract, tui and core (ubuntu-latest) logs for the
  named tests. Other legs' execution of the same tests is inferred
  from identical step definitions (`ci.yml:82,785,805`), not
  log-verified leg-by-leg; the 23/23 success conclusions are
  log-verified via `gh run view --json jobs`.

## Readiness statement

The test system is no longer the false-confidence risk it was at
`6cf8f14`: the gates that claim to run the SAF/archive suites, the
Android host tests and the PTY round trip demonstrably do, with
the evidence in CI logs rather than in comments — one of which
(L-1) now needs updating to say so. I'll sign the test system as
**PASS-WITH-ISSUES for GA-sign-off purposes**, conditional on the
two Mediums being owned: either structural de-flaking (M-1) or an
explicit recorded acceptance of single-sample timing evidence,
and the hook bound being documented as the two-leg budget it now
is (M-2). The Lows are cheap honesty fixes, recommended before the
next release cut. Nothing in this gate should be read as signing
off M6's open manual accessibility or device-performance criteria.
