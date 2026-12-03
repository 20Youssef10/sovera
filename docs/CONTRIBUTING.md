# Contributing to SOVERA

SOVERA is GPL-3.0-or-later. By contributing you agree that your contribution is licensed under the same terms.

Read [architecture.md](architecture.md) for the crate you are changing and [adr/README.md](adr/README.md) for the decisions behind it. If a change alters an accepted decision, propose a new ADR; do not rewrite an existing one.

## Verification

**CI is the verification gate.** The GitHub Actions workflows are the only place the full matrix runs, and they are what a pull request is judged on. Do not treat a local run as sufficient evidence. The workflow names below describe the target layout, established during M0.

| Workflow | What it verifies | Blocking |
|---|---|---|
| `core` | Formatting, clippy with warnings denied, unit and integration tests, dependency audit, coverage, on the Tier-1 host targets | Yes, on every PR |
| `faces` | TUI snapshot matrix, Slint in-process end-to-end and visual tests, AccessKit tree assertions, CLI golden JSON, companion protocol fuzzing | Yes, on touched paths |
| `mobile` | Android build and emulator smoke tests; TalkBack journeys at release gates. iOS builds are nightly and never blocking | Android is release-blocking from M4 |
| `matrix-full` | All Tier-1 and Tier-2 targets, including cross-compilation and QEMU smoke | Nightly; issues are filed automatically |
| `bench` | Performance budgets and trend data | Nightly and release branches |
| `release` | Signed artifacts, SBOM, checksums, installers and package-manager manifests | Tags |

### Local loop

The portable crates build without platform SDKs. Run these before opening a pull request:

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`cargo` uses `default-members` from the workspace manifest, which excludes `gui/app` and `gui/native`. The CI `core` job runs the equivalent checks across the workspace.

**Do not attempt local GUI or Android builds.** They require the Slint desktop toolchain, Android NDK, JNI and platform SDKs, and they are built in CI. If a change touches `gui/` or a mobile bridge, say so in the pull request and let CI exercise it.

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

Every new source file starts with an SPDX header using the comment syntax of the file type:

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

- `#![forbid(unsafe_code)]` is required at the crate root of `sovera-core`, `sovera-search`, `sovera-theme`, `sovera-term` and `gui/app`.
- `unsafe` is confined to `gui/native` and backend FFI crates. It is not permitted in core logic, tests, benchmarks or examples as a shortcut.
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
- Line coverage stays at or above 85% for `sovera-core`, `sovera-vfs*` and `sovera-search`; a decrease needs a justification in the pull request.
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
- [ ] CI workflows expected to run: core / faces / mobile / bench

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
- Use American spelling and API names (`color`, not `colour`) for consistency with the code and the ADRs.

## Reporting defects

Include the platform, version, exact steps, expected and actual behavior, and any diagnostic output. Security issues are reported privately to the maintainers, not in a public issue.
