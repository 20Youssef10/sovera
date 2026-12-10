# ADR-0017: M5 archives and extensions

Status: Accepted (owner decisions final, 2026-12) | Extends ADR-0003/0005/0006/0012 | Baseline: M0–M4 done, CI run 48200610360 green (15 jobs)
> **Superseded in part:** D3's codec pins (zip 2.x, sevenz-rust) are superseded by [ADR-0019](ADR-0019-archive-codec-pins.md) (zip 9.x, sevenz-rust2; RUSTSEC rationale recorded there). All other decisions in this ADR stand. This banner is the only in-place change, per the ADR-0001/ADR-0008 precedent in [README.md](README.md).

## Context and public M5 scope

Verified: `VfsBackend` + `BackendRegistry` exist; `VfsPath` accepts only `sovera://local`/`sovera://saf`; `Session::with_backend` exists but `OpsEngine`/`TransferManager` are `LocalBackend`-only. `Store` (hash-chained `append_audit(action, detail)`) and `GrantStore` (`check`/`grant`/`revoke`/`list`, capability+scope keyed) have zero production callers. `sovera-ext` = manifest parse only; `sovera-extwasm` = scaffold, exit 7; `sovera-preview` has opt-in `zip = "2"` (names only, unused). No event bus. Constraints: CI-only builds; portable core jobs free of heavy/native deps (wasmtime only in companion; Slint/Android excluded as today); GPL-3; store-free.

| Area | In M5 | Out |
|---|---|---|
| Archives | zip read (zip64) + create/append; tar + gz/xz/zst/bz2 read/create/append; 7z read+create; rar, iso read-only; nested ≤3 | Encrypted archives; SAF/Android mounts |
| Extensions | Lua loader; WASM via companion; JS/native refuse-load stubs; signed registry v0 | Full JS/native loaders; live registry; key custody |
| Faces | Manager in CLI/TUI/GUI; Android list/disable/remove | Android install/update |

**ADR-0003 amendment (this ADR only; ADR-0003 file unchanged):** "all three loaders from M5" is superseded for M5 by owner decision — JS/native parse manifests and refuse load (stable errors below); full loaders post-M5. Three-tier model and one host API unchanged.

## D1 — Module map

New crate `crates/sovera-archive/` (depends only on `sovera-vfs`), **not** a `sovera-vfs` module: vfs is the contract crate all faces link; codec/`unrar_sys` deps there would pollute portable jobs (the leak the `saf` feature avoids). vfs gains only scheme surface in `crates/sovera-vfs/src/path.rs`: `VfsPath::archive(oid, inner)`, `archive_parts()`, scheme `"archive"`.

- `sovera-archive/src/{lib,backend,index,mount,guard,write}.rs` — `ArchiveBackend: VfsBackend`; `ArchiveIndex`/`ArchiveEntry{inner,kind,size,modified,codec}`; `ArchiveRegistry::mount/resolve`, `ArchiveMount`; `Limits`, `CountingReader`; journaled `PendingWrite`.
- `sovera-archive/src/{zip,tar,sevenz,rar,iso}_backend.rs` — per-format drivers behind internal `FormatDriver`; rar is the sole `unsafe` (FFI) boundary, feature-gated.
- `sovera-core/src/hooks.rs` — `OpHook`, `HookDecision::{Allow,Deny}`, `OpContext` (D4). `sovera-core/src/mount.rs` — `MountTable{backends: BackendRegistry, archives: ArchiveRegistry}`, `Session::with_mounts` (`open`/`with_backend` unchanged).
- `sovera-ext/src/{protocol,gateway,lua,wasm_client,registry,manager}.rs` — wire types; `CapabilityGateway`; `LuaHost`; `WasmClient`; `RegistryIndex`/`verify_index`/`install`; `ExtensionManager`/`ExtStatus`/`ExtError`. `sovera-ext` now depends on `sovera-core`+`sovera-vfs` (acyclic: core never depends on ext — the hook trait lives in core). `ExtensionTier` gains `Js` (serde `"js"`).
- `sovera-extwasm/src/{main,protocol,guest}.rs` — companion binary; `guest.rs` owns wasmtime. Shared `protocol.rs` types live in `sovera-ext` (companion uses `default-features = false`, so no mlua/wasmtime leaks into core).

## D2 — Data flows

Archive mount (index-on-open, off-runtime):

```text
MountTable::mount_archive(locator) -> ArchiveRegistry::mount
  -> source via underlying open_read (local: std File; SAF/non-seekable: Unsupported at M5)
  -> spawn_blocking(index_archive) -> ArchiveIndex; register ArchiveBackend ("archive")
  -> sovera://archive/<oid>/a/b.txt, oid = sha256(parent_oid ‖ inner)[:32 hex], depth ≤ 3
     (deeper: ArchiveError::DepthExceeded)
Writes: open_write -> PendingWrite temp beside source; finish -> build new archive temp,
copy untouched entries, fsync file+dir, rename-swap, rebuild index. Crash: old archive
intact or orphan *.sovera-tmp-* cleaned at next mount. BackendCaps{random_write:false,
atomic_rename:false, symlink:false, watch:None}; read-only formats: entries read_only:true.
Zip reads by index offset; compressed tar re-scans per open_read (documented O(n)).
```

Lua through the gateway (only authority path; Lua never touches disk):

```text
sovera.fs.read(p) -> LuaHost: enabled? manifest FsRead scope matches p (scope_matches)?
  -> CapabilityGateway::check: GrantStore::check(FsRead, p)?  (all must pass; deny default)
  -> backend read capped at 16 MiB -> append_audit("ext.invoke", "<id> fs.read <p> allow|deny")
Deny at any step: ExtError::NotGranted + audit("ext.deny", ...).
```

WASM main → companion (invoke-only at M5; no guest→host callbacks):

```text
WasmClient::call("invoke", {ext_id, wasm_path, payload})
  frame = u32-LE length + JSON (protocol::Request/Response{id,ok,result,error})
  -> guest.rs: wasmtime epoch deadline 5s; WASI stdin=payload JSON, stdout=result JSON
  -> host tokio timeout 5s: expiry -> child.kill() (hard backstop), ExtError::Timeout
  idle kill 60s; one respawn on CompanionExited. Exit 7 contract preserved.
```

Registry install (v0 = static signed `index.json`):

```text
Ed25519 verify over EXACT index bytes vs pinned pubkey
  -> sha256(package) == RegistryEntry::sha256
  -> package sovera.toml id/version/capabilities == index entry (exact, else refuse)
  -> extract <ext-root>/<id>/ -> GrantPrompt{id, capabilities} to face
  -> confirmed: GrantStore::grant per scope; audit("ext.install", ...)
```

## D3 — Archive formats

**Zip: pin 2.x, defer 9.9.0.** Preview uses only `ZipArchive::new(Cursor)` names; upgrading both consumers mid-milestone is churn without gain. One workspace dep, locked 2.6.1: `zip = { version = "2", default-features = false, features = ["deflate","bzip2","zstd","lzma","time"] }` (spelling verified against 2.6.x in CI). Zip64 read always; create sets large-file per entry; write codecs store/deflate/zstd. Reversal: fix only in zip ≥4 or 2.x yanked → migrate preview+archive together.

| Format | Driver | Read / Write | Notes |
|---|---|---|---|
| tar (+gz/xz/zst/bz2) | `tar` 0.4; `flate2`(rust), `xz2`, `zstd`, `bzip2` | ✓ / ✓ repack | Sequential index-on-open records offsets |
| 7z | `sevenz-rust` 0.6.1, `compress` only | ✓ / ✓ LZMA2 | Verified Dec 2026: still latest (2024-07, stale); optional `bzip2` feature pins `bzip2 ^0.4.4` — stays **off**, bzip2-codec 7z → clear codec `Unsupported`. No AES. Reversal: upstream/fork lifts pin |
| rar | `unrar` 0.5.8 (2025-02, maintained) via `unrar_sys`, feature `rar` | ✓ / ✗ writes `Unsupported` | Only native build; off by default (never in portable/Android jobs). UnRAR licence permits decompression; review before release packaging. Reversal: per-target build failure → drop feature |
| iso | No viable crate (`iso9660` 0.1.1 self-describes "Incomplete"): own minimal reader — Primary Volume Descriptor, directory records/extents, Rock Ridge `NM`; Joliet ignored | ✓ / ✗ `Unsupported` | Reversal: corpus beyond subset, or maintained crate appears |

**Guards** (`guard::Limits`, mount fails on breach): reject absolute/`..`/drive/NUL/traversal entries (`UnsafeEntry`); symlinks surface as `EntryKind::Symlink`, never followed/materialised; bomb: refuse if uncompressed >100× compressed *and* >1 GiB, ≤200k entries, every read counted via `CountingReader` (size mismatch = error); duplicate names: last wins, noted in `ArchiveMount::warnings`. Encrypted entries (zip AES, 7z AES, password rar) → `Unsupported`.

## D4 — Host API v0, hooks, lifecycle

Manifest unchanged (plus `Js` tier). `CapabilityGateway` is sole enforcement for both tiers: enabled → manifest scope matches (`scope_matches`) → `GrantStore::check`, mapping ext `FsRead/FsWrite/NetFetch` to core caps; `UiPalette` needs manifest+enabled only (no core counterpart).

| Host call | Authority |
|---|---|
| `fs.list`, `fs.read` (≤16 MiB) | FsRead scope + grant |
| `fs.write`, `fs.mkdir` | FsWrite scope + grant |
| `ui.palette.register/list` | UiPalette declared |
| `net.fetch(url)` GET ≤16 MiB | NetFetch scope + grant; **default deny** |
| `log(msg)` | Always; audited |

Lua (`mlua` 0.12, vendored 5.4): `Lua::new_with` StdLib minus IO/OS/PACKAGE/DEBUG, those globals stripped, `set_memory_limit(64 MiB)`, instruction budget via `set_hook(every_instruction)` → 10M + cancellation flag (no portable interrupt in 5.4; gateway calls bounded by caps). Guest ABI (WASM): WASI stdin/stdout JSON — one ABI for Rust and Javy guests. Disable = instant revoke: enabled-set flip (gateway checks first), Lua cancel flag, in-flight WASM call cancelled, `audit("ext.disable")`. Update: unchanged scopes keep grants; new/widened scopes deny until face re-grants (`ExtStatus::needs_regrant`); removed scopes deny by intersection. Audits: `ext.{install,load,invoke,deny,enable,disable,remove,update,log}`, detail `"<id> <cap/scope> <outcome>"` via `GrantStore::store().append_audit`. Stubs: tier `Js`/`Native` load → `ExtError::TierNotImplemented`, message `extension tier '<t>' is not available in this build` (CLI exit 5). TS is authoring-only (`.ts` → JS → Javy → wasm); no JS runtime in host.

**Core hooks** (`hooks.rs`, no event bus): `trait OpHook { before_op, after_op, before_transfer } -> HookDecision`. `OpsEngine::execute` (per `Op`) and `TransferManager::copy_many` (per file) call hooks when set via `set_hooks` (default empty; LocalBackend-only rejection preserved without resolver). Budget **500 ms** (`spawn_blocking` + timeout): `before_*` timeout/`Deny` aborts fail-closed; `after_*` timeout swallowed into `OpJournal::hook_warnings`. `sovera-ext` registers `ExtensionHooks(Arc<ExtensionManager>)`.

## D5 — Faces (manager over `ExtStatus{id,name,version,tier,enabled,needs_regrant,capabilities}`)

- CLI (`crates/sovera-term/src/lib.rs`): `sovera ext list|info|install|disable|enable|remove|update`, JSON `schema_version:1`; `NotGranted`/signature/hash → exit 4, `TierNotImplemented`/companion → 5.
- TUI (`crates/sovera-tui/src/{state,render}.rs`): extensions panel, list + enable/disable keys only.
- GUI (`gui/app/src/{lib,state}.rs`): `GuiSnapshot::extensions: Vec<ExtView>` (value-free), `GuiAction::{OpenExtensions,DisableExtension,EnableExtension,RemoveExtension}`, one Slint panel (ADR-0015), labelled.
- Android: M4 pattern (headless `GuiApp`+snapshot, no new JNI) — list/disable/remove only; no install, no archive mounts.

## D6 — Examples (`examples/extensions/<name>/`, outside workspace)

| Example | Tier | CI |
|---|---|---|
| `git-status-column` — palette command, scoped `fs.read` | Rust-WASM (`wasm32-wasip1`) | Build+invoke, companion job |
| `image-converter` — scoped png↔jpeg `fs.read`+`fs.write` | Rust-WASM | Build+invoke, companion job* |
| `webdav-url-copier` — `net.fetch` PUT, deny-without-grant asserted | TS→Javy→WASM | PDK build+invoke, companion job |
| `lua-bulk-tagger` — scoped sidecar writes | Lua | E2E, core job |
| `lua-rename-planner` — read-only dry-run plan | Lua | E2E, core job |
| `lua-archive-lister` — reads `sovera://archive/**` | Lua | E2E, core job (in-test zip) |

\*If `image` fails under `wasm32-wasip1`, degrade to documented prebuilt fixture wasm; Rust-WASM still exercised by `git-status-column`. TS PDK at `examples/extensions/pdk-ts/`: `sovera.d.ts` + `build.mjs` (esbuild → pinned Javy).

## D7 — Testability and CI

Core matrix (5 OSes) adds `-p sovera-archive -p sovera-ext` (archives generated in-test, incl. `sovera-testkit` ISO builder; one committed tiny `sample.rar` — no Rust rar encoder exists — provenance documented) and excludes `sovera-extwasm` like the GUI crates. New `extwasm` job (ubuntu + windows smoke): builds companion (wasmtime 51, `default-features=false`, minimal features) + Rust examples; epoch-timeout, hard-kill <6 s, idle-kill, respawn tests; pinned-Javy TS build. New `archives-rar` job: `--features rar` only. `smoke` gains CLI `ext` JSON assertions; `android-ui` gains list/disable/remove snapshot checks. Feature discipline: `rar` opt-in, enabled only by desktop faces, never core defaults/Android; `lua` default-on (vendored). Registry fixture: fixed-seed Ed25519 test key in tests; production pubkey constant ships zeroed → `ExtError::RegistryUnconfigured` (fail-closed) until post-M5 custody. Budgets P-E1/P-B3: measured and published in CI summaries (Lua invoke latency, companion cold start, binary-size delta), asserted only as the local 500 ms hook budget — shared-runner absolutes not gated; Android = emulator smoke, labelled as such.

## Sequencing, risks, out of scope

```text
Hour 0: freeze protocol.rs, VfsPath archive scheme, OpHook
A: sovera-archive+vfs path ─┐
B: sovera-ext host+core hooks ┼> D: faces, examples, CI
C: sovera-extwasm companion ──┘   (disjoint paths; D scaffolds on ExtStatus/ExtError)
```

Risks/reversals: stale `sevenz-rust` + `bzip2 ^0.4` pin (reversal in D3); `unrar_sys` build/licence (feature drop); ISO subset creep (cap at D3); `GrantStore` global not per-extension (manifest intersection mitigation; per-ext table post-M5 if needed); repack needs free space ≥ source (`ArchiveError::NoSpace` checked first); zip 2.x ageing (D3 trigger). Out of scope: full JS/native loaders, guest→host callbacks, live registry hosting, production key custody, encrypted archives, SAF/Android archive mounting, promoting gitignored `sovera-docs` specs (table above is the public record), editing ADR-0003.

Alternatives rejected: archive module inside `sovera-vfs` (dep pollution); zip 9.9.0 now (churn, D3); in-process wasmtime (compile time/blast radius — companion per ADR-0012); event bus (none exists; budgeted hooks suffice); in-process JS at M5 (owner decision).
