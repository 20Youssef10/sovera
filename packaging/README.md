# Packaging

**Status: M4 helpers implemented; publication is deliberately not implemented.**

SOVERA ships through store-free channels only (see ADR-0010, *Store-free
distribution*). The helpers below prepare and verify artefacts in GitHub
Actions; no channel publishes anything yet. Every store/mirror channel is
planned work tracked in [docs/roadmap.md](../docs/roadmap.md).

## M4 helpers

- `mobile/budget_report.py` — recomputes P-G2 (< 600 ms) and P-M3 (< 300 MB)
  from device-farm JSON (`p95` or nearest-rank from `values`); a stale `pass`
  flag is ignored. Unit tests: `python3 -m unittest discover -s packaging/mobile -p 'test_*.py' -v`.
  `mobile/sample-device-farm.json` is a **simulated** CI smoke fixture, not
  hardware evidence (docs/m4-acceptance.md §3).
- `android/collect_apks.sh` — collects the three per-ABI Gradle APKs, signs and
  verifies them with `apksigner` only when all four signing variables are set,
  and writes SHA-256SUMS. Passwords reach apksigner via `env:` so they never
  appear in arguments or logs.
- `release/make_archive.sh` — tar.gz (zip on Windows) archive plus `.sha256`
  sidecar for a plain `cargo build --release` binary. ADR-0016 D7 keeps
  `dist-workspace.toml` intent-only at M4; `cargo dist init` absorbs this at M7.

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
