# ADR-0010: Store-free distribution via GitHub Releases and package managers

Status: Accepted | Date: 2026-12 | Owner decision: no App Store, Play Store or Microsoft Store | Supersedes the store channels in doc 05 §3 and the M7 plan

## Context

The original plan targeted Google Play, the App Store, the Microsoft Store (optional), Flathub
and Snapcraft at GA. The owner now directs: **exclusively store-free distribution** — GitHub
Releases and OS package managers only. This removes review gates, fees, data-safety forms and
store-GPL friction (the 2011 VLC/App Store GPL conflict class — see ADR-0004 amendment), and
it removes the store-review dependency from the GA critical path.

## Decision

**1.0 GA and all later releases are distributed only through:**

| Platform | Channels |
|---|---|
| Windows | **winget** (winget-pkgs manifests via `wingetcreate update --submit`, auto-managed in CI from GitHub Releases URLs + SHA-256); NSIS/MSI installers on GitHub Releases; portable zip; **scoop** manifest in our own bucket |
| macOS | **Homebrew cask** (our own tap `sovera/tap` until we meet Homebrew's self-submission notability bar, then `homebrew/cask` PR); notarized `.dmg` + `.pkg` on GitHub Releases (Gatekeeper requires Developer ID + notarization for casks to install cleanly — hard requirement since 2026) |
| Linux | **deb** (apt via our repo + PPA route), **rpm** (dnf), **AUR** (community-maintained `sovera`, `sovera-bin`), **AppImage**, and **Flathub** (still acceptable — it is a distribution repo, not an OS vendor store; binary shared with GitHub Releases) |
| Android | **APK (per-ABI splits, well under IzzyOnDroid's 30 MB guidance)** on GitHub Releases (signature-identical); **IzzyOnDroid repo** (curates developer APKs straight from GitHub Releases; FOSS, tracker-free — SOVERA qualifies) |
| iOS (optional — ADR-0014) | Signed `.ipa` on **GitHub Releases** (single source of truth). Installation is platform-specific: free Apple ID sideloading via AltStore/SideStore (7-day re-sign, 3-app limit), a paid Developer ID ad-hoc build (1 year, 100 devices), or — in the EU — **notarised web distribution** from our Releases page on iOS 17.4+. **No App Store and no TestFlight** (the latter is Apple beta infrastructure, not a package manager). |
| CLI/TUI everywhere | `cargo install sovera`; cargo-dist tarballs + Homebrew formula (`sovera/tap`), AUR `sovera-cli` |

Every artifact is signed (doc 05 §5 rules unchanged) and published to GitHub Releases first;
package-manager entries reference Release URLs so there is exactly one source of truth.

## Rationale

- Owner direction; no review gates on the GA critical path.
- Removes the Apple GPL/ToS ambiguity entirely (ADR-0004).
- winget/Homebrew/apt/AUR/IzzyOnDroid distribution is the established path for open-source
  tools (codex, NewPipe, FairEmail etc. all ship this way).
- Apple-platform realities are documented honestly rather than hidden: macOS notarization is required; iOS has no general-purpose package manager, so the Release `.ipa` is installed via sideloading tooling or EU web distribution (ADR-0013 bridge; iOS optional per ADR-0014).

## Consequences

- **No store featuring/review; discoverability is ours** (website, README, package-manager
  search).
- **iOS updates and installs are manual** (re-sign or re-download from the GitHub Release; EU web distribution updates via the marketplace framework) — documented in docs 05/06/14. Enterprise/internal-only certificates are out of scope (their terms forbid general public distribution). iOS itself is optional (ADR-0014): the channel is documented but is not part of GA distribution readiness.
- **Google Play Protect will warn on sideloaded APKs** — mitigations: per-ABI APKs, reproducible
  builds, published checksums + minisign signatures, and IzzyOnDroid listing for curated
  updates; the data-safety/privacy story is published on the website instead of store forms.
- **Homebrew cask notability**: our own tap ships day one; `homebrew/cask` PR only after the
  notability bar is met — tracked in doc 14.
- **Windows Store-specific MSIX flows removed**; NSIS/MSI installers + winget manifests
  carry the Windows story.
- M7 "store submissions" milestones are replaced by "package-manager publishing" (doc 14).
- winget manifests must track Release asset URLs — automated in CI via `wingetcreate update
  --submit` with a GitHub PAT, hashed against the same SHA-256 artifacts.

## Amendment (2026-12-11, documentation honesty pass)

The decision above stands for 1.0, but two details as written do not match the tree and are corrected here rather than by rewriting the decision: (1) `cargo install sovera` names a package that does not exist in this workspace (the binary crate is `sovera-term`, `[[bin]] name = "sovera"`, and no `sovera`/`sovera-term` crate is published on crates.io) — install from a checkout with `cargo install --locked --path crates/sovera-term`; the cargo-dist tarballs in the table remain prepared-only/plain-`cargo build` artefacts until M7. (2) Scoop, MSI and AppImage do not exist under `packaging/` today, and NSIS (ADR-0018 D1D) replaced MSI for Windows; those channels are 1.0 intentions, not current artefacts. Current channel state is tracked truthfully in `packaging/README.md` and the root `README.md`.
