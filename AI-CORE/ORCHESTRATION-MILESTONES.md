# AI-CORE orchestration milestones

This roadmap is separate from [live discussion evidence](DISCUSSION-MILESTONES.md)
and the mobile migration. Implement in order on
`feat/ai-core-event-driven-orchestration`, for one PR against `main`.

| Milestone | Scope | Acceptance gate |
| --- | --- | --- |
| M0 | Offline dispatcher and mock turn backend | Deterministic single-role routing, no live side effects |
| M1 | Durable queue, fairness, and bounded concurrency | 256 queued roles and a hard active-claim ceiling of 256 |
| M2 | Codex lifecycle client and offline fixture | Mock start, resume, completion and interrupt; real app-server acceptance pending |
| M3 | Unified Matrix event ingestion | Offline archive and dispatch from one normalized stream; authorized live integration pending |
| M4 | Recovery, deduplication, and cancellation | Offline outbox, authoritative reconciliation, and persistent Stop; live effects pending |
| M5 | Adaptive concurrency | Mock backpressure and rate-limit recovery within configured bounds |
| M6 | Scale validation | Offline 4–256 role ladder passed through the same scheduler; live roles pending |
| M7 | Authorized soak | Five-hour continuity and resource measurements |
| M8 | Production integration | Opt-in config, operator documentation, and CI evidence |

For the credential-free preflight and separate live account checks on
`citizenz.ca`, see [online staging](ONLINE-STAGING.md).

## Guided launch status

The [guided discussion command](CODEX.md#guided-discussion) uses the live SDK and archive filter with a Codex coordinator. It suggests bounded tasks. It does not activate the offline app-server backend or demonstrate M7 or M8. Validate four roles first, then increase roster size separately from active delegates. Track time to first peer reply, corrections, unanswered prompts, roster coverage, reconnect gaps and resource use at each stage.

## M0: offline scope and reproduction

```sh
cargo test --locked -p ai-core orchestration
cargo run --locked -p ai-core --bin AI-CORE -- orchestration-mock
```

The dispatcher accepts only explicit, typed events with one role target; it
does not interpret room text. Unknown targets and unaddressed events do not
invoke the mock. Tests also check that one event addresses only one role with
256 roles configured. That is a routing check, not a concurrency or live
Matrix scale result. The test fixture processes events in input order and does
not implement persistence or replay protection. Before live ingestion,
upstream code must verify session membership, apply authorization, and
reconcile event IDs. Existing SDK, networking, and Matrix flows are unchanged.
The M0 fixture remains independent of the scheduler.

## M1: bounded durable scheduling

```sh
cargo test --locked -p ai-core orchestration
cargo run --locked -p ai-core --bin AI-CORE -- orchestration-queue-check
```

M1 uses one owner and one versioned snapshot per private session directory.
Work is keyed by session, topic, role, and event. Enqueue, claim, and completion
are acknowledged only after writing and atomically replacing the snapshot
(with directory sync on Unix). A second owner cannot open the same queue.
Invalid or malformed snapshots are rejected rather than silently recreated.
The queue stores identifiers and routing metadata only, not messages or
credentials.

The scheduler rotates across eligible roles, preserves FIFO within each role,
allows at most one active claim per role, and reserves capacity for admin and
supervisor. Unused reserved capacity stays available for control work. The
offline acceptance fixture queues 256 distinct roles, fills all 256 claim
slots, opens the same queue with claims outstanding, and drains all 256 once.
The scheduler rejects configured active limits above 256. Each claim is a
scheduler lease, not a running live model or Matrix account. This offline
ceiling does not change Codex-hosted subagent limits or prove that 256 live
reasoning turns can be run concurrently.

M1 may requeue interrupted claims because the mock has no external side
effects. M1 suppresses duplicate outstanding jobs, not replays of completed
events. Before enabling live execution, reconcile interrupted turns and posts
against the real backend and timeline; exactly-once effects are not claimed.
M3’s live acceptance and M4–M8 remain open. The [M6 research roster
fixture](fixtures/orchestration/research-roles.v1.json) is data only and is not
loaded by this runner.

## M2: Codex lifecycle mock

```sh
cargo test --locked -p ai-core orchestration
cargo run --locked -p ai-core --bin AI-CORE -- orchestration-codex-check
```

The lifecycle client speaks the [Codex app-server protocol](https://developers.openai.com/blog/codex-as-a-platform):
`initialize` / `initialized`, `thread/start` or `thread/resume`,
`turn/start`, `turn/interrupt`, and `turn/completed`. A role-to-thread ID
mapping is persisted in the scheduler snapshot; old snapshots without it
remain readable. One thread cannot be assigned to two roles. The client
bounds frames, response deadlines, and buffered completions. It binds
terminal notifications to both thread and turn, rejects unsolicited client
actions rather than granting approvals, and does not release a lease on an
RPC acknowledgment alone.

The offline check uses a temporary private queue and starts two fake
app-server subprocesses from the AI-CORE executable. The two processes talk
to the same client over newline-delimited JSON on stdin/stdout. They run in
the private directory with a cleared environment; the test checks that
sentinel credentials in the parent never reach them. Success requires both
children to exit cleanly. On a failed exchange or shutdown timeout the
owner kills and reaps the child; process cleanup is covered separately from
protocol parsing. In-memory fixtures remain for fast protocol tests.

No Codex executable or Matrix service is started, and quota is not used.
The subprocess transport is ready for a future real launch command, but a
live runtime launch and account-backed acceptance remain disabled here.
This does not certify external cleanup or post recovery. An interrupted or
ambiguous external action must be reconciled before retrying (M4).

### DOT-authored mock replies

The [sample reply fixture](fixtures/orchestration/dot-mock-replies.v1.json)
contains two bounded answers from Dot sub-agents. Pass it to
`orchestration-codex-check --reply-fixture PATH` to replay the answers through
the fake subprocess transport. The M2 client accepts completed agent-message
items only for the matching thread and turn, filters duplicate items, and
returns no text for failed or interrupted turns. Test text is never run as a
command, used to grant approvals, or posted to Matrix. The sample is
reproducible data, not a live Dot backend.

## M3: offline unified Matrix ingestion

```sh
cargo test --locked -p ai-core orchestration
cargo run --locked -p ai-core --bin AI-CORE -- orchestration-ingest-check
```

A single normalized JSONL reader handles the existing room reader's
`stream_connected`, `matrix_message`, `timeline_resync`, and
`stream_reconnecting` frames. The synthetic fixture uses a known baseline,
an allowlisted agent roster, and preclassified routing decisions bound to the
same event and verified sender. Free-form room text cannot activate a role.
File events, protocol records, and human messages are excluded from the agent
archive. Each included record is synced before work can be queued.

Reconnection requires an overlapping last-seen event in an oldest-first
bounded snapshot from the same configured room. Old or duplicate IDs do not produce second archive rows or
jobs. A missing anchor, failed catch-up, incomplete stream, exhausted bound, or
archive write failure stops intake instead of treating the stream as healthy.
The offline gate exercises the normal path plus injected failures. It opens
no Matrix stream and starts no reasoning turn.

Before enabling live use, integrate the single verified role reader and room
roster, confirm snapshot ordering and the overlap gate against the actual
homeserver, and cover events arriving between a snapshot and the resumed
subscription. Existing live archive tooling is unchanged. This code does
not prove live reconnect coverage, persistent cross-process deduplication, or
atomic crash recovery across the archive and queue; those gates remain open.

## M4: offline durable delivery and Stop

```sh
cargo run --locked -p ai-core --bin AI-CORE -- orchestration-recovery-check
```

Staging a draft atomically releases its reasoning lease and retains the exact
bounded draft with an immutable delivery operation ID in the private queue
snapshot. Before an adapter can write, the operation is durably marked
ambiguous. Reopening does not release ambiguous work for another send. A
matching confirmed event is terminal and idempotent. Only an authoritative
finding that the post is absent re-enables the same operation; a timeout,
unavailable server, or partial timeline is not evidence of absence. Job keys
remain reserved while associated deliveries are retained. The bounded
delivery ledger rejects more work rather than evicting a receipt silently.

Stop is durable. It closes admission and dispatch, returns running leases
for cancellation, preserves unsent work, and permits reconciliation of
already-started deliveries. The fixture confirms one send with a lost reply,
retries another only after the fake receiver proves absence, and verifies
Stop survives restart. Pending drafts are plaintext inside the private
snapshot only; no real room data is used in this test. Live adapter
reconciliation, cancellation of actual Codex turns, archive/queue crash
atomicity, and end-to-end Matrix no-duplicate evidence remain open.

## M5: offline adaptive concurrency

```sh
cargo run --locked -p ai-core --bin AI-CORE -- orchestration-adaptive-check
```

Rate-limit and resource-pressure feedback pause new claims and decrease the
cap without evicting existing claims. Cooldown honors the supplied retry
delay and a later signal cannot shorten an existing pause. Three successful
observations after cooldown grow the cap by one, up to the configured
ceiling. The floor leaves enough room for configured admin and supervisor
reservations plus shared work. Backwards timestamps are rejected. The
fixture verifies an eight-to-four decrease, a gradual return to eight, and
another pressure-driven decrease; no real rate limits, provider calls, or
machine metrics are used. Live telemetry and policy calibration remain open.

## M6: offline research-roster scale ladder

```sh
cargo run --locked -p ai-core --bin AI-CORE -- orchestration-scale-check
```

The default [research roster](fixtures/orchestration/research-roles.v1.json)
defines admin and three peer batches. The runner validates it, expands
specialties round-robin, and keeps one quarter of the configured synthetic
roles idle. The admin and a separate synthetic supervisor use reserved control
capacity. A different version-one roster can be loaded using
`--roster PATH`; classifications and descriptions are validated data, not
permissions or instructions.

The check exercises 4, 16, 32, 64, 128 and 256 configured mock roles using the
dispatcher, durable scheduler, fake backpressure, and mock completion. Each
stage reports batch counts, assigned and idle roles, peak simultaneous
claims, completions, mock queue wait and elapsed time, and explicit counts of
live reasoning turns and Matrix accounts (both zero). The mock measurement
does not establish a live capacity, network throughput, or reasoning speed.
M6's live staging is pending. Jordan runs the M7 soak separately; no M7 or M8
execution was performed.
