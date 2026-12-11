---
date: 2026-12-11
category: episodes
status: draft
tags: [explorer, synthesis]
---

# SOVERA Explorer — synthesis and decision list

Orchestrator synthesis of brainstorm workstreams 1–5 (`01` requirements,
`02` backend architecture, `03` responsive UX, `04` Android/SAF,
`05` CI architectures in the implementing commit `1586079`).

## Verified already (not just designed)

- **CI remaining architectures: implemented and proven.** Push CI
  `48844247932` and prepare-only release dispatch `48844345101`
  (`publish=false`, version `0.1.0-ciarch.1`) both completed
  successfully: 6 desktop legs (x86_64 + aarch64 × Linux/Windows/macOS
  on native ARM runners), `macos-universal` lipo job (fail-closed on
  missing slices), dual-arch NSIS installers, deb amd64/arm64 +
  rpm x86_64/aarch64, gui-spike/extwasm ARM legs (Javy correctly
  gated to ubuntu-latest). Artefacts verified by name, incl.
  `sovera-0.1.0-ciarch.1-prepared` and `desktop-universal-apple-darwin`.
  Nothing was published; signing remains secret-gated stubs as before.

## The design in one page

- **Backend (02):** `sovera-core::roots` typed StorageRoots registry
  (stable RootIds, honest availability states, capacity only when
  real), `sovera-core::library` via a `LibraryProvider` trait
  (MediaStore on Android, walk on desktop; windowed/paged/cancellable),
  trash trait extension in `sovera-vfs` (five default-Unsupported
  methods) + config-wired `resolve_remove_mode` so Trash never
  silently degrades to permanent delete, `RootRouter` deciding
  OwnAppDirect/VolumeDirect/SafTree/MediaStoreQuery/NeedsGrant per
  root in one place. Roots ≠ extension grant scopes; library is not
  exposed to extensions in v1.
- **UX (03):** width-driven breakpoints — phone <600px bottom tabs
  (Local/Library/Network exactly as spec'd, per-tab stacks, system
  back semantics designed but not yet implemented in gui/android),
  tablet 600–1023px 72px rail (not tabs), desktop ≥1024px Home first
  screen + data-driven sidebar from one host model. Slint traps
  recorded (compile-time grid constants; no markup-level
  reduced-motion/font-scale in 1.19.1). ~55 new i18n msgids estimated
  by UX (requirements costed 25 through MVP — reconcile in slice 0).
- **Android (04):** no volume-root tree grants exist on API 30+
  (grants are per-folder); `Android/data`/`obb` per-package tree-grant
  attempts via initial-URI picker with designed denied states (OEM
  grey-out is a physical-device gate); `MANAGE_EXTERNAL_STORAGE`
  recommended **against** (does not unlock other apps' data);
  MediaStore per-type permissions for Library; two recycle bins
  (MediaStore trash for media, SAF staging bin for files).
- **Requirements (01):** 74 FRs, 65 Given/When/Then acceptance
  criteria tagged `[CI]`/`[DEVICE]`, central root-resolver contract
  (every entry opens its resolved root — fixing today's bare-label
  sidebar joins), phased slices 0–6.

## Owner decisions needed (consolidated, with recommendations)

| # | Decision | Recommendation (adopted default until you override) |
|---|---|---|
| D1 | Manifest: declare `READ_MEDIA_IMAGES/VIDEO/AUDIO` + `READ_EXTERNAL_STORAGE(maxSdk 32)` + `QUERY_ALL_PACKAGES`? | **Yes** (04/01) — store-free distribution avoids Play gates; needed for Library + Apps enumeration. No `MANAGE_EXTERNAL_STORAGE`. |
| D2 | "Dual-app storage" meaning (D-02) | Per-app browsing inside granted `Android/data` trees + secondary-volume app dirs; no OEM-private dual-app APIs. |
| D3 | "System" entry scope (D-03) | Curated read-only catalogue with honest denied states; no root-required browsing pretence. |
| D4 | "Apps" tap behaviour (D-04) | Opens per-app storage via grant flow; App-info intent as fallback. |
| D5 | "Network" scope (D-05) | Saved/mounted locations + catalogue states now; LAN discovery/SMB only as a later approved slice. |
| D6 | Android Recycle Bin mechanism (D-06) | **Both**: MediaStore trash for media, SAF staging bin for files (02/04 agree). |
| D7 | "Recent/new files" source (D-08) | System-wide by mtime window (7d default, configurable) merged across collections/roots — not SOVERA open-history. |
| D8 | Desktop bin restore (D-14) | Native list/restore via trash-crate `os_limited` where available (Linux/Windows), degraded honestly on macOS. |
| D9 | UX §12 items (tablet rail-vs-tabs, swipe binding, deviation register D1–D6) | Rail for tablet; swipe stays browser-tabs-only; deviations as registered in 03 §9. |
| D10 | `Android/data` grant UX (per-package attempts vs one Android/data tree) | 04 designs per-package attempts with denied-state fallback; 02 suggests one tree per volume (finite grant budget). **These differ — needs your call or a device-spike in slice 4 to settle.** |

SG-M4 (registry key custody, from the audit engagement) remains
separate and still awaits your decision.

## Unified phased implementation order (proposed)

0. **Foundations** — root resolver + real bookmarks/pins, per-surface
   navigation stacks, state contracts, i18n batch 1, config wiring
   (`trash_by_default` actually read). [01 slice 0]
1. **Trash trait (02 S0)** — additive vfs trash types/methods +
   LocalBackend desktop impl; no behaviour change. Prerequisite for 5.
2. **Desktop Home MVP** — roots registry (desktop), Home + sidebar
   RootId wiring, Partitions/XDG folders/Quick Access/Recent.
   [01 slice 1 + 02 S1 + 03 desktop]
3. **Desktop Recycle Bin** — config-policy wiring, restore inverse.
   [02 S2]
4. **Desktop Library walk** — provider + paged UI. [02 S3]
5. **Android Local MVP** — volumes snapshot, RootRouter, per-root
   caps replacing global SafCaps union, SAF seed grants, Downloads,
   secondary volumes, grant UX/revocation. [01 slice 2 + 02 S4 + 04]
6. **Android Library** — MediaStore provider (needs D1), Recent
   window, limited-access state. [01 slice 3 + 02 S5]
7. **App storage & System** — per-package `Android/data` attempts
   (device-spike first), Apps listing, read-only System catalogue,
   tablet two-pane. [01 slice 4 — gated on D2/D3/D4/D10]
8. **Recycle Bin everywhere** — MediaStore trash consent flows +
   SAF staging bin. [01 slice 5 + 02 S6 — gated on D6]
9. **Network surface** — catalogue of mounted/saved locations with
   honest states; LAN discovery only if D5(a) approved. [01 slice 6]

Each slice: CI-verifiable criteria per 01's evidence tags; device-only
evidence (SAF picker acceptance, MediaStore permission matrix,
trash-consent round-trip, volume insert/remove, TalkBack) lands in
the existing android-ui emulator job where possible and is listed
explicitly where physical devices remain required.

## Risks carried forward

Persisted-grant budget exhaustion (many per-package grants); SAF
listing cost on huge `Android/data` trees (mitigated by existing
single-flight cache + 10k caps); SAF display-name addressing lossiness
for same-name siblings (document-id paths are the proper fix, out of
scope); global SafCaps over-claim until per-root caps land (slice 5);
READ_MEDIA_* policy scrutiny for sideload trust; breakpoint thrash on
resize across faces; RTL mirroring cost ×3 faces.
