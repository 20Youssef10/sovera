---
date: 2026-12-11
category: episodes
status: draft
tags: [audit, synthesis, sovera]
---

# SOVERA full-codebase audit — final synthesis

Orchestrator synthesis of workstreams 1–8 (`01`–`08` in this directory,
plan and running log in `00-orchestrator-plan-and-log.md`). Static review
only: no local builds or tests were run, per owner instruction. All
build/runtime claims in the tree (including "green in GitHub Actions")
are therefore **unverified by this audit** and listed as such in each
report's "Not verified" section.

## Verdict

**Not ready for GA sign-off; acceptable as pre-alpha only with the
Criticals and the sandbox High fixed before any wider distribution.**
This aligns with the workstream verdicts: WS2 REQUEST CHANGES, WS3
Block, WS5 FAIL-for-GA / PASS-WARN-as-pre-alpha. No workstream found a
reason to distrust the project's foundations — the dependency graph is
acyclic, the core is face-free, headers/links/i18n inventories are
exact — but three Criticals and a broken sandbox promise are not
compatible with the documented security/architecture claims.

## Totals (as reported; overlapping findings counted per workstream)

|  | Critical | High | Medium | Low/Info | Total |
|---|---|---|---|---|---|
| WS1 Architecture | 0 | 3 | 6 | 10 | 19 |
| WS2 Rust core | 1 | 12 | 29 | 30 | 72 |
| WS3 GUI/TUI/CLI | 2 | 17 | 32 | 11 | 62 |
| WS4 Security | 0 | 3 | 9 | 11 | 23 |
| WS5 QA/tests | 0 | 4 | 7 | 6 | 17 |
| WS6 CI/release | 0 | 4 | 10 | 7 | 21 |
| WS7 Docs/licensing | 0 | 5 | 12 | 8 | 25 |
| WS8 Android | 0 | 5 | 9 | 10 | 24 |
| **Total** | **3** | **53** | **114** | **93** | **263** |

## Cross-cutting themes (arbitrated)

1. **Extension sandbox does not hold as written (High, corroborated
   WS2 H-1 + WS4 H1).** Grant matching is textual prefix matching with
   no canonicalisation: a `/docs/**` grant reaches
   `/docs/../../.ssh/id_rsa` (`grants.rs:463`, `path.rs:442`,
   `gateway.rs:122`). Compounded by WS3 H-1: `sovera ext install`
   grants every manifest capability unconditionally, ignoring its own
   `--yes-grant-all` flag. WS1 adds context: no shipped binary currently
   constructs the extension hosts, so this is a latent break in the
   core security promise rather than a live-exploitable path today —
   it must be fixed *before* the hosts are wired up, not after.
2. **Release pipeline integrity (High, corroborated WS4 + WS6).**
   No action is SHA-pinned (`dtolnay/rust-toolchain@master` ×15 in
   secret-bearing jobs); the production registry Ed25519 key is used in
   CI and "verified" against a pubkey derived from the same PEM
   (`release.yml:1112-1134`), contradicting `docs/registry-signing.md`.
   Orchestrator arbitration: treat the combined signing item as High
   (WS6's rating) rather than WS4's Medium, because the workflow
   contradicts the project's own stated key-handling rule. Add WS6's
   winget-before-Release, Homebrew wrong-bytes checksum, and
   staged-tree `SHA256SUMS`/`MANIFEST.json` findings, plus WS8's silent
   debug-signing fallback — the pipeline has not yet had a rehearsed
   clean run (5 `fix(release)` commits in ~4.5 h on 2026-12-10).
3. **Destructive actions can hit the wrong files (Critical ×2, WS3).**
   TUI picker mode keeps mutation verbs live while rendering no dialogs
   (invisible delete confirmations), and marks are bare view indices
   retained across sort/filter/hidden toggles. These are the audit's
   most urgent user-safety items: silent data loss, not theoretical risk.
4. **Unsafe/JNI boundary (Critical ×1 + High, WS2 C-1 + WS3 H-4).** A
   *safe* function wraps `OwnedFd::from_raw_fd` (`saf.rs:270-291`) —
   double-close UB from safe callers — and several JNI entries lack the
   `catch_unwind` the a11y module itself mandates, letting a Rust panic
   cross into the JVM. Reassuringly, only 4 unsafe constructs exist in
   the 9 core crates (8 crates `#![forbid(unsafe_code)]`).
5. **SAF correctness cluster (Highs in WS2 + WS8).** Display-name-based
   path resolution (wrong-document write/delete risk), stale-cursor
   recursive `create_dir`, rename that silently lands in the wrong
   parent, picker results lost on process death, restored grants losing
   WRITE, ms-vs-seconds timestamp mismatch. Individually Medium–High;
   together they say the SAF backend is the least mature VFS backend.
6. **Test system gives false confidence (High ×4, WS5).** CI claims
   conformance suites run against SAF/archive backends that are never
   invoked; `gui/android`'s 15 tests never execute in CI; the PTY e2e
   can skip to green because the `tui` job never builds the binary it
   needs; `MemoryVfs` fidelity gaps (always-`None` `modified`) mask
   backend bugs. The testkit is well-built — it is under-wired, not
   under-designed.
7. **Archive parser safety (High in WS4, High in WS2).** The bomb rule
   needs >1 GiB *and* >100× before tripping, whole entries are buffered
   in memory, ISO mount allocates header-sized `vec!`s, and
   tar/7z/RAR readers return the first duplicate entry while the index
   keeps the last — silently wrong bytes. The UnRAR licence gate
   (WS7 H1, corroborating WS4) rests on a wrong premise: the wrappers
   declare MIT/Apache-2.0; the bundled notice and the commercial-use
   assessment required by `docs/m6-security.md:116` are absent.
8. **Documentation outruns the build (Highs in WS1/WS5/WS7).**
   `docs/architecture.md` still describes M0 (missing crates, phantom
   features, a trait snippet that no longer matches the code); README /
   roadmap say alpha.4 is current while Cargo is alpha.5; platform and
   distribution claims (universal macOS, aarch64, scoop, notarized DMG)
   exceed the x86_64-only, prepare-only reality; "M6 complete" coexists
   with unwaived open TalkBack/performance criteria; ADR-0017 was
   silently superseded (zip 9 / sevenz-rust2 as-built, ADR still pins
   zip 2.x). None of this is fatal — all of it is cheap to fix — but
   right now the docs are the least trustworthy artefact in the repo.
9. **Architecture as-built vs as-described (WS1).** The Layer-1 facade
   rule ("no route to a backend except `sovera-core`") has no
   build-time guard and is bypassed by term/TUI/GUI; VFS writes are
   local-only with mount wiring callerless in production. The honest
   options are wiring it or re-scoping the claim in the ADRs — the
   current middle state is the worst of both.

## Positive controls (independently verified by ≥1 workstream)

- Acyclic internal dependency graph; `sovera-core` depends on no
  face/ext/archive crate; SAF/native/RAR correctly target/feature-gated.
- Registry transport is https-only with verify-before-parse and a
  pinned non-zero Ed25519 key in code (`registry.rs:39-44,95`);
  protocol-v2 caps (16 MiB / 8 calls / 256 KiB) match ADR-0017/0018.
- SPDX headers 103/103 Rust files; relative doc links 105/105 resolve;
  i18n freeze (74 msgids, literals 868/222/285) verified exact against
  Slint and all six catalogues.
- Android manifest carries zero `<uses-permission>` elements.
- 8 of 9 core crates `#![forbid(unsafe_code)]`; CI tokens least-privilege
  and step-scoped; `secrets/` untracked and gitignored (confirmed by
  git, contents never read); cargo-deny gate scaffolding is sound in
  design (the UnRAR placeholder *premise* is the problem, not the gate).

## Remediation waves (orchestrator ordering)

- **Wave 0 — stop-ship (before any wider distribution):** WS3 C-1/C-2
  (TUI blind/wrong-target deletes); WS2 C-1 (sound fd ownership);
  grant canonicalisation + `ext install` unconditional grant
  (WS2 H-1 / WS4 H1 / WS3 H-1); JNI `catch_unwind` (WS3 H-4).
- **Wave 1 — release integrity:** SHA-pin actions; remove production
  key from CI or pin-verify against the known fingerprint (pattern
  already exists for apt/RPM GPG at `release.yml:703-709`); fix
  winget ordering, Homebrew checksum, manifest-vs-assets checksums;
  fail closed on Android signing; `targetSdk` 36 and real `versionCode`.
- **Wave 2 — SAF + test wiring:** SAF H/M cluster (WS8 list); actually
  run SAF/archive conformance in CI or correct the claims; execute
  `gui/android` tests in CI; build the binary the PTY job needs;
  tighten `MemoryVfs` fidelity.
- **Wave 3 — parser/network hardening:** archive bomb limits +
  streaming reads + duplicate-entry policy; `net.fetch` egress policy
  (WS4 M1).
- **Wave 4 — honesty pass (cheap, do alongside):** rewrite
  `architecture.md` crate/trait sections; correct alpha.5/ADR-index/
  crate-list drift; record ADR-0017 supersession; either waive or
  downgrade the open M6 a11y/perf criteria; publish the bundled-UnRAR
  notice + commercial-use assessment or drop the `rar` feature from
  shipped builds; align README platform/channel claims with
  `release.yml` reality.

## Residual risks / not verified

Everything requiring execution: all "green CI" claims, runtime
behaviour of the Criticals/Highs (statically evidenced, not reproduced —
no builds/tests were permitted), TalkBack and physical-device
performance evidence (already recorded OPEN in `docs/m6-a11y-matrix.md`),
signing-key custody outside the repo, and third-party crate audit
beyond `Cargo.lock`/`deny.toml` inspection. Recommended verification
route: cloud CI (GitHub Actions), consistent with owner preference for
cloud builds over local ones.

## Engagement record

Eight workstreams (architecture, Rust core, GUI/TUI/CLI, security,
QA/tests, CI/release, docs/licensing, Android) ran in parallel,
2026-12-11, static review only. This synthesis arbitrates overlaps
(grant-scope WS2/WS4, pinning/signing WS4/WS6, SAF WS2/WS8, M6
completeness WS5/WS7, UnRAR WS4/WS7) and sets the wave ordering above.
No source files were modified by this audit; the only new files are
this directory's ten reports. Fixes require a separate, authorised
engagement.
