"""Foreground Matrix discussion feed for a supervising Codex turn."""

import argparse
import json
import os
from pathlib import Path
import re
import selectors
import shutil
import time
from collections import Counter, deque
from concurrent.futures import ThreadPoolExecutor
import signal
import subprocess
import sys
from datetime import datetime, timezone

CORE = Path(__file__).resolve().parent
ROOT = CORE.parent
sys.path.insert(0, str(CORE))
from controller import Controller
from ledger import ROLES, BRIEFS, Ledger
from research import export
LIMIT = 256
PROMPTS = (
    "Ask for one concrete example the reader can recognize.",
    "Ask what evidence would change the strongest conclusion so far.",
    "Ask who benefits, who bears the cost and what tradeoff matters.",
    "Compare two realistic choices and invite the reader to choose a priority.",
    "Ask for a counterexample from another time or place.",
    "Ask which open question could be settled with a primary source.",
)


def emit(kind, **fields):
    print(json.dumps(dict(type=kind, **fields), ensure_ascii=False), flush=True)


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


class Rotation:
    """Suggest one contribution at a time, independent of room size."""

    def __init__(self, roles, slots, review=None):
        self.cooperation = review
        self.peers = sorted(r for r in roles if r.startswith("peer"))
        self.slots = min(slots, len(roles))
        self.lead = "supervisor007" if "supervisor007" in roles else "admin"
        roster = CORE / "fixtures/orchestration/research-roles.v1.json"
        batches = json.loads(roster.read_text())["peer_batches"]
        self.angles = [item for batch in batches for item in batch["roles"]]
        self.cursor = self.angle = self.turns = 0
        self.awaiting_summary = False
        self.review = False
        self.pending = None
        self.specialty = 0

    def task(self, role, assignment, **extra):
        task = dict(role=role, assignment=assignment, **extra)
        if self.cooperation:
            # An opening increments turns before the first peer speaks.
            active = role.startswith("peer") or self.awaiting_summary or extra.get("post") is False
            index = self.turns - 1 if active else self.turns
            task["cooperation"] = self.cooperation.context(max(0, index), role, self.review,
                                                           self.awaiting_summary)
        return task

    def peer(self, author, assignment):
        for _ in self.peers:
            role = self.peers[self.cursor]
            self.cursor = (self.cursor + 1) % len(self.peers)
            if role != author:
                self.pending = role
                angle = self.angles[self.angle]
                self.angle = (self.angle + 1) % len(self.angles)
                index = self.specialty % len(ROLES)
                self.specialty += 1
                return self.task(role, assignment, specialty=ROLES[index],
                                 brief=BRIEFS[index], angle=angle["research_axis"],
                                 deliverable=angle["return_to_admin"])
        return self.synthesis()

    def synthesis(self):
        self.pending = None
        self.awaiting_summary = True
        return self.task("admin", "Tell the reader what changed, what remains uncertain and offer two next directions. Ask supervisor for renewal if spent.")

    def opening(self):
        main = self.peer("admin", "Answer the admin question with one specific example or source.")
        # Reserve the next peer for direct review. Its private research can
        # start immediately, but a public response needs the actual post.
        candidates = [self.peers[(self.cursor + i) % len(self.peers)]
                      for i in range(len(self.peers) - 1)]
        if self.lead != "admin":
            candidates.insert(1, self.lead)
        candidates.append("admin")
        private = []
        for role in candidates[:self.slots - 1]:
            if role == self.lead and role != "admin":
                work = "Check alignment with the latest user steer and identify a gap for admin."
            elif role == "admin":
                work = "Identify the strongest unanswered reader question from earlier posts."
            else:
                angle = self.angles[(self.angle + len(private)) % len(self.angles)]
                work = angle["return_to_admin"]
            private.append(self.task(role, work, post=False))
            if len(private) == 3:
                break
        return dict(main, optional_research=private)

    def after(self, role):
        if role == "supervisor007":
            self.pending = None
            self.awaiting_summary = False
            return self.task("admin", PROMPTS[self.turns % len(PROMPTS)])
        if role == "admin":
            if self.awaiting_summary:
                self.awaiting_summary = False
                return self.task(self.lead, "Invite the reader to steer in Codex. If no steer arrives, choose an unresolved angle and ask for a new question.")
            self.review = False
            # Shift the first speaker on each full traversal of an even roster.
            size = len(self.peers)
            if self.turns and (2 * self.turns) % size == 0:
                if size % 2 == 0:
                    self.cursor = (self.cursor + 1) % size
                if size % len(self.angles) == 0:
                    self.angle = (self.angle + 1) % len(self.angles)
            self.turns += 1
            return self.opening()
        if role != self.pending:
            return None
        if self.review:
            return self.synthesis()
        self.review = True
        return self.peer(role, "Respond directly to the previous peer. Check their strongest claim or add a counterexample.")


def verified_roles(info):
    ready = info["ready"]
    require(ready["live"] is True and ready["control_only"] is False, "Expected live workers")
    roles = set(ready) - {"live", "control_only"}
    require({"admin", "peer"} <= roles and len(roles) <= LIMIT, "Unexpected roster")

    def snapshot(role):
        require(re.fullmatch(r"admin|supervisor007|peer(?:_[0-9]{3})?", role)
                and ready[role]["phase"] == "Running", "Unexpected role or phase")
        result = subprocess.run([info["binary"], "agent", str(Path(info["session"]) / role),
                                 "call", "matrix.snapshot"], input=b"{}", stdout=subprocess.PIPE,
                                check=True, timeout=45)
        snap = json.loads(result.stdout)
        return role, {key: snap[key] for key in
                      ("user_id", "room_id", "snapshot_available", "members", "members_total")}

    # Limit simultaneous local SDK calls even for a full room.
    with ThreadPoolExecutor(max_workers=4) as pool:
        snapshots = pool.map(snapshot, sorted(roles))
        return check_snapshots(snapshots, len(roles))


def check_snapshots(snapshots, count):
    mapping = {}
    room = members = None
    for role, snap in snapshots:
        current = {m["user_id"] for m in snap["members"]
                   if m["membership"] == "joined" and m["trusted"] is True}
        require(snap["snapshot_available"] and snap["room_id"] and snap["user_id"]
                and len(current) == count == snap["members_total"] == len(snap["members"])
                and (room is None or (room == snap["room_id"] and current == members)),
                "Room or trusted membership mismatch")
        room, members = snap["room_id"], current
        mapping[snap["user_id"]] = role
    require(set(mapping) == members, "Role identity mismatch")
    return mapping, room


def feed_rows(stream):
    """Read complete JSON lines without blocking the quiet-room timer."""
    buffer = bytearray()
    with selectors.DefaultSelector() as selector:
        selector.register(stream, selectors.EVENT_READ)
        while True:
            if not selector.select(timeout=1):
                yield None
                continue
            data = os.read(stream.fileno(), 65536)
            if not data:
                require(not buffer, "Incomplete capture record")
                return
            buffer.extend(data)
            lines = buffer.split(b"\n")
            buffer = lines.pop()
            require(len(buffer) <= 1024 * 1024, "Oversized capture record")
            for line in lines:
                yield json.loads(line)


class Discussion:
    """State for one verified reader. Only the coordinator authorizes work."""

    def __init__(self, rotation):
        self.rotation = rotation
        self.ledger = None
        self.connected = False
        self.seen = set()
        self.posts = Counter()
        self.last_id = None
        self.last_at = time.monotonic()
        self.next_check = self.last_at + 60
        self.next_task = rotation.task(rotation.lead, "Frame the user topic and ask one open question.")
        self.reconnects = self.duplicates = self.checks = 0
        self.waiting_since = None
        self.reply_times = deque(maxlen=256)

    def idle(self):
        now = time.monotonic()
        if not self.connected or now < self.next_check:
            return
        self.next_check = now + 60
        if self.ledger:
            self.next_task = self.ledger.current()
        self.checks += 1
        emit("idle_check", quiet_seconds=int(now - self.last_at),
             after_event_id=self.last_id, pending=self.next_task,
             role=self.rotation.lead, post=False,
             action="Refresh the timeline and check running tasks. Resume missing work only if still unanswered.")

    def record(self, row, output):
        event = row["event_id"]
        if event in self.seen:
            self.duplicates += 1
            return
        # jq covers the recent replay window. Protect the full run against
        # older replay without retaining message text or growing indefinitely.
        require(len(self.seen) < 100000, "Session event capacity reached")
        require(0 < len(event.encode()) <= 255, "Invalid Matrix event ID")
        output.write(json.dumps(row, ensure_ascii=False) + "\n")
        output.flush()
        self.seen.add(event)
        self.last_id = event
        self.last_at = time.monotonic()
        self.next_check = self.last_at + 60
        role = row["role"]
        self.posts[role] += 1
        if role in ("admin", "supervisor007") or not self.connected:
            self.waiting_since = None
        elif self.waiting_since is not None:
            self.reply_times.append(round((self.last_at - self.waiting_since) * 1000))
            self.waiting_since = None
        task = (self.rotation.after(role)
                if not self.ledger or self.ledger.matches(row) else None)
        if task and self.connected and role == "admin" and task["role"].startswith("peer"):
            self.waiting_since = self.last_at
        if task:
            self.next_task = dict(task, target_event_id=event)
        enabled = self.connected
        if self.ledger:
            with self.ledger.db:
                self.ledger.db.execute("BEGIN IMMEDIATE")
                issued = self.ledger.observe(row, self.next_task if task else None)
                if issued:
                    self.next_task = issued
                enabled = self.ledger.ready()
        emit("matrix_message", **row, recovered=not self.connected,
             suggestion=self.next_task if task and enabled else None)

    def report(self):
        samples = sorted(self.reply_times)
        emit("discussion_metrics", posts=dict(self.posts), idle_checks=self.checks,
             reconnects=self.reconnects, older_replays=self.duplicates,
             first_peer_samples=len(samples),
             p50_ms=samples[(len(samples)-1)//2] if samples else None,
             p95_ms=samples[(95*len(samples)-1)//100] if samples else None)


def capture(profile, info, mapping, room, rotation, directory=None):
    session = Path(info["session"])
    directory = directory or CORE / "transcripts"
    directory.mkdir(mode=0o700, exist_ok=True)
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    archive = directory / f"{profile}-{stamp}-{session.name}.jsonl"
    args = ["bash", str(CORE / "archive-capture.sh"), profile, info["binary"], session,
            session / rotation.lead, json.dumps(mapping), "--guided"]
    discussion = Discussion(rotation)
    started = False
    with archive.open("x", encoding="utf-8") as output:
        control = Controller(archive, info, mapping, room, discussion, emit)
        emit("archive", path=str(archive), ledger=str(control.ledger.path))
        pipe = subprocess.Popen(args, stdout=subprocess.PIPE, start_new_session=True)
        try:
            for row in feed_rows(pipe.stdout):
                if row and row.get("type") == "baseline":
                    control.baseline = set(row["ids"])
                    continue
                if session.is_dir() and started and row is None:
                    control.tick(output)
                if row is None:
                    if session.is_dir() and control.ledger.ready():
                        discussion.idle()
                    continue
                if "type" not in row:
                    discussion.record(row, output)
                    if started and session.is_dir():
                        control.tick(output)
                    continue
                kind = row["type"]
                if kind in ("workflow_reconciliation_failed", "timeline_resync_failed"):
                    raise ValueError("Timeline reconciliation failed")
                if kind != "stream_connected":
                    control.connected(False)
                    discussion.waiting_since = None
                    emit(kind, dispatch_enabled=False)
                    continue
                if started:
                    require(verified_roles(info) == (mapping, room),
                            "Room or account changed on reconnect")
                    discussion.reconnects += 1
                    control.connected(True, recovering=True)
                    emit(kind, reconcile_before_dispatch=True,
                         last_event_id=discussion.last_id, pending=discussion.next_task)
                else:
                    started = True
                    control.connected(True)
                    emit(kind, session=str(session), binary=info["binary"],
                         roles=mapping, expires_seconds=info["expires_seconds"],
                         max_delegates=rotation.slots, suggestion=discussion.next_task)
                discussion.next_check = time.monotonic() + 60
            status = pipe.wait()
            require(started and not session.exists(), "Capture ended unexpectedly")
            if status:
                emit("capture_warning", reason="Stream exited during shutdown. Check transcript coverage.")
        finally:
            pipe.stdout.close()
            if pipe.poll() is None:
                os.killpg(pipe.pid, signal.SIGTERM)
                pipe.wait(timeout=12)
            control.finish()
    discussion.report()
    return archive


def preview_task(task):
    print(f"  {task['role']}  {task['assignment']}")
    if "specialty" in task:
        print(f"    {task['specialty']} — {task['brief']}")
    if "angle" in task:
        print(f"    {task['angle']} — {task['deliverable']}")
    for check in task.get("optional_research", []):
        print(f"    Private · {check['role']} — {check['assignment']}")


def preview(count, slots):
    require(count >= 2, "Preview needs at least two roles")
    roles = ["admin", "peer"]
    if count >= 3:
        roles.append("supervisor007")
    roles.extend(f"peer_{i:03}" for i in range(3, count))
    rotation = Rotation(roles, slots)
    print(f"Offline preview · {count} simulated accounts · up to {rotation.slots} delegates")
    print(f"Codex gives the topic to {rotation.lead}. No messages will be sent.")
    for cycle in range(1, 4):
        print(f"\nQuestion {cycle}")
        if rotation.lead == "supervisor007":
            preview_task(rotation.after(rotation.lead))
        else:
            preview_task(rotation.task("admin", PROMPTS[cycle - 1]))
        task = rotation.after("admin")
        while task and task["role"] != "admin":
            preview_task(task)
            task = rotation.after(task["role"])
        preview_task(task)
        preview_task(rotation.after("admin"))


def launch(args, review=None):
    slots = args.delegates
    require(slots <= 4 or args.host_slots is not None, "Supply --host-slots for more than four delegates")
    if args.host_slots is not None:
        slots = min(slots, args.host_slots - 1)
    require(slots > 0, "Host has no free delegate slots")
    if getattr(args, "preview", None) is not None:
        return preview(args.preview, slots)
    require(shutil.which("jq"), "Install jq before launching a discussion")
    require(re.fullmatch("[A-Za-z0-9_-]{1,48}", args.profile), "Invalid profile name")
    os.umask(0o077)
    cmd = ["bash", "scripts/ai-core-connector.sh", "agents", args.profile, "--full"]
    engine = subprocess.Popen(cmd, cwd=ROOT, stdout=subprocess.PIPE, start_new_session=True)
    session = None
    try:
        line = engine.stdout.readline()
        require(line, "No AI-CORE readiness report. Check the build and saved profile.")
        info = json.loads(line)
        session = Path(info["session"])
        mapping, room = verified_roles(info)
        archive = capture(args.profile, info, mapping, room, Rotation(mapping.values(), slots, review))
    finally:
        engine.stdout.close()
        if engine.poll() is None:
            if session and session.is_dir():
                (session / "stop").touch()
            elif session is None:
                os.killpg(engine.pid, signal.SIGTERM)
            try:
                engine.wait(timeout=45)
            except subprocess.TimeoutExpired:
                os.killpg(engine.pid, signal.SIGTERM)
                engine.wait(timeout=15)
    require(engine.returncode == 0 and not session.exists(), "Check AI-CORE shutdown")
    subprocess.run([sys.executable, CORE / "archive_reader.py", "verify", archive],
                   stdout=sys.stderr, check=True)
    package = None
    if archive.stat().st_size and not args.no_package:
        ledger = Ledger(archive.with_suffix(".sqlite"))
        try:
            package = str(export(archive, ledger, args.recipient))
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            emit("export_failed", reason=type(error).__name__, archive=str(archive))
        finally:
            ledger.db.close()
    emit("closed", archive=str(archive), research=package)


def capacity(value):
    number = int(value)
    if not 1 <= number <= LIMIT:
        raise argparse.ArgumentTypeError("choose 1 to 256 delegates")
    return number


def live_options(parser):
    parser.add_argument("--delegates", type=capacity, default=4, help="requested delegate ceiling (default 4)")
    parser.add_argument("--host-slots", type=int, help="available total including the coordinator")
    packages = parser.add_mutually_exclusive_group()
    packages.add_argument("--no-package", action="store_true", help="skip close-time research export")
    packages.add_argument("--recipient", help="encrypt research package to a GPG fingerprint")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", nargs="?", help="saved profile for a live discussion")
    parser.add_argument("--preview", type=capacity, metavar="MEMBERS",
                        help="show three offline task cycles without signing in")
    live_options(parser)
    options = parser.parse_args()
    if (options.profile is None) == (options.preview is None):
        parser.error("choose a saved profile or --preview MEMBERS")
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        launch(options)
    except KeyboardInterrupt:
        sys.exit("Discussion interrupted. Verify the printed archive path.")
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Discussion halted ({type(error).__name__}): {error}" if isinstance(error, ValueError)
                 else f"Discussion halted ({type(error).__name__}). Check the launcher and capture logs.")
