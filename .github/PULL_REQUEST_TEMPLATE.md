<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (c) 2026 SOVERA contributors -->

## Summary

<!-- What changed and why, in two or three sentences. Link issues or ADRs where relevant: https://github.com/20Youssef10/sovera/blob/main/docs/adr/README.md -->

## Scope

- Crates/areas touched:
- Requirements, ADRs or roadmap items affected:
- Behaviour, docs or both? (behaviour changes should ship their docs in the same PR)

## Testing evidence

<!-- CI is the gate: a local run alone is not sufficient (see CONTRIBUTING.md). List the commands you actually ran and the CI jobs you expect to gate this change. -->

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --all-targets --locked -- -D warnings` (default members), and the CI `core` clippy exclusion form where GUI/Android/`sovera-extwasm` crates are touched
- [ ] `cargo test --locked`, plus per-crate runs for touched crates (for example `cargo test -p sovera-core --locked`, `cargo test -p sovera-tui --locked`)
- [ ] New or changed behaviour has a test
- [ ] CI jobs expected to run and gate: core / smoke / gui-spike / i18n / packaging / docs / budgets / security / budgets-published / tui / extwasm / archives-rar / android-contract / android-build / android-ui (delete as applicable; job ids are from `.github/workflows/ci.yml`)

Local commands run (paste exact commands and a one-line outcome; do not paste secrets or credential-bearing paths):

```text

```

## GUI changes

<!-- Delete this section if the PR does not touch the GUI or Android faces. -->

- [ ] Screenshots attached (before/after where behaviour or layout changed), with private file names/details removed
- [ ] Headless GUI tests considered: `cargo test -p sovera-gui --features gui --locked` (CI `gui-spike` / `i18n` jobs)

## Accessibility impact

- [ ] Assessed: `accessible-role` / `accessible-label` (AccessKit) added or updated for new/changed Slint elements, or no UI element changed
- [ ] No meaning conveyed by colour alone; focus remains visible; keyboard operation preserved
- [ ] AccessKit tree assertion added/updated, or reason none is needed stated here:

## Internationalisation impact

- [ ] No new user-visible string, or: new GUI strings use `@tr("…")` in `gui/app/ui/app.slint` with entries in the `gui/app/locales/<lang>/LC_MESSAGES/sovera-gui.po` catalogues (en/de/fr/es/zh-CN; pseudo-locale is generated)
- [ ] String freeze respected: any new user-visible literal in the Slint tree or Rust faces has a break-glass entry in the FREEZE log of `docs/i18n-strings.md`, and `packaging/i18n/check_string_freeze.py` passes
- [ ] Not applicable — no user-visible string changed

## Documentation and risk

- [ ] Documentation updated in this PR (`README.md` / `docs/`, or "no doc change needed because …" stated here)
- [ ] Performance budget impact assessed (budgets P-C1/P-C2/P-F1/P-H1, and published M6 budgets where relevant), or noted why unaffected
- [ ] Security impact assessed (capability store, extension host, `gui/native`, `unsafe`, dependencies — `cargo-deny` gate in the `security` job)
- [ ] No secrets, tokens, signing material or credential-bearing paths in the diff, commit messages or screenshots
- [ ] Two reviewers requested where required by [docs/CONTRIBUTING.md](https://github.com/20Youssef10/sovera/blob/main/docs/CONTRIBUTING.md) (VFS backend/trait, extension host/capability/companion protocol, `gui/native`, `unsafe`)
- [ ] I have read and agree to follow the [Code of Conduct](https://github.com/20Youssef10/sovera/blob/main/CODE_OF_CONDUCT.md)
