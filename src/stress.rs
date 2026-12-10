//! Opt-in local large-swarm benchmark. This module is compiled only with
//! --features swarm-stress and is intentionally excluded from normal CI.

use std::{
    env,
    fs::{self, File},
    io::{BufWriter, Write},
    net::TcpListener,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    collections::HashSet,
};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::future::join_all;
use libp2p::PeerId;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::time::{sleep, timeout};

use crate::{
    crypto,
    discovery::{self, AnnouncementKind, VerifiedAnnouncement},
    dht::{self, DhtHandle},
    relay_directory,
    transfer::{self, FileOffer, TransferPhase},
};

#[derive(Clone)]
struct NodeSpec {
    index: usize,
    port: u16,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
    transport: String,
}

#[derive(Clone)]
struct StressNode {
    index: usize,
    port: u16,
    address: String,
    data_dir: PathBuf,
    handle: DhtHandle,
}

struct Settings {
    peers: usize,
    hours: u64,
    fanout: usize,
    transport: String,
    transfer_clients: usize,
    file_mib: usize,
    transfer_interval: Duration,
    restart_interval: Duration,
    directory_records: usize,
    root: PathBuf,
    output: PathBuf,
}

impl Settings {
    fn from_env() -> Result<Self> {
        let peers = number("THEMATRIX_STRESS_PEERS", 32usize)?;
        let hours = number("THEMATRIX_STRESS_HOURS", 8u64)?;
        let fanout = number("THEMATRIX_STRESS_FANOUT", 3usize)?;
        let transport = env::var("THEMATRIX_STRESS_TRANSPORT").unwrap_or_else(|_| "tcp".to_owned());
        let transfer_clients = number("THEMATRIX_STRESS_TRANSFER_CLIENTS", 8usize)?;
        let file_mib = number("THEMATRIX_STRESS_FILE_MIB", 4usize)?;
        let transfer_interval = Duration::from_secs(
            number("THEMATRIX_STRESS_TRANSFER_INTERVAL_MINUTES", 30u64)?.saturating_mul(60),
        );
        let restart_interval = Duration::from_secs(
            number("THEMATRIX_STRESS_RESTART_INTERVAL_MINUTES", 20u64)?.saturating_mul(60),
        );
        let directory_records = number("THEMATRIX_STRESS_DIRECTORY_RECORDS", 4096usize)?;
        let root = PathBuf::from(env::var("THEMATRIX_STRESS_DIR").unwrap_or_else(|_| "./thematrix-stress-run".to_owned()));
        let output = PathBuf::from(env::var("THEMATRIX_STRESS_OUTPUT")
            .unwrap_or_else(|_| root.join("stress.csv").to_string_lossy().into_owned()));

        if !(2..=256).contains(&peers) {
            bail!("THEMATRIX_STRESS_PEERS must be between 2 and 256");
        }
        if hours == 0 || hours > 168 {
            bail!("THEMATRIX_STRESS_HOURS must be between 1 and 168");
        }
        if fanout == 0 || fanout > 16 || fanout >= peers {
            bail!("THEMATRIX_STRESS_FANOUT must be between 1 and 16 and less than peer count");
        }
        if !matches!(transport.as_str(), "tcp" | "quic") {
            bail!("THEMATRIX_STRESS_TRANSPORT must be either tcp or quic");
        }
        if transfer_clients == 0 || transfer_clients >= peers {
            bail!("THEMATRIX_STRESS_TRANSFER_CLIENTS must be between 1 and peer count - 1");
        }
        if file_mib == 0 || file_mib > 128 {
            bail!("THEMATRIX_STRESS_FILE_MIB must be between 1 and 128");
        }
        if directory_records == 0 || directory_records > relay_directory::MAX_DIRECTORY_RECORDS {
            bail!("THEMATRIX_STRESS_DIRECTORY_RECORDS must be between 1 and {}", relay_directory::MAX_DIRECTORY_RECORDS);
        }
        Ok(Self {
            peers, hours, fanout, transport, transfer_clients, file_mib, transfer_interval,
            restart_interval, directory_records, root, output,
        })
    }
}

fn number<T: std::str::FromStr>(name: &str, default: T) -> Result<T> {
    match env::var(name) {
        Ok(value) => value.parse().map_err(|_| anyhow::anyhow!("{name} has invalid numeric value {value:?}")),
        Err(env::VarError::NotPresent) => Ok(default),
        Err(error) => Err(error.into()),
    }
}

fn free_tcp_port() -> Result<u16> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?
        .local_addr()?.port())
}

async fn start_node(spec: NodeSpec) -> Result<StressNode> {
    fs::create_dir_all(&spec.data_dir)?;
    fs::create_dir_all(&spec.downloads_dir)?;
    let handle = dht::start_offline_with_downloads_dir(
        spec.port,
        spec.data_dir.clone(),
        spec.downloads_dir,
        false,
    ).await.with_context(|| format!("start stress swarm node {}", spec.index))?;
    let peer_id = handle.local_peer_id().to_owned();
    let address = if spec.transport == "quic" {
        format!("/ip4/127.0.0.1/udp/{}/quic-v1/p2p/{peer_id}", spec.port)
    } else {
        format!("/ip4/127.0.0.1/tcp/{}/p2p/{peer_id}", spec.port)
    };
    Ok(StressNode { index: spec.index, port: spec.port, address, data_dir: spec.data_dir, handle })
}

async fn wait_for_listeners(nodes: &[StressNode]) -> Result<()> {
    timeout(Duration::from_secs(45), async {
        loop {
            let mut ready = true;
            for node in nodes {
                if tokio::net::TcpStream::connect(("127.0.0.1", node.port)).await.is_err() {
                    ready = false;
                    break;
                }
            }
            if ready { return; }
            sleep(Duration::from_millis(250)).await;
        }
    }).await.context("timed out waiting for all stress-node TCP listeners")?;
    Ok(())
}

async fn connect_sparse_overlay(nodes: &[StressNode], fanout: usize) -> Result<()> {
    // Build a sparse, undirected circulant topology. Every edge is explicitly
    // trusted at both ends and all connections use the production Noise/Yamux
    // or QUIC-enabled Swarm.
    for index in 0..nodes.len() {
        for offset in 1..=fanout {
            let target = (index + offset) % nodes.len();
            nodes[index].handle.add_bootstrap_address(nodes[target].address.clone()).await?;
            nodes[target].handle.add_bootstrap_address(nodes[index].address.clone()).await?;
        }
    }
    let expected = (fanout.saturating_mul(2)).min(nodes.len() - 1);
    timeout(Duration::from_secs(180), async {
        loop {
            let connected = nodes.iter()
                .filter(|node| node.handle.connected_peer_ids().len() >= expected)
                .count();
            if connected == nodes.len() { return; }
            sleep(Duration::from_secs(1)).await;
        }
    }).await.context("timed out waiting for sparse overlay convergence")?;
    Ok(())
}

fn build_offer(transfer_id: String, filename: String, bytes: &[u8]) -> Result<FileOffer> {
    let digest = hex::encode(Sha256::digest(bytes));
    let (key, nonce_prefix) = crypto::generate_transfer_material()?;
    let chunks = (bytes.len() as u64).max(1).div_ceil(transfer::CHUNK_SIZE as u64);
    let total_chunks = u32::try_from(chunks).context("stress file has too many chunks")?;
    let encrypted_bytes = (bytes.len() as u64)
        .checked_add(chunks.checked_mul(16).context("encrypted stress file length overflow")?)
        .context("encrypted stress file length overflow")?;
    let mut capability = [0_u8; 32];
    rand::rngs::OsRng.try_fill_bytes(&mut capability)
        .context("random source failed while creating stress transfer capability")?;
    let offer = FileOffer {
        protocol_version: 3,
        transfer_id,
        origin_room_id: None,
        filename,
        total_bytes: bytes.len() as u64,
        encrypted_bytes,
        total_chunks,
        sha256: digest,
        key_b64: STANDARD.encode(key.0),
        nonce_b64: STANDARD.encode(nonce_prefix),
        capability_b64: STANDARD.encode(capability),
    };
    transfer::validate_file_offer(&offer)?;
    Ok(offer)
}

async fn transfer_round(nodes: Vec<StressNode>, round: u64, clients: usize, file_mib: usize)
    -> Result<(usize, usize, f64)>
{
    let seed = &nodes[0];
    let size = file_mib.checked_mul(1024 * 1024).context("stress file size overflow")?;
    let payload = (0..size)
        .map(|index| ((index.wrapping_mul(31).wrapping_add(round as usize * 7)) % 251) as u8)
        .collect::<Vec<_>>();
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let filename = format!("thematrix-stress-{round}.bin");
    let offer = build_offer(transfer_id.clone(), filename.clone(), &payload)?;
    let source = seed.data_dir.join(format!("stress-source-{round}.bin"));
    tokio::fs::write(&source, &payload).await.context("write stress source file")?;
    let snapshot = transfer::create_downloaded_provider_snapshot(&seed.data_dir, &offer, &source)
        .await.context("create encrypted stress provider snapshot")?;
    seed.handle.advertise_file(offer.clone(), snapshot.clone()).await
        .context("advertise stress provider snapshot")?;

    // Let the provider publication enter Kademlia before consumers start lookup.
    sleep(Duration::from_secs(3)).await;
    let targets = nodes.iter().skip(1).take(clients).collect::<Vec<_>>();
    let mut started = Vec::new();
    let begun = Instant::now();
    for node in &targets {
        match node.handle.download_offer(offer.clone()).await {
            Ok(()) => started.push(node.index),
            Err(error) => tracing::warn!(node = node.index, %error, "stress transfer could not be queued"),
        }
    }
    let mut completed = 0usize;
    let mut failed = 0usize;
    let mut finished = HashSet::new();
    let deadline = Instant::now() + Duration::from_secs(180);
    while completed + failed < started.len() && Instant::now() < deadline {
        for index in &started {
            let node = &nodes[*index];
            let phase = node.handle.transfer_status_snapshot().into_iter()
                .find(|(_, update)| update.transfer_id == transfer_id)
                .map(|(_, update)| update.phase);
            match phase {
                Some(TransferPhase::Complete) if !finished.contains(index) => {
                    completed += 1;
                    finished.insert(*index);
                }
                Some(TransferPhase::Failed | TransferPhase::DiscoveryFailed | TransferPhase::Unavailable)
                    if !finished.contains(index) =>
                {
                    failed += 1;
                    finished.insert(*index);
                }
                _ => {}
            }
        }
        if completed + failed < started.len() { sleep(Duration::from_millis(500)).await; }
    }
    if completed + failed < started.len() {
        failed += started.len() - completed - failed;
    }
    let elapsed = begun.elapsed().as_secs_f64().max(0.001);
    let transferred = completed.saturating_mul(size);
    let mbps = transferred as f64 / elapsed / (1024.0 * 1024.0);
    let _ = seed.handle.stop_seeding(transfer_id.clone()).await;
    let _ = tokio::fs::remove_file(&source).await;
    let _ = tokio::fs::remove_file(&snapshot).await;
    Ok((completed, failed, mbps))
}

fn rss_megabytes() -> f64 {
    let Ok(status) = fs::read_to_string("/proc/self/status") else { return 0.0; };
    status.lines().find_map(|line| {
        let value = line.strip_prefix("VmRSS:")?.split_whitespace().next()?.parse::<u64>().ok()?;
        Some(value as f64 / 1024.0)
    }).unwrap_or(0.0)
}

fn directory_pagination_benchmark(record_count: usize) -> Result<(usize, u128, usize)> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut announcements = std::collections::HashMap::with_capacity(record_count);
    for index in 0..record_count {
        let peer = PeerId::random();
        let announcement = VerifiedAnnouncement {
            matrix_user_id: format!("@stress{index}:example.org"),
            peer_id: peer.to_string(),
            kind: AnnouncementKind::Announce,
            addresses: vec![format!("/ip4/192.0.2.1/tcp/4001/p2p/{peer}")],
            capabilities: vec!["kad".to_owned(), "relay".to_owned()],
            issued_at: now,
            expires_at: now + 900,
            relay_load: None,
            // The benchmark intentionally isolates snapshot building, bounded
            // JSON encoding and page traversal. Signature verification is tested
            // separately against actual Matrix-origin signed announcements.
            signed_announcement: format!("stress-signed-record-{index}"),
        };
        announcements.insert(peer, announcement);
    }
    let started = Instant::now();
    let snapshot = relay_directory::snapshot_for_room("!stress:example.org", &announcements, now);
    let mut cursor = 0usize;
    let mut page_count = 0usize;
    let mut records_seen = 0usize;
    loop {
        let path = format!("/v1/relay-directory?cursor={cursor}&tombstone_cursor=0&limit={}", relay_directory::MAX_DIRECTORY_PAGE_SIZE);
        let raw = relay_directory::handle_http_request(
            &relay_directory::build_http_request("GET", &path, ""),
            true,
            Some(snapshot.clone()),
        );
        let parsed = relay_directory::parse_http_response(&raw)?;
        let page: relay_directory::RelayDirectorySnapshot = serde_json::from_str(&parsed.body)?;
        page_count += 1;
        records_seen += page.records.len();
        match page.next_cursor {
            Some(next) => cursor = next,
            None => break,
        }
    }
    if records_seen != record_count {
        bail!("relay directory benchmark only paged {records_seen} of {record_count} records");
    }
    Ok((page_count, started.elapsed().as_millis(), records_seen))
}

fn csv_line(writer: &mut BufWriter<File>, line: &str) -> Result<()> {
    writeln!(writer, "{line}")?;
    writer.flush()?;
    Ok(())
}

pub async fn run() -> Result<()> {
    let settings = Settings::from_env()?;
    fs::create_dir_all(&settings.root)
        .with_context(|| format!("create stress data root {}", settings.root.display()))?;
    if let Some(parent) = settings.output.parent() { fs::create_dir_all(parent)?; }
    let mut writer = BufWriter::new(File::create(&settings.output)
        .with_context(|| format!("create stress CSV {}", settings.output.display()))?);
    csv_line(&mut writer, "utc_epoch,elapsed_seconds,peer_count,connections_total,connections_min,connections_avg,connections_max,seed_count,transfer_round,transfer_completed,transfer_failed,transfer_mib_per_second,directory_records,directory_pages,directory_benchmark_ms,rss_mib,restarted_node")?;

    let mut used_ports = HashSet::new();
    let specs = (0..settings.peers).map(|index| -> Result<NodeSpec> {
        let port = loop {
            let candidate = free_tcp_port()?;
            if used_ports.insert(candidate) { break candidate; }
        };
        Ok(NodeSpec {
            index,
            port,
            data_dir: settings.root.join(format!("peer-{index:04}/data")),
            downloads_dir: settings.root.join(format!("peer-{index:04}/downloads")),
            transport: settings.transport.clone(),
        })
    }).collect::<Result<Vec<_>>>()?;
    let starts = specs.into_iter().map(start_node).collect::<Vec<_>>();
    let mut nodes = Vec::with_capacity(settings.peers);
    for result in join_all(starts).await {
        nodes.push(result?);
    }
    nodes.sort_by_key(|node| node.index);
    wait_for_listeners(&nodes).await?;
    tracing::info!(peers = nodes.len(), fanout = settings.fanout, "all production libp2p stress nodes are listening");
    connect_sparse_overlay(&nodes, settings.fanout).await?;
    tracing::info!(peer_count = nodes.len(), "sparse peer overlay reached its configured minimum degree");

    let (directory_pages, directory_ms, directory_records) =
        directory_pagination_benchmark(settings.directory_records)?;
    tracing::info!(records = directory_records, pages = directory_pages, elapsed_ms = directory_ms,
        "relay-directory synthetic pagination benchmark completed");

    let run_started = Instant::now();
    let deadline = run_started + Duration::from_secs(settings.hours.saturating_mul(3600));
    let mut sample_interval = tokio::time::interval(Duration::from_secs(30));
    let mut next_transfer = Instant::now();
    let mut next_restart = Instant::now() + settings.restart_interval;
    let mut transfer_round_id = 0u64;
    let mut last_transfer = (0usize, 0usize, 0.0f64);
    let mut restarted_node = -1isize;
    let mut round_task: Option<tokio::task::JoinHandle<Result<(usize, usize, f64)>>> = None;
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        tokio::select! {
            _ = sample_interval.tick() => {
                let counts = nodes.iter().map(|node| node.handle.connected_peer_ids().len()).collect::<Vec<_>>();
                let total: usize = counts.iter().sum();
                let minimum = counts.iter().copied().min().unwrap_or(0);
                let maximum = counts.iter().copied().max().unwrap_or(0);
                let average = total as f64 / counts.len().max(1) as f64;
                let seeds: usize = nodes.iter().map(|node| node.handle.seeded_files().len()).sum();
                let epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                csv_line(&mut writer, &format!(
                    "{epoch},{:.1},{},{total},{minimum},{average:.2},{maximum},{seeds},{transfer_round_id},{},{},{:.3},{directory_records},{directory_pages},{directory_ms},{:.1},{restarted_node}",
                    run_started.elapsed().as_secs_f64(), nodes.len(), last_transfer.0, last_transfer.1,
                    last_transfer.2, rss_megabytes(),
                ))?;
                tracing::info!(elapsed_hours = run_started.elapsed().as_secs_f64() / 3600.0,
                    connected_total = total, connected_min = minimum, connected_avg = average,
                    connected_max = maximum, seeds, rss_mib = rss_megabytes(),
                    "large-swarm stress sample");
            }
            _ = sleep_until(deadline) => break,
            _ = &mut ctrl_c => {
                tracing::warn!("stress run interrupted by Ctrl+C; writing final metrics and shutting down nodes");
                break;
            }
            _ = sleep_until(next_transfer), if round_task.is_none() => {
                transfer_round_id = transfer_round_id.saturating_add(1);
                let nodes_snapshot = nodes.clone();
                let round = transfer_round_id;
                let clients = settings.transfer_clients.min(nodes.len() - 1);
                let file_mib = settings.file_mib;
                // The round runs as a tracked task so connection sampling and
                // restart scheduling continue while transfers are active.
                round_task = Some(tokio::spawn(async move {
                    transfer_round(nodes_snapshot, round, clients, file_mib).await
                }));
                next_transfer = Instant::now() + settings.transfer_interval;
            }
            _ = sleep_until(next_restart), if settings.restart_interval.as_secs() > 0 && round_task.is_none() => {
                let index = (transfer_round_id as usize) % nodes.len();
                nodes[index].handle.shutdown().await
                    .with_context(|| format!("shutdown stress node {index} for restart"))?;
                let spec = NodeSpec {
                    index,
                    port: nodes[index].port,
                    data_dir: nodes[index].data_dir.clone(),
                    downloads_dir: settings.root.join(format!("peer-{index:04}/downloads")),
                    transport: settings.transport.clone(),
                };
                let replacement = start_node(spec).await?;
                nodes[index] = replacement;
                for offset in 1..=settings.fanout {
                    let target = (index + offset) % nodes.len();
                    nodes[index].handle.add_bootstrap_address(nodes[target].address.clone()).await?;
                    nodes[target].handle.add_bootstrap_address(nodes[index].address.clone()).await?;
                }
                restarted_node = index as isize;
                tracing::info!(node = index, "restarted a stress node using its persistent peer and PQC identity");
                next_restart = Instant::now() + settings.restart_interval;
            }
        }

        if let Some(task) = round_task.as_ref() {
            if task.is_finished() {
                let completed = round_task.take().expect("tracked stress transfer task").await
                    .context("stress transfer task panicked")??;
                last_transfer = completed;
                tracing::info!(round = transfer_round_id, completed = completed.0, failed = completed.1,
                    aggregate_mib_per_second = completed.2, "stress transfer round finished");
            }
        }
    }

    if let Some(task) = round_task.take() {
        match task.await {
            Ok(Ok(result)) => last_transfer = result,
            Ok(Err(error)) => tracing::warn!(%error, "final stress transfer round failed"),
            Err(error) => tracing::warn!(%error, "final stress transfer task panicked"),
        }
    }
    for node in &nodes {
        if let Err(error) = node.handle.shutdown().await {
            tracing::warn!(node = node.index, %error, "could not gracefully stop stress node");
        }
    }
    tracing::info!(output = %settings.output.display(), elapsed_hours = run_started.elapsed().as_secs_f64() / 3600.0,
        "large-swarm stress run complete");
    Ok(())
}

async fn sleep_until(deadline: Instant) {
    tokio::time::sleep(deadline.saturating_duration_since(Instant::now())).await;
}
