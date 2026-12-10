# GUI design direction (M3)

## Decision

The three Stitch mockups were reviewed against SOVERA's pillars: *simple by default, powerful on demand*, WCAG 2.2 AA, native performance, and Slint feasibility.

| Mockup | Verdict |
|---|---|
| `sovera_desktop_file_manager_2` — light, sidebar + single list + preview + status bar | **Canonical default face.** Adopt as the 1.0 default. |
| `sovera_desktop_file_manager_1` — dark, dual panes + palette + dense metadata | **Canonical Pro face.** Adopt as the on-demand power mode. |
| `sovera_friendly_simple_default_variant_a` | Near-duplicate of the light default; keep only its slightly roomier breadcrumb/spacing as refinements. |
| High-contrast Stitch variant | Not a separate face — becomes the bundled high-contrast theme shared by both faces. |

Choosing only the dark Pro view would violate "everyone"; choosing only the light view would waste the validated power-user layout. Both share one layout grammar and one token set, so the marginal cost of Pro is a theme + pane toggle.

## Layout grammar

- Native window chrome (no browser look): title "SOVERA", back/forward, breadcrumb with edit affordance, right-aligned global search (⌘K / Ctrl-P), view switcher, info button.
- Left sidebar: Quick access (Desktop, Downloads, Documents, Recent), Bookmarks, Mounts (with connected dot), Tags, Devices.
- Centre: file table with Name / Modified / Size / Kind columns; folders before files; one selected row with a clear accent fill.
- Right: preview/inspector pane — thumbnail, name/type badge, Information rows, Tags.
- Bottom: status bar — item count + selection size on the left, free space on the right.
- Pro mode adds a second independent pane, per-pane tab strips, a parent column, denser rows, and the command palette overlay (`SUVERA` in the mockup is a typo — product name is **SOVERA**).

## Tokens (from the mockups, mapped to `sovera-theme`)

| Token | Light default | Dark Pro |
|---|---|---|
| `bg.primary` | `#f8f9ff` | `#0b1326` |
| `bg.pane` | `#ffffff` | `#0f172a` |
| `bg.row.selected` | `#eff6ff` | `#164e63` (cyan 15% over slate) |
| `border.subtle` | `#e2e8f0` | `#334155` |
| `fg.primary` | `#0b1c30` | `#dae2fd` |
| `fg.muted` | `#434655` | `#bcc9cd` |
| `accent.primary` | `#2563eb` | `#06b6d4` |
| `focus.ring` | `#2563eb` + 2px outer ring | `#22d3ee` + 1px outer ring |
| UI font | Inter 14px body | Inter 13px body |
| Technical text | Inter tabular numerals | JetBrains Mono 11–12px |
| Row height | 40 px | 28–32 px |
| Radius | 4–8 px | 4 px |

High-contrast theme: near-black on near-white, ≥7:1, thick focus ring, icons **plus** text labels (never colour alone), 44 px targets.

## Implementation constraints for M3

- Slint 1.19 markup compiled into `gui/app`; no webview, no HTML runtime.
- The light face is the default; Pro is toggled with `F8` (same verb as the TUI).
- Preview renderers: images via `image`, text/code via `syntect`, Markdown via `pulldown-cmark`; PDF is currently descriptor-only (`pages: 0` — the optional `pdfium-render` feature declares the dependency but no code links libpdfium, so no page count is invented; see `docs/architecture.md`).
- Native dialogs only through `gui/native` (`rfd`), with no-op fallbacks for CI.
- Every element declares `accessible-role` and `accessible-label`; contrast and focus tokens are CI-checked.
- RTL mirroring must be explicit (Slint has no automatic full layout mirroring): mirrored component variants for Arabic/Hebrew, validated with pseudo-RTL CI.

Mockup source: Stitch project `2514025464881383607` (exports were held in a local `~/stitch_sovera_gui_m3_desktop_mockups.zip` at authoring time; that path is not in this repository and is not needed to build the GUI — the tokens and layout above are the in-repo record).
