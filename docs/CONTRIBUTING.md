# Contributing to SOVERA

SOVERA is GPL-3.0-or-later. By contributing you agree that your contribution is licensed under the same terms.

Read [architecture.md](architecture.md) for the crate you are changing and [adr/README.md](adr/README.md) for the decisions behind it. If a change alters an accepted decision, propose a new ADR; do not rewrite an existing one.

## Verification

**CI is the verification gate.** The GitHub Actions workflows are the only place the full matrix runs, and they are what a pull request is judged on. Do not treat a local run as sufficient evidence. The jobs below are the ids in [`ci.yml`](../.github/workflows/ci.yml), which is the source of truth if this table drifts.

| Workflow | What it verifies | Blocking |
|---|---|---|
| `core` | Formatting, clippy with warnings denied, unit/integration and doc tests, on the Tier-1 host matrix, plus an Apple Silicon cross-check | Yes, on every PR |
| `smoke` | CLI JSON contracts (`ls`, `ext list`, `doctor`, `archive list`) and exit code 6 for a missing path | Yes — needs `core` |
| `gui-spike` | Slint headless spike, GUI clippy and tests (AccessKit tree assertions, snapshots, budgets, scripted actions), preview renderer tests | Yes on touched GUI paths — needs `core` |
| `i18n` | Pseudo-locale generation, string-freeze and catalogue-coverage check, GUI tests with bundled translations and under the pseudo locale | Yes on touched GUI paths — needs `core` |
| `packaging` | Packaging validation: shell/YAML lint, Homebrew/AUR/winget renderer dry-runs, deb/rpm dry-runs, NSIS compile smoke | Yes, on every PR |
| `docs` | Link check (lychee, offline) over `README.md` and `docs/` | Yes — needs `core` |
| `budgets` | Absolute performance budgets P-C1/P-C2/P-F1/P-H1 | Yes — needs `core` |
| `security` | `cargo-deny check advisories licenses bans sources` over the locked graph (`deny.toml`) | Yes, on every PR; blocks merge on failure |
| `budgets-published` | Published M6 budget measurements (listing, search, copy, preview, contrast, extension invoke, companion size) | Yes — needs `core` |
| `tui` | TUI snapshot, key, pty and budget tests, plus clippy with warnings denied (Ubuntu) | Yes — needs `core` |
| `extwasm` | `sovera-extwasm` companion tests and release build, Rust WASM examples, TypeScript example build | Yes — needs `core` |
| `archives-rar` | `sovera-archive` tests with the `rar` feature | Yes — needs `core` |
| `android-contract` | Android a11y/SAF/JNI facade seams on the host, including the `saf` feature conformance suite | Yes — needs `core` |
| `android-build` | Three per-ABI APKs (arm64-v8a, armeabi-v7a, x86_64) via NDK cross-compile and Gradle | Yes for Android work — needs `core`, `android-contract` |
| `android-ui` | Emulator (API 35) UI tree/label/role smoke and mobile budget harness; tree/labels/roles only, never spoken output | Yes — needs `core`, `android-build` |

### Local loop

The portable crates build without platform SDKs. Run these before opening a pull request:

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`cargo` uses `default-members` from the workspace manifest (the 13 `crates/*`, including `sovera-extwasm`), which excludes only `gui/app`, `gui/native` and `gui/android`. The CI `core` job runs the equivalent checks across the workspace with explicit `--exclude` flags for the GUI/Android crates and `sovera-extwasm`.

**GUI and Android builds need extra toolchains.** They require the Slint desktop toolchain, Android NDK, JNI and platform SDKs; install them as the relevant job in [`ci.yml`](../.github/workflows/ci.yml) does, which is the source of truth for exact versions and packages. If a change touches `gui/` or a mobile bridge, say so in the pull request and let CI exercise it.

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org/):

```
<type>(<scope>): <summary>
```

- Types: `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`.
- Scope: the crate or area, for example `sovera-vfs`, `gui`, `docs`, `ci`.
- Summary: imperative mood, lower case, no trailing full stop.
- A breaking change uses `!` after the type or scope and a `BREAKING CHANGE:` footer.

Examples:

```
feat(sovera-vfs): add archive backend conformance fixtures
fix(sovera-term): keep JSON output valid when a path is missing
docs(adr): add ADR-0015 for the search index
```

Keep commits focused. A commit that changes behavior and its documentation together is preferred over a follow-up "docs" commit.

## SPDX headers

Every new **Rust** source file starts with an SPDX header (103/103 tracked `.rs` files are headered at audit time), and new files of other types should carry one too where the file type has a comment syntax — the historic patchiness in `.toml`/`.sh`/`.lua`/`.kts` and workflow YAML (see the audit) is a known gap, not a licence to add more unheadered files. Header syntax by file type:

```rust
// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors
```

```toml
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 SOVERA contributors
```

Do not remove or reword existing headers. Generated files carry the header of the generator's template.

## Unsafe code

- `#![forbid(unsafe_code)]` is required at the crate root of `sovera-core`, `sovera-search`, `sovera-theme`, `sovera-term`, `sovera-a11y`, `sovera-testkit`, `sovera-hash`, `sovera-tui`, `sovera-preview`, `sovera-archive` and `sovera-ext` (the last five share the same root form). `#![deny(unsafe_code)]` — which, unlike `forbid`, can be relaxed locally — is what `sovera-vfs`, `gui/app`, `gui/native` and `gui/android` actually carry, because ADR-0016 sanctions specific sites there; do not describe `gui/app` as `forbid`.
- `unsafe` is confined to `gui/native` and backend FFI crates (the sanctioned SAF/JNI sites). It is not permitted in core logic, tests, benchmarks or examples as a shortcut.
- Every `unsafe` block carries a `// SAFETY:` comment that states the invariant being relied on and why the surrounding code upholds it.
- Removing an `unsafe` block is always welcome. Adding one requires the review rule below.

## Review rules

Two reviewers are required for any change to:

- a VFS backend or the `VfsBackend` trait;
- the extension host, the capability grant store, or the companion-host protocol;
- native integrations in `gui/native`;
- anything containing `unsafe`.

Both reviewers must approve. For all other changes, one reviewer is sufficient.

Reviewers check correctness, tests, budget impact, accessibility impact and documentation. A change that alters user-visible behavior without a documentation update is incomplete.

Slint minor upgrades go through the snapshot and visual-regression matrix before merge, and a known-good Slint minor is pinned per release.

## Quality gates

A pull request must satisfy all of the following before merge:

- `cargo fmt --all --check` passes.
- `cargo clippy --all-targets -- -D warnings` passes.
- `cargo test` passes, and new behavior has a test.
- No line-coverage gate is currently enforced in CI (no coverage tool runs in `ci.yml` — the only "coverage" hits are the i18n catalogue checks). An earlier 85% line-coverage requirement for `sovera-core`/`sovera-vfs*`/`sovera-search` is therefore **withdrawn as unenforced**: do not claim a coverage percentage in a pull request unless you actually measured it with the tool you name. New behaviour still needs a test (above).
- Public items in core crates have documentation; doc examples compile or are marked `no_run`.
- No unbounded channels or queues are introduced; backpressure is required at every boundary.
- No blocking I/O, lock acquisition or hashing on a UI thread.
- Performance-sensitive changes include benchmark evidence, or a note explaining why the budget is unaffected.
- Accessibility-sensitive changes include an AccessKit tree assertion or a note explaining why none is needed.

## Pull request checklist

Copy this into the pull request description:

```markdown
## Summary
<!-- What changed and why, in two or three sentences. -->

## Scope
- Crates/areas touched:
- Requirements or ADRs affected:

## Verification
- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test`
- [ ] New or changed behavior has a test
- [ ] CI jobs expected to run (ids from `ci.yml`, see the Verification table above): core / smoke / gui-spike / i18n / packaging / docs / budgets / security / budgets-published / tui / extwasm / archives-rar / android-contract / android-build / android-ui, as applicable

## Risk
- [ ] Performance budget impact assessed
- [ ] Accessibility impact assessed
- [ ] Security review needed (capability store, extension host, native code, unsafe)
- [ ] Documentation updated in this pull request

## Review
- [ ] Two reviewers requested for unsafe, native, backend or extension-host changes
```

## Documentation

- Update [architecture.md](architecture.md) when the crate map, process topology, capability boundary or renderer policy changes.
- Update [roadmap.md](roadmap.md) only when milestone scope or exit criteria change; the roadmap is a commitment, not a scratchpad.
- Put user-facing instructions in the README or a dedicated guide, with runnable examples.
- Mark any example that has not been executed as illustrative.
- Use British English in prose (behaviour, licence as a noun, organisation) and keep API names and identifiers in their code spelling (for example `color`) where the code uses them.

## Reporting defects

Include the platform, version, exact steps, expected and actual behavior, and any diagnostic output. Security issues are reported privately to the maintainers, not in a public issue.
