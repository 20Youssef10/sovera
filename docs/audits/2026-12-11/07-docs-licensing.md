---
date: 2026-12-11
category: episodes
tags: [audit, docs, licensing]
status: draft
---

# SOVERA documentation accuracy and licensing audit (workstream 7)

Owner: Documentation Auditor. Date: 2026-12-11. Tree audited: clean
`main` @ `6cf8f14` (v0.1.0-alpha.5), per
`docs/audits/2026-12-11/00-orchestrator-plan-and-log.md`. Static review
only: no `cargo build`, no test suite, no device work. `secrets/`
contents were not read (confirmed gitignored only, `.gitignore`
`/secrets/`, `*.jks`, `secrets/*.env`).

Severity summary: **Critical 0 · High 5 · Medium 12 · Low/Info 8.**

Verdict in one paragraph: the engineering documentation is unusually
honest about what CI does *not* prove (TalkBack, device performance),
all 105 relative Markdown links resolve, the i18n inventory is exact,
and every Rust file carries the correct SPDX header. Against that, the
user-facing surface (README status/platforms/distribution, SECURITY
signing table, architecture crate map) describes a release that does
not match the tree: wrong current version, missing crates, missing
ADRs/index entries, fictional default-member exclusions, absent
stack components (rayon/notify/Skia/cargo-dist), package channels that
are prepare-only stubs, a wrong `cargo install` command, and a
licence gate whose UnRAR placeholders rest on a wrong premise while
the real bundled-C notice obligations are nowhere discharged.

## Scope

Inspected in full or by targeted extraction:

- Root: `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `SUPPORT.md`,
  `CODE_OF_CONDUCT.md`, `LICENSE`, `deny.toml`, `Cargo.toml`,
  `rust-toolchain.toml`, `dist-workspace.toml` (header).
- `docs/`: `README.md`, `architecture.md`, `roadmap.md`, `design.md`,
  `brand.md`, `CONTRIBUTING.md`, `i18n-strings.md`, `m4-acceptance.md`,
  `m4-security.md`, `m6-a11y-matrix.md`, `m6-performance.md`,
  `m6-security.md`, `registry-signing.md`, `release-signing.md`,
  `validation-2026-12-10.md`, `validation-platforms-2026-12-10.md`,
  `adr/README.md` and ADR-0001…ADR-0018 (heads of all; ADR-0004,
  ADR-0010, ADR-0017, ADR-0018 in full).
- `packaging/README.md`, `android/README.md`, `gui/android/README.md`,
  `examples/extensions/*/README.md` (all seven, with their
  `sovera.toml`/`package.json`/`main.lua`/guest sources spot-checked).
- Code/config cross-checks: all 16 workspace `Cargo.toml` manifests,
  `Cargo.lock` (951 packages; archive-codec subgraph parsed),
  `.github/workflows/{ci,release,nightly}.yml` (job lists, matrices,
  toolchain/Android pins, signing and SBOM greps),
  `android/app/build.gradle.kts`, `android/build.gradle.kts`,
  `packaging/apt/releaserc`, `packaging/brand/palette.json`,
  `gui/app/ui/app.slint` (`@tr` extraction), `gui/app/locales/**/*.po`,
  `packaging/i18n/check_string_freeze.py` counting logic,
  `crates/sovera-vfs/src/lib.rs` trait, `crates/sovera-theme/src/lib.rs`
  `bundled()`, `crates/sovera-ext/src/registry.rs` pinned key,
  `crates/sovera-term/src/ext.rs` doctor report. SPDX presence counted
  over every git-tracked file by extension.

External facts were checked against the crates.io API (version
licence expressions and checksums for `unrar`/`unrar_sys` 0.5.8,
`bzip2` 0.6.1, `libbz2-rs-sys` 0.2.7, `lzma-sys`/`xz2`, `zstd-sys`
2.2.0+zstd.1.6.0, `slint` 1.19.1, `sevenz-rust2` 0.27.0, `zip` 9.9.0,
`mlua` 0.12.3) and by downloading (not building) the `unrar_sys` 0.5.8
and `lzma-sys` 0.1.20 crate files to read their bundled licence texts.

## Claim-vs-reality drift table

| Claim | Source | Actual | Verdict |
|---|---|---|---|
| Current pre-release is `v0.1.0-alpha.4` | `README.md:13`, `docs/roadmap.md:3` | Workspace `0.1.0-alpha.5` (`Cargo.toml:42`); release workflow default `0.1.0-alpha.5` (`.github/workflows/release.yml:25`). alpha.4 is the last *published* tag; nothing says alpha.5 is unpublished-next | **Drift (Medium)** |
| ADRs run `ADR-0001 .. ADR-0014` | `README.md:104`, `README.md:128`, `docs/README.md:14` | Files ADR-0001…ADR-0018 exist; `docs/adr/README.md:23` stops at ADR-0015 | **Drift (Medium)** |
| Layout lists the crates | `README.md:105-118` (9 portable + 2 gui) | 13 portable `default-members` (`Cargo.toml:25-38`) + `gui/android`; `sovera-archive/-hash/-preview/-tui` absent from the tree diagram | **Drift (Medium)** |
| Crate map is current | `docs/architecture.md:11-23` | Same 9+2; omits archive/hash/preview/tui/`gui/android`; `:25` still future-tense `sovera-vfs-archive at 1.0` while `sovera-archive` ships | **Drift (Medium)** |
| `sovera-extwasm` excluded from `default-members` | `README.md:85`, `CONTRIBUTING.md:102` | It *is* a default member (`Cargo.toml:25-38`); plain `cargo test` builds wasmtime. CI comment repeats the premise (`.github/workflows/ci.yml:71-73`) | **False (Medium)** |
| Docs index/status current | `docs/README.md:5` "Status: M0 — scaffold"; `:33` face/mobile workflows "added as milestones land" | Milestone is M6-complete; all workflows exist. Index lists 4 of 16 `docs/*.md` | **Stale (Medium)** |
| Core runtime: rayon + notify | `README.md:31`, `docs/architecture.md:47` | No `rayon`/`notify` dependency in any manifest; no `notify` in `Cargo.lock` at all; rayon appears only transitively (`image`, Slint compiler); zero uses in `crates/`+`gui/` sources | **False (Medium)** |
| Skia opt-in renderer; `sovera doctor` reports backend | `README.md:32`, `docs/architecture.md:99-103` | No Skia feature/dep anywhere (`gui/app/Cargo.toml` plain `slint = "1.19"`); doctor reports only `version`+`wasm_host` (`crates/sovera-term/src/ext.rs:1019-1032`) | **False (Medium)** |
| cargo-dist builds artefacts | `README.md:37`, `README.md:62` | Release workflow: "Plain `cargo build --release`, NOT cargo-dist" (`.github/workflows/release.yml:121`); `dist-workspace.toml` header still says no release workflow is committed | **False (Medium)** |
| VFS trait sketch | `docs/architecture.md:75-89` | Real trait: `metadata -> Result<Entry>`, `open_read`/`open_write`, `copy_file`, no `watch`/`open`/`copy` as drawn (`crates/sovera-vfs/src/lib.rs:128-191`); not marked illustrative per `docs/README.md:39` rule | **Drift (Medium)** |
| Native layer modules (muda, objc2, portals…) | `docs/architecture.md:120-124` | `gui/native/Cargo.toml` deps are only `rfd`+`global-hotkey` (desktop) and AccessKit/JNI (Android); the Windows/macOS/Linux table is unimplemented design | **Aspirational (Medium)** |
| GA platforms/architectures + minimums | `README.md:44-48` | Release builds x86_64 only (`release.yml:135-139,599`); no macOS universal/lipo step, no Windows/Linux aarch64 artefact; min versions (Win10 1809, macOS 12, glibc 2.31) appear nowhere else and contradict the ubuntu-24.04 build host | **Uncorroborated (High)** |
| Distribution channels live | `README.md:58-63` | scoop/AppImage/MSI do not exist in `packaging/`; ADR-0018 chose NSIS *over* MSI; macOS notarisation pending credentials (`docs/roadmap.md:3`); channels are prepare-only (`packaging/README.md:3-9`) | **Overclaim (High)** |
| `cargo install sovera` | `README.md:62`, `docs/adr/ADR-0010-store-free-distribution.md:24` | No workspace package named `sovera`; the binary crate is `sovera-term` (`crates/sovera-term/Cargo.toml:10-12`) | **Wrong command (High)** |
| Alpha APKs signed `CN=SOVERA Alpha`; GA key distinct | `SECURITY.md:65-66`, `docs/release-signing.md:9-11`, `docs/m6-security.md:65` | Roadmap/release notes say shipped alpha artefacts use the GA keystore `CN=SOVERA GA` (`docs/roadmap.md:3`, `release.yml:945,952,1049`) | **Contradiction (High)** |
| Alpha "prepared only, not published" | `docs/release-signing.md:5-7`, `docs/m4-acceptance.md:67` | alpha.1–alpha.4 published 2026-12-10 (`docs/validation-platforms-2026-12-10.md:1-4`) | **Stale (High, with above)** |
| Gradle signing snippet errors without secrets | `docs/release-signing.md:77-101` | Actual config falls back to debug signing when env is absent (`android/app/build.gradle.kts:82-92`); `android/README.md` release-signing section describes the fallback correctly — the two docs contradict | **False (High, with above)** |
| SBOM published with releases | `README.md:54` | No SBOM step anywhere in `release.yml` (grep: 0 hits); no `THIRD_PARTY_NOTICES`/`NOTICE` file in tree | **False (Medium)** |
| `packaging/release/budget_sizes.sh` measures P-B1/P-B2 | `docs/m6-performance.md:63,112`, `docs/adr/ADR-0018-m6-hardening.md:17` | File does not exist (`packaging/release/` contains only `make_archive.sh`); also cited in `.github/workflows/ci.yml:473` and `crates/sovera-extwasm/tests/budgets.rs:16` comments | **Dead path (Medium)** |
| M6 hardening B/D work pending; first `security` run outstanding | `docs/m6-security.md:27-56` (B-pending), `:80`, §3 `:99-123` | JS tier, transport, callbacks exist (`crates/sovera-ext/src/{js,registry_transport,protocol}.rs`); packaged channels exist; validation run 48374947318 recorded the `security` job green (`docs/validation-2026-12-10.md:15-18`) | **Stale (Medium)** |
| `bundled()` still returns M0 seed theme values | `docs/brand.md:14-23,214-215`, `packaging/brand/palette.json:8` | `bundled()` now returns canonical M3 values (`crates/sovera-theme/src/lib.rs:41-67`), matching `gui/app/src/preview.rs:24-44`; brand token *tables* are correct, only the drift narrative is wrong | **Stale (Medium/Low)** |
| UnRAR exceptions are placeholders pending the crates.io licence expression | `deny.toml:26-28,90-111`, `docs/m6-security.md:114-118` | crates.io expression for both 0.5.8 crates is `MIT OR Apache-2.0` (already allowed); the real terms live in the bundled `vendor/unrar/license.txt`, whose notice paragraph must be reproduced — and is not, anywhere | **Wrong premise (High)** |
| bzip2/xz allow-list rationale | `deny.toml:82-87` | `bzip2-1.0.6` id is right but now from the Rust port `libbz2-rs-sys` 0.2.7 (locked), not "bzip2-sys C sources"; neither `xz2` nor `lzma-sys` declares `CDLA-Permissive-2.0` (both `MIT/Apache-2.0`); bundled xz C notices are not in the metadata expression | **Stale rationale (Medium)** |
| Telemetry note cites in-repo doc | `SECURITY.md:81` (`sovera-docs/docs/10-security.md`) | `sovera-docs/` is gitignored local-only (`.gitignore:8`); public readers hit a dead reference. Same class: "doc 10/11/12 §…" citations throughout `docs/m6-*.md` with no in-repo target | **Dead ref (Medium)** |
| TS/WASM examples are one-shot "at M5" | `examples/extensions/pdk-ts/README.md:9-11`, `examples/extensions/webdav-url-copier/README.md:12` | Post-M5 guest→host callbacks shipped (ADR-0018 D2; `README.md:13` status) | **Stale (Low)** |
| `ext registry verify` "once the CLI command ships" | `docs/registry-signing.md:38` | Command exists (`crates/sovera-term/src/main.rs:610`) | **Stale tense (Low)** |
| 85% line coverage gate | `docs/CONTRIBUTING.md:111` | No coverage tool exists in CI (grep: only i18n catalogue "coverage", `ci.yml:205,216`) | **Unenforced (Medium)** |
| `forbid(unsafe_code)` required in 5 crates | `docs/CONTRIBUTING.md:84`, `docs/architecture.md:27` | `gui/app` uses `deny`, not `forbid` (`gui/app/src/lib.rs:10`); eight further crates use `forbid`, `sovera-vfs`/`gui/native`/`gui/android` use `deny` | **Incomplete (Low)** |
| Trademark policy published; extension copyright position stated in extension docs | `docs/adr/ADR-0004-gpl-3-0-license.md:18,23` | Grep: "trademark" and "derivative" occur only in ADR-0004 itself | **Undelivered (Low)** |

## SPDX coverage

Rule (`docs/CONTRIBUTING.md:66-80`): every new source file starts with
`SPDX-License-Identifier: GPL-3.0-or-later` plus copyright line.

Rust sources (git-tracked `.rs`, header within first 6 lines):
**103/103** — sovera-a11y 1/1, sovera-archive 11/11, sovera-core 11/11,
sovera-ext 10/10, sovera-extwasm 4/4, sovera-hash 1/1,
sovera-preview 5/5, sovera-search 1/1, sovera-term 4/4,
sovera-testkit 8/8, sovera-theme 2/2, sovera-tui 11/11, sovera-vfs 7/7,
gui/app 13/13, gui/native 7/7, gui/android 5/5, examples (Rust guests)
2/2. No `.rs` file lacks an SPDX identifier anywhere in the file.

Other source types are patchy against the "every new source file"
wording: `.toml` 7/28 (root `Cargo.toml` and most crate manifests have
none; `crates/sovera-archive/Cargo.toml` does), `.py` 2/7,
`.sh` 1/7, `.lua` 0/3, `.kts` 0/3, workflow YAML 0/10, Markdown 5/51
(root community files do; most `docs/` files do not). Either the rule
means "Rust + exemplified types" or roughly half the non-Rust tree is
non-conforming; the doc should say which (Low).

Workspace licence consistency is clean: `Cargo.toml:45`
`GPL-3.0-or-later`, inherited (`license.workspace = true`) by all 16
members; example Rust crates and both extension `package.json` files
declare GPL-3.0-or-later; `LICENSE` is the stock GPLv3 text (no
project notice appended — acceptable, since file headers carry the
notice, but `README.md:97` layout calls it just "GPL-3.0").
Packaging licence fields agree where present (RPM spec, Flatpak
metainfo `project_license`, Homebrew formula, AUR `license=()`,
IzzyOnDroid yml); the Debian template has no `License:` field.

## Findings, severity-ordered

### High

- **H1 — UnRAR licensing is gated on the wrong artefact, and the real
  obligation is undischarged.** `deny.toml:90-111` holds two
  `LicenseRef-Unrar` placeholder exceptions "to pin to the exact
  crates.io licence expression … on the first green run". That
  expression (crates.io API, unrar/unrar_sys 0.5.8; also the crate's
  own `Cargo.toml:25`) is `MIT OR Apache-2.0` — already in the allow
  list (`deny.toml:58-59`), so the gate passes without ever seeing
  UnRAR's terms. The bundled `vendor/unrar/license.txt` (read from the
  downloaded 0.5.8 crate file) permits use "in any software to handle
  RAR archives … free of charge" and distribution inside other
  packages, **provided the full notice paragraph is included in the
  licence/documentation and source comments**, and forbids using it to
  build a RAR-compatible archiver. No such paragraph exists anywhere
  in this repo (no `NOTICE`/`THIRD_PARTY_NOTICES`), and the
  commercial-use assessment demanded by `docs/m6-security.md:114-118`
  has never been recorded (grep: "commercial" occurs only in the
  *requests* in `deny.toml:96,105`, `m6-security.md:116` and the
  validation doc). Mitigating: `rar` is enabled only by the
  `archives-rar` CI test job (`.github/workflows/ci.yml:651`); no
  shipped binary enables it (`crates/sovera-term/Cargo.toml:20` uses
  default features). Must close before any GA packaging enables `rar`.
- **H2 — Signing-identity instructions contradict each other and the
  shipped artefacts.** `SECURITY.md:65-66` tells users alpha builds
  carry `CN=SOVERA Alpha` and GA builds a distinct `CN=SOVERA GA`;
  `docs/release-signing.md:9-11` repeats "never reuse alpha for
  production". But `docs/roadmap.md:3` and the release-notes generator
  (`release.yml:945,952,1049`) state published pre-release APKs are
  signed with the **GA** keystore. A user verifying per SECURITY.md
  would reject a genuine alpha or accept a mislabelled one. Compounding
  it, `docs/release-signing.md:5-7` still says the alpha is "prepared
  only, not published", and its Gradle snippet (`:77-101`, `error(...)`
  on missing passwords) does not match the committed config, which
  silently falls back to debug signing (`android/app/build.gradle.kts:82-92`)
  — while `android/README.md` describes the fallback correctly.
  Actual alpha.4 signer: not verified (see below).
- **H3 — Platform table overclaims.** `README.md:44-48` presents
  Windows aarch64, macOS "Universal", Linux aarch64 and minimum
  versions (Windows 10 1809, macOS 12, glibc 2.31) as GA facts. The
  release workflow builds x86_64 for all three desktop OSes
  (`release.yml:135-139`; "amd64 only" `:599`), has no universal-binary
  step, and builds Linux on ubuntu-24.04 (glibc 2.39), so the 2.31
  floor is unsupported by construction. Minimums appear in no other
  file in the tree.
- **H4 — Distribution table overclaims.** `README.md:58-63` lists a
  scoop bucket, NSIS/**MSI**, AppImage, notarized DMG/PKG and a
  Homebrew cask as channels. None of scoop/AppImage/MSI exists under
  `packaging/`; ADR-0018 D1D explicitly chose NSIS over MSI
  (`docs/adr/ADR-0018-m6-hardening.md:39`); macOS signing/notarisation
  is credential-gated stubs and the roadmap itself says notarisation
  is pending (`docs/roadmap.md:3`); `packaging/README.md:3-9` correctly
  describes everything as prepare-only with a manual `publish` gate.
  The README table needs the same "prepared, not live" labelling.
  Related: `README.md:62`/`ADR-0010:24` `cargo install sovera` names a
  package that does not exist in this workspace (`sovera-term` is the
  crate); as written it installs something else or nothing.
- **H5 — "M6 complete" outruns its own evidence docs.**
  `docs/roadmap.md:19` exit criteria demand a full a11y pass, full
  perf sign-off and external review; the evidence docs record
  TalkBack journeys **OPEN** with *no* owner waiver
  (`docs/m6-a11y-matrix.md:74-94`: "sign-off not granted"), device
  perf waived (M6-PERF-01), external review a handoff
  (`docs/m6-security.md:89`). The banner's "(with recorded waivers)"
  (`README.md:13`, `docs/roadmap.md:3`) papers over the un-waived a11y
  item. The validation audit already flagged this as precision, not
  contradiction (`docs/validation-2026-12-10.md:369-372`); at alpha.5
  it remains unfixed.

### Medium

- **M1 — Version drift.** alpha.4-as-current in `README.md:13` and
  `docs/roadmap.md:3` vs alpha.5 in `Cargo.toml:42`/`release.yml:25`;
  "first public pre-release … superseding alpha.1–alpha.3" is also
  self-contradictory wording. Deb/RPM/winget present the numeric
  `0.1.0` (workflow strips the suffix, `release.yml:480,550,623`)
  with no user-facing explanation.
- **M2 — Crate inventories.** README layout (`:105-118`) and
  architecture map (`docs/architecture.md:11-27`) omit
  sovera-archive/-hash/-preview/-tui and `gui/android`;
  `docs/architecture.md:9` omits `gui/android` from the
  excluded-from-defaults list and `:25` predicts a
  `sovera-vfs-archive` crate that was never built under that name.
- **M3 — ADR indexes and un-amended reversals.** ADR ranges stale in
  three indexes (table above); `docs/adr/README.md` ends at ADR-0015.
  ADR-0017's decisions were reversed in execution — zip 2.x→9.x,
  sevenz-rust→sevenz-rust2, zeroed registry pubkey→pinned live key,
  JS refuse-load→full tier (`docs/adr/ADR-0017-m5-archives-extensions.md:75,80,98,124`)
  — but the ADR carries no amendment note; only a `Cargo.toml:76-81`
  comment records the codec swaps. The append-only rule
  (`docs/README.md:42`) expects an amendment entry.
- **M4 — `docs/README.md` index and status.** M0 banner (`:5`),
  future-tense workflow paragraph (`:33`), and 11 of 16 `docs/*.md`
  files unindexed (brand, design, i18n, m4×2, m6×3, registry-signing,
  release-signing, validation×2). README's Documentation table
  (`README.md:122-129`) likewise omits design/i18n/m4/m6/signing docs.
- **M5 — `default-members` falsehoods.** `README.md:85` and
  `CONTRIBUTING.md:102` exclude `sovera-extwasm`; the manifest
  includes it (`Cargo.toml:38`). Quick-start `cargo test`
  (`README.md:74`) therefore builds wasmtime, contrary to the
  "portable crates" framing in both files.
- **M6 — Phantom stack.** rayon/notify (M-table), Skia + doctor
  backend reporting, cargo-dist. Three separate README/architecture
  lines describe components that are not in the tree.
- **M7 — Architecture sketches presented as implementation.** VFS
  trait block and native-integration table (table above); also
  `docs/architecture.md:130` "regression above 10% blocks the release"
  contradicts the publish-don't-gate philosophy correctly stated in
  `docs/m6-performance.md:9-26` (and `:117-120`).
- **M8 — Dead script.** `packaging/release/budget_sizes.sh` cited by
  `docs/m6-performance.md:63,112`, ADR-0018 `:17`, `ci.yml:473`,
  `crates/sovera-extwasm/tests/budgets.rs:16`; the file has never
  existed in the tracked tree. P-B1/P-B2 therefore have no documented
  measurement path despite the "+handoff release measurement" cells.
- **M9 — `docs/m6-security.md` frozen mid-flight.** B-pending rows
  (`:34-36,46,53-56`), "first `security` run still outstanding" (`:80`),
  v1 cargo-deny keys that `deny.toml:17-25` itself says now error
  (`:67`), an exception `reason` field v2 rejects (`:112` vs
  `deny.toml:97-98`), and "promoting `unmaintained` from warn to deny"
  (`:121-123`) when it is already set to `"workspace"` (`deny.toml:44`).
- **M10 — M4 documents never closed out.** `docs/m4-security.md:3`
  "pre-implementation", all checklist boxes empty (`:49-58`), REL-4
  "no `gh release create`" (`:36`) superseded by the publish-gated
  release step, CI-1 SHA-pinning mitigation (`:43`) unmet (`uses:`
  are `@v5`/`@master` tags, e.g. `ci.yml` checkout/`dtolnay` steps);
  `docs/m4-acceptance.md:3,37,67` still draft/NT/not-published.
  These should carry a superseded-by pointer to the m6 records.
- **M11 — Dead local-suite references.** `SECURITY.md:81` and the
  "doc 10/11/12 §…" citations in `docs/m6-security.md:5`,
  `docs/m6-performance.md:5,13,38`, `docs/m6-a11y-matrix.md:4` point
  into the gitignored research suite. `docs/adr/README.md:3` honestly
  disclaims this for ADRs; the m6 docs do not. The validation audit's
  "0 `sovera-docs` links" (`docs/validation-2026-12-10.md:358-362`)
  missed the backtick reference in SECURITY.md because it only
  extracted `](…)` links.
- **M12 — Licence-gate rationale stale; attribution gap.** deny.toml
  bzip2/CDLA comments (table above), and systemically: BSD-licensed
  `zstd-sys` (crates.io: `BSD-3-Clause AND BSD-2-Clause`), xz's bundled
  C COPYING files (present in the `lzma-sys` crate file), SQLite
  (public domain, via `rusqlite` `bundled`, `Cargo.toml:62`) and UnRAR
  all require notice retention in redistribution; the repo ships no
  notices file and the README's SBOM claim (`README.md:54`) has no
  generating step. The 85%-coverage gate (table above) is likewise
  documented but has no enforcing job.

### Low / Info

- **L1 — Brand drift narrative superseded by the fix.**
  `docs/brand.md:14-23` and `packaging/brand/palette.json:8` say
  `bundled()` still carries M0 seeds; it returns M3 values now
  (`crates/sovera-theme/src/lib.rs:41-67`). Token tables themselves
  verify against `gui/app/ui/app.slint:36` ff. and palette.json.
  Also `docs/brand.md` cites "README.md line 3" for the tagline copy;
  the tagline now sits at `README.md:5`.
- **L2 — SPDX rule scope.** Non-Rust coverage in the SPDX section
  above vs the unqualified "every new source file"
  (`docs/CONTRIBUTING.md:68`); root `Cargo.toml` itself has no header.
- **L3 — Unsafe-crate list incomplete** (`docs/CONTRIBUTING.md:84`):
  omits the eight additional `forbid` crates and mislabels `gui/app`.
- **L4 — Example docs tense.** pdk-ts/webdav "at M5 one-shot" notes
  (table above); `examples/extensions/git-status-column/src/lib.rs:9-10`
  repeats it in a code comment; its README/manifest declare an
  `fs.read` grant the echo-only guest never uses. ADR-0017 `:120`
  puts `build.mjs` under `pdk-ts/`; it lives in
  `examples/extensions/webdav-url-copier/build.mjs`.
- **L5 — Signing-doc leftovers.** `docs/registry-signing.md:38`
  future tense for a shipped command; `crates/sovera-ext/src/registry.rs:35`
  comment truncates the pubkey hex with wrong digits (`…40887` vs
  actual `…40873` bytes at `:39-42`).
- **L6 — Validation snapshots need a superseded banner.**
  Both `docs/validation-*.md` are properly pinned to HEAD `baa6437` /
  alpha.1 artefacts, but at alpha.5 several P0s (version `0.0.0`,
  release default) are already fixed with no pointer forward.
- **L7 — ADR-0004 promises undelivered.** Trademark/fair-use policy
  (`:18`) and the extension derivative-work position "stated openly in
  the extension docs" (`:23`) exist nowhere else in the tree.
- **L8 — Misc.** `README.md:97` "GPL-3.0" for the or-later licence;
  `docs/design.md:53` cites a local `~/stitch_…zip` path; roadmap
  "23 jobs" (`docs/roadmap.md:3`) counts matrix legs (15 jobs →
  23 runs by expansion: core×5, gui-spike×3, packaging×2, extwasm×2)
  without saying so; SECURITY/SUPPORT "main (pre-alpha, unreleased)"
  tables post-date five tagged alphas.

## Positive controls (verified, keep doing this)

- **Links:** 105/105 relative Markdown links across tracked docs
  resolve to existing files and 0/0 checked anchors are broken
  (scripted extraction, this audit) — consistent with the lychee
  `docs` job in `CONTRIBUTING.md:213`.
- **SPDX:** 103/103 Rust files headered (counts above); workspace
  licence inheritance uniform across all 16 manifests.
- **Keys:** registry Ed25519 hex in `SECURITY.md` and
  `docs/registry-signing.md:17` byte-equals `PRODUCTION_REGISTRY_PUBKEY`
  decoded from `crates/sovera-ext/src/registry.rs:39-42`; GPG
  fingerprint `1C23EA45…D04F73` identical in `SECURITY.md`,
  `packaging/apt/releaserc:5`, `packaging/README.md:23` and
  `release.yml:704,782,799`.
- **i18n:** doc inventory = 74 msgids; every catalogue
  (en/de/fr/es/zh-CN/pseudo) holds exactly those 74; `app.slint`
  `@tr` sites match (incl. the `@tr("Extension {}", …)` format-arg
  forms at `gui/app/ui/app.slint:851,903,927,951,1166,1374`);
  freeze-counter output reproduces the appendix exactly
  (term 868 / tui 222 / gui 285, `docs/i18n-strings.md` appendix);
  break-glass log is current to 2026-12-11 (msgid 74,
  `app.slint:1454`).
- **Android toolchain docs:** `android/README.md` table matches
  `android/build.gradle.kts` (AGP 8.7.0), wrapper properties
  (Gradle 8.9) and CI (`ci.yml:723,742-765`: JDK 17 Temurin, API 35,
  build-tools 35.0.0, NDK 30.0.16248370, CMake 3.22.1, locked
  cargo-ndk); committed wrapper jar SHA-256 equals the value printed
  in `android/README.md:57`. `gui/android/README.md` claims (shared
  Slint tree, `sovera_android` lib name vs manifest, cdylib,
  `create_mobile_ui` at `gui/android/src/mobile.rs:78`) all verify.
- **CI tables:** root `CONTRIBUTING.md` job table lists exactly the
  15 `ci.yml` job ids; Slint apt package list matches `ci.yml:174-177`;
  per-crate test commands name real packages/features
  (`sovera-gui --features gui`, `sovera-archive --features rar` —
  feature exists at `crates/sovera-archive/Cargo.toml:19`).
- **Evidence honesty:** `docs/m6-a11y-matrix.md:92-94` refuses a WCAG
  claim with sign-off explicitly not granted; `docs/m6-performance.md:9-26`
  forbids quoting shared-runner numbers as targets; both validation
  docs pin their HEAD/run/artefact baselines.
- **Examples:** manifest ids, capability kinds and README install/run
  instructions agree across all seven examples (e.g. bulk-tagger
  enable id vs `sovera.toml` `id`); esbuild 0.28.2 / Javy 9.1.0 pins
  agree across `package.json`, `build.mjs` and `ci.yml:585-618`.

## Not verified

- Actual signer certificates, Ed25519 sidecars or GPG repo trees of
  the published alpha.4 (or alpha.5) artefacts — needs artefact
  download + `apksigner`/`gpg --verify`; static constraint forbids
  the build-side route and the alpha.1 validation does not transfer.
  H2 is therefore a *documentation contradiction*, with the artefacts
  as arbiter.
- Whether any workstream's current CI run is green at `6cf8f14`
  (validation run 48374947318 covers `baa6437` only).
- Full 951-package licence graph against `deny.toml` allow-list
  (sampled: all archive codecs, Slint, mlua, zip, sevenz-rust2 via
  crates.io API); a `cargo deny` run is a CI act, not a static one.
- Whether `sovera-term` is published on crates.io at all (no
  `publish = false` in its manifest, unlike nine sibling crates) —
  determines the correct replacement text for `cargo install sovera`.
- Runtime behaviour behind doc claims: TalkBack journeys, device
  budgets, SLINT renderer selection, `cargo install`/`cargo test`
  outcomes, macOS 12 deployment floor.
- `secrets/` contents (excluded by instruction) and the gitignored
  `sovera-docs/` suite (existence inferred from `.gitignore` only).

## Top-10 remediation (cheapest accuracy fixes first)

1. **Version/ADR text sweep** (minutes): alpha.4→alpha.5-next +
   "last published alpha.4" wording in `README.md:13`,
   `docs/roadmap.md:3`; ADR ranges `0001..0014`→`0001..0018` in
   `README.md:104,128`, `docs/README.md:14`; append ADR-0016…0018 rows
   to `docs/adr/README.md`.
2. **Crate/index lists** (minutes): add archive/hash/preview/tui (and
   `gui/android`) to `README.md:105-118` and `docs/architecture.md:11-23`;
   fix `docs/architecture.md:25` future crate name; replace
   `docs/README.md:5,33` M0/future-workflows text and index the 11
   missing docs; extend `README.md:122-129`.
3. **Two false sentences + one bad command** (minutes):
   `README.md:85`/`CONTRIBUTING.md:102` extwasm-default sentence;
   `cargo install sovera` → verified form (`README.md:62`, ADR-0010
   amendment note).
4. **Delete or create `budget_sizes.sh`** (minutes either way):
   remove the four references (M8) or land the script before citing it.
5. **Dead-reference repairs** (minutes): `SECURITY.md:81` → point at
   `docs/m6-security.md`; add "local research suite, not in this repo"
   disclaimers to the three m6 docs (mirroring `docs/adr/README.md:3`);
   add superseded-in-part banners to both validation docs (L6).
6. **Brand narrative correction** (minutes): `docs/brand.md:14-23,214`
   and `packaging/brand/palette.json:8` — record that `bundled()` was
   aligned to M3 (theme `lib.rs:41`), keep seed values as history.
7. **Signing reconciliation** (one verified fact + text edits):
   run `apksigner --print-certs` on a published alpha APK in CI, then
   align `SECURITY.md:65-66`, `docs/release-signing.md` (status +
   snippet vs `build.gradle.kts:82-92`), `docs/m6-security.md:65` and
   the `release.yml` notes template to the observed signer.
8. **Refresh `docs/m6-security.md`** (an hour): close B/D-pending rows
   against the merged code, record the first green `security` run,
   fix v1-key/`reason`/`unmaintained` wording (M9).
9. **Licensing discharge** (half a day): replace the two
   `LicenseRef-Unrar` placeholders with the recorded assessment
   (metadata MIT/Apache-2.0; bundled terms permit handling use with
   notice; SOVERA is decompression-only; `rar` stays out of shipped
   builds until assessed), add `THIRD_PARTY_NOTICES` (UnRAR paragraph,
   zstd BSD, bzip2, xz, SQLite), correct the `deny.toml:82-87`
   bzip2/CDLA comments, and either generate the SBOM `README.md:54`
   promises or delete the claim.
10. **Platform/distribution/architecture honesty pass** (half a day):
    split `README.md:42-63` into "1.0 targets" vs "current
    artefacts" (drop scoop/AppImage/MSI/universal claims or label
    them planned; source or remove the minimum-version floors);
    remove rayon/notify/Skia/cargo-dist claims (M6) or mark the
    architecture sketches illustrative and fix the trait block (M7);
    state the deb/rpm/winget numeric-version presentation (M1).
