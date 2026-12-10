<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (c) 2026 SOVERA contributors -->

# Support

SOVERA is pre-alpha software. This page says where to ask questions,
how to report a bug usefully, and which versions are supported. It
mirrors [SECURITY.md](SECURITY.md) for anything security-related;
please read that page before reporting a suspected vulnerability.

## Where to ask

- **Questions and usage help:** use GitHub Discussions if it is enabled
  for this repository, otherwise GitHub Issues (choose the *Question*
  issue form). Please search existing discussions and issues first, and
  state which face you are using — GUI, TUI, CLI, Android or the
  extension companion (`sovera-extwasm`).
- **Bug reports:** GitHub Issues, using the *Bug report* form (below).
  Feature requests use the *Feature request* form.
- **Documentation:** start at the [documentation index](docs/README.md);
  architecture is in [docs/architecture.md](docs/architecture.md) and
  milestones in [docs/roadmap.md](docs/roadmap.md).
- **Contributing:** see [CONTRIBUTING.md](CONTRIBUTING.md).

There is no monitored support e-mail address at present, and no chat
channel is operated by the project. Please do not expect faster help
over a private message than in a public question thread — and never send
secrets, tokens or signing material to anyone claiming to offer support.

## Reporting a bug

Use the *Bug report* issue form on GitHub Issues, and include as much
of the following as you can:

- [ ] Affected face: GUI, TUI, CLI, Android, extension
      companion or packaging — and the exact subcommand or screen.
- [ ] SOVERA version or commit (`git rev-parse HEAD` on a source
      build), operating system and architecture (for example
      "Windows 11, x86_64"), and for the GUI/Android faces the Slint
      version if you know it (source builds use Slint 1.19; state
      "unknown" rather than guessing).
- [ ] Minimal steps to reproduce — exact commands, paths in generic
      form (`<dir>/file.txt`), and inputs.
- [ ] Expected behaviour and actual behaviour, including any exit code.
  For the CLI, `cargo run -p sovera-term -- doctor --json` output is
  useful diagnostics.
- [ ] Logs or terminal output, **with secrets removed**: never paste
      passwords, tokens, API keys, signing keys, private keys, cookies,
      or full paths that embed a user name, homedir credential or token.
      Replace them (`/home/<user>/…`, `<redacted>`) before posting.
- [ ] Screenshots for GUI problems, taken after removing private file
      names or details you do not want to publish.

## Security reports

Do **not** open a public issue, pull request or discussion for a
suspected vulnerability. Report privately through GitHub Security
Advisories — the repository's Security tab, "Report a vulnerability" —
exactly as described in [SECURITY.md](SECURITY.md), which also explains
acknowledgement targets, coordinated disclosure and the signing keys
users should expect.

## Supported versions

Only the current pre-alpha development line is supported (mirroring
[SECURITY.md](SECURITY.md)):

| Version | Supported |
|---|---|
| `main` (pre-alpha, workspace version `0.1.0-alpha.5`) | Yes — fixes land here |
| Tagged pre-alpha builds (`v0.1.0-alpha.4` is the last published tag) | Best effort from `main`; no backport promise |
| Anything older | No |

There is no stable release yet, so there is no long-term-support
branch. Do not deploy SOVERA where you cannot track `main` closely.

## Before you ask

1. Search existing [issues](https://github.com/20Youssef10/sovera/issues)
   and, if enabled, Discussions for the same symptom.
2. Reproduce on current `main` if you can; fixes land there first.
3. Reduce the problem: the smallest directory, file or command that
   still fails, with secrets removed (above).
