#!/usr/bin/env python3
"""Render an AUR PKGBUILD + .SRCINFO for a SOVERA release.

    python3 packaging/aur/generate.py --version 0.1.0 --sha256 <64hex> \
        --out build/aur

.SRCINFO field order follows the Arch spec: pkgbase section first
(pkgdesc, pkgver, pkgrel, url, arch, license, makedepends, depends,
source, sha256sums), then the pkgname section. makepkg is not required.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SHA256_RE = re.compile(r"\A[0-9a-fA-F]{64}\Z")
URL = "https://github.com/20Youssef10/sovera"
PKG_DESC = "Accessible, keyboard-first file manager (CLI, TUI and desktop faces)"


def render_pkgbuild(version: str, sha256: str) -> str:
    tmpl = (HERE / "PKGBUILD.tmpl").read_text(encoding="utf-8")
    out = tmpl.replace("@VERSION@", version).replace("@SHA256@", sha256.lower())
    if "@" in out:
        leftovers = sorted(set(re.findall(r"@[A-Z]+@", out)))
        raise ValueError(f"unrendered placeholders: {leftovers}")
    return out


def render_srcinfo(version: str, sha256: str) -> str:
    lines = [
        "pkgbase = sovera",
        f"\tpkgdesc = {PKG_DESC}",
        f"\tpkgver = {version}",
        "\tpkgrel = 1",
        f"\turl = {URL}",
        "\tarch = x86_64",
        "\tlicense = GPL-3.0-or-later",
        "\tmakedepends = cargo",
        "\tmakedepends = rust",
        "\tdepends = gcc-libs",
        f"\tsource = https://github.com/20Youssef10/sovera/archive/refs/tags/v{version}.tar.gz",
        f"\tsha256sums = {sha256.lower()}",
        "",
        "pkgname = sovera",
        "",
    ]
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="generate.py", description=__doc__)
    p.add_argument("--version", required=True)
    p.add_argument("--sha256", required=True)
    p.add_argument("--out", required=True, type=Path)
    args = p.parse_args(argv)

    version = args.version.strip().removeprefix("v")
    if not version:
        print("error: --version must not be empty", file=sys.stderr)
        return 2
    if not SHA256_RE.match(args.sha256.strip()):
        print(
            "error: --sha256 must be exactly 64 hexadecimal characters", file=sys.stderr
        )
        return 2
    sha256 = args.sha256.strip()

    try:
        pkgbuild = render_pkgbuild(version, sha256)
        srcinfo = render_srcinfo(version, sha256)
        args.out.mkdir(parents=True, exist_ok=True)
        (args.out / "PKGBUILD").write_bytes(pkgbuild.encode("utf-8"))
        (args.out / ".SRCINFO").write_bytes(srcinfo.encode("utf-8"))
    except OSError as exc:
        print(f"error: cannot write AUR files: {exc}", file=sys.stderr)
        return 1
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    print(f"wrote {args.out / 'PKGBUILD'}")
    print(f"wrote {args.out / '.SRCINFO'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
