# SOVERA documentation

This directory is the entry point for SOVERA's implementation documentation. It describes the architecture the code is being built against and the milestones that gate 1.0.

> **Status: M0 — scaffold (pre-alpha).** Documents describe the accepted design; code lands milestone by milestone. Where a document and the code disagree, the code and its tests win, and the document gets fixed in the same change.

## Index

| Document | What it answers |
|---|---|
| [architecture.md](architecture.md) | What are the crates, processes, capability boundary, VFS contract, renderer policy and performance budgets? |
| [roadmap.md](roadmap.md) | What ships in M0-M7, what are the exit criteria, and what is deferred to 1.1/1.2? |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How do I build, verify, commit and get a change reviewed? |
| [adr/README.md](adr/README.md) | Why was each major decision made? ADR-0001 .. ADR-0014, immutable once accepted. |

## Where to start

**If you are contributing code**, read in this order:

1. [architecture.md](architecture.md) — the crate you will touch and the layer it belongs to.
2. [CONTRIBUTING.md](CONTRIBUTING.md) — verification, unsafe policy and review rules.
3. [roadmap.md](roadmap.md) — the current milestone and what is in scope.
4. The ADRs for any subsystem you change ([adr/README.md](adr/README.md)).

**If you are reviewing or designing**, read in this order:

1. [adr/README.md](adr/README.md) — the decision log, including superseded decisions.
2. [architecture.md](architecture.md) — how the decisions compose.
3. [roadmap.md](roadmap.md) — sequencing, gates and post-GA scope.

## Verification gate

CI is the verification gate, not a local workstation. The `core` workflow runs formatting, clippy with warnings denied and the test suite; `docs` checks links. The face, mobile, benchmark and release workflows are added as their milestones land. Until then, the local loop in [CONTRIBUTING.md](CONTRIBUTING.md#local-loop) covers what CI does not yet run.

A change is ready to merge when the required CI checks pass and the review rules in [CONTRIBUTING.md](CONTRIBUTING.md) are satisfied. See [CONTRIBUTING.md](CONTRIBUTING.md#verification) for the workflow list.

## Documentation rules

- Every code example must run as written, or be explicitly marked as illustrative.
- Claims about behavior are checked against the code and the ADRs before they are written.
- Documentation changes ship in the same pull request as the behavior they describe.
- ADRs are append-only: a superseded decision gets a new ADR, never a rewrite.
