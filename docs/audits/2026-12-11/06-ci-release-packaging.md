---
date: 2026-12-11
category: episodes
tags: [audit, devops, release]
status: draft
---

# SOVERA audit workstream 6 — CI, release engineering and packaging

Owner: DevOps Lead (workstream 6). Baseline: clean tree @ `6cf8f14`,
workspace `0.1.0-alpha.5`. Method: static review only — no builds, no
workflow execution, no mutating `gh` calls, `secrets/` contents not read
(the directory was only confirmed untracked via `.gitignore` and
`git ls-files`). Secret *names* referenced in workflows were inspected;
no values were read or printed.

## Scope (files actually inspected)

- `.github/workflows/ci.yml` (923 lines), `release.yml` (1,296 lines),
  `nightly.yml` (80 lines) — read in full.
- `.github/dependabot.yml`.
- `dist-workspace.toml`, `deny.toml`, `rust-toolchain.toml`,
  `Cargo.toml` (workspace version, `rust-version`, release profile).
- `docs/release-signing.md`, `docs/registry-signing.md` (as claims),
  `docs/adr/ADR-0014-ios-optional.md`, `packaging/README.md` (channel
  matrix claim), `android/app/build.gradle.kts`,
  `packaging/android/collect_apks.sh`,
  `packaging/release/make_archive.sh`, `packaging/apt/releaserc`,
  `packaging/flatpak/sovera.yml` (head), `packaging/winget/generate.py`
  (head).
- Tracked file inventory under `packaging/` (65 files) and the top level;
  git history of the workflows/packaging since 2026-12-01.
- External fact checked: GitHub's official Actions security-hardening
  guidance (pinning to full SHA supersedes tag pinning; see finding H1).

## Workflow inventory

| File | Triggers | Token permissions | Action pinning | Jobs (summary) |
| --- | --- | --- | --- | --- |
| `.github/workflows/ci.yml` | `push`→`main`, `pull_request`, `workflow_dispatch`, weekly `schedule` (l.3–13) | Top-level `contents: read` only (l.15–16); no job elevates | **No SHA pins.** Mutable majors throughout: `actions/checkout@v5`, `Swatinem/rust-cache@v2`, `actions/setup-java@v4`, `android-actions/setup-android@v3`, `gradle/actions/setup-gradle@v4`, `lycheeverse/lychee-action@v2`, `reactivecircus/android-emulator-runner@v2`; **`dtolnay/rust-toolchain@master` ×12** (e.g. l.50); `taiki-e/install-action@cargo-deny` (l.420) | core (5-OS matrix), smoke, gui-spike, i18n, packaging, docs, budgets, security (cargo-deny), budgets-published, tui, extwasm, archives-rar, android-contract, android-build, android-ui |
| `.github/workflows/release.yml` | **`workflow_dispatch` only** (l.18–30) — deliberately no tag trigger (l.10–12) | Top-level `contents: read` (l.34–35); **only `prepare-release` elevated to `contents: write`** (l.896–897) | Same mutable-tag pattern; **`dtolnay/rust-toolchain@master` ×2** (l.145, l.318) in jobs that later handle signing secrets | preflight, desktop-archives, android-apks, installer (+winget), linux-packages, apt-repo, rpm-repo, homebrew-tap, prepare-release (sign + publish) |
| `.github/workflows/nightly.yml` | daily `schedule`, `workflow_dispatch` (l.8–12) | `contents: read` (l.14–15) | Mutable tags; `dtolnay/rust-toolchain@master` ×1 (l.35) | `ios-nightly` only — informational per ADR-0014 |

Trigger safety (positive): there is **no `pull_request_target` and no
`workflow_run` trigger anywhere** in the three workflows (verified by
search); `ci.yml` uses plain `pull_request` (l.6), for which GitHub
withholds repository secrets from fork PRs. `release.yml` cannot be
triggered by a stray tag push. GitHub's own hardening guidance warns
that `pull_request_target`/`workflow_run` with untrusted checkout are
the dangerous combination, and this repository avoids both
<https://docs.github.com/en/actions/security-for-github-actions/security-guides/security-hardening-for-github-actions>.

## Findings (severity-ordered)

### Critical

None found. (No evidence of leaked secret material in tracked files;
`secrets/` is untracked — see Positive controls.)

### High

**H1 — Every third-party action is pinned to a mutable ref, including
`@master` in the secret-bearing release jobs.**
`dtolnay/rust-toolchain@master` appears 15 times across the workflows
(ci.yml ×12, nightly.yml:35, release.yml:145 and release.yml:318), and
every other action uses a mutable major tag (`@v5`, `@v4`, `@v3`,
`@v2`); there is not one full-length SHA pin in the repository. The
release jobs that consume Android/GPG/Ed25519 secrets run on runners
where this branch-pinned action executes first
(e.g. release.yml:315–320 in `android-apks`, immediately before the
signing-secret detection at l.356). GitHub's current guidance is
explicit: a workflow dependency lockfile is the strongest protection,
and failing that, actions should be pinned to a full-length commit
SHA; a moved tag or compromised branch in a third-party action
repository puts every secret in the job at risk
<https://docs.github.com/en/actions/security-for-github-actions/security-guides/security-hardening-for-github-actions>.
Mitigating factor: `.github/dependabot.yml:21–36` proposes weekly
`github-actions` updates — that keeps tags current but does not make
them immutable between merges.

**H2 — The production registry Ed25519 key is used in CI, contrary to
the documented custody rule, and artefact signatures are only
self-verified.**
`docs/registry-signing.md:51–54` states the production private key
(`secrets/registry-ed25519.pem`, pubkey pinned in the binary at
l.16–18) "must never be used in CI". The release workflow nevertheless
decodes `secrets.REGISTRY_ED25519_PEM` on a hosted runner and signs
every artefact plus `SHA256SUMS` with it (release.yml:1112–1116,
1133–1138), and the published notes claim the key fingerprint
`79f657a2…354500e6` (release.yml:957, l.1050) — i.e. the *registry*
pubkey. Two problems follow. (a) Custody: one key now anchors two
trust domains (extension-registry indexes and release artefacts), so
compromise of the CI secret forges both. (b) Verification is circular:
the workflow extracts the public half from the *same* PEM it just
decoded (l.1118–1119) and verifies against that (l.1134, l.1165–1171);
it never compares the extracted pubkey fingerprint to the pinned
`79f657a2…` value. A wrong or substituted key in the secret would
self-verify cleanly and publish. The apt/RPM jobs do this correctly —
they pin and check the GPG fingerprint before signing
(release.yml:703–709 and l.781–787) — so the rigour is inconsistent.

**H3 — Winget submission runs before the GitHub Release it references
exists.**
The `installer` job (`needs: desktop-archives`, release.yml:439)
renders the winget manifest with a download URL under
`releases/download/v<version>/Sovera-Setup.exe` (l.549, l.579) and, if
`WINGET_PAT` is present, submits it (l.571–580). But the Release (and
its tag) is only created later by `prepare-release`, which `needs` the
installer job (l.893) and publishes at l.1291–1296. At submit time the
URL therefore returns 404, so `wingetcreate update … --submit` is
sequenced to fail validation — or, worse, to open a winget-pkgs PR
pointing at a dead asset. Because this step is not
`continue-on-error`, a present `WINGET_PAT` would fail the whole
`installer` job under `publish=true` and block publication entirely.
The tool is also installed unpinned (`pip install wingetcreate`,
l.577).

**H4 — The Homebrew formula checksum is computed over a different
tarball than the one users will download.**
`homebrew-tap` creates a local tarball with `git archive` and hashes
that (release.yml:844–845), then renders a formula whose URL is
GitHub's auto-generated tag archive
`…/archive/refs/tags/v<version>.tar.gz` (l.848–849). A locally
produced `git archive` stream and GitHub's generated archive are not
byte-identical (different compression/container details), so the
rendered `sha256` will not match the downloaded source and
`brew install` checksum verification will fail. The formula should be
rendered from the hash of the actual published tag tarball (download
and hash it), or shipped as a bottle/binary formula.

### Medium

**M1 — `actions/checkout` persists credentials by default everywhere.**
No step in any workflow sets `persist-credentials: false` (verified by
search), so the default (`true`) writes the job token into
`.git/config` for the job's lifetime. That is merely untidy in
read-only CI jobs, but material in two places: the `contents: write`
`prepare-release` job (release.yml:896–897, checkout at l.901) keeps a
write token on disk through the manifest generation, Ed25519 signing
and verification steps before it is needed at l.1204; and `homebrew-tap`
checks out a second repository with a PAT (l.859–865), persisting that
PAT for the push step (l.867–882 — partly intentional there, since
`git push` relies on it, but it is still broader than necessary).

**M2 — No protected-environment gate on publication.**
`publish=true` is the sole control on creating a release and tag
(release.yml:1201–1202), and any user with write access can dispatch
it. There is no `environment:` with required reviewers on
`prepare-release`, and no `CODEOWNERS` protection for the workflow
files was found under `.github/`. GitHub's guidance recommends
environment reviewers precisely for secret access of this kind
<https://docs.github.com/en/actions/security-for-github-actions/security-guides/security-hardening-for-github-actions>.

**M3 — macOS and Windows desktop signing are stubs that cannot
succeed, yet `publish=true` does not require them.**
macOS: the keychain password is passed on the command line
(`security create-keychain -p …`, l.205; `security import -P …`,
l.208), every setup command is `|| true` (l.205–209), codesigning
targets a bare binary with a generic identity name (l.210–215), the
step is `continue-on-error` (l.198), and notarisation runs *after*
archiving (l.279–294 vs l.265–277) submitting a zip of the binary —
stapling a tarball is not possible. Windows: the Azure metadata JSON
is written with empty `CodeSigningAccountName`/`CertificateProfileName`
(l.256; installer copy l.539), the dlib path itself comes from a secret
and is silently skipped if absent (l.244, l.251–254), and failure is
`|| echo WARN` under `continue-on-error` (l.237, l.527). Preflight's
required-under-publish list (l.97) contains neither Apple nor Azure
secrets, so a `publish=true` run can ship unsigned desktop artefacts;
the release notes do disclose this honestly (l.966, l.1052), but the
gate wording ("SIGNS with every credential that exists", l.4–5)
overpromises relative to the implementation.

**M4 — GPG passphrase handling is inconsistent, and the signing key is
accepted passphrase-less.**
The apt path feeds the passphrase over fd 3 (release.yml:722–723),
but the RPM path passes it as a command-line argument
(`gpg … --passphrase "$GPG_PASSPHRASE"`, l.803), visible in the
process list for the step's duration. Preflight documents that the
local apt key was "verified passphrase-less" and therefore no
passphrase secret is required (l.53–56) — meaning theft of
`GPG_SIGNING_KEY` alone is sufficient to sign repositories, with no
second factor. The reprepro step also masks its first failure mode:
if the passphrase-fd invocation fails for any reason it silently
retries without `--gnupgoptions` (l.722–724), which can attach the
wrong error (or a hang on pinentry) to an already-diagnosed failure.
`packaging/apt/releaserc` correctly pins `SignWith:
1C23EA45…F73`, so the distributions file itself is sound.

**M5 — `SHA256SUMS` and `MANIFEST.json` describe the staged tree, not
the published assets.**
`MANIFEST.json` is generated by walking `release-staging` (l.1020–1035)
before `SHA256SUMS` exists, and `SHA256SUMS` is written before the
public key is staged (l.1082–1090 vs l.1123) and before any `.sig`
files are created (l.1125–1136). The publish step then *renames*
colliding assets into a flat directory, slug-prefixing later
duplicates and renaming the unsigned RPM copy to `unsigned-…`
(l.1236–1296). Consequences: (a) `SHA256SUMS` entries carry staged
relative paths (`./apt-repo/…`) that do not match the flattened
release asset names, so a user downloading the release cannot simply
run `sha256sum --check`; (b) the staged pubkey and all `.sig` sidecars
are absent from `SHA256SUMS` (the pubkey *is* signed, since the loop
runs after it is copied, l.1123–1136, but is not checksummed);
(c) zero-byte staged files (the empty arm64 apt `Packages` index) are
included in `SHA256SUMS` yet skipped by both signing (l.1126–1132)
and upload (l.1251–1254) — the checksums file therefore references an
asset that is intentionally not published, and the internal verify
step (l.1159) cannot notice because it checks the staged tree, not
the uploaded set. The root cause is generating/release-staging an
empty arch index for an architecture that is not published; skipping
is a workaround, not a fix.

**M6 — `dist-workspace.toml` is stale and describes a pipeline that
does not exist.**
Its header still claims "No release workflow is committed yet" and
that at M7 `dist init` will emit `.github/workflows/release.yml`
(dist-workspace.toml:3–9). In reality `release.yml` exists and
explicitly states it is plain `cargo build`, **not** cargo-dist
(release.yml:120–124). The pinned `cargo-dist-version = "0.32.0"`
(l.23), the `shell`/`powershell` installers (l.25) and the
aarch64-linux/aarch64-darwin targets (l.26–32) are therefore dead
configuration: no installer scripts are generated and no aarch64
desktop artefacts are built (CI only cross-*checks* aarch64-apple,
ci.yml:83–87). Anyone trusting this file will misjudge what a release
contains. Either adopt cargo-dist for real or delete/replace the file
with a pointer to `release.yml`.

**M7 — Toolchain and version truth is duplicated across ~15 sites and
never cross-checked.**
`rust-toolchain.toml` pins channel `1.100.0` with rustfmt+clippy
(l.1–4), and `Cargo.toml` declares `rust-version = "1.100"` (Cargo.toml:44)
— consistent today. But every workflow job overrides the file with an
explicit `toolchain: "1.100.0"` via the dtolnay action (15 sites;
components also vary by job, e.g. ci.yml:52–53 vs l.103). Bumping the
toolchain means editing the toml file plus every job, with nothing
checking they agree. Similarly, `release.yml` defaults its version
input to `0.1.0-alpha.5` (l.25, matching Cargo.toml:42 today) but
preflight validates only the *format* (l.67), never equality with the
workspace version — dispatching the default from an older checkout
would tag a mismatched version. A one-line comparison in preflight
(l.62–75) would close both gaps.

**M8 — No SBOM or build attestation; builds are not reproducible.**
There is no SBOM generation (no syft/SPDX/CycloneDX step), no
`actions/attest-build-provenance`, and no Sigstore/cosign step in any
workflow (verified by search). `MANIFEST.json` (release.yml:1036–1073)
is a self-asserted hash list generated in the same job that built the
artefacts — useful inventory, not independent provenance. Reproducibility
is likewise absent: `packaging/release/make_archive.sh` uses plain
`tar -czf`/`zip`/`Compress-Archive` with no `--mtime`/`SOURCE_DATE_EPOCH`
normalisation (the only deterministic touch in the repo is
`gzip -n` for a deb changelog, `packaging/debian/build_deb.sh:31`), so
two builds of the same commit will not hash identically. The release
profile does set `strip = "symbols"`, `lto = "thin"`,
`codegen-units = 1` (Cargo.toml:100–103), which helps size, not
byte-reproducibility.

**M9 — Android signing has two divergent paths and a silent
debug-key fallback.**
Gradle's release build type falls back to the *debug* signing config
whenever any signing env var is missing
(`android/app/build.gradle.kts:82–91`), and the workflow `Assemble`
step deliberately does not pass `ANDROID_KEYSTORE_FILE`/`BASE64`
(ci.yml:790–792; release.yml:412–415), so Gradle can never sign in CI;
signing actually happens afterwards in `collect_apks.sh`, which
zipaligns and re-signs with `apksigner` (collect_apks.sh:52–60). That
second pass is well built (single-signer, CN and digest checks,
l.63–97, fail-closed default CN pattern at l.48), but: (a) if the
collect step's env is incomplete the APKs are copied through labelled
"Unsigned" (l.98–101) even though Gradle may have debug-signed them —
the label lies; (b) on same-repository PRs (where secrets exist) the
decode+collect steps would release-sign *debug* APKs, because the
`HAVE_SIGNING` gate controls decoding (ci.yml:820–835) but the collect
step re-derives signing from its own env (l.837–842) — the comment at
ci.yml:817 assumes secrets are absent on PRs, which is only true for
forks; (c) `docs/release-signing.md:73–101` documents yet a third
shape (hard `error()` on missing passwords, `sovera-alpha` alias)
that matches neither the Gradle file nor the GA-keystore claim in the
release notes (release.yml:945, l.952). Which key (`sovera-alpha` vs
the claimed GA `CN=SOVERA GA`) is actually configured could not be
verified statically (see Not verified).

**M10 — Executable tooling is downloaded without integrity checks.**
The CI Javy CLI is fetched by `curl` from a version-pinned URL and
executed, with no SHA-256 verification of the download (ci.yml:598–608).
Equivalent unpinned installs: `pip install pyyaml` (ci.yml:252),
`pip install wingetcreate` (release.yml:577), `choco install nsis`
(ci.yml:271; release.yml:467), and `cargo install cargo-ndk --locked`
(ci.yml:765; release.yml:354 — `--locked` against a workspace lockfile
in which cargo-ndk is not a member dependency is at best a brittle
pin; its effective version was not verified). The npm install at
ci.yml:616 correctly uses `--ignore-scripts`, which is the right
instinct applied inconsistently.

### Low

**L1 — cargo-deny gate is softer than its billing.** CI installs
cargo-deny unpinned via `taiki-e/install-action@cargo-deny`
(ci.yml:419–420; `deny.toml:18` admits "latest unpinned"). In
`deny.toml`, `yanked = "warn"` (l.45), `multiple-versions = "warn"`
and `wildcards = "warn"` (l.114–121), build `executables = "warn"`
(l.128), and the two UnRAR licence exceptions are wildcard
placeholders `version = "*"` (l.99–111) — so several checks described
as "blocks merge on failure" (ci.yml:396–403) only warn. The weekly
schedule trigger (ci.yml:8–13) also runs the *entire* workflow, as its
own comment admits, rather than just the `security` job.

**L2 — `packaging/apt/repo-public-key.asc` is binary, not
armoured.** The file begins with binary OpenPGP bytes despite the
`.asc` extension; tools and users expecting ASCII armour (the usual
convention for published apt signing keys) will mishandle it. Its
fingerprint was not verified against the pinned `1C23EA45…F73` in this
review (no key parsing was performed).

**L3 — Concurrency and cache edges.** CI cancels in-progress runs per
ref (ci.yml:18–20) — standard, but on `main` a slow `core` leg can
cancel a prior push's run. Release correctly uses
`cancel-in-progress: false` per version (release.yml:40–42).
`Swatinem/rust-cache@v2` is used with defaults everywhere except the
desktop job's `key: <target>` (release.yml:151–153); Gradle cache is
read-only on PRs in CI (ci.yml:762, good) but writable in release
(l.351). No cache-poisoning path was identified for fork PRs (branch-
scoped caches), but the rust-cache default keying across jobs was not
verified statically.

**L4 — Runner labels are floating.** `ubuntu-latest`, `windows-latest`,
`macos-15-intel`, `windows-11-arm` (ci.yml:35–44) will drift as GitHub
retires images — already felt once (macos-13 retirement, ci.yml:39).
Pinning labels where the product cares (the packaging job's
makensis/choco behaviour is image-sensitive, release.yml:461–482)
would reduce surprise churn of exactly the kind seen in git history.

### Info

- **Scoop does not exist.** Despite the audit scope listing it, there
  are no scoop files or workflow references anywhere in `packaging/`
  or `.github/` (verified by search). It is neither prepared nor wired.
- **Flatpak and AUR are prepared-only.** Flatpak manifest, metainfo and
  `vendor.sh` exist and are YAML/syntax-linted in CI (ci.yml:246–253)
  but no workflow builds a Flatpak; AUR has `generate.py` +
  `PKGBUILD.tmpl` dry-rendered in CI (ci.yml:256) but no submission
  job. Both match `packaging/README.md:25–26` ("Manual … M7"), so this
  is accurate labelling, not drift.
- **cargo-dist installers are claimed by config, absent in fact** —
  see M6; counted here as the channel-matrix discrepancy.

## Packaging-channel readiness matrix

Claim source: `packaging/README.md:13–29`. "Actual" = files present in
the tracked tree (65 files) plus workflow wiring verified above.

| Channel | Claim (README) | Actual files | Wired in a workflow? | Verdict |
| --- | --- | --- | --- | --- |
| GitHub Release bundle | `prepare-release`, Ed25519 + `SHA256SUMS` when key set; publish gated (l.17) | n/a (workflow) | Yes — release.yml:890–1296 | **Wired**, subject to H2/M5 |
| Windows NSIS installer | NSIS per-user `Sovera-Setup.exe`, optional Azure signing (l.18) | `packaging/windows/sovera.nsi` | Yes — installer job (l.436–596) | **Wired**; Azure signing stub (M3) |
| winget | Manifests rendered, `winget validate` best-effort (l.19) | `packaging/winget/generate.py` | Yes — but submit precedes publication (H3) | **Wired incorrectly** |
| Homebrew | Formula rendered; cask when `.dmg` digests supplied (l.20) | `render.py`, two `.tmpl` formulae | Tap push gated on secrets (l.819–882) | **Wired, checksum broken (H4)** |
| Debian `.deb` | amd64 only, artefact only (l.21) | `build_deb.sh`, `control.tmpl` | Yes — linux-packages (l.631–651) | **Wired** |
| RPM `.rpm` | x86_64 only, artefact only (l.22) | `build_rpm.sh`, `sovera.spec` | Yes (l.631–651) | **Wired** (unsigned copy also uploaded renamed — M5) |
| apt repository | reprepro, GPG-signed, fingerprint pinned (l.23) | `releaserc` (SignWith pinned), `repo-public-key.asc` (binary — L2) | Yes, gated (l.656–734); hosting manual | **Prepared + gated**; hosting unwired (as claimed) |
| RPM repository | `rpmsign` + `createrepo_c` + detached sig (l.24) | (workflow-only) | Yes, gated (l.738–814); hosting manual | **Prepared + gated** (as claimed) |
| Flatpak | Manifest + metadata + `vendor.sh`; manual Flathub (l.25) | `sovera.yml`, `.desktop`, `.metainfo.xml`, `vendor.sh` | Lint/syntax only (ci.yml:243–257) | **Prepared, not built** (as claimed) |
| AUR | `generate.py` renders `PKGBUILD` + `.SRCINFO` (l.26) | `generate.py`, `PKGBUILD.tmpl` | Dry-run render in CI only (ci.yml:256) | **Prepared, not submitted** (as claimed) |
| IzzyOnDroid | fastlane metadata + yml (l.27) | `android/fastlane/…`, `izzyonandroid.yml` | YAML lint only | **Prepared, not submitted** (as claimed) |
| Android APKs | alpha/GA keystores since M4 (l.28) | `collect_apks.sh`, `emulator-smoke.sh` | Yes (ci.yml:716–850; release.yml:308–431) | **Wired**, dual-path caveats (M9) |
| macOS signing | codesign + notarytool stubs (l.29) | (workflow-only) | Gated stubs (l.178–294) | **Stub** (M3) |
| Scoop | — (not claimed in README) | **None** | No | **Absent entirely** |
| cargo-dist installers | `shell`/`powershell` (dist-workspace.toml:25) | Config only; no generated scripts | No — release.yml:120–124 disavows dist | **Claimed by config, absent in fact (M6)** |

Net: the README matrix is unusually honest — every channel it lists as
"manual/prepared" really is unwired-but-present, and every artefact
channel it lists as built really is built. The exceptions are winget
sequencing (H3), the Homebrew checksum (H4), and the silently-dead
cargo-dist configuration (M6), none of which the README mentions.

## Positive controls (keep these)

1. **Least-privilege tokens by default.** All three workflows default
   to `contents: read`; only the single publish job elevates to
   `contents: write` (release.yml:34–35, l.896–897), and the token is
   passed as `GH_TOKEN` only to the two publish-gated steps
   (l.1187, l.1204). This matches GitHub's recommended pattern.
2. **No `pull_request_target`/`workflow_run`; release is
   `workflow_dispatch`-only** with an explicit rationale (l.10–12)
   and a per-version concurrency group that never cancels a publish
   in flight (l.40–42).
3. **Presence-boolean secret handling is disciplined.** Preflight and
   every signing gate print only `present=true/false`
   (release.yml:90–96 and analogues); signing secrets are step-scoped,
   never written to `$GITHUB_ENV` (only non-secret booleans and the
   keystore *path* are, ci.yml:813–835); `collect_apks.sh` passes
   passwords via apksigner's `env:` source (l.58–59) and never enables
   `set -x`; keystore decode is `chmod 600` plus SHA-256 integrity
   check before use (ci.yml:827–833).
4. **Fail-closed publish preflight.** Under `publish=true`, missing
   Android/Ed25519/GPG secrets abort before any build
   (release.yml:97–115), and apt/RPM jobs independently fail rather
   than skip under publish (l.681–684, l.760–763).
5. **Idempotent publication.** Existing-release checks run both as a
   guard step and immediately before `gh release create`
   (l.1184–1195, l.1209–1212); prerelease detection from the version
   suffix is consistent between notes, manifest and publish args
   (l.72–75, l.1012, l.1213–1216).
6. **Collision and zero-byte handling is explicit and logged**, even
   if imperfect (M5): renames are written to the step summary
   (l.1252, l.1265, l.1280–1282) and the signed RPM is made canonical
   over its unsigned twin (l.1243–1244).
7. **iOS smoke gate complies with ADR-0014.** `nightly.yml` is
   `continue-on-error` at job and step level (l.28, l.60, l.71),
   labelled informational (l.26), and iOS appears nowhere in the
   release `needs` graph — exactly what ADR-0014 requires
   (`docs/adr/ADR-0014-ios-optional.md:11–13`).
8. **`secrets/` is properly excluded.** `.gitignore:23–27` ignores
   `/secrets/`, `*.jks`, `*.keystore`, `secrets/*.env`; the directory
   contains zero tracked files (verified). `docs/release-signing.md`
   itself models good practice (stdin secret upload, no `--body`,
   no `set -x`, apksigner verification) even where the workflow
   implementation has drifted from it (M9).
9. **Hermetic, fail-fast CI details:** lychee runs `--offline` with
   `fail: true` (ci.yml:297–303); the weekly advisory refresh exists
   at all (ci.yml:8–13); Gradle cache is read-only on PRs
   (ci.yml:762); `cargo … --locked` is used consistently for builds
   and tests; Dependabot covers both cargo and actions weekly
   (`.github/dependabot.yml`).

## Reliability signal from git history

The release pipeline was debugged live. On 2026-12-10 alone, five
`fix(release)` commits landed within ~4.5 hours — makensis path
resolution (`9611a4d` 13:31), installer output location (`1f5a0a3`
14:19), zero-byte Ed25519 signing skip (`902ae5f` 15:14), GUI-binary/
collision-proof assets (`e5063e6` 16:40), zero-byte upload skip
(`f0b2074` 17:54) — followed by alpha.3/alpha.4/alpha.5 version bumps
the same evening and the next morning (6cf8f14, 2026-12-11 00:10).
Each fix is small and correct in isolation, but the pattern —
publish-path defects (makensis discovery, empty files, asset-name
collisions) discovered by failed release attempts rather than by a
`publish=false` rehearsal — is precisely the risk M5/H3/H4 now
formalise: the prepare-only path exists (default `publish=false`,
l.26–30) yet evidently was not exercised end-to-end (including a
mock winget/Homebrew render against published URLs) before the first
publications. Treat the next release as still in shake-out.

## Not verified

- Whether any named secret is actually configured in GitHub settings,
  or which Android key (`sovera-alpha` vs claimed GA) / GPG passphrase
  state is real — by design, only workflow references were inspected.
- Whether the published alpha.1–alpha.5 releases' assets match their
  `SHA256SUMS`/`MANIFEST.json` (would require inspecting release
  assets; out of static scope).
- Whether `GPG_SIGNING_KEY` is truly passphrase-less, and whether
  `packaging/apt/repo-public-key.asc` matches fingerprint
  `1C23EA45…F73` (no key parsing performed — L2).
- Runtime behaviour of the macOS keychain/codesign/notarytool steps
  and Azure signtool path (any such run needs real Apple/Azure
  accounts; M3 is a static reading).
- `cargo install cargo-ndk --locked` effective version resolution
  (M10), and `Swatinem/rust-cache` default key composition (L3).
- Whether cargo-dist 0.32.0 would accept the current
  `dist-workspace.toml` keys (M6 is about staleness, not schema
  validity; no `dist` binary was run).
- Availability/retirement schedule of the floating runner labels
  (L4), and cache behaviour on fork PRs (no runs were executed).

## Top-10 remediation list

1. **Pin every action to a full-length SHA** (starting with
   `dtolnay/rust-toolchain@master` in the release jobs), keep the
   `# vX` comment for Dependabot, and consider a workflow dependency
   lockfile. *Effort: S–M; closes H1.*
2. **Separate and pin the artefact-signing key.** Use a dedicated
   release Ed25519 key (not the registry production key), or if reuse
   is intended, amend `docs/registry-signing.md` and add an in-workflow
   fingerprint comparison against the pinned pubkey before signing —
   mirroring the GPG pattern at release.yml:703–709. *Effort: S; closes H2.*
3. **Re-sequence winget (and Homebrew tap) after publication.** Move
   submission into a post-publish job `needs: prepare-release` so the
   installer URL resolves; pin `wingetcreate`. *Effort: S; closes H3.*
4. **Fix the Homebrew checksum**: hash the actual GitHub tag tarball
   (download it in-workflow) or emit a bottle formula. *Effort: S; closes H4.*
5. **Add `persist-credentials: false` to every checkout** except the
   Homebrew tap push, which should use a short-lived credential scoped
   to that step; gate `prepare-release` behind a protected `environment:`
   with required reviewers, owned by `CODEOWNERS`. *Effort: S; closes M1/M2.*
6. **Make desktop signing real or make it blocking.** Fill the Azure
   account/profile names (or drop the stub), sign a proper macOS
   `.app`/dmg before archiving, pass keychain/GPG passwords via env/fd
   never argv, remove blanket `|| true`, and require Apple/Azure
   secrets under `publish=true` — or explicitly document unsigned
   desktop artefacts as the release policy. *Effort: M–L; closes M3/M4.*
7. **Generate `SHA256SUMS`/`MANIFEST.json` from the final upload set**
   (after renaming), include the pubkey and `.sig` files, exclude
   zero-byte arch indexes at the source (reprepro `Architectures:
   amd64` or filter empties when staging), and verify the published
   names in-workflow. *Effort: M; closes M5.*
8. **Resolve `dist-workspace.toml`**: either adopt cargo-dist (and
   delete the hand-rolled parallels) or replace the file with a short
   pointer to `release.yml` stating it is not used. *Effort: S; closes M6.*
9. **Single-source toolchain + version**: drop the per-job
   `toolchain:` overrides (let `rust-toolchain.toml` rule, installing
   components once), and assert `inputs.version` equals the workspace
   `Cargo.toml` version in preflight. *Effort: S; closes M7.*
10. **Add provenance**: generate an SBOM (e.g. syft) and
    `actions/attest-build-provenance` for the release bundle, set
    `SOURCE_DATE_EPOCH` from the commit and normalise archive
    timestamps, and checksum-verify the Javy download. *Effort: M; closes M8/M10.*

Severity counts: **Critical 0, High 4, Medium 10, Low 4, Info 3.**
