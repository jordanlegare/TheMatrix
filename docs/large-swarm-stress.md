# Staged large-swarm stress and performance report

The long-running stress workload is deliberately opt-in. The swarm-stress Cargo feature is not part of the default feature set, and the normal GitHub CI workflow does not enable it. The ordinary formatting, desktop/terminal compilation, unit-test, multi-process integration, and Clippy jobs therefore do not compile or run this workload.

## Run the 10 → 100 → 1,000 → 10,000 test

From the repository root, on a Linux machine with Rust 1.96+, run:

~~~bash
THEMATRIX_STRESS_LIVE_NODES=10 \
THEMATRIX_STRESS_FANOUT=3 \
THEMATRIX_STRESS_TRANSFER_CLIENTS=3 \
THEMATRIX_STRESS_FILE_MIB=1 \
THEMATRIX_STRESS_TRANSPORT=tcp \
THEMATRIX_STRESS_DIR=./thematrix-stress-run \
THEMATRIX_STRESS_OUTPUT=./thematrix-stress-run/milestones.csv \
THEMATRIX_STRESS_REPORT=./thematrix-stress-run/milestones.md \
cargo run --release --no-default-features --features swarm-stress -- --swarm-stress
~~~

The executable runs the scale milestones in this exact order: **10, 100, 1,000, 10,000**. It prints a PASS line after each completed milestone, including graph edges and degree, number of directory records/tombstones and pages, serialized response bytes, elapsed time, records per second, resident/high-water memory, open file descriptors, and CPU ticks consumed. At the 10-peer tier it also runs a separate live libp2p validation: actual signed peer snapshots, inventory enumeration, encrypted download, and identity-preserving restart. It then continues with 100, 1,000 and 10,000 virtual peers. It stops if a stage fails. Immediately after the 10,000 tier passes, it writes the final Markdown report and CSV and exits. It does not keep running indefinitely.

Default outputs are:
- Human report: ./thematrix-stress-run/milestones.md
- Machine-readable milestones: ./thematrix-stress-run/milestones.csv
- Per-node live-test state: ./thematrix-stress-run/live-peer-NNNN/

A partial CSV remains available when a stage fails. The final PASS Markdown report is written only when all four virtual scale milestones and the live transport/transfer/restart validation succeed.

## What the 10,000-peer milestone measures

The 10/100/1,000/10,000 tiers are **virtual room-peer populations**, not 10,000 simultaneous OS processes or 10,000 live libp2p sockets. At each tier, the harness:

1. Creates one virtual peer record per member, using unique Peer IDs, Matrix user IDs, signed-announcement-shaped payloads and relay capabilities.
2. Builds a sparse ring topology with configurable fanout and checks that every virtual peer is connected in the graph.
3. Builds the production room-scoped relay-directory snapshot with a 10% withdrawal-tombstone population.
4. Retrieves all records and tombstones through the production HTTP handler in pages of at most 64 records, checking response-size bounds, cursor progress, duplicate entries, and full coverage.

The synthetic signed-announcement strings intentionally stress storage and serialization and are not cryptographically verified. Cryptographic signature verification is exercised in the separate live-node stage using announcements signed by each real node's persistent libp2p identity.

## Separate live libp2p validation

Immediately after the 10-peer virtual-member stage, the harness starts a configurable number of actual production DHT workers (10 by default; 2–256), then resumes the 100, 1,000 and 10,000 virtual-member tiers. Each worker has its own persistent identity, peer directory, data/download directories, and listener port. The harness:

- creates and verifies real peer-originated signed discovery announcements;
- applies room-scoped neighbor snapshots through the same DHT update path used by Matrix sync;
- connects the workers in a sparse topology over the selected TCP or QUIC address;
- seeds an encrypted v3 file and downloads it from direct authorized room peers;
- verifies downloaded bytes against the original payload and SHA-256;
- restarts one node, then verifies its Peer ID remains stable and its neighbor connections recover.

These workers run as independent Swarm instances inside one OS process and Tokio runtime. This stage checks real libp2p transport and the application's encrypted transfer implementation, but it is not the same as separate OS processes or physical machines. The Docker multi-process CI integration test remains the separate-process transport check. The staged 10,000-peer test does not simulate Matrix homeserver membership, encrypted room history, or 10,000 real machine sockets.

## Resource measurements

On Linux, each virtual tier records:

- current resident memory (VmRSS) and process high-water resident memory (VmHWM);
- open file descriptor count from /proc/self/fd;
- raw process user+system CPU ticks from /proc/self/stat;
- elapsed time, total HTTP response bytes, page count, and directory records per second.

CPU ticks are intentionally reported as raw kernel jiffies rather than converted to seconds because the kernel tick rate is machine-specific. On non-Linux systems, /proc resource measurements are reported as unavailable. RSS deltas include allocator behavior; compare runs on the same host and build to make meaningful comparisons.

The final live-node summary includes aggregate completed-transfer throughput and restart reconvergence. Loopback throughput is not an Internet or CGNAT performance forecast. A PASS at the 10,000 virtual tier establishes directory/topology/pagination behavior at that scale; it does not certify 10,000 simultaneous network connections.

## Optional settings

| Variable | Default | Allowed values / purpose |
| --- | ---: | --- |
| THEMATRIX_STRESS_LIVE_NODES | 10 | Real live Swarm instances; 2–256 |
| THEMATRIX_STRESS_FANOUT | 3 | Sparse topology neighbor count parameter; 1–8 and less than live-node count |
| THEMATRIX_STRESS_TRANSFER_CLIENTS | 3 | Direct-neighbor consumers for the real encrypted transfer; 1–fanout |
| THEMATRIX_STRESS_FILE_MIB | 1 | Live encrypted transfer test file; 1–32 MiB |
| THEMATRIX_STRESS_TRANSPORT | tcp | Address used for overlay dialing: tcp or quic |
| THEMATRIX_STRESS_DIR | ./thematrix-stress-run | Root for persistent live-node state |
| THEMATRIX_STRESS_OUTPUT | <stress-dir>/milestones.csv | Milestone CSV output |
| THEMATRIX_STRESS_REPORT | <csv-path>.md | Final human-readable report |

For a higher transport load after the default 10-node smoke test is stable, repeat with more real nodes, for example THEMATRIX_STRESS_LIVE_NODES=32, while keeping fanout and transfer-client count within their allowed bounds. The 10,000 virtual-member stage always runs regardless of the live-node count.

## Before a run

The live nodes use distinct ephemeral ports selected by the harness and write persistent identities and provider state under the stress root. Use a dedicated stress directory, do not point it at your normal TheMatrix application data, and ensure sufficient disk space and file-descriptor limits. Remove the stress directory between unrelated test campaigns when fresh identities are desired.
