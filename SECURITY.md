# Security policy

<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (c) 2026 SOVERA contributors -->

SOVERA is pre-alpha software. This page says how to report a vulnerability
privately, which versions receive fixes, and which signing keys users
should expect to see — so a signature or fingerprint that does *not*
match this page is a finding, not a detail to wave through.

## Reporting a vulnerability

Report privately through **GitHub Security Advisories** for this
repository:

1. Go to the repository's **Security** tab.
2. Choose **Report a vulnerability** and use the private advisories form
   there.

Please do not open a public issue, pull request or discussion for a
suspected vulnerability, and do not publish proof-of-concept material
before a fix is available. There is no monitored security e-mail
address for this project at present; the GitHub Security Advisories
form above is the reporting channel.

Include, where you can: affected version/commit, platform and face
(e.g. GUI, TUI, CLI, Android, extension companion), a description of
the impact, and reproduction steps or a minimal proof of concept.

### What happens next

- **Acknowledgement:** within 7 days where possible.
- **Assessment and fix:** severity triage and a target fix or mitigation
  within the disclosure timeline below.
- **Disclosure:** coordinated public disclosure **90 days** after the
  initial report as the default target — earlier when a fix is ready
  and both sides agree, later only by agreement with the reporter or
  where a fix genuinely cannot land in time (with status updates to the
  reporter in the meantime). Reporters are credited in the advisory
  unless they ask not to be.

## Supported versions

Only the current pre-alpha development line is supported:

| Version | Supported |
|---|---|
| `main` (pre-alpha, unreleased) | Yes — fixes land here |
| Tagged pre-alpha builds | Best effort from `main`; no backport promise |
| Anything older | No |

There is no stable release yet, so there is no long-term-support
branch. Do not deploy SOVERA where you cannot track `main` closely.

## Signing keys users should expect

Public fingerprints only. Private keys never appear in this repository
(the `secrets/` directory is gitignored); a request to "send the
signing key" is never legitimate.

| Purpose | Identifier / fingerprint | Notes |
|---|---|---|
| Extension registry index (Ed25519) | `79f657a2a5f9786b47ae8238b5bd17275a87900e4b97974640873e0b354500e6` | Pinned in the binary as `PRODUCTION_REGISTRY_PUBKEY` (`crates/sovera-ext/src/registry.rs`). Index signatures verify against this key before parsing; see `docs/registry-signing.md`. |
| Debian/RPM repository signing (GnuPG) | `1C23EA459E6BE0EDD6E862D221340396B1D04F73` | Used by the apt repository (`packaging/apt/releaserc`, `SignWith:`) once repo publishing is enabled. Public key: `packaging/apt/repo-public-key.asc`. |
| Android alpha builds (APK Signature Scheme) | Certificate subject `CN=SOVERA Alpha` | Self-signed alpha identity (`docs/release-signing.md`). Integrity/stability only — it proves continuity with the alpha builds, not a CA-backed identity. Android builds require accepting an unknown source. |
| Android GA builds (planned) | Certificate subject `CN=SOVERA GA` | Distinct production identity planned for GA; the alpha key must never be promoted to it. Until a GA key exists and is announced here, treat any "GA" artefact signed otherwise as unauthenticated. |

If a downloaded artefact's signer does not match the table above, do
not install it; report it through the channel above.

## Scope notes

- Dependency advisories and licences are gated in CI by `cargo-deny`
  (`deny.toml`, the `security` job). A failing gate is a security
  finding, not noise to disable.
- The extension system is deny-by-default: extensions hold no authority
  except through the capability gateway, and WASM guests run in the
  separate `sovera-extwasm` companion process holding no credentials.
  See `docs/m6-security.md` for the current STRIDE delta review.
- No telemetry is collected by SOVERA itself (see
  `sovera-docs/docs/10-security.md` §1, §7); there is therefore no
  SOVERA-operated service to report data exposure against.
