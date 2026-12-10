# M6 accessibility — evidence matrix

Status: **evidence record for M6 sign-off** | 2026-12 (honesty refresh 2026-12-11) | Baseline:
the local research suite (accessibility spec — a gitignored,
non-repository collection; historical pointer only, not in-repo
evidence),
[`ADR-0013`](adr/ADR-0013-mobile-screen-reader-bridge.md) (screen-reader
bridge), [`ADR-0016`](adr/ADR-0016-android-m4-architecture.md) (Android
contract), and the M4 acceptance checklist in
[`m4-acceptance.md`](m4-acceptance.md). CI asserts the a11y **tree**,
labels, roles and scripted keys. It does not assert spoken output:
every "spoken" row below is manual, and no green CI job in this
repository claims speech verification.

How to read the matrix: **CI** = automated evidence exists and runs on
every relevant change; **Manual** = a human with the named screen
reader must execute it and attach evidence (recording/tree dump/log)
before the row can be signed. Platform × screen-reader combinations
with no row are not claimed.

## Matrix

| Platform | Screen reader | Check | Kind | Evidence |
|---|---|---|---|---|
| Windows | Narrator, JAWS | A11y tree exposes file rows with name/kind/size-or-date labels, selection state, roles; no unlabeled interactive nodes | CI | `gui/app/tests/a11y.rs`, `gui/app/tests/a11y_contract.rs` in the `gui-spike` job (Windows leg) |
| Windows | Narrator, JAWS | Keyboard-only journey: launch → navigate list → open preview → switch pane → rename via context actions → copy/transfer with completion announcement | Manual | Journey script in `m4-acceptance.md` §1 adapted per face; attach recording per device/OS version |
| Windows | Narrator, JAWS | Dialog focus trap and focus return on dismiss (Rename journey 5 pattern) | Manual | `m4-acceptance.md` §1 journey 5 |
| macOS | VoiceOver | Same tree/label/role contract as Windows row 1 (Slint AccessKit bridge is toolkit-provided) | CI | `gui/app/tests/a11y.rs`, `a11y_contract.rs` in `gui-spike` (macos-15-intel leg). The `core` job's Apple Silicon cross-check is compile-only (`cargo check`) and is not a11y evidence |
| macOS | VoiceOver | Keyboard journey + rotor/labels for panes and dialogs | Manual | Journey script as above; no CI claim |
| Linux | Orca | Tree/label/role contract (AccessKit/AT-SPI bridge) | CI | `gui-spike` (Linux leg, incl. the "Test GUI (a11y, snapshots, budgets…)" step) |
| Linux | Orca | Keyboard journey; live-region announcements for selection count and transfer completion | Manual | Journey script; announcements must follow live-region rules (ADR-0013 decision 2), never deprecated APIs |
| Android | TalkBack | A11y tree, labels and roles on the injected adapter; actions allow-listed through the facade; labels carry no paths/secrets | CI | `crates/sovera-a11y` tests + Android contract seams in `android-contract`; emulator tree/label/role smoke in `android-ui` (API 35 x86_64) |
| Android | TalkBack | Journeys 1–7: tree navigation, row open, tab switch, file select, dialog trap + focus return, transfer progress/completion, context action | **Manual — OPEN** | `m4-acceptance.md` §1/§2: two physical devices, per-journey recordings + logs. **Still OPEN at M6**: no device evidence exists; emulator CI does not substitute (see carried item below) |
| Android | TalkBack | A11y-tree patch cost inside the 16 ms frame budget with a 100k-row tree | CI (structure) + Manual (device) | Timed `TreeUpdate` patch evidence is device-farm work (`m4-acceptance.md` §3); TalkBack-side rendering cost is manual-only |
| All desktop + Android | (token contrast, SR-independent) | WCAG contrast: primary text ≥ 4.5:1, accent (large/UI) ≥ 3.0:1 for every bundled theme token pair the theme API exposes | CI | **New M6:** `crates/sovera-theme/tests/contrast_lint.rs` (`CONTRAST theme=… pair=… ratio=…` lines in the `core` job log). Checked pairs, per theme: `fg_primary` on `bg_primary` (≥ 4.5) and `accent_primary` on `bg_primary` (≥ 3.0) — these are the only colour tokens `sovera_theme::ThemeTokens` exposes, so this lint is exactly as broad as the token API; it does not cover ad-hoc colours in face code |
| GUI (all desktop) | SR + keyboard | Scripted actions: list navigation, activation, context actions, dialogs | CI | `gui/app/tests/keys.rs`, `snapshot.rs`, `list_spike.rs` in `gui-spike` |
| TUI (all desktop terminals) | Terminal SR (NVDA/JAWS/VoiceOver/Orca in the terminal emulator) | Snapshot rendering of list/tree states; scripted key handling incl. focus movement | CI | `crates/sovera-tui/tests/{snapshots,keys,budgets}.rs` in the `tui` job (snapshot/key contracts, not speech) |
| TUI | Terminal SR | Spoken journey: launch → first listing announced → navigate 100k list → open file → quit, via the terminal's own accessibility features | Manual | No CI claim; record terminal + SR versions with the evidence |
| iOS | VoiceOver | — | **Out of scope** | Optional/nightly only; never gates any milestone, budget or a11y sign-off ([`ADR-0014`](adr/ADR-0014-ios-optional.md)). No claim is made or needed here |

## Carried OPEN item (M4 → M6)

**TalkBack two-device sign-off remains OPEN — open waiver item M6-A11Y-01 (owner, 2026-12-11).** `m4-acceptance.md` §2
records that no TalkBack-capable device was available, no device
result has been observed, and no evidence exists; the item closes only
when the owner supplies device information plus per-journey
recordings/logs for **both** devices across journeys 1–7. M6 does not
alter that state: the new contrast lint and the published budget tests
add CI evidence elsewhere in the matrix, but they produce no TalkBack
evidence, and the emulator (`android-ui`) remains tree/UI evidence
only by design. Until the two-device evidence lands — **or the owner
records an explicit dated waiver in the sign-off block below** —
Android a11y sign-off — and therefore any WCAG 2.2 AA claim for the
mobile GUI — is **not granted**, regardless of CI colour.

> **Open waiver item M6-A11Y-01 (2026-12-11):** Android TalkBack
> two-device journeys 1–7 and the manual desktop screen-reader
> journeys are unevidenced. No waiver is recorded and no sign-off
> evidence is invented in this refresh; the item stays open here and
> in [`roadmap.md`](roadmap.md) until device evidence is attached or
> the owner signs a waiver below. This mirrors waiver M6-PERF-01's
> style (named, dated, scoped) without claiming its outcome.

## Sign-off block

M6 accessibility sign-off may be recorded only when all of the
following hold; this matrix is the evidence index for the decision.

**Severity definitions (sign-off terms).**

- **Critical:** a screen-reader user cannot complete a core journey
  (browse a listing, open/preview a file, select, invoke a file
  operation, learn that it completed or was refused), or the UI
  announces an action/state that did not happen. Data-loss-relevant
  misannouncement is critical.
- **Serious:** a core journey is completable only with a workaround, or
  state an SR user depends on is missing/wrong (selection state/count,
  focus position after a dialog, progress completion, pane identity),
  or a primary-text token pair fails its contrast minimum.
- **Medium/minor:** degraded experience with the journey intact
  (verbosity annoyances, cosmetic label wording, large-text contrast
  misses above the text minimum). Tracked as issues; they do not by
  themselves block sign-off, but they are listed, not hidden.

**Definition of done for M6 a11y sign-off:** zero open **critical** and
zero open **serious** defects in the matrix above; every Manual row
either evidenced (recording/tree dump/log naming platform, SR and
version) or explicitly waived by the owner in this block; the carried
TalkBack item closed with two-device evidence or recorded as an
explicit owner waiver with a date — silence is not a waiver.

| Item | Status at M6 writing |
|---|---|
| Critical defects open | None known from CI evidence; manual rows unevidenced (below) |
| Serious defects open | None known from CI evidence; manual rows unevidenced |
| CI rows (tree/labels/contrast/scripted keys) | Evidenced by the jobs/tests in the matrix |
| Manual desktop SR journeys (Narrator/JAWS, VoiceOver, Orca, TUI terminals) | **Not evidenced** — owner to execute and attach |
| TalkBack two-device journeys 1–7 | **OPEN (carried from M4; open waiver item M6-A11Y-01)** |
| Owner waiver (if any) for unevidenced manual rows | _none recorded_ — M6 completes **without** a11y sign-off; see M6-A11Y-01 above and in [`roadmap.md`](roadmap.md). Roadmap/README "M6 complete" wording must be read subject to this block |

Signed (owner): ______________________  Date: ____________

Until the signature row is completed with the evidence above attached,
the correct M6 a11y verdict is: **CI-evidenced rows pass; manual and
TalkBack rows open — sign-off not granted.**
