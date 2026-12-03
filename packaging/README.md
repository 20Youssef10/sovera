# Packaging

**Status: placeholder — no packaging is implemented at M0.**

SOVERA ships through store-free channels only (see ADR-0010, *Store-free
distribution*). Nothing in this directory builds, signs or publishes an
artefact yet; every channel below is planned work, tracked against the
milestones in [docs/roadmap.md](../docs/roadmap.md).

## Planned channels

| Channel | Platforms | Notes |
| --- | --- | --- |
| GitHub Releases | Windows, macOS, Linux, Android | Canonical source of every artefact; all other channels mirror it. |
| winget | Windows | Manifest per release, submitted upstream. |
| Homebrew tap | macOS, Linux | Project-owned tap until a formula is accepted upstream. |
| apt / dnf repositories | Linux | Signed repository metadata and packages; keys published and rotated on a schedule. |
| AUR | Arch Linux | Source and binary PKGBUILDs maintained in-repo. |
| Flathub | Linux | Flatpak manifest with sandbox permissions limited to the capability model. |
| IzzyOnDroid | Android | APK from GitHub Releases; no Play Store dependency. |
| iOS (optional) | iOS | Sideload and EU web distribution only; never a release gate. |

## Principles

- The artefact built by CI is the artefact promoted; nothing is rebuilt per channel.
- Every published artefact is traceable to a commit, a CI run and a signed checksum.
- Channel credentials live in CI secrets, never in this repository.

Packaging is scheduled after the M0 workspace skeleton. Until then, treat this
file as intent, not contract.
