"""Extractive, local research indexes. Never fetch URLs or execute archive content."""
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile

from ledger import check, DIRECTORY

URL = re.compile(r"https?://[^\s<>\[\]]+", re.I)
TAGS = ("claim", "answer", "disagreement", "correction", "projection", "synthesis")
LIMIT = 100000


def records(path):
    seen = set()
    with path.open(encoding="utf-8") as stream:
        for line in stream:
            row = json.loads(line)
            check(isinstance(row, dict) and all(isinstance(row.get(k), str)
                  for k in ("event_id", "role", "body")), "Invalid archive record")
            key = row["event_id"]
            check(key and key not in seen and len(seen) < LIMIT, "Invalid or duplicate event or limit exceeded")
            seen.add(key)
            yield {k: row[k] for k in ("event_id", "role", "body")}


def analyse(path, ledger=None, folder=None):
    roles, seen, questions, answered = Counter(), set(), set(), set()
    counts = Counter()
    previous = ""
    tags = {} if not ledger else ledger.get("annotations", {})
    files = {}
    if folder:
        for name in ("transcript.jsonl", "summary.md", "sources.jsonl", "claims.jsonl",
                     "disagreements.md", "unresolved-questions.md", "projections.jsonl"):
            files[name] = (folder / name).open("x", encoding="utf-8")
    def write(name, value):
        if folder:
            print(value if isinstance(value, str) else json.dumps(value, ensure_ascii=False),
                  file=files[name])
    try:
        write("summary.md", "# Discussion excerpts\n\nUnverified room text. Check original evidence.\n")
        for row in records(path):
            role, key, body = row["role"], row["event_id"], row["body"]
            roles[role] += 1
            write("transcript.jsonl", row)
            normalized = " ".join(body.casefold().split())
            seen.add(hashlib.sha256(normalized.encode()).digest())
            if "?" in body:
                questions.add(key)
            if role.startswith("peer") and previous.startswith("peer") and previous != role:
                counts["adjacent_distinct_peer_posts"] += 1
            previous = role
            urls = list(dict.fromkeys(u.rstrip(".,);") for u in URL.findall(body)))
            if urls:
                counts["posts_with_links"] += 1
                for url in urls:
                    write("sources.jsonl", dict(event_id=key, url=url))
            tag = tags.get(key, {})
            categories = tag.get("tags", [])
            if "answer" in categories and tag.get("target") in questions:
                answered.add(tag["target"])
            if "claim" in categories:
                counts["tagged_claim_posts"] += 1
                counts["linked_claim_posts"] += bool(urls)
                write("claims.jsonl", dict(row, sources=urls, **tag))
            if "projection" in categories:
                write("projections.jsonl", row)
            if "correction" in categories:
                counts["tagged_corrections"] += 1
            excerpt = f"\n### {role} · {key}\n\n{body}\n"
            if "disagreement" in categories:
                write("disagreements.md", excerpt)
            if "synthesis" in categories or role == "admin":
                write("summary.md", excerpt)
        total = sum(roles.values())
        check(total, "No captured posts")
        if folder:
            for row in records(path):
                if row["event_id"] in questions - answered:
                    write("unresolved-questions.md", f"\n### {row['event_id']}\n\n{row['body']}\n")
        metrics = dict(posts=total, roles=dict(roles), distinct_normalized_posts=len(seen),
                       repeated_posts=total-len(seen), question_posts=len(questions),
                       tagged_answered_questions=len(answered), **counts)
        metrics.update(
            question_resolution_rate=len(answered)/len(questions) if questions else None,
            linked_claim_rate=(counts["linked_claim_posts"]/counts["tagged_claim_posts"]
                               if counts["tagged_claim_posts"] else None),
            exact_repeat_rate=(total-len(seen))/total,
            tagged_correction_rate=counts["tagged_corrections"]/total)
        if ledger:
            metrics.update(ledger.counts())
            brief = ledger.get("cooperation")
            if brief and folder:
                (folder / "cooperation.json").write_text(json.dumps(brief, indent=2), encoding="utf-8")
            samples = sorted(ledger.get("first_peer_ms", []))
            metrics.update(idle_checks=ledger.get("idle_checks"), reconnects=ledger.get("reconnects"),
                first_peer_samples=len(samples),
                first_peer_p50_ms=samples[(len(samples)-1)//2] if samples else None,
                first_peer_p95_ms=samples[(95*len(samples)-1)//100] if samples else None)
            usage = ledger.get("usage")
            if usage:
                metrics.update(usage, findings_per_1000_tokens=1000*usage["findings"]/usage["tokens"])
        if folder:
            write("summary.md", f"\n{total} posts · {len(questions)} question posts · {len(answered)} tagged answered.")
            for name, data in (("metrics.json", metrics), ("annotations.json", tags)):
                (folder/name).write_text(json.dumps(data, indent=2), encoding="utf-8")
        return metrics
    finally:
        for stream in files.values():
            stream.close()


def export(path, ledger=None, recipient=None, root=None):
    root = root or DIRECTORY.parent / "research"
    root.mkdir(mode=0o700, exist_ok=True)
    check(not root.is_symlink() and not root.stat().st_mode & 0o077, "Research directory must be private")
    target = root / (path.stem + (".tar.gpg" if recipient else ""))
    check(not target.exists(), "Package exists. Move it before exporting again.")
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        folder = Path(tmp) / "package"
        folder.mkdir(mode=0o700)
        analyse(path, ledger, folder)
        if recipient:
            check(re.fullmatch("[0-9A-Fa-f]{40}|[0-9A-Fa-f]{64}", recipient), "Use a full GPG fingerprint")
            encrypted = Path(tmp) / "encrypted"
            with encrypted.open("xb") as output, subprocess.Popen(
                    ["gpg", "--batch", "--no-auto-key-locate", "--encrypt", "--recipient", recipient],
                    stdin=subprocess.PIPE, stdout=output) as process:
                with process.stdin, tarfile.open(fileobj=process.stdin, mode="w|") as tar:
                    tar.add(folder, arcname=path.stem)
                check(process.wait(timeout=60) == 0, "GPG export failed")
            target.hardlink_to(encrypted)
        else:
            folder.rename(target)
    return target
