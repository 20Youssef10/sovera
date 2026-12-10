# SOVERA brand identity

**Status: M7-prep brand system (workstream A).** Masters live in
`packaging/brand/`; this document is the usage authority. The application
icons and social card are derived from the GUI theme tokens — no separate
brand palette was invented.

## Provenance and drift audit

The GUI has three faces — light friendly default, dark Pro, and a shared
high-contrast theme ([docs/design.md](design.md), ADR-0015). Reading the
code surfaced one drift that brand consumers must know about:

- **Canonical M3 values** are supplied by `gui/app/src/preview.rs`
  (`theme_tokens()`) and mirrored in `gui/app/ui/app.slint`
  (`SoveraTheme`). These are the values used throughout this brand system.
- **`bundled()` now returns the same M3 values** (`crates/sovera-theme/src/lib.rs:41` ff.: `sovera.dark` `#0b1326/#dae2fd/#06b6d4`, `sovera.light` `#f8f9ff/#0b1c30/#2563eb`, `sovera.high-contrast` `#ffffff/#000000/#003d99`, doc-commented as the canonical ADR-0015 values matching `preview.rs::theme_tokens`). An earlier revision of this section (and the `drift_note` still present in `packaging/brand/palette.json`, outside this pass's file ownership) described `bundled()` as still carrying M0 seeds — that narrative is superseded by the alignment above; the seed triples below are retained as history only.
- **Historical seed values** (no longer returned by `bundled()`): light `#f7f8fa/#1b1e26/#2f6fed`, dark `#14161c/#e6e9f0/#5b9dff`, recorded in `packaging/brand/palette.json` under `seed_values_in_sovera_theme_crate` for auditability.

## The mark

A folder carrying an S, built on a 512-unit grid:

- **Tile** — rounded square, corner radius 112 units, filled with the dark
  face background (`sovera.dark bg_primary` `#0b1326`). The tile is part of
  the primary app icon only; mono variants omit it.
- **Folder tab** — rectangle at (100, 128), 136 × 88, radius 24, in
  `sovera.dark accent_primary` cyan `#06b6d4`. Its lower part is covered by
  the body, leaving the classic folder-tab bump at the top-left.
- **Folder body** — rectangle at (100, 168), 312 × 248, radius 36, in
  `sovera.light accent_primary` blue `#2563eb`. Body and tab tones are a
  fixed pairing (blue body, cyan tab) and must never be swapped or
  recoloured independently.
- **S ribbon** — a 46-unit stroked S centred on the folder front, cut out
  with an SVG `<mask>` so it is true negative space: on the tiled icon the
  navy tile shows through; in mono variants whatever is behind the artwork
  shows through. The S is the product initial formed as a filed layer —
  the same stacked-slab thinking as the file list itself.

The mark was rendered and checked at 512 px and at 48 px during authoring;
the folder silhouette, tab and S all remain legible at 48 px and at the
32 px favicon size.

### Clear space

Clear space `u` is ⅛ of the icon width (64 units on the 512 grid). Keep
at least `u` of empty space on every side of the icon or lockup; nothing
(type, rules, other marks, imagery) may enter it. For the horizontal
lockup, measure `u` from the icon height.

### Minimum sizes

| Artwork | Minimum digital | Minimum print |
|---|---|---|
| Full icon (tiled or mono) | 24 px | 8 mm |
| Horizontal lockup | 120 px wide | 35 mm wide |
| Social card | fixed 1200 × 630 | — |

Below 24 px use the 32 px favicon raster (`favicon-32.png`, rendered from
the same master) rather than scaling the horizontal lockup down.

## Colour

Brand colours are exactly the canonical M3 theme tokens. Full machine
readable definitions, seed-value drift record and computed contrast ratios
are in `packaging/brand/palette.json`.

| Brand name | Hex | Source token | Used for |
|---|---|---|---|
| SOVERA blue | `#2563eb` | `sovera.light accent_primary` | folder body; light accent |
| SOVERA cyan | `#06b6d4` | `sovera.dark accent_primary` | folder tab; dark accent; social-card rule |
| SOVERA night | `#0b1326` | `sovera.dark bg_primary` | icon tile; Android adaptive background; social-card ground |
| SOVERA night pane | `#0f172a` | `sovera.dark bg_pane` | inner tile on the social card |
| SOVERA ink | `#0b1c30` | `sovera.light fg_primary` | wordmark on light grounds; mono-dark default |
| SOVERA paper | `#f8f9ff` | `sovera.light bg_primary` | mono-light default |
| SOVERA mist | `#dae2fd` | `sovera.dark fg_primary` | wordmark/tagline on dark grounds |
| SOVERA focus cyan | `#22d3ee` | `sovera.dark focus_ring` | dark focus affordances only; not in the logo |
| SOVERA HC blue | `#003d99` | `sovera.high-contrast accent_primary` | high-contrast accent |

Theme token triples (canonical M3):

| Theme | `bg_primary` | `fg_primary` | `accent_primary` |
|---|---|---|---|
| `sovera.light` | `#f8f9ff` | `#0b1c30` | `#2563eb` |
| `sovera.dark` | `#0b1326` | `#dae2fd` | `#06b6d4` |
| `sovera.high-contrast` | `#ffffff` | `#000000` | `#003d99` |

Key computed contrast ratios (WCAG 2.x): ink on paper 16.34:1, mist on
night 14.34:1, SOVERA blue on paper 4.92:1, SOVERA cyan on night 7.62:1,
HC blue on white 9.87:1. Text pairs meet the ≥ 4.5:1 rule and accent pairs
the ≥ 3.0:1 large/UI rule enforced by
`crates/sovera-theme/tests/contrast_lint.rs`.

## Typography

The wordmark is SVG `<text>` (not outlined paths) with the stack

```
Inter, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif
```

Inter first, matching the GUI (`default-font-family: "Inter"` in
`gui/app/ui/app.slint`; Inter 14 px body in the light face, 13 px in Pro,
JetBrains Mono for technical text — `docs/design.md`). Wordmark settings:
uppercase, weight 700, letter-spacing ≈ 0.105 em. The font is **not**
embedded; renderers without Inter fall back along the stack, so allow the
lockup's clear space to absorb width differences. If the wordmark must be
pixel-identical everywhere, outline it at publication time — do not edit
the SVG text casually.

## Variants — when to use each

| File | Ground | Use |
|---|---|---|
| `logo-icon.svg` | — (own navy tile) | app icon everywhere; store listings; favicon source |
| `logo-icon-mono-light.svg` | dark | single-colour contexts on dark surfaces; artwork is `currentColor`, default SOVERA paper |
| `logo-icon-mono-dark.svg` | light | single-colour contexts on light surfaces; `currentColor`, default SOVERA ink |
| `logo-horizontal.svg` | light | headers, docs, release pages; navy tile icon + ink wordmark |
| `logo-horizontal-mono.svg` | either | one-colour reproduction (print, stamps); `currentColor` throughout, default SOVERA ink |
| `android/ic_launcher_foreground.svg` | night background layer | Android adaptive icon foreground (72% scale, central safe zone) |
| `android/ic_launcher_background.svg` | — | Android adaptive background layer (`#0b1326`) |
| `social-card.svg` | night | 1200 × 630 social/release banner |

Naming note: `mono-light` means *light-coloured artwork* (for dark
grounds) and `mono-dark` means *dark-coloured artwork* (for light
grounds). Both mono masters use `currentColor`; the default colour is
baked into the root `style` attribute and consumers may override it with
CSS `color`.

The social card tagline reuses the README wording verbatim — headline
"One file manager for every platform" with the README subline "A native
GUI, a terminal UI, and a scriptable CLI on a single Rust core."
(`README.md` line 5). A shorter suggested variant ("A native file
manager for every platform") was **not** used, to keep one tagline.

## Do / don't

- **Do** derive colours from `palette.json` tokens; **don't** introduce
  unrelated hues, gradients or drop shadows on the mark.
- **Do** keep the blue-body/cyan-tab pairing and the masked S cut;
  **don't** stretch, rotate, re-outline or fill the S.
- **Do** respect clear space and minimum sizes; **don't** place the tiled
  icon on a competing navy busy background (use mono-light instead).
- **Do** use mono variants for single-colour reproduction; **don't**
  fake a second colour by overlaying artwork.
- **Don't** rely on colour alone in high-contrast contexts (icon plus
  text label, per `docs/design.md`).

## File inventory

All files are under `packaging/brand/` unless stated. PNG/ICO/ICNS
rasters are generated from the SVG masters by `render-icons.sh`
(`rsvg-convert` preferred, ImageMagick fallback); regenerate, never
hand-edit rasters.

| File | Kind | Source / generator |
|---|---|---|
| `logo-icon.svg` | master SVG | hand-authored |
| `logo-icon-mono-light.svg`, `logo-icon-mono-dark.svg` | SVG | hand-authored (`currentColor`, masked cut) |
| `logo-horizontal.svg`, `logo-horizontal-mono.svg` | SVG | hand-authored (`<text>` wordmark) |
| `social-card.svg` | SVG 1200 × 630 | hand-authored |
| `android/ic_launcher_foreground.svg`, `android/ic_launcher_background.svg` | SVG | hand-authored |
| `logo-icon-1254.png` | PNG 1254 × 1254 | `render-icons.sh` (rsvg-convert) |
| `logo-icon-512.png`, `logo-icon-192.png` | PNG | `render-icons.sh` |
| `apple-touch-icon-180.png` | PNG 180 × 180 | `render-icons.sh` |
| `favicon-32.png` | PNG 32 × 32 | `render-icons.sh` |
| `social-card.png` | PNG 1200 × 630 | `render-icons.sh` |
| `android/mipmap-{mdpi,hdpi,xhdpi,xxhdpi,xxxhdpi}/ic_launcher.png` | PNG 48/72/96/144/192 | `render-icons.sh` (legacy 48dp set from `logo-icon.svg`) |
| `android/mipmap-*/ic_launcher_foreground.png` | PNG 108/162/216/324/432 | `render-icons.sh` (adaptive 108dp set) |
| `android/mipmap-*/ic_launcher_background.png` | PNG 108/162/216/324/432 | `render-icons.sh` |
| `sovera.ico` | ICO, 9 entries (16–256) | `render-icons.sh` via ImageMagick |
| `sovera.icns` | ICNS, 7 entries (16–1024) | `render-icons.sh` (python3-stdlib container assembly from PNG payloads) |
| `palette.json` | data | hand-authored from theme tokens |
| `icons.json` | manifest | hand-authored; consumed by the release workflow |
| `render-icons.sh` | bash | hand-authored; `bash -n` clean |

No AI-generated raster was used for the logo: a deterministic vector
master rasterised with `rsvg-convert` keeps geometry and token colours
exact and reproducible in CI, which an image model cannot guarantee for
a brand mark.

## Regeneration

```sh
./packaging/brand/render-icons.sh
```

The script uses `rsvg-convert` if present, else ImageMagick, and fails
loudly if neither exists. `.ico` generation needs ImageMagick; `.icns`
assembly needs python3 (stdlib only). `icotool`/`png2icns` were absent
in the authoring environment and are not required. ImageMagick's own
`.icns` writer emitted a bare PNG under an `.icns` name in that
environment and was rejected — shipping it would have been a fake
binary. `icons.json` is the machine-readable manifest (sizes, entry
types, generators) for the release workflow.

## Residual gaps

- **`sovera.icns` needs `iconutil` validation** on a macOS runner before
  it ships inside a `.app` bundle. It is structurally validated here
  (`file` recognises a Mac OS X icon; magic, entry table, PNG payload
  signatures/dimensions and total length checked programmatically).
- **`favicon.ico`** is not authored under that name; the release
  workflow should copy `sovera.ico` to `favicon.ico` when publishing web
  assets.
- **Wordmark font**: Inter is referenced, not embedded; lockup metrics
  vary slightly under fallback fonts (see Typography).
- **Theme seed drift (historical)**: `bundled()` has been aligned to the canonical M3 values (see Provenance); the stale `drift_note` in `packaging/brand/palette.json` still describes the pre-alignment state and is flagged for its owner — the token tables themselves verify against the code.
