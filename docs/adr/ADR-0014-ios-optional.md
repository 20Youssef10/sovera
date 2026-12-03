# ADR-0014: iOS is an optional, best-effort target

Status: Accepted | Date: 2026-12 | Amends ADR-0009 (rollout), ADR-0010 (iOS channel), ADR-0013 (iOS acceptance) | Product decision confirmed by owner

## Context

ADR-0001/ADR-0009 committed SOVERA to **all five platforms in the first public release**, and ADR-0010/ADR-0013 carried iOS through the same GA gates as the desktop platforms and Android. The owner now states that **iOS is not important and is optional**: it should not gate the release, drive staffing, or hold up the roadmap. This is consistent with the platform's constraints — no package manager, no store channel under ADR-0010, an alpha-stage AccessKit adapter, and a signing/sideload experience that is hostile to the "everyone" audience.

## Decision

1. **GA platforms are Windows, macOS, Linux and Android.** iOS is **optional and best-effort**: the code stays in the workspace and CI, but iOS builds do not gate milestones, releases, budgets or the a11y sign-off.
2. **Roadmap effect**: M4 is Android-focused. iOS bring-up is a background track (build + smoke in nightly CI) and may land at any point before or after 1.0; it is never a blocker.
3. **Budgets and gates**: P-G2/P-M3 and the TalkBack acceptance journeys apply to Android. The VoiceOver journeys (ADR-0013) apply **only when an iOS build is published**, and are not part of the 1.0 success criteria.
4. **Distribution**: the iOS `.ipa` channel described in ADR-0010 remains documented for when a build ships (GitHub Releases + sideload/EU web distribution); it is not part of the GA distribution readiness table.
5. **Claims**: all "five platforms at GA" wording becomes "four GA platforms, with iOS as an optional best-effort build". Marketing and docs must not promise iOS parity.

## Consequences

- Schedule and staffing risk drop: mobile effort concentrates on Android; iOS adapter work (ADR-0013) is scoped to "when built".
- The differentiator set narrows honestly: SOVERA is the **four-platform + optional iOS** tri-face manager; Spacedrive remains the funded five-target competitor (still pre-1.0).
- The `com.exapps.sovera` bundle id, iOS signing notes and Files-provider design stay in the docs as a dormant recipe rather than a commitment.
- Re-promoting iOS to GA later requires a new ADR with an a11y/performance/budget gate and a distribution decision (TestFlight would then need explicit approval; it remains excluded today).

## Alternatives considered

- **Keep iOS as a GA gate**: contradicts the owner's decision and concentrates risk on the least distributable platform — rejected.
- **Remove iOS code and docs entirely**: loses optional reach at near-zero cost now that the bridge design exists (ADR-0013) — rejected; best-effort is cheaper than deletion.
- **Silently drop iOS from claims only**: leaves roadmap, budgets and success criteria contradicting the docs — rejected.
