"""Offline integration checks. Invokes real CLI, archive filter and feed with a fake SDK."""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

from controller import Controller, reconcile
from discuss import Discussion, Rotation, capture, ROOT
from ledger import Ledger
from research import analyse, export

ROSTER = {"@a": "admin", "@b": "peer", "@c": "peer_003", "@s": "supervisor007"}


class Tests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.path = self.root / "test.jsonl"
        self.output = self.path.open("x")
        self.addCleanup(self.output.close)
        self.session = self.root / "thematrix-codex-test"
        self.session.mkdir()
        self.binary = self.root / "release/AI-CORE"
        self.binary.parent.mkdir()
        self.binary.write_text("""#!/bin/bash
set -eu
case "$3" in
  events)
    echo '{"type":"stream_connected"}'
    echo '{"type":"matrix_message","sender":"@b","event_id":"old","body":"ignore"}'
    echo '{"type":"matrix_message","sender":"@b","event_id":"live","body":"hello"}'
    while [[ ! -e "$2/../stop" ]]; do sleep .1; done
    rm "$2/../stop"
    rmdir "$2" "$(dirname "$2")"
    ;;
  call)
    if [[ "$4" == matrix.send ]]; then
        cat > "$2/../sent"
    elif [[ -e "$2/../final" ]]; then
        echo '{"snapshot_available":true,"room_id":"room","timeline":[{"event_id":"old","sender":"@b","body":"ignore"},{"event_id":"live","sender":"@b","body":"hello"},{"event_id":"late","sender":"@a","body":"late"}]}'
        rm "$2/../final"
    else
        echo '{"snapshot_available":true,"room_id":"room","timeline":[{"event_id":"old","sender":"@b","body":"ignore"}]}'
    fi
    ;;
esac
""")
        self.binary.chmod(0o700)
        self.info = dict(binary=str(self.binary), session=str(self.session), expires_seconds=60)
        self.discussion = Discussion(Rotation(ROSTER.values(), 3))
        self.control = Controller(self.path, self.info, ROSTER, "room", self.discussion,
                                  lambda *a, **kw: None)
        self.control.connected(True)
        self.ledger = self.control.ledger
        self.addCleanup(self.ledger.db.close)
        (self.session / "supervisor007").mkdir()

    def cli(self, *args, data=None, fail=False):
        result = subprocess.run([ROOT/"scripts"/"ai-core","--run", self.path,*args], input=data,
            env=dict(os.environ, CARGO_TARGET_DIR=str(self.root)), capture_output=True,
            text=True, timeout=5)
        self.assertEqual(bool(result.returncode), fail, result.stderr)
        return result.stdout

    def record(self, event, role, body):
        with contextlib.redirect_stdout(io.StringIO()):
            self.discussion.record(dict(event_id=event, role=role, body=body), self.output)

    def tick(self):
        self.control.last_tick = 0
        self.control.tick(self.output)

    def test_lease_and_echo(self):
        ticket = self.ledger.current()["ticket"]
        self.cli("assign","peer",ticket, fail=True)
        self.cli("assign","supervisor007",ticket)
        self.cli("research","supervisor007",ticket)
        self.cli("heartbeat","supervisor007",ticket)
        self.cli("pause")
        self.cli("post","supervisor007",ticket,data="hello",fail=True)
        self.cli("resume")
        self.cli("post","supervisor007",ticket,data="hello")
        self.assertEqual(json.loads((self.session/"sent").read_text()), {"body":"hello"})
        self.cli("post","supervisor007",ticket,data="again",fail=True)
        self.record("a","supervisor007","different")
        self.assertEqual(self.ledger.current()["phase"], "posted")
        self.record("b","supervisor007","hello")
        self.assertEqual(self.ledger.counts()["assignments"]["verified"], 1)
        self.record("b","supervisor007","hello")
        self.cli("ack","b",fail=True)
        self.cli("ack","a")
        self.assertEqual(json.loads(self.cli("catch-up"))["event_id"], "b")
        self.cli("ack","b")
        self.assertEqual(self.cli("catch-up"), "")

    def test_recovery_and_topic(self):
        self.control.connected(True, recovering=True)
        self.assertFalse(self.ledger.ready())
        self.cli("reconciled")
        self.assertTrue(self.ledger.ready())
        old = self.ledger.current()["ticket"]
        self.cli("steer","-",data="A different question")
        self.assertFalse(self.ledger.ready())
        self.tick()
        self.assertEqual(self.ledger.current()["topic"], "A different question")
        self.cli("assign","supervisor007",old,fail=True)
        self.cli("stop")
        self.tick()
        self.assertTrue((self.session/"stop").exists())
        self.assertFalse(self.ledger.ready())

    def test_peer_research_survives_idle_check_and_expires(self):
        self.record("a", "admin", "question?")
        job = self.ledger.current()
        with self.ledger.db:
            self.ledger.transition(job["ticket"], "assigned")
            self.ledger.db.execute("UPDATE jobs SET changed=?", (time.time()-70,))
            self.assertIsNone(self.ledger.retry(ROSTER.values()))
            self.ledger.transition(job["ticket"], "researching")
            self.ledger.db.execute("UPDATE jobs SET changed=?", (time.time()-120,))
            self.assertIsNone(self.ledger.retry(ROSTER.values()))
            self.ledger.db.execute("UPDATE jobs SET changed=?", (time.time()-181,))
            self.assertEqual(self.ledger.retry(ROSTER.values())["attempt"], 2)

    def test_close_preserves_uncertain_delivery(self):
        ticket = self.ledger.current()["ticket"]
        with self.ledger.db:
            for phase in ("assigned", "researching", "posted"):
                self.ledger.transition(ticket, phase)
        self.ledger.close()
        self.assertFalse(self.ledger.ready())
        self.assertEqual(self.ledger.current()["phase"], "posted")

    def test_retry_is_bounded(self):
        self.record("a","admin","question?")
        for attempt in (2,3):
            old = self.ledger.current()
            with self.ledger.db:
                self.ledger.db.execute("UPDATE jobs SET changed=0")
            self.tick()
            new = self.ledger.current()
            self.assertNotEqual(new["role"], old["role"])
            self.assertEqual(new["attempt"], attempt)
            self.assertEqual(self.discussion.rotation.pending, new["role"])
        with self.ledger.db:
            self.ledger.db.execute("UPDATE jobs SET changed=0")
        self.tick()
        self.assertEqual(self.ledger.current()["phase"], "timeout")
        self.tick()
        self.assertEqual(self.ledger.counts()["assignments"]["timeout"], 3)

    def test_final_snapshot(self):
        snap = dict(snapshot_available=True, room_id="room", timeline=[
            dict(event_id=str(i), sender=sender, body=body)
            for i,(sender,body) in enumerate([("@b","history"),("@b","known"),
                ("@s","missed"),("@x","stranger"),("@a","THEMATRIX_DISCOVERY/1 {}"),
                ("@c","later")])])
        coverage, rows = reconcile(snap, {"0"}, {"1","5"}, ROSTER,"room")
        self.assertEqual(coverage, "boundary_visible")
        self.assertEqual([r["body"] for r in rows], ["missed"])
        self.assertEqual(reconcile(snap, {"x"}, set(), ROSTER,"room"), ("no_overlap",[]))
        with self.assertRaises(ValueError):
            reconcile(snap, set(), set(), ROSTER,"wrong")

    def test_empty_invalid_and_duplicate_archives_fail(self):
        for data in ("", "{}", "bad", '{"role":"peer","event_id":"a","body":"hi"}\n'*2):
            self.path.write_text(data)
            with self.assertRaises(ValueError):
                analyse(self.path)

    def test_stale_and_disconnected_feeds_prevent_new_dispatch(self):
        ticket = self.ledger.current()["ticket"]
        self.control.connected(False)
        self.cli("assign", "supervisor007", ticket, fail=True)
        self.control.connected(True)
        with self.ledger.db:
            self.ledger.set(heartbeat=0)
        self.cli("assign", "supervisor007", ticket, fail=True)

    def test_research(self):
        self.record("a","admin","What changed?")
        self.record("b","peer","A claim https://example.org/source")
        self.record("c","peer_003","No agreement")
        self.cli("tag","b","claim","answer","projection","--target","a")
        self.cli("tag","c","disagreement","correction")
        self.cli("usage","1000","2")
        metrics = analyse(self.path,self.ledger)
        self.assertEqual(metrics["tagged_answered_questions"], 1)
        self.assertEqual(metrics["findings_per_1000_tokens"], 2)
        self.assertEqual(metrics["adjacent_distinct_peer_posts"], 1)
        self.assertEqual(metrics["linked_claim_posts"], 1)
        target = export(self.path,self.ledger,root=self.root/"private")
        self.assertEqual((target/"unresolved-questions.md").read_text(), "")
        self.assertIn("No agreement",(target/"disagreements.md").read_text())
        with self.assertRaises(ValueError):
            export(self.path,self.ledger,root=self.root/"private")

    def test_guided_capture(self):
        from threading import Thread
        def stop():
            for _ in range(60):
                for item in self.root.glob("transcripts/*.sqlite"):
                    ledger = Ledger(item)
                    # The ledger file becomes visible before SQLite creates the state table.
                    initialized = ledger and ledger.db.execute(
                        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='state'").fetchone()
                    if initialized and ledger.get("connected"):
                        (self.session / "final").touch()
                        with ledger.db:
                            ledger.control("stop")
                        ledger.db.close()
                        return
                    ledger.db.close()
                time.sleep(.1)
            (self.session/"stop").touch()
        worker = Thread(target=stop)
        worker.start()
        try:
            with contextlib.redirect_stdout(io.StringIO()):
                path = capture("test",self.info,ROSTER,"room",self.discussion.rotation,
                               self.root/"transcripts")
            events = [json.loads(line)["event_id"] for line in path.read_text().splitlines()]
            self.assertEqual(events, ["live", "late"])
            ledger = Ledger(path.with_suffix(".sqlite"))
            self.assertTrue(ledger.get("closed"))
            self.assertEqual(ledger.current()["phase"], "cancelled")
            self.assertEqual(ledger.get("coverage"), "boundary_visible")
            ledger.db.close()
        finally:
            worker.join(timeout=8)


if __name__ == "__main__":
    unittest.main()
