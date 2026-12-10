# Large-swarm stress and performance run

The long-running stress workload is deliberately opt-in. The `swarm-stress` Cargo feature is not part of the default feature set, and the normal GitHub CI workflow does not enable it. The ordinary formatting, compilation, unit-test, multi-process integration, and Clippy jobs therefore do not compile or run this overnight workload.

## Overnight command

Run from the repository root on a Linux machine with Rust 1.96+ and enough file descriptors, memory, and disk space:

```bash
THEMATRIX_STRESS_PEERS=48 \
THEMATRIX_STRESS_HOURS=8 \
THEMATRIX_STRESS_FANOUT=3 \
THEMATRIX_STRESS_TRANSFER_CLIENTS=8 \
THEMATRIX_STRESS_FILE_MIB=4 \
THEMATRIX_STRESS_TRANSFER_INTERVAL_MINUTES=30 \
THEMATRIX_STRESS_RESTART_INTERVAL_MINUTES=20 \
THEMATRIX_STRESS_DIRECTORY_RECORDS=4096 \
THEMATRIX_STRESS_OUTPUT=./thematrix-overnight.csv \
cargo run --release --no-default-features --features swarm-stress -- --swarm-stress
```

The command builds only the non-UI stress executable and runs for eight hours, or until Ctrl+C. The CSV is written to `./thematrix-overnight.csv`. Per-node data and download state are stored under `./thematrix-stress-run/peer-NNNN/`; remove that directory between unrelated stress campaigns if you want fresh identities.

## Workload and measurements

The runner starts independent production `DhtHandle` workers with their own libp2p identity, data directory, downloads directory, and TCP/QUIC listener port. It establishes a sparse, undirected overlay by explicitly trusting and dialing a bounded set of bootstrap peers. It then:

- checks convergence to the configured minimum peer degree;
- records aggregate, minimum, average, and maximum active connections every 30 seconds;
- records local resident memory on Linux (`/proc/self/status`; zero on platforms without that interface);
- benchmarks relay-directory snapshot construction, JSON serialization, and 64-record page traversal using a synthetic directory;
- periodically advertises a real encrypted v3 provider snapshot through Kademlia and requests it from multiple other nodes, measuring completed/failed downloads and aggregate MiB/s;
- restarts one node periodically using its existing data directory, checking whether its stable peer identity and cached provider/peer state recover.

The harness exercises actual libp2p workers, Kademlia provider lookup, authenticated chunk transfer, persistent provider snapshots, and restart/reconnection behavior. The synthetic directory microbenchmark isolates pagination and serialization cost; its placeholder signed strings are not cryptographically verified.

## Environment variables

| Variable | Default | Meaning |
| --- | ---: | --- |
| `THEMATRIX_STRESS_PEERS` | `32` | Independent local swarm nodes (2–256) |
| `THEMATRIX_STRESS_HOURS` | `8` | Run duration (1–168 hours) |
| `THEMATRIX_STRESS_FANOUT` | `3` | Forward neighbors per node; edges are made undirected |
| `THEMATRIX_STRESS_TRANSFER_CLIENTS` | `8` | Non-seed nodes asked to download each round |
| `THEMATRIX_STRESS_FILE_MIB` | `4` | Plaintext size of each benchmark file (1–128 MiB) |
| `THEMATRIX_STRESS_TRANSFER_INTERVAL_MINUTES` | `30` | Interval between provider/consumer rounds |
| `THEMATRIX_STRESS_RESTART_INTERVAL_MINUTES` | `20` | Interval between persistent node restarts; set to `0` to disable |
| `THEMATRIX_STRESS_DIRECTORY_RECORDS` | `4096` | Synthetic directory record count (1–16,384) |
| `THEMATRIX_STRESS_DIR` | `./thematrix-stress-run` | Root directory for per-peer state |
| `THEMATRIX_STRESS_OUTPUT` | `<stress-dir>/stress.csv` | CSV metrics output path |

For a QUIC-only overlay trial, the node address selection can be switched to QUIC by setting `THEMATRIX_STRESS_TRANSPORT=quic`; TCP is the default. (The node still opens both configured listener types.) For a more conservative first run, use 16 peers, fanout 2, 1 MiB files, and a two-hour duration before increasing the workload.

## Interpreting results and limitations

This runner places independent Swarms in one operating-system process and one Tokio runtime. It uses independent peer identities and sockets, but it is not the same as 48 separate OS processes or 48 physical machines. It currently runs in offline mode with explicit local bootstrap trust, so it does not simulate Matrix homeserver membership events, E2EE room history, incoming invitations, or room-member inventory probes. The relay-directory microbenchmark measures pagination/serialization, not end-to-end signature-gossip convergence. The existing Docker multi-process CI integration suite remains the separate-process transport check.

Use the CSV to compare runs with the same peer count, fanout, file size, transport, hardware, and OS. Look for connection counts that decay after restarts, rising memory, high transfer failure rates, and throughput that declines as the swarm grows. Do not interpret one loopback result as a forecast for public-internet throughput, CGNAT behavior, or arbitrary room sizes. Run a separate campaign for each topology and retain the CSV with the configuration values used.

The runner writes state under its stress root and opens one listener pair per node; choose an unused port range and ensure the host's file-descriptor limit can accommodate the peers and substreams. Avoid starting a stress run alongside a production TheMatrix process that uses the same explicit port or data directory.
