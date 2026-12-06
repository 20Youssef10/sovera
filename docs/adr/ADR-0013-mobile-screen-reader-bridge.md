# ADR-0013: Mobile screen-reader bridge — resolves the TalkBack and VoiceOver gates

Status: Accepted | Date: 2026-12 | Amends ADR-0009 and doc 11/14 (M4 gates resolved) | Product decision: Android GUI accessibility ships at 1.0; iOS only when the optional build ships (ADR-0014)

## Context

ADR-0009 left **two** open runtime gates at M4: `SPIKE-A11Y-ANDROID` (TalkBack) and `SPIKE-A11Y-IOS` (VoiceOver), because Slint's mobile backends did not visibly wire the mobile AccessKit adapters. Re-checking the upstream state in December 2026 changes the calculus:

- `accesskit_android` **0.9.1** is the pinned Android adapter for Slint 1.19 (pre-1.0 but shipping), with two integration shapes: the low-level `Adapter` (JNI + `View.AccessibilityDelegate`) and `InjectingAdapter` behind the `embedded-dex` feature, which injects accessibility into an arbitrary Android view without modifying the view class. The originally evaluated **0.7.3** shares the same `InjectingAdapter`/`embedded-dex` design and is retained only for provenance — it is not the pinned version (see the amendment below).
- `accesskit_ios` **0.2.2** (Oct 2026) exposes an AccessKit tree through UIKit's `UIAccessibility` protocols with both low-level and higher-level adapters.
- `accesskit_winit` **0.33** provides Android (GameActivity) and iOS handlers; Slint's winit backend on iOS exposes its UI via AccessKit with the `accessibility` feature (enabled by default).

The gates were schedule risk, not a technical impossibility. Waiting for upstream Slint wiring would make them unresolved at M4 and force the TUI fallback; owning the bridge is cheaper and deterministic.

## Decision

1. **`sovera-a11y` crate**: a pure-Rust module that builds a canonical AccessKit `TreeUpdate` (stable `NodeId`s per pane/tab/row/dialog) from the same `Session`/UI state that drives the Slint models. Actions (focus, activate, select, dismiss) are routed back through the capability facade. On desktop, Slint's own AccessKit producer remains authoritative and the `sovera-a11y` tree is checked against it in M3 contract tests; on mobile, `sovera-a11y` is the published tree.
2. **Android (gate 1 resolved)**: `gui/native/android` attaches `accesskit_android::InjectingAdapter` (`embedded-dex` feature) to the activity's root view via the existing JNI bridge, with `android:useEmbeddedDex="true"` and `useLegacyPackaging = false` in the Gradle config. Tree patches are pushed on core change-feed callbacks; TalkBack actions return through the facade. Live-region announcements use `AccessibilityNodeInfo` live-region properties, **not** `announceForAccessibility` (Google is deprecating the announcement APIs).
3. **iOS (gate 2 resolved)**: use Slint's winit backend with `accessibility` on iOS and verify VoiceOver exposure via `accesskit_winit`; if the published tree is incomplete, `gui/native/ios` attaches `accesskit_ios::Adapter` (0.2.2+) to the backing `UIView` and posts `UIAccessibility` announcements/layout changes. Both branches are specified — there is no "wait and see".
4. **M4 exit criteria are acceptance journeys, not discovery**: on emulator/simulator plus at least two physical devices each, TalkBack and VoiceOver must complete — navigate the tree, open a row, switch tabs, select a file, open a dialog with focus trap and return of focus on close, hear transfer progress/completion, and invoke a context action. For Android these are ordinary blocking acceptance tests (doc 11 §7) and GUI mobile GA is **no longer conditional**; VoiceOver runs only when an optional iOS build is published (ADR-0014) and the TUI fallback is no longer the plan of record for 1.0.
5. **Adapter-version pinning**: pin known-good AccessKit adapter versions per Slint release — for Slint 1.19 the Android bridge pins `accesskit_android = "=0.9.1"` together with `accesskit = "=0.25.2"`, matching the canonical `sovera-a11y` tree; verify the macOS list-item label fix (upstream accesskit#756, released in 0.25) is present via `sovera doctor a11y`.

## Consequences

- WCAG 2.2 AA is claimed for mobile GUI at 1.0 only after the M4 acceptance journeys pass; previously deferred accessibility work moves into M0-M4 with a named crate owner.
- One extra dependency set (Android `.dex`, iOS adapter) and a small APK size impact, inside the per-ABI size budget; the a11y-tree patch cost is measured inside the 16 ms frame budget (12).
- Adapter coverage is not full schema parity (rich text/ hypertext unsupported): code/Markdown previews are announced as labelled plain text with an explicit "code preview" role — an honest documented limitation, not a gate.
- Residual upstream risk (adapter bugs, Slint version bumps) is handled by the existing SR matrix and version pinning (doc 11 §8).

## Alternatives considered

- **Wait for Slint to wire the mobile adapters**: rejected — unowned schedule, would push GUI mobile a11y to 1.1 against the "everyone" pillar.
- **Native-only accessibility widgets**: rejected — would fork the Slint UI and break one-core consistency.
- **Keep TUI as the accessible mobile face**: retained as a universal fallback (terminal text works everywhere), but no longer the 1.0 plan for the GUI.

---

**Amendment (ADR-0014, 2026-12):** iOS is optional and best-effort. The iOS branch of this design (decision 3) is implemented only when an iOS build ships; the Android `embedded-dex` path is the 1.0 GA commitment.

**Amendment (version pin, 2026-12-05):** The Android bridge pins `accesskit_android = "=0.9.1"` (with `accesskit = "=0.25.2"`), not the originally evaluated 0.7.3. Crates.io metadata ([0.7.3 dependencies](https://crates.io/api/v1/crates/accesskit_android/0.7.3/dependencies), [0.9.1 dependencies](https://crates.io/api/v1/crates/accesskit_android/0.9.1/dependencies)) shows 0.7.3 requires `accesskit ^0.24.0`, whereas 0.9.1 requires `accesskit ^0.25.2` (with `accesskit_consumer 0.39.2`, `jni 0.21.1` and the `embedded-dex` feature still present). SOVERA's canonical `TreeUpdate` uses `accesskit = "=0.25.2"` pinned in `sovera-a11y` to match Slint 1.19.1, so 0.7.3 cannot accept that tree while 0.9.1 can. The design promise — `InjectingAdapter`, `embedded-dex` and live-region announcements — is unchanged; only the adapter version pin moves.
