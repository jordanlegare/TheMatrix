"""Offline regression tests for the operator's civilian trade review."""
from datetime import date
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

from cooperation import CHECKS, DEMO, MAX_BYTES, analyse, read_plan

DAY = date(2026, 12, 20)


class CooperationTest(unittest.TestCase):
    def setUp(self):
        self.plan = read_plan(DEMO)
        self.rows = self.plan["proposals"]

    def test_demo_command(self):
        cli = Path(__file__).resolve().parents[1] / "scripts" / "ai-core"
        result = subprocess.run([cli, "cooperate", "--demo", "--json"], check=True,
                                capture_output=True, timeout=5)
        report = json.loads(result.stdout)
        self.assertTrue(report["demo"])
        self.assertEqual(report["action"], "review_only")
        self.assertEqual(report["gap_cents"], 23800000)
        self.assertEqual(report["restored_cents"], 13325000)
        self.assertEqual(report["held"], 1)
        self.assertEqual([r["restored_units"] for r in report["proposals"]], [55, 25, 15, 0])
        kenya = next(g for g in report["exposure"] if g["buyer"] == "KEN")
        self.assertAlmostEqual(kenya["projected_top_share"], 95/180)
        self.assertTrue(kenya["majority_source"])
        self.assertFalse(kenya["concentration_rising"])

    def test_all_holds_fail_closed(self):
        self.rows[0].update({key: False for key in CHECKS}, evidence="")
        report = analyse(self.plan, date(2027, 2, 1))
        self.assertEqual(report["restored_cents"], 0)
        self.assertEqual(report["held"], 4)
        self.assertEqual(len(report["proposals"][0]["reasons"]), len(CHECKS)+2)
        self.assertEqual(analyse(self.plan, date(2026, 1, 1))["held"], 4)

    def test_invalid_inputs(self):
        for field, invalid in (("previous", -1), ("current", True), ("unit_price_cents", 0),
                               ("supply", 1.5), ("demand", 10**10), ("buyer_consent", "true"),
                               ("evidence", "ref\nsecret"), ("buyer", "CAN"), ("item", "Lentils"),
                               ("sector", "unknown"), ("reviewed_on", "2030-01-01"),
                               ("valid_through", "2026-13-40"), ("id", "demo-2"),
                               ("unit", "pounds"), ("supplier", "AUS"), ("extra", True)):
            with self.subTest(field=field):
                plan = read_plan(DEMO)
                plan["proposals"][0][field] = invalid
                with self.assertRaises(ValueError):
                    analyse(plan, DAY)

    def test_missing_review_and_duplicate_key(self):
        del self.rows[0]["trade_review"]
        with self.assertRaises(ValueError):
            analyse(self.plan, DAY)
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "case.json"
            for raw in ('{"x":1,"x":2}', '[]'*MAX_BYTES, 'invalid'):
                path.write_text(raw)
                with self.assertRaises(ValueError):
                    read_plan(path)

    def test_gap_ceiling_and_unknown_share(self):
        self.rows[0].update(previous=42, current=40)
        self.rows[1].update(previous=5, current=60)
        self.rows[3].update(current=0)
        report = analyse(self.plan, DAY)
        self.assertEqual(report["proposals"][0]["restored_units"], 2)
        self.assertEqual(report["proposals"][1]["status"], "no_volume")
        ghana = next(g for g in report["exposure"] if g["buyer"] == "GHA")
        self.assertIsNone(ghana["projected_top_share"])

    def test_private_file_does_not_use_demo_date(self):
        cli = Path(__file__).resolve().parents[1] / "scripts" / "ai-core"
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "plan.json"
            for proposal in self.rows:
                proposal.update(reviewed_on="2000-01-01", valid_through="2001-01-01")
            path.write_text(json.dumps(self.plan))
            result = subprocess.run([cli, "cooperate", "--plan", path, "--json"],
                                    check=True, capture_output=True, timeout=5)
            report = json.loads(result.stdout)
            self.assertFalse(report["demo"])
            self.assertEqual(report["as_of"], date.today().isoformat())
            self.assertEqual(report["held"], 4)
            self.assertEqual(report["restored_cents"], 0)

    def test_limits(self):
        for change in (dict(currency="mixed"), dict(period="daily"), dict(proposals=[]),
                       dict(proposals=self.rows*65)):
            with self.assertRaises(ValueError):
                analyse({**self.plan, **change}, DAY)


if __name__ == "__main__":
    unittest.main()
