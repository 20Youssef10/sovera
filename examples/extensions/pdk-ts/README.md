# pdk-ts (PDK v0, types only)

Type declarations for the SOVERA host API (`fs`, `ui.palette`, `net`, `log`)
and the one-shot invoke payload/result shapes, per ADR-0017 D4.
Usage: add a triple-slash reference to `sovera.d.ts` at the top of a `.ts`
guest; no runtime dependencies and nothing to install (`types` only).
Build: none. The declaration file is the contract — keep guest code against
these types and the host ABI can evolve underneath it.
Note (updated post-M5, ADR-0018 D2): the companion protocol now
defines post-M5 guest→host callbacks (protocol v2: two-phase `sovera_host_call`
frames, ≤8 calls per invoke, host-side gateway authority in
`crates/sovera-ext`), so `net.fetch`/`fs.*` calls in a guest are
live through that ABI **where a face wires a mount table and host
handler** — as built today no shipped face constructs the hosts
(see `docs/architecture.md`, H3), so treat callback invocation from
the shipped CLI/TUI/GUI as not yet reachable until that wiring lands.
The types below remain the guest-side contract either way.
