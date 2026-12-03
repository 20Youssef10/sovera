# ADR-0007: ratatui for the TUI

Status: Accepted | Date: 2026-12

## Context

The TUI needs: active maintenance, virtualized rendering of 100k-entry lists at 60 fps, widget flexibility (tables, trees, preview panes), cross-platform terminal support (Unix + Windows VT), and a large enough community for hiring and contributions.

Candidates: ratatui (fork of tui-rs, actively developed), cursive, tuirel-class new entrants, or hand-rolled rendering.

## Decision

**ratatui** (v0.30.x line) for SOVERA's TUI.

Evidence:

- De-facto standard Rust TUI framework with the largest ecosystem (ratatui.rs docs, widget crates such as ratatui-widgets, active release cadence — v0.30 stable line as of June 2026).
- Buffer-diff rendering model fits the 16 ms frame budget; 0.30's smarter buffer diffing and multi-column tables directly serve file-list use cases.
- Widely proven in production terminal tools (including file-manager-class apps: felix, joshuto, and the category benchmark yazi itself is built on the async + ratatui-adjacent ecosystem).

## Consequences

- SOVERA's TUI is a ratatui app with custom widgets (virtualized file list, parent column, preview panel, transfer manager) — widget work is budgeted in M2.
- Immediate-mode model means SOVERA keeps its own pane/tab state and re-renders diffs (aligned with core's change-feed design, 04 §3).
- Windows legacy console: ratatui requires VT mode; SOVERA enables it programmatically and documents the legacy-conhost fallback (plain output + hint to use Windows Terminal).
- Version pinning: minor-version upgrades of ratatui go through the snapshot-test matrix before merge.

## Alternatives considered

- **cursive**: higher-level abstractions but heavier abstractions over terminal diversity; smaller momentum in the file-manager space.
- **Hand-rolled**: full control but months of terminal-compatibility work (CJK widths, Sixel/Kitty protocols, resize races) before feature one — rejected.
- **Reusing yazi**: different architecture and license-compatible but a fork would inherit its opinionated model; SOVERA's TUI must share *our* core session model — clean-room with ratatui is cheaper than refactoring a foreign app.
