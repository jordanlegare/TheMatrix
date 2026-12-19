# AI-CORE orchestration milestones

This roadmap is separate from [live discussion evidence](DISCUSSION-MILESTONES.md)
and the mobile migration. Implement in order on
`feat/ai-core-event-driven-orchestration`, for one PR against `main`.

| Milestone | Scope | Acceptance gate |
| --- | --- | --- |
| M0 | Offline dispatcher and mock turn backend | Deterministic single-role routing, no live side effects |
| M1 | Durable queue, fairness, and bounded concurrency | 256 queued roles without exceeding the test cap |
| M2 | Codex lifecycle backend | Start, resume, and cancel turns through a supported interface |
| M3 | Unified Matrix event ingestion | Archive and dispatch from one authorized stream |
| M4 | Recovery, deduplication, and cancellation | No lost acknowledged work or duplicate confirmed posts |
| M5 | Adaptive concurrency | Backpressure and rate-limit recovery within configured bounds |
| M6 | Scale validation | Staged configured-role and active-turn measurements |
| M7 | Authorized soak | Five-hour continuity and resource measurements |
| M8 | Production integration | Opt-in config, operator documentation, and CI evidence |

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
M1–M8 remain open.
