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

The simulator does not allocate projected resources, create libp2p swarms or execute shell commands. Only the local machine snapshot is measured. All per-node costs and capacity figures are hypotheses. A peer limit here is not a production benchmark.

- **Whole swarm** models one host with all live runtimes, including current RAM and CPU use. **One node** models one role in an otherwise remote swarm, using an available RAM budget. The chosen role, degree, visible directory entries and transfer workload determine its cost. A constant fanout can support a large modeled population with relatively few local links.
- **View limits** separates machine constraints from relay slots and the selected link cap. The planning limit includes every relevant budget and the adjustable reserve. It can be much lower than the RAM/CPU stopping point. At exactly 80% with a 20% reserve a budget still fits, even though the sweep stops.
- **Model assumptions** exposes all coefficients and equations. Defaults include two relay roles, 128 slots per relay, a hypothetical 25% relay share, 16 MiB per runtime, 64 KiB per endpoint, 4 KiB per known peer, 10% directory visibility, 3 millicores per runtime, 50 microcores per endpoint and 1 millicore per Mbps. Replace the hypothetical costs with measurements for the intended hardware and workload. The model omits allocator growth, disk contention, burst queues, admission failures and reconnect spikes.
- Select or search a peer to see its role and immediate ring neighbors. Drag to rotate. Keyboard controls include arrow keys, plus, minus, Enter and Escape. The drawing samples large populations. Resource calculations always use the full configuration.
- **Compare** keeps two separate configurations. **Export stats** includes both when comparing. The local auto-run file contains the selected run. No data is sent to a remote server.
- **Stress commands** shows the exact runner inputs and any changes needed for the [Rust harness](../../src/stress.rs). Live runs accept at most 256 nodes, fanout 8 and one client per fanout slot. Larger targets use virtual directory and topology milestones. Running the generated command is a separate operation. Consult [large-swarm stress](../../docs/large-swarm-stress.md) before doing so.

## Verification

```sh
node --test tools/swarm-simulator/simulator.test.mjs
```

Tests cover the ring formula against an explicit graph, command constraints, units, exhausted budgets, exact CPU and RAM thresholds, comparisons and the local HTTP lifecycle. No network load test is required to run them.

The bundled Inter and DM Mono subsets are distributed with their SIL Open Font Licenses in `public/fonts`.
