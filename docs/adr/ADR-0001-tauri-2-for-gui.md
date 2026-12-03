# ADR-0001: Tauri 2 for the GUI, five platforms day one

Status: **Superseded by ADR-0009 (Slint 1.19 GUI)** | Date: 2026-12

## Context

SOVERA needs a GUI on Windows, macOS, Linux, Android and iOS, with top-tier accessibility, "everyone" usability, and a Rust core. Candidate strategies:

1. **Tauri 2** — Rust host + system webview frontend (WebView2/WKWebView/WebKitGTK).
2. **egui/eframe** — pure Rust immediate mode, MIT.
3. **Slint** — declarative Rust DSL, strong AccessKit story, GPL/commercial licensing.
4. **Iced** — pure Rust retained Elm-style, desktop-strong, mobile least proven.
5. Per-platform native toolkits (WinUI/AppKit/GTK) — maximum integration, N codebases.

## Decision

**Tauri 2** for the GUI, and **all five platforms in the first public release**.

Rationale:

- Only cross-platform Rust-ecosystem option with **stable, store-shippable mobile support** today (Tauri 2.0 stable since Oct 2024; Android/iOS supported; recipes for Play Store, App Store, MS Store, Flathub, Snapcraft).
- **Accessibility**: ARIA semantics in the web layer map to every platform's screen-reader bridge (NVDA/JAWS/Narrator via UIA, VoiceOver, TalkBack, Orca) — the strongest practical a11y path for an "everyone" product (11).
- **Security fit**: Tauri 2's built-in capability/permission ACL (deny-by-default, per-window, per-platform) is the natural foundation for SOVERA's capability model (ADR-0005).
- **Small binaries** (native webview; apps can be sub-MB-scale beyond the webview) and the webview is OS-updated, so the app is not a browser vendor.
- "Core language Rust" remains true: all file logic lives in the Rust host (04); the frontend is a renderer.

## Consequences

- Cold start includes webview initialization: per-platform TTI budgets (P-G1/2/3) set with headroom; skeleton-first rendering and pre-warm pipelines are engineering commitments (12).
- WebKitGTK on Linux is the weakest link (perf, occasional a11y gaps): tracked risk with fallback plans (11 §8, 04 §9).
- Two toolchains (Rust + TypeScript/Svelte — see ADR-0008) and an IPC boundary; mitigated by specta-generated typed IPC and schema tests.
- Upstream webview regressions (e.g. Tauri issue #15624 class) must be covered by our SR matrix — accepted operational cost.

## Alternatives considered

- **egui**: excellent pure-Rust story and speed, but accessibility integration is still maturing and mobile support is less proven for a store-grade "everyone" app.
- **Slint**: best declarative purity and solid AccessKit integration; rejected because mobile would require GPL-3.0 (acceptable) but the royalty-free desktop license complicates future commercial options, and the web/Svelte ecosystem offers more a11y testing tooling (axe-core) and themeability for the "everyone" audience.
- **Iced**: strong desktop option; mobile not yet proven enough for day-one five-platform commitment.
- **Native per-platform**: best integration quality but 3x the UI effort with three paradigms; contradicts the one-product vision.
