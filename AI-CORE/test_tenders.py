"""Offline CanadaBuys regression coverage. No profiles or external connections."""
import csv
from datetime import datetime, timezone
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace

from tenders import FIELDS, FEED, TenderReview, capabilities, discover, requirements, screen

CORE = Path(__file__).resolve().parent
SUPPLIER = CORE / "fixtures/steel-supplier.json"
SPEC = CORE / "fixtures/tender-requirements.json"
NOW = datetime(2026, 7, 1, 19, tzinfo=timezone.utc)


def snapshot(*changes):
    data = io.StringIO()
    writer = csv.DictWriter(data, FIELDS.keys())
    writer.writerow(FIELDS)
    for change in changes:
        row = dict(reference="EXAMPLE-1", revision="001", status="Open", closes="2026-07-08T14:00:00",
                   type="Request for Proposal", method="Competitive - Open bidding",
                   titleeng="Supply", descriptionfra="Installer des CÂBLES\nen acier.",
                   regionfra="*Québec (sauf RCN)", buyer="Example buyer")
        writer.writerow({**row, **change})
    return data.getvalue().encode("utf-8-sig")


class Screening(unittest.TestCase):
    def setUp(self):
        self.supplier = capabilities(SUPPLIER)

    def scan(self, *rows, specs=None):
        return screen(snapshot(*rows), self.supplier, NOW, specs)

    def test_fixed_offset_and_bilingual_match(self):
        report = self.scan({}, dict(reference="B:T", closes="2026-07-01T14:00:00"),
                           dict(reference="C", closes="unknown"),
                           dict(reference="D", descriptionfra="Steel toe boots"))
        self.assertEqual(report["matches"], 1)
        self.assertEqual(report["review_count"], 1)
        self.assertEqual(report["results"][0]["closes"], "2026-07-08T14:00:00-05:00")

    def test_latest_before_filter(self):
        for change in (dict(status="Cancelled"), dict(descriptionfra="other"),
                       dict(closes="2026-01-01T14:00:00")):
            self.assertFalse(self.scan(dict(revision="010", **change), {})["matches"])
        with self.assertRaises(ValueError):
            self.scan({}, dict(status="Closed"))

    def test_hold_reasons(self):
        report = self.scan(dict(type="Advance Contract Award Notice", regionfra="",
                                closes="2026-07-02T12:00:00"),
                           dict(reference="B", method="Competitive - Selective tendering"),
                           dict(reference="C", type="Request for Information"))
        self.assertEqual(report["review_count"], 0)
        self.assertEqual(len(next(r for r in report["results"] if r["reference"] == "EXAMPLE-1")["reasons"]), 3)
        with self.assertRaises(ValueError):
            TenderReview(report, None)

    def test_capability_comparison_and_amendment(self):
        specs = requirements(SPEC)
        self.assertEqual(len(self.scan({}, specs=specs)["results"][0]["reasons"]), 3)
        self.supplier.update(monthly_capacity=125, delivery_days=21, certifications=["example-cert"])
        report = self.scan({}, dict(reference="B"), specs=specs)
        self.assertEqual(report["review_count"], 1)
        self.assertEqual(self.scan(dict(revision="002"), specs=specs)["results"][0]["comparison"], "stale")
        specs["EXAMPLE-1"]["scope_match"] = False
        self.assertFalse(self.scan({}, specs=specs)["review_count"])

    def test_bounded_private_brief(self):
        report = self.scan(*(dict(reference=str(i), closes="2099-01-01T12:00:00") for i in range(60)))
        report["source"] = "local_snapshot"
        review = TenderReview(report, None)
        self.assertEqual(len(review.brief["cases"]), 50)
        task = review.context(0, "peer", False, False)
        self.assertEqual(set(task["case"]), {"reference", "revision", "closes", "stage", "source", "status"})
        self.assertNotIn("currency", task)
        self.assertNotIn("buyer", json.dumps(review.brief))
        self.assertNotEqual(task["question"], review.context(50, "admin", False, False)["question"])

    def test_download_and_bad_schema(self):
        args = SimpleNamespace(supplier=SUPPLIER, notices=None, requirements=None, search=None, pipeline=False, invitations=None, previous=None, limit=None, title_only=False, market=None, awards=None, award_file=None)
        with patch("tenders.build_opener") as opener:
            opener.return_value.open.return_value = io.BytesIO(snapshot({}))
            self.assertEqual(discover(args)["source"], FEED)
            opener.return_value.open.assert_called_once_with(FEED, timeout=20)
        with self.assertRaises(ValueError):
            screen(b"bad,header", self.supplier, NOW)

    def test_service_pipeline_is_separate(self):
        raw = snapshot(dict(titleeng="Translation services", type="Request for Information"),
                       dict(reference="B", titlefra="Traduction", type="Advance Contract Award Notice"))
        search = ["translation services", "traduction"]
        self.assertEqual(screen(raw, None, NOW, search=search)["review_count"], 0)
        report = screen(raw, None, NOW, search=search, pipeline=True)
        self.assertEqual(report["review_count"], 1)
        self.assertEqual(report["stages"], {"pipeline": 1, "other": 1})
        self.assertEqual(report["top_buyers"], [("Example buyer", 2)])

    def test_document_and_capacity_units(self):
        specs = requirements(SPEC)
        self.supplier.update(unit="hours", monthly_capacity=500)
        row = self.scan(dict(attachments="https://example.org/test.pdf",
                             descriptioneng="Delivery date: Jan 1, 2027."), specs=specs)["results"][0]
        self.assertIsNone(row["document"])
        self.assertIn("Jan 1", row["timing_excerpt"])
        self.assertIn("incompatible capacity units", row["reasons"])

    def test_cli(self):
        cli = CORE.parent / "scripts/ai-core"
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "notices.csv"
            path.write_bytes(snapshot(dict(closes="2099-01-01T12:00:00")))
            args = [cli, "cooperate", "--notices", path]
            self.assertNotEqual(subprocess.run(args, capture_output=True).returncode, 0)
            args.extend(["--supplier", SUPPLIER])
            self.assertEqual(json.loads(subprocess.check_output(args + ["--brief"]))["mode"], "tender_review")
            report = json.loads(subprocess.check_output(args + ["--requirements", SPEC, "--json"]))
            self.assertEqual(report["results"][0]["status"], "hold")


if __name__ == "__main__":
    unittest.main()
