#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 SOVERA contributors
"""String-freeze + catalogue coverage gate (ADR-0018 D1C/D4), i18n v1.

Checks, all stdlib-only:
  (a) every `@tr("…")` msgid in `gui/app/ui/app.slint` exists in the English
      catalogue `locales/en/LC_MESSAGES/sovera-gui.po`;
  (b) de/fr/es/zh-CN catalogues cover 100% of the English msgids with
      non-empty msgstrs (and carry no stale extra msgids);
  (c) Rust-face string-literal counts (`crates/sovera-term/src`,
      `crates/sovera-tui/src`, `gui/app/src`) do not exceed the frozen
      counts recorded in the appendix of `docs/i18n-strings.md`. New
      hardcoded literals require a break-glass entry there first.

Usage: python3 packaging/i18n/check_string_freeze.py [repo-root]
       python3 packaging/i18n/check_string_freeze.py --print-counts [repo-root]
Exit status 0 = pass, 1 = failure (details on stdout).
"""

import re
import sys
from pathlib import Path

LOCALES = ["de", "fr", "es", "zh-CN"]
RUST_FACE_DIRS = [
    "crates/sovera-term/src",
    "crates/sovera-tui/src",
    "gui/app/src",
]
STRING_LITERAL = re.compile(r'"([^"\\]|\\.)*"')
TR_MSGID = re.compile(r'@tr\("((?:[^"\\]|\\.)*)"')


def unquote(token: str) -> str:
    token = token.strip()
    if len(token) < 2 or token[0] != '"' or token[-1] != '"':
        return token
    body = token[1:-1]
    out = []
    i = 0
    while i < len(body):
        ch = body[i]
        if ch == "\\" and i + 1 < len(body):
            nxt = body[i + 1]
            out.append(
                {"n": "\n", "t": "\t", "r": "\r", '"': '"', "\\": "\\"}.get(nxt, nxt)
            )
            i += 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def parse_po(text: str) -> list[tuple[str, str]]:
    entries: list[tuple[str, str]] = []
    msgid: str | None = None
    msgstr: str | None = None
    state: str | None = None

    def finish() -> None:
        nonlocal msgid, msgstr
        if msgid is not None and msgstr is not None:
            entries.append((msgid, msgstr))
        msgid = msgstr = None

    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("msgctxt ") or line.startswith("msgid_plural "):
            state = "skip"
            continue
        if line.startswith("msgid "):
            finish()
            msgid = unquote(line[len("msgid ") :])
            state = "id"
        elif line.startswith("msgstr "):
            msgstr = unquote(line[len("msgstr ") :])
            state = "str"
        elif line.startswith('"'):
            if state == "id" and msgid is not None:
                msgid += unquote(line)
            elif state == "str" and msgstr is not None:
                msgstr += unquote(line)
    finish()
    return entries


def catalogue(root: Path, lang: str) -> dict[str, str]:
    path = root / f"gui/app/locales/{lang}/LC_MESSAGES/sovera-gui.po"
    return {
        msgid: msgstr
        for msgid, msgstr in parse_po(path.read_text(encoding="utf-8"))
        if msgid
    }


def slint_msgids(root: Path) -> set[str]:
    text = (root / "gui/app/ui/app.slint").read_text(encoding="utf-8")
    return {unquote(f'"{raw}"') for raw in TR_MSGID.findall(text)}


def rust_literal_counts(root: Path) -> dict[str, int]:
    counts: dict[str, int] = {}
    for rel in RUST_FACE_DIRS:
        total = 0
        for path in sorted((root / rel).rglob("*.rs")):
            total += len(
                STRING_LITERAL.findall(
                    path.read_text(encoding="utf-8", errors="replace")
                )
            )
        counts[rel] = total
    return counts


def frozen_counts(root: Path) -> dict[str, int]:
    doc = (root / "docs/i18n-strings.md").read_text(encoding="utf-8")
    frozen: dict[str, int] = {}
    for rel, count in re.findall(
        r"^\| (crates/[^ |]+/src|gui/app/src) \| (\d+) \|", doc, re.M
    ):
        frozen[rel] = int(count)
    return frozen


def main() -> int:
    args = [a for a in sys.argv[1:] if a != "--print-counts"]
    print_counts = "--print-counts" in sys.argv[1:]
    root = Path(args[0]) if args else Path(__file__).resolve().parents[2]

    if print_counts:
        for rel, count in rust_literal_counts(root).items():
            print(f"| {rel} | {count} |")
        return 0

    failures: list[str] = []

    # (a) @tr msgids ⊆ en catalogue
    en = catalogue(root, "en")
    slint = slint_msgids(root)
    missing_en = sorted(slint - set(en))
    if missing_en:
        failures.append(f"[a] @tr msgids missing from en catalogue: {missing_en}")
    else:
        print(f"[a] PASS: {len(slint)} @tr msgids present in en catalogue")

    # (b) 100% coverage, non-empty, no stale extras
    for lang in LOCALES:
        cat = catalogue(root, lang)
        missing = sorted(set(en) - set(cat))
        empty = sorted(m for m in set(en) & set(cat) if not cat[m].strip())
        extra = sorted(set(cat) - set(en))
        if missing or empty or extra:
            failures.append(
                f"[b] {lang}: missing={missing} empty={empty} stale={extra}"
            )
        else:
            print(f"[b] PASS: {lang} catalogue covers {len(en)} msgids, all non-empty")

    # (c) Rust-face literal counts vs frozen appendix
    frozen = frozen_counts(root)
    current = rust_literal_counts(root)
    for rel in RUST_FACE_DIRS:
        if rel not in frozen:
            failures.append(
                f"[c] {rel}: no frozen count in docs/i18n-strings.md appendix"
            )
        elif current[rel] > frozen[rel]:
            failures.append(
                f"[c] {rel}: {current[rel]} string literals exceeds frozen "
                f"{frozen[rel]} — add a break-glass entry to docs/i18n-strings.md"
            )
        else:
            print(
                f"[c] PASS: {rel} has {current[rel]} string literals (frozen {frozen[rel]})"
            )

    if failures:
        print("FAIL:")
        for failure in failures:
            print(f"  {failure}")
        return 1
    print("PASS: string freeze and catalogue coverage intact")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
