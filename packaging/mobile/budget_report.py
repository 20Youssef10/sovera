#!/usr/bin/env python3
"""Check device-farm budget results against the M4 mobile targets.

Consumes the JSON shape documented in docs/m4-acceptance.md §3 (one object per
budget, a list of objects, or {"budgets": [...]}). P-G2 is compared against
600 ms and P-M3 against 300 MB. `p95` wins when present; otherwise p95 is
derived from `values` with the nearest-rank method. A `pass` flag in the input
is informational only: the harness always recomputes so a stale hand-written
flag cannot mask a regression.

Exit codes: 0 all checked budgets pass, 1 a budget fails, 2 malformed input.
"""

from __future__ import annotations

import json
import math
import sys
from typing import Any

TARGETS = {"P-G2": (600.0, "ms"), "P-M3": (300.0, "MB")}


def p95(values: list[float]) -> float:
    """Nearest-rank 95th percentile; no third-party dependencies."""
    ordered = sorted(values)
    if not ordered:
        raise ValueError("values is empty")
    rank = max(1, math.ceil(0.95 * len(ordered)))
    return float(ordered[rank - 1])


def extract_budgets(data: Any) -> list[dict[str, Any]]:
    if isinstance(data, dict):
        if isinstance(data.get("budgets"), list):
            return data["budgets"]
        if "budget" in data:
            return [data]
        raise ValueError("expected a budget object, a list, or {'budgets': [...]}")
    if isinstance(data, list):
        return data
    raise ValueError("expected a JSON object or list")


def evaluate(data: Any) -> tuple[list[dict[str, Any]], bool]:
    """Return (rows, ok). Each row has budget, unit, value, target, passed."""
    rows: list[dict[str, Any]] = []
    for item in extract_budgets(data):
        if not isinstance(item, dict):
            raise ValueError(f"budget entry is not an object: {item!r}")
        name = item.get("budget")
        if name not in TARGETS:
            raise ValueError(f"unknown or missing budget id: {name!r}")
        target, unit = TARGETS[name]
        stated_unit = item.get("unit")
        if stated_unit is not None and stated_unit != unit:
            raise ValueError(f"{name}: unit {stated_unit!r} != expected {unit!r}")
        raw = item.get("p95")
        if raw is None:
            values = item.get("values")
            if not isinstance(values, list) or not values:
                raise ValueError(f"{name}: no p95 and no values")
            value = p95([float(v) for v in values])
            origin = "values(p95)"
        else:
            value = float(raw)
            origin = "p95"
        rows.append(
            {
                "budget": name,
                "unit": unit,
                "value": value,
                "target": target,
                "passed": value < target,
                "origin": origin,
            }
        )
    if not rows:
        raise ValueError("no budgets found")
    return rows, all(row["passed"] for row in rows)


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(f"usage: {argv[0]} <device-farm.json>", file=sys.stderr)
        return 2
    try:
        with open(argv[1], "r", encoding="utf-8") as fh:
            data = json.load(fh)
        rows, ok = evaluate(data)
    except (OSError, TypeError, ValueError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2
    for row in rows:
        status = "PASS" if row["passed"] else "FAIL"
        print(
            f"{row['budget']}: p95={row['value']:.1f} {row['unit']} "
            f"(target < {row['target']:.0f} {row['unit']}, from {row['origin']}) "
            f"-> {status}"
        )
    print("RESULT:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
