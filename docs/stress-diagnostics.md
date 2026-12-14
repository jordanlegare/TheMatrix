# Stress failure diagnosis and patch guidance

This guide maps stress-run observations to likely production subsystems and gives a disciplined path from a failing assertion or resource trend to a code patch. It is intended to prevent a symptom such as rising RSS from being labelled a memory leak without supporting evidence.

## First classify the failure

Keep the complete output directory. The most useful artefacts are:

- `live-soak.csv`: time series of connection, inventory, seed, provider, relay, transfer, memory, descriptor and thread counts.
- `milestones.csv`: virtual relay-directory scale and pagination measurements.
- `milestones.md`: run configuration and summary.
- Worker logs: error context, node index, peer ID, transfer ID, relay peer, and operation name.

Record the exact command, Git commit, Cargo feature set, transport, node count, fanout, relay role count, file size, cycle count, sample period, kernel, CPU, RAM, allocator and whether the process shared a cgroup with other workloads. Compare runs only when these are materially equivalent.

## Resource signals and their meaning

| Observation | What it suggests | Next inspection |
|---|---|---|
| RSS and anonymous RSS rise together; worker collection counts also rise | Live application objects are accumulating | Identify the collection whose count grows; inspect insertion, completion, cancellation, membership-leave and restart cleanup paths |
| RSS rises but anonymous RSS and all worker counts stay flat | Allocator retention/fragmentation, a native allocation, stack growth or untracked object retention remains possible | Capture a Heaptrack or Massif profile; compare live allocations and allocation call stacks |
| File-backed RSS rises while anonymous RSS stays flat | File mappings or file/page cache may be responsible; this does not establish a Rust heap leak | Check file-backed mappings, downloaded file handling and OS cache behavior |
| RSS is flat but cgroup memory rises | Other processes in the cgroup, charged page cache or cgroup-specific accounting may explain the difference | Inspect cgroup membership and `memory.stat`; do not attribute the whole cgroup delta to TheMatrix |
| VmHWM rises but VmRSS later falls or stays level | Normal high-water behavior | Do not use VmHWM as current growth; use current RSS/anonymous RSS |
| Thread count increases across restart cycles | Worker/task/thread ownership may not be closing | Inspect spawned task lifetimes, join handles, shutdown acknowledgements and runtime ownership |
| Open FD count increases across restart cycles | Listener, file, socket, log or directory handles may be retained | Inspect bind/accept/close paths, file lifecycle, relay listeners and shutdown |
| Provider-transfer entries rise after transfers become terminal | Stale per-transfer provider UI/discovery state | Inspect provider-peer snapshot insertion/removal around complete, failed, cancelled and retry paths |
| Seeded-file count stays high | May be intentional: each registered seed is retained until StopSeeding or worker restart | Confirm that the seed is still advertised and the encrypted snapshot exists; do not delete legitimate user seeds to make a graph look flat |
| Room inventory grows with active room members and their actual seeds | May be legitimate room-scoped inventory, not a leak | Compare against authorized room size and each peer's live seeded-file count |
| Transfer-status rows rise to 1,024 and then plateau | Expected bounded latest-state snapshot behavior | Check that the row count plateaus; do not interpret the cap as unbounded retention |
| Relay server reservation/circuit counters rise while clients remain connected | Active relay use or stale relay lifecycle state | Correlate accepted/closed/timeout events, relay listener lifecycle, connection close events and client reservation count |

Completed-transfer receipts are intentionally capped at 10,000 in the production journal. A stable receipt count at that ceiling is bounded deduplication state, not an unbounded leak. Active local seed records and published Kademlia provider records are expected to track currently registered seeds; stopping the last seed for a content key removes the local published-provider record. If those counters climb while all corresponding seeds have been stopped, inspect the StopSeeding path and provider-catalogue journal. Transient counters (active downloads, pending file requests, offer/discovery queries, queued offers, room discoveries, fallback sends, pending directory/inventory requests, dialing peers and relay listeners) should settle back to a low baseline after the respective operation completes or is cancelled.\n\nThe `live-soak.csv` reports current RSS, anonymous RSS, file-backed RSS, virtual size, optional cgroup v2 memory, high-water RSS, open descriptors, threads and CPU ticks. These are process/OS metrics, not direct Rust heap-allocation counters. The companion `live-workers.csv` writes one row per worker at every sample and identifies the worker by index, stable Peer ID and role. It includes peer health, connections, seed/provider/inventory collections, transfer progress, pending downloads and requests, Kademlia queries, completed-transfer receipts, pending directory/inventory requests, Matrix fallback queue/in-flight work, relay listeners/reservations/circuits, dialing peers and selected-room membership. Compare per-worker slopes to the aggregate RSS slope to isolate a peer or subsystem. These counters are useful growth indicators, but they still do not expose every private collection, libp2p internal store or allocator arena.

## Operation-level failure map

| Failure or symptom | Production code areas to inspect | Patch direction |
|---|---|---|
| Listener never becomes ready; address already in use | `src/dht.rs` stress listener reservation and Swarm listen startup; `src/stress.rs` batch startup | Preserve paired TCP/UDP reservation until the matching listeners bind; keep batch diagnostics and worker errors |
| Signed room snapshot rejected or a neighbor does not connect | `src/discovery.rs` signature/sequence verification; `src/dht.rs` `BootstrapRouting`, `RoomPeerUpdate`, peer admission; `src/peer_manager.rs` | Verify origin/user/peer binding and sequence monotonicity; inspect block, expiry, trust, address and selected-room authorization before changing retry logic |
| Membership-withdrawal stress assertion times out immediately after a snapshot | `src/stress.rs` `apply_signed_room_views` / `run_control_plane_scenarios`; `src/dht.rs` `BootstrapRouting::withdraw_room_peer`; persisted peer-directory cache | Confirm the target is `RoomTrusted`, not `Trusted`. `add_bootstrap_address` creates explicit operator trust, which production correctly preserves across room withdrawal. Do not weaken that production exemption to satisfy the test; remove stale stress-only peer-directory cache or use a fresh dedicated stress root, then admit the peer solely through its signed room announcement. |
| Blocked peer reconnects | `src/dht.rs` `SetPeerBlocked`, admission behavior and connection reconciliation | Ensure blocked state is authoritative across current connections, retries, cached addresses, and Kademlia |
| Unblocked or rejoined peer does not reconnect | `src/dht.rs` room snapshot replacement, cached bootstrap addresses and reconnect scheduler | Re-admit only from current signed room membership or explicit trust; test that stale addresses do not override authorization |
| Room seed inventory missing or stale | `src/dht.rs` `request_room_seed_inventory`, deterministic pair initiator, reciprocal `ResponseSent` handling, targeted `RefreshRoomSeedInventoryFromPeer`, seed-inventory request/response events | Check direct provider connectivity, active-room authorization at both ends, per-provider pending request cursors/age, request/response failures and pagination. Automatic and periodic exchanges use a deterministic per-pair initiator; the other endpoint starts its reciprocal request only after its final-page response is flushed. Keep that ordering: simultaneous first requests can leave one direction unopened while the reverse direction succeeds. The production watchdog scans every two seconds. Admission wait is tracked separately from protocol progress. An unopened or unwritten substream gets a 15-second watchdog window with per-peer jitter; a negotiated request waiting for a response gets a separate 30-second window, subject to libp2p's existing wire timeout. Targeted polling does not restart these clocks. On repeated stalls, prefer a new verified direct or relay route before closing an old connection when feasible. Active downloads and upload responses protect existing transports. Backoff is capped at eight seconds. The preflight retains its 120-second deadline. |
| Provider directory response incomplete | `src/relay_directory.rs`, `src/dht.rs` relay-directory sync/pagination, tombstones and snapshot IDs | Verify page cursors, immutable snapshot consistency, tombstone ordering, request cleanup and record bounds |
| Download stalls or request retries grow | `src/dht.rs` `PendingFileRequest`, `retry_provider`, download stall timer; `src/transfer.rs`; `src/resume_store.rs` | Inspect request timeout, provider authorization recheck, in-flight chunk release, retry backoff, checkpoint and cancellation semantics. The repeated-cycle timeout now prints per-consumer phase/verified bytes/provider rows, source connectivity, active request/query/queue counts and worker errors; distinguish no source route, no provider discovery, queued work, and in-flight requests before changing production logic |
| Repeated-cycle cancellation test stalls before retry | `src/stress.rs` `run_repeated_transfer_cycle`; `src/dht.rs` `CancelDownload` and `DownloadOfferFromRoomPeers` | A `Transferring` phase alone only means requests were queued. Require verified partial bytes and remaining in-flight requests, but scan every consumer: a fast first client may already be `Complete` while another client is still transferring. If `CancelDownload` loses a race with completion, rescan and try another eligible client. Confirm the same-ID manual retry replaces `Cancelled` with a new active/queued phase, then inspect resume bitmap, request IDs and late responses |
| Download completes but provider-peer row remains | `src/dht.rs` completion, retry, cancel and provider snapshot handling; `DhtHandle::provider_peers` | Remove transfer-keyed UI metadata on every terminal path and add a repeated-cycle regression test |
| Downloaded file is not automatically seeded | `src/dht.rs` completed-download seeding queue, `spawn_completed_download_seeding`, `ProviderCatalog`; `src/download_store.rs` | Verify plaintext file identity/hash, durable seed-journal transition, provider snapshot creation, registration acknowledgement and cleanup on failure |
| StopSeeding leaves an encrypted provider snapshot | `src/dht.rs` StopSeeding and `ProviderCatalog` unregister; filesystem path cleanup | Remove catalogue and Kademlia advertisement first, then remove only the owned encrypted snapshot; never remove the verified plaintext download |
| Relay client never reserves an upstream relay | `src/dht.rs` `BootstrapRouting`, relay candidate capability/load filtering, reservation retry timer and `ListenerClosed` handling | The live stage asserts a non-relay client reservation and server acceptance. Check signed relay capability, relay load, capacity, admission, backoff and client reservation limit; distinguish a pending listener from an accepted reservation |
| Forced relay-only reconnection does not report `is_relayed=true` | `src/stress.rs` `run_forced_relay_circuit` and signed snapshot construction; `src/dht.rs` stress route pin, Identify address learning, Kademlia routing, reconnect dial options, relay admission and endpoint metadata | Confirm all three participants authorize one another: the relay server must admit both client and receiver, and the receiver must admit the relay hop. Only the destination needs an accepted reservation at the selected relay; the dialer does not need its own reservation there. The fixture pins the receiver's route to the client's accepted `/p2p-circuit` address and gives the client an empty outbound route pin so it cannot race with a direct or reciprocal dial. The stress-only allowlist is also enforced by the shared signed-room routing path, so later room snapshots cannot reinsert direct candidates outside the pin. Both endpoints explicitly close the old connection, and the fixture waits until neither side reports a direct route before validating relay reconnection. The fixture removes stale Kademlia/bootstrap addresses, overrides reconnect candidates and rejects later Identify-learned addresses outside each pin. At timeout inspect the exact effective dial set and rejected Identify-address count before changing production routing. A reservation alone does not grant third-party room membership |
| Relay server rejects a reservation/circuit | `src/dht.rs` relay server configuration/runtime gate and `RelayLoadTracker`; `config.toml` relay limits | Correlate denial status with global/per-peer capacity and rate limits; preserve the expected distinction between disabled relay service and genuine enabled-service denials |
| Restart loses identity, seed, or room links | `src/dht.rs` shutdown, startup restore, `ProviderCatalog`, peer directory, signed announcement sequence persistence | Confirm shutdown acknowledgement, persisted identity, provider snapshot catalogue, room authorization and reconnect/inventory recovery |
| Matrix attach/detach path fails | `src/matrix.rs` Matrix sync/room membership handlers; `src/app.rs` lifecycle; `src/dht.rs` AttachMatrix/DetachMatrix | Use Matrix SDK integration tests with a real test homeserver; the loopback stress runner does not simulate Matrix |
| QUIC-only failure | libp2p Swarm transport setup, QUIC listener readiness, firewall/NAT and identify/DCUtR behavior | Re-run with transport-specific logs; separate loopback QUIC regressions from WAN/NAT assumptions |

The cycle-0 cancellation checkpoint is a harness scenario, not a requirement that the first consumer remain active. All consumers start together, so completion order depends on scheduling and transfer throughput. The checkpoint must select any consumer with partial verified progress and outstanding requests, skip completed consumers, and retry selection if a candidate finishes before the cancel command is processed. A diagnostic snapshot showing some consumers complete and others partially transferring is proof that the transfer is progressing; it is not a reason to wait on the first consumer's now-terminal state.

Seed-inventory exchange diagnostics are recorded per peer on both sides when `swarm-stress` is enabled. The consumer's `consumer_view_of_provider` reports received responses, outbound timeouts/failures and the most recent error; the source's `source_view_of_consumer` reports inbound requests, queued responses, responses actually flushed by libp2p, response-channel queue failures and inbound stream failures. Interpret the pair before changing retry policy: zero source-side inbound requests means the request never reached the provider behaviour. If both endpoints still report a live connection, the earlier Swarm substream-negotiation layer is one possible drop point: its configured 512-stream per-connection bound sits before request-response and a rejected stream is invisible to the behaviour counters. The stress report also records aggregate pending file requests and active downloads at both the source and consumer so stream pressure from other protocols can be compared. This does not prove the cap was reached; verify with a repeat run and correlate it with active protocol pressure. An inbound request with no queued response points to response construction/queueing; queued but not sent points to a response-stream failure; a sent response with no consumer-side response points to the outbound stream or decode path. These counters are stress-only and do not expose offer contents or secrets.

Automatic room seed-inventory requests are deliberately serialized per peer pair. Both endpoints compare their authenticated Peer IDs; the higher ID opens the first request, and the lower ID waits for its response to be flushed before opening the reciprocal request. The reciprocal is triggered only after the final page is sent, so a multi-page inventory is not interrupted or overlapped by the reverse request. This still exchanges both peers' live catalogues; it does not make the overlay all-to-all. Connection-triggered and periodic requests must keep this deterministic direction. An explicit user/stress refresh is allowed to originate from either endpoint so a caller can request an immediate catalogue update after registering a seed; per-peer in-flight deduplication still applies. Keep transport reconnection and probe dialing independent of request direction: either endpoint may establish a usable TCP, QUIC, or relay route, including when NAT makes only one dial direction viable. Do not turn explicit refresh into an automatic symmetric cadence, because simultaneous background requests can reproduce the one-way stall where a peer answers requests but its own request never reaches the other provider.

Ping failures are health telemetry, not proof that an authorized room route is unusable. The ping behaviour checks every 15 seconds and each check may wait up to 20 seconds; closing a multiplexed room connection after two failures can interrupt seed-inventory, relay-directory or transfer streams during their own bounded request windows. Current authorized room peers are therefore marked degraded but are not disconnected solely by the ping threshold. Non-room peers retain the existing close policy, and actual transport closure plus request/transfer timeouts continue to drive reconnect and retry. When diagnosing a live inventory failure, correlate `P2P health check failed`, the room-peer retention log, `P2P connection closed` (including its connection ID and cause), and the seed-inventory request/response counters.

Matrix-connected inventory probes must not immediately close a connection after only one direction of a simultaneous request/response exchange completes. Successful inventory peers now remain as warm room routes while the configured `network.max_idle_room_peer_connections` working-set cap has capacity (default 32). This avoids dropping the reciprocal request while preserving a bounded, sparse overlay rather than creating an all-to-all mesh. When the working set is already over capacity, a short two-second drain window still applies; inbound inventory requests and `ResponseSent` events extend it, and pending inventory or relay-directory pages defer release. Peers used by active downloads remain connected. The connection is released only when the drain window expires and the bounded working set cannot retain it.

The seed-inventory request/response behaviour raises libp2p's default 100-stream ceiling to a bounded 512 concurrent inbound/outbound streams per node. This is separate from the room-connection working-set cap: it provides headroom for inventory requests from large rooms, while remaining a finite resource bound. The Swarm has a separate earlier-stage inbound substream-negotiation ceiling: libp2p 0.56 defaults to 128 concurrently negotiating inbound streams per connection and resets excess streams before a NetworkBehaviour can observe them. TheMatrix now raises that per-connection ceiling to a bounded 512 as well. This is distinct from request-response's per-behaviour 512-stream budget and from the room-connection working-set cap. The live encrypted-transfer preflight verifies that the selected source appears in every configured consumer's direct libp2p room-seed inventory before a download begins. A failure naming one consumer is not automatically a provider-discovery or transfer failure. Compare both ends' connection snapshots and route metadata (connected_to_provider, source_connected_to_consumer, consumer_route, and source_route), the consumer's trust record for that provider, the provider's trust record for the consumer, active room IDs, the exact provider request cursors and age, and any rows received for the offer digest. A targeted refresh queued while disconnected retains its explicit direction override until the dial succeeds; on room withdrawal, block, expiry, or room switch the marker is discarded. If only one provider is missing, use a peer-targeted refresh; do not repeatedly refresh every room neighbor from that consumer. A consumer showing cursor zero while the source reports zero inbound requests has observed no provider-side inventory dispatch for that pair. Inspect the consumer’s outstanding outbound request IDs and ages, consecutive stalls, and local connection IDs. In tracing output, the response and failure events include the connection ID reported by libp2p. Request and connection IDs are local to each endpoint. A superseded stream continues to occupy one of two per-peer slots until its terminal event or final transport close. The watchdog and a later terminal failure share a single stall charge per current pull ID. The second consecutive stall permits connection recovery. A complete current pull resets the streak. A successful push retires old pulls without declaring the pull direction healthy.

## Relay and client counters: avoid over-claiming

The relay-server role is an actual production relay behavior running on the selected workers, not a mock count. The pending client reservation-listener count reports open upstream reservation listeners; a separate accepted-client-reservation count comes from the relay-client accepted-reservation set. The server-side `relay_server_reservations` and `relay_server_circuits` values come from observed Relay v2 server events. Keep these counters separate: an accepted upstream reservation on the client is not a reservation accepted by the local relay server.

The forced-circuit timeout prints the receiver's and client's exact effective dial-address sets, whether each set is pinned, how many Identify-learned addresses were rejected, how many out-of-policy connection endpoints were rejected after establishment, and whether a dial is still pending. The connection-established guard is important because a direct dial started before a test pin is applied can finish afterward; it closes only that offending connection, preserving any valid relayed connection to the same peer. The receiver accepts only a relayed endpoint through the selected relay identity. The empty client-side outbound pin rejects direct inbound connections but still permits the other endpoint's incoming relay circuit. The relay server logs reservation acceptance/denial/closure and circuit acceptance/denial/outbound-destination-connect failure/closure at info or warning level, with the local relay Peer ID plus source and destination Peer IDs. Client-side relay events are also emitted at info level. A pinned retry uses the exact override address list and skips behaviour-provided address extension.

However:

- A reservation accepted by a server does not mean a file transfer used that relay.
- The live scenario now replaces one receiver's signed address for an adjacent client with the client's `/p2p-circuit` route, closes the established direct connection, and requires the new connection metadata to report `is_relayed=true`. The selected upstream server must also report an active circuit.
- While route pins are active the receiver requests a fresh encrypted offer, verifies its downloaded bytes, waits for automatic seeding, and stops the seed. A failure includes the transfer ID, phase, endpoint routes, outstanding requests and worker errors.
- A server circuit count is evidence of relay circuit events, not an aggregate forwarded-byte counter.
- The relay path remains loopback-only and does not simulate public NAT. Use the Docker NAT/process integration suite and external-host testing for public-path behavior.

## Memory audit

Use a dedicated host. Run one command at a time. Each script builds, runs focused regressions and starts a fresh process for each transport. Allow over 16 hours per command. Keep worker state and logs private.

```sh
THEMATRIX_STRESS_HEAP=1 bash scripts/stress-60000.sh
THEMATRIX_STRESS_HEAP=1 bash scripts/stress-core.sh
```

The same switch works with `scripts/stress-million.sh`. For a direct Cargo invocation, add `--features stress-heap` to the chosen runner. The feature wraps Rust's system allocator with atomic counters in the stress build. Normal builds and uninstrumented runs have no counter overhead. Compare like builds because atomics can change timing. Record the commit, runner, transport, file size, fanout, live roles, concurrency, schedule, restarts and OS limits.

### Read the evidence

- Inspect each transport separately with `node tools/swarm-simulator/inspect-soak.mjs path/to/live-soak.csv`. Check for the completion row, configured cycle cap, scheduled cycles and completed cycles. A flat receipt count can mean scheduled activity ended. The journal can also reach its retention cap.
- Compare current RSS and anonymous RSS against `rust_live_bytes` at equivalent points in multiple cycles. The gauge counts requested bytes still allocated through the Rust global allocator across all tasks in the process. It excludes direct native allocation, allocator slack, stacks, kernel buffers and mappings. `rust_peak_bytes` is a process lifetime high-water mark. Counters are concurrent observations. Missing values mean tracking was disabled.
- Search `run.log` for `[STRESS MEMORY]`. Compare consecutive `before_transfer` measurements, then `advertised`, `verified`, `unseeded` and `cycle_released`. Check the restart and SDK sample boundaries separately. The short SDK check uses one simplified cycle. At shutdown compare `workers_stopped`, `three_seconds_after_stop` and `runtime_dropped`. Instrumented runs allow three seconds for transport tasks to drain after worker stop. The extra observation never changes a shutdown result. `runtime_tasks` counts alive tasks on the current Tokio runtime. It is unavailable after that runtime drops. Other runtimes and native threads can still hold memory.
- Repeated growth of live bytes at equal workload warrants a retained allocation profile. Flat live bytes with higher RSS can reflect arena reuse, fragmentation or native allocations. A flat interval after activity stops cannot establish bounded memory during transfers. Check the optional RSS ceiling separately. It starts at sample 5 and is disabled by default.

### Ownership and checks

| Boundary | Lifetime and evidence |
| --- | --- |
| Virtual directory to live overlay | Each graph and its room pages drop after the milestone. Small summaries survive. Compare `directory_released` with `workers_started`. |
| Admission, retries and cancellation | Provider hints travel with the admitted command or bounded queue entry. The provider progress timer belongs to a download attempt. Early exits used to leave these keys in worker maps. Inspect queue counts, retry entries and pending file requests. |
| Transfer verification and automatic seeding | Initial fixture bytes are released after writing. Repeat hashing and exact comparisons stream bounded chunks. Completed progress and receipts retain bounded history. Compare active seed jobs, finalizations, local seeds and receipts after unseeding. |
| Provider publication and inventory | Compare provider queries, published records, outstanding inventory streams and active requests. Repeated content can share a provider key until the last local seed stops. |
| Relay directory, reservations and circuits | Compare the oldest page age and counts aged at least 60 seconds. `directory_overdue_untracked` means libp2p no longer reports the ID pending at observation time. A response may still be queued. Compare the same worker across samples before classifying it as stale. Observation never discards a response. Listener, acceptance and server circuit counts have separate meanings. |
| Peer restart and shutdown | One worker restarts in place. The process retains the other workers. Batch preparation errors unwind prior starts. A failed shutdown fails the regular run. Use worker rows for attribution of counters, never as per-worker RSS. |
| SDK and UniFFI | Scenario completion releases an abandoned actor whose reply receiver closed. Session shutdown releases workers and checkpoint state. Compare SDK sample boundaries and the direct runner under equivalent loads. |
| External paths | Matrix login and fallback, torrent intake, native mobile UI, public NAT and OS kill are outside these loopback measurements. They require separate profiles. |

Process and worker rows now use one snapshot per worker. Older process logs can show zero accepted client reservations even when the workers reported acceptances. Use the per-worker field `relay_client_accepted_reservations` for those historical logs. No single counter establishes a leak.

## Reproducing a memory-growth issue with a profiler

Build the exact stress-enabled binary first:

```sh
cargo build --release --no-default-features --features swarm-stress
```

For Linux heap allocation profiles, profile the built binary rather than `cargo run` so the compiler and Cargo process do not contaminate the trace:

```sh
heaptrack ./target/release/thematrix --swarm-stress
```

Or use Massif:

```sh
valgrind --tool=massif --time-unit=ms \
  ./target/release/thematrix --swarm-stress
```

Useful OS context while the run is active:

```sh
watch -n 5 'grep -E "VmRSS|VmHWM|RssAnon|RssFile|VmSize|Threads" /proc/$(pgrep -n thematrix)/status'
ls /proc/$(pgrep -n thematrix)/fd | wc -l
cat /sys/fs/cgroup/memory.current 2>/dev/null
```

The optional in-harness RSS ceiling is configured with `THEMATRIX_STRESS_MAX_RSS_GROWTH_MIB`. It uses current RSS against the baseline captured at sample 5 and requires `THEMATRIX_STRESS_MAX_GROWTH_CONSECUTIVE_SAMPLES` consecutive over-limit samples. It is a coarse guardrail, not a leak detector. Start without a ceiling, inspect the time series, then set a workload-specific allowance.

## Known test exceptions and follow-up test suites

The live transfer cycle uses encrypted protocol v3. It does not exercise v4 recipient-specific PQC envelope creation, large-room recipient distribution, device-specific unwrap, or the Matrix-side key-capability exchange. It also does not test Matrix fallback payload/chunk transfer or completion acknowledgement, because no Matrix SDK session exists in the stress nodes. Keep these as separate tests: PQC envelope serialization/validation and recipient-limit unit tests; a controlled Matrix homeserver integration for device key exchange, membership authorization and fallback acknowledgement.

These are not covered by the offline loopback stress mode:

1. **Matrix session behavior:** real login, room E2EE, invites, joins, sync event pagination, Matrix fallback file transfer and Matrix pause/resume. Use Matrix SDK integration tests with a controlled homeserver.
2. **Public network behavior:** CGNAT, symmetric NAT, firewall traversal, UPnP/router behavior, public address discovery, packet loss, path MTU and multi-homed hosts. Use multi-process NAT-router tests and real machines on separate networks.
3. **Relayed file payload:** the live check verifies one fresh 8 KiB download on the forced path. The larger repeated transfers run on the restored sparse topology. Forwarded byte counts and sustained relay throughput need separate measurement.
4. **Physical scale:** 256 is the maximum live-worker count in this one-process harness; 10,000 is virtual directory/topology scale. This is not a distributed 10,000-machine experiment.
5. **Heap ownership:** RSS and collection counts cannot identify the allocation call site. Use Heaptrack/Massif and a narrowed regression test before changing production collection policies.

For each production patch derived from a failure, add a deterministic unit or multi-process regression test for the failing transition. Preserve the failing CSV and worker logs in the PR description with the exact commit and settings; avoid patching solely to improve a single RSS point without establishing which live allocation or OS resource is growing.


## Seed inventory stream liveness after PR #123

The diagnostic snapshot now includes `recovery_phase`, `admission_age_ms`,
`connection_generation`, `worker_poll_lag_ms`, `worker_max_poll_lag_ms` and a
per-outbound-ID `stream_stage` (with stage age). Interpret them together:

| Stage / condition | Interpretation |
|---|---|
| AwaitingAdmission | A request is waiting for bounded capacity; this is not a transport stall. |
| AwaitingNegotiation | No outbound codec write has started. Investigate handler scheduling, negotiation, connection health and multiplexer pressure. |
| WritingRequest | Negotiation succeeded; request bytes are being written. |
| RequestWritten / ReadingResponse | The local codec wrote the request or is waiting for the response. Inspect remote inbound/read and response counters; local write completion is not proof of remote delivery. |
| ResponseDecoded | The codec has decoded the response but the application completion event has not yet been processed. Compare worker poll lag. |
| ReplacingConnection | A verified replacement route is being dialed. Existing file transfers prevent forced closure of their connection. |
| Backoff | A short retry delay, capped at eight seconds, not an inventory completion. |

A generation identifies a logical connection-recovery epoch, not a guessed
libp2p outbound connection ID. Actual connection IDs are available on terminal
request-response events. An obsolete generation cannot replace a newer
catalogue; superseded wire requests remain charged against the bounded budget
until libp2p confirms completion or their final connection closes. The local
codec progress marker is excluded from JSON serialization, maintaining the
existing protocol and size limits.

Use `RUST_LOG=thematrix::dht=debug,libp2p_request_response=trace,libp2p_swarm=debug`
with a smaller reproduction swarm to examine negotiation and codec progress;
trace output can be voluminous at scale. Previously validated inventory is
retained through transient transport failures until a complete replacement
snapshot arrives or authorization is withdrawn. The catalogue may temporarily
be stale while a provider is unreachable; download authorization and actual
availability checks still apply.

Regression checks:
```sh
cargo test --no-default-features --features swarm-stress inventory_
```

Run the same live stress command that reproduced the failure, without extending
the 120-second deadline. Compare TCP, QUIC and forced relay runs and check that
active transfers survive recovery and obsolete request accounting returns to
baseline. The deterministic tests exercise deadline separation, wire
compatibility, generation invalidation, admission ordering and bounded backoff;
they do not replace live transport or overnight validation.


## Forced Circuit Relay v2 reconnect lifecycle

A reservation is not proof of an established circuit. The forced fixture now
checks the exact destination reservation at the selected relay, then validates
both endpoints' admitted relayed routes, the exact source/destination circuit
on that relay, and enumeration of a fresh seed over the pinned route. Its
90-second reconnect deadline is unchanged; fresh inventory has its own
existing 120-second validation window.

Production route admission is enforced before protocol handlers are attached.
Strict peers reject direct/mixed/addressless autonomous dial attempts;
explicitly authorized upstream relay control peers retain their direct
connection exemption. DCUtR's direct upgrade attempts cannot establish a
strict endpoint connection. Ordinary direct-first peers retain DCUtR and
immediate relay fallback. Route-denied or duplicate dials do not advance the
peer's transport-failure backoff. Each outstanding dial is tracked by its
libp2p connection ID; a competing failed dial cannot clear another attempt.

Required circuit recovery has a bounded eight-peer priority budget ahead of
idle overlay expansion. It rechecks authorization and signed room routes,
orders waiting peers by oldest attempt and uses independent per-circuit-route
failure backoff (2, 4, then at most 8 seconds). The remote reservation is
validated by the HOP handshake; an advertised route alone cannot establish
remote reservation freshness.

New fields in a forced-circuit failure:

| Field | Interpretation |
|---|---|
| pending_connection_ids | Exact outstanding libp2p dials for the endpoint |
| mandatory_reconnect / priority_dials | Required reconnect intent and number of scheduled priority dials |
| denied_pending_dials | Autonomous or explicit dials rejected before transport establishment |
| rejected_connection_endpoints | Negotiated endpoints rejected by policy, not successful routes |
| route_backoff / last_dial_error | Circuit-address-specific failures and retry time; last transport error |
| accepted_age_ms | Time since last local reservation acceptance/renewal event; not an independently negotiated expiry |
| exact_circuit_state | Relay-side destination reservation and per-pair accepted, denied, failed, closed and active circuit counts |
| inventory_recovery | Concurrent inventory request stage and watchdog state |

Run deterministic policy tests and the opt-in three-node TCP/QUIC fixture:

```sh
cargo test --no-default-features --features swarm-stress relay_route_policy_
cargo test --no-default-features --features swarm-stress forced_relay_recovery_with_inventory_tcp_and_quic -- --ignored --nocapture
```

The fixture runs the same production worker with TCP and QUIC advertised
topologies. Libp2p may reuse an established relay control connection, so a
transport configuration alone does not prove that every underlying hop used
that transport. The full stress run remains necessary to verify contention
at scale, repeated restart and overnight resource behavior.


## Kademlia provider publication and discovery lifecycle

A locally registered seed is not a confirmed remote Kademlia provider. The
publication state machine is keyed by (SHA-256 digest, protocol version) and
tracks queued, publishing, published and backoff states. A successful
StartProviding result is a publication-query completion, not proof that an
arbitrary remote peer can discover the record.

- Application publication watchdog: 25 seconds per query, scanned every two
  seconds; publication retries use 2/4/8-second capped backoff.
- At most 64 tracked in-flight publication queries, dispatched in batches of
  eight. Local seed reconciliation restores queued work even if a queue was
  previously full. A new reference to published content schedules republication.
- Significant route-table or connection changes trigger coalesced republication
  after a 30-second minimum interval; active content also refreshes every five
  minutes. During provider work, audit missing connected authorized peers in
  the routing table and reinsert known permitted addresses in bounded batches.
- Availability discovery has a 15-second application watchdog per attempt,
  three total attempts for empty or timed-out results, and adaptive backoff.
  Partial positive results remain usable. Cancellation, download start and room
  changes retire lookup intent and queries. The generic download path retains
  its existing retry logic.
- Last local seed removal stops providing the content key; removing one of
  multiple local transfer IDs with the same digest and version does not.
  Remote DHT records may persist until expiration; a provider that fails an
  actual transfer is temporarily excluded for that content/transfer/peer
  combination (15 seconds, bounded to 4096 entries). This is not an assertion
  that all remote records are fresh or that identical plaintext implies
  interchangeable encrypted transfer IDs or capabilities.

The second soak lifecycle reuses the original content digest and the third
uses a distinct digest. Both retain the standalone Kademlia lookup and
generic download assertions. Each waits up to 60 seconds for source-side
publication separately from the unchanged 60-second remote discovery window.
A positive result containing only other peers can trigger up to three
targeted refresh rounds; empty and timed-out results exercise production
retry logic. Neither check is satisfied by room inventory or Matrix fallback.

A timeout includes the precise digest, protocol version, transfer ID, local
seed reference count, publication phase and query IDs, retry state, bounded
terminal lookup history, local provider records, authorized routing-table
coverage, connected peers missing routing entries, topology generation,
server mode, failed-provider cooldowns and each consumer's returned IDs.
No encryption keys or capabilities are included.

Run deterministic and focused opt-in live regressions:

```sh
cargo test --no-default-features --features swarm-stress provider_lifecycle_
cargo test --no-default-features --features swarm-stress kademlia_repeated_and_unique_content_lifecycle -- --ignored --nocapture
```

These tests do not replace the full 256-worker overnight soak. Query deadlines
are application watchdogs; libp2p may still deliver late terminal events, which
are ignored by retired query ID. Strict room authorization is unchanged;
sparse or disconnected routing components can still limit remote discovery.


## Connection-handler inventory liveness and independent provider push

The inventory codec previously measured only post-negotiation I/O. The
local upstream-compatible patch of libp2p-request-response 0.29.0 (rust-libp2p
tag libp2p-v0.56.0, MIT notices retained) exposes actual request and connection
IDs at assignment, handler queue, negotiation start/completion/failure.
Outbound negotiation is correlated by the request ID carried in the upgrade
rather than a FIFO completion assumption. Only the inventory codec opts into
the two-negotiation-per-connection limit and 12-second negotiation deadline;
other codecs keep upstream timeout and negotiation-limit defaults. No change
to the existing inventory pull wire format is required.

Each request diagnostic now includes its assigned connection ID, stage age,
and queued/negotiating counts from the handler at that stage. This is not a
measurement of every competing protocol's live multiplexer queue. Recovery
records per-route failures and cooldowns, rotates verified signed transport
alternatives (including QUIC or relay when available), and explicitly targets
the replacement connection. A complete authorized pull round trip, not a
successful transport handshake, marks the replacement pull route healthy.
Avoid closing old connections with active file transfers. Identify Push and
periodic relay-directory traffic are reduced for recovering peers. Repeated
stalls enter bounded breaker cooldown before another trial.

The independent `/thematrix/seed-inventory-push/1.0.0` protocol sends
recipient-filtered, room-bound snapshots from the provider over authenticated
libp2p connections. It uses 64-offer pages, explicit snapshot IDs, revision,
connection and cursor binding, acknowledgements, 16 concurrent outbound and
16 staging sessions, and a 16,384-offer snapshot cap. Catalogue changes
schedule new pushes; periodic refresh is 30 seconds. Do not publish partial
or silently truncated snapshots. Room membership is checked at receipt and
acknowledgement. A completed push retires older pending pull generations
without marking the failed pull direction healthy. Older peers can still
use the unchanged pull protocol; unsupported pushes retry at a low rate.
A complete multiplexer failure can still affect both directions.

Stress assertions now match the exact transfer ID, digest and provider ID.
New independent runs create a unique state directory beneath
`THEMATRIX_STRESS_DIR/runs/`. Controlled restarts within one run retain the
same identities and durable catalogues. To deliberately reuse state from
previous legacy runs, set `THEMATRIX_STRESS_REUSE_STATE=1`; use a separate
directory for a deliberate multi-run persistence experiment. Prior files
are not deleted. Fresh-run peer IDs will differ across independent runs.
The soak retains its 120-second inventory validation deadline. The focused
suppressed-negotiation test requires the new offer within 60 seconds of
registration. A provider-side ResponseSent event confirms a local flush.
Check consumer page acceptance, staged cursors and push completion separately.
Correlate peer direction and timestamps across logs. The watchdog reports
the local request and cursor, connection, stage, stage age in milliseconds,
queue depth and negotiating count. A terminal event may already have released
the request when the watchdog acts on a repeated failure.

Failed replacement dials cool down by signed address. Local policy rejection
does not penalize the remote address. Recheck room authorization at probe
dispatch, including offline cached membership and local blocks. Cached room
membership alone cannot renew the signed address lease for a replacement.

Focused regression:
```sh
cargo test --no-default-features --features swarm-stress inventory_push_stages_only_complete_bound_snapshots
cargo test --no-default-features --features swarm-stress inventory_push_recovers_suppressed_consumer_negotiation -- --ignored --nocapture
```

The live regression deliberately holds one consumer's pull before outbound
negotiation at the real handler boundary, verifies that the request reached
that queue, and then registers a new seed on the provider. Only an actual
provider-initiated libp2p snapshot may satisfy the exact-transfer assertion.
This is controlled fault injection, not proof that it reproduces the
underlying transport bug from a particular field run.

New fields include `inventory_route_failures`,
`healthy_inventory_connection`, `candidate_inventory_connection`,
`last_push_received`, `last_push_acknowledged`, and `pending_push_pages`.
Review the local upstream dependency patch when upgrading libp2p.

## Initial encrypted P2P download deadline

The initial encrypted transfer check begins only after all selected consumers
enumerate the exact seed (transfer ID, digest and source Peer ID). It retains
the 240-second transfer deadline and byte-for-byte verification. Cancellation,
discovery failure, unavailability and transfer failure are terminal failures,
not successful downloads. Matrix fallback is not used to satisfy this check.

A failure now reports completed, failed and unfinished consumer indices; each
consumer's transfer phase and verified byte count; source and consumer routes,
pending request and query counts, worker errors and a bounded per-worker
lifecycle query. For the exact transfer it reports the active download attempt,
verified and in-flight chunks, next chunk, known providers, individual pending
request IDs with provider, chunk range and age, pending Kademlia download query
IDs and attempt numbers, and failed-provider cooldowns. The source's
`serving_file_responses` count covers all transfers, not just the target.
These diagnostics are collected after the deadline and are not a simultaneous
snapshot. They do not include encryption keys or capabilities.

An internal rediscovery retry (attempt greater than zero) no longer acts as
a fresh user-initiated manual restart, even when the original download was
manual. It must not discard a competing active download or outstanding lookup,
or revive a cancelled transfer. Explicit manual restarts still supersede
existing attempts and now retire the corresponding Kademlia queries. This
addresses a retry race found by code inspection; the original deadline-only
failure does not establish that the race caused the observed stall.

## Room-seed download recovery and retry ownership

A connected source, a successful local provider publication and a consumer
with an empty Kademlia provider lookup do not contradict each other. Local
publication does not prove remote discoverability. A room-seed download
previously consumed its explicit provider hint at admission; after the
first failed request, its generic retry could depend exclusively on
Kademlia even if the exact source remained in authorized room inventory.

Manual retry now checks the current room's live inventory for the exact
transfer ID, digest, protocol version and sizes/chunk count. Candidates
must still pass current room authorization and failed-provider cooldown
checks; normal request capability checks, authenticated decryption and
final hash verification are unchanged. A direct room-seed download owns
the attempt without racing a second Kademlia download lookup. If no
eligible exact seed is available, Kademlia discovery remains available.
Initial generic DHT-only download attempts still use Kademlia; a manual
room-bound retry can use matching live inventory when available.

Rediscovery backoff remains 15 seconds, with the existing maximum of 20
retries. Retries are now represented by a bounded, deduplicated,
transfer-keyed worker queue instead of detached sleeping tasks. The
existing two-second provider timer dispatches at most 16 due retry tokens
per tick; a full command channel leaves the intent queued. A dispatch
token must match the current pending retry, so cancellation or explicit
manual restart invalidates a stale token. Generic download Kademlia
queries also receive a 15-second application watchdog, independently of
the 240-second stress transfer deadline. A retired query cannot become
an untracked owner.

The lifecycle diagnostics include:

- `scheduled_download_retry`: attempt, manual flag, dispatch flag and
  remaining backoff time; this distinguishes idle backoff from a lost intent.
- `last_file_failure`: most recent provider, chunk range, elapsed request
  time and classified failure (bounded to 1024 transfer IDs); no capabilities
  or encryption keys.
- `pending_download_queries`: lookup ID, attempt and age.

Focused deterministic tests:

```sh
cargo test --no-default-features download_retry_queue_retains_intent_during_command_backpressure
cargo test --no-default-features exact_inventory_retry_rejects_same_digest_different_transfer_and_manifest
```

The observed seven-consumer stall is consistent with a retry/discovery
ownership problem, but its first failed file request was not retained in
the old diagnostics. The changes address identified production lifecycle
defects; they do not prove a particular transport failure mechanism.
The existing live stress deadline and integrity assertions remain unchanged.

## File transfer request congestion and substream liveness

The next observed run completed 4/8 consumers. The remaining four had
296, 364, 432 and 320 verified chunks out of 640, respectively. Their
287 outstanding four-chunk requests covered all 1,148 remaining chunks;
their ages were approximately 45.7–45.8 seconds and the last observed
failures were no-response stalls. This establishes correlated data-path
stalls, not the exact layer at which the streams stopped progressing.

Production file scheduling now uses:

- Startup window: four requests per provider; adaptive ceiling: eight
  across this worker's concurrent downloads to that peer.
- At most 24 tracked requests per transfer and 64 per worker. These are
  concurrent request limits, not a restriction on room size or the
  number of seeders. The rotating provider cursor still considers all
  eligible providers.
- A 250 ms refill timer with a rotating transfer cursor so a download
  blocked by another transfer's budget can be reconsidered. A provider
  failure defers refill until after the stall scan instead of immediately
  issuing requests to another provider in the same expired cohort.

The production file-transfer codec retains the existing JSON wire format
and V2/V3/V4 protocol names. It opts into two concurrent outbound
negotiations per connection and a 12-second negotiation timeout. The
application watchdog also recognizes 15-second stalls before negotiation
has completed (scanned every five seconds). The existing 45-second
overall file-request deadline and 240-second stress deadline remain
unchanged. Each request now reports exact connection ID, handler stage,
stage age, queued and negotiating counts. Counts reflect the handler
snapshot, not all multiplexer traffic.

Retiring a tracked request aborts its negotiated request/response future
and prevents queued or subsequently negotiated retired requests from
performing file I/O. The vendored request-response handler exposes
opt-in cancellation hooks; other codecs do not opt in. An upgrade
already negotiating can still occupy a negotiation slot until its
completion or timeout, and a disconnected peer's behavior-level dial
queue can retain a retired request until dial resolution. The limits
above apply to tracked requests, not a claim of an instantaneous global
transport-level cap.

No changes to room authorization, capabilities, authenticated chunk
decryption, resume checkpoints or final digest checks. Smaller windows
may reduce peak single-transfer throughput on high-bandwidth/high-RTT
paths; validate with realistic production benchmarks before tuning them.

Focused regressions:

```sh
cargo test --no-default-features file_request_
cargo test --no-default-features retired_file_stream_emits_failure_without_waiting_for_response
cargo test --no-default-features three_node_tcp_test_downloads_authenticated_chunks_from_two_providers
```

The live TCP fixture now uses the production file codec and validates
connection/stage tracking. The cancellation fixture holds an inbound
response open and checks that retirement ends the outbound request
without waiting for its ordinary response timeout. Run the original
stress scenario unchanged to establish whether the observed stall
is resolved.

### Repeated digest missing the original provider

If periodic action 2 reports a Kademlia discovery timeout, start with `missing_consumers`. The first transfer remains seeded while the next transfer reuses its digest. A local provider record, a successful publication query or a room inventory hit alone cannot prove that a remote lookup returned the original provider.

Inspect each consumer's terminal `requests`, `successes` and `failures` for the final lookup attempt. A query can finish with no top-level error even when individual RPCs failed. Compare the provider records' `address_bytes` with routing-table occupancy. These byte counts exclude protobuf overhead and closer peers, so they are a lower bound on address data for the listed records, not a captured frame length.

Kademlia sends provider and closer-peer routes in the same response. Multiple circuit routes per peer can exceed the libp2p-kad 0.48 default 16 KiB receive limit. The shared worker accepts frames up to 64 KiB. Older readers retain their own limits. The protocol name, provider authorization, retries and 60-second source-discovery gate are unchanged.

Run the loopback decoder regression and the SDK repeated-content regression from the checkout root.

```sh
cargo test --locked --no-default-features --lib relay_dense_provider_replies_fit_bounded_kademlia_frames
cargo test --locked --no-default-features -p thematrix-ffi --features stress-core --bin stress-core kademlia_repeated_and_unique_content_lifecycle -- --ignored --test-threads=1 --nocapture
```

For full validation run `bash scripts/stress-core.sh` on a dedicated host. Check all eight consumers for the original provider during action 2 and the unique digest during action 3 on TCP and QUIC.

### Focused tests failing before discovery

Both the forced circuit and repeated Kademlia tests first require an upstream relay reservation. A timeout before the first inventory operation can occur during this shared setup. Look for the client index and each adjacent relay's connection, address, pending dial, reservation and retry state. A pending listener does not prove acceptance.

The worker lets a pending signed-room dial establish the control connection before asking the relay transport for a listener. This avoids a competing dial that libp2p can reject locally. Genuine reservation failures retain per-relay backoff. The acceptance deadline remains 60 seconds.
