# ADR-0011: Spacedrive-aware competitive positioning

Status: Accepted | Date: 2026-12 | Amends doc 02 (Market Landscape) | Owner decision: acknowledge Spacedrive, restate differentiators honestly

## Context

Doc 02 claimed SOVERA would be "the only five-platform manager" and that "no shipping product
covers all four segments". **Spacedrive** (spacedriveapp/spacedrive, ~39k stars, $2M seed)
contradicts this: a Rust-core file manager with desktop (Tauri), mobile (React Native) and
CLI/daemon apps. As of December 2026 it is still **pre-1.0** (v2.0.0-alpha.2 Feb 2026; v3
announced with desktop binaries, no stable tag), its licence moved from AGPL-3.0 to the
**source-available FSL-1.1** (Apache-2.0 after two years), mobile parity is partial
(iOS TestFlight / Android beta), and it has **no terminal face**. A spec whose market section
omits the most-funded adjacent project will not survive competent review.

## Decision

1. **Doc 02 gains a Spacedrive row and a dedicated subsection** (§2a) analysing it: strengths
   (P2P index sync, unified library across devices, cloud unification, funding), gaps relevant
   to SOVERA (no TUI/CLI, FSL licence not OSI open source, mobile parity partial, sync-centric
   rather than operations-centric model, no accessibility programme).
2. **Differentiator wording changes** from "only five-platform manager" to the defensible set:
   - **Terminal-first tri-face on one core** (GUI + TUI + CLI) — Spacedrive has no terminal face.
   - **GPL-3.0 (OSI)** vs FSL-1.1 source-available.
   - **Accessibility as a designed pillar** (WCAG 2.2 AA programme) — unclaimed by Spacedrive.
   - **Capability-scoped sandboxed extensibility** (WASM/Lua/native) vs Spacedrive's
     adapter-script model.
   - **Operations-first file management** (dual-pane, batch tools, VFS mounts) vs
     Spacedrive's library/sync-first model.
3. Doc 02 §8, the README decision log, and vision §3 (positioning) align to the same wording.
4. **Not adopted**: Spacedrive's library/index-first model stays a non-goal (doc 01 §6 adds it
   explicitly); we do not compete on P2P sync.

## Consequences

- The market claim survives contact with reality; reviewers and investors see the biggest
  adjacent project addressed head-on.
- Spacedrive's eventual 1.0 (and v3 line) is a standing reminder that "five platforms, one
  core" is contested space — our wedge is terminal + trust + accessibility, and those are
  visible in every surface.
- The feature matrix in doc 02 §5 gains a Spacedrive column, filled conservatively.
