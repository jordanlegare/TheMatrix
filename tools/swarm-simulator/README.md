# TheMatrix swarm capacity simulator

Use Node.js 20 or newer. The dashboard runs on loopback with no package installation, remote services or Matrix login. Start it from the repository root.

```sh
node tools/swarm-simulator/server.mjs
```

Open [localhost:80](http://localhost:80/). If port 80 is busy or restricted, use the URL printed by the server, normally [localhost:8080](http://localhost:8080/). To select another port, set `PORT` before starting Node. Keep the terminal open while reviewing results. Ctrl+C closes the server.

## What happens at startup

1. The local process takes one machine snapshot. It uses available memory from Linux MemAvailable when possible, with free memory as a fallback. It reads the CPU count and about 400 ms of CPU activity, considers available cgroup v2 limits, and checks the Linux soft open-file limit when available. Verify these numbers if running inside a container. Bandwidth, socket budgets and unavailable limits are user inputs.
2. The model starts at 256 peers with fanout 8, TCP, eight transfer clients, 15 MiB files, eight hours, samples every 30 seconds, and one periodic restart every 7,200 seconds. The schedule describes a proposed soak. The model finishes in seconds.
3. The model grows in 6% steps. It refines the final interval to find the first integer peer count where projected RAM **or** CPU reaches 80%. It stops immediately if the baseline already reaches 80%. It also stops at 1,000,000 peers if neither threshold is reached.
4. The server replaces `simulator.stats` beside `server.mjs` using a temporary file. The report includes the snapshot, sweep, first crossing, last count below both thresholds, other limiting resources, assumptions and runner command. The output contains machine details and is ignored by Git. Save a copy before another run.
5. Close **DONE** to inspect the stopped dashboard. The server keeps the final result available on reload. **Review run** restores it after edits. **Run to 80%** repeats the sweep using the current settings and selected scope, starting again at 256. Counts that cannot fit at 256 are capped at 255 and reported. Refresh the snapshot with **Use machine resources**.

## How to read the results

The simulator does not allocate projected resources, create libp2p swarms or execute shell commands. The machine snapshot and any imported soak samples are measurements. All per-node costs and capacity figures are hypotheses. Use a separate load test to measure capacity.

- **All workers** models one host with all live runtimes, including current RAM and CPU use. **One node** models one role in an otherwise remote swarm, using an available RAM budget. The chosen role, degree, visible directory entries and transfer workload determine its cost. A constant fanout can support a large modeled population with relatively few local links.
- **View limits** separates machine constraints from relay slots and the selected link cap. The planning limit includes every relevant budget and the adjustable reserve. It can be much lower than the RAM/CPU stopping point. At exactly 80% with a 20% reserve a budget still fits, even though the sweep stops.
- **Model assumptions** exposes all coefficients and equations. Defaults include two relay roles, 128 slots per relay, a hypothetical 25% relay share, 16 MiB per runtime, 64 KiB per endpoint, 4 KiB per known peer, 10% directory visibility, 3 millicores per runtime, 50 microcores per endpoint and 1 millicore per Mbps. Replace the hypothetical costs with measurements for the intended hardware and workload. The model omits allocator growth, disk contention, burst queues, admission failures and reconnect spikes.
- Select or search a peer to see its role and immediate ring neighbors. Drag to rotate. Keyboard controls include arrow keys, plus, minus, Enter and Escape. The drawing samples large populations. Resource calculations always use the full configuration.
- **Compare** keeps two separate configurations. **Export stats** includes both when comparing. The local auto-run file contains the selected run. No data is sent to a remote server.
- **Stress commands** shows the exact runner inputs and any changes needed for the [Rust harness](../../src/stress.rs). Live runs accept at most 256 nodes, fanout 8 and one client per fanout slot. Larger live targets remain hypothetical. Set **Virtual users** independently in **Runner & schedule**. Running the generated command is a separate operation. Consult [large-swarm stress](../../docs/large-swarm-stress.md) before doing so.

## Reproduce the script settings

Select a TCP or QUIC preset for [stress-60000.sh](../../scripts/stress-60000.sh) or [stress-core.sh](../../scripts/stress-core.sh). Presets keep the current machine budgets and cost assumptions. Each generated command covers one transport. The scripts also build, run focused tests, set up output directories and run the transports in sequence.

| Stage | TCP | QUIC |
| --- | --- | --- |
| Largest virtual tier by default | 60,000 | 10,000 |
| Live workers, including relays | 256 | 256 |
| Workers with relay roles | 16 | 16 |
| File workload | 8 clients × 15 MiB | 8 clients × 15 MiB |
| Schedule | 8 hours, 30 s samples, 2 h restarts | Same |

The [directory test](../../src/stress.rs) builds a sparse graph and exercises pagination. The extra 60,000-user tier processes 60 rooms of 1,000 in sequence. Both transports still run the built-in tiers of 10, 100, 1,000 and 10,000. The extra tier defaults to TCP only. It consumes CPU and memory separately from the live stage. The gauges exclude its costs.

Both launchers request fanout 8, up to 32 transfer cycles and a 900-second activity interval. The 32-cycle script profiles start immediately on both runners so that the last action is scheduled before the eight-hour cutoff. At 256 live workers the ideal ring has 2,048 links and 4,096 endpoints. Actual connection counts can vary.

If **DONE** shows thousands of modeled workers, check the stop reason and planning limit in `simulator.stats`. The sweep projects the first 80% RAM or CPU crossing under the assumed costs. An earlier planning limit can come from relay slots, listeners or another budget. Neither number sets a limit on virtual directory users. The live runner accepts at most 256 workers.

## Check memory growth in a measured run

Choose **Soak CSV** and select one transport’s `live-soak.csv`. The browser analyzes it locally without changing model costs or sending the file to the server. To compare both transports from the repository root, set `run` to the directory printed by the script.

```sh
run=thematrix-stress-run/60000-XXXXXXXX
node tools/swarm-simulator/inspect-soak.mjs "$run/tcp/live-soak.csv" "$run/quic/live-soak.csv"
```

New logs identify the runner, transport, completed and scheduled cycles. The inspector reports elapsed time since the last recorded cycle increase. With older logs it uses changes in completed receipts as a proxy. Pass `THEMATRIX_STRESS_HEAP=1` to either launcher to add live and peak Rust allocations. Read the [memory audit](../../docs/stress-diagnostics.md#memory-audit) before interpreting a plateau.

The report shows current process RSS, anonymous and file-backed memory where available, and workload counters. It checks for a completion row and compares the lowest RSS in four consecutive groups of samples starting at sample 5. These windows can cover different amounts of activity. Compare equivalent idle periods after transfers and restarts. A plateau is consistent with cache warm-up or allocator reuse. A persistent rise in anonymous memory at comparable load warrants a [heap profile](../../docs/stress-diagnostics.md#reproducing-a-memory-growth-issue-with-a-profiler). RSS by itself cannot diagnose a leak.

The optional `THEMATRIX_STRESS_MAX_RSS_GROWTH_MIB` guard is unset by default. When enabled it checks current RSS growth above sample 5 and fails after five consecutive over-budget samples by default. Choose a budget from a comparable baseline. A successful soak alone does not establish bounded memory.

## Verification

```sh
node --test tools/swarm-simulator/simulator.test.mjs
```

Tests cover the ring formula against an explicit graph, command constraints, units, exhausted budgets, exact CPU and RAM thresholds, comparisons, script presets, measured CSV summaries and the local HTTP lifecycle. No network load test is required to run them.

The bundled Inter and DM Mono subsets are distributed with their SIL Open Font Licenses in `public/fonts`.
