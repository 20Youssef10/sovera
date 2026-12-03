# ADR-0002: Single multi-call terminal binary

Status: Accepted | Date: 2026-12

## Context

SOVERA ships a CLI and a TUI. Packaging options:

1. **One multi-call binary** (`sovera` = TUI when interactive; `sovera <subcommand>` = CLI) — busybox/git pattern.
2. One TUI-only binary with an internal `:` command bar; scripting via shell-outs (yazi-style).
3. Split binaries: `fmtui` + `fmctl`.

## Decision

**One multi-call binary, `sovera`** (with `sov` alias). Subcommand surface specified in 07.

## Consequences

- One artifact to distribute, sign, and install per platform/arch — simplifies cargo-dist pipelines, package recipes, and the user's PATH.
- `sovera` with no args on a TTY opens the TUI (muscle-memory friendly); on a pipe it prints help and exits 2 (never hangs in scripts).
- The binary must keep cold start < 100 ms even with the TUI linked: CLI paths are feature-gated at compile time; TUI modules load lazily; plugin hosts initialize on demand.
- Picker mode (`sovera pick`) makes the same binary a standard component in shell workflows (nnn-proven pattern).
- Exit codes and JSON contracts are the public API (stable from 1.0) since one binary serves both humans and scripts.

## Alternatives considered

- **TUI-only + `:` bar**: leaves scripting to shell-outs, weaker automation story for sysadmin persona; rejects.
- **Split binaries**: cleaner separation, but doubles packaging surface, invites version skew between `fmtui` and `fmctl`, and complicates the "one product" promise.

---

**Amendment (ADR-0012, 2026-12):** the W-tier WASM runtime moved out of the single binary into the optional companion host `sovera-extwasm` so the P-B1/P-T1 budgets hold. `sovera` remains one multi-call binary; see ADR-0012.
