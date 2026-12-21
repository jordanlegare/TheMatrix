"""Deterministic local fixtures for public and private opportunity searches."""
import csv
from datetime import date, datetime, timezone
import io
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from market_report import render_html
from markets import bank_notices, changes, history, invitations, public_sources, uk_notices
from tenders import TenderReview, screen

NOW = datetime(2026, 12, 21, tzinfo=timezone.utc)
CORE = Path(__file__).resolve().parent


def uk(release, end, state="active"):
    return dict(id=f"001-{release}", ocid="uk-1", date=f"2026-12-{release}T10:00:00Z",
                tender=dict(title="Rail projects", status=state, procurementMethod="open",
                            tenderPeriod=dict(endDate=end)))


def scan(rows):
    return screen(None, None, NOW, search=["rail"], pipeline=True, extra=rows)


class MarketTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "local"

    def test_uk_latest_and_pinned_cursor(self):
        page = dict(releases=[uk(12, "2027-01-12T11:00:00+01:00")],
                    links={"next": "https://example.invalid/path?cursor=abc&updatedTo=stamp"})
        with patch("markets.download", side_effect=[json.dumps(page), json.dumps(
                dict(releases=[uk(13, "2027-01-12", "cancelled")]))]) as fetch:
            self.assertEqual(list(uk_notices("find-tender", 2)), [])
            self.assertTrue(fetch.call_args.args[0].startswith("https://www.find-tender.service.gov.uk/"))

    def test_uk_date_only(self):
        rows = [uk(12, "2027-01-01"), dict(uk(13, "2027-01-01T15:00:00Z"), ocid="uk-2")]
        with patch("markets.download", return_value=json.dumps(dict(releases=rows))):
            report = scan(uk_notices("find-tender", 1))
        self.assertEqual(report["review_count"], 1)
        self.assertEqual(report["verify_only"], 1)

    def test_bank_timezone_and_no_awards(self):
        row = dict(id="OP123", notice_status="Published", notice_type="Invitation for Bids",
                   submission_deadline_date="2027-01-19T00:00:00Z", bid_description="Rail",
                   submission_deadline_time="09:30")
        data = [row, dict(row, id="OP456", notice_type="Contract Award")]
        with patch("markets.download", return_value=json.dumps(dict(procnotices=data))):
            report = scan(bank_notices(1))
        self.assertEqual(report["review_count"], 0)
        self.assertEqual(report["matches"], 1)
        report["source"] = "world-bank"
        task = TenderReview(report, None).context(0, "admin", False, False)
        self.assertIn("09:30 local", task["case"]["closes"])
        self.assertIn("eligibility", task["question"])

    def test_failed_source_disclosed(self):
        with patch("markets.uk_notices", side_effect=[[], OSError()]):
            _, _, errors = public_sources("uk", 1)
        self.assertEqual(len(errors), 1)
        with self.assertRaises(ValueError):
            TenderReview(dict(unavailable=errors), None)

    def test_change_tracking(self):
        row = dict(source="private", reference="RFQ", status="review")
        self.path.write_text(json.dumps(dict(source="private", results=[row, dict(row, reference="gone")])))
        report = dict(source="private", results=[dict(row, status="hold"), dict(row, reference="X")])
        changes(report, self.path)
        self.assertEqual([x["change"] for x in report["results"]], ["changed", "new_to_shortlist"])
        self.assertEqual(report["absent_from_shortlist"], 1)

    def test_private_stays_local(self):
        fixture = CORE / "fixtures/private-invitations.json"
        args = [CORE.parent/"scripts/ai-core", "cooperate", "--invitations", fixture, "--search", "translation"]
        for flag in ("--brief", "--awards=2025"):
            self.assertNotEqual(subprocess.run(args+[flag], capture_output=True).returncode, 0)
        row = json.loads(fixture.read_text())[0]
        row["deadline"] = "2027-01-01"
        self.path.write_text(json.dumps([row]))
        with self.assertRaises(ValueError):
            list(invitations(self.path))

    def test_html_escapes_notices(self):
        release = uk(13, "2027-01-01T15:00:00Z")
        release["tender"]["title"] = "Rail <script>bad()</script>"
        with patch("markets.download", return_value=json.dumps(dict(releases=[release]))):
            report = scan(uk_notices("find-tender", 1))
        report["unavailable"] = []
        page = render_html(report)
        self.assertIn("&lt;script&gt;", page)
        self.assertNotIn("<script>bad", page)
        self.assertIn("https://www.find-tender.service.gov.uk/Notice/001-13", page)

    def test_title_only_and_limit(self):
        rows = [dict(uk(i, "2027-01-01T15:00:00Z"), ocid=str(i)) for i in range(11,14)]
        rows[0]["tender"].update(title="Another project", description="Rail work")
        with patch("markets.download", return_value=json.dumps(dict(releases=rows))):
            report = screen(None, None, NOW, search=["rail"], title_only=True, limit=1,
                            extra=uk_notices("find-tender", 1))
        self.assertEqual(report["matches"], 2)
        self.assertEqual(len(report["results"]), 1)

    def test_award_history(self):
        columns = ["title-titre-eng", "title-titre-fra", "referenceNumber-numeroReference",
                   "amendmentNumber-numeroModification", "contractingEntityName-nomEntitContractante-eng",
                   "contractAwardDate-dateAttributionContrat", "contractEndDate-dateFinContrat",
                   "awardStatus-attributionStatut-eng", "supplierLegalName-nomLegalFournisseur-eng",
                   "contractCurrency-contratMonnaie", "contractAmount-montantContrat",
                   "totalContractValue-valeurTotaleContrat"]
        buf = io.StringIO()
        writer = csv.writer(buf)
        writer.writerow(columns)
        for ref, rev, status in [("A", 0, "Active"), ("A", 1, "Cancelled"),
                                 ("B", 0, "Active"), ("C", 0, "Expired")]:
            writer.writerow(["Rail", "", ref, rev, "Agency", "2025-10-01", "2027-02-01",
                             status, "Example", "CAD", "100", "150"])
        self.path.write_text(buf.getvalue())
        result = history(SimpleNamespace(award_file=self.path), ["rail"], date(2026,12,21))
        self.assertEqual(result["repeat_buyers"], [("Agency", 2)])
        self.assertEqual([x["ref"] for x in result["upcoming_ends"]], ["B"])


if __name__ == "__main__":
    unittest.main()
