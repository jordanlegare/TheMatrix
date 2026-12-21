"""Guided controls. No model calls, credential reads or autonomous Matrix writes."""
import json
from pathlib import Path
import subprocess
import time

from ledger import Ledger, check


def reconcile(snapshot, baseline, seen, mapping, room):
    check(snapshot.get("snapshot_available") and snapshot.get("room_id") == room,
          "Unable to verify final room")
    rows = snapshot["timeline"]
    ids = [row.get("event_id") for row in rows]
    anchors = [i for i, event in enumerate(ids) if event in baseline or event in seen]
    if (baseline or seen) and not anchors:
        return "no_overlap", []
    # The oldest known live row may be followed by a gap before a later live row.
    start = max((i+1 for i, event in enumerate(ids) if event in baseline), default=0)
    boundary_visible = not baseline or bool(start)
    if not boundary_visible:
        start = anchors[0] + 1
    missing = []
    for row in rows[start:]:
        event, body = row.get("event_id"), row.get("body")
        if (event and event not in seen and row.get("sender") in mapping
                and isinstance(body, str) and not row.get("file")
                and not body.startswith("THEMATRIX_DISCOVERY/1 ")):
            missing.append(dict(role=mapping[row["sender"]], event_id=event, body=body))
    return ("boundary_visible" if boundary_visible else "recent_window"), missing


class Controller:
    def __init__(self, archive, info, mapping, room, discussion, emit):
        self.session = Path(info["session"])
        self.binary = info["binary"]
        self.mapping, self.room = mapping, room
        self.discussion, self.emit = discussion, emit
        self.ledger = Ledger(archive.with_suffix(".sqlite"), create=True)
        self.baseline = None
        self.revision = 0
        self.closing = False
        self.last_tick = 0
        self.echo_check = time.monotonic() + 60
        with self.ledger.db:
            self.ledger.set(archive=str(archive), session=str(self.session),
                            roles=list(mapping.values()), connected=False, heartbeat=time.time())
            if discussion.rotation.cooperation:
                self.ledger.set(cooperation=discussion.rotation.cooperation.brief)
            discussion.next_task = self.ledger.issue(discussion.next_task)
        discussion.ledger = self.ledger

    def connected(self, value, recovering=False):
        with self.ledger.db:
            self.ledger.set(connected=value, recovering=recovering)
        self.discussion.connected = value

    def tick(self, output):
        if self.closing or time.monotonic() - self.last_tick < 0.5:
            return
        self.last_tick = time.monotonic()
        d, ledger = self.discussion, self.ledger
        notice = None
        with ledger.db:
            ledger.set(heartbeat=time.time())
            if ledger.get("stop"):
                self.closing = True
            elif self.revision != ledger.get("revision", 0):
                self.revision = ledger.get("revision")
                topic = ledger.get("steer")
                if topic and ledger.current()["phase"] == "posted":
                    self.revision -= 1
                    return
                if topic:
                    ledger.set(steer=None, generation=ledger.get("generation", 0)+1)
                    if d.rotation.cooperation:
                        d.rotation.cooperation.steer(topic)
                        d.rotation.turns = 0
                    d.rotation.pending = None
                    d.rotation.review = d.rotation.awaiting_summary = False
                    d.waiting_since = None
                    d.next_task = ledger.issue(d.rotation.task(d.rotation.lead,
                        "Route the operator's new question to the room.", topic=topic))
                notice = ("control", dict(dispatch_enabled=ledger.ready(), pending=ledger.current()))
            elif ledger.ready():
                retry = ledger.retry(self.mapping.values())
                if retry:
                    if not retry.get("requires_review"):
                        d.next_task = retry
                        if retry["role"].startswith("peer"):
                            d.rotation.pending = retry["role"]
                    notice = ("assignment_timeout", dict(pending=retry, post=False))
        if time.monotonic() >= self.echo_check:
            self.echo_check = time.monotonic() + 60
            oldest = ledger.db.execute(
                "SELECT id, observed FROM events WHERE echoed IS NULL ORDER BY seq LIMIT 1").fetchone()
            if oldest and time.time() - oldest["observed"] >= 60:
                self.emit("echo_pending", first_event_id=oldest["id"], post=False)
        if notice:
            self.emit(notice[0], **notice[1])
        if self.closing:
            self.connected(False)
            try:
                result = subprocess.run([self.binary, "agent", self.session / d.rotation.lead,
                    "call", "matrix.refresh_timeline"], input=b"{}", capture_output=True,
                    timeout=15, check=True)
                check(self.baseline is not None, "Missing history boundary")
                coverage, missing = reconcile(json.loads(result.stdout), self.baseline,
                                                d.seen, self.mapping, self.room)
                for row in missing:
                    d.record(row, output)
            except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
                coverage = "unavailable"
            with ledger.db:
                ledger.set(coverage=coverage)
            self.emit("close_reconciliation", coverage=coverage)
            (self.session / "stop").touch()

    def finish(self):
        self.ledger.close(idle_checks=self.discussion.checks,
                          reconnects=self.discussion.reconnects,
                          first_peer_ms=list(self.discussion.reply_times))
        self.emit("ledger_metrics", **self.ledger.counts())
        self.ledger.db.close()
