"""Foreground Matrix discussion feed for a supervising Codex turn."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
from datetime import datetime, timezone

CORE = Path(__file__).resolve().parent
ROOT = CORE.parent
LIMIT = 256


def emit(kind, **fields):
    print(json.dumps(dict(type=kind, **fields), ensure_ascii=False), flush=True)


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


class Rotation:
    """Suggest one contribution at a time, independent of room size."""

    def __init__(self, roles, slots):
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

    def task(self, role, assignment, **extra):
        return dict(role=role, assignment=assignment, **extra)

    def peer(self, author, assignment):
        for _ in self.peers:
            role = self.peers[self.cursor]
            self.cursor = (self.cursor + 1) % len(self.peers)
            if role != author:
                self.pending = role
                angle = self.angles[self.angle]
                self.angle = (self.angle + 1) % len(self.angles)
                return self.task(role, assignment, angle=angle["research_axis"],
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
            return self.task("admin", "Open the current topic with one concrete question.")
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
    mapping = {}
    room = members = None
    for role in sorted(roles):
        require(re.fullmatch(r"admin|supervisor007|peer(?:_[0-9]{3})?", role)
                and ready[role]["phase"] == "Running", "Unexpected role or phase")
        result = subprocess.run([info["binary"], "agent", str(Path(info["session"]) / role),
                                 "call", "matrix.snapshot"], input=b"{}", stdout=subprocess.PIPE,
                                check=True, timeout=45)
        snap = json.loads(result.stdout)
        current = {m["user_id"] for m in snap["members"]
                   if m["membership"] == "joined" and m["trusted"] is True}
        require(snap["snapshot_available"] and snap["room_id"] and snap["user_id"]
                and len(current) == len(roles) == snap["members_total"] == len(snap["members"])
                and (room is None or (room == snap["room_id"] and current == members)),
                "Room or trusted membership mismatch")
        room, members = snap["room_id"], current
        mapping[snap["user_id"]] = role
    require(set(mapping) == members, "Role identity mismatch")
    return mapping


def capture(profile, info, mapping, rotation):
    session = Path(info["session"])
    directory = CORE / "transcripts"
    directory.mkdir(mode=0o700, exist_ok=True)
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    archive = directory / f"{profile}-{stamp}-{session.name}.jsonl"
    args = ["bash", str(CORE / "archive-capture.sh"), profile, info["binary"], session,
            session / rotation.lead, json.dumps(mapping), "--guided"]
    connected = started = False
    with archive.open("x", encoding="utf-8") as output:
        emit("archive", path=str(archive))
        pipe = subprocess.Popen(args, stdout=subprocess.PIPE, start_new_session=True)
        try:
            for line in pipe.stdout:
                row = json.loads(line)
                if "type" in row:
                    if row["type"] in ("workflow_reconciliation_failed", "timeline_resync_failed"):
                        raise ValueError("Timeline reconciliation failed")
                    connected = row["type"] == "stream_connected"
                    if connected and not started:
                        started = True
                        emit("stream_connected", session=str(session), binary=info["binary"],
                             roles=mapping, expires_seconds=info["expires_seconds"],
                             max_delegates=rotation.slots,
                             suggestion=rotation.task(rotation.lead, "Frame the user topic and ask one open question."))
                    else:
                        emit(row["type"], dispatch_enabled=connected)
                    continue
                output.write(json.dumps(row, ensure_ascii=False) + "\n")
                output.flush()
                emit("matrix_message", **row, suggestion=rotation.after(row["role"]) if connected else None)
            status = pipe.wait()
            require(started and not session.exists(), "Capture ended unexpectedly")
            if status:
                emit("capture_warning", reason="Stream exited during shutdown. Check transcript coverage.")
        finally:
            if pipe.poll() is None:
                os.killpg(pipe.pid, signal.SIGTERM)
                pipe.wait(timeout=12)
    return archive


def launch(args):
    require(shutil.which("jq"), "Install jq before launching a discussion")
    require(re.fullmatch("[A-Za-z0-9_-]{1,48}", args.profile), "Invalid profile name")
    slots = args.delegates
    require(slots <= 4 or args.host_slots is not None, "Supply --host-slots for more than four delegates")
    if args.host_slots is not None:
        slots = min(slots, args.host_slots - 1)
    require(slots > 0, "Host has no free delegate slots")
    os.umask(0o077)
    cmd = ["bash", "scripts/ai-core-connector.sh", "agents", args.profile, "--full"]
    engine = subprocess.Popen(cmd, cwd=ROOT, stdout=subprocess.PIPE, start_new_session=True)
    session = None
    try:
        line = engine.stdout.readline()
        require(line, "No AI-CORE readiness report. Check the build and saved profile.")
        info = json.loads(line)
        session = Path(info["session"])
        mapping = verified_roles(info)
        archive = capture(args.profile, info, mapping, Rotation(mapping.values(), slots))
    finally:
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
    emit("closed", archive=str(archive))


def capacity(value):
    number = int(value)
    if not 1 <= number <= LIMIT:
        raise argparse.ArgumentTypeError("choose 1 to 256 delegates")
    return number


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile")
    parser.add_argument("--delegates", type=capacity, default=4, help="requested delegate ceiling (default 4)")
    parser.add_argument("--host-slots", type=int, help="available total including the coordinator")
    options = parser.parse_args()
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        launch(options)
    except KeyboardInterrupt:
        sys.exit("Discussion interrupted. Verify the printed archive path.")
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Discussion halted ({type(error).__name__}): {error}" if isinstance(error, ValueError)
                 else f"Discussion halted ({type(error).__name__}). Check the launcher and capture logs.")
