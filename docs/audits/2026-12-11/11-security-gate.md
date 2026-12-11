---
date: 2026-12-11
category: episodes
tags: [audit, security-gate]
status: draft
---

# SOVERA fix engagement — security verification gate (attack-the-fix review)

Owner: Security Lead. Role: security sign-off gate for the fix engagement
that followed `04-security-audit.md` (findings H1–H3, M1–M9), arbitrated
in `09-final-synthesis.md` and logged in
`00-orchestrator-plan-and-log.md`. Method: static review only, per owner
rule — no local builds, tests or compilations. Execution evidence is CI
run **48751921193** (read-only `gh` query: all 23 jobs `success` —
core ×5, gui-spike ×3, extwasm ×2, android-contract/build/ui, tui,
smoke, i18n, budgets ×2, archives-rar, docs, packaging ×2, security;
head `ee25697`). The tree moved during this review from the briefed
`025b3d9` to `1215eea` via three follow-up commits (QA gate report,
hook-budget doc honesty, CI step-name comments); the diff over that
range is doc/comment-only outside the audit reports themselves, so no
line evidence below is invalidated by the move — hooks.rs citations use
current line numbers. Secret values were never read or printed (names
only); `secrets/` was not opened.

## Verdict: PASS-WITH-ISSUES

The three original Highs and the substance of M1/M3/M6/M7/M8 are closed
in code and corroborated by a fully green CI run. I found **no Critical
and no High residual** that can bypass the sandbox, the consent gate,
the egress policy, the archive caps, the audit chain, the pinned
verification, or the Android signing guard. What remains is four
Medium residuals (all documented in-code or requiring a local/network
adversary position), eight Low and three Info items, itemised in §10.
This is a PASS-WITH-ISSUES for the pre-alpha release gate. For GA, the
open custody decision in §9 (production registry key still signs in CI)
needs an owner decision first — that item is a stated deviation from
`docs/registry-signing.md`, not a silent regression.

| Severity | Count |
|---|---|
| Critical | 0 |
| High | 0 |
| Medium | 4 |
| Low | 8 |
| Info | 3 |

## 1. Grant canonicalisation — traversal spellings, Windows forms, checked == opened

**Attack result: the deterministic traversal class (original H1) is
closed; residuals are the documented symlink TOCTOU (SG-M1) and
Windows-only differentials (SG-L1).**

Evidence chain, as built:

- `VfsPath::parse` now canonicalises every local form lexically
  (`crates/sovera-vfs/src/path.rs:63-68`, applied at `:147` for
  `sovera://local/…` and `:164` for plain paths; `VfsPath::local` at
  `:314-319`; resolver `resolve_path_segments` at `:603-619` drops
  `.`/empty and pops on `..`, clamping absolutes at the root/pinned
  authority and keeping leading `..` only for relatives). Archive
  inners still reject `.`/`..`/backslash outright (`:531-545`), SAF
  payloads stay opaque (`:92-108`).
- Scope matching canonicalises **both** sides before comparing
  (`crates/sovera-core/src/grants.rs:560-577`), the `/**` rule then
  requires a `/` boundary (`:582-589`), so `/docs-evil` and
  `/./docs/../docs-evil/x` fail (tests `:721-774`, `check_subject`
  regression `:777-809`). Duplicate separators and trailing slashes
  collapse identically on both sides (`:753-759`).
- The gateway checks exactly the path it opens: `checked_fs_path`
  parses, selects the backend, resolves local symlinks, then runs
  `gateway.check(…, vpath.as_str())` and returns that same `vpath`
  (`crates/sovera-ext/src/gateway.rs:148-160`); the fs helpers open
  the returned value (`:267-275` read, `:326-334` write, `:350-358`
  mkdir). The capability value's own scope string is advisory only
  (`:740-745`); the declared-scope step runs the same canonical
  `scope_matches` (`:772-788`). `LocalBackend` opens
  `Path::new(vpath.as_str())` (`crates/sovera-vfs/src/local.rs:242-250`,
  rejecting foreign `://` schemes) via `File::open` (`:218-227`) /
  `File::create` (`:229-238`) — one string, checked and opened.
- Local URI unfolding is symmetric and authority-safe:
  `strip_local_uri_prefix` (`grants.rs:486-495`) maps
  `sovera://local` → `/` and `sovera://local/<rest>` → `<rest>`
  **only** when the remainder starts with `/`. Attack spellings fail
  closed on both sides: `sovera://localdocs/…` is left untouched by
  the scope matcher (test `grants.rs:679`) and rejected by
  `VfsPath::parse` as an unsupported scheme (`path.rs:133-136`);
  `sovera://local@evil/…` parses scheme `local@evil` → unsupported;
  upper-case `SOVERA://LOCAL/…` likewise never matches a bare grant.
  Conversely `sovera://archive/<oid>/…` can never satisfy a local
  scope (pinned authority in canonicalisation, test
  `grants.rs:675-678`), and archive inner `../`/`..\\` spellings are
  rejected at parse before any backend selection.
- Windows branch (`path.rs:368-413`, `:573-595`): `\` is a separator
  only under `#[cfg(windows)]`; `strip_extended_length_prefix` folds
  `\\?\C:\…` drive forms to `C:\…` so extended and plain spellings
  canonicalise identically (test `path.rs:1034-1052`,
  `grants.rs:682-692` incl. `C:\data\**` and `\\**` scopes,
  `grants.rs:501-523`). Drive-relative `C:foo` keeps relative
  semantics (`path.rs:371-389`): `C:data/…` cannot match a
  `C:/data/**` scope, and `C:/data/../etc` canonicalises to `C:/etc`
  on either separator. UNC spellings keep a verbatim form
  (`path.rs:395-402`): backslash `..` inside a UNC string is *not*
  resolved by the checker, but the scope matcher then fails closed —
  the remainder after a verbatim prefix starts with `\`, not `/`,
  so `scope_prefix_contains` denies (`grants.rs:588`); a mixed
  `//server/share/../evil` resolves to `/server/evil` and denies
  against any `//server/share/**` grant. `\\?\UNC\…` and `\\.\…`
  device spellings are never folded to a drive path and only ever
  match a verbatim user-granted spelling.

## 2. `ext install` consent gate; doctor/invoke tiers

**Attack result: no install-side path grants or enables without
`--yes-grant-all`. The one deliberate exception is update semantics
(SG-L2). Invoke id-traversal is closed in depth.**

- Local install: `install_with` prints capabilities and installs
  **nothing** when `dry_run || !grant_all`
  (`crates/sovera-term/src/ext.rs:443-459`); the grant+enable calls
  exist only below that gate (`:460-466`). Registry file install
  mirrors it (`:895-905` gate, grant/enable `:913-916`); network
  registry install mirrors it again (`:1011-1021` gate, `:1025-1028`
  grant/enable) on top of `ExtensionManager::install_from_registry`,
  which itself never grants (`crates/sovera-ext/src/manager.rs:452-454`,
  pinned by test `registry_transport.rs:540-545`).
- `ext enable` (`ext.rs:526-558`) flips the enabled flag only; every
  host call still needs a per-subject user grant at the gateway
  (`gateway.rs:789-797`) — except scopeless `ui.palette`, which is
  steps 1–2 by design (`gateway.rs:18-19`). Enabling alone therefore
  buys no filesystem/network access.
- `doctor` is read-only: it probes for an executable companion and
  reports; absence exits 5 via `CliError::Partial`
  (`ext.rs:1128-1160`). The `$SOVERA_EXTWASM` override remains an
  operator-trusted environment input (original L9, unchanged) — it
  selects the companion binary, never an extension's authority.
- Invoke: `ExtensionManager::invoke` requires a known manifest,
  a loadable tier, and `gateway.is_enabled(id)` before any entry
  resolution (`manager.rs:595-608`), audits the deny (`:600-606`),
  and the entry artefact must canonicalise inside the extension's
  own directory (`entry_path`, `:533-551`: `validate_path_safe_id`
  at `:873-886` rejects `/`, `\`, `..`, `.`, NUL; `Path::starts_with`
  is component-wise, so sibling `…/id-evil` fails). Id traversal
  (`../x`) matches no manifest by exact string (`:595-597`); even a
  hand-planted manifest whose id is `../x.y` (which
  `parse_manifest`'s weak id check permits — dot + no whitespace,
  `crates/sovera-ext/src/lib.rs:158-163`) is refused at
  `entry_path` and at `remove` (`manager.rs:313`), and registry
  installs re-validate the entry id (`registry.rs:153-164`) plus
  manifest/entry equality (`:279-289`). I also traced
  `entry_of` (`ext.rs:271-284`): its disk fallback checks `/`/`\`/NUL
  but not `.`/`..`; it is reachable only after `manager.info(id)`
  succeeds and, for a registered manifest, returns a string only —
  no execution path. Not a bypass; defence-in-depth nit at most.

## 3. `net.fetch` egress

**Attack result: fail-closed as documented, with the honestly-stated
DNS-rebinding window as the one Medium residual (SG-M2).**

- Order per tier: gateway scope/grant check first
  (`crates/sovera-ext/src/lua.rs:383-388`; JSON dispatch
  `gateway.rs:935-939`), then `host_net_fetch` re-parses from scratch
  (`gateway.rs:398-423`): control/space bytes refused (`:399`),
  any `http://` refused even if granted (`:403-407`, test
  `:1634-1676`), non-https refused (`:408-412`), userinfo `@`
  refused (`:415-419`), authority parsed strictly — bracketed IPv6
  validated as an IP literal, port 0/non-numeric/multi-colon hosts
  refused (`:473-510`).
- Egress: `resolve_and_check_egress` collects **all** answers and
  refuses if *any* is non-global (`:516-533`, empty answer set =
  refuse). The CIDR table (`:571-586`) covers `0.0.0.0/8`, private,
  loopback, CGNAT `100.64/10`, link-local incl. `169.254.169.254`,
  benchmarking, documentation and `224/4`+; IPv6 non-global is
  everything outside `2000::/3` plus documentation/Teredo/6to4/
  ORCHIDv2 inside it, and `::ffff:a.b.c.d` is judged by the embedded
  IPv4 (`:540-568`), so mapped-loopback cannot smuggle. Integer/
  octal/short IPv4 spellings decode through the system resolver into
  the checked `SocketAddr`s; a spelling the resolver rejects errors
  before any dial (`:517-520`). There is deliberately no
  "scope named it" exception (`:379-385`).
- Fetch: rustls `ureq`, `https_only(true)`, `max_redirects(0)`,
  one 5 s global timeout, 2xx-only, 16 MiB body cap
  (`:428-456`); without the `registry-http` feature every fetch
  fails closed (`:460-467`). A redirect to a private host is thus
  not followable at all. Scope-level smuggles also fail: a `:port`
  suffix or userinfo breaks the pinned-authority prefix match in
  canonicalisation (tests `grants.rs:740-747`), and percent-encoded
  hosts fail resolution. Residual: the checked addresses are
  discarded (`let _resolved`, `:421`) and `ureq` re-resolves —
  a TTL-0 rebinding flip between the two lookups is not excluded,
  exactly as documented at `:391-397`. TLS-to-a-private-IP still
  needs a valid certificate for the granted hostname, which bounds
  (but does not remove) the impact. The registry transport is a
  separate path (signature-verify-before-parse and package
  hash-checks bind content; `registry_transport.rs:184-244`) and
  carries no IP egress check — a malicious index URL can make the
  client *request* an internal https endpoint, but unverifiable
  bytes are never parsed or installed.

## 4. Archive caps, duplicates, nested temp, zip symlinks

**Attack result: caps are enforced before allocation on every
in-tree path I could trace; duplicate policy is consistent except for
the 7z locator shortcut (SG-L4); repack retained-sum is SG-M3.**

- Mount-time: every driver checks per-entry size at index time
  before reading entry bytes — zip (`zip_backend.rs:229`), tar
  (`tar_backend.rs:226`), 7z (`sevenz_backend.rs:90`), rar
  (`rar_backend.rs:82`), ISO (`iso_backend.rs:236`) — entry count
  per driver, then `check_bomb` applies the absolute 4 GiB total cap
  at any ratio and the 100× ratio test above a 16 MiB floor as
  separate thresholds (`guard.rs:119-134`, `mount.rs:393-401`).
  The original ~900 MiB-at-≤100× and ~2 GiB-just-under-100× bypasses
  now trip one threshold or the other (tests `guard.rs:303-357`).
- Buffered reads: drivers refuse `entry.size > max_bytes` before
  opening anything (zip `zip_backend.rs:242-247`, tar `:267-272`,
  7z `:122-127`, rar `:113-118`, iso `:334-339`) and accumulation
  itself is chunk-bounded through `CountingReader`/`read_capped_limited`
  (`lib.rs:301-325`), so an over-producing decoder cannot grow the
  buffer past the cap. Streaming drivers (zip/tar/iso) produce
  32 KiB chunks over a bounded channel (`lib.rs:358-362`);
  non-streaming drivers (7z/rar) are refused above the 64 MiB
  buffered cap at the backend (`backend.rs:620-627`). RAR's
  whole-entry C++ allocation in `current.read()` is bounded because
  equality with the indexed size (≤ cap) is verified immediately
  before the call (`rar_backend.rs:150-158`). 7z accumulation is
  bounded per chunk with overflow-drain (`sevenz_backend.rs:148-192`);
  whether sevenz-rust2 internally materialises a whole solid folder
  before yielding its first stream cannot be proven statically —
  SG-L4.
- ISO: directory extents are bounds-checked against the real image
  length before any read (`iso_backend.rs:188-193`), streamed one
  2 KiB sector at a time (`:197-201`), `read_at` refuses
  out-of-image lengths before allocating (`:55-71`), visited
  extents break cycles (`:182-187`), file extents are re-bounded at
  open (`:351-356`), multi-extent files refuse the mount (`:229-235`).
- Duplicates: index is last-wins with the winner's locator recorded
  (`index.rs:107-135`). Readers follow the locator and re-validate
  name (and size, for rar): zip `by_index(offset)` + name check
  (`zip_backend.rs:130-140`), tar `raw_header_position` + name check
  (`tar_backend.rs:160-176`), rar recorded position + name/size
  checks (`rar_backend.rs:124-157`), ISO extent offset
  (`iso_backend.rs:351-367`). 7z is the exception: it ignores
  `entry.offset` and returns the last name-matching occurrence
  (`sevenz_backend.rs:143-192`) — behaviourally equal on an
  unchanged file, but not the locator read the crate docs claim
  (`lib.rs:44-47`); SG-L4.
- Nested temp: unique `<oid>-<pid>-<n>` dir, canonical-escape check
  against the temp root before writing, `create_new` file with
  0600 on Unix (`mount.rs:301-337`), buffered-cap refusal before
  materialisation (`:292-299`), depth ≤ 3 (`:266-268`). Residual
  persistence/race is SG-L8. Repack temps use `create_new` beside
  the source (`write.rs:280-285`, journal `:554-558`), so a
  pre-planted symlink at the temp path fails instead of being
  written through.
- Zip symlinks: recognised via unix mode at index
  (`zip_backend.rs:197-199`), never followed on read or write
  (`backend.rs:591-595`, `:646-650`), and preserved on repack via
  `add_symlink` with `zip_link_mode` restoring `S_IFLNK`
  (`zip_backend.rs:110-117`, `:308-314`; `unix_permissions` masks
  type bits, `add_symlink` re-adds them). Targets that are not
  non-empty UTF-8 stay regular-file bytes (`write.rs:82-86`) — no
  silent link creation from arbitrary payload beyond what the
  original archive already declared.

## 5. Queued hook audit

**Attack result: chain integrity and grant synchronicity hold;
loss/reordering is confined to observability rows (SG-L5).**

- Design: one FIFO writer thread owns the same locked connection
  and the same `append_audit_conn` tail-read-insert under one lock
  (`store.rs:393-419`, `:423-438`), so sync and queued appends can
  interleave but can never fork the chain — `verify_audit_chain`
  recomputes over committed rows only after an explicit flush
  (`:352-357`), which is a true FIFO barrier for rows enqueued
  before it (`:338-345`). Spawn failure falls back to synchronous
  append (`:330-332`); clean `Drop` closes the channel (buffered
  messages still deliver in order) and joins the writer
  (`:440-453`). No retry/duplication logic exists to double-write.
- Synchronicity: the *only* queued callers in the tree are the two
  `ExtensionHooks` decisions (`manager.rs:857-869` via
  `gateway.rs:733-735`); grant/revoke writes execute synchronously
  in `GrantStore` before their (synchronous) audit rows
  (`manager.rs:361-366`, `:386-394`), and gateway invoke/deny rows
  stay synchronous (`gateway.rs:722-724`, `:798`). Hook rows are
  observability-only by construction — `ExtensionHooks` always
  returns `Allow` and documents that no veto policy exists yet
  (`manager.rs:832-837`).
- Residual (SG-L5): writer-thread INSERT errors are swallowed
  (`store.rs:406`), a dead writer makes later sends drop silently
  (`:324`) and flush a no-op (`:341-343`) after which verification
  passes over the partial chain; and a queued row can land *after*
  a later synchronous row (chain-valid, event order inverted).
  Process death before flush loses queued rows — all documented at
  `:311-313`. None of this weakens grant enforcement.

## 6. Hook budget, start-aware accounting

**Attack result: a slow hook is bounded decision-wise; the only
residuals are zombie tasks and per-hook (not per-plan) latency
(SG-L6).**

`run_hook` (`crates/sovera-core/src/hooks.rs:129-149`) spawns the
call on a blocking thread, waits ≤500 ms for the task's start
signal (queue wait bounded, fail-closed), then waits ≤500 ms for
the decision from task start. `SlowBefore(1500ms)` therefore
returns `timed_out` at ~500 ms of execution, `before_op_all`
aborts the plan and nothing is copied (test `:301-319`, asserting
elapsed < 1400 ms and destination absent — green in CI run
48751921193); `after_op` overruns degrade to journal warnings by
design (`:330-344`). Worst-case decision latency is ~2×500 ms plus
epsilon (one budget per phase), now stated honestly at
`hooks.rs:29-35`. A timed-out blocking task cannot be killed and
keeps running detached (`:115-128` docs) — its late side effects
(e.g. a queued audit row) can still land after the abort; repeated
zombie hooks can saturate the blocking pool, after which later
hooks fail closed at the start-wait phase (availability, not
integrity). Budget is per hook, sequential across the hook list
(`:149-160`).

## 7. CI / release

**Attack result: pins are real SHAs (spot-checked live), registry
verification is fail-closed in both sign and verify paths, the
unsigned escape is confined as intended. Residuals SG-M4 (key
custody, §9), SG-L7 (unpinned tool downloads).**

- Pinning: all 83 `uses:` lines across the three workflows match
  `token@[0-9a-f]{40}` (grep-verified; 11 unique actions). Spot
  checks against the live GitHub API (2026-12-11): `actions/checkout`
  tag `v5` ≡ pinned `fbc6f399…`; `dtolnay/rust-toolchain` branch
  `master` ≡ pinned `d915a31d…` (the pin is that commit, immutable
  even though the branch moves); `Swatinem/rust-cache` annotated
  tag `v2` dereferences to pinned commit `d1527c8f…` (2.9.3);
  `actions/upload-artifact` `v4` ≡ pinned `ea165f8d…`;
  `actions/setup-java` `v4` ≡ pinned `cf277c60…`;
  `actions/download-artifact` `v4` ≡ pinned `d3f86a10…`.
  Dependabot tracks the comments for bumps.
- Registry Ed25519: the signing step derives the pubkey from the
  secret PEM, **compares its last 32 bytes to the pinned hex and
  exits 1 before signing on mismatch** (`release.yml:1270-1276`),
  builds the verification key *from the pinned hex* (`:1278-1286`),
  verifies every signature against that pinned key immediately
  (`:1297-1298`, `:1400-1401`, `:1427-1429`; `set -euo pipefail`
  at `:1258` makes any openssl failure fatal). The verify step
  independently re-derives the staged pubkey and refuses on
  mismatch (`:1506-1512`), verifies `SHA256SUMS.sig` (`:1513`)
  and every `.sig` sidecar (`:1515-1519`), fails on zero
  signatures (`:1520-1523`), and fails the whole run under
  `publish=true` if the key was absent (`:1449-1452`, backed by
  preflight at `:111-117`). The pinned hex matches the in-code
  `PRODUCTION_REGISTRY_PUBKEY` bytes (`registry.rs:39-42`).
  Secret hygiene: presence booleans only (`:92-98`), no `set -x`
  anywhere (grep hits are comments), passwords reach apksigner via
  `env:` sources (`collect_apks.sh:58-59`), keystore decode is
  `chmod 600` + SHA-256-checked with only the path exported to
  `GITHUB_ENV` (`release.yml:394-402`, `ci.yml:948-956`).
- `persist-credentials`: 24 of 25 checkouts set `false`. The single
  exception is the Homebrew tap checkout (`release.yml:978-990`),
  documented inline: the immediately following step must `git push`
  with that PAT, the job ends right after, runner is ephemeral.
  Justified; bounded to that job.
- Android signing: the Gradle guard refuses any task graph
  containing a `Release` task without signing inputs unless the
  explicit `-PsoveraAllowUnsignedRelease=true` opt-in is given
  (`build.gradle.kts:99-108`, `:170-182`), the release build type
  never falls back to the debug config (`:251-255`), and the
  opt-in is inert when signing inputs *are* present (`:251`).
  Reachability is exactly as intended: CI push assembly only
  (`ci.yml:918`, unsigned APKs then signed-or-fail-closed by
  `collect_apks.sh:52-97` when secrets exist), and the release
  workflow's `publish=false` rehearsal conditional
  (`release.yml:437-441`) — under `publish=true` no escape flag is
  passed and preflight has already required all five signing
  secrets. Decoded-keystore handling: `createTempDirectory` +
  POSIX tightening to `rwx------`/`rw-------` (`build.gradle.kts:121-143`),
  deletion on `buildFinished` success or failure (`:157-163`).

## 8. SAF / Android

**Attack result: a revoked WRITE cannot read as granted; a11y and
cleartext postures are explicit. Residuals are session-cap staleness
between reconciliations (SG-I1, backstopped by Java).**

- `grantedFlags` (`SafBridge.java:1008-1027`) is recomputed live on
  every probe as the union of (a) persisted bits for the exact URI
  and its tree ancestor (`:1030-1044`, ancestor derived by
  `treeAncestor` at `:958-974` and matched by exact `Uri.equals`),
  and (b) per-mode live `checkUriPermission` for URI and ancestor
  (`:1046-1057`). Bits are probed **independently per mode** — READ
  unioned from READ sources, WRITE from WRITE sources — so no
  combination manufactures WRITE from a read-only grant; when the
  system revokes WRITE, both the persisted entry and the live check
  lose the bit, and every Java mutation re-probes via
  `requirePermission` (`:1059-1064`; call sites `:821`, `:836`,
  `:862`, `:882-883`). `persist()` takes only live-held bits and
  surfaces refusal as a typed failure (`:748-761`); `deliver()`
  likewise cancels instead of reporting a masked success
  (`:399-426`). `release()` derives the exact persisted mode mask
  from `isReadPermission()/isWritePermission()` — no invented
  combined-mode getter (`:788-812`). Rust-side, reconciliation
  *rebuilds* caps from the retained set and its live flags rather
  than merging (`gui/android/src/seams.rs:251-263`;
  `bridge.rs:576-594`), so revoking the last write-capable root
  shrinks `write` back to false; dropped roots are handed back to
  the system (`bridge.rs:580-593`, `saf.rs:421-435`). The
  picker-delivery path still *merges* caps (`seams.rs:212-218`,
  `bridge.rs:522`) — SG-I1.
- A11y: both layers guard API 29 — Java checks
  `SDK_INT >= Q` before `getAccessibilityDelegate()`
  (`A11yBridge.java:68-69`), and the Rust JNI entry reads
  `Build$VERSION.SDK_INT` and declines below 29 before constructing
  the adapter whose posted callback would call the API-29 delegate
  methods (`gui/native/src/android/a11y.rs:197-259`). On API 26–28
  injection declines gracefully (`false` to Java, data-free log)
  instead of panicking across the boundary.
- Cleartext: `usesCleartextTraffic="false"` (manifest `:16`) plus an
  explicit network-security-config denying cleartext with system
  trust anchors only; the manifest carries zero
  `<uses-permission>` elements (no INTERNET), `allowBackup="false"`.

## 9. Known residual — production registry key custody in CI

Required statement, plainly: **the production registry Ed25519
private key still signs in CI.** The signing step in
`prepare-release` (the sole `contents: write` job,
`release.yml:1021-1022`) decodes `REGISTRY_ED25519_PEM` and signs
every flat artefact, `MANIFEST.json` and `SHA256SUMS`
(`release.yml:1255-1301`, `:1400-1429`). What the fix changed is
*verification*: the derived public half must equal the pubkey
pinned in `crates/sovera-ext/src/registry.rs` or the job exits
before signing, and every signature is verified against that
pinned key — the old self-referential derivation is gone
(`release.yml:1217-1245` comment block states the deviation from
`docs/registry-signing.md` in so many words). What the fix did
**not** change: the same key anchors two trust domains (signed
registry indexes users verify in `verify_index_pinned`, and
release artefacts), and custody of that key now sits in GitHub
Actions secrets inside the only write-capable job. One compromised
secret (or one compromised pinned action in that job) forges both
domains. This is SG-M4. My gate input: acceptable for pre-alpha
with the deviation documented in-workflow, screenshots of green
non-publish rehearsals, and manual `publish` dispatch; **not
acceptable as the GA custody story**. Remediation (owner decision,
already recorded in the fix log): provision a dedicated
artefact-signing key pinned in the workflow, or take the registry
key out of CI entirely and sign offline.

## 10. Residual findings (severity-ordered)

Counts: Critical 0 · High 0 · Medium 4 · Low 8 · Info 3.

### Medium

- **SG-M1 — Symlink TOCTOU between gateway resolution and backend
  open (documented residual).** The walk resolves components
  through backend metadata (`gateway.rs:182-255`, ≤40 substitutions,
  fail-closed on unreadable link targets at `:218-223`), ends the
  walk at the first unreadable/missing component (`:214-215` —
  the normal write-target case), and the backend opens afterwards
  (`gateway.rs:274-275`, `:334`). A local attacker who swaps a
  component for a symlink in that window escapes the checked path;
  the docs state this honestly (`gateway.rs:30-42`, `:175-181`;
  `grants.rs:346-354`). Path-based checking also cannot see a
  hardlink planted inside a granted tree (`local.rs:73-74`
  advertises hardlink support). Requires a local-attacker race —
  hence Medium, not High. Fix direction: `openat2`-style no-follow
  resolution in `LocalBackend`, or fd-based checked opens.
- **SG-M2 — `net.fetch` DNS-rebinding window.** Checked addresses
  are discarded (`gateway.rs:421`); `ureq` re-resolves at dial
  time (`:436-439`). A hostile authoritative server flipping
  answers between the check and the connect reaches a non-global
  address over TLS. Documented at `:391-397`. Fix direction:
  pin the checked `SocketAddr` into the dial (needs a `ureq`
  hook or a hand-rolled rustls dial).
- **SG-M3 — Archive repack retained-sum memory; symlink payloads
  excluded from bomb total.** `total_uncompressed()` counts only
  `File` entries (`index.rs:219-225`), so `check_bomb` at mount
  (`mount.rs:398-401`) never sees zip symlink target payloads
  (per-entry ≤1 GiB still applies). Any write op repacks: the
  repack loop reads *every* untouched entry into one retained
  `Vec<WriteEntry>` (`write.rs:290-370`; symlink bytes read at the
  1 GiB per-entry cap `:344-345`, converted targets retained;
  backend rename additionally retains affected entries at the
  64 MiB buffered cap in `backend.rs:458-482`). Per-entry caps do
  not bound the retained sum: file payloads are bounded only by
  the 4 GiB mount total, symlink payloads by neither. A crafted
  zip with many large symlink entries, renamed/edited by the
  victim, drives multi-GiB allocation. (Streaming single-pass
  repack was already recorded as deferred in the fix log; the
  symlink-accounting gap is the new part.) Fix direction: count
  symlink/dir sizes in the bomb total, and stream repacks.
- **SG-M4 — Production registry key custody in CI (known residual,
  §9).** Same Ed25519 key signs registry indexes and release
  artefacts from the sole `contents: write` job
  (`release.yml:1021-1022`, `:1255-1301`). Verification is now
  genuinely pinned (§7); custody and key-reuse are unchanged and
  contradict `docs/registry-signing.md`. Fix direction: dedicated
  artefact key or offline registry signing (owner decision).

### Low

- **SG-L1 — Windows-only checker/opener differentials not modelled.**
  (a) The symlink walk treats only `/`-leading targets as absolute
  (`gateway.rs:233-239`): a backslash/drive/UNC link target on
  Windows is joined under the parent and canonicalises to a
  nonsense in-scope path — fails closed at open, but
  checked≠intended-target. (b) `resolve_path_segments`
  (`path.rs:603-619`) matches components exactly; Win32
  DOS-namespace behaviours (trailing dot/space trimming, 8.3 short
  aliases, `name:stream` ADS syntax) are not folded — a
  `..␣`-style component or short-name symlink needs a Windows
  runtime probe to confirm; static code cannot exclude it.
  (c) Forward-slash UNC `//server/share/…` collapses to
  `/server/share/…` (`path.rs:403-408`), which `Path::new` on
  Windows reads as current-drive-rooted, not UNC — intent
  confusion bounded by the lexical prefix.
- **SG-L2 — `ext update` without `--yes-grant-all` still replaces
  code and restores the previous enabled state.**
  `update_with` installs unconditionally (only `--dry-run`
  previews), grants new scopes only with the flag, and calls
  `set_enabled(previous.enabled)` (`ext.rs:610-631`). New/widened
  scopes correctly deny until granted (manifest intersection,
  `gateway.rs:772-788`), so this widens no grant — but a previously
  enabled extension's code is swapped and immediately re-enabled
  under its old grants without fresh consent. The clap help
  documents the grant half only (`main.rs:391-394`). Fix direction:
  disable on update unless `--yes-grant-all`, or state the
  code-replacement semantics in help/output.
- **SG-L3 — Preview ZIP listing remains count-unbounded.**
  `archive_entries` collects every member name from the 64 MiB
  head into a `Vec<String>` with no count cap
  (`crates/sovera-preview/src/render.rs:232-236`; head bound at
  `:15`, `:25`). Millions of tiny names in a ≤64 MiB crafted zip
  amplify to several hundred MiB transiently on mere preview
  selection. Unchanged from original L2. Fix: `.take(200_000)`
  parity with the mount guard.
- **SG-L4 — 7z reads by name, not locator; library-internal
  buffering unverified.** `read_entry` ignores the recorded
  `entry.offset` and returns the last normalised-name match
  (`sevenz_backend.rs:143-192`), contrary to the crate-wide
  locator claim (`lib.rs:44-47`); equivalent on an unchanged file,
  and backend paths verify the source stamp first
  (`backend.rs:104-106`, `mount.rs:289`), but a direct driver
  caller mixing index/read across a file change can be served a
  different occurrence than indexed. Separately, sevenz-rust2's
  `for_each_entries` may buffer a solid folder internally before
  streaming — in-tree accumulation is bounded (`:148-164`), the
  pre-stream library allocation is not statically provable.
- **SG-L5 — Queued audit rows can be lost or land out of event
  order vs synchronous rows.** Writer INSERT errors swallowed
  (`store.rs:406`); send-to-dead-writer drops silently (`:324`);
  flush against a dead writer no-ops and verification then passes
  over the partial chain (`:341-356`); queued rows can chain after
  later sync rows (integrity preserved, order inverted). Hook rows
  only — grant/revoke/invoke rows are synchronous (§5).
- **SG-L6 — Hook timeouts leave detached zombie tasks; budget is
  per-hook, two-phase.** Timed-out blocking hooks keep running and
  can land late side effects after the abort (`hooks.rs:115-128`);
  repeated zombies can exhaust the blocking pool so later hooks
  fail closed (availability). Decision latency worst case is
  ~2×500 ms + epsilon, now documented (`hooks.rs:29-35`).
- **SG-L7 — Unpinned executable tool downloads remain.** `pip
  install pyyaml` (`ci.yml:284`), Javy CLI fetched by `curl` with
  no checksum and executed (`ci.yml:684-688`; version-pinned URL
  only), and `pip install wingetcreate` unpinned, executed with
  `WINGET_PAT` in env (`release.yml:661-672`). Jobs are
  `contents: read`; wingetcreate is the sensitive one (PAT-bearing).
  Fix: pin versions/hashes (original L8, otherwise unchanged).
- **SG-L8 — Nested-archive temp files persist; canonical check has
  a residual race.** Materialisations are `create_new` + 0600 in a
  pid/counter-unique dir with an escape check after
  `create_dir_all` (`mount.rs:301-337`): a pre-planted symlink
  escaping the temp root is refused, but a symlink target *inside*
  the temp root passes, the check-to-open window can be raced by
  swap of the unique dir, and files are never deleted on unmount
  (documented `mount.rs:14-18`) — secret-bearing nested archives
  leave a 0600 copy in the shared temp dir until OS sweep.

### Info

- **SG-I1 — SAF capability union can go stale between
  reconciliations (backstopped).** Picker delivery merges caps
  session-wide (`seams.rs:212-218`, `bridge.rs:522`); the
  reconciler rebuilds from live flags on resume
  (`bridge.rs:576-594`) and Java re-probes per operation
  (§8), so no write escapes — the UI may merely offer writes that
  then fail. Adjacent nit: `persistable` is derived from the READ
  bit only (`jni.rs:1056`), so a legitimate write-only
  picker grant is reported non-persistable and never persisted
  (availability only).
- **SG-I2 — Network registry install fetches the index twice.**
  Consent preview reads entry capabilities from fetch #1
  (`ext.rs:996-1010`); install re-fetches and grants fetch #2's
  manifest scopes (`manager.rs:466-483`, `ext.rs:1025`). A flip
  between the two calls needs registry/DNS control *and* a validly
  signed index — negligible window, but the local-file path does
  not have it (manifest-must-match-entry, `registry.rs:194-201`).
- **SG-I3 — `prepare-release` signing step carries all signing
  secrets in env.** The Ed25519 step's env includes the Android
  and GPG secrets (`release.yml:1250-1256`) although it needs only
  the registry key plus presence booleans for the manifest claims
  (`:1312-1316`). Values are never printed and the step is
  step-scoped, but least-privilege would pass booleans instead.

## 11. What I verified positively (controls that held under attack)

- Deterministic `..`/`./`/`//`/sibling-prefix/backslash/URI-authority
  traversal against every tier sharing `checked_fs_path` (§1);
  declared-scope step cannot be bypassed by a spelling the opener
  reads differently on Unix, and Windows drive/extended forms fold
  to the same canonical string the `LocalBackend` opens.
- No consent-free grant/enable path in install, registry install
  (file or network), enable, doctor or invoke (§2).
- Cleartext, userinfo, redirect, integer-IP, mapped-v6 and
  mixed-answer DNS smuggles against `net.fetch` (§3).
- Pre-allocation caps on zip/tar/7z/rar/ISO index and buffered-read
  paths; locator-based duplicate reads; ISO header-bounds; nested
  temp `create_new`+0600; zip symlink preservation without
  following (§4).
- Audit chain cannot fork under sync/queued interleaving; grant
  and revoke effects are synchronous (§5). Slow-hook fail-closed
  semantics with start-aware accounting (§6).
- 83/83 action pins are full SHAs (6 spot-checked against the live
  API incl. one annotated-tag dereference); pinned-pubkey
  comparison gates signing *and* publish verification; the
  unsigned-Android escape is unreachable on the publish path and
  inert when keys are present (§7).
- Revoked WRITE cannot survive the persisted∪live union in either
  probe; a11y API-29 guards exist on both sides of JNI; cleartext
  is denied by manifest and network-security-config (§8).

## 12. Not verified (needs runtime/device/window evidence)

- Windows runtime behaviour for SG-L1(b) spellings, UNC opens, and
  absolute-target symlink walks (CI windows jobs are green, but no
  test in-tree exercises a Windows symlink escape through the
  gateway).
- sevenz-rust2 / unrar library-internal allocations beyond the
  in-tree accumulation bounds (SG-L4); a fuzz corpus for the
  archive and path parsers still does not exist.
- SAF provider behaviour on a physical device (document-ID
  encodings, `%2F` vs `/` from real providers, TalkBack evidence
  remains OPEN under waiver M6-A11Y-01 per the fix log).
- Whether the named GitHub secrets currently match the pinned
  fingerprints/keys — workflow *handling* only was reviewed;
  custody itself is the owner's environment (SG-M4).
- Exploit execution of any residual: this gate is static by owner
  instruction; CI run 48751921193 is the execution evidence for
  the test suites as written.
