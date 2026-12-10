# Roadmap

**Current milestone: M6 — Hardening, complete (with recorded waivers).** GitHub Actions is green across all 23 jobs, including the new `security` (cargo-deny), `budgets-published`, `i18n` and `packaging` jobs: the dependency/supply-chain gate, published budget measurements under waiver M6-PERF-01 (device numbers deferred to the M7 RC), GUI string externalisation for en/de/fr/es/zh-CN plus pseudo-locale with a frozen Rust-face inventory, post-M5 extensions (per-extension grants, WASM guest→host callbacks, JS tier, registry transport), and prepared signing-gated packaging channels (NSIS/winget, Homebrew, signed apt/rpm repos, Flatpak/AUR/IzzyOnDroid metadata). The first public pre-release, v0.1.0-alpha.4 (2026-12-10, superseding alpha.1–alpha.3), is published on GitHub Releases with signed artefacts (Android GA keystore, Ed25519 `SHA256SUMS` + sidecars, GPG-signed apt/rpm repositories); macOS notarisation and Windows Authenticode remain pending account credentials. Channel submissions, physical-device TalkBack/performance evidence and external security review remain owner handoffs. M7 (GA) is next.

SOVERA 1.0 ships on **four GA platforms — Windows, macOS, Linux and Android — together**. **iOS is optional and best-effort**: the code stays in the workspace and nightly CI, but iOS builds do not gate milestones, releases, budgets or accessibility sign-off ([ADR-0014](adr/ADR-0014-ios-optional.md)). There is no desktop-first / mobile-later split; Android is a first-class GA platform.

Versioning: `0.x` during alpha, `1.0.0` at GA, semantic versioning afterwards. Remote backends ship in `1.1` and cloud backends in `1.2` ([ADR-0006](adr/ADR-0006-universal-vfs-architecture.md)). Distribution is store-free throughout ([ADR-0010](adr/ADR-0010-store-free-distribution.md)); no store approval or TestFlight review is ever a gate.

## Milestones

| ID | Name | Focus | Exit criteria (all blocking) |
|---|---|---|---|
| **M0** | Foundations | Workspace, CI, VFS skeleton | CI green on five host runners (Linux x86_64/aarch64, Windows x86_64/aarch64, macOS x86_64) plus an Apple Silicon cross-check from the Intel macOS host; `VfsBackend` trait, local backend and conformance suite v1; testkit fakes; config and state DB layer; capability grant store v0; Slint renderer spike on all three desktop OSes (femtovg/Skia/software) with a green 100k-row `ListView` frame probe; packaging skeleton (cargo-dist plus winget/Homebrew manifest generation) |
| **M1** | Core and CLI | Operations engine, CLI contract | Operations engine with undo journal; local-to-local transfer engine; fuzzy/name/content search; hashing; complete CLI subcommand set with stable JSON contracts; CLI and hashing budgets green (P-C1, P-C2, P-F1, P-H1) |
| **M2** | TUI | Full terminal face | ratatui TUI feature-complete: tabs, dual pane, preview, batch rename, transfer manager, picker mode; snapshot and pty tests; keymap system with presets; TUI budgets green (P-T1, P-T2, P-M1) |
| **M3** | GUI desktop alpha | Slint desktop application | Slint shell with panes, tabs, list/grid/column views; preview pane (pdfium-render, syntect, pulldown-cmark, native player bridge); native dialogs via `rfd`; command palette, vi mode, theme tokens; AccessKit tree tests green; pseudo-RTL and mirrored components resolved; desktop GUI budgets green (P-G1, P-G3, P-G4); first accessibility user test session |
| **M4** | Mobile bring-up | Android | Android app on the Slint `android-activity` backend with safe-area/keyboard insets, custom `TouchArea` gestures and a SAF JNI bridge; `sovera-a11y` plus the Android `embedded-dex` bridge shipped; TalkBack acceptance journeys pass on emulator and at least two physical devices ([ADR-0013](adr/ADR-0013-mobile-screen-reader-bridge.md)); iOS kept compiling in nightly CI as an optional background track; mobile budgets green (P-G2, P-M3); **public alpha opens on GitHub Releases for the GA platforms** |
| **M5** | Archives and extensions | Backends and plugin host | Archive backend complete; extension host with in-process Lua and the WASM companion (`sovera-extwasm`, stdio protocol, kill and timeout tests); extension manager in all faces; PDKs for Rust and TypeScript only; first-party example plugins; event hooks; registry v0 |
| **M6** | Hardening | Quality and distribution readiness | Full accessibility matrix pass on all GA platforms; full performance suite sign-off against every budget; security checklist and external review; i18n string freeze with five languages complete; signed release pipeline, winget automation, Homebrew tap live, signed apt/rpm repositories, Flathub submission, AUR packages and IzzyOnDroid metadata |
| **M7** | GA | Release | Release candidates; cargo-dist artifacts plus Slint bundles; package channels live (winget, Homebrew tap, apt/rpm, AUR, Flathub, IzzyOnDroid); website and user docs; release notes with the published benchmark table; **1.0.0 on Windows, macOS, Linux and Android**; an optional iOS `.ipa` published alongside only if it passes smoke |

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
