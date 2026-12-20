#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
Usage:
  AI-CORE/archive-capture.sh PROFILE BINARY SESSION SUPERVISOR_ROLE_DIR ROLE_MAP_JSON

ROLE_MAP_JSON maps verified Matrix sender IDs to role names, for example:
  '{"@admin:matrix.example":"admin","@peer:matrix.example":"peer","@supervisor:matrix.example":"supervisor007"}'

Start this once the room roster is verified and before any agent is asked to post.
USAGE
}

if [[ $# -ne 5 && ! ( $# -eq 6 && ${6:-} == --guided ) ]]; then
  usage
  exit 2
fi

profile=$1
binary=$2
session=$3
supervisor_dir=$4
roles_json=$5
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

if ! command -v jq >/dev/null 2>&1; then
  echo "jq is required to capture AI-CORE archives." >&2
  exit 2
fi
if [[ ! "$profile" =~ ^[A-Za-z0-9_-]{1,48}$ ]]; then
  echo "Invalid profile name." >&2
  exit 2
fi
if [[ ! -x "$binary" || ! -d "$session" || ! -d "$supervisor_dir" ]]; then
  echo "Binary, session, or supervisor role directory is unavailable." >&2
  exit 2
fi
if ! jq -e 'type == "object" and length > 0 and all(to_entries[]; (.key | type == "string" and length > 0) and (.value | type == "string" and test("^[A-Za-z0-9_-]{1,48}$")))' >/dev/null <<<"$roles_json"; then
  echo "ROLE_MAP_JSON must map verified Matrix user IDs to safe role names." >&2
  exit 2
fi

# In guided mode the foreground coordinator owns the restricted JSONL
# file and flushes each filtered row before publishing its suggestion.
if [[ ${6:-} == --guided ]]; then
  baseline_ids=$("$binary" agent "$supervisor_dir" call matrix.refresh_timeline </dev/null |
    jq -ce 'select(.snapshot_available == true and (.timeline | type == "array")) |
      [.timeline[]?.event_id | select(type == "string" and length > 0)]')
  jq -c '{type:"baseline",ids:.}' <<<"$baseline_ids"
  "$binary" agent "$supervisor_dir" events |
    jq --null-input --unbuffered -c --argjson guided true --argjson roles "$roles_json" \
      --argjson baseline "$baseline_ids" -f "$repo_root/AI-CORE/archive-filter.jq"
  exit 0
fi

transcript_dir="$repo_root/AI-CORE/transcripts"
mkdir -p "$transcript_dir"
chmod 700 "$transcript_dir"
run_stamp=$(date -u +%Y%m%dT%H%M%SZ)
session_suffix=${session##*/}
transcript_path="$transcript_dir/${profile}-${run_stamp}-${session_suffix}.jsonl"
archive_fifo="$session/agent-transcript.fifo"
seed_file="$session/agent-transcript-seed.jsonl"
if [[ -e "$archive_fifo" || -e "$seed_file" ]]; then
  echo "Archive FIFO or seed file already exists in the session directory." >&2
  exit 2
fi
umask 077
mkfifo -m 600 "$archive_fifo"
touch "$transcript_path"
chmod 600 "$transcript_path"

# Record current timeline IDs as a history boundary. This keeps earlier room
# topics out of a new session archive. Do not dispatch agent posts until the
# live stream reports connected, closing the gap between this snapshot and
# the stream subscription.
"$binary" agent "$supervisor_dir" call matrix.refresh_timeline </dev/null \
  | jq -c '[.timeline[]?.event_id | select(type == "string" and length > 0)]' > "$seed_file"
chmod 600 "$seed_file"
baseline_ids=$(cat "$seed_file")

jq --null-input --unbuffered -c --argjson roles "$roles_json" --argjson baseline "$baseline_ids" \
  -f "$repo_root/AI-CORE/archive-filter.jq" \
  < "$archive_fifo" >> "$transcript_path" &
archive_pid=$!

cleanup() {
  wait "$archive_pid" || true
  rm -f "$archive_fifo" "$seed_file"
}
trap cleanup EXIT INT TERM

echo "Archive path: $transcript_path" >&2
echo "Recorded $(jq 'length' <<<"$baseline_ids") existing timeline event IDs as the history boundary. Wait for stream_connected before authorizing agent posts." >&2
set -o pipefail
"$binary" agent "$supervisor_dir" events | tee "$archive_fifo"
