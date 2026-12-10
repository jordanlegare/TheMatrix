# Large-swarm overnight stress test

The large-swarm harness starts independent TheMatrix processes on one machine. It creates a sparse ring/chord topology, configures symmetric bootstrap trust, records peer connectivity and process resident memory, and periodically restarts one node to exercise persisted peer identity and reconnection.

It is a manual load test, not part of the regular test suite:

- The test target requires both Cargo features process-test and swarm-stress.
- The test is marked ignored.
- The normal GitHub Rust CI enables process-test but not swarm-stress; therefore it does not compile or execute this test target.
- Release builds do not enable either feature.
- The ordinary unit and NAT integration tests remain unchanged.

## Run overnight

From the repository root on Linux:

~~~sh
cargo test --no-default-features \
  --features "process-test swarm-stress" \
  --test large_swarm_stress \
  -- --ignored --nocapture --test-threads=1
~~~

The default run starts 64 independent nodes, uses four forward chord links per node (eight expected neighbors in the symmetric topology), samples every 30 seconds, restarts one node every 30 minutes, and runs for eight hours.

A practical overnight shell invocation with explicit settings:

~~~sh
mkdir -p target/swarm-stress

THEMATRIX_SWARM_NODES=64 \
THEMATRIX_SWARM_FANOUT=4 \
THEMATRIX_SWARM_HOURS=8 \
THEMATRIX_SWARM_SAMPLE_SECS=30 \
THEMATRIX_SWARM_RESTART_EVERY_SECS=1800 \
cargo test --no-default-features \
  --features "process-test swarm-stress" \
  --test large_swarm_stress \
  -- --ignored --nocapture --test-threads=1 \
  2>&1 | tee target/swarm-stress/overnight-console.log
~~~

To disable process restarts, set THEMATRIX_SWARM_RESTART_EVERY_SECS=0. To run a shorter smoke test first, use THEMATRIX_SWARM_NODES=12, THEMATRIX_SWARM_FANOUT=2, and THEMATRIX_SWARM_HOURS=1.

## Tunable parameters

| Environment variable | Default | Meaning |
|---|---:|---|
| THEMATRIX_SWARM_NODES | 64 | Number of separate TheMatrix worker processes |
| THEMATRIX_SWARM_FANOUT | 4 | Number of forward ring/chord links initiated by each node; links are configured from both ends |
| THEMATRIX_SWARM_HOURS | 8 | Test duration in whole hours |
| THEMATRIX_SWARM_SAMPLE_SECS | 30 | Interval between network and memory samples |
| THEMATRIX_SWARM_RESTART_EVERY_SECS | 1800 | Restart interval; 0 disables restarts |

Use THEMATRIX_SWARM_FANOUT below half the node count. Topology size is O(nodes × fanout), not a full mesh. Every worker receives its own ephemeral listener port, data directory, persistent libp2p identity, and download directory. The test verifies that a node retains its Peer ID after restart.

## Output

The harness writes a JSON Lines log to:

target/swarm-stress/run-<unix-time>/samples.jsonl

Each sample contains per-node:

- connected peer count;
- process ID and stable Peer ID;
- resident set size (RSS) in bytes on Linux;
- live room seed count and relay-directory record count exposed by the worker snapshot.

The final record includes sample count, minimum observed neighbors, and mean connected-peer observations. Console output is also available in overnight-console.log when using the shell command above.

A successful run proves that the tested node count and topology remained alive and that no node lost all authorized P2P connections during the observation window. It does not prove production Internet throughput, WAN NAT traversal, relay throughput, Matrix homeserver scalability, PQC manifest performance, or unlimited room capacity.

## Machine sizing and safe use

The default 64-node setting is intended as a substantial single-machine test, not a universal safe setting. Each child process runs a separate libp2p Swarm and creates local identity/key material. Monitor available RAM, CPU, file descriptors, disk space, and system load before increasing the count.

Start with 12–16 nodes, then 32, then 64. Increase to 128 or more only when the machine has sufficient memory and CPU headroom. Keep the laptop/desktop on AC power, prevent automatic sleep, and ensure the chosen TCP/UDP ports are available. The harness reserves ephemeral TCP ports immediately before worker startup; if another local service races for a reserved port, stop the run and retry.

Do not run this test against production room data. The harness uses separate temporary data directories and does not log in to Matrix, but it does open real local network listeners and create persistent test identities under the run directory. Remove target/swarm-stress/ after preserving any logs you need.
