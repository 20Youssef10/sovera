<p align="center"><img src="packaging/brand/logo-icon-192.png" alt="SOVERA logo" width="128"></p>

# SOVERA

**One file manager for every platform: a native GUI, a terminal UI, and a scriptable CLI on a single Rust core.**

SOVERA (app id `com.exapps.sovera`) is a cross-platform file manager written in Rust. The terminal faces share one multi-call `sovera` binary; the GUI is a native Slint application. All three run on the same platform-agnostic core, with no webview and no store account.

[![CI](https://github.com/20Youssef10/sovera/actions/workflows/ci.yml/badge.svg)](https://github.com/20Youssef10/sovera/actions/workflows/ci.yml)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)
[![Rust 1.100](https://img.shields.io/badge/rust-1.100-orange.svg)](rust-toolchain.toml)

> **Status: M6 — Hardening, with recorded waivers (pre-alpha).** The current workspace version is **0.1.0-alpha.5** (`Cargo.toml`, matching the release workflow default); **v0.1.0-alpha.4** (2026-12-10) is the last published pre-release on GitHub Releases. The cargo-deny supply-chain gate, published performance measurements (physical-device numbers deferred to the M7 release candidate under waiver **M6-PERF-01**), GUI internationalisation for en/de/fr/es/zh-CN plus a pseudo-locale with a frozen Rust-face string inventory, post-M5 extension libraries (per-extension grants, WASM guest→host callback protocol, JS tier, registry transport — see the honest execution status in [docs/architecture.md](docs/architecture.md)) and prepared, signing-gated packaging channels (NSIS/winget manifests, Homebrew formula render, apt/rpm repository preparation, Flatpak/AUR/IzzyOnDroid metadata) are in GitHub Actions alongside M0–M5. **Open, not waived as complete:** the Android TalkBack two-device journeys and the manual desktop screen-reader journeys still lack device evidence and an owner waiver (see [docs/m6-a11y-matrix.md](docs/m6-a11y-matrix.md), open waiver item M6-A11Y-01 in [docs/roadmap.md](docs/roadmap.md)), so M6 accessibility sign-off is **not granted**. Channel submissions, physical-device performance evidence and external security review also remain owner handoffs. Next: M7 (GA). See [docs/design.md](docs/design.md) for the reviewed mockup decision. Milestones and exit criteria are in [docs/roadmap.md](docs/roadmap.md).

## Contents

- [Stack](#stack)
- [Platforms](#platforms)
- [Distribution](#distribution)
- [Quick start](#quick-start)
- [Repository layout](#repository-layout)
- [Documentation](#documentation)
- [Community and support](#community-and-support)
- [License](#license)

## Stack

| Layer | Technology |
|---|---|
| Language | Rust, edition 2024, toolchain pinned to 1.100.0 |
| Core runtime | tokio for async I/O (no rayon or notify dependency is used today; filesystem watching is a backend capability flag, not a watcher implementation) |
| GUI | Slint 1.19 on the winit backend (desktop) / Android Activity backend (Android); no Skia dependency and no webview |
| TUI | ratatui (the separate `sovera-tui` library, linked by the `sovera` binary) |
| CLI | clap 4.5, dispatched from the same `sovera` binary as the TUI |
| VFS | `sovera-vfs`: one `VfsBackend` trait (`metadata` returns `Entry`; `open_read`/`open_write`; `copy_file`), scheme-keyed `BackendRegistry`, local backend and opt-in Android SAF backend |
| Extensions | Extension libraries exist for all tiers (WASM via the `sovera-extwasm` companion, in-process Lua/JS hosts, native refuse-load stub), but no shipped face constructs the Lua/JS/WASM hosts yet — see [docs/architecture.md](docs/architecture.md) |
| Build and release | Cargo workspace; GitHub Actions for build, test and release with plain `cargo build --release` (release.yml), **not** cargo-dist (`dist-workspace.toml` is intent-only until M7) |
| License | GPL-3.0-or-later |

## Platforms

**1.0 targets** (goal, not current artefacts): Windows, macOS, Linux and Android are the four GA platforms that ship together at 1.0; iOS is optional and best-effort and does not gate milestones, budgets or release readiness ([ADR-0014](docs/adr/ADR-0014-ios-optional.md)).

**Current pre-release builds** (`.github/workflows/release.yml`; dual-architecture desktop builds landed in commit `1586079`, proven by push CI 48844247932 and a prepare-only release dispatch 48844345101, both all-success):

| Platform | Current build reality |
|---|---|
| Windows | x86_64 **and** aarch64 (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, built natively on matching runners) |
| macOS | x86_64 **and** aarch64 (`x86_64-apple-darwin`, `aarch64-apple-darwin`), plus a universal archive (`sovera-<version>-universal-apple-darwin.tar.gz`) produced by a `lipo` job that fails closed unless both slices are present in every binary |
| Linux | x86_64 **and** aarch64 (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`); `.deb` for `amd64` and `arm64`, `.rpm` for `x86_64` and `aarch64` |
| Android | Per-ABI APKs for `arm64-v8a`, `armeabi-v7a` and `x86_64` (`minSdk` 26, `targetSdk` 35, `android/app/build.gradle.kts`) |
| iOS / iPadOS | No artefact in the release workflow; optional/nightly only ([ADR-0014](docs/adr/ADR-0014-ios-optional.md)) |

**Published-availability precision:** the aarch64 and universal-macOS artefacts above are *built and proven in prepare-only dispatches*; **no aarch64 or universal asset has been published in a public release yet** — the next `publish=true` release will be the first to include them. Code-signing status is unchanged for every slice: macOS codesign/notarisation and Windows Authenticode remain secret-gated stubs, and nothing here implies arm64 signing is live.

No minimum OS/glibc versions are claimed for current artefacts: earlier minimums (Windows 10 1809, macOS 12, glibc 2.31) appeared in no build configuration, so they stay withdrawn until a build actually declares and targets them.

## Distribution

Store-free by decision ([ADR-0010](docs/adr/ADR-0010-store-free-distribution.md), channel list as planned for 1.0). GitHub Releases is the single source of truth for artefacts, `SHA256SUMS`, `MANIFEST.json` and Ed25519 `.sig` sidecars where the workflow is configured with the signing key; package-manager entries reference those release URLs. **No SBOM is currently generated** by `release.yml`. Third-party licence notices are collected in [packaging/third-party-notices.md](packaging/third-party-notices.md).

Current reality is **prepare-only** (see [packaging/README.md](packaging/README.md)): the release workflow prepares artefacts, renders manifests and uploads them as CI artefacts, and publishes a GitHub Release only when dispatched with `publish=true`; store/package submissions additionally need their PAT secrets. Nothing below labelled *prepared* is live until that gate passes.

| Platform | Channels (current state) |
|---|---|
| Windows | NSIS per-user installers prepared for both architectures — `Sovera-Setup.exe` (x64) and `Sovera-Setup-arm64.exe` (arm64 payload; the NSIS stub itself is x86 and runs under emulation on Windows ARM64) (`packaging/windows/sovera.nsi`, ADR-0018 chose NSIS over MSI); dual-arch winget manifests rendered, but automated submission still submits the x64 installer only and remains gated on `WINGET_PAT` *(prepared)*; portable zips from GitHub Releases. **No scoop bucket and no MSI exist under `packaging/`** |
| macOS | x86_64, aarch64 and universal (`lipo`) archives prepared; Homebrew formula/cask rendering prepared, tap push gated on tap secrets *(prepared)*; codesign/notarisation are secret-gated stubs for every slice including the universal binary — **no notarised DMG/PKG is published** while Apple account credentials are pending |
| Linux | `.deb` (`amd64` + `arm64`) and `.rpm` (`x86_64` + `aarch64`) packages, numeric version `0.1.0` with the pre-release suffix stripped by the workflow, and signed apt/RPM repository trees prepared *(prepared)*; Flatpak/AUR metadata prepared for manual submission. **No AppImage exists under `packaging/`** |
| Android | Per-ABI APKs on GitHub Releases (signed from the `ANDROID_KEYSTORE_*` CI secrets where configured — see [SECURITY.md](SECURITY.md)); IzzyOnDroid metadata prepared *(prepared, manual submission)* |
| CLI / TUI | From a checkout: `cargo install --locked --path crates/sovera-term` (installs the `sovera` binary; there is no `sovera` or `sovera-term` crate published on crates.io — see below); plain `cargo build --release` archives prepared by `release.yml`, **not** cargo-dist tarballs |
| iOS (optional) | No `.ipa` prepared by the release workflow; sideload/EU-web channels in [ADR-0010](docs/adr/ADR-0010-store-free-distribution.md) remain 1.0 intentions, not current artefacts |

**Not used:** Apple App Store, Google Play, Microsoft Store, and TestFlight. TestFlight is excluded even for the optional iOS build.

> `cargo install sovera` (as previously documented here and in ADR-0010) does not work: no workspace package is named `sovera` (the binary crate is `sovera-term`, `crates/sovera-term/Cargo.toml`, `[[bin]] name = "sovera"`), and neither `sovera` nor `sovera-term` is published on crates.io. Install from a checkout instead with `cargo install --locked --path crates/sovera-term`.

## Quick start

Prerequisites: `git` and Rust via [rustup](https://rustup.rs). `rust-toolchain.toml` pins the toolchain, so no manual version selection is needed.

```sh
git clone https://github.com/20Youssef10/sovera.git
cd sovera
cargo test
cargo run -p sovera-term -- ls . --json
cargo run -p sovera-term -- tui .
```

The `sovera-term` package builds the multi-call `sovera` binary (CLI and TUI; see `crates/sovera-term/Cargo.toml`). The desktop GUI is the `sovera-gui` package in `gui/app`; on Linux it also needs the Slint native development packages listed in [CONTRIBUTING.md](CONTRIBUTING.md), then:

```sh
cargo run -p sovera-gui --features gui
```

`cargo test` builds the 13 portable `default-members` from the workspace manifest — which **include** `sovera-extwasm` (wasmtime), `sovera-archive` (C codecs) and `sovera-ext` with its default Lua/JS/registry features. Only the GUI crates and the Android cdylib (`gui/app`, `gui/native`, `gui/android`) are excluded from `default-members`; they need platform SDKs and are built explicitly (locally with the toolchains in [CONTRIBUTING.md](CONTRIBUTING.md), and in CI).

For per-crate tests, formatting and lint commands, the GUI/Android prerequisites and the CI gate list, see [CONTRIBUTING.md](CONTRIBUTING.md) (build from source).

## Repository layout

`crates/` holds the portable libraries and terminal faces; `gui/` holds the Slint desktop application, its native bridges and the Android shell. Members and `default-members` are declared in the workspace manifest.

```
sovera/
├── Cargo.toml                 # workspace: 16 members, 13 default-members
├── rust-toolchain.toml        # pinned Rust 1.100.0, rustfmt + clippy
├── LICENSE                    # GPL-3.0-or-later
├── README.md
├── packaging/
│   └── third-party-notices.md # bundled third-party licence notices (incl. UnRAR)
├── docs/
│   ├── README.md              # documentation index
│   ├── architecture.md        # crate map, processes, capabilities, budgets (as-built)
│   ├── roadmap.md             # M0-M7 exit criteria
│   ├── CONTRIBUTING.md        # build, review and commit rules
│   └── adr/                   # ADR-0001 .. ADR-0019 (append-only; see adr/README.md)
├── crates/
│   ├── sovera-a11y/           # canonical AccessKit tree and mobile adapters
│   ├── sovera-archive/        # zip/tar/7z/rar/iso archive VFS backend (rar opt-in)
│   ├── sovera-core/           # Session, operations engine, transfers, hooks, mounts
│   ├── sovera-ext/            # extension gateway, grants, Lua/JS hosts, registry
│   ├── sovera-extwasm/        # companion host binary: wasmtime, JSONL over stdio
│   ├── sovera-hash/           # streaming file hashing and checksum verification
│   ├── sovera-preview/        # preview descriptors (text/code/image/markdown/…)
│   ├── sovera-search/         # fuzzy filter, name and content search
│   ├── sovera-term/           # multi-call `sovera` binary: CLI + TUI face
│   ├── sovera-testkit/        # fixtures, VFS fakes, conformance suite
│   ├── sovera-theme/          # theme tokens and the three bundled themes
│   ├── sovera-tui/            # ratatui TUI library (linked by sovera-term)
│   └── sovera-vfs/            # VfsBackend trait, Entry model, local + SAF backends
└── gui/
    ├── app/                   # sovera-gui: Slint 1.19 desktop application
    ├── native/                # sovera-gui-native: dialogs, hotkeys, Android bridge
    └── android/               # sovera-gui-android: Android cdylib (libsovera_android)
```

## Documentation

| Document | Contents |
|---|---|
| [docs/README.md](docs/README.md) | Documentation index and reading paths |
| [docs/architecture.md](docs/architecture.md) | Workspace crates, process topology, capability facade, VFS, renderers, budgets |
| [docs/roadmap.md](docs/roadmap.md) | Milestones M0-M7, GA criteria, post-GA releases |
| [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md) | CI verification, commits, SPDX headers, unsafe policy, PR checklist |
| [docs/adr/README.md](docs/adr/README.md) | Architecture decision records ADR-0001 .. ADR-0019 |
| [docs/design.md](docs/design.md) | GUI design direction and token decisions behind the mockups |
| [docs/brand.md](docs/brand.md) | Brand identity: the mark, logo assets in `packaging/brand/` and usage rules |
| [docs/i18n-strings.md](docs/i18n-strings.md) | Frozen GUI string inventory and break-glass log |
| [docs/m6-a11y-matrix.md](docs/m6-a11y-matrix.md) | M6 accessibility evidence matrix (TalkBack/manual journeys open) |
| [docs/m6-performance.md](docs/m6-performance.md) | M6 budget evidence and waiver M6-PERF-01 |
| [docs/m6-security.md](docs/m6-security.md) | M6 STRIDE delta review and sign-off checklist |
| [docs/registry-signing.md](docs/registry-signing.md) | Extension registry Ed25519 signing and custody |
| [docs/release-signing.md](docs/release-signing.md) | Android release signing (published alphas use the GA-labelled keystore) |
| [packaging/third-party-notices.md](packaging/third-party-notices.md) | Bundled third-party notices, including the required UnRAR paragraph |

## Community and support

| Document | Contents |
|---|---|
| [CONTRIBUTING.md](CONTRIBUTING.md) | Build from source: prerequisites, per-crate tests, local CLI/TUI/GUI runs, CI gates, commits and pull requests |
| [SUPPORT.md](SUPPORT.md) | Where to ask questions, the bug-report checklist, and supported versions |
| [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) | Contributor Covenant 2.1, adapted, with the private reporting route |
| [SECURITY.md](SECURITY.md) | Private vulnerability reporting via GitHub Security Advisories, supported versions and signing keys |

Suspected vulnerabilities are reported privately as described in [SECURITY.md](SECURITY.md) — never in a public issue.

## License

Copyright (c) 2026 SOVERA contributors.

SOVERA is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. It is distributed in the hope that it will be useful, but **without any warranty**; without even the implied warranty of merchantability or fitness for a particular purpose. See [LICENSE](LICENSE) and <https://www.gnu.org/licenses/gpl-3.0.html>.

SPDX identifier: `GPL-3.0-or-later`.
