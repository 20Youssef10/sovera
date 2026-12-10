<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (c) 2026 SOVERA contributors -->

# Contributing to SOVERA

Thank you for considering a contribution. This guide is the public entry
point for contributors: how to set up, build and test SOVERA, how the CI
gates work, and how pull requests are reviewed. The detailed engineering
rules — unsafe-code policy, SPDX headers, quality gates and the
two-reviewer rule for sensitive areas — live in
[docs/CONTRIBUTING.md](docs/CONTRIBUTING.md) and continue to apply.

By contributing, you agree that your contribution is licensed under
GPL-3.0-or-later, the same terms as the rest of the project (see
[LICENSE](LICENSE)).

Please also read the [Code of Conduct](CODE_OF_CONDUCT.md) and
[SUPPORT.md](SUPPORT.md) before opening an issue or pull request.

## Contents

- [Prerequisites](#prerequisites)
- [Building and testing](#building-and-testing)
- [Running SOVERA locally](#running-sovera-locally)
- [CI gates](#ci-gates)
- [Commits](#commits)
- [Pull requests](#pull-requests)
- [Accessibility](#accessibility)
- [Internationalisation and the string freeze](#internationalisation-and-the-string-freeze)
- [Documentation](#documentation)

## Prerequisites

### Rust

- Install Rust via [rustup](https://rustup.rs).
- No manual version selection is needed: `rust-toolchain.toml` at the
  repository root pins channel `1.100.0` with the `rustfmt` and `clippy`
  components (profile `minimal`). The workspace manifest
  ([Cargo.toml](Cargo.toml)) declares `rust-version = "1.100"` and
  edition 2024, and every CI job installs toolchain `1.100.0` explicitly.
  If `rustup` is configured for the repository directory, plain `cargo`
  commands use the pinned toolchain automatically.

```sh
git clone https://github.com/20Youssef10/sovera.git
cd sovera
cargo --version
```

`git` is also required. Everything else — Slint native libraries on
Linux, the Android SDK/NDK, JDK and `cargo-ndk` — is only needed for the
GUI and Android work described below and is installed in CI; see
[CI gates](#ci-gates) for where the exact versions are recorded.

### Slint native dependencies (GUI work)

The desktop GUI (`gui/app`, package `sovera-gui`) uses Slint 1.19 on the
winit backend. On Linux it needs fontconfig, xkbcommon, OpenGL and
Wayland development headers before it will build. The CI
`gui-spike` (and `i18n` and `android-contract`) jobs install exactly:

```sh
sudo apt-get update
sudo apt-get install -y libfontconfig1-dev libxkbcommon-dev libgl1-mesa-dev libwayland-dev
```

Treat the `Install Slint native build dependencies (Linux)` steps in
[.github/workflows/ci.yml](.github/workflows/ci.yml) as the source of
truth if these packages ever change; this guide only summarises them.
The macOS and Windows CI legs need no equivalent step. The GUI test
suite is headless (in-process test backend): running the tests does not
open a window.

### Android SDK/NDK (mobile work)

Android work needs a heavier toolchain, all of which the
`android-build` job in [.github/workflows/ci.yml](.github/workflows/ci.yml)
sets up and should be treated as the source of truth for versions:

- JDK 17 (Temurin in CI);
- Android SDK platform `android-35`, build-tools `35.0.0` and
  `platform-tools`;
- NDK `30.0.16248370` (r30) and CMake `3.22.1`;
- `cargo-ndk`, installed with `cargo install cargo-ndk --locked`;
- the Rust Android targets `aarch64-linux-android`,
  `armv7-linux-androideabi` and `x86_64-linux-android`
  (`rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android`).

The native library is the `sovera-gui-android` cdylib
(`libsovera_android.so`, see `gui/android/Cargo.toml`), cross-compiled
with `cargo ndk` for the three ABIs, and the APKs are assembled from the
Gradle project in `android/`. On pull requests CI builds unsigned debug
APKs; signing secrets are never needed from contributors and must never
be pasted into an issue, pull request or log.

## Building and testing

The workspace `default-members` in [Cargo.toml](Cargo.toml) are the
13 portable crates (`crates/*`): they build without platform SDKs, and
a plain `cargo test` therefore **does** build `sovera-extwasm`
(wasmtime), `sovera-archive` (bzip2/xz2/zstd C codecs) and
`sovera-ext` with its default vendored Lua/QuickJS features. Only the
GUI crates (`gui/app`, `gui/native`) and the Android cdylib
(`gui/android`) are excluded from default builds because they need
platform toolchains; the portable CI commands additionally pass
`--exclude sovera-extwasm` explicitly (see below), which is CI
discipline, not a workspace exclusion.

### Format, lint and test

```sh
# Format check (fix with: cargo fmt --all)
cargo fmt --all --check

# Lint the default (portable) members; warnings are errors
cargo clippy --all-targets --locked -- -D warnings

# The exact clippy invocation of the CI `core` job
cargo clippy --workspace --exclude sovera-gui --exclude sovera-gui-native --exclude sovera-gui-android --exclude sovera-extwasm --all-targets --locked -- -D warnings

# Test the default members, plus doc tests as CI runs them
cargo test --locked
cargo test --workspace --exclude sovera-gui --exclude sovera-gui-native --exclude sovera-gui-android --exclude sovera-extwasm --doc --locked
```

### Per-crate tests

Run the crate you changed (package names are from the workspace
`members` list in [Cargo.toml](Cargo.toml)):

```sh
cargo test -p sovera-core --locked
cargo test -p sovera-vfs --locked
cargo test -p sovera-search --locked
cargo test -p sovera-hash --locked
cargo test -p sovera-archive --locked
cargo test -p sovera-theme --locked
cargo test -p sovera-a11y --locked
cargo test -p sovera-ext --locked
cargo test -p sovera-tui --locked
cargo test -p sovera-term --locked
cargo test -p sovera-testkit --locked
```

For the crates CI builds separately:

```sh
# GUI: needs the Slint native dependencies above on Linux.
# As in the CI `gui-spike` job (headless; no window is opened).
cargo test -p sovera-gui --features gui --locked
cargo clippy -p sovera-gui --features gui --all-targets --locked -- -D warnings

# TUI: snapshot, key, pty and budget tests (CI `tui` job, Ubuntu).
cargo clippy -p sovera-tui --all-targets --locked -- -D warnings

# WASM extension companion host (CI `extwasm` job).
cargo test -p sovera-extwasm --locked

# Archive backend with the opt-in RAR feature (CI `archives-rar` job).
cargo test -p sovera-archive --features rar --locked
```

New or changed behaviour should come with a test, and documentation
changes should ship in the same pull request as the behaviour they
describe; see [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md).

## Running SOVERA locally

The terminal faces share one multi-call binary: the `sovera-term`
package declares `[[bin]] name = "sovera"`
(`crates/sovera-term/Cargo.toml`), which provides both the scriptable
CLI and the terminal user interface (TUI).

```sh
# CLI: list a directory as versioned JSON (schema_version 1)
cargo run --locked -p sovera-term -- ls . --json

# CLI: diagnostics as JSON (version and extension-host availability)
cargo run --locked -p sovera-term -- doctor --json

# TUI: full-screen terminal interface at a directory (needs a terminal;
# the path defaults to "."). Running the binary with no subcommand on an
# interactive terminal also opens the TUI.
cargo run --locked -p sovera-term -- tui .
```

The desktop GUI is the `sovera-gui` package (`gui/app`, entry point
`src/main.rs`). It is not in `default-members`, so name it explicitly;
on Linux install the Slint native dependencies first (see above):

```sh
cargo run --locked -p sovera-gui --features gui
```

Android builds are described under
[Android SDK/NDK](#android-sdkndk-mobile-work) above; CI assembles the
per-ABI APKs.

Before reporting a bug, capture `cargo run -p sovera-term -- doctor --json`
where relevant, and redact secrets and credential-bearing paths from any
output you paste (see [SUPPORT.md](SUPPORT.md)).

## CI gates

GitHub Actions (`.github/workflows/ci.yml`) is the verification gate: a
local run is necessary evidence but not sufficient — pull requests are
judged on CI. The workflow runs on pushes to `main`, on pull requests,
on manual dispatch, and weekly (Mondays 03:17 UTC, keeping the advisory
database fresh). Its jobs are:

| Job | What it gates |
|---|---|
| `core` | Tier-1 host matrix (Linux x86_64/aarch64, Windows x86_64/ARM64, macOS x86_64, plus an Apple Silicon cross-check): `cargo fmt --all --check`, clippy with `-D warnings`, workspace tests and doc tests, excluding the GUI/Android/`sovera-extwasm` crates. |
| `smoke` | CLI contract: builds `sovera` and asserts the `ls`, `ext list`, `doctor` and `archive list` JSON documents (`schema_version` 1) and exit code 6 for a missing path. |
| `gui-spike` | Slint 1.19 headless spike on Linux/macOS/Windows: GUI clippy (`-D warnings`), GUI tests (AccessKit tree assertions, snapshots, budgets, scripted actions) and the preview renderer tests. |
| `i18n` | Pseudo-locale generation, string-freeze and catalogue-coverage check, then the GUI tests with bundled translations and under the pseudo locale (`SOVERA_GUI_LANG=pseudo`). |
| `packaging` | Packaging validation: shell syntax, YAML lint, Homebrew/AUR/winget renderer dry-runs, deb/rpm dry-runs and an NSIS compile smoke. |
| `docs` | Link check: lychee in offline mode over `README.md` and `docs/`, so local links and fragments must resolve. |
| `budgets` | Absolute performance budgets P-C1/P-C2 (CLI overhead), P-F1 (fuzzy filter) and P-H1 (hashing). |
| `security` | `cargo-deny check advisories licenses bans sources` over the locked graph (`deny.toml`). A failure is a security finding, not noise to disable. |
| `budgets-published` | Published budget measurements (M6): listing, search, copy, preview, contrast lint, extension invoke and companion size tests, with `BUDGET` lines summarised on the run. Shared-runner numbers, labelled as such. |
| `tui` | TUI gate on Ubuntu: snapshot, key, pty and budget tests in `sovera-tui`, plus clippy with warnings denied. |
| `extwasm` | The `sovera-extwasm` companion host on Ubuntu/Windows: tests, release build, `--help` exit 0, Rust WASM examples for `wasm32-wasip1`, and the TypeScript example build (required on Linux). |
| `archives-rar` | `sovera-archive` with the `rar` feature. |
| `android-contract` | Android a11y/SAF/JNI facade seams on the host: tests and clippy for `sovera-a11y`, `sovera-vfs`, `sovera-gui-native` and `sovera-testkit`, including the `saf` feature conformance suite. |
| `android-build` | Three per-ABI APKs (arm64-v8a, armeabi-v7a, x86_64): NDK cross-compile, Gradle assembly (unsigned debug on pull requests), artefact checksums. |
| `android-ui` | Emulator smoke on API 35: UI tree/label/role assertions and the mobile budget harness. It asserts the tree, labels and roles only; spoken TalkBack output is manual device evidence, never claimed by CI. |

If CI installs a native package, SDK component or tool that this guide
summarises, the workflow file wins — please update this guide in the
same pull request when that happens.

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org/), as in
the project history (`git log`):

```text
<type>(<scope>): <summary>
```

- Types: `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`,
  `ci`, `chore`.
- Scope: the crate or area, for example `sovera-vfs`, `gui`, `docs`,
  `ci`.
- Summary: imperative mood, lower case, no trailing full stop.
- A breaking change uses `!` after the type or scope and a
  `BREAKING CHANGE:` footer.

Examples from the established style:

```text
feat(sovera-vfs): add archive backend conformance fixtures
fix(sovera-term): keep JSON output valid when a path is missing
docs(adr): add ADR-0015 for the search index
```

Keep commits focused; a behaviour change and its documentation belong
together rather than in a follow-up "docs" commit.

**Signing and DCO.** Recent project history contains unsigned commits
and no DCO sign-off requirement is documented, so unsigned commits are
accepted and no `Signed-off-by` trailer is required. If that policy
changes, this section and the pull-request template will be updated in
the same change.

## Pull requests

1. Fork, branch from `main`, and keep the change focused on one concern.
2. Run the format, clippy and test commands above for every crate you
   touched, and state which CI jobs you expect to gate the change.
3. Open the pull request and complete the pull-request template:
   summary, testing evidence (commands and CI jobs), screenshots for
   GUI changes, and the accessibility and internationalisation
   declarations in the template.
4. Address review. The review rules in
   [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md#review-rules) apply: two
   reviewers are required for changes to a VFS backend or the
   `VfsBackend` trait, the extension host/capability store/companion
   protocol, `gui/native`, or anything containing `unsafe`; one reviewer
   suffices otherwise.
5. Do not paste secrets, tokens, signing material or credential-bearing
   paths into issues, pull requests or logs. Suspected vulnerabilities
   are reported privately as described in [SECURITY.md](SECURITY.md),
   never in a public pull request.

## Accessibility

Accessibility is a release gate, not an afterthought (WCAG 2.2 AA; see
[docs/design.md](docs/design.md) and
[docs/m6-a11y-matrix.md](docs/m6-a11y-matrix.md)).

- Every Slint element in `gui/app` declares `accessible-role` and
  `accessible-label`; the AccessKit tree is exercised by the `gui-spike`
  and `android-contract` jobs and on the `android-ui` emulator smoke.
- Never convey meaning by colour alone: pair icons and colour changes
  with text labels, and keep a visible focus indicator.
- If your change adds or alters an interactive element, add or update
  the AccessKit tree assertion (or explain in the pull request why none
  is needed) and tick the accessibility declaration in the pull-request
  template.
- CI asserts the a11y tree, labels and roles. Spoken screen-reader
  output (for example TalkBack on a physical device) is manual evidence
  and is never claimed by a green check.

## Internationalisation and the string freeze

GUI strings are externalised: user-visible text in
`gui/app/ui/app.slint` is wrapped as `@tr("…")` and translated through
the gettext catalogues in `gui/app/locales/<lang>/LC_MESSAGES/sovera-gui.po`
for en/de/fr/es/zh-CN, with a generated pseudo-locale for layout
testing. The frozen inventory and rules are in
[docs/i18n-strings.md](docs/i18n-strings.md).

- No new user-visible literal may be added to the GUI Slint tree or the
  Rust faces without a break-glass entry in the `FREEZE log` of
  `docs/i18n-strings.md` (append-only: date, files, strings,
  justification, follow-up), for the same reason the 2026-12-09
  break-glass entry records the `sovera-term` count change.
- A new GUI msgid needs an `@tr("…")` wrapper plus catalogue entries;
  English (`msgstr == msgid`) keeps existing a11y-tree label values
  unchanged.
- Reproduce the CI `i18n` job locally before opening the pull request:

```sh
python3 packaging/i18n/pseudo_localize.py
python3 packaging/i18n/check_string_freeze.py
SLINT_EMIT_DEBUG_INFO=1 cargo test -p sovera-gui --features gui --locked
SOVERA_GUI_LANG=pseudo SLINT_EMIT_DEBUG_INFO=1 cargo test -p sovera-gui --features gui --locked
```

(`SLINT_EMIT_DEBUG_INFO=1` mirrors the CI jobs; Slint's a11y element API
needs debug info in generated code.)

## Documentation

- Update the document that describes the behaviour in the same pull
  request; where a document and the code disagree, the code and its
  tests win and the document gets fixed.
- Every code example in the documentation must run as written, or be
  marked as illustrative.
- Architecture decisions are recorded as ADRs under `docs/adr/`; do not
  rewrite an accepted ADR — supersede it with a new one.
- This guide uses British English. API names and identifiers keep their
  code spelling.

Questions about where to ask, bug reporting and supported versions are
in [SUPPORT.md](SUPPORT.md); security reporting is in
[SECURITY.md](SECURITY.md).
