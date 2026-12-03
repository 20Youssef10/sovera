# ADR-0004: GPL-3.0 licensing

Status: Accepted | Date: 2026-12 | Product decision confirmed by owner

## Context

SOVERA needs an open-source license. Considerations: ecosystem fit (Rust crates are typically MIT/Apache-2.0 and remain usable regardless), preventing closed-source forks of the whole app, and compatibility with dependencies (Slint is triple-licensed with an explicit GPLv3 option — exercised for the GUI layer; ratatui MIT, wasmtime Apache-2.0 with LLVM exception, mlua MIT, etc.). Store distribution is out of scope per ADR-0010, which retires the historical GPL/App Store ambiguity (the 2011 VLC removal class of conflicts) that the original draft glossed over.

## Decision

**GPL-3.0-or-later** for the SOVERA application (crates, GUI, frontend, docs).

Details:

- SPDX: `GPL-3.0-or-later` in Cargo manifests and file headers.
- Third-party permissive dependencies (MIT/Apache/BSD/ISC/MPL) remain usable inside a GPL app; a dependency audit (cargo-deny) enforces license compatibility in CI.
- The *spec documents* are also GPL-3.0-or-later (CC options rejected to keep one license everywhere).
- Trademark (name SOVERA, logo) held separately from code copyright; fair-use policy for forks published with the project.

## Consequences

- Closed-source whole-app forks are impossible without negotiation — protects the "one product, community-driven" vision.
- Companies can still integrate SOVERA's *CLI outputs* and *protocols* (they are not copyleft material) and can write internal plugins (plugins link against the host API but are separate programs communicating via WIT/ABI boundary; the project takes the position that extensions communicating through the documented IPC/WIT boundary are not derivative works — stated openly in the extension docs to encourage the ecosystem).
- Dual-licensing remains possible later only with contributor agreement (CLA not adopted at formation; decision deferred to when a legal entity exists).
- Some potential corporate contributors may avoid GPL; accepted trade-off for user freedom and anti-fork protection.

## Alternatives considered

- **MIT OR Apache-2.0**: maximum adoption, but permits closed forks of the complete app — contrary to the owner's intent.
- **MPL-2.0**: file-level copyleft; weaker protection at the product level.
- **AGPL-3.0**: strongest for network services; SOVERA is not a network service, adds friction without benefit here.

---

**Amendment (2026-12):** distribution is store-free (ADR-0010), so store-GPL acceptance is no longer load-bearing. Slint's GPLv3 option is exercised for the GUI layer (ADR-0009); the whole application remains GPL-3.0-or-later.
