# Architecture

SOVERA is a hexagonal, core-first system. Domain logic lives in platform-agnostic Rust crates; the GUI, TUI and CLI are faces over the same core. This document describes the **as-built** system at the current tree (workspace version `0.1.0-alpha.5`), including where the shipped faces still diverge from the intended design. Divergences are stated plainly below rather than smoothed over; closing them is tracked work for later waves, and this document must not be read as claiming fixes that have not landed.

Decisions and their rationale are in [adr/README.md](adr/README.md); sequencing is in [roadmap.md](roadmap.md).

## Workspace crates

The workspace is declared in the root `Cargo.toml`: **16 members**, of which the 13 `crates/*` are `default-members` (a plain `cargo test` builds them, including `sovera-extwasm` with wasmtime and `sovera-archive` with its C codecs). `gui/app`, `gui/native` and `gui/android` are members but are excluded from `default-members` because they need platform SDKs; CI builds them explicitly. The normal (non-dev) internal dependency graph is acyclic.

| Crate | Type | Responsibility (as built) |
|---|---|---|
| `sovera-vfs` | lib | `VfsBackend` trait (see below), `Entry`/`EntryKind`/`BackendCaps`/`WatchLevel`, `VfsPath` URI parsing, scheme-keyed `BackendRegistry`, the unconditional `LocalBackend`, and the opt-in, Unix/Android-only `saf` feature (`SafBackend`). There is no `watch()` method and no directory cache — `WatchLevel` is only a capability flag. |
| `sovera-core` | lib | `Session` (root path + injected backend + optional `MountTable`; only `Session::list` is backend-agnostic today), config/state store, Layer-2 grant store, operations engine with undo journal, bounded transfer manager, budgeted `OpHook`s and the `MountTable` seam. No panes/tabs/scheduler/frecency live here. |
| `sovera-archive` | lib | Archive formats mounted as a VFS backend (`ArchiveBackend`): zip/tar/7z read+write, ISO/RAR read-only behind mount guards. `rar` is an opt-in feature (`crates/sovera-archive/Cargo.toml`); no shipped face enables it, so shipped binaries cannot read RAR. Depends only on `sovera-vfs` (ADR-0017 D1). |
| `sovera-hash` | lib | Streaming md5/sha1/sha256/xxh3/blake3 hashing (64 KiB chunks) and checksum verification. |
| `sovera-search` | lib | Fuzzy filter, name search (`find_names` over a `VfsBackend`) and content search (`grep_content`). No persistent index exists. |
| `sovera-preview` | lib | Renderer-agnostic preview descriptors (`preview_for` on a path, `preview_for_bytes` on bytes): text/code/markdown/image/hex/folder, archive listing only with the opt-in `archives` feature. PDF is descriptor-only (`pages: 0`); the opt-in `pdf` feature merely declares `pdfium-render` and no code links libpdfium. |
| `sovera-theme` | lib | `ThemeTokens { bg_primary, fg_primary, accent_primary }` and `bundled()`, which returns the three canonical M3 themes (`sovera.light`, `sovera.dark`, `sovera.high-contrast`). No loader, validation or hot-swap broadcast exists; the GUI primarily consumes its own copies of the same values (see as-built notes). |
| `sovera-ext` | lib | Extension libraries: capability gateway with per-extension grant subjects, in-process Lua host (`lua` feature, default-on), in-process JS host (`js` feature, default-on), WASM companion client with protocol-v2 guest→host callbacks, Ed25519-pinned registry client/transport (`registry-http` feature, default-on) and the lifecycle `ExtensionManager`. The native tier is a refuse-load stub. |
| `sovera-extwasm` | bin (companion) | Sandboxed WASM host: wasmtime component runtime, length-framed JSON over stdio, epoch deadline with host timeout/kill backstop, 60 s idle kill, one respawn, exit-7 contract. Depends on `sovera-ext` with `default-features = false` to share wire types. |
| `sovera-tui` | lib | ratatui TUI library: `TuiApp` state/render/keymap, backed by `sovera-core` operations and `sovera-search` fuzzy filtering. (Its directory listing still bypasses the facade — see H1 below.) |
| `sovera-term` | bin `sovera` | Multi-call `sovera` binary: clap CLI subcommands (including `ls`, `ext …`, `doctor`, `archive …`) plus the TUI face. This is a separate binary from the GUI. |
| `sovera-a11y` | lib | Canonical AccessKit tree built from core/UI state, node mapping, and the Android injected-adapter contract (with exact `accesskit = "=0.25.2"` / `accesskit_android = "=0.9.1"` pins). |
| `sovera-testkit` | lib | VFS fakes (in-memory `MemoryVfs`), fixture trees, the VFS conformance suite and benchmark helpers. |
| `gui/app` (`sovera-gui`) | bin | Slint 1.19 desktop application (separate binary from `sovera`; `gui` feature is a retained CI alias, the shell compiles unconditionally). Builds `sovera-ext` with `default-features = false`, so its JS tier returns `TierNotImplemented`. |
| `gui/native` (`sovera-gui-native`) | lib | Native bridges as built: file dialogs (`rfd`) and global hotkeys on desktop (`desktop.rs`, no-op `fallback.rs` elsewhere), plus the Android JNI/AccessKit/SAF bridge under `src/android/`. Target-`cfg` gating only — there is no `[features]` section. Menus/tray/taskbar/share remain planned (the crate's own docs say so). |
| `gui/android` (`sovera-gui-android`) | cdylib (`sovera_android`) | Android shell: the only crate enabling Slint's `backend-android-activity-06` feature; compiles the shared `../app/ui/app.slint` tree and exposes the mobile face. Member, never a default member. |

Dependency rules as built: `sovera-core` depends on no face, no `sovera-ext` and no `sovera-archive` (the `OpHook` trait lives in core; `sovera-ext` implements it). Library roots carry `#![forbid(unsafe_code)]` in the core/ext/archive/hash/preview/search/theme/a11y/testkit/term/tui crates; `sovera-vfs`, `gui/app`, `gui/native` and `gui/android` use `#![deny(unsafe_code)]` (deny can be relaxed locally, forbid cannot), and the two binary roots (`sovera-extwasm/src/main.rs`, `sovera-term/src/main.rs`) carry no unsafe lint. Production `unsafe` is confined to the sanctioned SAF/JNI sites.

## Process topology (as built)

Faces are **alternative binaries**, not co-resident components of one main process:

```text
sovera (crates/sovera-term)          sovera-gui (gui/app)        Android APK (gui/android cdylib)
  CLI (clap) + TUI (sovera-tui)        Slint desktop GUI           Slint MobileWindow + JNI bridges
        \                                    |                            /
         shared libraries: sovera-core · sovera-vfs · sovera-search · sovera-theme
         sovera-ext (gateway/hosts) · sovera-archive · sovera-preview · sovera-a11y
                           |
                    sovera-extwasm companion (spawned lazily by WasmClient,
                    length-framed JSON over stdio, timeout + idle kill)
```

`sovera doctor` reports only `schema_version`, `wasm_host` (companion availability), `companion_path` and `version` (`crates/sovera-term/src/ext.rs`, `DoctorReport`) — it does not report a Slint renderer backend or native-bridge availability.

## As-built divergences (honest status, tracked for later waves)

The three items below are documented here as **current limitations**, not as fixed. The code comments at each site already state them accurately; this section repeats them at architecture level so no reader has to infer the gap.

### H1 — Faces still bypass the Layer-1 facade

The intended rule (ADR-0005) is that faces reach data only through capability-checked `sovera-core` entry points, with a build-time test failing if a face links a backend directly. **That guard does not exist** (no backend-link/`cargo tree` test was found in any Rust source or CI command), and several faces bypass the facade today:

- `sovera-term` constructs `LocalBackend` directly in seven command paths (tree/stat/du/find/grep/hash/verify); only `ls` goes through `Session::open` (`crates/sovera-term/src/lib.rs`).
- `sovera-tui` lists directories with raw `std::fs::read_dir` on the URI string (`crates/sovera-tui/src/engine.rs`), treating any `VfsPath` as an OS path.
- `gui/app` previews via `preview_for_row`, which joins an OS `Path` and calls `sovera_preview::preview_for` (which does `std::fs` metadata/reads), bypassing `Session`, the mount table and any grant check; it silently degrades for SAF/archive roots. The VFS-friendly `preview_for_bytes` exists but the GUI does not use it.
- `sovera archive list|extract` mounts via a fresh `ArchiveRegistry::new()` in the face and walks the backend directly (`crates/sovera-term/src/archive.rs`), instead of the core `MountTable`/`Session::with_mounts` seam.

Consequence: non-local roots (SAF, archive) are silently misinterpreted as OS paths in the TUI/GUI listing and preview paths. Wiring the faces through `Session::with_mounts` and adding the promised build-time check is later-wave work.

### H2 — Writes are local-only; production mount wiring is absent

Only `Session::list` is backend-agnostic. `OpsEngine` and `TransferManager` each own a `LocalBackend` and reject non-local (SAF/archive/remote) operands up front with `VfsError::Unsupported` — fail-closed, but writes/moves/copies across backends do not work today (`crates/sovera-core/src/ops.rs`, `transfer.rs`; ADR-0016 lists backend-generic ops as out of scope). Likewise, no production face constructs a `MountTable` or calls `CapabilityGateway::set_mounts`, so `Session::with_mounts` is exercised only in tests and WASM guest→host filesystem callbacks fail with "no mount table configured" in shipped faces. Remote/cloud backends (1.1/1.2) do not exist.

### H3 — Extension execution is library-complete but face-unwired

The hosts exist and are tested as libraries (`LuaHost`, `JsHost`, `WasmClient` in `sovera-ext`), but **no shipped binary constructs them**: there is no `LuaHost::new` / `JsHost::new` / `WasmClient::with_handler` call in `sovera-term`, `sovera-tui`, `gui/*` or `manager.rs`, and `ExtensionManager` exposes lifecycle only (install/update/list/enable/remove/grants/registry) with no invoke entry point. Concretely: the CLI `sovera ext` subcommands are list/info/install/disable/enable/remove/update/registry/install-registry (no invoke); the registered `ExtensionHooks` is an empty pass-through (`impl OpHook for ExtensionHooks {}`); the GUI builds `sovera-ext` with `default-features = false` so its JS tier is `TierNotImplemented`; and extension palette commands live in a gateway no face drives. Roadmap M5/M6 language must not be read as "extensions run in the product" — that wiring is later-wave work (ADR-0017 D5 scoped faces to the manager).

Related smaller divergences: the CLI consent flow prints capabilities and then grants every manifest capability (`--yes-grant-all` is the scripted consent flag; there is no `--scope` override flag), and audit-append failures are currently discarded (`let _ = …`) rather than fail-closed.

## Capability model

The intended model is layered ([ADR-0005](adr/ADR-0005-capability-security-model.md)):

- **Layer 1 — facade.** Faces reach data through `sovera-core` entry points. (As built: partially bypassed — see H1.)
- **Layer 2 — grant store.** A SQLite store (`sovera-core::grants`, `GrantStore`) holds per-subject scopes: filesystem read/write/trash, mount management, `net.fetch` (extensions only, deny-by-default), secret namespaces and native-load permission. The gateway check order is enabled → manifest scope → per-subject grant (then wildcard fallback), with audit-on-deny/allow.
- **Layer 3 — extension manifests.** `sovera.toml` declares the capabilities an extension needs; the user approves them at install.

Grants are revocable with immediate effect (disable flips the enabled check first). Audit records are hash-chained in the same store; as built, append failures on the grant/deny paths are best-effort (see H3 note above).

## VFS contract

One trait covers local disks today; archives mount through it and SAF (Android) implements it behind the `saf` feature. Remote/cloud backends are post-1.0 additions of the same trait. The real trait (`crates/sovera-vfs/src/lib.rs`) is:

```rust
#[async_trait]
pub trait VfsBackend: Send + Sync {
    fn scheme(&self) -> &'static str;
    fn capabilities(&self) -> BackendCaps;
    async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError>;
    async fn metadata(&self, path: &VfsPath) -> Result<Entry, VfsError>;
    async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<(), VfsError>;
    async fn remove(&self, path: &VfsPath, mode: RemoveMode) -> Result<(), VfsError>;
    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<(), VfsError>;
    async fn copy_file(
        &self,
        from: &VfsPath,
        to: &VfsPath,
        policy: ConflictPolicy,
    ) -> Result<u64, VfsError>;
    async fn open_read(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError>;
    async fn open_write(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError>;
}
```

Notes: `metadata` returns an `Entry` (there is no `Metadata` type); there is no unified `open()`/`OpenMode` (use `open_read`/`open_write`) and no `watch()` method (`BackendCaps.watch: WatchLevel` is a flag only); copying is `copy_file` returning bytes copied under a `ConflictPolicy` (`Skip`/`Overwrite`/`Rename`/`Compare`). `RemoveMode` is `Trash` or `Permanent`. `VfsPath` is a normalized URI (`sovera://local/…`, `sovera://saf/…`, `sovera://archive/<oid>/…`); plain OS paths resolve against the local scheme. Capability differences (no random write in archives, no symlink creation, …) surface as typed `VfsError` values, never silent no-ops. Cross-backend rename/copy-plus-delete degradation is a 1.0 design intention; as built, ops are local-only (H2).

## Renderer policy

The GUI is Slint 1.19 on the winit backend (desktop) or the Android Activity backend (`backend-android-activity-06`, Android only). There is no web engine and **no Skia dependency** anywhere in the tree (`gui/app/Cargo.toml` is plain `slint = "1.19"`); Slint's own default renderer selection applies. `sovera doctor` does not report a renderer (see topology above). Earlier Skia opt-in/doctor-backend claims are withdrawn.

## Why there is no webview

[ADR-0009](adr/ADR-0009-slint-gui.md) replaced the original Tauri/Svelte plan because the webview cost structure was wrong for this product:

- **Startup.** External measurements put WebKitGTK cold start at roughly 500–700 ms on Linux, above the entire GUI time-to-interactive budget on its own.
- **Accessibility.** A webview plan depends on five platform webview-to-AT bridges staying healthy. Slint is a single AccessKit producer bridged to UIA, NSAccessibility and AT-SPI, so there is one tree to author and test.
- **Security boundary.** With a native GUI there is no script host to defend against, so the capability boundary belongs in-process at the facade, not in an IPC ACL.
- **Platform integration.** Native dialogs, hotkeys and mobile share/SAF are used directly instead of being proxied through a web runtime.

## Native integration layer (as built)

All OS integration that exists today lives in `gui/native` (`sovera-gui-native`), gated by target `cfg` (there is no feature flag):

| Area | As built |
|---|---|
| Desktop (Linux/macOS/Windows) | `desktop.rs`: file dialogs via `rfd`, global hotkeys via `global-hotkey`; headless/no-window calls degrade to `None`/`Unavailable` rather than panicking |
| Other targets | `fallback.rs`: no-op dialogs/hotkeys |
| Android | `src/android/`: JNI AccessKit injected-adapter bridge and SAF host bridge (target-scoped `accesskit`/`accesskit_android`/`jni` deps; the only `unsafe` sites, each with a `// SAFETY:` comment) |

Menus, tray, taskbar progress, toasts, jump lists, desktop portals/notifications and iOS bridges are **planned, not implemented** — the crate documentation says so explicitly, and its manifest declares only `rfd` + `global-hotkey` (desktop) and the Android bridge deps. `unsafe` is permitted here and in backend FFI crates only, with a `// SAFETY:` comment per block.

## Performance budgets

Budgets are targets measured on reference hardware and **published, not absolute-gated on shared CI runners** (ADR-0018 D4; see [m6-performance.md](m6-performance.md) for the ceiling philosophy, the evidence map and waiver M6-PERF-01 deferring device numbers to the M7 RC). The claim that a >10% regression "blocks the release" applies only once hardware baselines exist at M7; it does not apply to shared-runner published numbers. P-B1/P-B2 (stripped release binary sizes) currently have **no measurement script in the tree**: `packaging/release/budget_sizes.sh`, cited by older documents, does not exist (`packaging/release/` contains only `make_archive.sh`), so those two budgets are +handoff release measurements with no documented path until the script lands.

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

## Decisions

The rationale for every choice above is recorded in [adr/README.md](adr/README.md). This document is governed by ADR-0002 (multi-call binary), ADR-0003 (extension tiers), ADR-0005 (capability model), ADR-0006 (universal VFS), ADR-0009 (Slint, no webview), ADR-0010 (store-free distribution), ADR-0012 (companion host and native layer), ADR-0013 (mobile screen readers), ADR-0014 (optional iOS), ADR-0015 (design direction), ADR-0016 (Android M4), ADR-0017 (M5 archives/extensions, D3 codec pins superseded by ADR-0019) and ADR-0018 (M6 hardening). ADR-0001 and ADR-0008 are retained as superseded history.
