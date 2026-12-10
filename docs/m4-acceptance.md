# M4 acceptance — Android mobile bring-up

Status: draft for owner sign-off | Milestone: M4 ([roadmap](roadmap.md)) | 2026-12

> **Superseded in part (2026-12-11 honesty refresh):** the TalkBack journeys below remain **NT/open** — carried into M6 as open waiver item M6-A11Y-01 (see [`m6-a11y-matrix.md`](m6-a11y-matrix.md) and [`roadmap.md`](roadmap.md)); no device evidence exists and no sign-off is claimed. §4's "prepared but NOT published" alpha statement is stale: alpha.1–alpha.4 were published on GitHub Releases on 2026-12-10 through the gated release workflow (workspace version is now `0.1.0-alpha.5`). This checklist stands as the acceptance record; current status lives in the M6 documents.

M4 is Android-first. Android is a first-class GA platform, so the TalkBack journeys below are **blocking** acceptance tests ([ADR-0013](adr/ADR-0013-mobile-screen-reader-bridge.md) §4; accessibility spec §7). iOS is optional and nightly-only and **never gates** a milestone, budget, release or a11y sign-off ([ADR-0014](adr/ADR-0014-ios-optional.md)); VoiceOver journeys are out of scope here and apply only if an optional build is published.

Physical-device TalkBack testing cannot run in this environment. This document is the checklist the owner executes; result cells are placeholders. Signing notes live in a separate document at [`docs/release-signing.md`](release-signing.md), maintained by another workstream — not created by this one.

## 1. TalkBack journey acceptance table

Legend: `Pass` / `Fail` / `NT` (not tested). "Expected spoken feedback" states the semantic content that must be announced; exact TalkBack phrasing varies by version and is not asserted verbatim. Announcements come from `AccessibilityNodeInfo` live-region properties, **not** `announceForAccessibility` (ADR-0013 decision 2).

| # | Journey | Exact steps | Expected spoken feedback | Emulator CI | Device A | Device B | Evidence |
|---|---|---|---|---|---|---|---|
| 1 | Tree navigation | Launch app with TalkBack on; swipe right through the file list from row 1 to row 5 (explore-by-touch also permitted). | Composed row name (filename, kind, size/date), row index "row 5 of 100,412", and selection state, once per focus — no duplicate or skipped nodes. | NT | NT | NT | recording + tree dump link |
| 2 | Row open | Focus row 5; double-tap to activate. | Preview region announced "Preview: report.pdf, PDF, 1 page". For code/Markdown, labelled plain text with explicit "code preview" role (documented adapter limit). | NT | NT | NT | recording |
| 3 | Tab switch | Move focus to tab list; swipe to next tab; double-tap. | Tab name and selected state ("tab 2 of 3, selected"), then the new pane's location announced; focus stays in the tab list. | NT | NT | NT | recording |
| 4 | File select | On a focused row, invoke the Select action (action menu / double-tap-and-hold); repeat on a second row. | "selected" / "not selected" state change plus running count ("3 of 12 selected"). | NT | NT | NT | recording |
| 5 | Dialog focus trap + focus return | From a focused row open Context actions → Rename; swipe past the last control repeatedly; dismiss with system back. | Dialog title and focused control announced; focus never leaves the dialog; on close focus returns to the invoking row and that row is re-announced. | NT | NT | NT | recording + logcat |
| 6 | Transfer progress / completion | Start a 10 MB local-to-local copy; leave focus on the progress row until completion. | Progress-bar role with throttled value (≤ 10 Hz); polite live region for intermediate values, assertive "Transfer complete" on completion; narration suppressed while the region holds focus. | NT | NT | NT | recording + timing log |
| 7 | Context action | Focus a file; open context actions; choose "Copy path"; activate. | Action name announced on focus, then "Path copied" via polite live region; focus returns to the originating row. | NT | NT | NT | recording |

All seven rows must pass on the emulator **and** on at least two physical devices before M4 can be signed off. A failure on any device is a blocking a11y defect.

## 2. Device information and sign-off

| Field | Device A | Device B |
|---|---|---|
| Model | *to be supplied* | *to be supplied* |
| Android version | *to be supplied* | *to be supplied* |
| TalkBack version | *to be supplied* | *to be supplied* |
| Test date | *to be supplied* | *to be supplied* |
| Tester | *to be supplied* | *to be supplied* |
| Artefact links (APK build ID, recordings, logs) | *to be supplied* | *to be supplied* |
| Journey results (1–7) | NT | NT |

**OPEN handoff item.** Physical-device sign-off is **not complete**. No TalkBack-capable device was available in this environment, so no device result has been observed and no evidence exists. This item remains OPEN until the owner supplies the device information above plus per-journey recordings/logs for **both** devices. Emulator CI may be collected independently, but it does not substitute for the two-device requirement.

## 3. Budget evidence

| Budget | Target | What CI can prove | What CI cannot prove | Status |
|---|---|---|---|---|
| P-G2 — cold TTI on M1 | < 600 ms, macrobenchmark (perf spec §2) | Android Benchmark macrobenchmark on emulated aarch64; per-commit trend and > 10% regression detection | Real M1 UFS 2.2 I/O and thermal behaviour; performance-mode-frozen profiling is device-only | NT — device farm required |
| P-M3 — Android PSS baseline | < 300 MB, macrobenchmark | Emulator PSS sampling and trend tracking per release | Real-device memory pressure, thermal throttling and adapter `.dex` footprint under load | NT — device farm required |
| a11y-tree patch cost | Inside the 16 ms frame budget (a11y spec §8; perf spec §5) | Timed `TreeUpdate` patch application against a synthetic 100k-row tree; patch time counted inside the frame budget | TalkBack-side rendering/announce cost, throttling under live user interaction | NT — device confirmation required |

Mobile budgets are re-validated on the device farm per release in frozen thermal profiles, including long-press/swipe gestures (perf spec §8). A regression > 10% on a Tier-1 budget blocks the release (NFR-P11).

Device-farm JSON result template (one object per budget; `null` until measured):

```json
{
  "budget": "P-G2",
  "device": { "model": "", "android": "", "thermal_profile": "performance-frozen" },
  "runs": 5,
  "unit": "ms",
  "values": [],
  "p95": null,
  "target": 600,
  "pass": null,
  "artefacts": []
}
```

## 4. Public alpha preparation

The alpha is **prepared but NOT published** — owner decision. Roadmap §"Release rules" opens a public alpha on GitHub Releases after M4; that step is staged only and requires explicit owner approval before any publication.

- **Four release artefacts** (GA platforms only): Windows, macOS, Linux and Android. No iOS artefact is part of this set; the optional nightly build does not count toward any gate.
- **Checksums**: SHA-256 for every artefact, published alongside the files.
- **Benchmark table** (perf spec §3): reproducible corpus and scripts, with the P-G2 and P-M3 device numbers and the a11y-tree patch cost recorded from §3 above.
- **Accessibility status**: per-journey TalkBack results from §1, plus the documented rich-text/hypertext adapter limitation. WCAG 2.2 AA for mobile GUI is claimed **only after** all journeys pass.
- **Security summary**: dependency-audit status and checklist result. Signing notes are in [`docs/release-signing.md`](release-signing.md) (separate workstream).
- **Changelog**: traced to requirements, per roadmap release rules.

Publication requires owner approval; until granted, none of the above is a public artefact.
