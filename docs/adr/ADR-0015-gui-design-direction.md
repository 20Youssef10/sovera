# ADR-0015: GUI design direction — light default, dark Pro, high-contrast theme

Status: Accepted | Date: 2026-12-05 | Feeds M3 (Slint GUI desktop alpha) | Mockups: Stitch project `2514025464881383607`

## Context
Three Stitch mockups were exported and reviewed: a light single-pane file manager with sidebar, breadcrumb, preview and status bar; a dark dual-pane Pro view with a command palette and dense metadata; and an accessibility-first high-contrast variant. SOVERA's positioning is "simple by default, powerful on demand" with WCAG 2.2 AA and a Rust-native Slint GUI.

## Decision
Adopt **one dual-mode design system**, not three faces:
1. **Light friendly layout is the default face** — sidebar, single list, preview, status bar, 40px rows, restrained blue accent (`#2563eb`).
2. **Dark dense layout is the Pro face**, toggled with `F8` — two independent panes with tabs, parent column, palette, 28–32px rows, cyan accent (`#06b6d4`).
3. **High contrast is a theme**, not a separate layout — ≥7:1, thick focus ring, icons plus text, 44px targets.
The canonical tokens and layout grammar are recorded in `docs/design.md`. The mockup typo "SUVERA" is corrected to SOVERA; one near-duplicate light mockup contributes only spacing refinements.

## Consequences
- M3 builds both layouts from one `.slint` component tree and one `sovera-theme` token set; Pro is a mode, not a second app.
- Slint has no automatic full RTL mirroring: mirrored component variants plus pseudo-RTL CI are required before the a11y gate passes.
- Preview renderers use Rust crates (image/syntect/pulldown-cmark, PDF behind an optional feature); no webview and no HTML rendering.
- Native dialogs go through `gui/native` (`rfd`) with no-op fallbacks so headless CI stays green.
- Accessibility tree properties (`accessible-role`, `accessible-label`) are authored in the Slint markup and asserted in CI.

## Alternatives considered
- **Dark Pro as the only/default face**: fastest to mock but contradicts the "everyone" audience and the 1.0 usability target (time-to-first-file <30s).
- **Light only**: misses the validated dual-pane power UX and wastes the TUI/CLI parity work already done.
- **Three independent faces**: triple maintenance and an accessibility nightmare; rejected.
