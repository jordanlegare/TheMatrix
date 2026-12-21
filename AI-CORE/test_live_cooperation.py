"""Test the full console entry point using a temporary checkout with no real connector."""
from datetime import date
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest

from cooperation import DEMO, Review, analyse, read_plan
from discuss import Rotation, CORE, ROOT
from ledger import Ledger


class LiveReviewTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        scripts = self.root / "scripts"
        scripts.mkdir()
        self.cli = scripts / "ai-core"
        shutil.copy2(ROOT / "scripts/ai-core", self.cli)
        core = self.root / "AI-CORE"
        core.mkdir()
        for file in ("launch.py", "cooperation.py", "tenders.py", "markets.py", "discuss.py", "ledger.py", "research.py", "controller.py",
                     "archive_reader.py", "archive-capture.sh", "archive-filter.jq"):
            shutil.copy2(CORE / file, core / file)
        shutil.copytree(CORE / "fixtures", core / "fixtures")
        self.env = dict(os.environ, HOME=str(self.root), CARGO_TARGET_DIR=str(self.root/"target"))
        binary = self.root / "target/release/AI-CORE"
        binary.parent.mkdir(parents=True)
        binary.write_text("""#!/usr/bin/env python3
import json, sys, time
from pathlib import Path
role = Path(sys.argv[2])
session = role.parent
if sys.argv[3] == "events":
    print(json.dumps(dict(type="stream_connected")), flush=True)
    for _ in range(300):
        if not session.exists():
            break
        if (session/"message").exists():
            msg = json.loads((session/"message").read_text())
            (session/"message").unlink()
            print(json.dumps(dict(type="matrix_message", sender="@admin", event_id="$one",
                                  body=msg["body"])), flush=True)
        time.sleep(.05)
elif sys.argv[4] == "matrix.send":
    (session/"draft").write_text(sys.stdin.read())
    (session/"draft").rename(session/"message")
    print("{}")
else:
    members = [dict(user_id="@"+r, membership="joined", trusted=True) for r in ("admin","peer")]
    print(json.dumps(dict(room_id="example", user_id="@"+role.name, snapshot_available=True,
                          members=members, members_total=2, timeline=[])))
""")
        binary.chmod(0o700)
        (scripts / "ai-core-connector.sh").write_text("""set -eu
[[ "$*" == "agents test --full" ]]
touch started
session="$PWD/thematrix-codex-test"
mkdir -p "$session/admin" "$session/peer"
printf '{"ready":{"live":true,"control_only":false,"admin":{"phase":"Running"},"peer":{"phase":"Running"}},"binary":"%s","session":"%s","expires_seconds":60}\\n' "$PWD/target/release/AI-CORE" "$session"
for i in {1..300}; do
    if [[ -e "$session/stop" ]]; then
        rm "$session/stop"
        rmdir "$session/admin" "$session/peer" "$session"
        exit 0
    fi
    sleep .05
done
exit 1
""")

    def execute(self, *args, body=None, fail=False):
        result = subprocess.run([self.cli, *args], env=self.env, input=body, text=True,
                                timeout=8, capture_output=True)
        self.assertEqual(bool(result.returncode), fail, result.stderr)
        return result.stdout

    def test_no_launch_on_invalid_inputs(self):
        path = self.root / "plan.json"
        plan = read_plan(DEMO)
        for row in plan["proposals"]:
            row["buyer_consent"] = False
        path.write_text(json.dumps(plan))
        for args in ([], ["--full"], ["--fu", "test"], ["--full", "../test"], ["--full", "test", "--json"],
                     ["--full", "test", "--brief"], ["--full", "test", "--plan", path],
                     ["--full", "test", "--host-slots", "1"]):
            self.execute("cooperate", *args, fail=True)
        self.assertFalse((self.root/"started").exists())

    def test_public_research_preview(self):
        brief = json.loads(self.execute("cooperate", "--brief"))
        self.assertEqual(brief["mode"], "public_research")
        self.assertEqual(brief["cases"], [])
        self.assertFalse((self.root/"started").exists())
        rotation = Rotation(["admin", "peer"], 1, Review(None))
        first = rotation.after("admin")["cooperation"]
        self.assertNotIn("case", first)
        rotation.after("peer")
        rotation.after("admin")
        self.assertNotEqual(first["question"], rotation.after("admin")["cooperation"]["question"])

    def test_private_brief_and_case_rotation(self):
        plan = read_plan(DEMO)
        for row in plan["proposals"]:
            row["reviewed_on"], row["valid_through"] = "2000-01-01", "2099-12-31"
        path = self.root / "plan.json"
        path.write_text(json.dumps(plan))
        brief = self.execute("cooperate", "--plan", path, "--brief")
        for private in ("fictional-", "demo-1", "school_books", "GHA", "lentils", "tonnes"):
            self.assertNotIn(private, brief)
        self.assertFalse((self.root/"started").exists())
        report = analyse(plan, date.today())
        report["demo"] = False
        rotation = Rotation(["supervisor007","admin","peer","peer_003"], 4, Review(report))
        for i in (1,2,3,1):
            admin = rotation.after("supervisor007")
            first = rotation.after("admin")
            second = rotation.after(first["role"])
            summary = rotation.after(second["role"])
            for task in (admin, first, *first["optional_research"], second, summary):
                self.assertEqual(task["cooperation"]["case_number"], i)
            rotation.after("admin")
        self.assertEqual(Review(None).brief["mode"], "public_research")

    def test_full_launch_post_steer_and_export(self):
        self.exercise_launch(["--demo"], "fictional_demo", 3)

    def test_tender_review_and_export(self):
        from test_tenders import snapshot
        path = self.root / "notices.csv"
        path.write_bytes(snapshot(dict(closes="2099-01-01T12:00:00", titleeng="Food delivery")))
        self.exercise_launch(["--notices", path, "--search", "Food delivery"], "tender_review", 1)

    def exercise_launch(self, source, mode, count):
        process = subprocess.Popen([self.cli, "cooperate", "--full", "test", "--host-slots", "2",
                                    *source, "--topic", "Food delivery"],
                                   env=self.env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        ledger = None
        try:
            for _ in range(100):
                paths = list((self.root/"AI-CORE/transcripts").glob("*.sqlite"))
                if paths and not ledger:
                    ledger = Ledger(paths[0])
                # The ledger file becomes visible before SQLite creates the state table.
                initialized = ledger and ledger.db.execute(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='state'").fetchone()
                if initialized and ledger.ready():
                    break
                time.sleep(.05)
            self.assertTrue(ledger and ledger.ready())
            archive = ledger.path.with_suffix(".jsonl")
            ticket = ledger.current()["ticket"]
            for command in ("assign", "research", "post"):
                self.execute("--run", archive, command, "admin", ticket,
                             body="Check the example?" if command == "post" else None)
            for _ in range(100):
                if ledger.counts()["captured"]:
                    break
                time.sleep(.05)
            self.assertEqual(ledger.counts()["assignments"]["verified"], 1)
            self.execute("--run", archive, "ack", "$one")
            self.execute("--run", archive, "steer", "Test alternative suppliers")
            for _ in range(100):
                if ledger.get("generation"):
                    break
                time.sleep(.05)
            self.assertEqual(ledger.current()["cooperation"]["topic"], "Test alternative suppliers")
            self.execute("--run", archive, "stop")
        finally:
            if ledger:
                ledger.db.close()
            out, err = process.communicate(timeout=20)
        self.assertEqual(process.returncode, 0, err)
        events = [json.loads(line) for line in out.splitlines()]
        self.assertEqual([r["type"] for r in events[:2]], ["archive", "stream_connected"])
        self.assertEqual(events[1]["max_delegates"], 1)
        self.assertEqual(events[1]["suggestion"]["cooperation"]["topic"], "Food delivery")
        self.assertEqual(events[-1]["type"], "closed")
        brief = json.loads((Path(events[-1]["research"])/"cooperation.json").read_text())
        self.assertEqual(brief["mode"], mode)
        self.assertEqual(len(brief["cases"]), count)


if __name__ == "__main__":
    unittest.main()
