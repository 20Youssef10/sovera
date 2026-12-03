# ADR-0012: Process architecture — extension host isolation, hybrid native UI layer

Status: Accepted | Date: 2026-12 | Amends ADR-0002, ADR-0003, ADR-0005; feeds docs 04, 09, 12 | Owner direction: Rust-first is not Rust-only; native and system APIs are allowed where they serve the product

## Context

Three pressures collide:

1. **Binary-size budgets vs the WASM runtime.** wasmtime adds multiple MB linked in (its own
   docs describe the minimal embedding in the several-MB range, most of it JIT and WASI), yet
   the P-B1/P-T1 budgets cap `sovera` at 8 MB stripped with a <100 ms TUI cold start. Linking
   the full JIT inside the single binary would break the budget on Windows and Android.
2. **The plugin-trust model vs single-process WASM.** A crashed or misbehaving untrusted guest
   currently takes down the host process that also holds the user's session.
3. **The owner's direction**: SOVERA must not rely on Rust-only purity; native toolkits,
   system APIs and platform integrations are permitted wherever they improve the product
   (menus, tray, dialogs, hotkeys, taskbar, safe-area, IME, hardware decode).

## Decision

**1. Extension runtime placement (WASM).**

- The WASM tier (wasmtime, component model) moves into a **sandboxed companion host binary**,
  `sovera-extwasm` (a thin `libsovera-ext` + wasmtime executable, distributed separately).
  The main process keeps the **capability grant store and host API gateway** (so
  permissions stay user-visible and revocable in the primary face) and talks to the host over
  **JSONL over stdio** with length-framed payloads and a hard request timeout; a hung or
  crashed host cannot take down the session.
- The companion host is **resident once spawned** (lazily, on first W-tier activation; killed
  after an idle timeout) and guests instantiate from a **precompiled module cache**, so the
  P-E1 budgets (< 50 ms wake, < 16 ms interactive return including one IPC round-trip) remain
  achievable; a hung or pathological guest is killed at the hard request timeout.
- **Lua stays in-process** (S tier unchanged — mlua sandbox with fuel/step limits); the JS
  tier also remains in-process (quickjs-class). Only the W tier moves out.
- **Native tier unchanged**: signature-verified, explicit danger-ack, in-process, per-boot
  re-confirmation.
- **Tier-3 platforms** (riscv64/armv7, musl CLI) ship `sovera` without W-tier support by
  default; W-tier works there by installing the companion host (`sovera extwasm install`,
  same recipe as `sovera doctor` documents). W-tier capability is advertised per platform by
  `sovera doctor` (e.g. "wasm host: available/absent").

**2. GUI native-integration layer (ADR-0009 partner).**

- All OS-integration code lives in `gui/native/` as `sovera-gui-native` (feature-gated,
  no-op fallback): Windows (`windows` crate: ITaskbarList3, toast, jump lists), macOS
  (objc2: menu bar, dock badge), Linux (freedesktop org.freedesktop.Notifications,
  `xdg-open`), Android (JNI bridge module: share intents, SAF pickers, toast), iOS (objc2:
  share sheet, UIDocumentPickerViewController bridges).
- Rust core stays pure; **native wrappers are feature-gated, isolated modules** — each has a
  no-op fallback and a platform conformance test. No `unsafe` outside `sovera-gui-native` and
  backend FFI crates.

## Rationale

- Binary size: wasmtime leaves the hot binary; the JIT lives in an optional companion.
- Robustness: a malicious or buggy WASM guest can be killed without losing user state; the
  request/kill protocol makes denial-of-service bounded.
- Trust: untrusted code runs in a separate process whose only authority is the stdio protocol
  to the grant-checked gateway — sandboxed twice over.
- Native APIs (menus, tray, taskbar, share, SAF) close the "feels native" gap that a pure
  Rust renderer cannot, per the owner's direction.

## Consequences

- One extra binary to build/sign (musl static on Linux; per-platform otherwise) — carried by
  cargo-dist; the 8 MB P-B1 budget for `sovera` holds, `sovera-extwasm` gets its own budget
  (see doc 12).
- The host API is now two surfaces: **in-process** (Lua/JS/N, which run in the main process)
  and **IPC** (all WASM guests, via the companion host).
  Both are described by one WIT-derived interface and covered by the same capability tests;
  the PDK boundary fuzzing suite targets both.
- Feature-gating discipline: `sovera` builds without W-tier support remain fully functional
  (Lua/JS/N/CLI/TUI/GUI) — the W tier is additive.
- On Tier-3 platforms, W-tier support is available via the companion host but not preinstalled;
  `sovera doctor` reports this honestly.
- The N-tier dylib ABI stays in-process (signature + danger-ack). Its risk posture is
  unchanged from ADR-0003/0005.
