# ADR-0018: M6 hardening, post-M5 extensions, i18n and packaging

Status: Accepted (owner decisions final, 2026-12) | Extends ADR-0012/0015/0017 | Baseline: M0–M5 complete, CI run 48326498003 green (18 jobs)

## Context and owner decisions

M5 shipped Lua and companion-isolated WASM guests, a global `GrantStore` (`crates/sovera-core/src/grants.rs`, keyed `(capability, scope)`), manifest∩global-grant enforcement, and a parse-only JS tier. The registry verifies signed-index installs but has no transport; the production Ed25519 pubkey is pinned (`79f657a2…354500e6`; private key gitignored in `secrets/registry-ed25519.pem`). GUI strings (~78 text, ~30 accessibility) in `gui/app/ui/app.slint` have zero `@tr`; release packaging is prepare-only.

Owner decisions, final: (1) post-M5 includes WASM guest→host callbacks, per-extension grants, a live registry transport client, and the full in-process JS tier behind a feature gate; the native loader stays a refuse-load stub for GA. (2) Performance sign-off uses the waiver route (D4). (3) GUI i18n is complete externalisation on Slint gettext; Rust faces get a frozen inventory plus break-glass log (full externalisation: M7). This amends the gitignored Fluent mandate: gettext is the source of truth; a Fluent mapping may layer later.

## D1 — Module map

### A. Hardening

- `deny.toml`: single `cargo-deny` gate (advisories, licences, bans, sources); new `security` job in `.github/workflows/ci.yml` blocks merge on failure.
- `SECURITY.md`: reporting, supported versions, key fingerprints. `docs/m6-security.md`: STRIDE delta M5→M6 (callback confused-deputy/loop abuse, JS sandbox escape, registry SSRF/downgrade, stolen signing keys, installer supply chain).
- Budget tests (published, not absolute-gated; D4): `crates/sovera-vfs/tests/budget_listing.rs` (P-L1), `crates/sovera-core/tests/budget_listing.rs` (P-L2), `crates/sovera-core/tests/budget_search.rs` (P-S1, result equality vs `rg`), `crates/sovera-preview/tests/budget_preview.rs` (P-P1), `crates/sovera-core/tests/budget_copy.rs` (P-X1–X3), `crates/sovera-ext/tests/budget_invoke.rs` (P-E1), `crates/sovera-extwasm/tests/budgets.rs` (P-B3 companion size/cold start, extwasm job); P-B1/P-B2 via `packaging/release/budget_sizes.sh` (release job). P-M2 GUI RSS: manual `VmRSS` procedure in `docs/m6-performance.md`, not CI-gated (waiver).
- `crates/sovera-theme/tests/contrast_lint.rs` (WCAG 4.5:1 text, 3:1 large/UI per token pair); `docs/m6-a11y-matrix.md` evidence matrix.

### B. Post-M5 extensions

- Per-extension grants: `crates/sovera-core/src/grants.rs` — `Grant{subject, capability, scope}`, `GrantStore::{check,grant,revoke,list}_subject`. `crates/sovera-ext/src/gateway.rs`: `CapabilityGateway::check(ext_id, cap, scope)`. `crates/sovera-ext/src/manager.rs`: `grant_extension(ext_id,cap,scope)`, `revoke_extension(...)`, `migrate_wildcard_grants(ext_id)`.
- Callbacks: `crates/sovera-ext/src/protocol.rs` gains v2 frames (D2); `crates/sovera-ext/src/wasm_client.rs` routes them; `crates/sovera-extwasm/src/guest.rs` implements two-phase re-invocation.
- JS tier: `crates/sovera-ext/src/js.rs`, `JsHost` over `rquickjs`, feature `js`. Decision: `default = ["lua", "js", "registry-http"]` on `sovera-ext` (desktop faces get JS); companion and Android GUI already use `default-features = false`, so JS and its C build never enter those builds — load there returns stable `TierNotImplemented`. One gate only: `crates/sovera-ext/Cargo.toml`.
- Registry transport: `crates/sovera-ext/src/registry_transport.rs` — trait `IndexTransport: Send + Sync { fn get(&self, url) -> Result<Vec<u8>, ExtError> }`, default `UreqTransport{agent}` (rustls, `registry-http`), `RegistryClient{transport, index_url, cache_dir}` (`fetch_index`/`fetch_package`); wired into `ExtensionManager::install_from_registry(index_url, id)` and CLI `sovera ext registry install` (`crates/sovera-term/src/ext.rs`).

### C. GUI i18n

- `gui/app/ui/app.slint`: every user-visible literal becomes `@tr("…")` (accessibility labels included); data identifiers passed to callbacks stay untranslated. Inventory baseline captured before conversion.
- `gui/app/build.rs`: `slint_build::CompilerConfiguration` with bundled translations from `gui/app/locales/<lang>/LC_MESSAGES/sovera-gui.po` for `en`, `de`, `fr`, `es`, `zh-CN`; absent locales directory falls back to a plain compile.
- `gui/app/src/i18n.rs`: `apply_locale(lang: &str) -> Result<(), I18nError>` wrapping the Slint 1.19 runtime API (`slint::init_translations!` / bundled-translation selection), locale from `SOVERA_GUI_LANG`, else `LANG`, else `en`. Handling of the spike: if runtime switching works, ship it; if Slint 1.19 only supports build-time locale selection, `build.rs` reads `SOVERA_GUI_LANG` at compile time and the limitation is recorded here with an M7 reversal — string externalisation itself is complete either way.
- `packaging/i18n/pseudo_localize.py`: generates the `pseudo` locale (accent-expanded, +30% length, ⟦-wrapped) from the `en` `.po`; the `i18n` CI job checks pseudo snapshots and 100% msgid coverage for de/fr/es/zh-CN against the inventory.
- `docs/i18n-strings.md`: full msgid inventory (string, context, location) plus an append-only FREEZE/break-glass log; `packaging/i18n/check_string_freeze.py` fails CI if a new hardcoded UI literal appears in the Rust faces (`crates/sovera-term`, `crates/sovera-tui`, `gui/app/src`) without a FREEZE entry.

### D. Packaging and release

All steps in `.github/workflows/release.yml`; secret-gated steps no-op with a summary note when secrets are absent.

- Windows: `packaging/windows/sovera.nsi`; `installer` job (Windows runner, `makensis`) builds per-user `Sovera-Setup.exe`. NSIS over cargo-wix/MSI: no per-machine admin; wingetcreate accepts NSIS. `packaging/winget/generate.py` renders manifests; wingetcreate submission gated on `WINGET_PAT`.
- Homebrew: `packaging/homebrew/sovera-formula.rb.tmpl` (source formula, CLI) beside the existing GUI cask; tap push gated on `HOMEBREW_TAP_PAT` / `HOMEBREW_TAP_REPO`.
- Debian/RPM: `packaging/debian/build_deb.sh` + `control.tmpl` (`dpkg-deb`); `packaging/rpm/build_rpm.sh` + `sovera.spec` (`rpmbuild`, `rpmsign`). Gated `apt-repo` job: reprepro (`packaging/apt/releaserc`, `SignWith: 1C23EA459E6BE0EDD6E862D221340396B1D04F73`). Gated `rpm-repo` job: `createrepo_c` + detached `gpg --detach-sign` over `repomd.xml`. Both require `GPG_SIGNING_KEY`/`GPG_PASSPHRASE` and verify the imported fingerprint matches the pinned value first; public key at `packaging/apt/repo-public-key.asc`.
- Flathub: `packaging/flatpak/sovera.yml`, `sovera.metainfo.xml`, `vendor.sh` (`cargo vendor` tarball, offline build); linted by the `packaging` job. AUR: `packaging/aur/PKGBUILD.tmpl` → `generate.py` → `PKGBUILD` + `.SRCINFO` (`cargo fetch --locked`, no vendoring). IzzyOnDroid: `packaging/android/fastlane/` metadata harvested from the tag in prepare, attached as `sovera-izzyonandroid-<tag>.zip`.
- Artefact signatures: prepare (gaining `contents: write` only for release creation) signs tarballs, zips, installer, `.deb`, `.rpm` via `openssl pkeyutl -sign -rawin` with `REGISTRY_ED25519_PEM` (owner source: gitignored `secrets/registry-ed25519.pem`), verifies against the pinned pubkey, publishes `.sig` + signed `SHA256SUMS`. Desktop stubs: macOS `codesign`/`notarytool` gated on `APPLE_ID`, `APPLE_APP_PASSWORD`, `APPLE_TEAM_ID`, `MACOS_CERT_P12`, `MACOS_CERT_PASSWORD`; Windows Azure `signtool` on `AZURE_ARTIFACT_SIGNING_ENDPOINT`, `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`. Android alpha/GA signing unchanged.

## D2 — Data flows

WASM callbacks. A wasmtime invocation cannot be paused mid-flight and WASI stdout is the result channel, so v1 is resumable two-phase; synchronous nested frames are rejected (D5).

```text
Guest exits 0 with single final result JSON (existing path), or writes one stdout line
  {"sovera_host_call":{seq,method,params[,resume_state]}} and exits 99.
guest.rs: exit 99 + one host_call line -> HostCallFrame{id, ext_id, seq, method, params,
  resume_state} to main (u32-LE JSON framing, existing).
WasmClient::call, awaiting the invoke result, reads frames: on HostCallFrame it calls
  HostCallHandler::dispatch(ext_id, &HostCall) implemented by CapabilityGateway
  (enabled -> manifest scope -> Grant(subject=ext_id), audited; Lua whitelist:
  fs.list/read/write/mkdir, net.fetch, ui.palette.*, log) and replies HostCallResultFrame.
guest.rs: re-invokes the guest fresh, payload merged {"sovera":{stage:"resume",
  callback_result:…}} plus resume_state; further exit-99 rounds loop.
Limits: ≤8 host calls/invoke (seq increasing), resume_state ≤256 KiB, params/result ≤16 MiB.
One 5 s budget spans all rounds (companion epoch deadline + host tokio timeout/hard kill).
Malformed round (99 without host_call, 0 with host_call, >1 line) -> ExtError::Protocol;
denied/unknown method -> ExtError::HostCallDenied. One invoke per WasmClient (serialised);
frames strictly alternate — host_call only while an invoke is outstanding, main only
answers — so no deadlock beyond the timeout.
```

Recorded limitation: guests must be stateless/resumable — continuation state travels only in `resume_state` via the follow-up payload. Reversal: wasmtime snapshot/resume or viable custom `sovera_host` linker imports → protocol v3 synchronous calls.

JS tier: `JsHost` (`rquickjs::Runtime`, 64 MiB limit, `AtomicBool` 5 s interrupt, script ≤4 MiB) registers only gateway-backed `sovera.fs.*`/`net.fetch`/`ui.palette.*`/`log` (`console.log` → log) and calls `sovera.invoke(payload)` for a JSON result — same `HostCallHandler` authority as Lua; disable flips cancel flag plus enabled-check. Native tier keeps `TierNotImplemented`.

Registry transport:

```text
RegistryClient::fetch_index(https_url)   (cleartext http refused: ExtError::RegistryInsecureUrl,
  except injected test transports; redirects capped at 5, downgrade refused, index ≤ 4 MiB)
  -> exact bytes -> Ed25519 verify vs pinned pubkey BEFORE parse (existing verify_index)
  -> on success cache exact verified bytes to <cache_dir>/registry/index.json
  -> fetch_package(entry): https, ≤ 64 MiB, sha256 == entry.sha256
  -> existing install path (manifest equality, grant prompt, audit).
Transport failure with a cached index: re-verify signature on the cached bytes, use it,
  audit ext.registry_cache_hit with its age; unverified bytes are never parsed.
```

## D3 — Migration safety

In `crates/sovera-core/src/grants.rs`, guarded by `PRAGMA user_version`: one transaction; inspect `PRAGMA table_info(grants)`; if `subject` is absent, `ALTER TABLE … ADD COLUMN subject TEXT NOT NULL DEFAULT '*'`, rebuild with PK `(subject, capability, scope)`, set the new `user_version`. Idempotent/resumable (rollback on interruption; re-run detects the column). Legacy rows become wildcard `'*'`. Gateway order unchanged: enabled (`ext.enabled.<id>`) → manifest scope → exact grant → wildcard. Wildcard reliance sets `needs_regrant`; `migrate_wildcard_grants(ext_id)` copies `'*'` rows to the extension on acceptance, never deleting the wildcard. Core checks use subject `"sovera:core"`.

## D4 — CI topology and performance waiver

Existing 18 jobs plus: `security` (D1A); `budgets` (ubuntu — budget tests tee `BUDGET name=… value=… unit=…` lines into `$GITHUB_STEP_SUMMARY`; only correctness gates, e.g. P-S1 equality vs `rg`; absolutes are published shared-runner measurements, labelled as such); `i18n` (pseudo + coverage + freeze); `packaging` validation (ubuntu+windows: deb/rpm dry-runs, NSIS build, winget render/validate, flatpak lint, AUR diff). Feature gates: extwasm and `android-ui` assert `rquickjs`/`mlua`/`ureq` absent from the companion/Android `cargo tree` (`default-features=false`); desktop faces use defaults.

> Waiver M6-PERF-01 (owner, 2026-12): D1/D2/M1 physical-device performance numbers are deferred to the M7 release candidate. M6 sign-off rests on CI correctness gates, published shared-runner measurements, and this recorded waiver; shared-runner absolutes are not device evidence and must not be cited as such. The same text is recorded in `docs/m6-performance.md`.

## D5 — Sequencing, risks, out of scope

```text
Hour 0: freeze protocol v2 frame types, Grant subject schema + API, apply_locale signature,
        secret env names (D1D). Baseline string inventory for C.
A (hardening) ────────────────┐
B (grants -> gateway -> callbacks/JS; transport in parallel) ─┼> integration: full CI green,
C (i18n conversion, independent of B) ─┤   budgets/i18n summaries published
D (packaging, on release prepare outputs) ─┘
```

Risks/reversals: resumable-guest burden (D2 reversal); `rquickjs` C build failing on a desktop target → `cfg`-gate `js` off there, returning `TierNotImplemented` (recorded, not silent); rustls size in desktop faces (accepted, measured); Slint locale spike failing → build-time fallback (D1C); NSIS rejected by winget → cargo-wix MSI; reprepro creep → single `bookworm` distribution. Rejected: synchronous nested-frame callbacks (invocations cannot pause; two-phase is the honest v1); companion-side grant enforcement (authority stays main-process: `Store`, audit chain, gateway); Fluent now (D1C); hand-rolled apt signing; cargo-wix now (per-machine MSI).

Out of scope: native tier loader; live registry hosting and channel submissions needing accounts/PATs (winget/Homebrew/Flathub/AUR/IzzyOnDroid submission itself — preparation and gated steps only); Apple Developer enrolment and Azure eligibility; physical-device performance evidence (waiver M6-PERF-01); Rust-face string externalisation beyond the frozen inventory; new archive formats.
