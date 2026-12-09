#!/usr/bin/env python3
"""Render the Homebrew formula (and optionally the cask) for a release.

Inputs come from CLI flags, optionally defaulted from a prepare
MANIFEST.json-style file (--manifest) with keys: ``version``,
``formula_sha256``, ``cask_sha256_arm``, ``cask_sha256_intel``.

Outputs (into --out):
    sovera.rb        rendered CLI source formula (from sovera-formula.rb.tmpl)
    sovera-cask.rb   rendered GUI cask (from sovera.rb.tmpl), only when
                     --cask-url/--cask-sha256-arm/--cask-sha256-intel are
                     all supplied (we prepare tarballs, not .dmg files,
                     so the cask render is opt-in until a .dmg exists)

Exit codes: 0 ok, 1 write failure, 2 invalid input.

Example:
    python3 packaging/homebrew/render.py --version 0.1.0 \
        --formula-url https://github.com/20Youssef10/sovera/archive/refs/tags/v0.1.0.tar.gz \
        --formula-sha256 <64hex> --out build/homebrew
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SHA256_RE = re.compile(r"\A[0-9a-fA-F]{64}\Z")


def check_url(flag: str, value: str) -> str:
    if not value.startswith("https://") or len(value) <= len("https://"):
        raise ValueError(f"{flag} must be an https:// URL, got {value!r}")
    return value


def check_sha(flag: str, value: str) -> str:
    if not SHA256_RE.match(value):
        raise ValueError(f"{flag} must be exactly 64 hexadecimal characters")
    return value.lower()


def render(template: str, replacements: dict[str, str]) -> str:
    out = template
    for key, value in replacements.items():
        out = out.replace(key, value)
    leftover = re.findall(r"__[A-Z0-9_]+__", out)
    if leftover:
        raise ValueError(f"unrendered placeholders remain: {sorted(set(leftover))}")
    return out


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="render.py", description=__doc__)
    p.add_argument("--version", help="release version without leading v")
    p.add_argument("--formula-url")
    p.add_argument("--formula-sha256")
    p.add_argument("--cask-url")
    p.add_argument("--cask-sha256-arm")
    p.add_argument("--cask-sha256-intel")
    p.add_argument("--manifest", type=Path, help="optional JSON defaults")
    p.add_argument("--out", required=True, type=Path)
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    defaults: dict = {}
    if args.manifest:
        try:
            defaults = json.loads(args.manifest.read_text(encoding="utf-8"))
        except (OSError, ValueError) as exc:
            print(f"error: cannot read manifest: {exc}", file=sys.stderr)
            return 2

    def pick(value: str | None, *keys: str) -> str | None:
        if value:
            return value
        for key in keys:
            found = defaults.get(key)
            if isinstance(found, str) and found:
                return found
        return None

    try:
        version = pick(args.version, "version")
        if not version:
            raise ValueError("--version (or manifest version) is required")
        formula_url = pick(args.formula_url, "formula_url")
        formula_sha = pick(args.formula_sha256, "formula_sha256")
        if bool(formula_url) != bool(formula_sha):
            raise ValueError(
                "--formula-url and --formula-sha256 must be supplied together"
            )
        cask_url = pick(args.cask_url, "cask_url")
        cask_arm = pick(args.cask_sha256_arm, "cask_sha256_arm")
        cask_intel = pick(args.cask_sha256_intel, "cask_sha256_intel")
        cask_parts = [cask_url, cask_arm, cask_intel]
        if any(cask_parts) and not all(cask_parts):
            raise ValueError(
                "--cask-url, --cask-sha256-arm and --cask-sha256-intel must be supplied together"
            )
        if not formula_url:
            raise ValueError("--formula-url/--formula-sha256 are required")

        outputs: dict[str, str] = {}
        formula_tmpl = (HERE / "sovera-formula.rb.tmpl").read_text(encoding="utf-8")
        outputs["sovera.rb"] = render(
            formula_tmpl,
            {
                "__VERSION__": version,
                "__SHA256__": check_sha("--formula-sha256", formula_sha or ""),
                "__URL__": check_url("--formula-url", formula_url or ""),
            },
        )
        if all(cask_parts):
            cask_tmpl = (HERE / "sovera.rb.tmpl").read_text(encoding="utf-8")
            outputs["sovera-cask.rb"] = render(
                cask_tmpl,
                {
                    "__VERSION__": version,
                    "__SHA256_ARM__": check_sha("--cask-sha256-arm", cask_arm or ""),
                    "__SHA256_INTEL__": check_sha(
                        "--cask-sha256-intel", cask_intel or ""
                    ),
                    "__URL__": check_url("--cask-url", cask_url or ""),
                },
            )
    except (OSError, ValueError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2 if isinstance(exc, ValueError) else 1

    try:
        args.out.mkdir(parents=True, exist_ok=True)
        for name, contents in outputs.items():
            (args.out / name).write_bytes(contents.encode("utf-8"))
            print(f"wrote {args.out / name}")
    except OSError as exc:
        print(f"error: cannot write rendered files: {exc}", file=sys.stderr)
        return 1
    if "sovera-cask.rb" not in outputs:
        print("note: cask not rendered (no .dmg URL/SHA-256 supplied)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
