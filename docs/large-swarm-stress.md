# Staged large-swarm stress and performance report

The staged load runner is deliberately opt-in. The `swarm-stress` Cargo feature is not in the default feature set, and the normal GitHub CI workflow does not enable it. Regular format, desktop/terminal compilation, unit tests, multi-process NAT tests and Clippy therefore do not compile or run the stress harness.

## Run the 10 → 100 → 1,000 → 10,000 test

From the repository root on Linux (Rust 1.96 or newer):

```bash
THEMATRIX_STRESS_LIVE_NODES=10 THEMATRIX_STRESS_FANOUT=3 THEMATRIX_STRESS_TRANSFER_CLIENTS=3 THEMATRIX_STRESS_FILE_MIB=1 THEMATRIX_STRESS_TRANSPORT=tcp THEMATRIX_STRESS_DIR=./thematrix-stress-run THEMATRIX_STRESS_OUTPUT=./thematrix-stress-run/milestones.csv THEMATRIX_STRESS_REPORT=./thematrix-stress-run/milestones.md cargo run --release --no-default-features --features swarm-stress -- --swarm-stress
```

The runner completes these virtual-size milestones in order: **10, 100, 1,000, 10,000**. At each completed tier it prints a `STRESS MILESTONE: PASS` line and immediately flushes a row to the CSV. The line reports peer count, sparse graph edges and degree distribution, record/tombstone counts, page count, serialized bytes, elapsed time, record throughput, RSS/high-water memory, open descriptors and CPU ticks.

At the 10-peer tier it also starts real libp2p workers and validates signed room snapshots, actual live provider inventory, encrypted file transfer, payload digest, and identity-preserving restart/reconnection. After this live check passes, it continues the virtual 100, 1,000 and 10,000 tiers.

It stops on the first failed tier or live-network stage. A partial CSV remains available on failure. Immediately after the 10,000 tier succeeds, it writes the final Markdown report and exits; it does not continue running overnight.

Default output locations:

- Human-readable report: `./thematrix-stress-run/milestones.md`
- Machine-readable metrics: `./thematrix-stress-run/milestones.csv`
- Persistent live-node test state: `./thematrix-stress-run/live-peer-NNNN/`

## What the 10,000-peer stage means

The 10/100/1,000/10,000 sizes are **virtual room-member populations**, not 10,000 OS processes, machines or live libp2p sockets. Each virtual tier:

1. Creates unique Peer IDs and Matrix user IDs with relay-capable announcement-shaped records.
2. Builds a sparse ring/chord graph and verifies that every virtual member is reachable from the graph.
3. Builds a production room-scoped relay-directory snapshot containing a 10% tombstone population.
4. Fetches all records and tombstones through the production bounded HTTP handler in 64-entry pages, checking snapshot-token continuity, page bounds, cursor progress, duplicates and full coverage.

Synthetic signature-shaped strings are used to measure directory retention, snapshot hashing, serialization, page traversal and memory. They are **not cryptographically verified**. Real signature verification is exercised separately by the live 10-peer stage using announcements signed by each worker's persistent libp2p identity.

## Live libp2p stage

The live stage defaults to 10 production DHT workers and can be raised to 256. Each worker has its own persistent identity, data directory, peer directory, download directory and listener port. The stage runs the workers inside one operating-system process and one Tokio runtime; it is a real multi-Swarm socket test, but not a separate-OS-process test.

It applies real signed room-peer announcements through the DHT room-snapshot path, verifies direct peers appear in actual libp2p seed inventory, transfers a v3 encrypted file to direct room-authorized peers, verifies the received bytes and SHA-256, and restarts one worker to confirm its Peer ID and neighbor reconvergence are preserved.

The existing Docker multi-process CI suite remains the separate-process transport test. Neither the 10,000 virtual-member stage nor the live 10-node stage simulates a Matrix homeserver, encrypted room history or public-Internet/CGNAT behavior.

## Resource measurements

On Linux each virtual tier records:

- Current RSS (`VmRSS`) and process high-water RSS (`VmHWM`).
- Process open descriptor count (`/proc/self/fd`).
- Raw user+system CPU ticks from `/proc/self/stat`.
- Elapsed time, total HTTP response bytes, page count and directory records/second.

CPU ticks are raw kernel jiffies, not seconds; tick rates vary by kernel. On non-Linux systems, `/proc` measurements are reported as unavailable. RSS deltas include allocator behavior. Compare runs on the same machine, operating system, transport and release build.

The live-stage summary records actual worker count, selected dial transport, aggregate direct connections, completed encrypted transfers, aggregate loopback MiB/s and restart reconvergence. Loopback throughput is not a forecast of public Internet throughput.

## Optional settings

| Variable | Default | Meaning |
| --- | ---: | --- |
| `THEMATRIX_STRESS_LIVE_NODES` | `10` | Real live Swarm workers; 2–256 |
| `THEMATRIX_STRESS_FANOUT` | `3` | Sparse graph forward-neighbor parameter; 1–8 and less than the live node count |
| `THEMATRIX_STRESS_TRANSFER_CLIENTS` | `3` | Direct-neighbor consumers for the encrypted transfer; 1–fanout |
| `THEMATRIX_STRESS_FILE_MIB` | `1` | Live encrypted transfer test file; 1–32 MiB |
| `THEMATRIX_STRESS_TRANSPORT` | `tcp` | Multiaddr type used for live overlay dialing: `tcp` or `quic` |
| `THEMATRIX_STRESS_DIR` | `./thematrix-stress-run` | Root for per-node identity and transfer state |
| `THEMATRIX_STRESS_OUTPUT` | `<stress-dir>/milestones.csv` | CSV metrics path |
| `THEMATRIX_STRESS_REPORT` | `<csv-path>.md` | Final report path |

To increase only the live socket workload after the default run is stable, repeat with `THEMATRIX_STRESS_LIVE_NODES=32` (fanout and transfer clients must stay within their allowed range). The 10,000 virtual-member tier always runs regardless of live worker count.

## Before running

Use a dedicated stress directory. Do not point it at your regular TheMatrix application-data directory. The runner chooses distinct ephemeral ports and stores identities and provider state under the stress root; reserve sufficient disk space, file descriptors and RAM. Delete that stress directory between campaigns when fresh peer identities are required.
