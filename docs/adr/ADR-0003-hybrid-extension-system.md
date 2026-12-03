# ADR-0003: Hybrid three-tier extension system (WASM + scripting + native)

Status: Accepted | Date: 2026-12 | Owner remark: "plugin system should be extensible, and support wasm, scripting, and native"

## Context

SOVERA must be extensible across five OSes and all architectures, safely. Single-mechanism options each fail a requirement: pure native dylibs are unsafe and per-platform; pure WASM misses performance-critical backends; pure scripting (Lua/JS) misses both.

## Decision

**Three tiers behind one host API** (09):

1. **W tier — WebAssembly (wasmtime, component model)**: the default ecosystem tier. Sandboxed, capability-scoped, one `.wasm` runs on every OS/arch; Extism-compatible conventions supported as an on-ramp.
2. **S tier — scripting**: Lua 5.4 via mlua (sandboxed env) as the first-class macro/config tier; JS (tier-2, quickjs-class engine) later for ecosystem reach.
3. **N tier — native dylibs**: opt-in, signature-verified, explicit danger-ack; for performance-critical VFS backends and codecs. ABI versioned via `sovera_abi`; refuse-load on mismatch.

The host API is identical across tiers (`api = "0.x"` pre-GA, frozen at 1.0); only runtime and trust differ. Manifest-driven capabilities apply to all tiers (ADR-0005).

## Consequences

- SOVERA ships all three loaders from M5 (14); W + Lua are 1.0-must, JS and native are 1.0-should.
- Security surface grows with tier N: mitigated by signing, per-boot confirm option, audit logging of loads with binary hash (10).
- Maintenance cost: three runtimes bridged to one API — contained by generating bridge code from WIT and by golden API tests per tier.
- Ecosystem strategy: first-party examples in all tiers at GA; WASM is the recommended default in docs.

## Alternatives considered

- **WASM only**: safest, but excludes heavy backends/codecs and lowers the ceiling for performance partners.
- **Scripting only**: safest config story, but no serious VFS/codec extension path.
- **Native only** (Total Commander model): proven ecosystem but unsandboxed, per-platform binaries, trust problems — rejected for an "everyone + capability-security" product.

---

**Note (ADR-0012, 2026-12):** the W tier now executes inside the sandboxed companion host `sovera-extwasm` (see ADR-0012); capability enforcement and the host API remain in the main process, so the three-tier model above is unchanged.
