---
date: 2026-12-11
category: episodes
tags: [explorer, ux]
status: draft
---

# SOVERA Explorer — responsive UX and information architecture (workstream 3)

Scope: how a first-time user moves through SOVERA on desktop, tablet and
phone once the Explorer spec (`00-explorer-plan.md`) lands: desktop Home
first screen, phone Local / Library / Network tabs, tablet in between.
This document specifies journeys, breakpoints, Slint mechanisms, visual
states, accessibility and copy. It does not design backend APIs (workstream
2), SAF mechanics (workstream 4) or CI (workstream 5).

Sources read: `00-explorer-plan.md`; `gui/app/ui/app.slint` (1,607 lines;
desktop face to line 1157, `MobileWindow` from line 1247);
`gui/app/src/state.rs`; `gui/app/src/lib.rs` (desktop host wiring);
`gui/android/src/mobile.rs` (mobile host wiring); ADR-0015, ADR-0013,
ADR-0016; `docs/design.md`; `docs/brand.md`; `docs/m6-a11y-matrix.md`.
All `app.slint` line citations below were verified against the working
tree at writing time.

Slint 1.19 capabilities were verified against the vendored 1.19.1 crate
sources in the local Cargo registry
(`i-slint-compiler-1.19.1/builtin_elements.rs`,
`i-slint-core-1.19.1/items.rs`, `context.rs`, `items/flickable.rs`, and
`widgets/common/listview.slint`), not from memory. Where an API does not
exist in 1.19.1 this document says so explicitly rather than inventing
one (§3.4).

Design law: ADR-0015 (one dual-mode design system: light default face,
dark dense Pro face on `F8`, high-contrast as a shared theme), the layout
grammar and tokens in `docs/design.md`, and the brand tokens in
`docs/brand.md` (which are exactly the GUI theme tokens; no separate
palette). Every deviation from those documents is listed in §9 with its
justification, as required by the brief.

## 1. Journey maps and friction catalogue

### 1.1 Desktop (≥1024px), first run

| Step | User action | System response | Friction today |
|---|---|---|---|
| 1. Launch | Opens SOVERA | Today: root `/` listing (`state.rs:104`); proposed: Home (§2.1) | **F1**: first screen is a root listing, not a map of the machine. A first-time user must already know where things live. |
| 2. Orient | Scans sidebar / Home sections | `Sidebar` (`app.slint:212`) lists QUICK ACCESS, BOOKMARKS, MOUNTS, TAGS, DEVICES | **F2**: sidebar sections overlap the proposed Home sections (Desktop, Downloads, Documents appear in both). Two clickable copies of one destination must never diverge. |
| 3. Descend | Clicks a destination | `request-open` → `GuiAction::Open` (`lib.rs:526-543`) | OK; bare names resolve against the current root (`resolve_open_target`, `lib.rs:242-260`). |
| 4. Browse | Arrow keys / click rows | `j`/`k`/`h`/`l`, `F7`, `F8`, palette (`app.slint:1036-1050`) | OK. Selection is clamped host-side (`state.rs:218-222`). |
| 5. Fail | Opens a missing/denied folder | Status line: `Cannot list …` (`lib.rs:1077-1083`) | **F3**: the error is one small mono-size sentence (`StatusBar`, `app.slint:646`); the file pane shows the generic `This folder is empty` copy (`app.slint:531`) for both a real empty folder and a failed listing. Users cannot tell "empty" from "broken". |

### 1.2 Phone (<600px), first run

| Step | User action | System response | Friction today |
|---|---|---|---|
| 1. Launch | Opens SOVERA | `MobileWindow` header + current listing (`app.slint:1247` ff.) | **F4**: no roots map. The user lands inside whatever directory the session holds, with only breadcrumb text (`app.slint:1372-1381`) to orient them. |
| 2. Find a folder | Looks for Downloads / Recycle Bin / Library | Today: nothing. Proposed: bottom tabs (§2.3) | **F5 (critical)**: missing destinations are dead ends; the only recovery today is the empty-state `Choose a folder` button (`app.slint:1466-1491`). |
| 3. Grant access | Taps a protected root (e.g. `Android/data`) | SAF picker via `saf-pick-tree` (`mobile.rs:566-571`); first-run auto-pick is gated on demonstrated interaction (`mobile.rs:29-48`) | **F6**: a picker that appears without explanation reads as an ambush. Cancel path must land on a useful list, never a void. |
| 4. Go back | System back / header `←` | Header back → `GuiAction::Back` (`app.slint:1331`, `mobile.rs:550`); no system-back wiring visible in `gui/android/src/` | **F7**: Android system back is not routed to `GuiAction::Back` in the current host code. Push navigation (§2.3) depends on workstream 4 fixing this. |

### 1.3 Friction catalogue (prioritised)

Severity is user-impact severity. Effort is relative implementation cost
once backend APIs from workstream 2 exist.

| ID | Problem (user-visible) | Recommendation | Impact | Effort |
|---|---|---|---|---|
| F1 | First screen is a raw root listing; no orientation map | Desktop Home as first screen (§2.1), sections mirroring sidebar destinations | High | Medium |
| F2 | Sidebar and Home duplicate destinations; copy can drift | One host-supplied destination list drives both (§2.1) | High (trust) | Low |
| F3 | Listing error looks like an empty folder | Per-pane error card distinct from empty state (§4.4) | High | Low |
| F4 | Phone has no roots map at all | Three-tab entry lists (§2.3) | Critical for spec | Medium |
| F5 | Missing destinations (Recycle Bin, Library, Network) are dead ends | Every Local/Library/Network row opens its directory (§2.3) | Critical for spec | Medium (UI) |
| F6 | SAF picker without context | Explain-then-pick grant card (§4.4) | High | Medium |
| F7 | System back unrouted on Android | Route system back → `GuiAction::Back`; per-tab stacks (§2.3) | High | Low–Med (host) |
| F8 | Tablet widths crowd the 212px sidebar + 280px preview | Width-conditional rail, preview collapses (§2.2) | Medium | Medium |
| F9 | Explorer browser tabs vs phone Local/Library/Network tabs — same word, two concepts | Distinct labels and a11y names (§5.2) | Medium (confusion) | Low |
| F10 | Library counts arrive slowly; faces have no loading pattern except preview text | Skeleton rows + polite status (§4.5) | Medium | Low |

## 2. Information architecture and navigation model

Breakpoint decision (applies everywhere below): layout is a function of
**window width in logical pixels** (`root.width` in Slint), not of device
class. A desktop window shrunk below 600px gets the phone face; a tablet
in landscape at ≥1024px gets the desktop face. This is the only model
Slint 1.19 supports natively (§3) and it matches ADR-0016 D2 (one `.slint`
tree, mobile variant). Thresholds: **phone <600px, tablet 600–1023px,
desktop ≥1024px**.

### 2.1 Desktop (≥1024px): Home first screen

**Rationale for ≥1024px:** the current desktop minimum content is
212px sidebar (`app.slint:216`) + fluid work area + 280px preview
(`app.slint:550`) + title bar chrome. Below ~1024px that sum leaves the
file list too narrow to elide usefully (Name column is 40% at
`app.slint:409`), so the tablet rail (§2.2) takes over instead of
shrinking three panes into illegibility.

Home is the default root at launch and the target of the SOVERA wordmark
in the sidebar (`app.slint:227-233`). It replaces today's bare `/`
default (`state.rs:104`). Home is a *view*, not a directory: Back from a
directory can return to Home via the back stack, exactly as it returns
to any previous root today (`state.rs:272-279`).

Sections, top to bottom (order is the owner's spec order: Partitions,
Desktop, Quick Access, Network, pinned/recent, primary folders):

| Section | Contents | Each entry opens |
|---|---|---|
| Partitions | One row/card per mount with capacity bar (§4.2) | The mount root (today `Local disk · connected` → `/`, `app.slint:260`) |
| Desktop | The Desktop folder | Desktop directory |
| Quick Access | Downloads, Documents, Recent (mirrors `app.slint:240-243`) | That directory / recent list |
| Network | Available network locations, or the section empty state (§4.4) | That location |
| Pinned / Recent | Pinned folders, then recently opened | That directory |
| Primary folders | Home folder shortcuts (Documents, Downloads, Pictures, Music, Videos where the platform provides them) | That directory |

**Sidebar ↔ Home relationship (the F2 rule).** The sidebar and Home are
two clickable copies of the same destination list. They must be fed from
one host-supplied model so they cannot diverge, and both fire the
existing `section(string)` → `request-open(string)` channel
(`app.slint:214`, `lib.rs:526-543`). Clicking an already-active
destination is a no-op with status feedback (`navigate_to` already
answers "already at …", `state.rs:398-402`); Home behaves the same.
Sidebar gains a `PARTITIONS` section heading (replacing today's single
MOUNTS row, `app.slint:254-260`) and a `NETWORK` section as real mounts
arrive; until then the heading is omitted rather than rendered empty —
an empty heading is a dead end.

**Selection and keyboard.** Home entries are ordinary activatable rows:
`j`/`k` move, `l`/Enter opens (existing `FocusScope`, `app.slint:1033-1051`).
Focus order on Home: TitleBar controls → sidebar → Home sections in
reading order → preview → status bar. After opening a directory, focus
lands on the first row (selection resets to 0 in `set_current_root`,
`state.rs:413`) — unchanged behaviour.

**Breadcrumb and back.** On Home the breadcrumb field shows `Home`
instead of a path (the field is a `LineEdit` today, `app.slint:320-324`;
typing a path there still opens it). Back/Forward buttons keep working
across Home ↔ directory transitions because Home is just another entry
in the back/forward stacks. `h`/Up from a top-level directory keeps
today's "Already at the top level" status (`state.rs:266-267`); Up from
Home is the same no-op — Home has no parent, and the UI must say so via
status rather than silently list `/`.

**Resize behaviour.** Crossing 1024px downwards swaps sidebar→rail and
drops the preview pane (§2.2); crossing 600px swaps to the phone face.
The current root, selection, marks and search query live in `GuiApp`
(`state.rs:68-93`), not in the face, so a face swap must not reset them.
One real risk: list scroll position is internal to Slint's `Flickable`
today; a face swap that recreates the `ListView` loses it. Hosts must
either keep the same list instance across the swap or restore
first-visible-row from `selected` (§8, risk R1).

**Pro mode on desktop.** Unchanged: `F8` toggles the dark dual-pane face
(`app.slint:668-732`). Home in Pro mode shows both panes on Home; opening
a directory from either pane navigates that pane, as today. Pro is
suppressed below 1024px (§2.2) — deviation D4 (§9).

### 2.2 Tablet (600–1023px): rail, one pane, touch-sized

**Decision: tablet gets the rail, not the phone tabs.** Rationale:
(a) at ≥600 logical px a 72px icon rail plus a single list pane fits
without crowding, and the rail carries the same destinations as the
desktop sidebar, so tablet and desktop share one mental model;
(b) bottom tabs would spend vertical space on a form factor that has
height to spare, and would fork tablet IA from desktop IA for no gain;
(c) the phone's three tabs exist because a phone cannot show a rail and
a list at once — that constraint does not apply at 600px.
Landscape tablets ≥1024px get the full desktop face by the width rule;
nothing device-specific is needed.

Tablet layout: 72px rail (glyph + abbreviated caption, §4.1) replacing
the 212px sidebar; single work pane; preview pane collapsed — selecting
a row shows the slim preview bar pattern already used on mobile
(`app.slint:1496-1539`), tap to expand. Title bar keeps back/forward,
breadcrumb and search; the Pro toggle and palette button remain (they
are keyboard-first affordances, harmless with touch). All touch targets
≥48px: rail buttons 48px, rows use the mobile 56px row
(`MobileFileRow`, `app.slint:1181`) instead of the desktop 40px
(`SoveraTheme.row-height`, `app.slint:67-69`). The high-contrast theme's
44px row token (`app.slint:67-69`) is the floor precedent; tablet
exceeds it at 48–56px. Sidebar section headings become rail tooltips /
accessible labels only (§5) — visible heading text would overflow 72px.

### 2.3 Phone (<600px): bottom tabs Local / Library / Network

The bottom tab bar has exactly three destinations, as spec'd. It is new
chrome: `MobileWindow` today has header, optional tab strip
(`app.slint:1388-1414`), list, preview bar, search and status
(`app.slint:1541-1605`) — no bottom bar. The existing top tab strip
(browser tabs) stays where it is; the bottom bar is a different concept
(F9) and must be labelled differently everywhere (§5.2).

**Entry lists.** Each tab's first screen is a plain list of rows; every
row opens its directory (owner spec: "Every button opens its intended
directory"). Rows reuse the `MobileFileRow` visual pattern (56px,
name + muted subline, `app.slint:1172-1245`) with glyph leading (§4.1).

| Tab | Rows (top to bottom) | Row destination |
|---|---|---|
| Local | Primary storage | Device internal storage root |
| | App storage (dual-app storage) | Per-app storage browser (`Android/data/<pkg>` root list) |
| | Downloads | Downloads directory |
| | System | System directories list (read-only where the OS requires — copy must say so, §6) |
| | Apps | Installed-apps list; row per app opens its data/docs where permitted, or a permission-denied state (§4.4) |
| | Recycle Bin | Recycle Bin directory (empty state §4.4) |
| Library | Images | MediaStore images aggregation |
| | Audio | Audio aggregation |
| | Videos | Video aggregation |
| | Documents | Documents aggregation |
| | New | Recently changed files ("new/recent") |
| Network | One row per network location | That location; empty state when none (§4.4) |

`Desktop` (owner spec item 2, "Desks") has no phone row: phones have no
Desktop folder. It remains a desktop/tablet destination.

**Navigation model.**

- *Push drill-in.* Tapping a row pushes that directory's listing onto
  the active tab's stack. The header Back button (`app.slint:1313-1333`)
  and folders-first sorting (`mobile.rs:656-661`) are unchanged.
- *Per-tab stacks.* Each tab owns its own stack (root path, selection,
  marks, search query). Switching tabs preserves each stack exactly —
  leaving Library mid-drill and returning must restore position. Today
  `GuiApp` holds one root plus browser tabs (`state.rs:72-75`); per-tab
  stacks are new host state (workstream 2 owns the API shape; §7 lists
  the UX requirement).
- *Tab-state preservation across the bottom bar.* The active tab is
  highlighted with `bg-selected` (existing strip pattern,
  `app.slint:1395`) and carries selected state in the a11y tree (§5).
  Re-tapping the active tab pops its stack to its entry list (standard
  phone convention; also the fastest way back to Local's root rows).
- *System back.* Pops the active tab's stack. At a tab's entry list:
  on Library/Network, back switches to Local; on Local, back is left to
  the system (backgrounds the app). This requires host routing of
  Android system back into `GuiAction::Back` — not present today (F7).
- *Swipe/scroll.* Vertical scroll is `ListView`/`Flickable` inertial
  scrolling (existing, `app.slint:1435-1444`; ADR-0016). Horizontal
  swipe currently changes *browser* tabs (`SwipeGestureHandler`,
  `app.slint:1416-1429`). Do **not** also bind horizontal swipe to
  bottom-tab switching: two meanings for one gesture is a learnability
  failure. Bottom tabs switch by tap only. Swipe remains browser-tab
  switching, and only when browser tabs exist (`tabs.length > 1`,
  `app.slint:1388`).
- *Search.* The existing mobile search field (`app.slint:1541-1585`)
  filters the current listing. On entry lists it filters rows by name.
  It must never open typed text as a path (existing contract,
  `mobile.rs:520-525`).
- *Safe areas.* The root `VerticalLayout` already pads for
  `safe-area-insets` and keyboard height (`app.slint:1295-1300`). The
  bottom tab bar sits inside that padding — last element above the
  bottom inset, so it clears the gesture bar and lifts above the IME
  exactly like the search field does today.

### 2.4 Breakpoint summary

| Width | Face | Navigation | Preview | Pro dual-pane |
|---|---|---|---|---|
| <600px | `MobileWindow` phone face | Bottom tabs + per-tab stacks | Slim bar, tap to expand | No (theme only) |
| 600–1023px | Tablet face (rail) | Rail + single stack | Slim bar over list | No (theme only) |
| ≥1024px | Desktop (`AppWindow`) | Sidebar + Home + tabs | 280px inspector | Yes, `F8` |

## 3. Responsive rules in Slint terms

### 3.1 Verified mechanisms (Slint 1.19.1)

| Mechanism | Exists in 1.19.1? | Evidence |
|---|---|---|
| Width-conditional elements: `if root.width >= 1024px : …` | Yes — conditionals are core language; `Window.width` is a readable `in-out <length>` property | `builtin_elements.rs:2250`; conditional syntax already pervasive in `app.slint` (e.g. lines 375, 481, 526, 668, 1388) |
| `HorizontalLayout` / `VerticalLayout` with `spacing`, `padding-*`, stretch | Yes | `builtin_elements.rs:2742` ff. (GridLayout), `:2787` ff. (VerticalLayout); used throughout `app.slint` |
| `GridLayout` with `row`/`col`/`rowspan`/`colspan` | Yes, **but cell bindings must be compile-time constants** | `builtin_elements.rs:2684` ("Any bindings to these properties must be compile-time constants") — dynamic column counts cannot bind `col:` |
| Repeater `for item[i] in model : …` | Yes | Used at `app.slint:483, 513, 765, 1393, 1438` |
| Ternary and `max()`/`min()` bindings | Yes | `app.slint:40-46, 1497, 1297` |
| `ListView` (std-widgets) | Yes — a `ScrollView` subclass with `@children` and `accessible-role: list` | vendored `widgets/common/listview.slint:8-12`; imported at `app.slint:10`, used at `:513, 765, 1435` |
| `ScrollView` / `Flickable` inertial scrolling, keyboard auto-scroll | Yes | `builtin_elements.rs:1589` ff.; mobile comment at `app.slint:1168-1169` |
| `TouchArea` (tap, long-press via `Timer`), `SwipeGestureHandler` | Yes — built-in, not a std-widget | `app.slint:9` comment; `builtin_elements.rs:1696` ff.; long-press timer `app.slint:1212-1224` |
| `Window.safe-area-insets` (`<Edges>`), `virtual-keyboard-position/size` | Yes — `out` properties on `Window` | `builtin_elements.rs:2300-2304`; core items `i-slint-core/items.rs:1276-1278`; already bound at `app.slint:1281-1289` |
| `Timer` (intervals, start/stop) | Yes | `app.slint:1212` |
| `FocusScope` + `key-pressed` | Yes | `app.slint:784-794, 1033-1051` |
| `animate <prop> { duration: … }`, `states […]` | Yes | `builtin_elements.rs:1760-1766` |
| `accessible-role` / `accessible-label` on any element | Yes | Used throughout `app.slint`; contract-tested in `gui/app/tests/a11y.rs` |

### 3.2 Rules for this work

1. **Breakpoints are width bindings, evaluated in markup.**
   `property <bool> is-phone: root.width < 600px;` etc., then
   `if root.is-phone : MobileTabBar { … }`. No host round-trip, no
   restart: resize/rotate re-lays-out in the same frame. This is how
   the existing `if root.pro && !root.rtl` branches already work
   (`app.slint:668, 694, 722`).
2. **Sidebar visibility thresholds.**
   `≥1024px`: full 212px `Sidebar`. `600–1023px`: 72px rail variant of
   the same component (same `section(string)` callback, captions
   elided). `<600px`: sidebar not instantiated; bottom tab bar instead.
   Use `if` branches (instantiate one variant) rather than collapsing
   widths — a zero-width sidebar still leaves focusable `NavButton`s
   in the tree, which breaks the a11y uniqueness contract
   (`a11y.rs:133-140` asserts unique labels).
3. **Lists vs grids.** Directory listings stay `ListView` + repeater
   (folders-first, virtualised by the host cap of 10,000 rows,
   `preview.rs:27`, `mobile.rs:91`). Home sections and tablet/phone
   root lists are short (≤ ~20 entries), so a `VerticalLayout` +
   repeater inside a `ScrollView` is sufficient and preserves focus
   order literally. A Home card grid, if wanted later, must use
   `GridLayout` with **fixed** columns per breakpoint (3 columns
   desktop via three conditional layouts), because `col:` cannot bind
   to a computed column count (§3.1). Do not promise a fluid grid.
4. **ListView honesty check.** The vendored std-widgets `ListView` is
   a thin `ScrollView` subclass (`listview.slint:8-12`); the
   model-driven `StandardListView` is a different component. The
   existing comments claim visible-window realisation
   (`app.slint:1431-1434`). Before any grid or 10k-row listing relies
   on recycling, run the existing budgets spike (`gui/app/tests/
   budgets.rs`, `list_spike.rs`) against the new faces — do not assume.
5. **Insets.** Phone/tablet faces pad the root layout with
   `safe-area-insets` on all four sides and
   `max(inset-bottom, virtual-keyboard-size.height)` at the bottom —
   the exact pattern at `app.slint:1295-1300`. Desktop ignores insets
   (they are 0 on desktop backends; `builtin_elements.rs:2299-2300`).
6. **Font scaling.** There is no font-scale markup property in 1.19.1.
   Text size is driven by `SoveraTheme.body-size` / `mono-size`
   (`app.slint:70-75`), which vary by theme today (14/13/16px). OS text
   scaling, where wanted, must arrive as a host-set multiplier on those
   tokens or via `Window.default-font-size`
   (`builtin_elements.rs:2280-2282`). New components must bind
   `font-size` to the tokens, never to literals (existing violation to
   avoid repeating: palette/help overlays use literal sizes,
   `app.slint:755, 782, 1138-1141`).
7. **Window minimum size.** `AppWindow` is 1280×800 with a comment that
   minimum-size policy is deferred to the native host
   (`app.slint:995-996`); Slint forbids `width` + `min-width` together
   on `Window`. Breakpoint behaviour below 1024px therefore depends on
   the host not clamping the window to 1280px — a host change, called
   out in §8.

### 3.3 Focus and layout stability on resize

Face swaps must preserve: current root (in `GuiApp`), `selected` index,
marks, search text, active browser tab, active phone tab and per-tab
stacks. Only scroll offset is at risk (Flickable-internal). Mitigation:
hosts restore scroll from `selected` after a breakpoint crossing; the
existing clamp (`state.rs:218-222`, `lib.rs:903-905`) already guards
phantom rows.

### 3.4 What 1.19.1 does *not* provide (do not design against these)

- **No markup-exposed reduced-motion property.** The backend reports a
  `MotionPreference` internally (`i-slint-core/context.rs:55`) and
  `Flickable` honours it for its own scroll animations
  (`items/flickable.rs:295`), but no `reduced-motion` property exists
  in `builtin_elements.rs`. Custom `animate` blocks cannot read the
  preference from markup; §5.4 handles this.
- **No automatic RTL mirroring.** Explicit mirrored variants are
  required (`docs/design.md`; `app.slint:375-390, 1068-1111`).
- **No dynamic `GridLayout` columns** (compile-time-constant `row`/`col`,
  §3.1).
- **No font-scale property** (§3.2 rule 6).

## 4. Visual design within ADR-0015 and brand

Tokens are law (ADR-0015; `docs/design.md` token table; `docs/brand.md`
"derive colours from `palette.json` tokens; don't introduce unrelated
hues"). Everything below reuses `SoveraTheme` (`app.slint:34-79`):
`bg-primary`, `bg-pane`, `bg-selected`, `border-subtle`, `border-input`,
`fg-primary`, `fg-muted`, `accent`, `focus-ring`/`focus-width`,
`row-height`, `body-size`, `mono-size`, `radius`. No new colours.

### 4.1 Entry iconography

Today icons are single-character `Text` glyphs in `NavButton`
(`app.slint:83-114`; instances at `:240-277`: `▣ ↓ ▤ ◷ ★ ◆ ● # ◎`).
Brand masters exist only for the logo (`docs/brand.md` file inventory);
there is no general icon set. **Recommendation: extend the glyph
approach** — zero asset cost, consistent rendering at all densities,
and glyphs are decorative (the caption carries meaning, §5). An SVG
icon set is a brand project, not an Explorer prerequisite (deviation
D5, §9).

| Destination | Glyph (proposed) | Notes |
|---|---|---|
| Home | `⌂` | Sidebar wordmark target |
| Partition / drive | `▦` | Capacity bar (§4.2) carries the detail |
| Desktop | `▣` (existing) | — |
| Downloads | `↓` (existing) | — |
| Documents | `▤` (existing) | Library Documents reuses it |
| Recent / New | `◷` (existing) | Library "New" row |
| Network | `◎` (existing, today "Camera · connected") | Reuse for Network section |
| Pinned | `★` (existing "Projects") | — |
| Primary storage | `▣` | Phone Local row 1 |
| App storage | `▦` variant `▤`? — use `⚏`? No: keep `▦` for partitions, `▤` taken. Use `▥` | Must be distinguishable from Primary storage at a glance; caption carries meaning regardless |
| System | `⚙` | Read-only caveat in subline |
| Apps | `▦`? taken — use `⊞` | Installed-apps list |
| Recycle Bin | `♺` | Empty-bin copy §4.4 |
| Images | `▣`? taken (Desktop) — use `◧` | Glyph collisions are acceptable only where captions differ clearly; prefer distinct where possible |
| Audio | `♪` | — |
| Videos | `▶` | — |

Glyph font coverage is a risk (R6, §8): some platforms lack `⚙ ⊞ ♺`.
Fallback rule: a missing glyph renders as tofu, never blank — pairing
every glyph with a text caption (already the `NavButton` pattern,
`app.slint:92-107`) means comprehension survives a tofu glyph. Validate
the set on Windows/macOS/Linux/Android font stacks before shipping.

### 4.2 Capacity bars (Partitions)

One bar per partition row: track `border-subtle` on `bg-pane`, fill
`accent`, height 6px, `radius` token. The filled fraction is a host
float (used/total); the text twin — `Free space: …` — already exists in
the status bar (`app.slint:627, 647`). **Honesty rule** (precedent:
PDF `pages: 0` in `docs/design.md`): when free/total is unknown, show
*no bar* and the existing `Free space: —` text. Never invent a
percentage. The bar is decorative; the adjacent text carries the fact
(icon-plus-text rule, `docs/design.md` high-contrast paragraph).

### 4.3 Badges (counts)

Small mono-size pill (pattern: preview kind pill, `app.slint:586-599`)
beside a row label: hidden-item count on partitions, item counts on
Recycle Bin, media counts on Library rows. Rules: text is
`fg-primary` on `bg-selected` or `fg-muted` on `bg-pane` only — never
accent text on the light selected fill without a contrast check (the
light fill is #dbeafe, 1.22:1 against white pane, `app.slint:41-46`;
primary text on it stays ≥14:1 per the in-code note). Counts elide, never
wrap. A badge must never be the only carrier of state (e.g. "needs
permission" is text + glyph + badge, §4.4). While a count is pending,
show the skeleton (§4.5), not `0`.

### 4.4 Empty, error, permission and grant states

Existing patterns to extend, not replace:

- **Empty folder (desktop):** centred muted text, deliberately no
  `accessible-label` so `File list` stays unique (`app.slint:526-537`).
- **Empty folder (mobile):** same text plus a 44px `Choose a folder`
  button (`app.slint:1448-1491`).
- **Listing error:** status sentence `Cannot list <root>: <error>`,
  SAF URIs never printed (`lib.rs:1090-1097`, `mobile.rs:680-689`);
  successful empty listings stay distinct from errors
  (`mobile.rs:614-620`).

New states, per surface:

| State | Desktop Home / pane | Phone entry list | Rule |
|---|---|---|---|
| Empty section (no network locations, Recycle Bin empty, Library category empty) | Muted one-liner in section: e.g. "No network locations found" (§6 copy) | Centred text like `This folder is empty` but specific: "Recycle Bin is empty" | Section never renders as a heading over a void |
| Listing error | Error card in pane: glyph + `Cannot list …` + Retry button; status line keeps short sentence | Same card, 48px Retry | Error ≠ empty (fixes F3) |
| Permission denied (listing fails) | Error card variant: "Permission needed" + Grant button | Grant card (§6.2 flow) | Never show an empty list |
| Grant needed before first open (`Android/data`, per-app dirs) | n/a (desktop grants are OS-level) | Rationale card first: what will open and why, then `Grant access` button → system picker → on success the directory opens; on cancel, return to the Local entry list with status "Access not granted" | Explain-then-pick (fixes F6); picker never auto-launches without a tap — existing `USER_INTERACTED` gate (`mobile.rs:36-48`) is the host enforcement of this rule |
| Read-only root (System, revoked SAF grant) | Subline "Read-only" on the row; mutating actions absent, not disabled-looking | Same | "Read-only where the OS requires" copy (§6) |

Grant revocation mid-session: the SAF backend is rebuilt with a smaller
allow-list (`mobile.rs:75-85`); the face must react by returning to the
entry list with the permission-denied card, not by stranding the user in
a listing that renders as empty.

### 4.5 Loading: skeletons, not spinners

Listings already run on worker threads into single-flight caches
(`lib.rs:802-1088`; `mobile.rs:93-222`); the UI thread never lists.
There is no spinner component and no custom-animation budget to spend.
Pattern:

- **Directory listing pending:** keep the previous listing visible
  (stale-while-revalidate already happens via the caches); status shows
  the existing polite live-region sentence. No skeleton — a flash of
  blocks would hide real content.
- **Library aggregation / counts pending (new):** skeleton rows —
  3–5 rectangles at `row-height`, `bg-primary` fill with `border-subtle`
  outline, no animation (reduced-motion-safe by construction, §5.4).
  Replace per-row as counts land; a row whose count never resolves
  shows no badge (§4.3 honesty rule).
- **Status text:** `Loading…` via the existing status channel so TalkBack
  announces it politely; never assertive for routine loading.

## 5. Accessibility

Constraints inherited from `docs/m6-a11y-matrix.md`: CI asserts tree,
labels, roles and scripted keys — never speech; **Android TalkBack
two-device sign-off is OPEN (M6-A11Y-01)** and no WCAG claim may be made
for the mobile GUI until device evidence or a dated owner waiver lands.
This IA increases the manual-evidence surface; §8 prices that in.
Desktop faces are asserted by `gui/app/tests/a11y.rs` (unique labels,
real roles) and `a11y_contract.rs`; Android by `crates/sovera-a11y`
tests plus emulator tree smokes. New elements must join those contracts,
not bypass them.

### 5.1 Names for every root and tab

Pattern: every interactive element carries `accessible-role` +
`accessible-label: @tr(…)` (`NavButton`, `app.slint:89-90`;
`MobileFileRow`, `:1186-1187` renders `File {name}`).
Rules for Explorer names:

- Root rows: label = destination name; state appended where it matters:
  `Recycle Bin, 12 items`, `Primary storage, 34 gigabytes free of 128`,
  `System, read-only`. Counts inside the label are host-formatted
  strings (like existing status strings), so TalkBack users get the
  same facts sighted users get from badges/bars.
- Phone tabs: role `button` (existing tab-strip precedent,
  `app.slint:1396-1397` labels them `Tab {}`), label `Local tab` /
  `Library tab` / `Network tab`; selected state is carried by the
  canonical tree's `selected` flag on Android (`sovera-a11y`
  `tree_for_snapshot` tabs, lib.rs of sovera-a11y:528-535) — the Slint
  face today sets no `accessible-selected`, a pre-existing gap the
  bottom bar inherits; fix belongs with the a11y workstream, flagged
  here as risk R7.
- **Tab-name collision (F9):** browser tabs keep `Tab {n}` labels;
  phone destination tabs must never be labelled bare `Tab …`. In copy,
  always "Local / Library / Network tab" in full at first mention per
  screen.
- Uniqueness: at any moment exactly one element per visible face may
  carry a given label (contract, `a11y.rs:133-140`). Home + sidebar
  showing `Desktop` twice is therefore a *contract change*: either
  Home entries get section-qualified labels (`Desktop, Quick Access`)
  or the contract test is updated deliberately. Recommend qualified
  labels — they also disambiguate TalkBack navigation through the
  duplicate destinations.

### 5.2 Focus order

- Desktop: TitleBar (back, forward, breadcrumb, search, palette, Pro,
  help) → Sidebar → work area → preview → status bar. Matches markup
  order (`app.slint:1053-1120`).
- Tablet: TitleBar → rail → list → slim preview → status.
- Phone: header (back, palette pill, breadcrumb) → browser-tab strip →
  list → preview bar → search → status → **bottom tab bar last**.
  Rationale: TalkBack linear navigation should reach content before
  chrome; the tab bar remains the last stop and is also reachable via
  headings/controls lists. This is a deliberate, stated choice — the
  alternative (tabs first) buries browsing under navigation on every
  screen.

Dialogs (grant rationale, error cards with buttons) trap focus and
return it on dismiss — the journeys 5 pattern in `m4-acceptance.md`,
manual-evidence rows in the M6 matrix.

### 5.3 Target sizes and contrast

| Element | Size | Basis |
|---|---|---|
| Desktop `NavButton` | 34px high today (`app.slint:86`) | Mouse-primary; accepted deviation, HC theme raises rows to 44px (`:67-69`). Recommend 40px floor when the rail variant is touched anyway (§2.2) |
| Tablet rail buttons / rows | ≥48px / 56px | Touch floor for this spec; row precedent `MobileFileRow` 56px (`app.slint:1181`) |
| Phone rows / tab bar / buttons | 56px rows; tab bar 56px + inset; `Choose a folder` 44px precedent (`app.slint:1470`) raised to 48px for new buttons | Existing mobile sizes; do not go below the 44px already shipped |
| Icon buttons (desktop) | 32px (`app.slint:121-122`) | Mouse-only chrome; every one has a text label (§5.1) |

Contrast: theme token pairs are CI-checked ≥4.5:1 text / ≥3.0:1 accent
(`contrast_lint.rs`, M6 matrix). New components must use only
token pairs already in that lint's scope (`fg-primary` on `bg-primary`/
`bg-pane`/`bg-selected`; `fg-muted` on panes); any new pairing needs a
lint extension, not an eyeball. Focus visibility uses `focus-ring` +
`focus-width` (2px light, 1px dark, 3px HC, `app.slint:61-66`) — reuse,
never restyle per component.

### 5.4 Motion and text scaling

- Reduced motion: `Flickable` scroll honours the backend preference
  internally (§3.4); custom `animate` blocks cannot read it from
  markup. Rule: **no custom animations in Explorer faces.** Skeleton
  rows are static (§4.5); face swaps are instant cuts, which also
  removes the resize-thrash animation risk (R1). If a future animation
  is unavoidable, it needs a host-set global bool mirroring the platform
  preference — host work, not markup invention.
- Text scaling: no markup property (§3.4); bind all new text to
  `body-size`/`mono-size` tokens so theme/OS scaling flows through one
  place (§3.2 rule 6). Layouts must survive body-size 16px (HC) without
  row-height growth breaking targets — rows already derive from tokens.
- RTL: every new component needs the mirrored variant treatment the
  existing panes have (`if root.mirrored` branches, explicit alignment
  flips), validated by pseudo-RTL CI (`docs/design.md`). Budgeted in §8;
  three faces × mirrored variants is the largest hidden cost in this
  spec (R5).

## 6. Copy (labels, empty states, grant flow)

Style: existing catalogue voice — short, sentence-case labels; section
headings ALL CAPS on desktop (`QUICK ACCESS`, `app.slint:235`); status
sentences host-generated. All strings are `@tr(…)` msgids (§7); the
error/grant sentences below are `.slint` strings where they render in
markup, host status strings where they ride the status channel (the
existing split, §7.3).

### 6.1 Proposed strings

| Key | Copy |
|---|---|
| Home heading | `HOME` |
| Sections | `PARTITIONS`, `DESKTOP` (§7 note), `NETWORK`, `PINNED` |
| Phone tabs | `Local`, `Library`, `Network` |
| Local rows | `Primary storage`, `App storage`, `Downloads` (exists), `System`, `Apps`, `Recycle Bin` |
| Local sublines | `Internal storage` · `Apps' own folders` · `Files you downloaded` · `System folders — read-only where the OS requires` · `Installed applications` · `Deleted files` |
| Library rows | `Images`, `Audio`, `Videos`, `Documents` (exists), `New` |
| Library sublines | `Photos and pictures` · `Music and audio` · `Films and video` · `Documents and files` · `Recently changed` |
| Empty states | `No network locations found` · `Recycle Bin is empty` · `No images found` · `No audio found` · `No videos found` · `No documents found` · `Nothing new yet` · `Nothing pinned yet` |
| Counts | `{} items` · `{}% used` · `{} free of {}` |
| Error card | `Cannot open this folder` / subline host sentence / `Try again` |
| Grant card | Title `Access needed` · body `SOVERA can only open folders you allow. Choose this folder to grant access — you can revoke it any time in Android settings.` · button `Grant access` · cancel status `Access not granted` |
| Read-only | `Read-only` |

### 6.2 First-entry grant flow (`Android/data`, per-app dirs)

1. User taps `App storage` (or an app row). No grant.
2. Grant card replaces the list area (not a modal dialog — it must be
   reachable in linear TalkBack order and dismissible by Back):
   title, body (§6.1), `Grant access` (48px), `Cancel` (48px).
3. `Grant access` → system picker (existing `saf-pick-tree` channel,
   `mobile.rs:571`). Success → target directory opens, status
   `Android data: <pkg>` style sentence without leaking URIs
   (`mobile.rs:683-688`).
4. Cancel in picker → back to grant card? No — back to the Local entry
   list with polite status `Access not granted`. Re-showing the card
   after an explicit cancel is nagging.
5. Revoked later → permission-denied card with `Grant access` again
   (§4.4). The row itself gains a `Needs permission` subline badge so
   the state is visible before tapping.

## 7. Wireframe-level specs

Text regions only; sizes are logical px. `T` = TitleBar,
`S` = sidebar, `R` = rail, `W` = work pane, `P` = preview,
`B` = status bar, `⇕` = vertically scrollable.

### 7.1 Desktop ≥1024px — Home

| Region | Content |
|---|---|
| T (54px, `app.slint:294`) | ← → · breadcrumb `Home` (stretch) · search (240px) · Palette · Pro · Help |
| S (212px) | SOVERA · HOME · PARTITIONS… · QUICK ACCESS · BOOKMARKS · TAGS · DEVICES (as today, `app.slint:227-278`) |
| W ⇕ | Sections §2.1: heading rows (mono-size, `fg-muted`) + entry rows (40px, `FileRowView` pattern `app.slint:393-461`) with glyph, caption, badge/bar |
| P (280px) | `PreviewPane` unchanged (`app.slint:540-622`); on Home, selection shows the destination folder's item count/size |
| B (30px) | Item count · selection · status · free space (`app.slint:624-656`) |

Pro mode: W splits into two panes (`app.slint:668-732`); Home sections
render in the left pane, mirror in the right.

### 7.2 Desktop ≥1024px — directory (changes from today only)

Breadcrumb shows the path; W is `FilePane` as today; error card (§4.4)
replaces the list area on listing failure while status keeps the short
sentence. Everything else byte-identical.

### 7.3 Tablet 600–1023px

| Region | Content |
|---|---|
| T (54px) | ← → · breadcrumb (stretch) · search (min 120px, `app.slint:330`) · Help (palette/Pro collapse to icons) |
| R (72px) | Glyph buttons 48px: Home, Partitions, Desktop, Downloads, Documents, Recent, Network, Recycle Bin; captions hidden, labels in tree (§5.1) |
| W ⇕ | Same content as desktop W, touch rows (56px) |
| Slim preview bar (40px, `app.slint:1497`) | Above status; tap expands to overlay inspector |
| B (30px) | As desktop |

### 7.4 Phone <600px

| Region | Content |
|---|---|
| Root padding | `safe-area-insets` + keyboard height (`app.slint:1295-1300`) |
| Header (52px, `app.slint:1302-1307`) | ← · Commands pill (`:1335-1359`) · breadcrumb (stretch, `:1366-1381`) |
| Browser-tab strip (40px, only if >1 tab, `:1388-1414`) | Unchanged |
| Body ⇕ | Entry list (tab roots) **or** directory listing (`ListView` + `SwipeGestureHandler`, `:1416-1444`) — one at a time |
| Preview bar (40/118px, `:1496-1539`) | Unchanged |
| Search (52px, `:1541-1585`) | Unchanged; filters current list |
| Status (24px, `:1587-1605`) | Unchanged |
| **Bottom tab bar (56px + bottom inset) — NEW** | `Local` · `Library` · `Network`, glyph+caption, ≥48px targets, selected = `bg-selected` |

Order note: bottom bar is last in markup (= last in focus order, §5.2)
but visually pinned by the root `VerticalLayout`.

### 7.5 Component inventory

| Component | New / extend | Notes |
|---|---|---|
| `HomeView` (desktop+tablet centre on Home) | New | Sections + repeater rows; owns no navigation state |
| `HomeSection` / `EntryRow` | New | Glyph+caption+badge/bar row; shared by Home, rail lists and phone entry lists (size via token) |
| `CapacityBar` | New | §4.2; fraction + text twin |
| `CountBadge` | New | §4.3 pill pattern from `app.slint:586-599` |
| `ErrorCard` / `GrantCard` | New | §4.4, §6.2; Retry/Grant/Cancel 48px buttons |
| `SkeletonRows` | New | §4.5 static blocks |
| `MobileTabBar` | New | §2.3; three destinations, selected state |
| `Sidebar` | Extend | Data-driven sections (host model), PARTITIONS/NETWORK headings, rail mode (72px, captions off), `mirrored` already exists (`app.slint:213`) |
| `NavButton` | Extend | Rail variant + selected indicator; keep 34px desktop / 48px rail heights via parameter |
| `MobileWindow` | Extend | Bottom bar, entry-list mode vs listing mode, per-tab stacks (host), insets already handled |
| `MobileFileRow` | Reuse as-is | Entry rows are this pattern with a glyph (§4.1) |
| `FilePane` / `FileRowView` / `PreviewPane` / `StatusBar` / `TitleBar` | Reuse; error-card slot added to `FilePane` empty branch | Desktop byte-stability matters: snapshot/a11y tests pin geometry and labels (`app.slint:1160-1162` comment) — additive only |
| `WorkArea` | Extend | Width-conditional Pro (suppress dual-pane <1024px) |
| `PaletteOverlay`, `ExtensionsPanel`, help overlay | Reuse unchanged | — |

**Shared-code rule (ADR-0016 D2, ADR-0015):** one `.slint` tree, two
Window faces. Desktop host (`gui/app/src/lib.rs`) and Android host
(`gui/android/src/mobile.rs`) both drive the same `GuiApp::handle_action`
(`mobile.rs:4-10`). Home/phone-tab state must therefore be new
`GuiApp`/`GuiSnapshot` fields and actions — not face-local markup state —
or the two faces will diverge. Known frozen-shape constraint:
`GuiSnapshot` deliberately omits `active_tab`
(`lib.rs:76-88`); extending the snapshot is a deliberate API change for
workstream 2 to own, with `a11y_snapshot()` (`lib.rs:120-139`) updated in
lockstep. The canonical a11y tree today has Window/List/Rows/Tabs/
Status/Dialog/Preview nodes only (`sovera-a11y` `tree_for_snapshot`) —
Home sections and phone tabs need new node kinds or reuse of
List/Button with qualified labels (§5.1); either way it is a
`sovera-a11y` change, host-tested there first (ADR-0016 D6 pattern).

## 8. i18n

Process (existing, unchanged): strings are `@tr("…")` in `app.slint`;
catalogues at `gui/app/locales/<lang>/LC_MESSAGES/sovera-gui.po` key on
the msgid alone (default translation context disabled, `build.rs:22-26`);
selection via `select_bundled_translation` after first component
(`gui/app/src/i18n.rs:61-70`). Shipped locales: `en, de, fr, es, zh-CN`
(`i18n.rs:26`) plus generated `pseudo`. Current English catalogue: **75
unique msgids** (verified by count). UI has 95 `@tr` occurrences;
duplicates collapse to one msgid each.

**Estimate: ~55 new msgids (±10)** for this spec — §6.1 lists ~35
visible strings; add ~10 empty/error variants, ~6 a11y-qualified
labels (§5.1), ~4 parameterised count/capacity templates. ×5 authored
catalogues ≈ 275 new entries to translate; pseudo regenerated by
`packaging/i18n/pseudo_localize.py` (do not hand-edit, per its header).

Style rules for new msgids:

1. **Msgid == English source, no context IDs.** Because context is
   disabled, one msgid serves everywhere it appears — write strings
   that are correct in every context (`Network` as a section heading
   and as a phone tab is one msgid, fine; `New` meaning "recent files"
   vs a hypothetical "New folder" action would collide — §6.1 avoids
   it by naming the Library row `New` only).
2. **Case follows surface convention:** desktop section headings use
   the existing ALL-CAPS msgids (`QUICK ACCESS`, `app.slint:235`), so
   `PARTITIONS`/`NETWORK`/`HOME` are new msgids distinct from phone
   `Local`/`Library`/`Network`. Budgeted in the estimate.
3. **Parameterised strings use `{}`** like existing `File {}`
   (`app.slint:1187`), `Tab {}` (`:1397`): `{} items`, `{}% used`,
   `{} free of {}`, `{}, {} items`.
4. **Host status sentences are not localised today** (Rust literals in
   `state.rs`, e.g. `Already at the top level`, `:267`). New status
   copy (§6.1 grant/error sentences that ride the status channel)
   inherits that debt unless workstream 2 decides otherwise — flagged,
   not silently extended: markup-rendered strings must be `@tr`;
   status-channel strings follow the existing host-literal pattern and
   are counted separately (~10).
5. **Pseudo/RTL:** pseudo-locale expands strings (`⟦…⟧` + padding) —
   every new row must elide gracefully at pseudo width (existing
   `overflow: elide` discipline; unbounded `Text` width is the known
   bug pattern, `app.slint:1361-1365`). RTL needs explicit mirrored
   branches per component (§5.4). Two existing hardcoded Arabic strings
   (`app.slint:504, 568`) are debt — new copy goes through `@tr`, never
   inline literals.

## 9. Deviations register (ADR-0015 / design.md / brand.md)

| # | Deviation | Justification |
|---|---|---|
| D1 | Home as first screen replaces the `/` root default (`state.rs:104`) and adds a view the ADR-0015 layout grammar does not describe | Owner spec items 2–3 (`00-explorer-plan.md`). ADR-0015 governs faces/tokens (light default, dark Pro, HC theme) — all preserved unchanged; Home reuses the same grammar (sidebar, list rows, preview, status) inside the centre pane. |
| D2 | Phone bottom tab bar (Local/Library/Network) is new IA absent from ADR-0015's desktop grammar | ADR-0016 D2 already sanctions the mobile variant of the one tree; tabs extend it. Desktop grammar untouched. |
| D3 | Tablet rail (72px) replaces fixed 212px sidebar (`app.slint:216`) at 600–1023px | Width-conditional variant of the same component, same callback. Tokens/layout grammar preserved; crowding at tablet widths is the F8 evidence. |
| D4 | Pro dual-pane (`app.slint:668-732`) suppressed below 1024px; `F8` still toggles theme | Two panes + preview cannot fit touch widths; Pro-as-theme survives, Pro-as-two-panes is width-gated. |
| D5 | Glyph icons extended instead of an SVG icon set | No icon system exists in brand (`docs/brand.md` inventory is logo-only); glyphs match current `NavButton` practice at zero asset cost. SVG set deferred as its own brand project. |
| D6 | Qualified a11y labels for duplicate destinations (`Desktop, Quick Access`) | Required by the existing uniqueness contract (`a11y.rs:133-140`) once Home mirrors the sidebar; improves TalkBack navigation (§5.1). |

No colour, typography or token deviation is proposed anywhere in this
document.

## 10. Phased UX implementation slices

Order is by user value ÷ risk. Each slice is independently shippable.

| Slice | Scope | Reuse vs rewrite |
|---|---|---|
| **1. Desktop Home** | `HomeView` + sections (§2.1), host destination model feeding sidebar + Home, breadcrumb `Home` state | Reuse: `Sidebar`/`NavButton` (data-driven extension), `FileRowView` row pattern, `section()` channel. Rewrite: nothing; additive centre-pane view. |
| **2. Phone tabs shell** | `MobileTabBar`, entry-list mode, per-tab stacks, system-back routing (host, with workstream 4) | Reuse: `MobileFileRow`, `ListView`, insets, search, preview bar. Rewrite: `MobileWindow` body gains a mode switch; header/tab-strip untouched. |
| **3. Tablet rail + breakpoints** | Width conditionals (§3.2), rail variant, touch sizes, Pro gating, host min-size fix (§3.2 rule 7) | Reuse: `Sidebar` (rail mode), mobile row heights. Rewrite: `WorkArea` width branches; desktop geometry above 1024px preserved for snapshot tests. |
| **4. States** | Error/grant cards (§4.4, §6.2), per-section empty copy, read-only sublines, skeleton rows for library counts (§4.5) | Reuse: empty-state patterns (`app.slint:526-537, 1448-1491`), listing-error channel. Rewrite: `FilePane` empty branch gains card slot. |
| **5. Polish** | Capacity bars, count badges, glyph audit across platform fonts, mirrored variants for all new components, catalogue completion (§8) | Reuse: status free-space string, kind-pill pattern. Rewrite: none expected. |

Explicit non-goals for these slices: backend root/library/recycle APIs
(workstream 2), SAF `Android/data` mechanics (workstream 4), CI
architectures (workstream 5), SVG icon set (D5), any token/colour change.

## 11. Top UX risks

| # | Risk | Mitigation in this spec |
|---|---|---|
| R1 | Breakpoint thrash + scroll loss on resize/rotate across faces | Instant cuts, no animation (§5.4); state in `GuiApp`; host restores scroll from selection (§3.3); spike before relying on `ListView` recycling (§3.2 rule 4) |
| R2 | Two "tab" concepts (browser tabs vs phone tabs) confuse users and TalkBack | Distinct labels everywhere; qualified names (§5.1, F9) |
| R3 | SAF grant dead-ends (`Android/data` cancel/revoke → void) | Explain-then-pick card, cancel returns to entry list, revoke → denied card (§4.4, §6.2) |
| R4 | Home/sidebar destination drift (F2) | Single host model drives both (§2.1) |
| R5 | RTL mirroring cost × 3 faces × new components | Budgeted as slice 5 work; mirrored branches follow existing component patterns (§5.4) |
| R6 | Glyph font gaps (tofu) on some platforms | Caption-always pairing; pre-ship glyph audit (§4.1) |
| R7 | A11y tree gaps: no `accessible-selected` in Slint face; canonical tree lacks Home/tab nodes; TalkBack sign-off OPEN (M6-A11Y-01) | Qualified labels now (§5.1); `sovera-a11y` extension owned with slice 2; no WCAG claim until device evidence (§5 preamble) |
| R8 | Library counts stale/empty confusion | Skeletons + no-badge honesty (§4.3, §4.5); never `0` for unknown |

## 12. Open decisions for the owner

1. **Home vs root default:** confirm Home replaces `/` as launch root
   (D1), with `/` reachable via Partitions.
2. **Tablet Pro:** confirm dual-pane suppression below 1024px (D4) —
   alternative is shipping it and accepting cramped panes.
3. **Phone swipe:** confirm horizontal swipe stays browser-tabs-only
   (§2.3). Binding it to Local/Library/Network instead is a one-line
   spec change with real learnability cost either way; pick deliberately.
4. **System back at Local root:** background the app (assumed, §2.3) vs
   show an exit confirmation. Android convention favours backgrounding.
5. **Glyph vs SVG icons:** confirm D5 for Explorer slices; an SVG set
   is a separate brand workstream.
