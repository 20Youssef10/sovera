---
date: 2026-12-11
category: episodes
tags: [audit, security]
status: draft
---

# SOVERA full-codebase audit — workstream 4: OWASP-aligned security audit

Owner: Security Lead (subagent, workstream 4). Tree at launch: clean
`main` @ `6cf8f14`, v0.1.0-alpha.5, GPL-3.0-or-later. Claims in
`SECURITY.md`, `docs/m4-security.md` and `docs/m6-security.md` were treated
as claims to verify, not as truth. Where a claim in those documents does
not match the code, this report says so explicitly.

**Verdict in one line:** the *design* (deny-by-default gateway, signed
registry, mount-time archive guards, SAF root allow-list, step-scoped CI
secrets) is substantially implemented as documented, but the extension
sandbox's scope check is purely textual and is bypassable with `..`
components and symlinks (High), CI actions are not SHA-pinned despite the
M4 requirement (High), and archive entry reads can be driven into
multi-gibibyte in-memory allocation by a crafted file (High). No Critical
finding; 3 High, 9 Medium, 8 Low, 3 Info.

## 1. Scope actually inspected

| Area | Files inspected (static read/grep only) |
|---|---|
| Extension sandbox | `crates/sovera-ext/src/{lib,gateway,lua,js,manager,protocol,wasm_client,registry,registry_transport}.rs`, `crates/sovera-ext/Cargo.toml`; `crates/sovera-extwasm/src/{main,guest}.rs`, `crates/sovera-extwasm/Cargo.toml` |
| Archives | `crates/sovera-archive/src/{lib,guard,index,mount,backend,zip_backend,tar_backend,sevenz_backend,rar_backend,iso_backend,write}.rs`, `crates/sovera-archive/Cargo.toml` |
| Core/VFS | `crates/sovera-core/src/{grants,ops,transfer,store,mount}.rs` (mount/ops/transfer/store sampled in full), `crates/sovera-vfs/src/{path,local,saf}.rs`; `crates/sovera-preview/src/render.rs` (archive listing) |
| Supply chain / CI | root `Cargo.toml`, `Cargo.lock` (version spots), `deny.toml`, `dist-workspace.toml`, `rust-toolchain.toml`, `.github/dependabot.yml`, `.github/workflows/{ci,release,nightly}.yml` (923/1296/80 lines; secret handling, pinning, signing and publish paths read in full, job bodies sampled) |
| Android SAF | `crates/sovera-vfs/src/saf.rs`, `android/app/src/main/java/com/exapps/sovera/SafBridge.java` (full) |
| Secrets hygiene | `.gitignore`, `git ls-files` (tracked-tree check only — `secrets/` contents were **not** read, per constraints) |
| Claims docs | `SECURITY.md`, `docs/m4-security.md`, `docs/m6-security.md`, `docs/audits/2026-12-11/00-orchestrator-plan-and-log.md` |

Method: static review only. No builds, no tests, no exploit execution.
Library/advisory facts that were uncertain were checked against RUSTSEC,
crates.io and Context7 (wasmtime docs) and are cited inline; no CVE or
advisory identifier in this report was guessed.

## 2. Threat model summary

- **Assets:** user files and credentials reachable as the invoking user
  (SSH keys, shell startup files, documents); the SQLite grant/audit
  store; the extension registry Ed25519 private key and Android/GPG
  signing keys (CI custody); release artefact integrity; host process
  availability.
- **Actors:** (1) malicious or compromised extension (Lua/JS/WASM/native
  — native is refused, see §5); (2) attacker-supplied archive files,
  previewed/mounted/extracted by the victim; (3) network attacker
  (registry MITM, `net.fetch` endpoints, cloud metadata services);
  (4) local multi-user attacker planting symlinks in shared temp
  directories or in granted trees; (5) supply-chain attacker (compromised
  GitHub Action, typosquat, mutable tag); (6) malicious/broken Android
  document provider.
- **Trust boundaries:** extension → `CapabilityGateway` → backend;
  WASM guest → companion → host (protocol v2 callbacks); archive bytes →
  parser/indexer → `CountingReader`; registry bytes → Ed25519 verify →
  parse (correctly ordered, §5); picker URI → SAF root allow-list →
  JNI facade; CI → signing secrets → published artefacts.
- **Key observation on live surface:** at this commit, no in-tree face
  (`sovera-term`, GUI, TUI) calls `LuaHost::run_script`, `JsHost::run_script`
  or `WasmClient::call` — grep finds those entry points only in
  `crates/sovera-ext/src` itself and its tests
  (e.g. `crates/sovera-ext/tests/budget_invoke.rs:44`). Findings H1/M1/M3
  are therefore in the host *library* that faces are documented to wire
  up; they become live the moment a face invokes an extension. The
  library API is public and the m6 review treats it as the security
  boundary, so this audit does too.

## 3. Findings (severity-ordered)

Counts: **Critical 0 · High 3 · Medium 9 · Low 8 · Info 3.**

### High

#### H1 — Extension file-scope escape via `..` components and symlinks (textual scope matching, no canonicalisation)

Evidence:

- Scope matching is documented as purely textual and filesystem-free:
  `crates/sovera-core/src/grants.rs:463` (`scope_matches`), doc comment
  at `crates/sovera-core/src/grants.rs:461-462` ("Matching is textual …
  it does not touch the filesystem").
- `VfsPath` local normalisation deliberately does **not** resolve or
  reject `..`: `crates/sovera-vfs/src/path.rs:442-462` ("No filesystem
  access and no `.`/`..` resolution"). The archive scheme *does* reject
  `..` (`crates/sovera-vfs/src/path.rs:426-440`); the local scheme does not.
- The gateway checks the extension-supplied string verbatim:
  `crates/sovera-ext/src/gateway.rs:122` (read), `:150` (list), `:174`
  (write), `:195` (mkdir) — `gateway.check(ext_id, &Capability::FsRead(path.clone()), &path)`.
- The backend then hands the unresolved path to the OS:
  `crates/sovera-vfs/src/local.rs:223-225` (`File::open`) and
  `crates/sovera-vfs/src/local.rs:234-236` (`File::create`, follows
  symlinks, truncates).

Attack sketch (Lua tier; identical via JS `sovera.fs.*` and WASM
`fs.read`/`fs.write` host calls, which share these helpers):

1. User installs and grants a benign-looking extension
   `FsRead("/home/user/docs/**")` + `FsWrite("/home/user/docs/**")`
   (manifest `crates/sovera-ext/src/gateway.rs:726-729` shape).
2. Extension calls `sovera.fs.read("/home/user/docs/../../.ssh/id_rsa")`.
   `scope_matches("/home/user/docs/**", …)`: prefix `/home/user/docs`,
   remainder `/../../.ssh/id_rsa` starts with `/` → **true**
   (`grants.rs:470-472`). Manifest and grant both pass.
3. `VfsPath::parse` keeps the `..` components; `File::open` resolves
   them at the OS → `/home/user/.ssh/id_rsa` is returned to the script.
   The write variant (`…/docs/../../../.bashrc` or an autostart entry)
   gives arbitrary file overwrite as the user.
4. Symlink variant needing no `..`: if the granted tree contains any
   symlinked directory (common: `~/Documents` links, dotfile farms), a
   path *through* the link passes the textual check and the OS follows
   the link outside the granted tree. A local attacker who can swap a
   path component between `check` and `open` gets the same effect (TOCTOU).

This defeats the product's core sandbox promise (m6 SCR-3, "deny-by-default
gateway order"). The `..` form is deterministic and needs no race.
**Severity High** (sandbox escape to arbitrary read/write as the user;
borderline Critical — rated High because exploitation presupposes an
installed, enabled, scoped extension).

Fix direction: canonicalise (or component-walk with `openat2`-style
no-follow semantics) *before* the scope check and check the canonical
path; reject `..` in extension-supplied local paths at `VfsPath::parse`
or in the host helpers; re-check after symlink resolution for writes.

#### H2 — CI actions are not SHA-pinned; toolchain action floats on `@master`

Evidence:

- Every `uses:` in all three workflows is a major-version tag or worse:
  `actions/checkout@v5`, `Swatinem/rust-cache@v2`, `actions/setup-java@v4`,
  `android-actions/setup-android@v3`, `gradle/actions/setup-gradle@v4`,
  `actions/upload-artifact@v4`, `actions/download-artifact@v4`,
  `reactivecircus/android-emulator-runner@v2` (e.g.
  `.github/workflows/ci.yml:47-56`).
- `dtolnay/rust-toolchain@master` — a mutable branch ref — is used in
  every job (`.github/workflows/ci.yml:50,101,180,223,315,413,443,520,557,641,692,729`;
  `.github/workflows/release.yml:145,318`; `.github/workflows/nightly.yml:35`).
- `docs/m4-security.md` CI-1 requires "Pin every `uses:` to a full commit
  SHA"; `docs/m6-security.md` SUP-3 admits this residual ("most `uses:`
  pins in `ci.yml` are version tags, not commit SHAs"). It remains open
  and is widened by the release workflow.

Attack sketch: compromise or tag-move any one action (the classic
`::set-output`-era and tj-actions compromises). The release workflow's
`prepare-release` job exports **all** signing secrets in one step's
environment (`.github/workflows/release.yml:912-918`) and is the sole
`contents: write` job (`.github/workflows/release.yml:896-897`). A
malicious action version running there can exfiltrate the registry
Ed25519 key, Android keystore passwords and GPG key, or publish a
trojaned release — without touching this repository's code. Dependabot
(`.github/dependabot.yml`, github-actions ecosystem) updates tags, which
does not substitute for SHA pinning.

**Severity High** (OWASP A08:2021 Software and Data Integrity Failures;
single-action compromise ⇒ signing-key compromise).

#### H3 — Archive reads can be driven to multi-gibibyte allocation (bomb rule floor + whole-entry buffering; ISO header-sized allocation at mount)

Evidence:

- Bomb refusal requires *both* >1 GiB uncompressed *and* >100× ratio:
  `crates/sovera-archive/src/guard.rs:53-67` (`check_bomb`), defaults at
  `guard.rs:28-36`.
- Entry reads buffer the **entire** entry in memory:
  `crates/sovera-archive/src/backend.rs:89-107` ("Reads buffer the whole
  entry"), acknowledged at `crates/sovera-archive/src/lib.rs:32-34`.
  `read_capped` caps at the *indexed* (header-claimed) size
  (`crates/sovera-archive/src/lib.rs:241-247`), which the attacker controls.
- Repack reads every untouched entry fully into memory
  (`crates/sovera-archive/src/write.rs:235-250`).
- ISO indexing allocates from a header field before any bounds check
  against file size: directory length `len` from the record
  (`crates/sovera-archive/src/iso_backend.rs:145-150`) → `vec![0u8; len]`
  at `iso_backend.rs:40-45`. `len` is a u32 (up to ~4 GiB) from
  untrusted bytes.

Attack sketch: (a) Craft a ZIP/deflate archive whose single entry
expands to ~1–2 GiB at just under 100× (e.g. ~20 MiB compressed of
100:1 pattern data): it passes `check_bomb` (ratio ≤100), mounts, and
the first preview/copy/open allocates a ~2 GiB `Vec` — on a constrained
machine this OOM-kills the file manager (Rust allocation failure aborts
the process). The 1 GiB floor also licenses ~900 MiB entries at
arbitrary ratio (e.g. zeros) with no refusal at all. (b) Craft a tiny
ISO whose directory record claims a multi-gibibyte directory extent:
merely *browsing/mounting* it attempts the huge allocation at index
time. User interaction is the file manager's normal "open this
downloaded archive" path.

**Severity High** (remotely delivered, victim-triggered process DoS; no
code execution claimed).

Fix direction: absolute per-entry and total-uncompressed caps
independent of ratio; stream entry reads instead of buffering (or cap
buffered reads at a small bound and refuse to serve larger entries);
bound ISO `dir_size` by remaining file length before allocating.

### Medium

#### M1 — `net.fetch` has no egress/SSRF policy and is cleartext-only

`crates/sovera-ext/src/gateway.rs:208-278` (`host_net_fetch`): plain
`http://` only (`https://` refused, `:209-212`), then
`TcpStream::connect((host, port))` (`:241`) to whatever the URL names —
no loopback/private/link-local/reserved-range denial, no DNS-result
filtering. The gateway scope check is textual on the URL string
(`scope_matches`, `grants.rs:463-484`), so a hostname the user granted
that resolves (or rebinds) to `169.254.169.254` or a LAN service is
fetched over cleartext and the body returned to the extension. Port
smuggling via the URL is mostly fail-closed by the `/**` prefix rule
(a `:port` suffix breaks the `/` boundary check), and userinfo tricks
(`http://allowed@evil/…`) also break the boundary — credit where due —
but DNS-based SSRF against narrowly granted hostnames, and metadata
access under a `*` NetFetch manifest/grant, are unmitigated. Docs
acknowledge the residual for the *registry* URL (m6 REG-4) but the
extension `net.fetch` path has no equivalent note. Also note the
usability/security tension: https scopes that users will naturally
grant silently fail, nudging authors to http. Fix: resolve-then-check
IP policy (deny non-global ranges unless the granted scope literally
names them), total deadline (see M3), and a rustls https client.

#### M2 — WASM guest memory is unbounded; compilation cache falls back to a predictable shared temp directory

`crates/sovera-extwasm/src/guest.rs:154-168` builds the engine with
epoch interruption but no fuel and no `StoreLimits`; the store only gets
`set_epoch_deadline` (`guest.rs:229-230`). Per Context7/wasmtime docs,
`StoreLimits::default()` has `memory_size: None` — a guest may grow
memory until the host OOM-kills the companion inside the 5 s window
before the host-side kill (`crates/sovera-ext/src/wasm_client.rs:302-317`)
fires. Companion isolation + restartability bound the blast radius to
DoS, hence Medium. Separately, the wasmtime cache directory falls back
to `std::env::temp_dir()/sovera-extwasm-cache` when `XDG_CACHE_HOME` is
unset/relative (`guest.rs:315-323`) — a predictable path in a shared
temp dir. Whether wasmtime's cache format authenticates entries was not
verified (see §6); treat cache-dir poisoning as an open question and
prefer a private 0700 directory under the user cache/runtime dir.

#### M3 — Host-call deadlines are not enforced while a host call blocks (slow-drip `net.fetch` pins the thread)

Lua (`crates/sovera-ext/src/lua.rs:472-492`) and JS
(`crates/sovera-ext/src/js.rs:412-422`) enforce wall budgets only between
VM instructions, via hook/interrupt. `host_net_fetch` sets a 5 s
*per-recv* `SO_RCVTIMEO` (`gateway.rs:242-247`) and reads to EOF/cap
(`:253-262`): a server dripping one byte every 4 s keeps a single call
alive indefinitely (until the 16 MiB cap), pinning the `spawn_blocking`
thread; the cancellation flag is only checked *before* the call
(`lua.rs:384`, `js.rs:167-169`). The same applies to slow local backends.
A malicious extension thus holds host threads/process resources far
beyond the advertised 5 s budget. Fix: enforce an absolute deadline
inside host functions (deadline-aware reads, check `Instant` in the
copy loop) and include it in the `spawn_blocking` contract.

#### M4 — SAF persisted grants are taken but never released

`SafBridge.persist` correctly persists only the flags actually granted
(`android/app/src/main/java/com/exapps/sovera/SafBridge.java:456-465` —
note this is *better* than the Rust doc table at
`crates/sovera-vfs/src/saf.rs:41`, which claims READ|WRITE always), and
`deliver()` re-checks live permission before persisting
(`SafBridge.java:241-258`). However: there is no
`releasePersistableUriPermission` call anywhere in `android/`, `crates/`
or `gui/` (grep: zero hits), and `SafBackend` has no unregister/revoke
API — `register_root` only inserts (`saf.rs:328-340`). Removing a root
in the app UI therefore leaves the system grant alive until the user
revokes it in Android Settings or clears app data. Also, `deliver()`
reports `RESULT_OK` to Rust even when `takePersistableUriPermission`
threw (`SafBridge.java:252-258`) — Rust may believe a root is persisted
when it is merely ephemeral (availability/integrity of the UI promise,
fail-safe direction). Fix: release on root removal; surface persist
failure as a distinct result.

#### M5 — UnRAR licence exceptions give false assurance; bundled C++ terms are not assessed

`deny.toml:99-111` carries PLACEHOLDER `LicenseRef-Unrar` exceptions with
`version = "*"` for both `unrar` and `unrar_sys`. Verified against the
crates.io API (2026-12-11): both crates at 0.5.8 publish
`license: "MIT OR Apache-2.0"` — so the cargo-deny gate sees only
already-allowed SPDX ids and the exception is unnecessary *for the
wrapper*, while the real question — the bundled UnRAR C++ sources
(~21k C++ lines inside `unrar_sys` 0.5.8 per the same API record) under
their own freeware terms and redistribution limits for a GPL-3.0
binary — is exactly what cargo-deny cannot see. `docs/m6-security.md`
§3 item 3 still owes that assessment, and `version = "*"` would silently
extend the exception to any future version. Mitigating facts (verified):
`rar` is opt-in and off by default (`crates/sovera-archive/Cargo.toml:19`),
portable/Android jobs do not enable it, and a dedicated `archives-rar`
CI job exists (`.github/workflows/ci.yml:631-654`). Fix: pin the
exception to `0.5.8`, record the bundled-source assessment before any
GA enablement, or drop `rar` from GA builds.

#### M6 — Release Ed25519 verification is self-referential; one key serves two trust domains; signing secrets sit in the write-scoped job

`.github/workflows/release.yml:1118-1138` extracts the public key *from
the same PEM it signs with* and self-verifies — it never compares the
derived key against the pinned production pubkey
(`crates/sovera-ext/src/registry.rs:39-42`, hex `79f657a2…354500e6`).
The release notes nevertheless claim signatures are "signed with the
registry Ed25519 key (fingerprint 79f657a2…354500e6) and verified
in-workflow" (`release.yml:957`). Contrast the GPG jobs, which *do*
verify the imported fingerprint against the pin
(`release.yml:703-709, 781-787`) — the Ed25519 path is inconsistent with
the project's own pattern. A wrong/rotated `REGISTRY_ED25519_PEM`
secret would produce a self-consistent but user-unverifiable release
(discovered only when users verify). Further: the *same* key signs the
extension registry index and all release artefacts (key-reuse across
trust domains — one compromise forges both); and the first
`prepare-release` step carries every signing secret in its environment
(`release.yml:912-918`) merely to test presence, inside the only
`contents: write` job (`:896-897`). Fix: assert derived-pubkey ==
`PRODUCTION_REGISTRY_PUBKEY` and fail closed; use a distinct artefact
signing key; move presence checks out of the elevated job.

#### M7 — Predictable temp paths with symlink-following writes (nested archives, registry staging/download)

Nested archive mounts materialise entry bytes to a predictable path in
the shared OS temp directory and write with `std::fs::write` (follows
symlinks): `crates/sovera-archive/src/mount.rs:215-225`
(`temp_dir()/sovera-archive-nested/<oid>/<filename>`, oid is a hash of
public inputs). A local attacker who pre-plants a symlink there gets
their target truncated/overwritten with archive-entry bytes when the
victim mounts a nested archive; the files also persist after mount
(documented at `mount.rs:14-18`) with default permissions — an
information-disclosure footgun for secret-bearing archives. The same
pattern (lower exposure: user-private dirs) appears in extension
install staging `.registry-download-{pid}.zip`
(`crates/sovera-ext/src/manager.rs:474-481`) and `.{id}.installing-{pid}`
staging trees (`manager.rs:539-544`, `registry.rs:184-185` — note the
`remove_dir_all` on a predictable staging name). Fix: create temp files
with `O_EXCL` in a private 0700 directory (`tempfile` crate pattern),
and clean nested materialisations up on unmount.

#### M8 — Duplicate/colliding archive entries: index shows last, readers return first (tar/7z/rar)

`ArchiveIndex::insert` is last-wins with a warning
(`crates/sovera-archive/src/index.rs:76-88`), but tar
(`tar_backend.rs:151-162`), 7z (`sevenz_backend.rs:100-123`) and rar
(`rar_backend.rs:88-115`) read paths scan by *normalised name* and return
the **first** match, while the index (and therefore the UI's name/size)
reflects the **last**. Normalisation collisions (`a//b` vs `a/b`, `./a`
vs `a`, lossy-UTF-8 replacements in tar at `tar_backend.rs:124`) widen
this beyond exact duplicates. A crafted archive can make the file
manager display one entry's metadata while a copy writes another's
bytes. ZIP is consistent (index by central-directory position,
`zip_backend.rs:61-96,103-111`). Fix: resolve duplicates at index time
by refusing ambiguous duplicates, or record the winning occurrence's
locator and read by locator (offset/index) in every driver.

#### M9 — "Trash" silently degrades to permanent deletion (Android local, SAF, archives)

`crates/sovera-vfs/src/local.rs:159-167` (Android), `crates/sovera-vfs/src/saf.rs:614-622`
(SAF) and `crates/sovera-archive/src/backend.rs:225-226` (repack-exclude)
all map `RemoveMode::Trash` to irreversible deletion. Each is documented
in code/ADR terms, but a file manager's user-facing "move to trash"
promise is safety-critical UX; silent-permanent is a data-loss hazard,
especially for the SAF tree-grant case where the user granted a whole
tree. Fix at minimum: surface "permanent (no trash on this backend)" in
every destructive confirmation.

### Low

- **L1 TOCTOU in rename-target resolution.** `resolve_target` probes
  then copies (`crates/sovera-core/src/ops.rs:578-601`;
  `crates/sovera-vfs/src/local.rs:48-59,199-215`); a file created in the
  window is overwritten despite `ConflictPolicy::Rename`.
  `TransferManager` additionally verifies against a separately probed
  target (`crates/sovera-core/src/transfer.rs:347-372`). Local-attacker
  race; prefer exclusive-create semantics.
- **L2 Preview ZIP listing is unbounded.** `crates/sovera-preview/src/render.rs:15,221-238`
  collects every member name from a 64 MiB head into a `Vec` with no
  count cap — millions of tiny names cause memory/CPU pressure on mere
  preview. Cap names/dedup like the mount guard (200k).
- **L3 ISO directory cycles waste work.** Depth is capped at 32 and
  entries at 200k (`iso_backend.rs:139-175`), but self-referential
  directory extents are re-read per visit; a branching cycle forces
  O(entries × dirsize) reads before the mount fails. Track visited
  (offset,size) extents.
- **L4 SAF fd handling panics and can leak.** `owned_fd_from_jint` uses
  `assert!` on negative fd / `fcntl` failure (`saf.rs:271-290`): panic
  in async context, and on the fcntl path the descriptor leaks (never
  wrapped). Also Java `open()` happily streams virtual documents
  (`SafBridge.java:370-381`) while Rust rejects them first
  (`saf.rs:491-500`) — defence-in-depth inconsistency if the Rust check
  ever races a kind flip.
- **L5 Audit is best-effort and floodable.** Gateway/manager swallow
  append errors (`crates/sovera-ext/src/gateway.rs:411-416`); a failed
  append leaves no detectable gap because `verify_audit_chain` only
  checks internal consistency (`crates/sovera-core/src/store.rs:287-315`
  — itself honestly documented as unkeyed at `store.rs:20-23`). The Lua
  `log` host function appends one row per call (256-char truncation only,
  `lua.rs:398-405`): a tight loop can grow the DB within one instruction
  budget. Rate-limit `ext.log` rows; surface audit-write failure.
- **L6 `ui.palette` needs no grant and registrations are unbounded.**
  Steps 1–2 only (`gateway.rs:467-475` skips the grant check when the
  capability has no core counterpart); `register_palette_command`
  dedups exact strings only (`gateway.rs:509-517`). A palette-capable
  extension can flood/spoof command names. Cap count and length.
- **L7 Registry cache write is non-atomic.** `std::fs::write` to
  `index.bin` (`crates/sovera-ext/src/registry_transport.rs:197-198`):
  a crash mid-write corrupts the cache — re-verification fails closed
  (good), but write-to-temp-then-rename avoids the availability loss.
- **L8 Unpinned tool downloads.** Javy CLI fetched by `curl` with no
  checksum (`ci.yml:598-608`); `pip install pyyaml` (`ci.yml:252`) and
  `pip install wingetcreate` (`release.yml:577`) unpinned. (Credit:
  `npm install --ignore-scripts`, `ci.yml:616`.) Pin hashes/versions.
- **L9 Companion binary resolution trusts the environment.**
  `$SOVERA_EXTWASM` selects the companion executable
  (`crates/sovera-ext/src/wasm_client.rs:406-420`), and the companion
  executes whatever `wasm_path` the host names
  (`crates/sovera-extwasm/src/guest.rs:287-306`) — acceptable while the
  host process is trusted, but faces wiring the future invoke path must
  confine `wasm_path` to the extension's installed root and treat the
  env override as a development-only escape hatch.

### Info

- **I1 Lua `load` is not stripped.** `lua.rs:453-461` removes
  `require/os/io/package/debug/loadfile/dofile` but leaves `load`
  available to compile same-privilege chunks. Not an escape by itself;
  note for completeness.
- **I2 Example WASM builds skip `--locked`.** `ci.yml:585-586` builds
  example extensions without `--locked` (separate manifests); harmless
  today, worth pinning with lockfiles if examples ship.
- **I3 `dist-workspace.toml` is intent-only.** The file states no release
  machinery exists yet (`dist-workspace.toml:1-9`); `release.yml` is
  hand-rolled `cargo build --release` (per its own comments). No
  cargo-dist signing/provenance is claimed — consistent, but FS-level
  provenance (e.g. SLSA attestations) remains future work.

## 4. Supply-chain facts verified (claims check)

- **zip 9.x migration — claim holds.** `Cargo.toml:76-88` states the move
  from 2.x after RUSTSEC-2026-0367/0368/0369/0429/0545/0548. Spot-verified
  on rustsec.org (2026-12-11): RUSTSEC-2026-0367 (SUID/SGID preservation
  in `ZipArchive::extract`, CVSS 7.3, patched ≥9.0.0) and
  RUSTSEC-2026-0548 (local-header vs central-directory name differential
  in `ZipStreamReader`, CVE-2026-115905, patched ≥9.0.5, fix opt-in via
  `enforce_header_consistency`). Locked `zip = 9.9.0` (`Cargo.lock`)
  satisfies both thresholds. SOVERA's own code uses `ZipArchive` by
  index consistently (no `ZipStreamReader`), so the 0548 differential is
  not triggered in-tree; remaining risk is cross-tool (names shown here
  vs written by another extractor) — Low.
- **sevenz-rust2 migration — claim holds.** RUSTSEC-2026-0245 (verified:
  path traversal in `sevenz-rust` `decompress_impl`, "no patched
  versions", migrate to sevenz-rust2) matches `Cargo.toml:78-84`. The
  driver additionally never calls decompress-to-path helpers and
  validates every name (`sevenz_backend.rs:4-16,70-71`). Locked 0.27.0.
- **Locked versions sampled:** zip 9.9.0, sevenz-rust2 0.27.0, unrar(_sys)
  0.5.8, mlua 0.12.3, rquickjs 0.15.0, ureq 3.6.0, wasmtime 51.0.1, tar
  0.4.46, bzip2 0.6.1, xz2 0.1.7, zstd 0.14.5 — all crates.io sources
  (consistent with `deny.toml` `unknown-registry/git = deny`).
- **Dangerous-comment claims in `crates/sovera-ext/Cargo.toml:25-31`**
  (rquickjs has no `serde` feature; ureq rustls default) were not
  independently re-verified this pass; they are build-shaping only.
- **`cargo-deny` gate:** `deny.toml` is v2-shaped and fail-closed by
  design (advisories always error in v2; licences deny-by-default).
  Residuals: `yanked = "warn"`, `multiple-versions/wildcards = "warn"`
  (`deny.toml:44-45,113-121`), unmaintained = workspace-only, and the
  CI install is the *latest* cargo-deny via
  `taiki-e/install-action@cargo-deny` (`ci.yml:417-423` — the "Pinned
  install action" comment at `ci.yml:417` is inaccurate; `deny.toml:17-18`
  honestly says "latest unpinned"). Whether the first `security` job run
  is green is not evidenced in-tree (see §6).

## 5. Positive controls worth keeping

1. **Gateway order & instant revoke.** Enabled → manifest scope →
   per-subject grant, audited (`gateway.rs:430-478`); disable is
   effective on the next check (`manager.rs:290-299` persists the flag).
   Wildcard-subject rows are handled as a migration risk with
   `needs_regrant` signalling (`manager.rs:595-624`) — good design.
2. **Registry verify-before-parse.** Signature over exact bytes before
   JSON parse, zero-key fail-closed (`registry.rs:95-124`), https-only
   transport with redirect/size caps, SHA-256+size re-checked at fetch
   *and* install, manifest-equality before activation, no auto-grant on
   install (`registry_transport.rs:184-244`, `registry.rs:148-228`).
   Package extraction rejects symlinks and non-enclosed names
   (`registry.rs:247-256`).
3. **Native tier trust gate.** Native extensions register but always
   refuse to load (`manager.rs:506-522`) — the `.so` is never dlopened.
4. **WASM isolation shape.** Separate credential-free companion,
   strictly-incrementing callback `seq` ≤8, `resume_state` ≤256 KiB,
   one 5 s budget across rounds, host derives `ext_id` from the invoke
   request and cross-checks it (`wasm_client.rs:234-265`,
   `main.rs:193-214`); no WASI preopens (guest gets pipes only,
   `guest.rs:224-228`); deliberately no hand-rolled `.cwasm` deserialize
   (`guest.rs:23-30`).
5. **Lua/JS resource bounds.** Fresh VM/runtime per run, 64 MiB memory
   limits, instruction/wall budgets, cancellation (`lua.rs:453-493`,
   `js.rs:405-423`); 16 MiB shared host-call byte cap
   (`gateway.rs:89`).
6. **Archive guards (beyond H3/M8).** Entry names validated at index
   time on both separators, drive letters and NUL
   (`guard.rs:76-104`); symlink entries never followed on read/write
   (`backend.rs:372-376,400-404`); encrypted entries refuse the mount;
   `CountingReader` verifies exact sizes (`guard.rs:117-185`); nested
   depth ≤3 (`mount.rs:186-188`); journaled repack with fsync+rename
   (`write.rs:198-285`).
7. **SAF authorisation discipline.** Roots only via Activity Result,
   per-operation `checkUriPermission` re-checks in Java
   (`SafBridge.java:584-609`), authority+document-id prefix scoping with
   separator boundary (`saf.rs:796-810`), every cursor child re-authorised
   (`saf.rs:460,483,562`), bidi/control stripping in labels
   (`SafBridge.java:641-657`), sole-owner `OwnedFd` with `FD_CLOEXEC`
   (`saf.rs:270-291`). (`sovera-ext`, `sovera-archive`, `sovera-core`
   are `#![forbid(unsafe_code)]`; `sovera-vfs` is `#![deny(unsafe_code)]`
   with exactly two justified production unsafe sites in `saf.rs`.)
8. **CI secret hygiene (housekeeping).** No `set -x` anywhere in
   workflows or `collect_apks.sh`; secrets are step-scoped `env:`, only
   booleans/path exported (`ci.yml:800-835`, `release.yml:88-118`);
   fork PRs get empty secrets and unsigned builds; `contents: read`
   default with a single elevated job; `--locked` on effectively all
   cargo invocations; toolchain pinned to 1.100.0. `secrets/` is
   gitignored and untracked (`git ls-files` confirms no tracked secret
   files; contents not inspected per constraints).
9. **`SECURITY.md` is accurate where checked:** pinned pubkey bytes match
   `registry.rs:39-42`; disclosure policy and supported-version scope are
   sane for pre-alpha. (One overstatement: release-notes claim of
   in-workflow Ed25519 fingerprint verification — see M6.)

## 6. Not verified (needs build, device, runtime, or external evidence)

- **Exploitability of H1 at runtime** is code-read-verified but not
  executed (constraints: static only). A regression test with a
  `..`-bearing extension path against `LocalBackend` should be added
  when fixed.
- **zip crate internals:** whether `ZipFile` reads enforce the header
  size during `io::copy` in `extract_package` (`registry.rs:271-272`),
  and `enclosed_name()` edge cases on Windows separators — not checked
  against zip 9.9 sources this pass.
- **RUSTSEC-2026-0368/0369/0429/0545 and RUSTSEC-2026-0246:** cited in
  `Cargo.toml` comments; only 0367, 0548 and 0245 were fetched and
  verified. Locked zip 9.9.0 / sevenz-rust2 0.27.0 make the migration
  claim plausible for the rest, but each ID's patched threshold was not
  individually confirmed.
- **cargo-deny first green run:** `docs/m6-security.md` §2/§3 states the
  `security` job's first run is outstanding and the unrar exceptions are
  placeholders. No CI run evidence exists in-tree; advisory/licence
  status of the locked graph at this commit is therefore unverified.
- **Wasmtime cache integrity** in the shared-temp fallback directory
  (M2) and **exact default memory reservation** vs `StoreLimits` —
  needs wasmtime source/runtime confirmation.
- **Android provider behaviour:** `within_root` prefix logic against
  real `DocumentsProvider` document-ID encoding (`%2F` vs `/`, volume
  ids, `..` normalisation server-side) — needs a device/emulator with a
  hostile provider; likewise SAF-8 reconciliation behaviour of
  `nativeOnSafPermissions` consumers in `gui/native` (out of this
  workstream's deep scope).
- **Secret presence/custody** in GitHub Actions or locally: only
  workflow *handling* was reviewed; whether the named secrets exist,
  match the pinned fingerprints, or the GPG key is passphrase-less as
  `release.yml:53-56` asserts, cannot be verified statically.
- **Fuzzing:** none exists in-tree (m6 §2 item 5 admits this); archive
  parsers, protocol framing and path parsers are exactly the surfaces
  that need it.
- GUI/TUI face wiring of the extension hosts (see §2) — if a face gained
  an invoke path after this commit, H1/M1/M3 become immediately live.

## 7. Top-10 remediation list (ordered by risk)

| # | Action | Addresses | Effort sense |
|---|---|---|---|
| 1 | Canonicalise extension FS paths (reject `..`, resolve symlinks component-wise) and run the gateway scope check on the canonical path; open via no-follow/exclusive semantics for writes. Add regression tests for `..`, symlink-dir and symlink-file escapes in all three tiers. | H1 | M |
| 2 | SHA-pin every `uses:` (incl. replacing `dtolnay/rust-toolchain@master` with a pinned ref or `rustup` step); pin the cargo-deny version; keep Dependabot for SHA bumps. | H2 | S |
| 3 | Archive memory bounds: absolute per-entry/total uncompressed caps; stream entry reads (remove whole-entry `Vec` buffering) or refuse entries above a serve-cap; validate ISO directory sizes against file length before allocation. | H3 | M–L |
| 4 | `net.fetch` egress policy: block loopback/private/link-local/reserved resolutions unless the granted scope literally names the target; DNS-rebinding-safe connect; add rustls https support; enforce a total deadline inside the fetch. | M1, M3 | M |
| 5 | Wasmtime: set `StoreLimits` (memory cap) per store; move cache to a private 0700 user dir; consider fuel. | M2 | S |
| 6 | Enforce one absolute deadline across Lua/JS host calls (check in host functions and copy loops, not only in VM hooks). | M3 | S |
| 7 | Release signing: verify derived Ed25519 pubkey equals `PRODUCTION_REGISTRY_PUBKEY` in-workflow (mirror the GPG pattern); split artefact-signing key from registry key; strip secret env from the notes step in the elevated job. | M6 | S |
| 8 | SAF: add root removal that calls `releasePersistableUriPermission`; report persist failure distinctly from success. | M4 | S–M |
| 9 | Temp-file hygiene: private 0700 temp roots + `O_EXCL` creation for nested-archive materialisation and registry staging/download; delete nested temp files on unmount. | M7 | S |
| 10 | Resolve UnRAR: pin exceptions to 0.5.8, record the bundled-UnRAR licence/commercial-use assessment (or exclude `rar` from GA), and fix M8 duplicate-entry handling (refuse ambiguous duplicates or read by locator) while touching the archive drivers. | M5, M8 | S / M |

Security verdict for the release gate: **not yet safe to describe the
extension sandbox as confining** until H1 is fixed and regression-tested;
archive opening of untrusted files should carry a known-DoS caveat until
H3 lands. Everything else is compatible with a pre-release label, given
honest release notes (see M6/M9 wording fixes).
