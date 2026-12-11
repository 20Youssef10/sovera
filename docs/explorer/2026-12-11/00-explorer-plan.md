---
date: 2026-12-11
category: episodes
status: draft
tags: [explorer, design, ux, android-saf, ci]
---

# SOVERA Explorer — implementation brainstorm (plan)

Owner spec (2026-12-11):

1. SOVERA holds all storage/files permissions (desktop + Android grant model).
2. Desktop: first screen = Home with Partitions, Desks(ktop), Quick Access, Network, etc.
3. Android/mobile: three tabs — Local (main storage, dual-app storage,
   Downloads, System, Apps, Recycle Bin), Library (images, audio, videos,
   documents, new/recent files), Network. Every button opens its intended directory.
4. `Android/data` and app directories handled properly through SAF.
5. UI/UX responsive across phone / tablet / desktop.
6. CI build: add the remaining architectures.

## Orchestrator scan of current state

- Desktop GUI (`gui/app/ui/app.slint`): single-window app with a `Sidebar`
  (QUICK ACCESS section at :235); no Home landing with Partitions/Network
  sections; no Library concept anywhere (grep: no library/recycle UI).
- Trash: core `trash_by_default` config + `LocalBackend` via `trash` crate on
  desktop; SAF backend degrades Trash → permanent `deleteDocument`
  (documented in `sovera-vfs/src/saf.rs:350`) — no Android recycle bin today.
- SAF: picker grants + per-op rechecks exist (`SafBridge.java`, `saf.rs`);
  no special handling of `Android/data`, `Android/obb`, per-app dirs, or
  secondary volumes today.
- CI: core matrix already runs ubuntu x86_64/arm, windows x86_64/arm,
  macOS Intel (+ aarch64-apple-darwin cross-check); **release desktop
  artefacts are x86_64-only** (linux/windows/macos) though README claims
  aarch64 (Tier 2) + macOS universal. Android release builds 3 ABIs.
  extwasm/gui-spike matrices are narrower.

## Workstreams (parallel)

| # | Workstream | Agent | Output |
|---|---|---|---|
| 1 | Requirements + acceptance criteria + ambiguity log | `leadership/requirements-analyst` | `01-requirements.md` |
| 2 | Backend architecture (storage roots, library service, recycle bin, SAF flows, APIs) | `architecture/system-architect` | `02-backend-architecture.md` |
| 3 | Responsive UX/IA (desktop home, tablet, phone 3-tab) | `frontend/ux-engineer` | `03-ux-responsive-design.md` |
| 4 | Android specifics (SAF Android/data + obb, dual storage, MediaStore library/trash, permissions) | `extended/mobile-engineer` | `04-android-saf-design.md` |
| 5 | CI remaining architectures — IMPLEMENT (workflows only) | `devops/devops-lead` | code + `05-ci-architectures.md` |

Constraints: design docs in this directory; devops edits only
`.github/workflows/**` (+ packaging scripts only if arch naming in the
release jobs requires it — report first if so); no local builds/tests
(owner rule — CI verifies); British English; verify library/platform
facts (Slint responsive APIs, MediaStore trash API levels, SAF scoped
storage rules, GitHub runner labels) from official docs, cite sources.

## Implementation log

- 2026-12-11: brainstorm closed (01–06 committed; CI archs implemented
  and proven on runs 48844247932/48844345101). Owner said "continue" —
  proceeding on adopted defaults (synthesis D1–D10; overrides still
  welcome). Batch 1 launched: S0 trash trait (vfs), StorageRoots
  registry (core), Desktop Home + sidebar RootId (gui) under a fixed
  roots API contract. Android Local/Library slices follow once the
  roots/router API lands.

Defaults adopted where spec is ambiguous (flagged in 01 for owner override):
"Desks" = Desktop folders; "dual-app storage" = per-app storage browsing
(`Android/data/<pkg>`) plus secondary-volume app storage; "System" =
system directories listing (read-only where the OS requires);
"Apps" = installed-apps listing opening app data/docs where permitted.
