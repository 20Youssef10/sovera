# M6 security — STRIDE delta review and sign-off checklist

Status: **review record for M6 sign-off** | 2026-12 (honesty refresh 2026-12-11) | Normative basis:
[`ADR-0018` D1A/D2/D4](adr/ADR-0018-m6-hardening.md); baseline:
the M4 review in [`m4-security.md`](m4-security.md). References below
to the numbered local research suite ("doc 10 §…") point at a
gitignored, non-repository collection; they are historical pointers
only and carry no in-repo evidence — the in-repo records are this
document, [`m4-security.md`](m4-security.md) and the validation
snapshots. This document covers only what changed or is newly
exposed in M5→M6. "Where enforced" names the file or test that must
carry the control at review.

> **Revision note (2026-12-11).** As first written, the CMP-4/5/6,
> SCR-5 and REG-1…4 rows were frozen as "B-pending" (ADR-0018 D2
> workstream B) and the §1.5 rows as "D-pending" (packaging). Both
> workstreams have since landed in-tree — `crates/sovera-ext/src/{js,registry_transport,protocol}.rs`
> and the `packaging/` channels plus `release.yml` prepare jobs exist
> and are the current evidence. The rows below are updated to say so;
> genuinely outstanding items (fuzz targets, external review,
> prompt-flow red-team) remain marked partial/handoff in §2 and are
> not upgraded by this note. The first `security` job run is recorded
> green in validation run 48374947318 (see [`validation-2026-12-10.md`](validation-2026-12-10.md));
> §3 is rewritten accordingly, and the UnRAR commercial-use
> assessment it demanded is recorded in §3.2.

## 1. STRIDE delta

### 1.1 Archive parsers (M5 surface, re-reviewed for M6)

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| ARC-1 | Malicious archive escapes its mount via `../`, absolute or backslash entry names — zip-slip/tar-slip (T/E) | Entry names validated at index time; traversal entries rejected, never sanitised into a "safe" path silently | `crates/sovera-archive/src/guard.rs`; traversal tests in `tar_backend.rs` (`tar_index_rejects_traversal_entries`) |
| ARC-2 | Decompression bomb exhausts disk/memory (D) | Mount-time `Limits`: max entries (200,000), bomb rule (ratio > 100× above a 1 GiB uncompressed floor) refused at mount, before extraction | `crates/sovera-archive/src/guard.rs` (`Limits::check_bomb`); `mount.rs` mount-time enforcement |
| ARC-3 | Symlink/hardlink entry redirects reads or writes outside the archive (T/E) | Symlinks surface as metadata only and are never followed by the archive backend | `crates/sovera-archive/src/backend.rs` ("archive symlinks are not followed") |
| ARC-4 | Parser memory/CPU abuse in codec crates (zip/zstd/xz2/bzip2/sevenz/unrar) hangs the host (D) | Mount/list operations are bounded by ARC-1/ARC-2 admission first; archive bytes read through capped readers (`read_capped`); preview-side archive listing bounded (64 MiB head) independently of extraction | `crates/sovera-archive/src/{index,mount,backend}.rs`; `crates/sovera-preview/src/render.rs` (`MAX_ARCHIVE_BYTES`) |
| ARC-5 | Nested-archive recursion / deep directory nesting exhausts the stack (D) | Depth limits enforced (`MAX_DEPTH` on mount parents, ISO `MAX_DIR_DEPTH` 32) | `crates/sovera-archive/src/mount.rs`, `iso_backend.rs` |
| ARC-6 | RAR path pulls a native C++ build (`unrar_sys`) into portable builds, widening supply-chain and licence surface (T) | `rar` is opt-in and feature-gated; portable/Android jobs never enable it and no shipped face enables it (only the `archives-rar` CI job). The wrappers' crates.io licence expression is `MIT OR Apache-2.0` (already allow-listed); the **bundled UnRAR freeware terms** are the real gate — required notice paragraph reproduced in [`packaging/third-party-notices.md`](../packaging/third-party-notices.md), commercial-use assessment in §3.2 below. `deny.toml`'s placeholder exceptions are DevOps-owned and unchanged here | `crates/sovera-archive` `rar` feature; `archives-rar` CI job; `packaging/third-party-notices.md`; §3.2 |

### 1.2 WASM companion protocol and guest→host callbacks (M5 protocol; M6 callbacks implemented post-M5)

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| CMP-1 | Oversized/malformed length-framed JSON exhausts memory or desynchronises the channel (D/T) | Frames capped at `MAX_FRAME_BYTES` (16 MiB) on both encode and decode; unknown methods are per-request errors, loop keeps serving | `crates/sovera-ext/src/protocol.rs`; `crates/sovera-extwasm/tests/companion.rs` |
| CMP-2 | Guest never returns (infinite loop) wedges the host (D) | Companion epoch deadline (50 ticks × 100 ms) traps the guest with the exact `"timeout"` error; host-side 5 s `CALL_TIMEOUT` + hard kill is the backstop; companion stays responsive after a trapped guest | `crates/sovera-extwasm/src/guest.rs`; `crates/sovera-ext/src/wasm_client.rs` (`CALL_TIMEOUT`, kill on timeout); `companion.rs::infinite_loop_times_out_and_companion_stays_responsive` |
| CMP-3 | Idle companion accumulates as a forgotten privileged process (E) | Idle kill after 60 s (`IDLE_KILL`); companion holds no credentials and no direct file access — authority stays in the main process | `crates/sovera-ext/src/wasm_client.rs` |
| CMP-4 | **Guest→host callbacks become a confused deputy**: guest asks host to act, host must not take the guest's word for identity, scope or grant (S/E) | **Implemented post-M5 (ADR-0018 D2):** callbacks are two-phase (exit 99 + one `sovera_host_call` line → `HostCallFrame` → main-process `CapabilityGateway` dispatch with the *extension id from the in-flight invoke*, never from guest payload → `HostCallResultFrame`). Authority (enabled → manifest scope → per-subject grant → audit) is enforced host-side only; companion-side enforcement is explicitly rejected in ADR-0018 D5 | `crates/sovera-ext/src/{protocol,wasm_client,gateway}.rs`; `crates/sovera-extwasm/src/guest.rs` |
| CMP-5 | **Callback loop abuse**: unbounded round-trips, growing `resume_state`, or a single 5 s budget reset per round (D) | **Implemented post-M5 (ADR-0018 D2):** ≤ 8 host calls per invoke with strictly increasing `seq`, `resume_state` ≤ 256 KiB, params/result ≤ 16 MiB, one 5 s budget spanning all rounds (companion epoch + host timeout/kill), malformed rounds (99 without host_call, 0 with host_call, >1 line) are `ExtError::Protocol`, denied/unknown methods `ExtError::HostCallDenied` | `crates/sovera-ext/src/{protocol,wasm_client}.rs`; protocol round-trip tests |
| CMP-6 | Host-call result smuggles data to a *different* extension or invoke (I/E) | **Implemented post-M5:** one invoke per `WasmClient` (serialised), frames strictly alternate, result routed only to the outstanding invoke | `crates/sovera-ext/src/wasm_client.rs` |

### 1.3 Lua sandbox (M5) and JS tier (M6, implemented post-M5)

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| SCR-1 | Lua script reaches OS/IO directly (S/E) | Safe stdlib only; `io`/`os`/`package`/`debug` additionally stripped as globals; every host call goes through `CapabilityGateway` first | `crates/sovera-ext/src/lua.rs`; `os_and_io_are_absent_from_the_sandbox` test |
| SCR-2 | Lua resource exhaustion (D) | 64 MiB VM memory limit, 10M instruction budget + 5 s wall clock via count hook, cancellation flag checked by hook and every host function; 16 MiB per-read/write/response cap | `crates/sovera-ext/src/lua.rs` (`LUA_MEMORY_LIMIT`, `INSTRUCTION_BUDGET`, `WALL_BUDGET`, `MAX_FS_BYTES`); `infinite_loop_is_killed_by_the_budget` |
| SCR-3 | Ungranted Lua capability acts anyway (E) | Deny-by-default gateway order: enabled → manifest scope → grant; denials audited in-chain (`ext.deny`) | `crates/sovera-ext/src/gateway.rs`; `ungranted_read_is_denied_and_audited`, `net_fetch_is_denied_by_default` |
| SCR-4 | Log channel floods or leaks (D/I) | Lua `log` messages truncated to 256 chars and audited, never echoed to a transcript | `crates/sovera-ext/src/lua.rs` (`ext.log` routing) |
| SCR-5 | **JS tier escapes its sandbox or inherits ambient authority** (S/E) | **Implemented post-M5 (ADR-0018 D2):** `JsHost` over `rquickjs` with 64 MiB limit, 5 s `AtomicBool` interrupt, script ≤ 4 MiB; only gateway-backed `sovera.fs.*`/`net.fetch`/`ui.palette.*`/`log` are registered; the *same* `HostCallHandler` authority as Lua and WASM callbacks; disable flips cancel + enabled-check; feature `js` is in `sovera-ext` defaults only, so companion/Android (`default-features = false`) builds never link it and load there as `TierNotImplemented` | `crates/sovera-ext/src/js.rs`; `crates/sovera-ext/Cargo.toml` feature gate |
| SCR-6 | C build of `rquickjs` breaks or silently vanishes on a desktop target (T) | ADR-0018 D5 recorded reversal: `cfg`-gate `js` off that target returning `TierNotImplemented`, recorded in the open — never a silent capability change. If triggered, amend this table | ADR-0018 D5 |

### 1.4 Registry transport (M6, implemented post-M5) over the M5 signed-index core

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| REG-1 | MITM serves a forged or altered index (T/S) | **Implemented post-M5 (ADR-0018 D2):** cleartext `http://` refused (`RegistryInsecureUrl`, injected test transports excepted); exact bytes verified Ed25519 against the pinned production pubkey **before** parse; unverified bytes are never parsed | `crates/sovera-ext/src/registry_transport.rs` over `crates/sovera-ext/src/registry.rs` (`verify_index_pinned`) |
| REG-2 | Server downgrades, redirects to cleartext, or serves an oversized body (T/D) | **Implemented post-M5:** redirects capped at 5 with downgrade refused, index ≤ 4 MiB, package ≤ 64 MiB with SHA-256 pinned to the signed entry; rustls transport (`UreqTransport`, `registry-http`) | `crates/sovera-ext/src/registry_transport.rs` |
| REG-3 | Transport failure tempts fallback to unverified cache (T) | **Implemented post-M5:** cached index is re-verified before use and the hit audited (`ext.registry_cache_hit` with age); otherwise fail closed | `crates/sovera-ext/src/registry_transport.rs` |
| REG-4 | SSRF via attacker-supplied registry URL reaching link-local/internal services (E) | **Implemented post-M5; accepted residual (documented here):** the URL comes from the user-configured index source the user explicitly installs from (user-chosen HTTPS endpoint); response-size caps (index ≤ 4 MiB, package ≤ 64 MiB), the 5-redirect cap and downgrade refusal bound the blast radius, and redirects to non-HTTPS are not followed. No broader egress policy exists today — treat this as an accepted risk of the user-chosen-endpoint design, not as SSRF-proofing | `crates/sovera-ext/src/registry_transport.rs` |
| REG-5 | Signed package swaps contents after index verification (T) | Existing M5 path unchanged: size + SHA-256 equality against the signed entry before install, manifest equality, grant prompt, audit | `crates/sovera-ext/src/registry.rs` (`install_from_index`) |

### 1.5 Signing keys and installer supply chain (keys exist; M6 packaging implemented as prepare-only)

| ID | Threat (STRIDE) | Mitigation | Where enforced |
|---|---|---|---|
| KEY-1 | Registry private key leaks or is committed (S/I) | Private key lives in gitignored `secrets/registry-ed25519.pem` locally and, for release artefact signing, in the `REGISTRY_ED25519_PEM` CI secret — `release.yml` decodes it to `$RUNNER_TEMP` (0600), signs artefacts + `SHA256SUMS`, and self-verifies against the pubkey **derived from that same PEM** before removing it. That self-derived check is a consistency check, not verification against an independently pinned key; the pinned fingerprint users should check against is the hex in `SECURITY.md` / `crates/sovera-ext/src/registry.rs` (`PRODUCTION_REGISTRY_PUBKEY`). Test fixtures use a fixed-seed test key injected explicitly, never the production key | `docs/registry-signing.md`; `.gitignore` (`/secrets/`); `crates/sovera-ext/src/registry.rs`; `.github/workflows/release.yml` (sign step) |
| KEY-2 | Stolen GPG/apt signing key forges repository metadata (S/T) | Fingerprint pinned (`1C23EA459E6BE0EDD6E862D221340396B1D04F73` in `packaging/apt/releaserc` `SignWith:`); the gated apt/rpm repo jobs verify the imported fingerprint matches the pin before signing and require `GPG_SIGNING_KEY` — under `publish=true` an absent key fails the job, otherwise the step is skipped with a summary note | `packaging/apt/releaserc`; `.github/workflows/release.yml` (apt-repo/rpm-repo jobs) |
| KEY-3 | Android signing identity mislabelled or silently debug-signed (S) | **Corrected 2026-12-11:** published alpha APKs are signed from the `ANDROID_KEYSTORE_*` CI secrets and labelled `CN=SOVERA GA` by `release.yml` (release notes + `MANIFEST.json`); the legacy M4 `CN=SOVERA Alpha` keystore is not the published identity. Residual risk: `android/app/build.gradle.kts` silently falls back to debug signing when any secret is absent, so an artefact's claimed signer must be checked with `apksigner verify --print-certs` (and `packaging/android/collect_apks.sh` asserts the signer DN against `SOVERA Alpha|SOVERA GA` when signing) | `docs/release-signing.md`; `SECURITY.md` (signing table); `packaging/android/collect_apks.sh` (signer DN assertion) |
| KEY-4 | Secret values reach logs via xtrace, `-P` properties or echoed env (I) | No `set -x` with secrets in scope; secrets step-scoped via `env:`, never `GITHUB_ENV`; decode to `$RUNNER_TEMP` (0600), SHA-256 check, only the file path exported; fork PRs build unsigned | `docs/release-signing.md` §CI; `.github/workflows/ci.yml` (`android-build` signing steps) |
| SUP-1 | Compromised or typosquatted dependency enters the graph (T) | Single `cargo-deny` gate (`deny.toml`, v2 semantics: vulnerability advisories always error; unmatched licences denied unless allowed; `unmaintained = "workspace"`; wildcards warn with allow-wildcard-paths = true; unknown registry/git sources = deny); the `security` job blocks merge and a green run is recorded in validation run 48374947318. New dependencies still require second review — the gate is necessary, not sufficient | Root `deny.toml`; `.github/workflows/ci.yml` `security` job; [`validation-2026-12-10.md`](validation-2026-12-10.md) |
| SUP-2 | Installer/artefact swapped between build and user (T) | **Implemented as prepare-only (ADR-0018 D1D):** the release workflow prepares tarballs/zips/NSIS installer/.deb/.rpm and, when `REGISTRY_ED25519_PEM` is configured, signs them via Ed25519 (`openssl pkeyutl -sign -rawin`), self-verifies (see KEY-1 caveat), and publishes `.sig` + signed `SHA256SUMS` only on a `publish=true` dispatch; NSIS is per-user (no admin); winget/Homebrew/Flathub/AUR submissions remain secret-gated/manual and no-op without tokens — prepared is not published | `packaging/`; `.github/workflows/release.yml` |
| SUP-3 | CI action or toolchain drifts underneath the build (T) | Toolchain pinned (`1.100.0` in every job + `rust-toolchain.toml`); all cargo commands `--locked`. Residual (pre-existing, M4 CI-1, still open): `uses:` pins are version tags / moving refs (e.g. `dtolnay/rust-toolchain@master`), **not** commit SHAs — recorded in `docs/m4-security.md` §4 and not fixed by M6; SHA-pinning is tracked release-integrity work for a later wave | `.github/workflows/ci.yml`; `docs/m4-security.md` §4 |
| SUP-4 | Cache poisoning across trust levels (T) | Pre-existing M4 control stands: caches keyed per job/toolchain, signing material never cached | `.github/workflows/ci.yml` (cache steps) |

## 2. Sign-off checklist

Status key: **done** = enforced and evidenced in this tree ·
**partial** = control exists but evidence/completion is outstanding ·
**handoff** = owner-arranged external work, not claimable by CI.

| # | Item | M6 status | Evidence / owner |
|---|---|---|---|
| 1 | `cargo audit` + `cargo deny` (licences + advisories) in CI; new-dependency PRs need a second reviewer and a "why this crate" note | **done (gate) / partial (process)** | `cargo-deny` gate done and recorded green: root `deny.toml` (v2 semantics — see §3.1) + blocking `security` job in `ci.yml`, green in validation run 48374947318 ([`validation-2026-12-10.md`](validation-2026-12-10.md)). ADR-0018 mandates this single gate, no separate `cargo audit` step. The UnRAR assessment (§3.2) is now recorded; `deny.toml`'s placeholder exceptions are DevOps-owned. Second-reviewer practice is a process rule — owner-enforced on PRs, not CI-claimable. |
| 2 | MSRV and toolchain pinned per release; reproducible builds for desktop CLI/TUI artefacts with a verification recipe | **partial** | Pinning done: Rust `1.100.0` in all CI jobs, `rust-toolchain.toml`, edition/MSRV in root `Cargo.toml`. Release artefacts carry `SHA256SUMS`/`MANIFEST.json` from the prepare job; a standalone reproducible-build recipe is not yet evidenced in-tree. |
| 3 | Per-release security checklist: threat-model delta review | **done** | This document (M5→M6 delta, §1, refreshed 2026-12-11). |
| 3a | …capability-file diff review | **partial** | The post-M5 surfaces (CMP-4/5/6, SCR-5, REG-1…4) are implemented in-tree (`js.rs`, `registry_transport.rs`, `protocol.rs`, gateway) and tabled in §1; this refresh re-read them against the landed code. A formal capability-file diff sign-off by a second reviewer is still outstanding. M5 baseline controls (gateway order, audit chain) are unchanged. |
| 3b | …audit-log spot check | **partial** | Audit chain and deny-path auditing are M5-verified (`store.verify_audit_chain()` in ext tests). M6 audited paths (host-call dispatch, registry cache hits) exist in-tree; a dated spot-check record is still outstanding. |
| 3c | …red-team of the prompt flows (GUI spoofing attempts) | **handoff** | Owner-arranged external/manual exercise; no CI job claims it. Unchanged from M4 posture. |
| 3d | …archive-bomb corpus re-run | **partial** | Bomb/traversal/symlink controls are unit-tested in-tree (`guard.rs`, `tar_backend.rs`, `mount.rs`). A dedicated hostile-corpus fixture run is not yet a CI artefact — track with fuzzing item below. |
| 4 | `SECURITY.md` with a private channel and 90-day disclosure policy; releases credit reporters | **done** | Root `SECURITY.md`: GitHub Security Advisories as the channel (no invented e-mail), supported versions = pre-alpha `main` only, key fingerprints, 90-day disclosure target with reporter crediting. |
| 5 | Continuous fuzzing in nightly CI: archive parsers, path/URI parsers, companion protocol schema boundary, PDK bridges, native-bridge inputs | **partial** | Not yet implemented as fuzz targets: `nightly.yml` is informational (iOS) today and carries no fuzz jobs. Existing mitigations are the size/depth caps in §1 plus deterministic protocol round-trip tests (`companion.rs`). Opening fuzz targets is tracked work; do not claim nightly fuzz coverage until targets land and run. |
| 6 | External security review | **handoff** | Owner-arranged. Nothing in CI substitutes for it; M6 sign-off records it as outstanding-but-owned, not done. |

**M6 sign-off statement (refreshed 2026-12-11):** the deny gate config,
`SECURITY.md`, this review and the CMP/SCR/REG baseline + post-M5
evidence are in-tree, and the first `security` job run is recorded
green (§3.1). Packaging/signing items are implemented as prepare-only
(§1.5). Outstanding and explicitly **not** claimed: fuzz coverage,
prompt-flow red-team, external review, reproducible-build recipe,
and the M6 accessibility sign-off (open item M6-A11Y-01,
[`m6-a11y-matrix.md`](m6-a11y-matrix.md)). Handoff items remain the
owner's explicit commitments.

## 3. `security` job, UnRAR assessment and licence-gate notes

### 3.1 First-run outcome and v2 semantics

The `security` job has run and is recorded green in validation run
48374947318 (`security` job success; see
[`validation-2026-12-10.md`](validation-2026-12-10.md) §0). For the
record, the gate is cargo-deny **v2** (`deny.toml` header): the v1
keys `vulnerability`, `unlicensed`, `default` and `copyleft` were
removed in v2 and error if present (vulnerability advisories always
error; unmatched licences are denied); `[[licenses.exceptions]]`
entries accept only `allow`/`name`/`version` — there is **no `reason`
field**; and `unmaintained` is already set to `"workspace"` in
`deny.toml` (not "warn" awaiting promotion — v2 has no warn level for
this check). Triage procedure for future failures is unchanged in
spirit: triage advisories by id (upgrade/remove, never silence by
editing `deny.toml` without a linked issue); confirm unlisted SPDX
ids against the published manifest before allowing; remove
non-crates.io sources rather than permitting them.

### 3.2 UnRAR commercial-use assessment (required before any shipped enablement)

Assessed 2026-12-11 against the vendored licence text
(`vendor/unrar/license.txt` in the `unrar_sys` 0.5.8 crate file from
crates.io; locked versions `unrar`/`unrar_sys` 0.5.8):

- **Wrapper metadata is not the operative licence.** Both wrapper
  crates declare `MIT OR Apache-2.0` on crates.io — already in the
  `deny.toml` allow-list — so the cargo-deny gate passes without ever
  seeing UnRAR's terms. The earlier "placeholder exceptions pending
  the crates.io expression" premise was therefore wrong; the real
  obligations are the bundled UnRAR freeware terms.
- **What the bundled terms permit:** UnRAR source "may be used in any
  software to handle RAR archives without limitations free of
  charge", distribution inside other packages is allowed, **provided**
  the full notice paragraph (starting "UnRAR source code…") is
  included in the licence/documentation and in source comments.
  It may **not** be used to build a RAR-compatible archiver or
  re-create the RAR compression algorithm. SOVERA's use is
  decompression-only (read/list/extract via `sovera-archive`'s `rar`
  backend; writes are `Unsupported`), which sits inside the
  permitted "handle RAR archives" scope and outside the archiver ban.
- **Commercial use:** the bundled text imposes no fee and no
  commercial-use prohibition for handling use; its only conditions
  are the notice paragraph, the no-archiver restriction, and the
  AS-IS warranty disclaimer. The required paragraph is reproduced
  verbatim in [`packaging/third-party-notices.md`](../packaging/third-party-notices.md).
- **Decision (current):** `rar` stays **opt-in and out of shipped
  builds** — no shipped face enables the feature; only the
  `archives-rar` CI job builds it. **Reassessment is required before
  enabling `rar` in any shipped build**: at that point, re-verify the
  locked `unrar_sys` version's bundled licence text, confirm the
  notice ships in the artefact, confirm decompression-only scope is
  unchanged, and record the new decision in an ADR. If the bundled
  terms ever change to restrict the intended use, drop the feature
  (ADR-0017 D3's own reversal: per-target build/licence failure →
  drop feature).
