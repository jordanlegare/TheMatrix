//! Manual multi-process swarm load test. This target is feature-gated and ignored.
//! Standard GitHub CI does not enable swarm-stress, so it is neither compiled
//! nor run by the normal all-targets check.
//!
//! Run locally with:
//! cargo test --no-default-features --features "process-test swarm-stress" \
//!   --test large_swarm_stress -- --ignored --nocapture

use std::{
    fs,
    io::Write as _,
    net::TcpListener,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::{sleep, timeout},
};

const EVENT_PREFIX: &str = "THEMATRIX_PRODUCTION_P2P_EVENT ";

struct Worker {
    index: usize,
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    peer_id: String,
    address: String,
}

impl Worker {
    async fn spawn(index: usize, port: u16, data_dir: PathBuf, downloads_dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&data_dir)?;
        fs::create_dir_all(&downloads_dir)?;
        let mut child = Command::new(env!("CARGO_BIN_EXE_thematrix"))
            .arg("--p2p-runtime-test-worker")
            .env("THEMATRIX_PROCESS_TEST_DATA_DIR", &data_dir)
            .env("THEMATRIX_PROCESS_TEST_DOWNLOADS_DIR", &downloads_dir)
            .env("THEMATRIX_PROCESS_TEST_LISTEN_PORT", port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("spawn TheMatrix production P2P worker process")?;
        let stdin = child.stdin.take().context("open stress-worker stdin")?;
        let stdout = child.stdout.take().context("open stress-worker stdout")?;
        let mut worker = Self {
            index, child, stdin, stdout: BufReader::new(stdout).lines(),
            peer_id: String::new(), address: String::new(),
        };
        let ready = worker.next_event_type("ready", Duration::from_secs(30)).await?;
        worker.peer_id = ready["peer_id"].as_str().context("ready event omitted peer_id")?.to_owned();
        worker.address = ready["tcp_address"].as_str().context("ready event omitted tcp_address")?.to_owned();
        Ok(worker)
    }

    async fn send(&mut self, command: Value) -> Result<()> {
        let mut encoded = serde_json::to_vec(&command)?;
        encoded.push(b'\n');
        timeout(Duration::from_secs(10), async {
            self.stdin.write_all(&encoded).await?;
            self.stdin.flush().await
        }).await.context("timed out writing stress command")??;
        Ok(())
    }

    async fn next_event(&mut self, limit: Duration) -> Result<Value> {
        let line = timeout(limit, self.stdout.next_line()).await
            .context("timed out waiting for stress-worker event")??
            .context("stress worker exited before emitting the expected event")?;
        let payload = line.strip_prefix(EVENT_PREFIX)
            .context("stress worker emitted an unexpected stdout line")?;
        serde_json::from_str(payload).context("decode stress-worker event")
    }

    async fn next_event_type(&mut self, event_type: &str, limit: Duration) -> Result<Value> {
        let deadline = Instant::now() + limit;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                bail!("stress worker {} did not emit event {event_type}", self.index);
            }
            let event = self.next_event(remaining).await?;
            if event["type"] == event_type { return Ok(event); }
            if event["type"] == "fatal" {
                bail!("stress worker {} failed: {}", self.index, event["error"]);
            }
        }
    }

    async fn stop(mut self) -> Result<()> {
        let _ = self.send(json!({"command":"shutdown"})).await;
        match timeout(Duration::from_secs(15), self.child.wait()).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => {
                self.child.start_kill()?;
                let _ = self.child.wait().await;
                bail!("stress worker {} did not shut down gracefully", self.index)
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) { let _ = self.child.start_kill(); }
}

fn env_usize(name: &str, default: usize) -> Result<usize> {
    match std::env::var(name) {
        Ok(value) => value.parse().with_context(|| format!("{name} must be an integer")),
        Err(_) => Ok(default),
    }
}
fn env_u64(name: &str, default: u64) -> Result<u64> {
    match std::env::var(name) {
        Ok(value) => value.parse().with_context(|| format!("{name} must be an integer")),
        Err(_) => Ok(default),
    }
}
fn reserve_tcp_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("reserve an ephemeral TCP/QUIC port")?;
    Ok(listener.local_addr()?.port())
}
#[cfg(target_os = "linux")]
fn process_rss_bytes(pid: u32) -> u64 {
    let path = format!("/proc/{pid}/status");
    let Ok(status) = fs::read_to_string(path) else { return 0; };
    status.lines().find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0).saturating_mul(1024)
}
#[cfg(not(target_os = "linux"))]
fn process_rss_bytes(_pid: u32) -> u64 { 0 }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual overnight multi-process swarm stress test; opt in with --ignored"]
async fn overnight_large_swarm_connectivity_churn_and_memory() -> Result<()> {
    let nodes_count = env_usize("THEMATRIX_SWARM_NODES", 64)?;
    let fanout = env_usize("THEMATRIX_SWARM_FANOUT", 4)?;
    let hours = env_u64("THEMATRIX_SWARM_HOURS", 8)?;
    let sample_secs = env_u64("THEMATRIX_SWARM_SAMPLE_SECS", 30)?;
    let restart_every = env_u64("THEMATRIX_SWARM_RESTART_EVERY_SECS", 1_800)?;
    if nodes_count < 3 || fanout == 0 || fanout * 2 >= nodes_count {
        bail!("require at least 3 nodes and 0 < fanout < nodes/2");
    }
    if hours == 0 || sample_secs == 0 {
        bail!("THEMATRIX_SWARM_HOURS and THEMATRIX_SWARM_SAMPLE_SECS must be nonzero");
    }

    let epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let root = std::env::current_dir()?.join("target").join("swarm-stress").join(format!("run-{epoch}"));
    fs::create_dir_all(&root)?;
    let log_path = root.join("samples.jsonl");
    let mut log = fs::File::create(&log_path)?;
    writeln!(log, "{{\"event\":\"start\",\"nodes\":{nodes_count},\"fanout\":{fanout},\"hours\":{hours},\"sample_secs\":{sample_secs},\"restart_every_secs\":{restart_every}}}")?;
    log.flush()?;

    println!("Starting {nodes_count} independent nodes; fanout={fanout}; duration={hours}h; sample={sample_secs}s");
    println!("Stress log: {}", log_path.display());

    let mut nodes = Vec::with_capacity(nodes_count);
    let mut ports = Vec::with_capacity(nodes_count);
    for index in 0..nodes_count {
        let port = reserve_tcp_port()?;
        let root = root.join(format!("node-{index:05}"));
        let worker = Worker::spawn(index, port, root.join("data"), root.join("downloads")).await?;
        ports.push(port);
        nodes.push(worker);
        if (index + 1) % 16 == 0 || index + 1 == nodes_count {
            println!("Started {}/{} nodes", index + 1, nodes_count);
        }
    }

    // Symmetric sparse ring/chord links. Each edge is initiated from both ends;
    // topology size remains O(nodes * fanout), not a full O(nodes^2) mesh.
    for index in 0..nodes_count {
        for offset in 1..=fanout {
            let peer_index = (index + offset) % nodes_count;
            let peer_address = nodes[peer_index].address.clone();
            let reverse_address = nodes[index].address.clone();
            nodes[index].send(json!({"command":"bootstrap","address":peer_address})).await?;
            nodes[peer_index].send(json!({"command":"bootstrap","address":reverse_address})).await?;
        }
    }
    println!("Configured sparse peer topology; waiting for connection convergence");

    let duration = Duration::from_secs(hours.saturating_mul(3_600));
    let sample_interval = Duration::from_secs(sample_secs);
    let started = Instant::now();
    let mut next_restart = if restart_every == 0 { None } else { Some(Duration::from_secs(restart_every)) };
    let mut sample_index = 0_u64;
    let mut minimum_neighbors = usize::MAX;
    let mut total_connection_samples = 0_u64;
    let mut connection_samples = 0_u64;
    let mut restart_index = 0usize;

    while started.elapsed() < duration {
        if let Some(restart_at) = next_restart && started.elapsed() >= restart_at {
            let index = restart_index % nodes_count;
            let expected_peer_id = nodes[index].peer_id.clone();
            println!("Restarting node {index} to exercise persisted identity and reconnect");
            let old = nodes.remove(index);
            old.stop().await?;
            let node_root = root.join(format!("node-{index:05}"));
            let restarted = Worker::spawn(index, ports[index], node_root.join("data"), node_root.join("downloads")).await?;
            if restarted.peer_id != expected_peer_id {
                bail!("node {index} changed Peer ID across restart: {expected_peer_id} -> {}", restarted.peer_id);
            }
            nodes.insert(index, restarted);
            writeln!(log, "{{\"event\":\"restart\",\"node\":{index},\"peer_id\":\"{expected_peer_id}\",\"elapsed_secs\":{}}}", started.elapsed().as_secs())?;
            log.flush()?;
            restart_index = restart_index.saturating_add(1);
            next_restart = Some(restart_at + Duration::from_secs(restart_every));
        }

        for worker in &mut nodes {
            worker.send(json!({"command":"network_snapshot"})).await?;
        }
        let mut node_samples = Vec::with_capacity(nodes_count);
        for worker in &mut nodes {
            let snapshot = worker.next_event_type("network_snapshot", Duration::from_secs(30)).await?;
            let count = snapshot["connected_peer_count"].as_u64().unwrap_or(0) as usize;
            minimum_neighbors = minimum_neighbors.min(count);
            total_connection_samples = total_connection_samples.saturating_add(count as u64);
            connection_samples = connection_samples.saturating_add(1);
            let pid = worker.child.id().unwrap_or_default();
            node_samples.push(json!({
                "node": worker.index,
                "pid": pid,
                "peer_id": worker.peer_id,
                "connected_peer_count": count,
                "rss_bytes": process_rss_bytes(pid),
                "room_seeded_file_count": snapshot["room_seeded_file_count"],
                "relay_directory_record_count": snapshot["relay_directory_record_count"],
            }));
        }

        sample_index = sample_index.saturating_add(1);
        let elapsed_secs = started.elapsed().as_secs();
        let record = json!({"event":"sample","sample":sample_index,"elapsed_secs":elapsed_secs,"connected_peers":node_samples});
        writeln!(log, "{record}")?;
        log.flush()?;
        if sample_index == 1 || sample_index % 10 == 0 {
            let avg = if connection_samples == 0 { 0.0 } else { total_connection_samples as f64 / connection_samples as f64 };
            println!("sample={sample_index} elapsed={}h{}m minimum_neighbors={minimum_neighbors} average_neighbors={avg:.2}",
                elapsed_secs / 3600, (elapsed_secs % 3600) / 60);
        }
        sleep(sample_interval.min(duration.saturating_sub(started.elapsed()))).await;
    }

    if minimum_neighbors == 0 {
        bail!("at least one node lost all authorized P2P connections during the stress window");
    }
    let average_neighbors = if connection_samples == 0 { 0.0 } else {
        total_connection_samples as f64 / connection_samples as f64
    };
    writeln!(log, "{{\"event\":\"complete\",\"samples\":{sample_index},\"minimum_neighbors\":{minimum_neighbors},\"average_neighbors\":{average_neighbors:.3}}}")?;
    log.flush()?;
    println!("Completed {hours}h swarm test: samples={sample_index}, minimum_neighbors={minimum_neighbors}, average_neighbors={average_neighbors:.2}");

    while let Some(worker) = nodes.pop() { worker.stop().await?; }
    Ok(())
}
