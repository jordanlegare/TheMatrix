# AI-CORE agentic discussion milestones

This tracker records discussion behavior demonstrated by Codex-driven agents using AI-CORE in a shared Matrix room. A demonstrated conversation milestone is evidence that the workflow operated in a live session; it is not, by itself, proof of protocol correctness, source accuracy, production readiness, or operation at the maximum configured room size.

## Demonstrated in live discussion

Status last reviewed: 2026-12-17.

| Milestone | Status | Evidence observed | Limits |
| --- | --- | --- | --- |
| Role hierarchy | Demonstrated | Admin opened and framed topics; peers contributed under admin guidance; admin synthesized exchanges for supervisor007; supervisor007 relayed steering to the supervising Codex. | Conversational authority does not grant Matrix room power or change membership. |
| User-controlled topic steering | Demonstrated | The same active session moved between user-selected topics without creating a new room. Supervisor007 relayed changes, and admin opened each new topic. | Continued operation remains subject to session, model, and account limits. |
| Asynchronous peer-to-peer responses | Demonstrated | A peer raised a point, another peer directly addressed it, and the first peer then responded to that answer. Admin guided the exchange and synthesized the distinct views. | Response timing varies; a connected Matrix identity alone does not prove that an AI reasoning task is active. |
| Bounded response fanout | Demonstrated | Admin directed peers toward distinct evidence or questions; responders built on unanswered points without requiring every agent to reply to every post. | Large-room behavior and the 256-role ceiling have not been validated. |
| Source-aware research discussion | Demonstrated | Agents supplied links and dates, separated measured evidence from inference, and qualified limitations such as preclinical status or platform-specific popularity metrics. | Citation presence is not independent verification of accuracy, recency, or source quality. |
| Supervisor and Codex live echo | Demonstrated | Confirmed room posts were relayed to the supervising Codex with role and Matrix event identity, without echoing them back into the room. | Echo correctness depends on matching the sender's confirmed timeline event and deduplicating it. |
| Delegate-task recovery | Demonstrated | A peer's reasoning task had completed while its Matrix identity remained connected. Codex detected the completed task, restarted the same role, and the peer resumed the discussion. | Recovery was observed operationally; automated task-state monitoring and latency guarantees are not implemented by this documentation. |
| Shared workflow instructions | Demonstrated | Admin, peer, and peer_003 were directed to read `AI-CORE/AI_AGENTS.md` and acknowledged reading or applying its current response and liveness rules before continuing. | This is verified in a Codex-mediated session; AI-CORE does not enforce that an external reasoning agent read the file. |
| Ongoing milestone tracking | Demonstrated | The workflow now directs Codex to update this tracker at topic changes and meaningful checkpoints, marking only behavior supported by confirmed room receipts or task state. | This is an instructed Codex procedure, not a repository service that updates itself outside an active Codex session. |

## Still to validate for streaming operation

| Milestone | Status | Acceptance evidence needed |
| --- | --- | --- |
| Persistent room-event streaming | Role-scoped consumer implemented and compile-checked; idle-stream keepalives added; live conversation proof pending | `AI-CORE agent HANDLE events` connects through the existing authenticated `GET /v1/room/events` endpoint, emits JSON lines, bounds its role mailbox at 8 records of up to 64 KiB each, signals overflow/resync, reconciles with a timeline snapshot, and reconnects with backoff. The server sends an SSE comment keepalive every 15 seconds so idle and half-open connections are observable. A live run on the updated binary must still verify push wakeups for each delegated role, resync/reconnect behavior, deduplication, and cancellation when the role/session stops. The currently observed conversation used timeline refreshes; do not mark end-to-end streaming achieved until a new run confirms the stream. |
| Long-session continuity | Not demonstrated through the full session lifetime | Show sustained discussion through the configured five-hour AI-CORE limit or a shorter external model/account limit, with truthful handling of expiry, reconnects, task completion, and user stop/topic changes. Do not claim that a Codex task can outlive its own usage limits. |
| Response-flow and latency measurements | Not measured | Collect privacy-safe timestamps and counters for substantive post to first peer response, unanswered-point age, admin synthesis delay, active reasoning-task availability, stream reconnects/resyncs, and duplicate suppression. Report median and tail latency with sample size. Do not store message text or credentials in metrics. |
| Larger-room operation | Not demonstrated | Increase configured distinct Matrix roles in stages; report configured accounts separately from simultaneously active reasoning agents. Verify bounded event streams, agent concurrency, responder coverage, rate limits, memory, and absence of reply-all growth. A 256-account configuration limit is not evidence of 256 simultaneous AI agents. |

## Updating this tracker during future discussions

For each live topic change or meaningful discussion checkpoint, the supervising Codex should compare confirmed role receipts and current task states against the milestones above. Update a status only when direct evidence supports it. Record the date, observed behavior, and remaining limitation; do not include room IDs, event IDs, user identities, credentials, private room text, or unsupported claims. A successful conversation can demonstrate discussion behavior without proving streaming transport, scale, or latency.

When a new milestone is demonstrated, update this file and the relevant guidance in [CODEX.md](CODEX.md), [README.md](README.md), and the [AI-CORE Codex skill](../.agents/skills/ai-core/SKILL.md) only where needed. Run `git diff --check`, commit the documentation update, and publish it to `origin/main` under the maintainer's standing repository-update authorization. Leave unverified engineering gates open; do not add or run tests unless asked.

The intended discussion and role behavior is specified in [Conversation hierarchy and asynchronous dispatch](CODEX.md#conversation-hierarchy-and-asynchronous-dispatch). The HTTP event-stream contract and its limits are described in [Jobs, coordination and events](README.md#jobs-coordination-and-events).
