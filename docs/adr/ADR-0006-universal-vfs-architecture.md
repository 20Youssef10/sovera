# ADR-0006: Universal VFS with phased backend delivery

Status: Accepted | Date: 2026-12 | Product decision: "both local/remote/cloud filesystems will be supported"; v1 scope answer: "Local"

## Context

Two owner inputs must be reconciled: (a) all storage classes — local, remote, cloud — are supported by the product; (b) the first release should focus on local. Naive readings either cut remote/cloud from the architecture or delay their design and bake in local-only assumptions.

## Decision

**Fix the universal VFS architecture at 1.0; phase only the backend implementations** (08):

- 1.0 ships: `Vfs` trait + mount registry + URI scheme + caching/watch model + **local** and **archive** backends (M-priority).
- 1.1 ships: **remote** (SFTP, FTPS, FTP, WebDAV) — complete behind a flag from M6 nightlies.
- 1.2 ships: **cloud** (S3-compatible, OneDrive, Google Drive, Dropbox).
- Mobile SAF/document-picker locations are 1.0 (they are "local" from the user's perspective).
- The conformance suite (08 §10) is written once and inherited by every backend, so a new backend cannot claim support without passing the same contract as `local`.

## Consequences

- The core, UI, search, tools, extensions, and tests are written against the trait from day one — no local-only shortcuts (e.g. `std::path::Path` never leaks past the local backend boundary; `VfsPath` everywhere).
- Capability scopes, conflict policies, and watch degradation semantics are designed for remote realities (auth expiry, partial writes, ETag conflicts) in the first pass, avoiding a painful retrofit.
- Users get a coherent story: 1.0 announces "remote and cloud backends are next, the API is already in place", and 1.1/1.2 are additive releases with no UX break.
- Risk: trait design must anticipate unknown backend needs — mitigated by capability flags (`BackendCaps`), typed `Unsupported` errors, and by studying KIO/GVfs/mc-extfs precedents during M0 design reviews.

## Alternatives considered

- **Local-only architecture, add VFS later**: fastest to 1.0 but guarantees a rewrite of every feature when remote lands — rejected.
- **Ship all backends at 1.0**: contradicts the owner's v1 scope answer and stacks protocol QA (SFTP servers, OAuth flows, rate limits) on top of five-platform day-one risk — rejected for GA timing, not for direction.
- **Delegate remote/cloud to OS mounts (gvfs/rclone sidecars)**: punts the UX, breaks mobile, and adds unmanaged dependencies; rclone remains a *user option*, not the product mechanism.

---

**Amendment (2026-12, doc 14):** the "complete behind a flag from M6 nightlies" timing is superseded — remote/cloud implementation starts **after the 1.0 code freeze** in the 1.1/1.2 cycles. The universal VFS trait, URI scheme, mount registry, capability model and conformance suite remain fixed at 1.0; only implementation scheduling moved.
