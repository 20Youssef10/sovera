# pdk-ts (PDK v0, types only)

Type declarations for the SOVERA host API (`fs`, `ui.palette`, `net`, `log`)
and the one-shot invoke payload/result shapes, per ADR-0017 D4.
Usage: add a triple-slash reference to `sovera.d.ts` at the top of a `.ts`
guest; no runtime dependencies and nothing to install (`types` only).
Build: none. The declaration file is the contract — keep guest code against
these types and the host ABI can evolve underneath it.
Note: at M5, companion invocation is payload-in/result-out with no
guest-to-host callbacks yet, so `net.fetch`/`fs.*` calls in a guest become
live only with the post-M5 callback ABI.
