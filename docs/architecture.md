# Architecture

SOVERA is a hexagonal, core-first system. All domain logic lives in platform-agnostic Rust crates. The GUI, TUI and CLI are thin adapters over the same core: nothing above the core knows about a storage backend, and nothing below the core knows about a UI.

This document describes the accepted design at M0. Decisions and their rationale are in [adr/README.md](adr/README.md); sequencing is in [roadmap.md](roadmap.md).

## Workspace crates

The workspace is declared in `Cargo.toml`. `gui/app` and `gui/native` are members but are excluded from `default-members` because they need platform SDKs.

| Crate | Type | Responsibility |
|---|---|---|
| `sovera-core` | lib | `Session`, panes, tabs, selection, operations engine, transfer manager, task scheduler, undo journal, bookmarks, frecency |
| `sovera-vfs` | lib | `VfsBackend` trait, `Entry`/`Metadata`, `VfsPath` URI parsing, mount registry, local backend, directory caches, watcher fan-out |
| `sovera-search` | lib | Fuzzy filter, name search, content search, optional index |
| `sovera-ext` | lib | Extension gateway: capability enforcement, host API, in-process Lua/JS hosts, native loader and ABI, stdio client for the WASM host |
| `sovera-extwasm` | bin (companion) | Sandboxed WASM host: wasmtime component runtime, JSONL-over-stdio protocol, fuel/epoch and memory caps |
| `sovera-theme` | lib | Theme token schema, loader, validation, hot-swap broadcast |
| `sovera-term` | bin | Multi-call `sovera` binary: clap CLI subcommands and ratatui TUI |
| `sovera-a11y` | lib | Canonical AccessKit tree from core/UI state, node mapping, actions routed through the facade, mobile adapters |
| `sovera-testkit` | lib | VFS fakes (in-memory, scripted latency), fixture trees, benchmark corpus, conformance suite |
| `gui/app` | bin | Slint 1.19 application: compiled `.slint` UI, Slint models over the core change feed |
| `gui/native` (`sovera-gui-native`) | lib (feature-gated) | Native menus, tray, dialogs, hotkeys, taskbar progress, share/SAF and document-picker bridges; no-op fallback per module |

Storage backends are additive implementations of the trait below. The local backend lives in `sovera-vfs` today; archive, remote and cloud backends may ship as sub-crates (`sovera-vfs-archive` at 1.0, `sovera-vfs-remote` at 1.1, `sovera-vfs-cloud` at 1.2) as they are added. Face crates never link a backend directly.

Dependency rules: `sovera-core` never depends on a UI crate; faces depend only on core-level crates; `sovera-core`, `sovera-search`, `sovera-theme`, `sovera-term` and `gui/app` carry `#![forbid(unsafe_code)]`; `unsafe` is confined to `gui/native` and backend FFI crates.

## Process topology

```
┌─────────────────────────────────────────────────────────────────────┐
│ MAIN PROCESS: faces + core + grant gateway                          │
│                                                                     │
│  GUI (gui/app, Slint)   TUI (sovera-term)   CLI (sovera-term)       │
│  gui/native: menus,     ratatui             clap, same binary       │
│  tray, dialogs, hotkeys, share/SAF                                  │
│            \                  |                  /                  │
│             capability-checked facade (Layer 1)                     │
├─────────────────────────────────────────────────────────────────────┤
│ sovera-core: session, panes, operations, transfers, undo, tasks     │
│ sovera-search · sovera-theme · sovera-ext (Lua/JS/native, grants)   │
├─────────────────────────────────────────────────────────────────────┤
│ sovera-vfs: VfsBackend trait, mounts, caches, watchers              │
│ local (1.0) · archive (1.0) · remote (1.1) · cloud (1.2)            │
├─────────────────────────────────────────────────────────────────────┤
│ tokio · rayon · notify · OS keychain, trash, notifications          │
└─────────────────────────────────────────────────────────────────────┘
             │ JSONL over stdio, length-framed, hard timeout
┌────────────▼────────────────────────────────────────────────────────┐
│ COMPANION PROCESS (optional, WASM tier only): sovera-extwasm        │
│ wasmtime component runtime; untrusted guests; fuel/epoch + memory   │
│ caps. A hung or crashed host never takes down the session.          │
└─────────────────────────────────────────────────────────────────────┘
```

`sovera-extwasm` is spawned lazily on the first WASM extension activation, stays resident, and is killed after an idle timeout or a hard request timeout. It holds no credentials and no direct file access; its only authority is the stdio link to the grant-checked gateway. Lua, JavaScript and native extensions run in the main process.

Faces subscribe to a core change feed. The GUI maps it to Slint models at frame boundaries; the TUI maps it to ratatui redraw regions.

## Capability facade and grant store

The security model is layered ([ADR-0005](adr/ADR-0005-capability-security-model.md)):

- **Layer 1 — facade.** Faces reach data only through capability-checked `sovera-core` entry points. There is no other route to a backend. A build-time test fails if a face crate links a VFS backend or storage crate directly.
- **Layer 2 — grant store.** A SQLite store holds user-facing scopes: `fs.read`, `fs.write`, `fs.trash` on path prefixes and mount URIs, `mount.manage`, `net.fetch` (extensions only), `secrets.use` namespaces, `ext.load.native`.
- **Layer 3 — extension manifests.** `sovera.toml` declares the capabilities an extension needs; the user approves them at install.

Grants are revocable with immediate effect. Prompts are rendered by host chrome and cannot be spoofed by an extension. A hash-chained audit log records grant changes, denials, mutations and native loads. The TUI and CLI enforce Layer 2 directly (they are the user, with explicit `--scope` overrides); the GUI enforces Layers 1 and 2 through the facade.

## VFS contract

One trait covers local disks, archives, remote servers and cloud stores. Backends declare what they support; the core degrades explicitly rather than silently.

```rust
#[async_trait]
pub trait VfsBackend: Send + Sync {
    fn scheme(&self) -> &'static str;                  // "local", "archive", "sftp", "s3", ...
    async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>>;
    async fn metadata(&self, path: &VfsPath) -> Result<Metadata>;
    async fn open(&self, path: &VfsPath, mode: OpenMode) -> Result<VfsFile>;
    async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<()>;
    async fn remove(&self, path: &VfsPath, mode: RemoveMode) -> Result<()>; // Trash | Permanent
    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<()>;
    async fn copy(&self, from: &VfsPath, to: &VfsPath, policy: ConflictPolicy) -> Result<()>;
    fn watch(&self, path: &VfsPath, tx: WatchTx) -> Result<WatchHandle>;
    fn capabilities(&self) -> BackendCaps;              // watch, random_write, atomic_rename, unicode_names, ...
}
```

`VfsPath` is a normalized `sovera://<scheme>/<mount>/<path>` URI; plain OS paths resolve against `sovera://local`. Capability differences (no random write in archives, poll-only watching on some remotes) become typed `VfsError` values such as `Unsupported` or `Unreachable`, never silent no-ops. Cross-backend rename degrades to copy plus delete with a journal entry.

## Renderer policy

The GUI is Slint 1.19 on the winit backend. There is no web engine.

| Renderer | Role | Notes |
|---|---|---|
| femtovg (OpenGL) | Default | Lowest startup cost; the budgeted baseline. Uses GLES on Android |
| Skia | Opt-in | Better complex-script text fidelity and frame margins on weak GPUs; higher memory |
| Software | Fallback | GPU-less hosts and VMs; always available |

The renderer is selectable per launch (`SLINT_BACKEND`), and `sovera doctor` reports the active backend. Visual-regression tests cover all three because rasterization differs. Budgets are measured against each platform's default renderer; Skia is budgeted separately with headroom.

## Why there is no webview

[ADR-0009](adr/ADR-0009-slint-gui.md) replaced the original Tauri/Svelte plan because the webview cost structure was wrong for this product:

- **Startup.** External measurements put WebKitGTK cold start at roughly 500–700 ms on Linux, above the entire GUI time-to-interactive budget on its own.
- **Accessibility.** A webview plan depends on five platform webview-to-AT bridges staying healthy. Slint is a single AccessKit producer bridged to UIA, NSAccessibility and AT-SPI, so there is one tree to author and test.
- **Security boundary.** With a native GUI there is no script host to defend against, so the capability boundary belongs in-process at the facade, not in an IPC ACL.
- **Platform integration.** Native menus, tray, dialogs, hotkeys, taskbar progress and mobile share/SAF are used directly instead of being proxied through a web runtime.

## Native integration layer

All OS integration lives in `gui/native` (`sovera-gui-native`), a feature-gated leaf crate with zero core dependencies:

| Platform | Modules |
|---|---|
| Windows | `windows` crate: menus (muda), taskbar progress (`ITaskbarList3`), toasts, jump lists |
| macOS | `objc2`: menu bar, dock badge |
| Linux | freedesktop notifications and menu hints, portals, `xdg-open` |
| Android | JNI: share intents, SAF pickers, toasts, IME helper |
| iOS (optional) | `objc2`: share sheet, `UIDocumentPickerViewController` |

Every module has a no-op fallback and a platform conformance test. Cross-platform helpers (`rfd` dialogs, `global-hotkey`, `open`) live in the same crate. If a bridge is unavailable, the feature degrades and `sovera doctor` reports it; the build does not fail. `unsafe` is permitted here and in backend FFI crates only, with a `// SAFETY:` comment per block and two reviewers.

## Performance budgets

Budgets are measured on reference hardware, tracked per release, and enforced: a regression above 10% on any Tier-1 budget blocks the release.

| ID | Metric | Budget |
|---|---|---|
| P-C1 | `sovera ls` on a 10k-entry directory, warm | p95 < 50 ms |
| P-C2 | CLI cold start, 10k entries | p95 < 100 ms |
| P-T1 | TUI startup to first listing | < 100 ms |
| P-T2 | TUI key-to-render, 100k entries | < 16 ms per frame, 60 fps sustained |
| P-G1 | GUI time-to-interactive, cold desktop | < 200 ms Windows/macOS, < 300 ms Linux |
| P-G2 | GUI time-to-interactive, cold Android | < 600 ms |
| P-G4 | GUI scroll, 100k entries | 60 fps sustained, no frame > 32 ms on M1 |
| P-F1 | Fuzzy filter over 100k names | < 10 ms |
| P-B1 | `sovera` binary, stripped | < 8 MB |
| P-B2 | `sovera-gui` desktop binary, stripped | < 20 MB |
| P-B3 | `sovera-extwasm` companion, stripped | < 15 MB |

The mechanisms behind these numbers — columnar listings, virtualized rendering, async I/O, prefetch, LRU caches, SIMD hashing and a resident companion host — are summarized in the ADRs and enforced by the benchmark suite in CI.

## Decisions

The rationale for every choice above is recorded in [adr/README.md](adr/README.md). This document is governed by ADR-0002 (multi-call binary), ADR-0003 (extension tiers), ADR-0005 (capability model), ADR-0006 (universal VFS), ADR-0009 (Slint, no webview), ADR-0010 (store-free distribution), ADR-0012 (companion host and native layer), ADR-0013 (mobile screen readers) and ADR-0014 (optional iOS). ADR-0001 and ADR-0008 are retained as superseded history.
