# ADR-0008: Svelte 5 + TypeScript for the web frontend

Status: **Superseded by ADR-0009 (Slint replaces the web frontend)** | Date: 2026-12

## Context

Tauri 2 is frontend-agnostic. The frontend must render virtualized 100k-row lists at 60 fps, expose rigorous ARIA semantics (11), support hot-swappable theming (13), and stay maintainable by a mixed community of contributors.

Candidates: Svelte 5, SolidJS, React, Vue, Leptos (Rust/WASM).

## Decision

**Svelte 5 (runes) + TypeScript + Vite**, compiled to a static bundle embedded in the app.

Rationale:

- **Performance**: fine-grained reactive updates without VDOM overhead; compiled output is small and fast — matches P-G budgets (list rows as reactive islands over windowed data).
- **Accessibility control**: Svelte leaves the DOM to you — ARIA roles, roving tabindex, and focus management are authored explicitly (required by 11 §4), with none of a component library's opinionated wrappers in the way.
- **Ecosystem/talent**: mainstream enough for community contribution (unlike Leptos today), small enough for a tight core team.
- **Toolchain maturity with Tauri**: first-class Tauri+Svelte scaffolding and docs.

## Consequences

- Frontend code lives in `gui/web` with strict TypeScript (`strict: true`), ESLint + Prettier CI parity with Rust fmt/clippy.
- IPC types are generated from Rust via specta — TypeScript and Rust schemas cannot drift (04 §9).
- State management: Svelte 5 runes stores mirroring the core `Session` change feed; no heavyweight state library.
- Component tests (svelte-testing-library) + axe-core per route in CI; visual regression on a fixture corpus.
- Revisit trigger: if the frontend cannot hold P-G4 (scroll fps) on the weakest Tier-1 device after optimization rounds, fallback plan is a custom-rendered list region via a Tauri custom protocol — documented escape hatch, not the default path.

## Alternatives considered

- **SolidJS**: equally fast and a great fit; smaller community and talent pool tipped the choice to Svelte.
- **React**: largest ecosystem but runtime weight and VDOM re-render costs work against the 100k-row budget; more dependency surface for the supply-chain policy.
- **Vue**: comparable; Svelte's compiled output and explicit-DOM control preferred.
- **Leptos (all-Rust)**: keeps a single language; rejected for now due to ecosystem maturity for complex app UIs and smaller hiring pool — to be revisited post-2.0 if the Rust web framework landscape consolidates.
