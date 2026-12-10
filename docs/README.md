# SOVERA documentation

This directory is the entry point for SOVERA's implementation documentation. It describes the architecture as built in this tree and the milestones that gate 1.0.

> **Status: M6 — Hardening, with recorded waivers (pre-alpha, workspace version 0.1.0-alpha.5).** `v0.1.0-alpha.4` is the last published pre-release. Where a document and the code disagree, the code and its tests win, and the document gets fixed in the same change. Known open items are recorded explicitly rather than papered over: Android TalkBack two-device journeys and manual desktop screen-reader journeys lack device evidence (open waiver item M6-A11Y-01, see [roadmap.md](roadmap.md)), physical-device performance numbers are deferred to the M7 release candidate under waiver M6-PERF-01 (see [m6-performance.md](m6-performance.md)), and several documented security/architecture invariants are not yet true in the shipped faces (see [architecture.md](architecture.md), "As-built divergences").

## Index

| Document | What it answers |
|---|---|
| [architecture.md](architecture.md) | What are the crates, processes, capability boundary, VFS contract, renderer policy and performance budgets — as built today, including where faces still bypass the facade? |
| [roadmap.md](roadmap.md) | What ships in M0-M7, what are the exit criteria, what is waived or still open, and what is deferred to 1.1/1.2? |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How do I build, verify, commit and get a change reviewed? |
| [adr/README.md](adr/README.md) | Why was each major decision made? ADR-0001 .. ADR-0019, immutable once accepted (supersession via a new ADR). |
| [design.md](design.md) | What does the GUI look like and which design tokens does it use? |
| [brand.md](brand.md) | What is the SOVERA mark, palette and usage authority? |
| [i18n-strings.md](i18n-strings.md) | What is the frozen GUI string inventory, and how does the break-glass log work? |
| [m4-acceptance.md](m4-acceptance.md) | M4 Android acceptance checklist (TalkBack journeys still open; superseded in part by the M6 records). |
| [m4-security.md](m4-security.md) | M4 mobile security design review (pre-implementation record; superseded in part by [m6-security.md](m6-security.md)). |
| [m6-a11y-matrix.md](m6-a11y-matrix.md) | M6 accessibility evidence matrix: which rows CI evidences, and which manual rows remain open. |
| [m6-performance.md](m6-performance.md) | M6 budget evidence, the publish-don't-gate philosophy and waiver M6-PERF-01. |
| [m6-security.md](m6-security.md) | M6 STRIDE delta review, sign-off checklist and the UnRAR commercial-use assessment. |
| [registry-signing.md](registry-signing.md) | How is the extension registry index signed, and where does the key live? |
| [release-signing.md](release-signing.md) | How are published Android APKs signed (GA-labelled keystore, debug fallback)? |
| [validation-2026-12-10.md](validation-2026-12-10.md) | Whole-codebase validation snapshot at HEAD `baa6437` (superseded in part; see its banner). |
| [validation-platforms-2026-12-10.md](validation-platforms-2026-12-10.md) | Published alpha.1 artefact validation snapshot (superseded in part; see its banner). |

Third-party licence notices for bundled code (including the required UnRAR paragraph) live outside this directory at [../packaging/third-party-notices.md](../packaging/third-party-notices.md).

## Where to start

**If you are contributing code**, read in this order:

1. [architecture.md](architecture.md) — the crate you will touch and the layer it belongs to.
2. [CONTRIBUTING.md](CONTRIBUTING.md) — verification, unsafe policy and review rules.
3. [roadmap.md](roadmap.md) — the current milestone and what is in scope.
4. The ADRs for any subsystem you change ([adr/README.md](adr/README.md)).

**If you are reviewing or designing**, read in this order:

1. [adr/README.md](adr/README.md) — the decision log, including superseded decisions.
2. [architecture.md](architecture.md) — how the decisions compose, and where as-built behaviour still diverges.
3. [roadmap.md](roadmap.md) — sequencing, gates and post-GA scope.

## Verification gate

CI is the verification gate, not a local workstation. The `core` workflow runs formatting, clippy with warnings denied and the test suite; the `gui-spike`, `i18n`, `packaging`, `docs`, `budgets`, `security`, `budgets-published`, `tui`, `extwasm`, `archives-rar`, `android-contract`, `android-build` and `android-ui` workflows all exist and run in CI today (15 `ci.yml` jobs in total, expanding to more matrix runs). The `docs` job checks links. Until a given job covers something, the local loop in [CONTRIBUTING.md](CONTRIBUTING.md#local-loop) covers what CI does not yet run.

A change is ready to merge when the required CI checks pass and the review rules in [CONTRIBUTING.md](CONTRIBUTING.md) are satisfied. See [CONTRIBUTING.md](CONTRIBUTING.md#verification) for the workflow list.

## Documentation rules

- Every code example must run as written, or be explicitly marked as illustrative.
- Claims about behaviour are checked against the code and the ADRs before they are written.
- Documentation changes ship in the same pull request as the behaviour they describe.
- ADRs are append-only: a superseded decision gets a new ADR, never a rewrite. (A one-line status banner noting supersession, following the ADR-0001/ADR-0008 precedent, is the only permitted in-place amendment.)
