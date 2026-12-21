"""Private, per-run coordination state. Only the feed verifies a post."""
import json
import hashlib
from pathlib import Path
import secrets
import sqlite3
import time

DIRECTORY = Path(__file__).resolve().parent / "transcripts"
ROLES = ("Researcher", "Challenger", "Statistician", "Historian",
         "Forecaster", "Fact-checker", "Moderator")
BRIEFS = (
    "Find primary evidence and state its limits.",
    "Test the strongest assumption against contrary evidence.",
    "Check arithmetic, units, denominators and uncertainty.",
    "Compare a dated precedent and explain what changed.",
    "Give conditional scenarios and a measurable signpost.",
    "Trace a claim to the original source and correct errors.",
    "Identify repetition and bring forward an unanswered question.",
)


def check(condition, reason):
    if not condition:
        raise ValueError(reason)


class Ledger:
    def __init__(self, path, create=False):
        self.path = Path(path)
        if create:
            self.path.touch(mode=0o600, exist_ok=False)
        check(self.path.is_file() and not self.path.is_symlink(), "Invalid ledger")
        self.db = sqlite3.connect(self.path.resolve().as_uri() + "?mode=rw", uri=True)
        self.db.row_factory = sqlite3.Row
        if create:
            self.db.executescript("""
            CREATE TABLE state(key TEXT PRIMARY KEY, value TEXT);
            CREATE TABLE events(seq INTEGER PRIMARY KEY, id TEXT UNIQUE, role TEXT,
                observed REAL, echoed REAL, generation INTEGER);
            CREATE INDEX pending_echo ON events(seq) WHERE echoed IS NULL;
            CREATE TABLE jobs(seq INTEGER PRIMARY KEY, ticket TEXT UNIQUE, task TEXT,
                phase TEXT, changed REAL, response TEXT, attempt INTEGER);
            CREATE INDEX active_jobs ON jobs(phase)
                WHERE phase IN ('assigned','researching','queued');
            """)

    def set(self, **values):
        self.db.executemany("INSERT OR REPLACE INTO state VALUES (?,?)",
                            [(k, json.dumps(v)) for k, v in values.items()])

    def get(self, key, default=None):
        row = self.db.execute("SELECT value FROM state WHERE key=?", (key,)).fetchone()
        return json.loads(row[0]) if row else default

    def current(self):
        row = self.db.execute("SELECT * FROM jobs ORDER BY seq DESC LIMIT 1").fetchone()
        if row:
            return dict(json.loads(row["task"]), ticket=row["ticket"], phase=row["phase"],
                        attempt=row["attempt"], changed=row["changed"])

    def issue(self, task, attempt=1):
        self.db.execute("""UPDATE jobs SET phase='superseded', changed=?
            WHERE phase IN ('assigned','researching','queued')""", (time.time(),))
        self.db.execute("INSERT INTO jobs(ticket,task,phase,changed,attempt) VALUES(?,?,?,?,?)",
                        (secrets.token_hex(12), json.dumps(task), "queued", time.time(), attempt))
        return self.current()

    def ready(self):
        return self.get("connected") and not any(self.get(k) for k in
            ("paused", "stop", "closed", "steer", "recovering"))

    def transition(self, ticket, phase):
        job = self.current()
        check(self.ready() and job and job["ticket"] == ticket, "Inactive or obsolete ticket")
        allowed = {"queued": "assigned", "assigned": "researching", "researching": "posted"}
        check(allowed.get(job["phase"]) == phase, "Invalid assignment transition")
        self.db.execute("UPDATE jobs SET phase=?, changed=? WHERE ticket=?",
                        (phase, time.time(), ticket))

    def heartbeat(self, ticket):
        job = self.current()
        check(self.ready() and job["ticket"] == ticket and job["phase"] == "researching",
              "No active research for this ticket")
        self.db.execute("UPDATE jobs SET changed=? WHERE ticket=?", (time.time(), ticket))

    def expect(self, body):
        self.set(expected=hashlib.sha256(body.encode()).hexdigest())

    def matches(self, row):
        job = self.current()
        if not job or job["phase"] != "posted":
            return True
        return (row["role"] == job["role"] and self.get("expected") ==
                hashlib.sha256(row["body"].encode()).hexdigest())

    def observe(self, row, next_task):
        self.db.execute("INSERT INTO events(id,role,observed,generation) VALUES(?,?,?,?)",
                        (row["event_id"], row["role"], time.time(), self.get("generation", 0)))
        job = self.current()
        if not self.matches(row):
            return
        if job and job["phase"] == "posted":
            self.db.execute("UPDATE jobs SET phase='verified',response=?,changed=? WHERE ticket=?",
                            (row["event_id"], time.time(), job["ticket"]))
        if next_task and not self.get("stop"):
            return self.issue(next_task)

    @staticmethod
    def timeout_seconds(job):
        if job["role"].startswith("peer"):
            # Dispatching a worker and checking external sources take different amounts of time.
            return {"assigned": 90, "researching": 180}.get(job["phase"], 60)
        return 60

    def close(self, **metrics):
        # Keep an ambiguous delivery visible for reconciliation, even after shutdown.
        with self.db:
            self.db.execute("""UPDATE jobs SET phase='cancelled', changed=?
                WHERE phase IN ('assigned','researching','queued')""", (time.time(),))
            self.set(closed=True, connected=False, **metrics)

    def retry(self, roles):
        """Requeue missing work only. Never replay a possibly successful send."""
        job = self.current()
        if not self.ready() or not job or job["phase"] not in ("queued","assigned","researching"):
            return
        if time.time() - job["changed"] < self.timeout_seconds(job):
            return
        self.db.execute("UPDATE jobs SET phase='timeout' WHERE ticket=?", (job["ticket"],))
        if job["attempt"] >= 3:
            return {"requires_review": True, "role": job["role"], "post": False}
        task = {k: v for k, v in job.items() if k not in ("ticket","changed","phase","attempt")}
        peers = sorted(r for r in roles if r.startswith("peer"))
        if task["role"] in peers and len(peers) > 1:
            previous = self.db.execute("SELECT role FROM events ORDER BY seq DESC LIMIT 1").fetchone()
            candidates = [r for r in peers if r != task["role"] and (not previous or r != previous[0])]
            if candidates:
                task["role"] = candidates[0]
                task.pop("optional_research", None)
        return self.issue(task, job["attempt"] + 1)

    def ack(self, event):
        row = self.db.execute("SELECT id FROM events WHERE echoed IS NULL ORDER BY seq LIMIT 1").fetchone()
        check(row and row[0] == event, "Acknowledge the oldest undisplayed event first")
        self.db.execute("UPDATE events SET echoed=? WHERE id=?", (time.time(), event))

    def counts(self):
        n, pending, latency = self.db.execute("""SELECT count(*),count(*)-count(echoed),
            avg(max(0,echoed-observed)) FROM events""").fetchone()
        return dict(captured=n, awaiting_echo=pending, mean_echo_ack_seconds=latency,
                    assignments=dict(self.db.execute("SELECT phase,count(*) FROM jobs GROUP BY phase")),
                    coverage=self.get("coverage", "unchecked"))

    def control(self, action, value=None):
        check(not self.get("closed") and not self.get("stop"), "Run is closing or closed")
        if action == "steer":
            check(value and value.strip() and len(value) <= 4096, "Supply a topic of 1–4096 characters")
            self.set(steer=value)
        elif action == "stop":
            self.set(stop=True)
        elif action in ("pause", "resume"):
            if action == "resume" and self.get("paused"):
                self.db.execute("UPDATE jobs SET changed=? WHERE phase IN ('assigned','researching','queued')",
                                (time.time(),))
            self.set(paused=action == "pause")
        else:
            raise ValueError("Unknown control")
        self.set(revision=self.get("revision", 0)+1)
