"""Unit tests for the mobile budget harness.

Run with: python3 -m unittest discover -s packaging/mobile -p 'test_*.py' -v
"""

import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from budget_report import evaluate, main, p95  # noqa: E402

FIXTURE = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "sample-device-farm.json"
)


class BudgetReportTests(unittest.TestCase):
    def test_sample_fixture_passes(self):
        with open(FIXTURE, encoding="utf-8") as fh:
            rows, ok = evaluate(json.load(fh))
        self.assertTrue(ok)
        self.assertEqual({row["budget"] for row in rows}, {"P-G2", "P-M3"})

    def test_nearest_rank_p95(self):
        self.assertEqual(p95([100, 200, 300, 400, 500]), 500.0)
        _, ok = evaluate(
            [{"budget": "P-G2", "unit": "ms", "values": [100, 200, 300, 400, 500]}]
        )
        self.assertTrue(ok)

    def test_failure_when_over_target(self):
        rows, ok = evaluate([{"budget": "P-M3", "unit": "MB", "p95": 310}])
        self.assertFalse(ok)
        self.assertFalse(rows[0]["passed"])

    def test_stale_pass_flag_is_ignored(self):
        _, ok = evaluate([{"budget": "P-G2", "unit": "ms", "p95": 900, "pass": True}])
        self.assertFalse(ok)

    def test_unknown_budget_rejected(self):
        with self.assertRaises(ValueError):
            evaluate([{"budget": "P-X1", "values": [1]}])

    def test_wrong_unit_rejected(self):
        with self.assertRaises(ValueError):
            evaluate([{"budget": "P-M3", "unit": "ms", "values": [1]}])

    def test_cli_exit_codes(self):
        self.assertEqual(main(["budget_report.py", FIXTURE]), 0)
        with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False) as fh:
            json.dump([{"budget": "P-M3", "unit": "MB", "p95": 999}], fh)
            bad = fh.name
        try:
            self.assertEqual(main(["budget_report.py", bad]), 1)
            self.assertEqual(
                main(
                    [
                        "budget_report.py",
                        os.path.join(os.path.dirname(bad), "missing.json"),
                    ]
                ),
                2,
            )
        finally:
            os.unlink(bad)


if __name__ == "__main__":
    unittest.main()
