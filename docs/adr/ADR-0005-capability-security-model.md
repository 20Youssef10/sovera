# ADR-0005: Capability-based security model

Status: Accepted | Date: 2026-12 | **Amended by ADR-0009** (Layer 1 redefined in-process) | Product decision confirmed by owner

## Context

SOVERA touches the user's entire digital life (files, credentials, remote mounts) and runs third-party extensions. Options for the permission model:

1. **OS defaults** — whatever the OS grants the process; simple, but plugins inherit full access and remote mounts live or die by config-file security.
2. **Capability grants** — every access (path scopes, origins, keychain namespaces) is an explicit, revocable user grant; extensions declare and receive subsets.
3. **Hardened/deny-all profile** — strictest, but hostile to the "everyone" audience.

## Decision

**Layered capability model** (10):

- Layer 1: the in-process **facade** (ADR-0009): faces reach data only through capability-checked core entry points — deny-by-default by construction, tested for bypasses.
- Layer 2: SOVERA grant store (SQLite) for user-facing scopes: `fs.read/write/trash` on path prefixes (incl. mount URIs), `mount.manage`, `net.fetch` (extensions only), `secrets.use` namespaces, `ext.load.native`.
- Layer 3: Extension capabilities declared in `sovera.toml` manifests and approved at install (ADR-0003).

Grants are revocable at any time with immediate effect; prompts are non-spoofable (rendered by host chrome); first-run wizard grants minimal roots; a hash-chained audit log records every grant change, denial, mutation, and native load.

## Consequences

- The "files are shown, never sent" principle becomes enforceable and visible (vision pillar 7).
- TUI/CLI enforce Layer 2 directly (they are the user) with `--scope` overrides and interactive prompts; the GUI enforces Layers 1+2 via the facade (ADR-0009).
- Implementation cost: grant store, prompt UX in three faces, audit chain, and denial tests in every face — budgeted in M0-M2 and gated by the security test suite (10 §9).
- Prompt fatigue risk: mitigated by scope design (grant the Downloads folder, not each file), remember options, and a grant-freeze mode for shared/kiosk use.

## Alternatives considered

- **OS-only**: one line of code, zero protection against plugin abuse, no cross-face consistency — rejected.
- **Pure hardened profile**: safest default posture but contradicts the "everyone" usability pillar; kept as an optional mode (grant-freeze) instead of the base model.
- **Full-blown OS sandboxing (containers/bubblewrap per plugin)**: disproportionate complexity and platform fragmentation for 1.0; **amended by ADR-0012** — untrusted WASM now runs in a separate companion host process where one exists, native wrappers only.
