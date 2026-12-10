# Large-swarm and overnight stress testing

The staged stress runner is an opt-in developer workload. It is part of the application binary only when Cargo feature swarm-stress is enabled.

The runner has two distinct test classes:

1. **Virtual scale milestones:** 10, 100, 1,000, and 10,000 synthetic room peers exercise the production relay-directory serializer, bounded HTTP page handler, snapshot consistency token, signed-record layout, tombstone pagination, and sparse topology invariants. These peers are virtual records; they are not 10,000 OS processes or live network sockets.
2. **Live libp2p stage:** starts a configurable number of independent production Swarm instances with separate persistent Peer IDs and peer directories. It applies signed room peer snapshots, discovers actual live seed inventory, downloads and verifies an encrypted v3 transfer, checks restart identity persistence and neighbor recovery, then runs the live overlay for the requested overnight duration.

The large-swarm module is guarded with #[cfg(feature = "swarm-stress")]. Normal GitHub CI runs with process-test and does not enable swarm-stress, so the staged benchmark is not compiled or run by the standard CI jobs. Release builds also omit this feature.

## Run overnight on Linux

Run from the repository root:

~~~sh
THEMATRIX_STRESS_LIVE_NODES=10 \
THEMATRIX_STRESS_FANOUT=3 \
THEMATRIX_STRESS_TRANSPORT=tcp \
THEMATRIX_STRESS_TRANSFER_CLIENTS=3 \
THEMATRIX_STRESS_FILE_MIB=8 \
THEMATRIX_STRESS_HOURS=8 \
THEMATRIX_STRESS_SAMPLE_SECS=30 \
THEMATRIX_STRESS_RESTART_EVERY_SECS=1800 \
cargo run --release --no-default-features --features swarm-stress -- --swarm-stress
~~~

This runs the four virtual scale milestones first, followed by a live 10-node P2P stage and an eight-hour soak. It samples every 30 seconds and restarts a different live node every 30 minutes. Each restart must preserve the node's Peer ID and restore the configured sparse overlay before the run continues.

Run the live stage over QUIC instead of TCP by setting THEMATRIX_STRESS_TRANSPORT=quic. The virtual scale tiers run in either mode.

## Tune the live test

| Environment variable | Default | Valid range / meaning |
|---|---:|---|
| THEMATRIX_STRESS_LIVE_NODES | 10 | 2..=256 live libp2p Swarms in one process |
| THEMATRIX_STRESS_FANOUT | 3 | 1..=8 sparse forward links per node; must be less than live node count |
| THEMATRIX_STRESS_TRANSPORT | tcp | tcp or quic for the live stage |
| THEMATRIX_STRESS_TRANSFER_CLIENTS | 3 | 1..=fanout direct consumers that receive the encrypted test file |
| THEMATRIX_STRESS_FILE_MIB | 1 | 1..=32 encrypted test file size in MiB |
| THEMATRIX_STRESS_HOURS | 8 | 1..=168 live soak duration |
| THEMATRIX_STRESS_SAMPLE_SECS | 30 | 1..=3600 seconds between samples |
| THEMATRIX_STRESS_RESTART_EVERY_SECS | 1800 | Restart interval; 0 disables periodic restarts |
| THEMATRIX_STRESS_DIR | ./thematrix-stress-run | Directory for live peer state and output files |
| THEMATRIX_STRESS_OUTPUT | milestones.csv under stress dir | Virtual milestone CSV |
| THEMATRIX_STRESS_REPORT | milestones.md beside milestone CSV | Final Markdown report |
| THEMATRIX_STRESS_SOAK_OUTPUT | live-soak.csv under stress dir | Per-sample live soak CSV |

Start with the default 10 live nodes. Increase THEMATRIX_STRESS_LIVE_NODES gradually (for example 16, 32, then 64) after checking available RAM, CPU, disk, and file-descriptor headroom. These are independent Swarms in one OS process—not independent OS processes—and the virtual 10,000-peer tier must not be mistaken for 10,000 live sockets.

To run only a short one-hour smoke soak before an overnight run, set THEMATRIX_STRESS_HOURS=1. To avoid node restarts, set THEMATRIX_STRESS_RESTART_EVERY_SECS=0.

## Output and interpretation

The runner writes:

- milestones.csv: virtual 10/100/1,000/10,000 peer directory/topology metrics, page counts, response bytes, elapsed time, records per second, and host process resource measurements.
- live-soak.csv: periodic live connection degree, inventory and seed counts, relay-directory record counts, healthy peer counts, transfer-state count, RSS, high-water RSS, open file descriptors, and CPU ticks.
- milestones.md: a final report combining virtual milestones, live encrypted transfer throughput, identity-preserving restart, and overnight soak results.
- live-peer-*/: per-node data directories, persisted libp2p identities, downloaded test data, and provider snapshots.

The live swarm is considered failed if a node's Peer ID changes after restart, the sparse overlay cannot be restored, encrypted transfer fails content verification, or any peer remains at zero connected neighbors for three consecutive sample windows. A temporary reduction below the target graph degree is recorded for analysis; an isolated sample is tolerated so brief connection transitions do not fail an otherwise healthy run.

Linux resource measurements come from /proc. RSS and high-water RSS describe the process hosting all live Swarms, not an isolated memory measurement per Swarm. Open FDs are process-wide. CPU ticks are raw user+system jiffies. Other operating systems report these /proc metrics as unavailable.

The live throughput result is loopback performance on the machine running the test. It is useful for comparing code changes on the same hardware/build, but it does not forecast Internet throughput, NAT traversal success, CGNAT behavior, or relay throughput. The virtual 10,000-peer milestone validates bounded directory processing and pagination, not 10,000 live nodes.

## Safe operation

Keep the machine on AC power, prevent automatic sleep, and monitor CPU, RAM, file descriptors, and disk consumption. Use a dedicated test directory; the runner does not log in to Matrix or use production room data, but it does open real local TCP/UDP listeners and creates persistent identities and encrypted test files. Preserve the CSV and Markdown outputs before deleting the stress directory.
