# Architecture Decision Records

> **Note on cross-references.** Some ADRs refer to numbered specification documents (`04-architecture`, `12-performance`, `14-roadmap` and similar) from the original research suite. Those numbered documents are not part of this repository; the references are historical. The current implementation documents are [../architecture.md](../architecture.md) and [../roadmap.md](../roadmap.md).

ADRs capture the *why* behind every significant SOVERA decision. Each is immutable once accepted; superseding happens via a new ADR.

| ADR | Title | Status |
|---|---|---|
| [ADR-0001](ADR-0001-tauri-2-for-gui.md) | Tauri 2 for the GUI, five platforms day one | **Superseded by ADR-0009** |
| [ADR-0002](ADR-0002-single-multicall-binary.md) | Single multi-call terminal binary | Accepted (**amended by ADR-0012**: WASM host split out) |
| [ADR-0003](ADR-0003-hybrid-extension-system.md) | Hybrid three-tier extension system (WASM + scripting + native) | Accepted (**amended by ADR-0012**: W-tier host placement) |
| [ADR-0004](ADR-0004-gpl-3-0-license.md) | GPL-3.0 licensing | Accepted (**amended**: store-free distribution, Slint GPLv3 option) |
| [ADR-0005](ADR-0005-capability-security-model.md) | Capability-based security model | Accepted (**amended by ADR-0009**: Layer 1 in-process facade) |
| [ADR-0006](ADR-0006-universal-vfs-architecture.md) | Universal VFS with phased backend delivery | Accepted |
| [ADR-0007](ADR-0007-ratatui-for-tui.md) | ratatui for the TUI | Accepted |
| [ADR-0008](ADR-0008-svelte-5-frontend.md) | Svelte 5 + TypeScript for the web frontend | **Superseded by ADR-0009** |
| [ADR-0009](ADR-0009-slint-gui.md) | Slint 1.19 for the GUI, winit backend on desktop and mobile | Accepted (**amended by ADR-0013** mobile SR gates; **ADR-0014** iOS optional) |
| [ADR-0010](ADR-0010-store-free-distribution.md) | Store-free distribution via GitHub Releases and package managers | Accepted |
| [ADR-0011](ADR-0011-spacedrive-positioning.md) | Spacedrive-aware competitive positioning | Accepted |
| [ADR-0012](ADR-0012-process-architecture.md) | Process architecture — extension host isolation, hybrid native UI layer | Accepted |
| [ADR-0013](ADR-0013-mobile-screen-reader-bridge.md) | Mobile screen-reader bridge (resolves TalkBack/VoiceOver M4 gates) | Accepted |
| [ADR-0014](ADR-0014-ios-optional.md) | iOS is an optional, best-effort target | Accepted |
| [ADR-0015](ADR-0015-gui-design-direction.md) | GUI design direction: light default, dark Pro, high-contrast theme | Accepted |
| [ADR-0016](ADR-0016-android-m4-architecture.md) | Android M4 architecture — Slint native, AccessKit bridge, SAF and release preparation | Accepted (implemented) |
| [ADR-0017](ADR-0017-m5-archives-extensions.md) | M5 archives and extensions | Accepted (**D3 codec pins superseded by ADR-0019**) |
| [ADR-0018](ADR-0018-m6-hardening.md) | M6 hardening, post-M5 extensions, i18n and packaging | Accepted |
| [ADR-0019](ADR-0019-archive-codec-pins.md) | Archive codec pins (zip 9.x, sevenz-rust2) supersede ADR-0017 D3 | Accepted |

Template: Context / Decision / Consequences / Alternatives considered. New ADRs follow the same structure and are numbered sequentially.
