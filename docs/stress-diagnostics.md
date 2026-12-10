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
| Room seed inventory missing or stale | `src/dht.rs` `request_room_seed_inventory`, deterministic pair initiator, reciprocal `ResponseSent` handling, targeted `RefreshRoomSeedInventoryFromPeer`, seed-inventory request/response events | Check direct provider connectivity, active-room authorization at both ends, per-provider pending request cursors/age, request/response failures and pagination. Automatic and periodic exchanges use a deterministic per-pair initiator; the other endpoint starts its reciprocal request only after its final-page response is flushed. Keep that ordering: simultaneous first requests can leave one direction unopened while the reverse direction succeeds. A targeted retry supersedes only that provider request when it remains marked in-flight for 35 seconds; recent requests stay deduplicated and requests to other room peers are preserved. The wire request timeout is 30 seconds, with a five-second scheduling margin before a stale request may be superseded. Stress timeout diagnostics report the exact provider request state, endpoint trust, connectivity and received rows for the expected digest |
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

Seed-inventory exchange diagnostics are recorded per peer on both sides when `swarm-stress` is enabled. The consumer's `consumer_view_of_provider` reports received responses, outbound timeouts/failures and the most recent error; the source's `source_view_of_consumer` reports inbound requests, queued responses, responses actually flushed by libp2p, response-channel queue failures and inbound stream failures. Interpret the pair before changing retry policy: zero source-side inbound requests means the request never reached the provider behaviour; an inbound request with no queued response points to response construction/queueing; queued but not sent points to a response-stream failure; a sent response with no consumer-side response points to the outbound stream or decode path. These counters are stress-only and do not expose offer contents or secrets.

Automatic room seed-inventory requests are deliberately serialized per peer pair. Both endpoints compare their authenticated Peer IDs; the higher ID opens the first request, and the lower ID waits for its response to be flushed before opening the reciprocal request. The reciprocal is triggered only after the final page is sent, so a multi-page inventory is not interrupted or overlapped by the reverse request. This still exchanges both peers' live catalogues; it does not make the overlay all-to-all. Connection-triggered and periodic requests must keep this deterministic direction. An explicit user/stress refresh is allowed to originate from either endpoint so a caller can request an immediate catalogue update after registering a seed; per-peer in-flight deduplication still applies. Keep transport reconnection and probe dialing independent of request direction: either endpoint may establish a usable TCP, QUIC, or relay route, including when NAT makes only one dial direction viable. Do not turn explicit refresh into an automatic symmetric cadence, because simultaneous background requests can reproduce the one-way stall where a peer answers requests but its own request never reaches the other provider.

Ping failures are health telemetry, not proof that an authorized room route is unusable. The ping behaviour checks every 15 seconds and each check may wait up to 20 seconds; closing a multiplexed room connection after two failures can interrupt seed-inventory, relay-directory or transfer streams during their own bounded request windows. Current authorized room peers are therefore marked degraded but are not disconnected solely by the ping threshold. Non-room peers retain the existing close policy, and actual transport closure plus request/transfer timeouts continue to drive reconnect and retry. When diagnosing a live inventory failure, correlate `P2P health check failed`, the room-peer retention log, `P2P connection closed` (including its connection ID and cause), and the seed-inventory request/response counters.

Matrix-connected inventory probes must not immediately close a connection after only one direction of a simultaneous request/response exchange completes. Successful inventory peers now remain as warm room routes while the configured `network.max_idle_room_peer_connections` working-set cap has capacity (default 32). This avoids dropping the reciprocal request while preserving a bounded, sparse overlay rather than creating an all-to-all mesh. When the working set is already over capacity, a short two-second drain window still applies; inbound inventory requests and `ResponseSent` events extend it, and pending inventory or relay-directory pages defer release. Peers used by active downloads remain connected. The connection is released only when the drain window expires and the bounded working set cannot retain it.

The live encrypted-transfer preflight verifies that the selected source appears in every configured consumer's direct libp2p room-seed inventory before a download begins. A failure naming one consumer is not automatically a provider-discovery or transfer failure. Compare the consumer's direct connection to the source, the consumer's trust record for that provider, the provider's trust record for the consumer, active room IDs, the exact provider request cursors and age, and any rows received for the offer digest. If only one provider is missing, use a peer-targeted refresh; do not repeatedly refresh every room neighbor from that consumer. A target request which remains marked in-flight for 35 seconds is superseded for that provider only, so a stalled request cannot suppress every later retry; requests to other room peers remain untouched. The wire request timeout is explicitly bounded at 30 seconds. Inbound inventory denials, request-stream failures and rejected responses are logged with the peer and authorization outcome.

## Relay and client counters: avoid over-claiming

The relay-server role is an actual production relay behavior running on the selected workers, not a mock count. The pending client reservation-listener count reports open upstream reservation listeners; a separate accepted-client-reservation count comes from the relay-client accepted-reservation set. The server-side `relay_server_reservations` and `relay_server_circuits` values come from observed Relay v2 server events. Keep these counters separate: an accepted upstream reservation on the client is not a reservation accepted by the local relay server.

The forced-circuit timeout prints the receiver's and client's exact effective dial-address sets, whether each set is pinned, how many Identify-learned addresses were rejected, how many out-of-policy connection endpoints were rejected after establishment, and whether a dial is still pending. The connection-established guard is important because a direct dial started before a test pin is applied can finish afterward; it closes only that offending connection, preserving any valid relayed connection to the same peer. The receiver accepts only a relayed endpoint through the selected relay identity. The empty client-side outbound pin rejects direct inbound connections but still permits the other endpoint's incoming relay circuit. The relay server logs reservation acceptance/denial/closure and circuit acceptance/denial/outbound-destination-connect failure/closure at info or warning level, with the local relay Peer ID plus source and destination Peer IDs. Client-side relay events are also emitted at info level. A pinned retry uses the exact override address list and skips behaviour-provided address extension.

However:

- A reservation accepted by a server does not mean a file transfer used that relay.
- The live scenario now replaces one receiver's signed address for an adjacent client with the client's `/p2p-circuit` route, closes the established direct connection, and requires the new connection metadata to report `is_relayed=true`. The selected upstream server must also report an active circuit.
- This proves that the tested client-to-receiver connection traversed a relay circuit; it does **not** prove that the encrypted file-transfer payload was carried through that circuit. The normal transfer cycles run after the direct sparse topology has been restored.
- A server circuit count is evidence of relay circuit events, not an aggregate forwarded-byte counter.
- The relay path remains loopback-only and does not simulate public NAT. Use the Docker NAT/process integration suite and external-host testing for public-path behavior.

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
3. **Relayed file payload:** the live stage does force one connection through a relay-only signed route and verifies a relayed endpoint plus a live server circuit. It does not currently run the encrypted file-transfer workload over that relay-only connection or measure forwarded bytes.
4. **Physical scale:** 256 is the maximum live-worker count in this one-process harness; 10,000 is virtual directory/topology scale. This is not a distributed 10,000-machine experiment.
5. **Heap ownership:** RSS and collection counts cannot identify the allocation call site. Use Heaptrack/Massif and a narrowed regression test before changing production collection policies.

For each production patch derived from a failure, add a deterministic unit or multi-process regression test for the failing transition. Preserve the failing CSV and worker logs in the PR description with the exact commit and settings; avoid patching solely to improve a single RSS point without establishing which live allocation or OS resource is growing.
