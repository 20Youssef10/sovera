# ADR-0019: Archive codec pins supersede ADR-0017 D3 (zip 9.x, sevenz-rust2)

Status: Accepted | Date: 2026-12-11 | Supersedes: ADR-0017 D3 codec pins only (format/driver scope unchanged) | Extends: ADR-0017, ADR-0018

## Context

ADR-0017 D3 pinned the archive codecs for M5: `zip = "2"` (locked 2.6.1, 9.9.0 explicitly deferred) and `sevenz-rust` 0.6.1 (with its `bzip2 ^0.4.4` pin kept switched off). During M6 security remediation the pins actually landed differently, recorded only in a comment in the root `Cargo.toml` (`Cargo.toml:76-81` at audit time). The dependency graph as locked today (`Cargo.lock`) resolves **zip 9.9.0**, **sevenz-rust2 0.27.0**, with bzip2 from the Rust port (`libbz2-rs-sys` 0.2.7 via `bzip2` 0.6.1), `reduced` `lzma`/`xz` codecs via `xz2`/`lzma-sys` 0.1.20, and `zstd` 0.14. ADR-0017 was never amended, so the record and the tree disagreed — the classic silent-supersession failure ADR append-only discipline exists to prevent.

## Decision

1. **Zip: `zip = "9"`** (workspace pin, `default-features = false`, features `deflate`, `bzip2`, `zstd`, `lzma`, `xz`, `time`), resolving to 9.9.0. This executes ADR-0017 D3's own reversal trigger ahead of schedule: the 2.6.1 line accumulated the RUSTSEC-2026-0367/0368/0369/0429/0545/0548 advisories against zip 2.6.1 cited in `Cargo.toml`, and remaining on 2.x was no longer the low-churn option. Preview and archive now share the single workspace 9.x pin.
2. **7z: `sevenz-rust2 = "0.27"`** (`default-features = false`, `compress` feature only, no AES/bzip2 codecs), resolving to sevenz-rust2 0.27.0. This executes ADR-0017 D3's stated reversal ("upstream/fork lifts pin") for the unmaintained `sevenz-rust` (RUSTSEC-2026-0245/0246 against the predecessor, per `Cargo.toml`).
3. **RAR stays opt-in and out of shipped builds.** `unrar` 0.5.8 remains behind `sovera-archive`'s `rar` feature only, enabled by no shipped face and exercised only by the `archives-rar` CI job. The bundled UnRAR licence terms (not the wrappers' crates.io `MIT OR Apache-2.0` metadata expression) govern any future enablement: the required notice paragraph is reproduced in `packaging/third-party-notices.md`, and the commercial-use assessment in `docs/m6-security.md` must be revisited before `rar` is enabled in any shipped build (see §3 of that document). Note the related deviation from ADR-0017 D7 that this ADR records openly: no committed tiny `sample.rar` exists in the tree; the tests synthesise RAR4 bytes by hand (acknowledged in `crates/sovera-archive/src/rar_backend.rs`).
4. **No other ADR-0017 decision changes.** The module map (D1), data flows (D2), format table beyond the two codec pins, host API (D4), face scope (D5), examples (D6) and test/CI discipline (D7) stand as written; ADR-0017 itself is unchanged except for the one-line superseded-by banner added under this ADR's authority, per the banner precedent of ADR-0001/ADR-0008.

## Consequences

- The tree and the record agree again: `zip` 9.9.0 and `sevenz-rust2` 0.27.0 are the supported pins; downgrading to zip 2.x or sevenz-rust requires a new ADR, not a quiet edit.
- New codec surface (zip 9.x feature set, sevenz-rust2 `compress`-only) is covered by the existing `sovera-archive` mount guards and the `security` cargo-deny job; see `docs/m6-security.md` §1.1 for the archive-parser threat rows.
- The `rar` opt-in remains a licence-gated shape, not a shipped feature: enabling it in a desktop face later is a new decision that must discharge the UnRAR notice/commercial-use assessment first.
- `Cargo.toml`'s comment remains a convenient pointer, but this ADR — not the comment — is now the record of *why* (RUSTSEC rationale).

## Alternatives considered

- **Stay on zip 2.6.1** (ADR-0017 D3 as written): rejected — six RUSTSEC advisories against 2.6.1 made deferral the riskier option.
- **Stay on sevenz-rust 0.6.1**: rejected — unmaintained upstream with the `bzip2 ^0.4` pin problem ADR-0017 already identified; the maintained fork lifts it.
- **Edit ADR-0017 D3 in place**: rejected — ADRs are append-only (`docs/adr/README.md`); supersession by new ADR is the convention, with only the precedented status banner touched in the old file.
