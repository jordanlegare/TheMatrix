# Large-swarm, role, lifecycle, and memory stress testing

The stress runner is an opt-in developer workload enabled only by Cargo feature `swarm-stress`:

```sh
cargo build --release --no-default-features --features swarm-stress
./target/release/thematrix --swarm-stress
```

It has two different scale classes. They must not be confused:

1. **Virtual directory milestones:** 10, 100, 1,000, and 10,000 synthetic room peers exercise the production relay-directory serializer, bounded HTTP page handler, snapshot consistency token, signed-record layout, tombstone pagination, and sparse-topology invariants. These are virtual records, not 10,000 OS processes, libp2p Swarms, or sockets.
2. **Live libp2p stage:** starts 2–256 independent production DHT workers in one process and one Tokio runtime. Each worker has its own persistent Peer ID, peer directory, listener and transfer state. The live stage applies real origin-signed room announcements, connects a sparse graph, exercises relay-server and ordinary-client roles, transfers encrypted v3 files, checks cancellation/retry and automatic seeding, toggles peer block state, changes and restores a signed membership snapshot, restarts a worker, and runs an optional overnight resource soak.

The live workers use the production DHT and libp2p code. They are not separate OS processes or machines. A signed synthetic room snapshot goes through the production DHT room-update command, but does not invoke the Matrix SDK or a real homeserver. Overlay neighbors are admitted only by these signed snapshots; the harness must not add them through `add_bootstrap_address`, because explicit operator trust is intentionally preserved when a peer leaves a room. At the beginning of each run, the harness removes only each `live-peer-*/data/peer-directory.json` cache to discard explicit-bootstrap trust left by older stress runs. It retains the persistent identity key and provider seed snapshots so restart tests still cover those durable records.

## Stress-core through UniFFI

Run the following from the checkout root on a dedicated development machine. Allow at least 16 hours for both transports plus compilation, focused tests and setup.

```sh
bash scripts/stress-core.sh
```

The launcher mirrors `scripts/stress-60000.sh`. It runs all nine focused swarm tests including the opt-in socket cases, plus session-order, request-token and worker-role regressions. TCP adds the 60,000 simulated users to the standard directory tiers. QUIC repeats the standard tiers. Each transport uses 256 live workers, fanout 8, 16 relay servers, eight transfer clients, 15 MiB files, 32 cycles at 900-second intervals, 30-second samples and restarts every 7,200 seconds for eight hours. The launcher is fail-fast: a failed build, focused test suite or transport stops the run with its nonzero pipeline exit status. TCP failure skips QUIC; a QUIC failure stops the run immediately. The failed suite and its evidence path remain on screen. The launcher never clears the terminal.

Each run writes the Git commit, available version tags, build and focused logs, results and per-transport evidence under `thematrix-stress-run/core-*/`. Keep the worker state private because it contains identities. On a version-tagged checkout the launcher checks the linked Rust core version against the first local v-number tag pointing at HEAD. Set `THEMATRIX_STRESS_CORE_TAG=v1.1.2` to select or require an expected version even in an untagged build. The executable also requires SDK API 2. It creates no Git tags.

For a single transport, use the existing environment variables below. Omit `-- --check` to run the full scenario sequence with those settings.

```sh
THEMATRIX_STRESS_TRANSPORT=quic cargo run --locked --release --no-default-features \
  -p thematrix-ffi --features stress-core --bin stress-core -- --check
```

The native Rust executable calls generated UniFFI C ABI functions only for engine and scenario operations. It checks call statuses, lifts records, polls asynchronous futures and releases handles. The SDK's normal Engine API handles a checkpoint on a real participant's saved identity. The runner verifies resume, status changes, suspend, shutdown and rejoining the overlay. The short check uses two loopback peers, an initial verified 1 MiB download and a repeat download through one iteration of the soak. It skips directory benchmarks, relay roles, membership churn, forced circuit, timed restarts, active cancellation and Kademlia cycles.

The full run also invokes developer-only UniFFI operations for directory reconciliation, startup, signed membership, reservations, seeding, inventory, encrypted download, restart, churn, forced circuit, soak and reporting. These reuse the swarm scenario implementations inside Rust. Individual DHT operations remain internal. Mobile clients use the mobile lifecycle and relay workers use the server-capable lifecycle. The opt-in exports are absent from ordinary SDK builds. Physical devices, homeserver login and mobile packaging require separate validation.

### Locating SDK failures

Both modes use production Network API v1 alongside Engine API v2. The runner retrieves the same Network object type as an app calling `await engine.network()`. For each worker it compares identity, relay role and connection state with the fixture. Each consumer refreshes inventory, reads transfer IDs and seed metadata, rejects an incorrect digest, then queues its download using the production SDK. The core independently verifies installed bytes. The client compares the SDK receipt with the fixture size, checks that the previous worker handle fails after suspension, observes the replacement and tests actual block/disconnect and unblock/reconnect.

The CLI prints a fixed-width status column immediately after `[stress-core]`: `RUN` marks a stage in progress, green `PASS` indicates success, and red `FAILED` indicates failure. Both completed stages and peer operations include elapsed milliseconds; failures include their original error context. The overall result includes session cleanup. Successful per-peer resource samples remain aggregated once per sweep; individual sample failures are reported explicitly.

```text
[stress-core] RUN     stage=inventory
[stress-core] PASS    stage=inventory elapsed_ms=1250
[stress-core] PASS    peer=1 operation=seed elapsed_ms=8
[stress-core] FAILED  peer=255 operation=download elapsed_ms=30000 error=...
```

These are illustrative rows, not measured results. Color is enabled only for terminal output; set `NO_COLOR=1` to disable it. The launcher colors the terminal copy after saving plain stress-core output in each transport's `run.log`; `results.txt` uses the same status column with `suite=build`, `suite=focused`, `suite=tcp` and `suite=quic` for attempted suites only. Search for `FAILED` to locate failures quickly. A failing operation still exits nonzero and existing detailed diagnostics and CSV reports are unchanged.

| Observation | Where to investigate first |
| --- | --- |
| UniFFI status, invalid return, version mismatch or future timeout | Generated ABI, record decoding, wake/complete handling and worker responsiveness |
| SDK UnknownSeed, Rejected, Busy or Stopped | Inventory freshness, provider authorization, command capacity or handle generation |
| Inventory confirmed but SDK omits the ID, or receipt disagrees with verified bytes | SDK snapshot mapping and retained incoming progress |
| Shared scenario fails before SDK comparison | Core worker diagnostics, reservation, transport and resource evidence |

### SDK coverage during the soak

The scenario thread requests one SDK operation at a time. The native client obtains a generation-specific Network through UniFFI, calls the generated method and replies with the matching request token. A missing reply, dropped client, failed SDK call or invalid token fails the stage. No SDK call is made while holding the request queue lock.

- The 256-worker profile uses relay workers 0 and 8 through 22. Consumers 1 through 7 exercise mobile policy, and consumer 8 also serves as a routing peer. This preserves 16 servers and eight direct consumers.
- Every resource sample reads every live worker through the SDK, checks identity and prints the number of successful checks. Restarted workers must provide fresh handles.
- Each repeated transfer checks live inventory, queues a download, compares receipts with independently verified bytes, checks automatic seeding and stops the consumer and provider seeds. Cycle 1 tests partial cancellation and manual retry. The developer-only fixture holds later batch requests for one consumer and exact transfer ID while the first batch and all other consumers run normally. The worker reports transfer-specific verified bytes and outstanding requests before the SDK cancellation; the actual cancelled receipt must retain partial bytes. Held channels are dropped before retry. No production transfer limits, chunk size or timeouts are changed. Cycles 2 and 3 check Kademlia discovery and provider results through the SDK before exercising the generic manual download fixture.
- The forced circuit checks the SDK's relayed flag on both endpoints before the receiver requests the payload. Core-side checks independently require a real circuit and verify installed plaintext.
- Both launchers start immediately for 32 cycles in eight hours at 900-second intervals. Smaller regular workloads retain the initial idle interval when the requested cycles still fit. The SDK always starts immediately when activity is enabled. Both runners fail on missed scheduled cycles. Check the cap and scheduled count when the requested workload exceeds the available time.

Synthetic room authority, listener reservations, encrypted source fixtures, generic manual Kademlia downloads, circuit forcing, worker replacement, resource counters and independent disk checks remain developer-only operations. No synthetic trust injection is exposed in the mobile SDK. A failed comparison narrows the investigation without proving root cause.

To compare Rust heap use with process memory, set `THEMATRIX_STRESS_HEAP=1` before invoking either launcher. See the [memory audit](stress-diagnostics.md#memory-audit) for scope, overhead and interpretation.

## Million-user protocol stress run

```sh
bash scripts/stress-million.sh
```

The launcher runs the focused stress tests (including the local socket regressions), then runs TCP and QUIC sequentially with 256 live workers, eight consumers, 16 relay workers, 15 MiB files and an eight-hour soak per transport. Allow over 16 hours for both successful runs. It records each transport's full output and exit result in a fresh directory under `thematrix-stress-run/` and attempts QUIC even if TCP fails.

`THEMATRIX_STRESS_USERS` sets the simulated population independently of `THEMATRIX_STRESS_LIVE_NODES`. The launcher sets a default of 1,000,000 near the top of `scripts/stress-million.sh`. Edit that number to change the population for subsequent runs, or set the variable in your shell for a single run. Direct Cargo runs default to 0, which runs the original four tiers. Values 2 through 1,000,000 request a tier; the runner reuses an existing tier when its size matches. A custom tier builds a single sparse graph and checks reachability across the whole population. It exercises the production HTTP pagination handler separately for consecutive rooms of up to 1,000 unique users, including a partial final room. With one million users this covers 1,000 rooms, one million active records and 100,000 withdrawals. The virtual stage runs before live workers start. The launcher runs the custom tier once on the TCP pass.

## Default run

```sh
THEMATRIX_STRESS_LIVE_NODES=10 \
THEMATRIX_STRESS_FANOUT=3 \
THEMATRIX_STRESS_TRANSPORT=tcp \
THEMATRIX_STRESS_TRANSFER_CLIENTS=3 \
THEMATRIX_STRESS_RELAY_NODES=2 \
THEMATRIX_STRESS_FILE_MIB=8 \
THEMATRIX_STRESS_TRANSFER_CYCLES=5 \
THEMATRIX_STRESS_ACTIVITY_INTERVAL_SECS=900 \
THEMATRIX_STRESS_HOURS=8 \
THEMATRIX_STRESS_SAMPLE_SECS=30 \
THEMATRIX_STRESS_RESTART_EVERY_SECS=1800 \
cargo run --release --no-default-features --features swarm-stress -- --swarm-stress
```

Run the live stage over QUIC by setting `THEMATRIX_STRESS_TRANSPORT=quic`. The 10,000-peer virtual directory milestones run in either mode. Start with 10 live nodes and increase gradually after checking RAM, CPU, disk, and file-descriptor headroom. The supported maximum remains 256 live workers in one process.

### Large local soak matching a 256-worker run

For a higher-capacity local test, use a dedicated directory and keep the machine awake:

```sh
THEMATRIX_STRESS_LIVE_NODES=256 \
THEMATRIX_STRESS_FANOUT=8 \
THEMATRIX_STRESS_TRANSPORT=tcp \
THEMATRIX_STRESS_TRANSFER_CLIENTS=8 \
THEMATRIX_STRESS_RELAY_NODES=16 \
THEMATRIX_STRESS_FILE_MIB=15 \
THEMATRIX_STRESS_TRANSFER_CYCLES=8 \
THEMATRIX_STRESS_ACTIVITY_INTERVAL_SECS=900 \
THEMATRIX_STRESS_HOURS=8 \
THEMATRIX_STRESS_SAMPLE_SECS=30 \
THEMATRIX_STRESS_RESTART_EVERY_SECS=7200 \
cargo run --release --no-default-features --features swarm-stress -- --swarm-stress
```

This runs 256 production Swarm workers in one process, symmetric sparse links, eight direct consumers per repeated transfer, 16 explicitly configured relay-server-role workers, and eight transfer/seed lifecycle cycles spaced at 15-minute intervals. Adjust the relay-server role count and activity cadence to the limits of the local machine and the relay settings under test. It is not 256 independent OS processes or machines.

## Role and action coverage

The first `THEMATRIX_STRESS_RELAY_NODES` workers run with the real relay-server runtime enabled and advertise the signed `relay` capability. Remaining workers run as ordinary clients. All workers use the same production DHT worker implementation; role differences are explicit runtime configuration, not mock relay records.

The live scenarios exercise these supported operations:

| Scenario | Production path exercised | Success evidence |
|---|---|---|
| Startup and listener binding | DHT worker startup, TCP/UDP listener reservation, libp2p Swarm | Each worker listener is ready; its worker reports no terminal error |
| Room authorization | Signed origin announcement verification, selected-room snapshot application, bootstrap address admission | Each node reaches the configured sparse-neighbor degree |
| Relay role | Relay-server behaviour enabled on designated workers; signed relay capability advertised | Role is reported in the soak; server reservation and circuit event counters are sampled |
| Relay client and circuit | Client-side relay discovery and accepted reservation; temporary signed room authorization at the relay, client and receiver; reciprocal circuit-only endpoint routes; connection close/re-dial and Relay v2 server event tracking | Both endpoints report relayed routes, the relay observes an active circuit, and the harness restores the original sparse signed room views; pending client listeners are measured separately |
| Block/unblock | Peer-directory block decision and reconnection path | Blocked-peer watch reflects the block; room-authorized peer reconnects after unblock |
| Membership churn | Signed room snapshot temporarily omits a room-only neighbour (never an operator-trusted bootstrap) and then restores it | The omitted peer transitions from `RoomTrusted` to no directory record, disconnects, and returns to `RoomTrusted` with reconnection |
| Provider/seed registration and discovery | Encrypted provider snapshot, provider catalogue registration, actual room seed inventory, and a separate standalone Kademlia provider lookup | Consumer sees the live seed in room inventory and the Kademlia lookup returns the source Peer ID |
| File download | Both room-authorized direct-provider download and generic manual Kademlia provider discovery/download, encrypted v3 chunk transfer, hash/content verification | Every consumer reaches Complete and the bytes match the source; the Kademlia lookup separately confirms the advertising Peer ID |
| Cancellation and retry | Active/queued download cancellation, terminal Cancelled status, manual retry with the same transfer ID | Cancellation is observed and the retry subsequently completes |
| Automatic seeding | Completed-download seed journal, provider snapshot creation and registration | Every completed consumer appears as a local seed |
| Seed removal | StopSeeding and provider catalogue removal | Each temporary seed is unregistered; temporary plaintext and provider snapshots are removed |
| Repeated transfer churn | New transfer IDs over repeated provider/download/seed/stop cycles | Completed transfer provider-peer UI entries are reclaimed |
| Restart recovery | Graceful DHT shutdown, persistent identity and provider catalogue reload, room snapshot reapplication | Peer ID remains stable, sparse links recover, original seed is rediscovered |
| Long-running resource soak | Production timers and all live DHT workers continue running between samples | Per-worker state counts and process resource metrics remain available over time |
| Shutdown | Explicit DHT shutdown on all workers | Worker confirms shutdown and the harness records any cleanup error |

The soak no longer sends an explicit inventory-refresh command to every worker on every sample. Initial discovery and restart recovery may still refresh missing inventories. During the soak, each DHT worker's own configured inventory timer drives normal refresh.

The repeated transfer cycle deliberately uses a fresh transfer ID each time. Its first run waits until one consumer has received at least one verified chunk while additional file requests remain in flight; it then cancels and retries that same transfer ID. This avoids treating the UI's initial `Transferring` status (published when requests are queued) as evidence that data has arrived. The test waits for the cancellation marker to clear into a new active/queued state, and reports each consumer's phase, verified byte count, provider rows, source connectivity, active download/request/query/queue counts and worker error if the 300-second completion deadline expires. It then checks that completed-transfer provider metadata is removed, every consumer automatically becomes a seed, and StopSeeding removes temporary provider snapshots without deleting user files.

### Relay-specific interpretation

The designated relay-server workers have the production relay server enabled and advertise relay capability. Other workers exercise the relay-client discovery/reservation path when they learn those advertisements. The soak records live client reservations, accepted server reservations, and active server circuits.

The live stage performs a three-party relay-path check after reservation acceptance. The receiver and client are both given signed `/p2p-circuit` routes through the selected relay. The relay's temporary signed room view includes both endpoints, and the receiver's view includes the relay as an authorized transport hop. This is necessary because production relay admission is room-scoped; a relay reservation alone does not authorize an unrelated room peer to use the circuit. The test deliberately closes the existing direct endpoint connection, requires both endpoints to report `is_relayed=true`, and requires the relay server to report an active circuit. While the endpoint routes are pinned, the receiver discovers a fresh offer, downloads its random 8 KiB encrypted payload, verifies the installed file against the source, and stops its automatic seed. The runner then restores the sparse room views. Relay byte counters remain outside this check. Use the existing Docker NAT/process integration suite for more realistic public NAT and cross-process relay coverage.

## Tune the live test

| Environment variable | Default | Valid range / meaning |
|---|---:|---|
| `THEMATRIX_STRESS_USERS` | 0 | Optional virtual population, 2..=1,000,000; 0 selects the original tiers |
| `THEMATRIX_STRESS_LIVE_NODES` | 10 | 2..=256 live libp2p Swarms in one process |
| `THEMATRIX_STRESS_FANOUT` | 3 | 1..=8 sparse forward links; must be less than live node count. Edges are symmetric, so the expected degree is usually about twice fanout |
| `THEMATRIX_STRESS_TRANSPORT` | tcp | `tcp` or `quic` for the live stage |
| `THEMATRIX_STRESS_TRANSFER_CLIENTS` | 3 | 1..=fanout direct consumers of the provider |
| `THEMATRIX_STRESS_RELAY_NODES` | 2 | 0..(live nodes - 1) relay-server-role nodes; the first N workers are relay servers |
| `THEMATRIX_STRESS_FILE_MIB` | 1 | 1..=32 encrypted test file size in MiB |
| `THEMATRIX_STRESS_TRANSFER_CYCLES` | 5 | 1..=1,000 unique repeated transfer/seed cleanup cycles during the soak |
| `THEMATRIX_STRESS_ACTIVITY_INTERVAL_SECS` | 900 | Seconds between repeated transfer cycles; 0 disables periodic activity |
| `THEMATRIX_STRESS_HOURS` | 8 | 1..=168 live soak duration |
| `THEMATRIX_STRESS_SAMPLE_SECS` | 30 | 1..=3,600 seconds between resource samples |
| `THEMATRIX_STRESS_RESTART_EVERY_SECS` | 1,800 | Restart interval; 0 disables periodic restarts |
| `THEMATRIX_STRESS_MAX_RSS_GROWTH_MIB` | unset | Optional positive RSS growth allowance above the settled sample-5 baseline |
| `THEMATRIX_STRESS_MAX_GROWTH_CONSECUTIVE_SAMPLES` | 5 | 1..=100 consecutive samples above the RSS allowance before failing |
| `THEMATRIX_STRESS_DIR` | ./thematrix-stress-run | Directory for live peer state and output files |
| `THEMATRIX_STRESS_OUTPUT` | milestones.csv under stress dir | Virtual milestone CSV |
| `THEMATRIX_STRESS_REPORT` | milestones.md beside milestone CSV | Final Markdown report |
| `THEMATRIX_STRESS_SOAK_OUTPUT` | live-soak.csv under stress dir | Per-sample live soak CSV |
| `THEMATRIX_STRESS_WORKER_OUTPUT` | live-workers.csv under stress dir | Per-node state counts for each sample, including peer ID and client/relay role |

The optional RSS ceiling is intentionally unset by default because acceptable memory depends on the node count, file size, allocator, kernel and host. Set it when you have a known machine/build baseline. It compares current RSS against the baseline captured after five samples and fails only after the configured number of consecutive over-limit samples. `VmHWM` is a high-water mark and is **not** used as a growth threshold.

## Output and memory measurements

The runner writes:

- `milestones.csv`: virtual 10/100/1,000/10,000 peer directory/topology metrics and before/after host resources.
- `live-soak.csv`: process-wide RSS and RSS growth, anonymous/file-backed RSS, virtual size, cgroup memory (when cgroup v2 is mounted), high-water RSS, open file descriptors, threads and CPU ticks, plus aggregate counts for connections, inventory/seeds, active/pending transfers, provider queries, relay reservations/circuits and fallback work.
- `live-workers.csv`: one row per live worker per sample, with node index, stable Peer ID, role (client or relay-server), connected peers, peer health, seed/provider/inventory rows, transfer-status rows, accepted/pending relay reservations, server circuits and private DHT queue/journal counts. Compare this file with `live-soak.csv` to identify which worker's state grows alongside process memory.
- `milestones.md`: configuration, outcomes, and resource metric interpretation.
- `live-peer-*/`: per-node data directories, persisted libp2p identities, downloaded test data, and provider snapshots.

Resource counters are collected using count-only watch reads; the soak does not clone or sort the complete provider, room-inventory, seed, peer-health or transfer-status collections merely to count them. The 15/32 MiB payload buffer used for the initial transfer is dropped before the soak begins.

On Linux, `VmRSS` is current process resident memory; `RssAnon` and `RssFile` help separate anonymous from file-backed resident pages; `VmSize` is virtual address space; `VmHWM` is the process high-water resident memory; `Threads` and `/proc/self/fd` indicate thread and descriptor counts. `memory.current` from cgroup v2 may include sibling processes in the same cgroup. CPU ticks are raw process user+system jiffies. These are **not direct heap-allocation measurements**. Use Heaptrack, Massif or another allocator profiler when RSS rises but the live collection counts remain flat.

The live swarm fails if a worker exits, a transfer fails content verification, a requested control-plane transition cannot recover, a node changes Peer ID after restart, or any peer remains at zero connected neighbours for three consecutive samples. A configured memory-growth allowance can also fail the soak.

## What this test does not simulate

The live stage deliberately starts offline DHT workers with synthetic signed room snapshots. It does not create a Matrix SDK session or a real homeserver. Therefore it does not test Matrix login, room E2EE encryption/decryption, invite/join flows, homeserver sync, Matrix media fallback/acknowledgement, or the real Matrix-to-offline pause/resume workflow. The live encrypted transfer scenario uses protocol v3; it does not exercise v4 recipient-specific PQC envelope creation, distribution to larger rooms, or per-device envelope unwrap. TheMatrix's PQC unit and recipient-limit tests remain separate from this loopback soak.

All live listeners are loopback-only and external IP discovery/UPnP are disabled. This does not reproduce real WAN routes, CGNAT, NAT mapping behavior, firewall policy, packet loss, multi-homed routing, router UPnP firmware, Internet relay placement, or independent-host clock/network differences. TCP and QUIC are real libp2p transports here, but over loopback.

The stage does not exercise BitTorrent torrent import/announce/peer-session pause-resume and removal flows, or the TUI/Iced presentation layer and window lifecycle. Those need their own integration fixtures and process/UI tests; this DHT swarm workload must not be treated as coverage for them.\n\nThe virtual 10,000-peer milestone validates directory size and pagination, not 10,000 live peers. The 256-node live stage has 256 independent Swarms in one process, not 256 OS processes or 256 physical devices. See [Stress failure diagnosis and patch guidance](stress-diagnostics.md) for evidence interpretation and known limitations.

## Safe operation

Keep the machine on AC power, prevent automatic sleep, and monitor CPU, RAM, file descriptors, disk and thermal headroom. Use a dedicated test directory; the runner does not log in to Matrix or use production room data, but it opens real local TCP/UDP listeners and creates persistent identities and encrypted test files. Preserve CSV and Markdown outputs before deleting the stress directory.
