# Roadmap

**Current milestone: M6 — Hardening, with recorded waivers (pre-alpha).** The workspace version is **0.1.0-alpha.5** (`Cargo.toml`, matching the release workflow default in `.github/workflows/release.yml`); **v0.1.0-alpha.4** (2026-12-10) is the last published pre-release. CI comprises 15 jobs in `ci.yml` expanding to 23 matrix runs (core ×5 legs, gui-spike ×3, packaging ×2, extwasm ×2, plus the single-run jobs), including `security` (cargo-deny), `budgets-published`, `i18n` and `packaging`: the dependency/supply-chain gate, published budget measurements, GUI string externalisation for en/de/fr/es/zh-CN plus pseudo-locale with a frozen Rust-face inventory, post-M5 extension libraries (per-extension grants, WASM guest→host callback protocol, JS tier, registry transport — libraries, not yet wired into shipped faces, see [architecture.md](architecture.md)), and prepared, signing-gated packaging channels (NSIS installer, winget manifests, Homebrew formula render, apt/rpm repository preparation, Flatpak/AUR/IzzyOnDroid metadata — all prepare-only until their publish gates pass, see [../packaging/README.md](../packaging/README.md)).

**Waivers and open items (M6 is not claimed complete against its exit criteria).**

- **Waiver M6-PERF-01 (owner, 2026-12):** physical-device performance numbers are deferred to the M7 release candidate; shared-runner absolutes are not device evidence. Recorded in [m6-performance.md](m6-performance.md).
- **Open waiver item M6-A11Y-01 (owner, 2026-12-11):** the Android TalkBack two-device journeys (journeys 1–7) and the manual desktop screen-reader journeys have **no device evidence and no owner waiver recorded**. `docs/m6-a11y-matrix.md` states plainly that Android a11y sign-off — and therefore any WCAG 2.2 AA claim for the mobile GUI — is **not granted**. This item stays open until per-journey recordings/logs from two physical devices are attached, or the owner records an explicit dated waiver in `docs/m6-a11y-matrix.md`. Silence is not a waiver; no sign-off evidence is invented here. (This mirrors the style of waiver M6-PERF-01: named, dated, scoped, and honest about what it does not cover.)

The published alpha artefacts are signed as described in [release-signing.md](release-signing.md): APKs from the `ANDROID_KEYSTORE_*` CI secrets, labelled `CN=SOVERA GA` by the release workflow; macOS notarisation and Windows Authenticode remain pending account credentials, and `.deb`/`.rpm`/winget present the numeric version `0.1.0` (the workflow strips the pre-release suffix). Channel submissions, physical-device TalkBack/performance evidence and external security review remain owner handoffs. M7 (GA) is next.

SOVERA 1.0 ships on **four GA platforms — Windows, macOS, Linux and Android — together**. **iOS is optional and best-effort**: no iOS crate, cdylib or release artefact exists in the workspace today (the only code reference is the `"ios"` platform string returned by `gui/native`), and any future iOS build does not gate milestones, releases, budgets or accessibility sign-off ([ADR-0014](adr/ADR-0014-ios-optional.md)). There is no desktop-first / mobile-later split; Android is a first-class GA platform. Current pre-release desktop builds produce x86_64 **and** aarch64 artefacts for Linux/Windows/macOS plus a `lipo` universal macOS archive (commit `1586079`; proven in prepare-only dispatch 48844345101) — but no aarch64/universal asset has been **published** in a public release yet, and signing for every slice remains secret-gated stubs (see [../README.md](../README.md#platforms)).

Versioning: `0.x` during alpha, `1.0.0` at GA, semantic versioning afterwards. Remote backends ship in `1.1` and cloud backends in `1.2` ([ADR-0006](adr/ADR-0006-universal-vfs-architecture.md)). Distribution is store-free throughout ([ADR-0010](adr/ADR-0010-store-free-distribution.md)); no store approval or TestFlight review is ever a gate.

## Milestones

| ID | Name | Focus | Exit criteria (all blocking) |
|---|---|---|---|
| **M0** | Foundations | Workspace, CI, VFS skeleton | CI green on five host runners (Linux x86_64/aarch64, Windows x86_64/aarch64, macOS x86_64) plus an Apple Silicon cross-check from the Intel macOS host; `VfsBackend` trait, local backend and conformance suite v1; testkit fakes; config and state DB layer; capability grant store v0; Slint renderer spike on all three desktop OSes with a green 100k-row `ListView` frame probe (as built: Slint's default renderer only — there is no Skia dependency in the tree); packaging skeleton (plain `cargo build --release` plus winget/Homebrew manifest generation; cargo-dist remains intent-only until M7) |
| **M1** | Core and CLI | Operations engine, CLI contract | Operations engine with undo journal; local-to-local transfer engine; fuzzy/name/content search; hashing; complete CLI subcommand set with stable JSON contracts; CLI and hashing budgets green (P-C1, P-C2, P-F1, P-H1) |
| **M2** | TUI | Full terminal face | ratatui TUI feature-complete: tabs, dual pane, preview, batch rename, transfer manager, picker mode; snapshot and pty tests; keymap system with presets; TUI budgets green (P-T1, P-T2, P-M1) |
| **M3** | GUI desktop alpha | Slint desktop application | Slint shell with panes, tabs, list/grid/column views; preview pane (pdfium-render, syntect, pulldown-cmark, native player bridge); native dialogs via `rfd`; command palette, vi mode, theme tokens; AccessKit tree tests green; pseudo-RTL and mirrored components resolved; desktop GUI budgets green (P-G1, P-G3, P-G4); first accessibility user test session |
| **M4** | Mobile bring-up | Android | Android app on the Slint `android-activity` backend with safe-area/keyboard insets, custom `TouchArea` gestures and a SAF JNI bridge; `sovera-a11y` plus the Android `embedded-dex` bridge shipped; TalkBack acceptance journeys pass on emulator and at least two physical devices ([ADR-0013](adr/ADR-0013-mobile-screen-reader-bridge.md)); iOS kept compiling in nightly CI as an optional background track; mobile budgets green (P-G2, P-M3); **public alpha opens on GitHub Releases for the GA platforms** |
| **M5** | Archives and extensions | Backends and plugin host | Archive backend complete; extension host with in-process Lua and the WASM companion (`sovera-extwasm`, stdio protocol, kill and timeout tests); extension manager in all faces; PDKs for Rust and TypeScript only; first-party example plugins; event hooks; registry v0 |
| **M6** | Hardening | Quality and distribution readiness | Full accessibility matrix pass on all GA platforms — **not met**: TalkBack/manual SR journeys open under M6-A11Y-01 (above); full performance suite sign-off against every budget — **waived** for device numbers by M6-PERF-01, CI measurements published; security checklist in-tree (`docs/m6-security.md`), external review still a handoff; i18n string freeze with five languages complete; signed, prepare-only release pipeline (winget manifests, Homebrew render, signed apt/rpm preparation, Flathub/AUR/IzzyOnDroid metadata prepared — submissions not live) |
| **M7** | GA | Release | Release candidates; plain-`cargo build` release artefacts today, cargo-dist/Slint bundles only if `cargo dist init` actually lands at M7; package channels live (winget, Homebrew tap, apt/rpm, AUR, Flathub, IzzyOnDroid); website and user docs; release notes with the published benchmark table; **1.0.0 on Windows, macOS, Linux and Android**; an optional iOS `.ipa` published alongside only if it passes smoke |

## Post-GA

Remote and cloud backends are deliberately off the GA critical path. The universal VFS architecture and conformance suite are fixed at 1.0, so later backends are additive implementations of the same trait rather than architectural changes.

| Release | Scope |
|---|---|
| `1.1` | Remote backends GA: SFTP, FTP(S), WebDAV(S); experimental FUSE mount |
| `1.2` | Cloud backends GA: S3 and S3-compatible, OneDrive, Google Drive, Dropbox; search index beta |
| `1.3` | MTP, advanced duplicate-finder actions, iOS provider write if the optional build exists, upstream AccessKit adapter convergence |

## Release rules

- Weekly internal development builds. Public alphas begin after M4 on an opt-in GitHub Releases channel. A four-week release-candidate period precedes GA.
- Every release publishes a benchmark table, an accessibility status section, a security summary and a changelog traced to requirements.
- Critical regressions and security fixes are handled on a `1.0.x` branch within 72 hours.
- The last major and last minor receive fixes; no LTS is offered for 1.x.
- iOS artifacts never count toward a distribution or release gate.

## 1.0 success criteria

1. All must-have functional requirements are shipped and traced to tests; lower-priority items are explicitly listed as roadmap.
2. Every Tier-1 performance budget is green on the release matrix.
3. The accessibility matrix is signed off on all four GA platforms with zero critical or serious findings, including the Android TalkBack journeys. VoiceOver applies only if an optional iOS build ships.
4. The security checklist is complete and the dependency audit has no open high or critical advisories.
5. Five languages are live and pseudo-locale/RTL checks are green.
6. GitHub Releases plus at least six package channels are live (winget, Homebrew tap, apt/dnf, Flathub, AUR, IzzyOnDroid), with website and docs published.
7. At least six first-party example plugins and eight bundled themes are available, and the companion-host install recipe is published.
