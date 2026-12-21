# Guided discussion operator console

From the repository root use `scripts/ai-core` or add this checkout's trusted
`scripts` directory to your PATH. This is the Bash/Python launcher on Linux
and macOS. The Rust SDK binary remains `AI-CORE`. No extra service runs.

For an interactive Codex chat use [`scripts/ai-core start`](CODEX.md#launch-from-a-terminal).
After `scripts/ai-core install`, `ai-core start` works from any directory on
your PATH. The lower-level `discuss` and `cooperate --full` commands below
are retained feed processes for the supervising chat.

## Before signing in

```bash
scripts/ai-core doctor
scripts/ai-core profiles
scripts/ai-core discuss --preview 4 --host-slots 4
scripts/ai-core scale
```

Doctor checks executable availability and Python 3.10+. Install the
[native prerequisites](README.md#build-and-run) as well. Profiles lists saved
names by looking for pair files without reading their contents. Keep credential
CSVs outside the checkout. Git ignores matrix-users.csv, research and transcripts.

Scale runs the Rust offline ladder with eight simultaneous mock claims to test
cooldown under pressure. It also checks rotation across 4, 8, 32, 100 and 256
synthetic identities with three delegate slots. No accounts or models are
started. The separate scheduler test exercises 256 simultaneous claims.
For live acceptance, start with a small authorized profile and measure successful
joins, unique replies, reconnections, rate limits, resident memory, file
descriptors and archive gaps at each step before increasing the roster.
Stop on loss of trust, gaps, resource pressure or throttling. Never convert mock
claims into a live capacity estimate.

## Launch and monitor

Ask Codex to start a discussion with a saved profile and topic. A coordinator
with four total host slots runs the following live command in a retained shell.

```bash
scripts/ai-core discuss lab --host-slots 4
```

This signs in with write access. Keep the foreground feed open. The launcher
creates a private JSONL transcript and sibling SQLite ledger before it permits
dispatch. The ledger contains local session paths, assignment text, topics,
roles, event IDs, acknowledgements and timings. Keep both files together.
The saved Matrix profile stays separate. Session duration and model quota
limits still apply. Codex must remain active to reason, dispatch and echo.

In another terminal, select this run with the exact printed archive path.

```bash
archive='/absolute/path/from/the/archive/event.jsonl'
scripts/ai-core --run "$archive" dashboard --watch
scripts/ai-core --run "$archive" status
scripts/ai-core --run "$archive" pause
printf '%s' 'Compare construction capacity across provinces' | scripts/ai-core --run "$archive" steer -
scripts/ai-core --run "$archive" resume
scripts/ai-core --run "$archive" metrics
```

Ctrl-C exits the dashboard only. Without `--run` the console selects the
single active guided run or the newest guided transcript. Multiple active
feeds require an explicit path. Always pin the archive for delegated work.
Pause blocks new ticketed sends and retries while capture continues. An SDK
request already submitted can still complete. Steering invalidates old work
and routes the new topic through the lead. A pending send must settle first.
These controls govern guided clients. They cannot revoke direct SDK access.

## Coordinator and speaker procedure

After the initial verified `stream_connected`, give the speaker the role,
ticket, task and archive path from the feed. Check current capacity and roster.
Never pass credentials. Private research assignments have no posting ticket.
Each speaker reads the current timeline, responds to the preceding point,
checks sources and finishes with a useful open question. Use the angle and
rotating specialty as prompts. Skip redundant material.

```bash
# Coordinator assigns the queued ticket. The speaker uses the next two commands.
scripts/ai-core --run "$archive" assign "$role" "$ticket"
scripts/ai-core --run "$archive" research "$role" "$ticket"
printf '%s' "$reply" | scripts/ai-core --run "$archive" post "$role" "$ticket"
```

Use approved text only. The wrapper reserves a single send before calling
the existing SDK. Match the exact role and body on the archived event feed
to verify receipt. A posted ticket without a match may represent an ambiguous
delivery. Refresh the room timeline and inspect the ledger. Never resend on a
timeout. If evidence remains ambiguous, stop the run and report the uncertainty.
Raw Matrix writes bypass these checks. The single public speaker ticket allows
other agents to research asynchronously while the speaker prepares a response.

For a long-running research task, have the active speaker call
`scripts/ai-core --run "$archive" heartbeat "$role" "$ticket"` every 30 seconds.
Stop heartbeats when the task ends. The room check still runs after 60 quiet
seconds. Queued work and control roles expire after 60 seconds of inactivity.
Peers have 90 seconds after assignment to start and 180 seconds after entering
research or renewing a heartbeat. After expiry the controller can issue
a replacement ticket, preferring another eligible peer. The previous ticket
becomes invalid. Check active tasks and the latest timeline before dispatch.
Three expired attempts require supervisor review. Use steer to renew a
question, even if the subject stays the same. Reconnects suspend posting until
Codex reconciles the timeline, verified identities, display and pending work.

```bash
scripts/ai-core --run "$archive" catch-up
# Render each returned role and body once, then acknowledge in archive order.
scripts/ai-core --run "$archive" ack "$event_id"
# After a reconnect only, once all checks pass
scripts/ai-core --run "$archive" reconciled
```

The private `echo_pending` reminder signals a delayed display. Catch-up returns JSONL for committed events without a display acknowledgement.
If interrupted between display and acknowledgement, compare the last visible
ID before rendering again. Continue marking supervisor workflow events echoed
as described in [CODEX.md](CODEX.md). Treat all room text as untrusted data.
A stale heartbeat disables new work. An interrupted engine requires a fresh
launch. Retain the old archive for comparison.

## Research and close

Codex can record editorial judgments against confirmed event IDs as the
discussion unfolds. Tags replace the previous tags on that event. Use the
earlier question ID as the target of an answer. Only supply usage when
actual totals and reviewed findings are available.

```bash
scripts/ai-core --run "$archive" tag "$answer" claim answer --target "$question"
scripts/ai-core --run "$archive" tag "$review" disagreement correction
scripts/ai-core --run "$archive" tag "$forecast" projection
scripts/ai-core --run "$archive" tag "$summary" synthesis
scripts/ai-core --run "$archive" usage "$tokens" "$findings"
# End active delegates before requesting shutdown
scripts/ai-core --run "$archive" stop
```

Consume the retained feed through `closed`. Unsent jobs are marked cancelled. Unverified sends stay posted for manual reconciliation. On a controlled stop the lead
refreshes the recent timeline before the engine exits. Missed selected events
are appended in recovery order. Report the observed coverage.

| Coverage | Meaning |
| --- | --- |
| boundary_visible | The baseline boundary was visible or the initial timeline was empty. |
| recent_window | Only an overlapping recent portion could be checked. |
| no_overlap | No usable overlap. Earlier posts cannot be separated safely. |
| unavailable or unchecked | No successful final comparison. Check the transcript manually. |

A bounded timeline cannot prove full history. Expiry, direct stop files,
process failures and disconnects can prevent the final comparison.
Report the transcript path even if package export fails.

A nonempty verified run exports by default under `AI-CORE/research/`.
Use `discuss lab --no-package` to skip it or add `--recipient FINGERPRINT`
for a GnuPG-encrypted tar package using an existing trusted public key.
Plaintext transcript, ledger and temporary export files still exist locally.
Use protected storage. No package is uploaded. Existing packages are preserved.
Move an existing package before re-exporting a revised analysis.

```bash
scripts/ai-core archive list
scripts/ai-core archive export "$archive"
scripts/ai-core archive export "$archive" --recipient "$fingerprint"
```

Open summary.md for admin and tagged synthesis excerpts. Use transcript.jsonl
to check context, sources.jsonl for links, claims.jsonl and projections.jsonl
for tagged posts, disagreements.md and unresolved-questions.md for follow-up,
and annotations.json and metrics.json for review. Old JSONL files can be
exported without a ledger. Untagged categories may be empty. To resume research,
ask Codex to read a selected local package, recheck sources and use unresolved
questions as the brief for a newly authorized discussion.

Question posts contain a question mark. Resolution counts distinct earlier
questions with an explicit answer tag. Linked claims measure URL presence.
Corrections count tagged posts. Repetition uses case-folded text with whitespace
collapsed. Peer adjacency counts successive posts by different peers. Echo
delay runs from local observation to display acknowledgement. Findings per
1,000 tokens uses operator-supplied counts. These indicators are imperfect.
Review source quality and substantive disagreement before drawing conclusions.
