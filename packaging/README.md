# Packaging

**Status: M6 prepare-only packaging implemented; publication stays manual.**
The release workflow (`.github/workflows/release.yml`, ADR-0018 D1D/D4)
prepares every artefact below and uploads them as CI artefacts. Nothing
publishes anywhere by itself: a GitHub Release is created only when the
manual `publish` workflow_dispatch input is explicitly `true` (default
`false`, owner decision), and store submissions (winget, Homebrew tap,
Flathub, AUR, IzzyOnDroid) are gated on their PAT secrets being present
in CI — absent secrets mean "skip + summary note", never a failure to
prepare. No secret value is ever printed by the workflow.

## Channel matrix

| Channel | Prepared by | Gate to actually publish/submit |
| --- | --- | --- |
| GitHub Release bundle | `prepare-release` job (promotes desktop/Android artefacts unchanged + Ed25519 `<file>.sig` per artefact and signed `SHA256SUMS` when `REGISTRY_ED25519_PEM` is set) | `publish` input = `true` (single gated step, `contents: write` on that job only) |
| Windows installer | `installer` job: NSIS per-user `Sovera-Setup.exe` (`windows/sovera.nsi`), optional Azure signing | Azure `AZURE_*` secrets (signing only) |
| winget | `installer` job renders manifests via `winget/generate.py`; `winget validate` best-effort | `WINGET_PAT` secret (wingetcreate submit) + published Release URL |
| Homebrew | `homebrew-tap` job renders the CLI formula (`homebrew/render.py`); cask render supported when `.dmg` digests are supplied | `HOMEBREW_TAP_PAT` + `HOMEBREW_TAP_REPO` secrets (tap push) |
| Debian `.deb` | `linux-packages` job (`debian/build_deb.sh`, amd64 only) | — (artefact only) |
| RPM `.rpm` | `linux-packages` job (`rpm/build_rpm.sh`, x86_64 only) | — (artefact only) |
| apt repository | `apt-repo` job: reprepro tree signed with the pinned GPG key (`apt/releaserc`, fingerprint `1C23EA45…F73` verified before use) | `GPG_SIGNING_KEY` secret; hosting/deploy is a manual M7 step |
| RPM repository | `rpm-repo` job: `rpmsign` + `createrepo_c` + detached signature over `repomd.xml` | `GPG_SIGNING_KEY` secret; hosting is a manual M7 step |
| Flatpak | `flatpak/` manifest + AppStream metadata + `vendor.sh` (offline vendored build); linted by the `packaging` CI job | Manual Flathub submission (M7); GUI not yet sandboxed |
| AUR | `aur/generate.py` renders `PKGBUILD` + `.SRCINFO` | Manual AUR submission (M7) |
| IzzyOnDroid | `android/fastlane/` metadata + `android/izzyonandroid.yml` | Manual submission (M7); needs published Release APK URLs |
| Android APKs | `android-apks` job; signed from the `ANDROID_KEYSTORE_*` secrets and labelled `CN=SOVERA GA` by the workflow, unsigned/debug-fallback when secrets are absent (see [../docs/release-signing.md](../docs/release-signing.md)) | Android signing secrets (all five) |
| Third-party notices | [third-party-notices.md](third-party-notices.md) — bundled-code attributions incl. the required UnRAR paragraph; `rar` stays opt-in/not in shipped builds | — (in-repo record) |
| macOS signing | `desktop-archives` stubs: codesign + notarytool when secrets present | `APPLE_ID`, `APPLE_APP_PASSWORD`, `APPLE_TEAM_ID`, `MACOS_CERT_P12`, `MACOS_CERT_PASSWORD` |

## Helpers

- `release/make_archive.sh` — archive (tar.gz/zip) + `.sha256` sidecar;
  extra binaries (e.g. `sovera-extwasm`) bundle beside the main binary.
- `mobile/budget_report.py` — P-G2/P-M3 budget recomputation over
  device-farm JSON; `mobile/sample-device-farm.json` is a **simulated**
  CI fixture, not hardware evidence.
- `android/collect_apks.sh` — collects, optionally signs/verifies the
  three per-ABI APKs, writes SHA256SUMS.
- `windows/sovera.nsi`, `winget/generate.py`, `homebrew/render.py`,
  `debian/build_deb.sh`, `rpm/build_rpm.sh`, `flatpak/vendor.sh`,
  `aur/generate.py` — per-channel renderers/builders above; all are
  stdlib/bash only and run on bare CI runners.

## Principles

- The artefact built by CI is the artefact promoted; nothing is rebuilt per channel.
- Every published artefact is traceable to a commit, a CI run and a signed checksum.
- Channel credentials live in CI secrets, never in this repository.
- Secret-gated steps print only presence booleans, never values.
