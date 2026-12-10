# M6 security — STRIDE delta review and sign-off checklist

Status: **review record for M6 sign-off** | 2026-12 | Normative basis:
[`ADR-0018` D1A/D2/D4](adr/ADR-0018-m6-hardening.md); baseline:
doc 10 §2/§8 (local research suite) and the M4 review in
[`m4-security.md`](m4-security.md). This document covers only what
changed or is newly exposed in M5→M6. "Where enforced" names the file or
test that must carry the control at review; **B-pending** rows are
controls frozen by ADR-0018 D2 whose implementation lands in the
parallel post-M5-extensions workstream (workstream B) — they stay
*partial* until B merges and its tests run, and this review does not
claim them done.

## 1. STRIDE delta

### 1.1 Archive parsers (M5 surface, re-reviewed for M6)

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| ARC-1 | Malicious archive escapes its mount via `../`, absolute or backslash entry names — zip-slip/tar-slip (T/E) | Entry names validated at index time; traversal entries rejected, never sanitised into a "safe" path silently | `crates/sovera-archive/src/guard.rs`; traversal tests in `tar_backend.rs` (`tar_index_rejects_traversal_entries`) |
| ARC-2 | Decompression bomb exhausts disk/memory (D) | Mount-time `Limits`: max entries (200,000), bomb rule (ratio > 100× above a 1 GiB uncompressed floor) refused at mount, before extraction | `crates/sovera-archive/src/guard.rs` (`Limits::check_bomb`); `mount.rs` mount-time enforcement |
| ARC-3 | Symlink/hardlink entry redirects reads or writes outside the archive (T/E) | Symlinks surface as metadata only and are never followed by the archive backend | `crates/sovera-archive/src/backend.rs` ("archive symlinks are not followed") |
| ARC-4 | Parser memory/CPU abuse in codec crates (zip/zstd/xz2/bzip2/sevenz/unrar) hangs the host (D) | Mount/list operations are bounded by ARC-1/ARC-2 admission first; archive bytes read through capped readers (`read_capped`); preview-side archive listing bounded (64 MiB head) independently of extraction | `crates/sovera-archive/src/{index,mount,backend}.rs`; `crates/sovera-preview/src/render.rs` (`MAX_ARCHIVE_BYTES`) |
| ARC-5 | Nested-archive recursion / deep directory nesting exhausts the stack (D) | Depth limits enforced (`MAX_DEPTH` on mount parents, ISO `MAX_DIR_DEPTH` 32) | `crates/sovera-archive/src/mount.rs`, `iso_backend.rs` |
| ARC-6 | RAR path pulls a native C++ build (`unrar_sys`) into portable builds, widening supply-chain and licence surface (T) | `rar` is opt-in and feature-gated; portable/Android jobs never enable it; its non-SPDX licence is exception-listed in `deny.toml` with a first-run verification duty (§3) | `crates/sovera-archive` `rar` feature; `archives-rar` CI job; root `deny.toml` |

### 1.2 WASM companion protocol and guest→host callbacks (M5 protocol; M6 callbacks, B-pending)

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| CMP-1 | Oversized/malformed length-framed JSON exhausts memory or desynchronises the channel (D/T) | Frames capped at `MAX_FRAME_BYTES` (16 MiB) on both encode and decode; unknown methods are per-request errors, loop keeps serving | `crates/sovera-ext/src/protocol.rs`; `crates/sovera-extwasm/tests/companion.rs` |
| CMP-2 | Guest never returns (infinite loop) wedges the host (D) | Companion epoch deadline (50 ticks × 100 ms) traps the guest with the exact `"timeout"` error; host-side 5 s `CALL_TIMEOUT` + hard kill is the backstop; companion stays responsive after a trapped guest | `crates/sovera-extwasm/src/guest.rs`; `crates/sovera-ext/src/wasm_client.rs` (`CALL_TIMEOUT`, kill on timeout); `companion.rs::infinite_loop_times_out_and_companion_stays_responsive` |
| CMP-3 | Idle companion accumulates as a forgotten privileged process (E) | Idle kill after 60 s (`IDLE_KILL`); companion holds no credentials and no direct file access — authority stays in the main process | `crates/sovera-ext/src/wasm_client.rs` |
| CMP-4 | **Guest→host callbacks become a confused deputy**: guest asks host to act, host must not take the guest's word for identity, scope or grant (S/E) | **B-pending (ADR-0018 D2):** callbacks are two-phase (exit 99 + one `sovera_host_call` line → `HostCallFrame` → main-process `CapabilityGateway` dispatch with the *extension id from the in-flight invoke*, never from guest payload → `HostCallResultFrame`). Authority (enabled → manifest scope → per-subject grant → audit) is enforced host-side only; companion-side enforcement is explicitly rejected in ADR-0018 D5 | `crates/sovera-ext/src/{protocol,wasm_client,gateway}.rs` (B); `crates/sovera-extwasm/src/guest.rs` (B) |
| CMP-5 | **Callback loop abuse**: unbounded round-trips, growing `resume_state`, or a single 5 s budget reset per round (D) | **B-pending (ADR-0018 D2):** ≤ 8 host calls per invoke with strictly increasing `seq`, `resume_state` ≤ 256 KiB, params/result ≤ 16 MiB, one 5 s budget spanning all rounds (companion epoch + host timeout/kill), malformed rounds (99 without host_call, 0 with host_call, >1 line) are `ExtError::Protocol`, denied/unknown methods `ExtError::HostCallDenied` | `crates/sovera-ext/src/{protocol,wasm_client}.rs` (B); protocol round-trip tests (B) |
| CMP-6 | Host-call result smuggles data to a *different* extension or invoke (I/E) | **B-pending:** one invoke per `WasmClient` (serialised), frames strictly alternate, result routed only to the outstanding invoke | `crates/sovera-ext/src/wasm_client.rs` (B) |

### 1.3 Lua sandbox (M5) and JS tier (M6, B-pending)

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| SCR-1 | Lua script reaches OS/IO directly (S/E) | Safe stdlib only; `io`/`os`/`package`/`debug` additionally stripped as globals; every host call goes through `CapabilityGateway` first | `crates/sovera-ext/src/lua.rs`; `os_and_io_are_absent_from_the_sandbox` test |
| SCR-2 | Lua resource exhaustion (D) | 64 MiB VM memory limit, 10M instruction budget + 5 s wall clock via count hook, cancellation flag checked by hook and every host function; 16 MiB per-read/write/response cap | `crates/sovera-ext/src/lua.rs` (`LUA_MEMORY_LIMIT`, `INSTRUCTION_BUDGET`, `WALL_BUDGET`, `MAX_FS_BYTES`); `infinite_loop_is_killed_by_the_budget` |
| SCR-3 | Ungranted Lua capability acts anyway (E) | Deny-by-default gateway order: enabled → manifest scope → grant; denials audited in-chain (`ext.deny`) | `crates/sovera-ext/src/gateway.rs`; `ungranted_read_is_denied_and_audited`, `net_fetch_is_denied_by_default` |
| SCR-4 | Log channel floods or leaks (D/I) | Lua `log` messages truncated to 256 chars and audited, never echoed to a transcript | `crates/sovera-ext/src/lua.rs` (`ext.log` routing) |
| SCR-5 | **JS tier escapes its sandbox or inherits ambient authority** (S/E) | **B-pending (ADR-0018 D2):** `JsHost` over `rquickjs` with 64 MiB limit, 5 s `AtomicBool` interrupt, script ≤ 4 MiB; only gateway-backed `sovera.fs.*`/`net.fetch`/`ui.palette.*`/`log` are registered; the *same* `HostCallHandler` authority as Lua and WASM callbacks; disable flips cancel + enabled-check; feature `js` is in `sovera-ext` defaults only, so companion/Android (`default-features = false`) builds never link it and load there as `TierNotImplemented` | `crates/sovera-ext/src/js.rs` (B); `crates/sovera-ext/Cargo.toml` feature gate (B) |
| SCR-6 | C build of `rquickjs` breaks or silently vanishes on a desktop target (T) | ADR-0018 D5 recorded reversal: `cfg`-gate `js` off that target returning `TierNotImplemented`, recorded in the open — never a silent capability change. If triggered, amend this table | ADR-0018 D5; B integration notes |

### 1.4 Registry transport (M6, B-pending) over the M5 signed-index core

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| REG-1 | MITM serves a forged or altered index (T/S) | **B-pending (ADR-0018 D2):** cleartext `http://` refused (`RegistryInsecureUrl`, injected test transports excepted); exact bytes verified Ed25519 against the pinned production pubkey **before** parse; unverified bytes are never parsed | `crates/sovera-ext/src/registry_transport.rs` (B) over `crates/sovera-ext/src/registry.rs` (`verify_index_pinned`) |
| REG-2 | Server downgrades, redirects to cleartext, or serves an oversized body (T/D) | **B-pending:** redirects capped at 5 with downgrade refused, index ≤ 4 MiB, package ≤ 64 MiB with SHA-256 pinned to the signed entry; rustls transport (`UreqTransport`, `registry-http`) | `crates/sovera-ext/src/registry_transport.rs` (B) |
| REG-3 | Transport failure tempts fallback to unverified cache (T) | **B-pending:** cached index is re-verified before use and the hit audited (`ext.registry_cache_hit` with age); otherwise fail closed | `crates/sovera-ext/src/registry_transport.rs` (B) |
| REG-4 | SSRF via attacker-supplied registry URL reaching link-local/internal services (E) | **B-pending / review point for B:** the URL comes from the user-configured index source the user explicitly installs from; B must document the accepted residual (user-chosen HTTPS endpoint, response-size and redirect caps bound the blast radius) and must not follow redirects to non-HTTPS. Flagged here so B's review addresses it explicitly rather than by omission | `crates/sovera-ext/src/registry_transport.rs` (B) |
| REG-5 | Signed package swaps contents after index verification (T) | Existing M5 path unchanged: size + SHA-256 equality against the signed entry before install, manifest equality, grant prompt, audit | `crates/sovera-ext/src/registry.rs` (`install_from_index`) |

### 1.5 Signing keys and installer supply chain (keys exist; M6 packaging is D-pending)

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| KEY-1 | Registry private key leaks or is committed (S/I) | Private key only in gitignored `secrets/registry-ed25519.pem`; pubkey pinned in binary; test fixtures use a fixed-seed test key injected explicitly, never the production key; production key never used in CI | `docs/registry-signing.md`; `.gitignore` (`/secrets/`); `crates/sovera-ext/src/registry.rs` |
| KEY-2 | Stolen GPG/apt signing key forges repository metadata (S/T) | Fingerprint pinned (`1C23EA459E6BE0EDD6E862D221340396B1D04F73` in `packaging/apt/releaserc` `SignWith:`); **D-pending (ADR-0018 D1D):** gated repo jobs must verify the imported fingerprint matches the pin before signing, and require `GPG_SIGNING_KEY`/`GPG_PASSPHRASE` — steps no-op when secrets are absent | `packaging/apt/releaserc`; `docs/release-signing.md` hygiene rules |
| KEY-3 | Android signing key promoted from alpha to GA (S) | Alpha is self-signed `CN=SOVERA Alpha`, documented as integrity-only; GA requires a distinct `CN=SOVERA GA` keystore under controlled custody, never the alpha key | `docs/release-signing.md`; `packaging/android/collect_apks.sh` (signer DN assertion) |
| KEY-4 | Secret values reach logs via xtrace, `-P` properties or echoed env (I) | No `set -x` with secrets in scope; secrets step-scoped via `env:`, never `GITHUB_ENV`; decode to `$RUNNER_TEMP` (0600), SHA-256 check, only the file path exported; fork PRs build unsigned | `docs/release-signing.md` §CI; `.github/workflows/ci.yml` (`android-build` signing steps) |
| SUP-1 | Compromised or typosquatted dependency enters the graph (T) | Single `cargo-deny` gate (`deny.toml`): advisories vulnerability = deny, unlicensed = deny, wildcards = "warn" with allow-wildcard-paths = true, unknown registry/git sources = deny; job blocks merge. New dependencies still require second review (doc 10 §8) — the gate is necessary, not sufficient | Root `deny.toml`; `.github/workflows/ci.yml` `security` job |
| SUP-2 | Installer/artefact swapped between build and user (T) | **D-pending (ADR-0018 D1D):** prepare signs tarballs/zips/installer/.deb/.rpm via Ed25519 (`openssl pkeyutl -sign -rawin`), verifies against the pinned pubkey, publishes `.sig` + signed `SHA256SUMS`; NSIS per-user (no admin), winget/Homebrew/Flathub/AUR submissions secret-gated and no-op without tokens | `packaging/` (D workstream); `.github/workflows/release.yml` |
| SUP-3 | CI action or toolchain drifts underneath the build (T) | Toolchain pinned (`1.100.0` in every job + `rust-toolchain.toml`); all cargo commands `--locked`; `cargo-deny` installed via the pinned `taiki-e/install-action` in the `security` job. Residual (pre-existing, M4 CI-1): most `uses:` pins in `ci.yml` are version tags, not commit SHAs — recorded in `docs/m4-security.md` §4 and not worsened by M6 | `.github/workflows/ci.yml`; `docs/m4-security.md` §4 |
| SUP-4 | Cache poisoning across trust levels (T) | Pre-existing M4 control stands: caches keyed per job/toolchain, signing material never cached | `.github/workflows/ci.yml` (cache steps) |

## 2. Sign-off checklist (mirrors doc 10 §8)

Status key: **done** = enforced and evidenced in this tree ·
**partial** = control exists but evidence/completion is outstanding ·
**handoff** = owner-arranged external work, not claimable by CI.

| # | Doc 10 §8 item | M6 status | Evidence / owner |
|---|---|---|---|
| 1 | `cargo audit` + `cargo deny` (licences + advisories) in CI; new-dependency PRs need a second reviewer and a "why this crate" note | **partial** | `cargo-deny` gate done: root `deny.toml` + blocking `security` job in `ci.yml` (advisories/licenses/bans/sources; ADR-0018 mandates this single gate, no separate `cargo audit` step). First `security` run on the merged tree is still outstanding (§3) and the unrar licence exceptions must be pinned from it. Second-reviewer practice is a process rule — owner-enforced on PRs, not CI-claimable. |
| 2 | MSRV and toolchain pinned per release; reproducible builds for desktop CLI/TUI artefacts with a verification recipe | **partial** | Pinning done: Rust `1.100.0` in all CI jobs, `rust-toolchain.toml`, edition/MSRV in root `Cargo.toml`. Reproducible-build recipe is packaging workstream D territory (release artefacts, `SHA256SUMS`); not evidenced by A. |
| 3 | Per-release security checklist: threat-model delta review | **done** | This document (M5→M6 delta, §1). |
| 3a | …capability-file diff review | **partial** | B-pending surfaces (CMP-4/5/6, SCR-5, REG-1…4) are specified in ADR-0018 D2 and tabled above; the diff review itself closes when B merges — re-run this table against B's diff at integration. M5 baseline controls (gateway order, audit chain) are unchanged by A. |
| 3b | …audit-log spot check | **partial** | Audit chain and deny-path auditing are M5-verified (`store.verify_audit_chain()` in ext tests). M6 adds audited paths in B (host-call dispatch, registry cache hits); spot-check belongs to B integration. |
| 3c | …red-team of the prompt flows (GUI spoofing attempts) | **handoff** | Owner-arranged external/manual exercise; no CI job claims it. Unchanged from M4 posture. |
| 3d | …archive-bomb corpus re-run | **partial** | Bomb/traversal/symlink controls are unit-tested in-tree (`guard.rs`, `tar_backend.rs`, `mount.rs`). A dedicated hostile-corpus fixture run (doc 10 §9.3/§9.6) is not yet a CI artefact — track with fuzzing item below. |
| 4 | `SECURITY.md` with a private channel and 90-day disclosure policy; releases credit reporters | **done** | Root `SECURITY.md`: GitHub Security Advisories as the channel (no invented e-mail), supported versions = pre-alpha `main` only, key fingerprints, 90-day disclosure target with reporter crediting. |
| 5 | Continuous fuzzing in nightly CI: archive parsers, path/URI parsers, companion protocol schema boundary, PDK bridges, native-bridge inputs | **partial** | Not yet implemented as fuzz targets: `nightly.yml` is informational (iOS) today and carries no fuzz jobs. Existing mitigations are the size/depth caps in §1 plus deterministic protocol round-trip tests (`companion.rs`). Opening fuzz targets is tracked work beyond A's scope; do not claim nightly fuzz coverage until targets land and run. |
| 6 | External security review | **handoff** | Owner-arranged ("external review owner-arranged" per M6 brief). Nothing in CI substitutes for it; M6 sign-off should record it as outstanding-but-owned, not done. |

**M6-A sign-off statement:** items A owns (deny gate config, `SECURITY.md`,
this review, CMP-1…3/SCR-1…4 baseline evidence) are complete in-tree
subject to the first `security` job run (§3). Items marked B-pending
close at B integration, D-pending items with the packaging workstream,
and handoff items remain the owner's explicit commitments. No item
above should be read as claiming fuzzing coverage, a prompt-flow
red-team, or an external review that has not happened.

## 3. First-run procedure for the `security` job

The `security` job has been authored against an enumerated licence
allow-list and conservative warn-level defaults, but it cannot be
exercised locally in this workstream (CI-only builds). On the first run
after merge:

1. If advisories fail: triage by `cargo deny` advisory id — upgrade or
   remove the crate; never silence a vulnerability finding by editing
   `deny.toml` without a linked issue.
2. If licences fail on an unlisted SPDX id: confirm the id against the
   crate's published manifest, then either add it to `allow` with a
   one-line justification comment, or add a scoped `[[licenses.exceptions]]`
   entry with name/version/reason. Prefer exceptions over broad allows
   for sole-licence oddities.
3. Pin the `unrar`/`unrar_sys` exceptions to the exact licence
   expression crates.io publishes for the locked versions, and record
   the UnRAR commercial-use restriction assessment here (the `rar`
   feature is opt-in and never in portable builds, but the assessment
   must exist before any GA packaging enables it).
4. If sources fail: find the non-crates.io source and remove or replace
   the dependency — `unknown-git`/`unknown-registry = deny` is intended.
5. Re-run until green, then consider promoting `unmaintained` from warn
   to deny once the warning list has been triaged to zero or to owned
   exceptions.
