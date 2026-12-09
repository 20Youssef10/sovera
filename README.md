# SOVERA

**One file manager for every platform: a native GUI, a terminal UI, and a scriptable CLI on a single Rust core.**

SOVERA (app id `com.exapps.sovera`) is a cross-platform file manager written in Rust. The terminal faces share one multi-call `sovera` binary; the GUI is a native Slint application. All three run on the same platform-agnostic core, with no webview and no store account.

> **Status: M5 — Archives and extensions complete (pre-alpha).** The archive VFS backend (zip, tar with gzip/xz/zstd/bzip2, 7z, rar/iso read-only, nested mounts, journaled repack writes), the hybrid extension host (in-process sandboxed Lua behind the capability gateway, the `sovera-extwasm` WASM companion over JSONL stdio with hard timeouts), the extension manager in CLI/TUI/GUI, budgeted operation hooks, a signed registry v0 and six first-party examples are green in GitHub Actions alongside M0–M4. The public alpha is prepared but **not published**, the registry signing key is pinned with its private half in local gitignored custody (see [docs/registry-signing.md](docs/registry-signing.md)), and TalkBack sign-off on two physical devices remains open. Next: M6 (hardening). See [docs/design.md](docs/design.md) for the reviewed mockup decision. Milestones and exit criteria are in [docs/roadmap.md](docs/roadmap.md).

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
```

`cargo test` builds the nine portable workspace members. The GUI crates (`gui/app`, `gui/native`) and the Android targets need platform SDKs, are excluded from `default-members`, and are built in CI only.

## Repository layout

`crates/` and `gui/` contain the M0 scaffold; feature code is added milestone by milestone.

```
sovera/
├── Cargo.toml                 # workspace: 9 portable crates + 2 GUI crates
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

## License

Copyright (c) 2026 SOVERA contributors.

SOVERA is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. It is distributed in the hope that it will be useful, but **without any warranty**; without even the implied warranty of merchantability or fitness for a particular purpose. See [LICENSE](LICENSE) and <https://www.gnu.org/licenses/gpl-3.0.html>.

SPDX identifier: `GPL-3.0-or-later`.
