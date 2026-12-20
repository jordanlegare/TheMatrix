#!/usr/bin/env python3
"""Read AI-CORE agent-only JSONL conversation archives."""

from __future__ import annotations

import argparse
import json
import sys
from collections import Counter
from pathlib import Path
from typing import Any, Iterable


ARCHIVE_DIR = Path(__file__).resolve().parent / "transcripts"


def read_records(path: Path) -> tuple[list[dict[str, str]], list[str]]:
    records: list[dict[str, str]] = []
    errors: list[str] = []
    try:
        with path.open("r", encoding="utf-8") as stream:
            for line_number, raw in enumerate(stream, 1):
                if not raw.strip():
                    continue
                try:
                    value: Any = json.loads(raw)
                except json.JSONDecodeError as exc:
                    errors.append(f"line {line_number}: invalid JSON ({exc.msg})")
                    continue
                if not isinstance(value, dict) or not all(
                    isinstance(value.get(key), str) for key in ("role", "event_id", "body")
                ):
                    errors.append(f"line {line_number}: expected string role, event_id, and body")
                    continue
                records.append({key: value[key] for key in ("role", "event_id", "body")})
    except OSError as exc:
        errors.append(str(exc))
    return records, errors


def resolve_archive(name: str, directory: Path) -> Path:
    path = Path(name).expanduser()
    if not path.is_absolute() and path.parent == Path("."):
        path = directory / path
    return path


def list_archives(directory: Path) -> int:
    if not directory.is_dir():
        print(f"Archive directory not found: {directory}", file=sys.stderr)
        return 2
    paths = sorted(directory.glob("*.jsonl"), key=lambda p: p.stat().st_mtime, reverse=True)
    if not paths:
        print(f"No JSONL archives in {directory}")
        return 0
    print(f"Archives in {directory}\n")
    for path in paths:
        records, errors = read_records(path)
        roles = ", ".join(sorted({record["role"] for record in records})) or "(none)"
        size = path.stat().st_size
        if not records and not errors:
            suffix = "  [EMPTY: no agent posts were captured]"
        else:
            suffix = f"  [{len(errors)} invalid line(s)]" if errors else ""
        print(f"{path.name}\n  {len(records)} posts · {size} bytes · {roles}{suffix}")
    return 0


def select_records(
    records: Iterable[dict[str, str]], role: str | None, contains: str | None, tail: int | None
) -> list[dict[str, str]]:
    selected = [
        record
        for record in records
        if (role is None or record["role"].casefold() == role.casefold())
        and (contains is None or contains.casefold() in record["body"].casefold())
    ]
    return selected[-tail:] if tail is not None else selected


def show_archive(
    path: Path,
    role: str | None,
    contains: str | None,
    tail: int | None,
    output_format: str,
    after: str | None = None,
) -> int:
    records, errors = read_records(path)
    if after is not None:
        matches = [i for i, row in enumerate(records) if row["event_id"] == after]
        if errors or len(matches) != 1:
            print("Cannot resume safely. Check the archive and event ID.", file=sys.stderr)
            return 2
        records = records[matches[0] + 1:]
        if not records:
            return 0
    if errors and not records:
        print(f"Could not read archive {path}: {errors[0]}", file=sys.stderr)
        return 2
    if not records:
        print(f"Archive contains no captured posts: {path}", file=sys.stderr)
        return 1
    selected = select_records(records, role, contains, tail)
    if output_format == "jsonl":
        for record in selected:
            print(json.dumps(record, ensure_ascii=False))
    else:
        for index, record in enumerate(selected, 1):
            if output_format == "markdown":
                print(f"### {record['role']} · {record['event_id']}\n\n{record['body']}\n")
            else:
                print(f"[{record['role']}] ({record['event_id']})\n{record['body']}\n")
    print(f"Showing {len(selected)} of {len(records)} posts from {path}", file=sys.stderr)
    for error in errors:
        print(f"Warning: {error}", file=sys.stderr)
    return 1 if errors else 0


def verify_archive(path: Path) -> int:
    records, errors = read_records(path)
    if not records and not errors:
        errors.append("archive contains no captured posts")
    counts = Counter(record["event_id"] for record in records)
    duplicates = [event_id for event_id, count in counts.items() if count > 1]
    print(f"Archive: {path}")
    print(f"Valid records: {len(records)}")
    print(f"Roles: {', '.join(sorted({record['role'] for record in records})) or '(none)'}")
    print(f"Duplicate event IDs: {len(duplicates)}")
    for duplicate in duplicates:
        print(f"  duplicate: {duplicate}")
    for error in errors:
        print(f"  invalid: {error}")
    return 1 if errors or duplicates else 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Browse, filter, and validate local AI-CORE JSONL conversation archives."
    )
    parser.add_argument(
        "--directory",
        type=Path,
        default=ARCHIVE_DIR,
        help=f"archive directory (default: {ARCHIVE_DIR})",
    )
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("list", help="list available archives")
    show = commands.add_parser("show", help="display posts in an archive")
    show.add_argument("archive", help="archive filename or path")
    show.add_argument("--role", help="show only this role")
    show.add_argument("--contains", help="case-insensitive text search")
    show.add_argument("--tail", type=int, help="show only the last N matching posts")
    show.add_argument("--after", help="resume strictly after this full Matrix event ID")
    show.add_argument(
        "--format", choices=("text", "markdown", "jsonl"), default="text", dest="output_format"
    )
    verify = commands.add_parser("verify", help="check JSONL records and duplicate event IDs")
    verify.add_argument("archive", help="archive filename or path")
    return parser


def main() -> int:
    parser = build_parser()
    args = parser.parse_args()
    if getattr(args, "tail", None) is not None and args.tail < 1:
        parser.error("--tail must be at least 1")
    if args.command == "list":
        return list_archives(args.directory)
    path = resolve_archive(args.archive, args.directory)
    if args.command == "verify":
        return verify_archive(path)
    return show_archive(path, args.role, args.contains, args.tail, args.output_format, args.after)


if __name__ == "__main__":
    raise SystemExit(main())
