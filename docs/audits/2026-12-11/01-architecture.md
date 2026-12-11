---
date: 2026-12-11
category: episodes
tags: [audit, architecture]
status: draft
---

# Audit 01 — Architecture as-built vs as-documented (SOVERA @ 6cf8f14, v0.1.0-alpha.5)

Workstream 1 of the 2026-12-11 full-codebase audit. Baseline: clean tree at
`6cf8f14` (the only untracked item is this audit's own orchestrator file).
`secrets/` was confirmed gitignored/untracked (`.gitignore:24` pattern
`/secrets/`); its contents were not read, per the engagement constraints.

Severity counts: **Critical 0, High 3, Medium 6, Low 8, Info 2.**

Headline judgement: the *library* architecture is real and mostly
disciplined — an acyclic normal dependency graph, a genuine `VfsBackend`
trait, a per-extension capability gateway, a pinned production registry key
and a properly isolated WASM companion. The *face* architecture is not yet
the documented one: faces bypass the Layer-1 facade in several places,
writes are local-only despite the universal-VFS framing, and no shipped
binary can actually execute a Lua/JS/WASM extension. `docs/architecture.md`
still describes the M0 design. The ADR corpus (0001–0018) is the most
accurate layer, but ADR-0017 has been silently superseded in places by
M6-era dependency choices recorded only in `Cargo.toml` comments.

## Scope actually inspected

- `Cargo.toml` (workspace graph, members, default-members, workspace deps,
  profile), `rust-toolchain.toml`, `dist-workspace.toml`.
- Every `crates/*/Cargo.toml` (13 crates) and `gui/*/Cargo.toml`
  (`app`, `native`, `android`), plus the two standalone example crates in
  `examples/extensions/git-status-column` and `.../image-converter`.
- Public APIs: `lib.rs` of all 13 crates, `gui/app/src/{lib,main}.rs`,
  `gui/native/src/lib.rs`, `gui/android/src/lib.rs`,
  `crates/sovera-extwasm/src/main.rs`, `crates/sovera-term/src/main.rs`;
  targeted reads in `gateway.rs`, `manager.rs`, `mount.rs`, `ops.rs`,
  `transfer.rs`, `grants.rs`, `registry.rs`, `registry_transport.rs`,
  `protocol.rs`, `wasm_client.rs`, `gui/app/src/preview.rs`,
  `gui/app/ui/app.slint` (theme global), `gui/native/src/android/jni.rs`.
- Docs: `docs/architecture.md`, `docs/roadmap.md`, `docs/design.md`,
  `docs/adr/README.md`, and ADR-0001 through ADR-0018 (all read).
- `Cargo.lock` was grepped for key resolutions only (zip, accesskit,
  sevenz-rust2); it was not line-audited. `.github/workflows/*.yml` was
  grepped only for the `cargo … --workspace --exclude …` and
  `cargo tree` patterns relevant to default-members safety (deep CI
  review is workstream 6).

## Method

Static review only: read / grep / git inspection. No `cargo build`,
`test`, `clippy` or `tree` was run, per constraints; every build- or
runtime-dependent claim in the docs is therefore treated as unverified
(see "Not verified"). Every `path:line` citation below was read at those
lines during this audit. Library-behaviour claims are phrased from
repository evidence (manifests, comments, CI command lines) rather than
from memory of Cargo semantics.

## Dependency graph as-built (normal dependencies, internal edges only)

```text
sovera-vfs                      (leaf; optional `saf`, desktop-only `trash`)
sovera-theme, sovera-hash, sovera-preview   (leaves, no internal deps)
sovera-core        -> sovera-vfs
sovera-search      -> sovera-vfs
sovera-a11y        -> sovera-vfs
sovera-testkit     -> sovera-vfs
sovera-archive     -> sovera-vfs
sovera-ext         -> sovera-core, sovera-vfs
sovera-extwasm     -> sovera-ext (default-features = false)
sovera-tui         -> sovera-core, sovera-ext, sovera-search, sovera-vfs
sovera-term (bin `sovera`) -> sovera-archive, sovera-core, sovera-ext,
                              sovera-hash, sovera-search, sovera-tui, sovera-vfs
gui/native         -> (android target only) sovera-a11y, sovera-vfs/saf
gui/app (sovera-gui) -> sovera-a11y, sovera-core, sovera-ext (default-features
                        = false), sovera-gui-native, sovera-preview,
                        sovera-theme, sovera-vfs
gui/android        -> sovera-gui, sovera-core, sovera-vfs/saf, sovera-a11y,
                      sovera-gui-native
```

The normal graph is acyclic. `sovera-core` correctly depends on no face,
no `sovera-ext` and no `sovera-archive` (the hook trait lives in core,
implemented by ext — ADR-0017 D1 honoured). Dev-dependency cycles exist
but are Cargo-legal (see Info I2).

## Findings

### Critical

None found within this workstream's scope.

### High

**H1 — Faces bypass the Layer-1 capability facade; the promised build-time
guard does not exist.** `docs/architecture.md:65` claims faces reach data
only through capability-checked `sovera-core` entry points, that there is
"no other route to a backend", and that a build-time test fails if a face
links a backend directly. As-built:

- `crates/sovera-term` imports `LocalBackend` directly
  (`crates/sovera-term/src/lib.rs:22`) and constructs it in seven command
  paths (`run_tree` at `lib.rs:417`, plus `lib.rs:466,556,631,688,1034,1111`),
  while only `run_ls` uses `Session::open` (`lib.rs:142`). The same binary
  is therefore facade-aware for `ls` and concrete-backend for
  tree/stat/du/find/grep/hash/verify.
- `crates/sovera-tui` re-implements directory listing with raw
  `std::fs::read_dir(std::path::Path::new(path.as_str()))`
  (`crates/sovera-tui/src/engine.rs:29-31`), duplicating `LocalBackend`
  logic and treating any `VfsPath` URI string as an OS path.
- `gui/app` previews via `preview_for_row`, which joins an OS `Path` and
  calls `sovera_preview::preview_for`
  (`gui/app/src/preview.rs:50-52`), whose implementation performs
  `std::fs::metadata`/`read_head` on that path
  (`crates/sovera-preview/src/lib.rs:53-69`) — bypassing `Session`, the
  mount table and any grant check, and silently degrading to `Unknown`
  for SAF/archive roots. The VFS-friendly `preview_for_bytes`
  (`lib.rs:87`) exists but the GUI does not use it.
- `sovera archive list|extract` mounts via a fresh
  `ArchiveRegistry::new()` in the face and walks the backend directly
  (`crates/sovera-term/src/archive.rs:21-22,71-77`), instead of the core
  `MountTable`/`Session::with_mounts` seam built for exactly this.
- No build-time/link test enforcing the rule was found in any Rust source
  or in CI command lines (searched for backend-link/`cargo tree` checks;
  the only hits are the architecture document itself and a doc comment in
  `crates/sovera-core/src/lib.rs:8`).

*Impact:* the universal-VFS and capability stories hold only where faces
happen to use `Session`. Non-local roots (SAF, archive) are silently
misinterpreted as OS paths in the TUI/GUI listing and preview paths.
Security workstream 4 should assess exploitability; architecturally this
is the central documented invariant failing as-built.

**H2 — Universal VFS is read-only-generic; all writes remain local-only and
mounts are unwired in production faces.** Only `Session::list` is
backend-agnostic (`crates/sovera-core/src/lib.rs:166-172`).
`OpsEngine` "owns a `LocalBackend`; it does not use the backend injected
into a `Session`" (`crates/sovera-core/src/ops.rs:40-46`, field at
`ops.rs:255`), and `TransferManager` likewise
(`crates/sovera-core/src/transfer.rs:23-29`, `backend: Arc<LocalBackend>`
at `transfer.rs:71`, constructed at `transfer.rs:100`). Non-local operands
are rejected up front and fail-closed — good — but ADR-0016 itself lists
"making `ops.rs`/`transfer.rs` backend-generic" as out of scope
(`docs/adr/ADR-0016-android-m4-architecture.md:113`), while
`docs/architecture.md:41-45` and the roadmap present universal operations
across local/archive/remote/cloud as the current shape. The `MountTable`
seam that should carry non-local backends into faces has no production
wiring: `Session::with_mounts` is exercised only in tests, and
`CapabilityGateway::set_mounts` (`crates/sovera-ext/src/gateway.rs:484-489`)
has no caller in term/tui/gui, so WASM guest→host filesystem callbacks
fail with "no mount table configured" (`gateway.rs:563`) in shipped
faces. The code documents all of this honestly; the architecture and
roadmap documents do not.

**H3 — Extension execution is library-complete but face-unwired: no shipped
binary can run a Lua, JS or WASM extension.** The hosts exist and are
tested as libraries (`LuaHost`, `JsHost`, `WasmClient` in
`crates/sovera-ext`), but no production code constructs them: searches for
`LuaHost::new`, `JsHost::new` and `WasmClient::with_handler` across
`sovera-term`, `sovera-tui`, `gui/*` and `sovera-ext/src/manager.rs`
return nothing, and `ExtensionManager`'s public surface is lifecycle-only
(install/update/list/enable/remove/grants/registry, `manager.rs:150-506`)
with no invoke entry point. Concretely:

- The CLI has no invoke subcommand: `ExtAction` is
  list/info/install/disable/enable/remove/update/registry/install-registry
  (`crates/sovera-term/src/main.rs:314-436`, dispatched at
  `main.rs:591-629`).
- The registered operation hook is an empty pass-through:
  `impl OpHook for ExtensionHooks {}` (`crates/sovera-ext/src/manager.rs:653`),
  documented as "behaviour-neutral by construction" (`manager.rs:636-640`),
  yet registered by both faces (`crates/sovera-term/src/lib.rs:842`,
  `crates/sovera-tui/src/lib.rs:135-137`).
- The GUI builds `sovera-ext` with `default-features = false`
  (`gui/app/Cargo.toml:26`), so its JS tier returns `TierNotImplemented`
  (`crates/sovera-ext/src/lib.rs:26-31`), and its manager wiring only
  applies enable/disable/remove (`gui/app/src/lib.rs:419-421`) — matching
  ADR-0017 D5's manager-only face scope, but not ADR-0018's "desktop faces
  get JS" decision (`docs/adr/ADR-0018-m6-hardening.md` D1B), because one
  shared `gui/app` crate serves both desktop and Android.
- Palette commands an extension registers live in a host that no face
  constructs (`crates/sovera-ext/src/gateway.rs:315-318`), so extension
  palette entries are unreachable in the shipped GUI/TUI/CLI.

Roadmap M5/M6 completion language (`docs/roadmap.md:3,18-19`) should not
be read as "extensions run in the product". ADR-0017 D5 scoped faces to
the manager; the gap is between that scope and ADR-0003's three-tier
host-API promise.

### Medium

**M1 — `docs/architecture.md` describes M0, not the as-built system.** The
document says so itself (`docs/architecture.md:5`, "at M0") but is linked
as the current architecture. Specific drift, each verified against code:

- Crate table (`architecture.md:11-23`) omits `sovera-archive`,
  `sovera-hash`, `sovera-preview`, `sovera-tui` and `gui/android`
  entirely, and describes `sovera-term` as containing the ratatui TUI
  (the TUI is the separate `sovera-tui` library;
  `crates/sovera-term/Cargo.toml:26`).
- `sovera-core` is credited with "panes, tabs, selection … task scheduler
  … frecency" (`architecture.md:13`); `Session` in fact holds only
  root/backend/mounts (`crates/sovera-core/src/lib.rs:94-98`) and its own
  docs still say "Later milestones add panes, tabs" (`lib.rs:87-89`). No
  scheduler/frecency exists in core (grep-verified).
- `sovera-vfs` is credited with "directory caches, watcher fan-out"
  (`architecture.md:14`); as-built there is no watch method at all — only
  a `WatchLevel` capability flag (`crates/sovera-vfs/src/lib.rs:132-133`,
  `entry.rs:78`). Likewise `sovera-search`'s "optional index"
  (`architecture.md:15`) does not exist.
- The trait snippet (`architecture.md:75-89`) does not match the real
  trait (`crates/sovera-vfs/src/lib.rs:128-197`): there is no `Metadata`
  type (metadata returns `Entry`, `lib.rs:145`), no `OpenMode`/`open`
  (instead `open_read`/`open_write`, `lib.rs:185-196`), no `watch()`,
  and copying is `copy_file` returning bytes (`lib.rs:175-180`).
- `sovera-theme` is credited with "loader, validation, hot-swap
  broadcast" (`architecture.md:18`) and `sovera-ext` with a "native
  loader and ABI" (`architecture.md:16`); neither exists (see M5 and the
  native refuse-load stub at `crates/sovera-ext/src/manager.rs:511-514`).

**M2 — `gui/native` is documented as a full platform layer; as-built it is
dialogs + hotkeys + the Android bridge, with no feature flag.**
`docs/architecture.md:116-126` promises per-platform modules (Windows
`windows` crate/muda/taskbar/toasts/jump lists, macOS `objc2`, Linux
portals/notifications, Android share/SAF, iOS `objc2`) behind a
"feature-gated leaf crate with zero core dependencies". As-built:
`gui/native/src/lib.rs:6-9` itself states menus/tray/taskbar/share "remain
planned"; the crate exposes only file dialogs and global hotkeys
(`lib.rs:77-79,141-146`) over one cross-platform `desktop.rs` plus
`fallback.rs` (`lib.rs:37-45`) and the Android bridge. Its manifest has
no `[features]` section at all (`gui/native/Cargo.toml:1-39`) — gating is
purely target-`cfg` (`Cargo.toml:19-39`) — contradicting the
"feature-gated" claims in `architecture.md:116`, ADR-0009 and ADR-0012.
It is also no longer dependency-free on Android (target-scoped
`sovera-a11y`/`sovera-vfs` at `gui/native/Cargo.toml:34-39`), though the
 narrower "zero *core* dependencies" wording happens to remain true.

**M3 — ADR-0017's archive decisions have been superseded in code without an
ADR amendment, and two opt-in features are never opted into.**

- D3 pinned `zip = "2"` (locked 2.6.1, defer 9.9.0) and `sevenz-rust`
  0.6.1 (`docs/adr/ADR-0017-m5-archives-extensions.md:75-82`). As-built,
  the workspace pins `zip = "9"` with bzip2/lzma/xz codecs and
  `sevenz-rust2 = "0.27"` (`Cargo.toml:76-89`), lockfile-resolved to zip
  9.9.0 / sevenz-rust2 0.27.0. The RUSTSEC rationale is recorded only in
  the `Cargo.toml:76-81` comment; ADR-0017 was never amended.
- RAR reading is behind the opt-in `rar` feature
  (`crates/sovera-archive/Cargo.toml:14-19`, unconditional in no shipped
  face): no manifest in the workspace enables it (grep-verified), so the
  shipped `sovera` binary cannot read RAR despite ADR-0017 D3's format
  table. Only a dedicated CI job exercises it (workstream 6 to confirm).
- ADR-0017 D7 asked for a committed tiny `sample.rar`
  (`ADR-0017…:124`); no such file is tracked. The tests instead
  synthesise RAR4 bytes by hand, a deviation acknowledged only in the
  test comment (`crates/sovera-archive/src/rar_backend.rs:157-162`).
- `sovera-preview`'s `pdf` feature declares `pdfium-render`
  (`crates/sovera-preview/Cargo.toml:20-26`) but no source file references
  the crate — the module docs state PDF is descriptor-only with
  `pages: 0` and the feature "merely declares" the dependency
  (`crates/sovera-preview/src/lib.rs:20-22`; grep-verified no
  `pdfium` code reference). Enabling the feature builds a native
  dependency for nothing; no face enables `pdf` or `archives` in any case
  (`gui/app/Cargo.toml:28` uses `sovera-preview` with default features).

**M4 — "Portable default-members" overstates what a default local build
contains; GUI/Android safety rests on CI discipline, not the workspace.**
`Cargo.toml:21-39` excludes `gui/*` from default-members, which protects
bare default invocations — but the default set itself includes
`sovera-extwasm` (`Cargo.toml:30`, wasmtime JIT,
`crates/sovera-extwasm/Cargo.toml:21-24`), `sovera-archive`
(`Cargo.toml:27`, unconditional C codecs bzip2/xz2/zstd at
`crates/sovera-archive/Cargo.toml:23-34` and `Cargo.toml:82-89`),
`sovera-ext` with default vendored Lua + QuickJS + rustls-ureq
(`crates/sovera-ext/Cargo.toml:9-13,24-31`), and bundled SQLite via core
(`Cargo.toml:62`). ADR-0017 D7 said the core CI matrix "excludes
`sovera-extwasm` like the GUI crates"; the workspace default-members list
does the opposite. For the GUI side, safety is real but procedural: CI
runs `--workspace --exclude sovera-gui --exclude sovera-gui-native
--exclude sovera-gui-android --exclude sovera-extwasm`
(`.github/workflows/ci.yml:75-87`, grep-verified), i.e. the exclusion is
enforced by every invocation remembering `--exclude`, which the
workspace comment at `Cargo.toml:21-24` partially acknowledges. Whether
feature unification can leak `mlua`/`rquickjs`/`ureq` into the Android
cdylib in a combined invocation could not be checked statically (see
"Not verified"); ADR-0018 D4 already promises `cargo tree` assertions
for exactly this, which workstream 5/6 should confirm exist.

**M5 — The theme system is a three-token stub, duplicated in three places.**
`sovera-theme` defines three colour fields (`bg_primary`, `fg_primary`,
`accent_primary`, `crates/sovera-theme/src/lib.rs:16-23`) and exactly
three bundled themes (`lib.rs:41-71`) — no loader, validation or hot-swap
(contrast that `docs/architecture.md:18`). The design token set in
`docs/design.md:27-40` (pane/row/border/focus/font/row-height tokens) lives
instead as hardcoded defaults in the Slint global
(`gui/app/ui/app.slint:33-65`, where only the first three tokens are
mirrored from `ThemeTokens`), and the same three hex triples are
duplicated a third time in `gui/app/src/preview.rs:24-44` — whose own
comment admits `bundled()` returns the same values but the GUI "still
supplies them here" (`preview.rs:18-23`, including a literally duplicated
doc sentence at lines 18-20). Roadmap 1.0 criteria require "at least
eight bundled themes" (`docs/roadmap.md:48`); three exist. Values are
currently consistent across the copies (verified), but the single-source
-of-truth the crate exists to provide is not actually used by the GUI
(`bundled()` has no production caller outside tests).

**M6 — Process topology and `doctor` as documented ≠ as built.**
`docs/architecture.md:33-57` draws GUI, TUI and CLI co-resident in one
main process behind one facade. As-built the desktop GUI is a separate
binary (`sovera-gui`, `gui/app/Cargo.toml:2`, entry
`gui/app/src/main.rs:10-14`) from the multi-call `sovera`
(`crates/sovera-term/Cargo.toml:10-12`); ADR-0002's own scope is the
CLI+TUI binary, so the diagram conflates alternative faces with
co-resident components. Related smaller divergences: ADR-0002 promises a
`sov` alias (`docs/adr/ADR-0002-single-multicall-binary.md:15`) — no
alias was found in the term manifest or binary definition; it promises
compile-time feature-gated CLI paths and lazy TUI loading
(`ADR-0002…:21`) — `crates/sovera-term/Cargo.toml:14-26` has no features
and statically links `sovera-tui`; and `sovera doctor` is documented as
reporting the Slint renderer (`architecture.md:103`) and unavailable
native bridges (`architecture.md:126`), but as-built it reports only
companion availability and version
(`crates/sovera-term/src/ext.rs:966-977,1019-1032`).

### Low

**L1 — Capability consent UX diverges from ADR-0005's model.** The
architecture promises CLI/TUI Layer-2 enforcement "with explicit
`--scope` overrides" (`docs/architecture.md:69`); no `--scope` flag exists
in term/tui (grep-verified). Consent as-built is blanket: install prints
capabilities then grants every scoped capability, with `--yes-grant-all`
as the scripted consent flag (`crates/sovera-term/src/main.rs:334-354`).
Audit is best-effort by design — failures are discarded with
`let _ = self.store.append_audit(...)`
(`crates/sovera-ext/src/gateway.rs:411-416`,
`crates/sovera-ext/src/manager.rs:626-628`) — against ADR-0005's "records
every grant change, denial, mutation". The gateway *check order* itself
(enabled → manifest → per-subject grant) is correct and matches
ADR-0017/0018 (`gateway.rs:430-478`); this finding is about consent
granularity and audit fail-openness. Security workstream 4 may rate the
audit point higher.

**L2 — Wide-open public APIs and god-crate tendencies.** `sovera-core`
(`lib.rs:42-48`), `sovera-ext` (`lib.rs:39-48`) and `sovera-archive`
(`lib.rs:38-47`) export every internal module publicly — internal
structure (e.g. archive's per-format `FormatDriver` backends, ADR-0017
D1) is therefore part of the de-facto API. `sovera-term` is a
4,453-line composition root (`lib.rs` 1,680 + `ext.rs` 1,650 + `main.rs`
739 + `archive.rs` 384 lines; wildcard counts from `wc -l` during audit)
mixing CLI parsing, all command implementations, the extension-manager
face and the archive face. `sovera-a11y` is a single 1,066-line module
carrying two overlapping row-ID schemes (canonical `3 + index` vs legacy
`2 + index`, `crates/sovera-a11y/src/lib.rs:40-48,127-149`) where callers
must know which tree flavour produced an ID — honestly documented, but
an API hazard. `sovera-tui/src/lib.rs` alone is 1,562 lines.

**L3 — The WASM companion depends on the whole host crate for wire types.**
`sovera-extwasm` depends on `sovera-ext` with `default-features = false`
(`crates/sovera-extwasm/Cargo.toml:13-15`) to share protocol types — but
feature-gating in `sovera-ext` removes only `lua`/`js`/`registry-http`
modules; `gateway`, `manager`, `registry`, `registry_transport`,
`protocol` and `wasm_client` still compile into the companion
(`crates/sovera-ext/src/lib.rs:39-48`). The split correctly keeps
wasmtime/mlua/QuickJS out of each other's binaries (ADR-0012's core
claim holds), but "thin companion" (ADR-0012) is only partially achieved;
a small `sovera-ext-protocol` crate would be the clean seam. Relatedly,
`sovera-tui` depends on `sovera-ext` *with defaults* (`Cargo.toml:19`
via path, no `default-features = false`), pulling Lua/QuickJS/rustls into
every TUI consumer for what is, as-built, only the `ExtStatus` type and
the no-op hooks (H3).

**L4 — Workspace dependency centralisation is inconsistent; exact pins are
duplicated.** Only six of thirteen internal crates appear in
`[workspace.dependencies]` (`Cargo.toml:91-98`: core, hash, preview,
search, tui, vfs), so manifests mix `workspace = true` and raw paths —
sometimes within one file (`crates/sovera-term/Cargo.toml:20-26` mixes
both styles; same in `gui/app/Cargo.toml:18-30`). External duplicates:
`zip = "9"` declared three times with three feature sets (workspace
`Cargo.toml:88`, `crates/sovera-ext/Cargo.toml:33`,
`crates/sovera-preview/Cargo.toml:21`); `accesskit = "=0.25.2"` pinned
exactly in three manifests (`crates/sovera-a11y/Cargo.toml:14`,
`gui/android/Cargo.toml:24`, `gui/native/Cargo.toml:35`); `slint = "1.19"`
declared per-crate (`gui/app/Cargo.toml:17`, `gui/android/Cargo.toml:21`)
while only `slint-build` is centralised (`Cargo.toml:67`). The pins are
currently consistent (Cargo.lock resolves single versions of zip 9.9.0
and accesskit 0.25.2), but drift requires editing three files in
lockstep — the AccessKit pin in particular is version-bound by design
(`crates/sovera-a11y/Cargo.toml:12-14`).

**L5 — Stale comments and index contradict the code they sit in.**
(a) `gui/app/Cargo.toml:20-25` claims `sovera-ext` "ships no feature gates
yet (mlua is an unconditional dependency … also reaches the Android
build)"; as-built ext has `lua`/`js`/`registry-http` features
(`crates/sovera-ext/Cargo.toml:9-13`) and the GUI dep is
`default-features = false`. (b) `crates/sovera-ext/src/manager.rs:66-68`
documents the registry pubkey as zeroed/unconfigured; as-built the
production key is pinned non-zero and live
(`crates/sovera-ext/src/registry.rs:35-44`, test
`production_pubkey_is_pinned_and_active` at `registry.rs:443-455`).
(c) ADR-0016's header says "Accepted (implemented…)"
(`ADR-0016…:3`) while its own amendment says "This ADR remains
**Proposed** until the implementation is verified" (`ADR-0016…:111`).
(d) `docs/adr/README.md:7-25` indexes only ADR-0001–0015; ADR-0016,
0017 and 0018 have no index rows.

**L6 — Unsafe-code lint coverage and site-counting drift (posture itself
is good).** The architecture claims `gui/app` carries
`#![forbid(unsafe_code)]` (`docs/architecture.md:27`); as-built it is
`#![deny(unsafe_code)]` (`gui/app/src/lib.rs:10`), as are `sovera-vfs`
(`lib.rs:4`) and `gui/native` (`lib.rs:35`) — deny-vs-forbid is
meaningful (deny can be allowed locally; forbid cannot). The two binary
roots `crates/sovera-extwasm/src/main.rs` and
`crates/sovera-term/src/main.rs` carry no unsafe lint at all (grepped).
ADR-0016 D5 sanctioned three production unsafe sites; as-built there is
additionally a test-only `fcntl` site in SAF
(`crates/sovera-vfs/src/saf.rs:109-112`) and `gui/native` contains two
distinct unsafe blocks in `jni.rs` (`jni.rs:59` `JNIEnv::from_raw`,
`jni.rs:688` VM attach) plus the `InjectingAdapter` site
(`a11y.rs:199`), against `gui/native/src/lib.rs:31-33`'s "exactly two
localised sites" wording. Every production site does carry a `// SAFETY:`
comment (verified at `saf.rs:277,285`, `jni.rs:56`, `a11y.rs:178,222`) —
this is counting/lint drift, not unsafe misuse.

**L7 — Mount semantics are inconsistent at the seam.** Registering a
duplicate scheme errors (`crates/sovera-vfs/src/lib.rs:220-226`), but
`MountTable::mount_archive` silently replaces an existing archive mount
(`crates/sovera-core/src/mount.rs:104-106`). The mount table's fallback
backend serves *any* unmatched path, including unmounted archive OIDs
and unknown schemes (`mount.rs:134-147`) — documented as test-oriented
with a "production mounts should leave it unset" warning
(`mount.rs:37-41`), and no production caller of `with_default_backend`
was found (grep: tests only) — but the fail-open option sits in the
public API next to fail-closed defaults, and `Session::with_mounts`
additionally stores a `LocalBackend` fallback for unresolvable roots
(`crates/sovera-core/src/lib.rs:134-137`).

**L8 — Publish posture and install naming are inconsistent.**
`publish = false` is set on only nine manifests (a11y, archive, core,
hash, preview, search, testkit, theme, gui/android — grep-verified);
`sovera-ext`, `sovera-extwasm`, `sovera-term`, `sovera-tui`, `sovera-vfs`,
`gui/app` and `gui/native` default to publishable. ADR-0010 documents
`cargo install sovera` (`docs/adr/ADR-0010-store-free-distribution.md:24`)
but the CLI package is named `sovera-term` with binary `sovera`
(`crates/sovera-term/Cargo.toml:2,10-12`). `dist-workspace.toml:1-17`
still describes itself as an M0 intent-only skeleton ("No release
workflow is committed yet"), which the roadmap's release claims have
overtaken (release machinery itself is workstream 6's scope).

### Info

**I1 — iOS exists only as a platform string.** No iOS crate, cdylib or
entry point exists in the workspace; the sole code references are
`"ios"` returns in `gui/native/src/lib.rs:53-65`. This is consistent with
ADR-0014's optional/outcome position but contradicts its wording that
"the code stays in the workspace and CI" (`docs/adr/ADR-0014-ios-optional.md:11`).

**I2 — Dev-dependency cycles are legal but worth noting.** `sovera-vfs`
dev-depends on `sovera-testkit` while testkit normally depends on vfs
(`crates/sovera-vfs/Cargo.toml:29-32`, comment acknowledges the pattern);
`sovera-core` dev-depends on search+testkit
(`crates/sovera-core/Cargo.toml:26-27`), `sovera-ext` dev-depends on
archive+testkit (`crates/sovera-ext/Cargo.toml:37-38`), pulling archive
C codecs into ext test builds. The normal graph above is acyclic; no
normal-dependency cycle exists.

## ADR-by-ADR verdict (code vs claim)

| ADR | Verdict |
|---|---|
| 0001 Tauri | Correctly superseded; no tauri/webview deps in any manifest (grep-verified). |
| 0002 Multicall | Binary + TTY/pipe behaviour real (`main.rs:510-523` dispatch `525-639`); `sov` alias, feature-gating and lazy TUI absent (M6). |
| 0003 Extension tiers | Three tiers exist as libraries; native is a refuse-load stub (`manager.rs:511-514`) per ADR-0017/0018, not the signed-dylib loader described; no face executes any tier (H3). |
| 0004 GPL-3.0 | Workspace `license = "GPL-3.0-or-later"` (`Cargo.toml:45`), inherited by all crates; examples declare it too. |
| 0005 Capabilities | Gateway + per-subject grants + audit real (`gateway.rs:430-478`, `grants.rs:350-365`); Layer-1 facade claim fails in faces (H1); `--scope`/audit-everything diverge (L1). |
| 0006 Universal VFS | Trait + registry + conformance real (`vfs/lib.rs:128-197`, testkit); writes local-only, mounts unwired in faces (H2); `VfsPath::local`/`AsRef<Path>` (`path.rs:331-333`) soften the "Path never leaks" consequence claim. |
| 0007 ratatui | `ratatui = "0.30"` (`Cargo.toml:59`) — matches. |
| 0008 Svelte | Correctly superseded; no frontend toolchain deps in workspace. |
| 0009 Slint | Slint 1.19 pins real (`gui/app/Cargo.toml:17`, `gui/android/Cargo.toml:21`); native-integration promises largely unbuilt (M2); renderer tiers are Slint defaults, with no doctor reporting (M6). |
| 0010 Store-free | No store SDKs in manifests; install naming drift (L8); channels are workstream 6. |
| 0011 Positioning | Doc-only; roadmap now correctly claims four GA platforms (`docs/roadmap.md:5`). |
| 0012 Process arch. | Companion isolation real (lazy spawn/5 s kill/60 s idle/respawn documented and located at `wasm_client.rs:338-384`; exit-7 contract `extwasm/main.rs:18-21`); native layer and Lua-in-process claims diverge (M2, H3). |
| 0013 Mobile SR bridge | `sovera-a11y` canonical tree + `accesskit = "=0.25.2"` / `accesskit_android = "=0.9.1"` `embedded-dex` pins real (`gui/native/Cargo.toml:34-37`). TalkBack journeys unverifiable statically. |
| 0014 iOS optional | Outcome matches; "code stays in workspace" wording does not (I1). |
| 0015 Design direction | Light/Pro/high-contrast exist in Slint markup with F8 toggle (`app.slint:1019`, `gui/app/src/lib.rs:154`); token system stubbed (M5). |
| 0016 Android M4 | Module map largely honoured (`gui/android` cdylib-only-backend-feature `Cargo.toml:13-21`; SAF zero-JNI-types seam); status line self-contradicts (L5); ops backend-genericity explicitly deferred (`ADR-0016…:113`). |
| 0017 M5 archives/ext | Archive crate shape, guards (200k/100×/1 GiB at `crates/sovera-archive/src/guard.rs:28-34`), gateway and registry v0 real; zip/7z pins superseded silently, RAR/sample/PDF drift (M3); faces manager-only by its own D5 (H3). |
| 0018 M6 hardening | Per-subject grants + migration (`grants.rs:381-441`), protocol-v2 limits exactly as specified (16 MiB / 8 calls / 256 KiB, `protocol.rs:57-65`), https-only registry transport (`registry_transport.rs:185,220,248-252`), pinned pubkey — all verified in code. GUI-JS decision unrealisable in shared `gui/app` (H3). |

## Positive controls worth keeping

- **Acyclic normal graph with the right arrows.** Core never depends on
  faces/ext/archive; the hook trait lives in core and ext implements it;
  archive depends only on `sovera-vfs` (ADR-0017 D1 honoured,
  `crates/sovera-archive/Cargo.toml:27`); the mount table deliberately
  keeps core archive-free (`crates/sovera-core/src/mount.rs:17-21`).
- **Platform gating done properly where it matters.** SAF is
  double-gated `#[cfg(all(feature = "saf", unix))]`
  (`crates/sovera-vfs/src/lib.rs:67-68`) with the feature off by default
  (`crates/sovera-vfs/Cargo.toml:11-14`); `trash` is excluded on Android
  with the reason recorded (`Cargo.toml:21-25`);
  `rfd`/`global-hotkey` are `cfg(not(target_os = "android"))` and all
  Android deps are target-scoped (`gui/native/Cargo.toml:19-39`);
  `slint/backend-android-activity-06` is enabled in exactly one manifest
  (`gui/android/Cargo.toml:19-21`); `rar` and preview `pdf`/`archives`
  features are off by default.
- **Capability gateway implementation matches its ADR.** Check order,
  per-extension subjects with wildcard fallback, migration transaction
  and audit-on-deny/allow are all as ADR-0017/0018 specify
  (`gateway.rs:430-478`, `grants.rs:336-365,381-441`).
- **Registry security posture is as-built correct.** Non-zero pinned
  production Ed25519 key with an active-path test
  (`registry.rs:39-44,443-455`), verify-before-parse, https-only
  transport with downgrade refusal (`registry_transport.rs:248-252`).
- **Companion protocol discipline.** Length-framed JSON with hard caps
  (`protocol.rs:57-65`), lazy spawn, 5 s timeout-plus-kill, 60 s idle
  reaping and one respawn (`wasm_client.rs:10-19,338-384`), exit-7
  contract (`extwasm/main.rs:18-21`), and no `unsafe` module
  deserialisation on the guest path (rationale at
  `crates/sovera-extwasm/src/guest.rs:27-30`).
- **Unsafe confinement with receipts.** Eleven library roots carry
  `#![forbid(unsafe_code)]`, `contract.rs` joins them, and every
  production unsafe site found carries a `// SAFETY:` comment (L6 lists
  the counting drift only).
- **Honest local limitations in code.** The local-only ops/transfer
  limits (H2), the pass-through hooks (H3), the mount-table fallback
  warning (L7) and the preview PDF descriptor (M3) are all documented
  accurately where the code lives — the drift is in the architecture
  summaries above the code, not in the code comments.
- **Examples correctly outside the workspace** via empty `[workspace]`
  tables (`examples/extensions/git-status-column/Cargo.toml`,
  `.../image-converter/Cargo.toml`).

## Not verified

- **Any compilation outcome**, including: whether `mlua`/`rquickjs`/`ureq`
  can leak into the Android cdylib or the companion via Cargo feature
  unification in a combined invocation (the risk ADR-0018 D4's promised
  `cargo tree` assertions address); whether `sovera-extwasm` builds on
  every default-member target; binary-size budgets P-B1/P-B2/P-B3; and
  whether enabling preview's `pdf` feature actually links libpdfium
  (no source reference exists, but link inclusion needs a build).
- **All runtime behaviour**: companion kill/respawn timing, SAF fd
  lifetimes and grant persistence, archive repack crash-safety, TalkBack
  acceptance journeys, and every performance budget. Static review can
  confirm the mechanisms exist, not that they behave.
- **CI green claims** in the roadmap and ADR status lines (run IDs
  cited in ADR-0016/0017/0018 headers): not re-run under the
  no-local-builds constraint; cloud CI is the owner's intended route.
  Workstreams 5/6 own the CI/test-system evidence.
- **Cargo.lock beyond the grepped keys** (zip/accesskit/sevenz-rust2
  single-resolution confirmed; full lock audit out of scope here).
- **Packaging, signing, i18n completeness and budget-test gating** —
  other workstreams; `dist-workspace.toml` intent-only status noted at
  L8 only as an architecture-documentation observation.

## Top-10 prioritised remediation

1. **Close the facade bypass (H1).** Route TUI listing through
   `Session`/mount table (delete `std::fs::read_dir` in
   `sovera-tui/src/engine.rs:29-31`), route GUI preview through
   `preview_for_bytes` fed by a backend read, route term's
   tree/stat/du/find/grep/hash/verify through `Session::with_mounts`,
   and implement the promised build-time check (a `cargo tree -i
   sovera-vfs` assertion or equivalent in CI) — then make
   `docs/architecture.md:65` true. *Effort: M.*
2. **Decide the universal-writes story (H2).** Either make
   `OpsEngine`/`TransferManager` take `Arc<dyn VfsBackend>` resolvers
   (the large, correct fix), or amend architecture/roadmap to state
   plainly that 1.0 writes are local-only with typed rejection, and wire
   one production `MountTable` through CLI/TUI/GUI + `set_mounts` so
   archive/SAF *reads* work identically in every face. *Effort: L (full
   fix) / S–M (honest scope + read wiring).*
3. **Wire extension execution, or re-scope the claim (H3).** Construct
   `LuaHost`/`JsHost`/`WasmClient::with_handler` in at least the CLI and
   TUI, add an invoke path (CLI subcommand and/or palette dispatch),
   give `gui/app` forwarded `lua`/`js` features so desktop and Android
   can differ, and either implement `ExtensionHooks` policy or stop
   registering the empty impl. If execution is post-1.0, say so in the
   roadmap instead of M5/M6-complete language. *Effort: M–L.*
4. **Rewrite `docs/architecture.md` to as-built (M1, M6).** Current
   crate table (including archive/hash/preview/tui/android), the actual
   `VfsBackend` trait, GUI as a separate binary, `doctor`'s real fields
   — and add ADR-0016/0017/0018 rows to `docs/adr/README.md`. *Effort: S.*
5. **Amend ADR-0017 D3 (M3).** Record the zip 9.9 / sevenz-rust2
   migration with its RUSTSEC rationale (lifted from the
   `Cargo.toml:76-81` comment), the synthesised-RAR-fixture deviation,
   and the RAR feature's shipped status. *Effort: S.*
6. **Make RAR and preview-PDF honest (M3).** Either enable `rar` in the
   desktop faces behind their feature (never Android/portable defaults)
   or remove RAR from shipped-format claims; either implement PDF
   rendering in preview or delete the dead `pdf` feature/dependency.
   *Effort: S.*
7. **Tighten default-members (M4).** Move `sovera-extwasm` out of
   default-members (or target-gate it), document the C-codec cost of the
   archive default, and add the `cargo tree` absence assertions ADR-0018
   D4 promises for companion/Android builds. *Effort: S.*
8. **Single-source the theme (M5).** Have the GUI consume
   `sovera_theme::bundled()` (delete the `preview.rs` duplicate), grow
   `ThemeTokens` to the `docs/design.md` set or amend design/roadmap
   (3 themes vs the required 8), and derive the Slint-global rest from
   the same source. *Effort: M.*
9. **Align the capability UX with ADR-0005 (L1).** Add granular
   per-scope consent (`--scope`-style selection) to the CLI install
   flow, and make audit-append failures fail-closed (or at least
   surfaced) for grant/deny events instead of `let _ =`. *Effort: S–M;
   coordinate with workstream 4.*
10. **Workspace hygiene sweep (L2–L8).** Centralise the duplicated
    `zip`/`accesskit`/`slint` pins in `[workspace.dependencies]`;
    complete the `publish = false` set and fix the `cargo install`
    naming; add `#![forbid(unsafe_code)]` to the extwasm/term binary
    roots; fix the stale comments (`gui/app/Cargo.toml:20-25`,
    `manager.rs:66`, ADR-0016 status); shrink the term/a11y god modules
    opportunistically. *Effort: S–M in slices.*

