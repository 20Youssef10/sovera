<p align="center"><img src="packaging/brand/logo-icon-192.png" alt="SOVERA logo" width="128"></p>

# SOVERA

**One file manager for every platform: a native GUI, a terminal UI, and a scriptable CLI on a single Rust core.**

SOVERA (app id `com.exapps.sovera`) is a cross-platform file manager written in Rust. The terminal faces share one multi-call `sovera` binary; the GUI is a native Slint application. All three run on the same platform-agnostic core, with no webview and no store account.

[![CI](https://github.com/20Youssef10/sovera/actions/workflows/ci.yml/badge.svg)](https://github.com/20Youssef10/sovera/actions/workflows/ci.yml)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)
[![Rust 1.100](https://img.shields.io/badge/rust-1.100-orange.svg)](rust-toolchain.toml)

> **Status: M6 — Hardening complete, with recorded waivers (pre-alpha).** The cargo-deny supply-chain gate, published performance measurements (device numbers deferred to the M7 RC under waiver M6-PERF-01), GUI internationalisation for en/de/fr/es/zh-CN plus a pseudo-locale with a frozen Rust-face string inventory, post-M5 extensions (per-extension grants, WASM guest→host callbacks, JS tier, registry transport) and prepared signing-gated packaging channels (NSIS/winget, Homebrew, signed apt/rpm repositories, Flatpak/AUR/IzzyOnDroid) are green in GitHub Actions alongside M0–M5, and the first public pre-release, [v0.1.0-alpha.4](https://github.com/20Youssef10/sovera/releases/tag/v0.1.0-alpha.4) (2026-12-10, superseding alpha.1–alpha.3), is published on GitHub Releases with Ed25519-signed artefacts. Channel submissions, physical-device TalkBack/performance evidence and external security review remain owner handoffs. Next: M7 (GA). See [docs/design.md](docs/design.md) for the reviewed mockup decision. Milestones and exit criteria are in [docs/roadmap.md](docs/roadmap.md).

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
| Core runtime | tokio for async I/O; rayon for CPU-bound work; notify for filesystem watching |
| GUI | Slint 1.19 on the winit backend — femtovg default, Skia opt-in, software fallback; no webview |
| TUI | ratatui |
| CLI | clap 4.5, dispatched from the same `sovera` binary as the TUI |
| VFS | `sovera-vfs`: one `VfsBackend` trait, URI mount registry, caches and watchers |
| Extensions | Sandboxed WASM in the `sovera-extwasm` companion host; Lua/JS in-process; native add-ons behind an explicit trust gate |
| Build and release | Cargo workspace; GitHub Actions for build, test and release; cargo-dist for artifacts |
| License | GPL-3.0-or-later |

## Platforms

| Platform | Minimum version | Status | Architectures |
|---|---|---|---|
| Windows | 10 1809+ / 11 | **GA** | x86_64 (Tier 1), aarch64 (Tier 2) |
| macOS | 12 Monterey+ | **GA** | Universal: aarch64 + x86_64 |
| Linux | Kernel 5.x, glibc 2.31+ | **GA** | x86_64, aarch64 (X11 and Wayland) |
| Android | 8.0 (API 26)+ | **GA** | arm64-v8a, armeabi-v7a, x86_64 |
| iOS / iPadOS | 15+ | **Optional, best-effort** — not a GA gate | arm64 device; simulator builds in nightly CI |

The four GA platforms ship together at 1.0. iOS is built and published only when it passes smoke; it does not gate milestones, budgets or release readiness ([ADR-0014](docs/adr/ADR-0014-ios-optional.md)).

## Distribution

Store-free by decision ([ADR-0010](docs/adr/ADR-0010-store-free-distribution.md)). GitHub Releases is the single source of truth for signed artifacts, checksums and the SBOM; package-manager entries reference those release URLs.

| Platform | Channels |
|---|---|
| Windows | winget, scoop bucket, NSIS/MSI installer and portable zip from GitHub Releases |
| macOS | Homebrew cask from the `sovera/tap` tap; notarized DMG/PKG from GitHub Releases |
| Linux | apt and dnf repositories, AUR, AppImage, Flathub |
| Android | Per-ABI APKs on GitHub Releases, plus the IzzyOnDroid repository |
| CLI / TUI | `cargo install sovera`, cargo-dist tarballs, Homebrew formula, AUR `sovera-cli` |
| iOS (optional) | Signed `.ipa` on GitHub Releases only when a build passes smoke; sideload or EU web distribution |

**Not used:** Apple App Store, Google Play, Microsoft Store, and TestFlight. TestFlight is excluded even for the optional iOS build.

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

`cargo test` builds the portable `default-members` from the workspace manifest. The GUI crates (`gui/app`, `gui/native`), the Android cdylib (`gui/android`) and `sovera-extwasm` need platform SDKs, are excluded from `default-members`, and are built explicitly (locally with the toolchains in [CONTRIBUTING.md](CONTRIBUTING.md), and in CI).

For per-crate tests, formatting and lint commands, the GUI/Android prerequisites and the CI gate list, see [CONTRIBUTING.md](CONTRIBUTING.md) (build from source).

## Repository layout

`crates/` holds the portable libraries and terminal faces; `gui/` holds the Slint desktop application, its native bridges and the Android shell. Members and `default-members` are declared in the workspace manifest.

```
sovera/
├── Cargo.toml                 # workspace members and default-members
├── rust-toolchain.toml        # pinned Rust 1.100.0, rustfmt + clippy
├── LICENSE                    # GPL-3.0
├── README.md
├── docs/
│   ├── README.md              # documentation index
│   ├── architecture.md        # crate map, processes, capabilities, budgets
│   ├── roadmap.md             # M0-M7 exit criteria
│   ├── CONTRIBUTING.md        # build, review and commit rules
│   └── adr/                   # ADR-0001 .. ADR-0014, immutable
├── crates/
│   ├── sovera-core/           # session, panes, operations engine, undo, tasks
│   ├── sovera-vfs/            # Vfs trait, entry model, mounts, caches, watchers
│   ├── sovera-search/         # fuzzy filter, name and content search
│   ├── sovera-ext/            # extension gateway: grants, Lua/JS hosts, native loader
│   ├── sovera-extwasm/        # companion host binary: wasmtime, JSONL over stdio
│   ├── sovera-theme/          # theme tokens, loader, hot-swap
│   ├── sovera-term/           # multi-call `sovera` binary: CLI + TUI
│   ├── sovera-a11y/           # AccessKit tree and mobile screen-reader bridges
│   └── sovera-testkit/        # fixtures, VFS fakes, benchmark harness
└── gui/
    ├── app/                   # Slint 1.19 application
    └── native/                # sovera-gui-native: menus, tray, dialogs, share/SAF
```

## Documentation

| Document | Contents |
|---|---|
| [docs/README.md](docs/README.md) | Documentation index and reading paths |
| [docs/architecture.md](docs/architecture.md) | Workspace crates, process topology, capability facade, VFS, renderers, budgets |
| [docs/roadmap.md](docs/roadmap.md) | Milestones M0-M7, GA criteria, post-GA releases |
| [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md) | CI verification, commits, SPDX headers, unsafe policy, PR checklist |
| [docs/adr/README.md](docs/adr/README.md) | Architecture decision records ADR-0001 .. ADR-0014 |
| [docs/brand.md](docs/brand.md) | Brand identity: the mark, logo assets in `packaging/brand/` and usage rules |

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
