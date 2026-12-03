# ADR-0009: Slint 1.19 for the GUI, winit backend on desktop and mobile

Status: Accepted | Date: 2026-12 | Supersedes ADR-0001 (Tauri 2) and ADR-0008 (Svelte 5 frontend) | Product decision confirmed by owner

## Context

ADR-0001 chose Tauri 2 + Svelte 5 to reach five platforms with one web frontend and to lean on
webview ARIA as the accessibility story. The cost structure turned out wrong for SOVERA:

- **Webview variance is our weakest link, not our strength.** WebKitGTK cold start measured
  externally at ~500–700 ms on Linux — above SOVERA's entire P-G1 budget on its own — plus
  upstream a11y regressions (Tauri #15624 class) and webview-update churn.
- **The "web ARIA is the single source of truth" a11y claim was brittle**: it depended on every
  platform webview's bridge staying healthy, and on Svelte-authored DOM semantics.
- **Security Layer 1 was webview-shaped**: an IPC ACL defending against a script host. With a
  native GUI there is no script host to defend against; the real boundary moves in-process.
- The owner additionally directs that SOVERA must **not rely on webviews**, may use **native
  toolkits, system integration and platform APIs directly**, and that distribution is
  store-free (ADR-0010).

Candidates re-evaluated: Tauri 2 (incumbent), Slint, egui, iced, Qt (via C++ or PySide).

## Decision

**The GUI face is Slint 1.19 on the winit backend** (desktop: Windows/macOS/Linux;
mobile: Android via `i-slint-backend-android-activity`, iOS via winit), using:

- **Renderer policy**: femtovg (OpenGL) default; **Skia (Vulkan/GL) tier-2, opt-in** — best
  text fidelity for complex scripts and 60-fps margins on low-end GPUs; **software renderer**
  fallback when no usable GPU exists; Qt backend not used.
- **Declarative `.slint` UI compiled into the binary** (no runtime asset parsing, no
  interpreter) plus generated Rust accessors. UI state mirrors the core `Session` change feed
  via `slint::Weak` handles and `ModelRc` row models; no heavyweight state library.
- **Native integration layer** (`gui/native/`, per-platform modules): native menus (Slint
  `ContextMenu`/platform menu bar, muda-backed on desktop), tray support, file dialogs via
  **rfd** (native dialogs on Windows/macOS; GTK/Zenity/Portal on Linux; JNI on Android; UIKit
  on iOS), OS-open integration via the `open` crate, **global hotkeys via the `global-hotkey`
  crate**, taskbar progress (Windows `ITaskbarList3` / `progress_in_window`-class APIs), and
  the **winit 0.30 raw window handle** for platform-specific windows where a feature has no
  portable Slint surface. `sovera-gui-native` is behind a feature flag with a no-op fallback
  so the Slint UI degrades gracefully rather than failing to build.
- **Slint's `ContextMenu` + platform menu integration for the system menu bar** on desktop;
  tray icon and taskbar progress are native modules.

## Rationale

- **A11y done honestly, in one place**: Slint is an AccessKit producer (producer since 1.1,
  2023; `accessibility` feature of the winit backend, on by default) bridging to UIA
  (Windows), NSAccessibility (macOS) and AT-SPI (Linux). One tree we author and test, instead
  of five webview bridges. Screen-reader verification remains per platform (doc 11).
- **Latency**: no webview process to boot; cold start is our own binary + femtovg context.
  P-G1/P-G3 budgets re-baselined in doc 12.
- **Binary size**: a stripped Slint hello-world lands ~2.6–4 MB with femtovg (public builds);
  the full `sovera-gui` budget P-B2 (< 20 MB) leaves healthy headroom for pdfium-render,
  syntect and the preview engines.
- **"Not webview-dependent, native-first"** matches the owner's direction directly; Slint
  compiles UI to machine code and encourages direct platform API use.
- **Accessibility-first one-codebase mobile** matches the product's five-platform promise
  better than any webview path: one `.slint` UI renders on Android (android-activity backend,
  IME helper, safe-area APIs) and iOS (winit + DisplayLink frame throttling).
- **Licensing fits**: Slint's triple licence includes **GPLv3** for open-source desktop and
  mobile use — exercised for the GUI layer under ADR-0004. (The royalty-free licence was the
  alternative had we wanted proprietary options; GPLv3 is compatible with the whole app.)

## Consequences

- **Two DSLs** (`.slint` + `.rs`) but no TypeScript toolchain; specta IPC layer is deleted
  (typed Rust accessors + capability-checked facade calls replace it).
- **Renderer variance replaces webview variance** — femtovg/Skia/software produce different
  text rasterisation; the visual-regression matrix covers all three.
- **Mobile a11y is not yet proven**: AccessKit adapters for Android/iOS are documented at
  desktop maturity, but Slint's mobile backends do not visibly wire the mobile AccessKit
  adapters (TalkBack/VoiceOver) yet. SOVERA therefore gates GA on a **mobile SR spike in M4**:
  if TalkBack/VoiceOver cannot be driven through Slint mobile by the end of M4, the TUI is the
  documented accessible face on mobile (like the Linux/Orca fallback) and GUI mobile GA is
  deferred to 1.1 with the a11y work. This is the honest position, stated up front.
- **Touch maturity**: Slint's gesture surface (pinch/pan/rotate composition) is thinner than
  web platforms; long-press and swipe (FR-V12) are custom `TouchArea` state machines, budgeted
  in M4.
- **Slint releases roughly every 6–8 weeks** (1.15 Feb 2026 → 1.19 Nov 2026); upgrades go
  through the snapshot/visual matrix before merge (release-cadence rule in doc 15).
- **UI authoring is DSL-first**; complex programmatic UI (e.g. hex viewer) uses Slint
  `Repeater` over Rust models rather than imperative DOM code.

## Alternatives considered

- **Keep Tauri 2 + Svelte**: incumbent, best a11y tooling (axe-core), but webview cold-start
  floors and webview-update churn contradict the "latency is a feature" pillar; violates the
  owner's not-webview/native-API direction. Rejected.
- **egui/eframe**: immediate-mode, a11y integration maturing but behind Slint's AccessKit
  producer status; mobile story weaker. Rejected.
- **iced**: retained Elm-style, strong desktop, mobile least proven. Rejected.
- **Qt (C++/PySide)**: mature and accessible but adds a second language/toolchain and licence
  complexity (LGPL/GPL dynamic-link constraints); contradicts the Rust-first core principle.
  Rejected.
- **Flutter (via flutter_rust_bridge)**: strong mobile ergonomics but a Dart toolchain and
  engine ownership; violates Rust-first and adds a 20+ MB engine. Rejected.

---

**Amendment (ADR-0013, 2026-12):** the two M4 mobile screen-reader gates described above are
**resolved** by SOVERA-owned bridges (`sovera-a11y` + the Android `embedded-dex` and iOS
`UIAccessibility` adapters). Mobile GUI accessibility is no longer deferred and the TUI is no
longer the 1.0 mobile plan; see ADR-0013 for the acceptance journeys.

**Amendment 2 (ADR-0014, 2026-12):** iOS is an **optional, best-effort** target and is not a GA
gate. The GA platforms are Windows, macOS, Linux and Android; iOS builds are published only
when they pass smoke, and VoiceOver acceptance applies only then.
