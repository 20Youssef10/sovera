# M6 performance — budget evidence and waiver

Status: **M6 evidence record** | 2026-12 | Normative basis:
[ADR-0018 D1A/D4](adr/ADR-0018-m6-hardening.md); targets from
the performance spec (doc 12 §2 — a gitignored local research suite,
historical pointer only; budgets below restate the targets in-repo). This page maps every
Tier-1 budget to its spec target, the CI evidence M6 actually collects,
and what remains owed on reference hardware.

## Ceiling philosophy (ADR-0018 D4)

M6 budget tests **publish** measurements; they do not gate on absolute
values. Shared CI runners are noisy, run debug profiles, and are not
the D1/D2/M1 reference hardware of the performance spec §1, so an absolute gate there
would be either flaky or vacuous. What CI *does* gate:

- **Correctness** where correctness is the real risk: P-S1 result-set
  equality against a naive scan and against `rg`; P-X1/P-X2 byte-for-byte
  destination equality.
- **Sanity ceilings** generous enough to catch pathological regressions
  (quadratic listing, wedged transfer, hung preview) without flaking:
  5 s for listing/search/preview/Lua/help measurements, 30 s for the
  64 MiB copy. These are orders of magnitude above the spec targets and
  must never be quoted as the targets being met.
- **Published `BUDGET name=<id> value=<n> unit=<u>` lines**, teed into
  the CI step summary by the `budgets` (published) job, so trends across
  runs are visible even though nothing blocks on the number.

Pre-existing absolute gates in other jobs are untouched (e.g. the
original `budgets` job's P-C1/P-C2 CLI overhead assertions, the TUI
P-T1/P-T2/P-M1 construction bounds, GUI P-G* budgets in `gui-spike`).

## Waiver

> Waiver M6-PERF-01 (owner, 2026-12): D1/D2/M1 physical-device performance numbers are deferred to the M7 release candidate. M6 sign-off rests on CI correctness gates, published shared-runner measurements, and this recorded waiver; shared-runner absolutes are not device evidence and must not be cited as such. The same text is recorded in `docs/m6-performance.md`.

## Budget map

Spec targets are the performance-spec §2 targets. "M6 evidence" is the artefact a
reader can open from CI; "+handoff" rows are owed on hardware (§ below).

| ID | Spec target (performance spec §2) | M6 CI evidence | Hardware status |
|---|---|---|---|
| P-C1 | CLI subcommand on 10k-entry dir, warm: p95 < 50 ms | Existing `budgets` job, "CLI overhead budgets": median `sovera ls` over 10 samples asserted < 300 ms shared-runner bound | p95 on D1/D2 +handoff |
| P-C2 | CLI cold start (10k entries): p95 < 100 ms | Same existing step publishes the warm median; no cold-start split in CI | +handoff (cold page-in cannot be reproduced on reused runners) |
| P-T1 | TUI startup to first listing (10k): < 100 ms | `crates/sovera-tui/tests/budgets.rs` construction bound (500 ms sanity) in `tui` job | +handoff |
| P-T2 | TUI key-to-render (100k): < 16 ms/frame sustained | Same file, 60 scripted keys bound in `tui` job | +handoff (pty frame harness) |
| P-G1 | GUI cold TTI desktop: < 200 ms Win/mac, < 300 ms Linux | GUI budget tests in `gui-spike` job (pre-existing) | +handoff per-OS probes |
| P-G2 | GUI cold TTI Android M1: < 600 ms | Emulator smoke only (`android-ui`); explicitly not device evidence | +handoff M1 macrobenchmark |
| P-G3 | GUI warm start: < 100 ms | `gui-spike` budget tests (pre-existing) | +handoff |
| P-G4 | GUI scroll 100k, 60 fps, no frame > 32 ms on M1 | `gui-spike` budget tests (pre-existing, desktop legs) | +handoff M1 frame harness |
| P-L1 | Listing 100k, first page, warm: < 30 ms | **New:** `crates/sovera-vfs/tests/budget_listing.rs` — `MemoryVfs::read_dir` over 100k entries; publishes `BUDGET name=P-L1 value=<ms> unit=ms`; gates count + 5 s sanity | +handoff (warm-cache D1/D2) |
| P-L2 | Listing 100k, cold cache: < 150 ms | **New:** `crates/sovera-core/tests/budget_listing.rs` — `Session::list` via `MountTable` fallback over `MemoryVfs` 100k; publishes `P-L2`; gates count + 5 s sanity. Note `MemoryVfs` is warm by construction — cold-cache evidence is hardware-only | +handoff (dropped page cache) |
| P-F1 | Fuzzy filter 100k names: < 10 ms | Existing `budgets` job (`fuzzy_filter_handles_one_hundred_thousand_names_quickly`, < 500 ms bound) | +handoff criterion runs |
| P-S1 | Content search vs ripgrep, same corpus: ≥ 80% | **New:** `crates/sovera-core/tests/budget_search.rs` — correctness-gated result-set equality vs naive scan (always) and vs `rg` (when installed); publishes `P-S1` ms, `P-S1-rg` ms and `unit=ratio_vs_rg`. Corpus is ~120 small files, **not** the 10 GB reference corpus | +handoff 10 GB corpus bench |
| P-P1 | Preview first paint, < 10 MB file, desktop: < 150 ms | **New:** `crates/sovera-preview/tests/budget_preview.rs` — `preview_for_bytes` on text/code/markdown fixtures; publishes `P-P1-{text,code,markdown}` and aggregate `P-P1`; gates kind + 5 s sanity per fixture. Measures descriptor construction, not GUI first paint | +handoff GUI probe |
| P-X1 | Copy throughput local NVMe big files: ≥ 95% of `cp`/robocopy | **New:** `crates/sovera-core/tests/budget_copy.rs` — 64 MiB via `TransferManager` vs `std::fs::copy`; publishes both ms and `unit=ratio_vs_std_copy`; gates byte equality + 30 s sanity | +handoff NVMe-to-NVMe |
| P-X2 | Copy throughput small files (100k × 4 KB): ≥ 90% of `cp -r` | Same file, second test: 200 × 4 KiB published vs `std::fs::copy` loop; count reduced from 100k for CI time — ratio is indicative only | +handoff full 100k harness |
| P-X3 | Transfer progress overhead: < 1% CPU at 10 Hz | Same file publishes `BUDGET name=P-X3 value=<events> unit=progress_events` for the 64 MiB transfer. In-process `TransferManager` emits per-file-stage events, not timer ticks; a CPU% needs a profiler | +handoff profiled bench |
| P-H1 | Hashing xxh3/blake3: ≥ 1 GB/s/core (D1) | Existing `budgets` job (`sixteen_megabytes_streams_quickly`) | +handoff D1 criterion |
| P-M1 | TUI RSS with 100k entries: < 30 MB | Structural bound in `crates/sovera-tui/tests/budgets.rs` (pre-existing; RSS sampling deliberately avoided in-process) | +handoff RSS sampler |
| P-M2 | GUI desktop RSS idle, 2 panes: < 250 MB | **Manual procedure below**; not CI-gated (ADR-0018 D1A) | +handoff procedure, then D1/D2 runs |
| P-M3 | Android PSS baseline: < 300 MB | Emulator PSS sample in `android-ui` is informational only | +handoff M1 macrobenchmark |
| P-B1 | `sovera` binary stripped, no JIT: < 8 MB | **No measurement path exists in-tree today:** `packaging/release/budget_sizes.sh`, cited here in earlier revisions, does not exist (`packaging/release/` contains only `make_archive.sh`), so no CI job measures the stripped release size. The published-budgets CI job also prints **debug** binary sizes labelled debug, non-gating — a debug size is not evidence against a stripped-release budget | +handoff release measurement (script to land under Wave 2/CI work; until then P-B1 has no documented measurement path) |
| P-B2 | `sovera-gui` desktop stripped: < 20 MB | Same — no `budget_sizes.sh` script exists (see P-B1) | +handoff |
| P-B3 | `sovera-extwasm` companion stripped: < 15 MB | **New:** `crates/sovera-extwasm/tests/budgets.rs` — binary size via metadata + `--help` cold-start latency; publishes `P-B3` (`unit=MiB`, release profile) / `unit=MiB_debug` (debug, non-gating), and `P-B3-help` ms. The 64 MiB sanity gate applies release-only because the debug artefact carries full debuginfo; debug runs also happen in the `extwasm` job. Authoritative stripped-release number: release job script (D) | +handoff release measurement |
| P-E1 | Extension wake < 50 ms / interactive < 16 ms incl. one companion IPC round-trip | **New:** `crates/sovera-ext/tests/budget_invoke.rs` — Lua-tier trivial script latency only (no companion), warm-up + timed run, publishes `P-E1`; gates result + 5 s sanity. The IPC-inclusive number needs the companion path, which workstream B's callback work also touches | +handoff resident-host bench |

Binary-size note for P-B1/P-B2/P-B3: the spec budgets are for **stripped
release** artefacts. Nothing measured in a debug-profile CI job —
gated or published — is evidence for or against them.

## P-M2 manual RSS procedure (not CI-gated)

Run on the target D1/D2 machine with a release build; record the
numbers in the M7 RC evidence pack, not in CI logs.

1. Build release: `cargo build --release -p sovera-gui --features gui`
   (use the face's documented feature set for the platform).
2. Launch the GUI, open two panes on populated directories, leave it
   idle 30 s with no preview open, no transfer running.
3. Sample resident set three times, 10 s apart, take the median:
   - Linux: `grep VmRSS /proc/$(pgrep -f sovera-gui)/status`
   - macOS: `ps -o rss= -p $(pgrep sovera-gui)` (KiB; Memory Pressure /
     Activity Simulator values will differ — record which tool).
   - Windows: Task Manager → Details → Memory, or
     `(Get-Process sovera-gui).WorkingSet64` in PowerShell.
4. Repeat with the preview inspector open on a text file and note the
   delta separately; the budget is the idle 2-pane baseline.

## Hardware handoff checklist (D1/D2/M1 → M7 release candidate)

Owner-run on physical devices before M7 RC sign-off; each row needs the
stated method, ≥ 5 runs (p95 where the spec says p95), and the artefact
identified by commit + build profile. Until then every "+handoff" cell
above stays open and waiver M6-PERF-01 is the operative position.

- [ ] **D1 x86_64 / D2 aarch64 laptop:** P-C1/P-C2 (hyperfine, warm and
      cold page-in), P-T1/P-T2 (pty harness), P-L1 warm / P-L2 cold
      (page cache dropped between runs), P-F1, P-H1 (criterion),
      P-X1 NVMe→NVMe and P-X2 100k×4 KB vs `cp -r`, P-X3 profiled.
- [ ] **D1/D2 GUI:** P-G1/P-G3 in-app probes per OS, P-G4 frame harness
      (desktop leg), P-P1 GUI first-paint probe, P-M2 via the manual
      procedure above.
- [ ] **M1 Android (6 GB, UFS 2.2):** P-G2 macrobenchmark, P-G4 scroll
      harness with the 32 ms frame rule, P-M3 PSS, thermal state frozen
      in performance mode per the performance spec §8; long-press/swipe journeys
      included.
- [ ] **Search/transfer at spec scale:** P-S1 on the 10 GB mixed corpus
      vs `rg` (≥ 80%), P-X1 on a multi-GB file vs `cp`; publish corpus
      and scripts with the numbers (performance-spec §3 reproducibility rule).
- [ ] **Release binaries:** P-B1/P-B2/P-B3 from the release job's
      stripped artefacts, with the stripping step recorded; debug
      sizes explicitly excluded. Note: the previously cited
      `packaging/release/budget_sizes.sh` does not exist — land the
      script (or an equivalent release-job step) before claiming
      P-B1/P-B2 measurement; P-B3's companion-size path is the
      `sovera-extwasm` budget test.
- [ ] **Extensions:** P-E1 with a resident companion including one IPC
      round-trip (wake and interactive return separately), plus a
      WASM-tier leg once B's callback rounds land.
- [ ] **Regression rule:** compare against the M7 RC baseline; a > 10%
      regression on any Tier-1 budget blocks the release (NFR-P11,
      performance-spec §1) — this rule re-activates with hardware baselines, it
      does not apply to shared-runner published numbers.
