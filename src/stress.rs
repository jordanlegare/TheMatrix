//! Opt-in, staged large-swarm stress harness.
//!
//! The 10/100/1,000/10,000 stages build virtual room-peer populations and
//! exercise the production directory serializer, bounded HTTP API, pagination,
//! and sparse-topology invariants. A separate small live stage starts real
//! libp2p workers and tests signed room snapshots, encrypted transfer, and
//! restart recovery. The 10,000 stage is not represented as 10,000 OS processes
//! or live sockets; the final report labels both test classes separately.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    env,
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::future::join_all;
use libp2p::PeerId;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{sleep, timeout};

use crate::{
    crypto,
    discovery::{AnnouncementKind, VerifiedAnnouncement},
    dht::{self, DhtHandle},
    relay_directory::{self, RelayDirectoryTombstone},
    transfer::{self, FileOffer, TransferPhase},
};

#[cfg(feature = "stress-core")]
#[path = "stress_core.rs"]
pub mod core;

#[cfg(feature = "stress-heap")]
#[path = "stress_heap.rs"]
mod heap;

fn heap_bytes() -> (String, String) {
    #[cfg(feature = "stress-heap")]
    {
        let (live, peak) = heap::snapshot();
        (live.to_string(), peak.to_string())
    }
    #[cfg(not(feature = "stress-heap"))]
    (String::new(), String::new())
}

pub(crate) fn checkpoint(phase: &str, cycle: usize) {
    #[cfg(feature = "stress-heap")]
    {
        let (live, peak) = heap::snapshot();
        let r = ResourceSnapshot::capture();
        let tasks = tokio::runtime::Handle::try_current().ok()
            .map(|handle| handle.metrics().num_alive_tasks());
        println!("[STRESS MEMORY] phase={phase} cycle={cycle} rust_live_bytes={live} rust_peak_bytes={peak} rss_mib={:?} anonymous_mib={:?} runtime_tasks={tasks:?}", r.rss_mib, r.anonymous_rss_mib);
    }
    #[cfg(not(feature = "stress-heap"))]
    let _ = (phase, cycle);
}

// The transport can still have tasks draining when the worker returns.
// Observe that separately from dropping the runtime, without extending any
// shutdown deadline or changing its result.
async fn observe_shutdown() {
    #[cfg(feature = "stress-heap")]
    {
        checkpoint("workers_stopped", 0);
        sleep(Duration::from_secs(3)).await;
        checkpoint("three_seconds_after_stop", 0);
    }
}

const SCALE_MILESTONES: [usize; 4] = [10, 100, 1_000, 10_000];
const MAX_SIMULATED_USERS: usize = 1_000_000;
const USERS_PER_SIMULATED_ROOM: usize = 1_000;
const STRESS_ROOM_ID: &str = "!thematrix-large-swarm-stress:example.org";
const SYNTHETIC_TOMBSTONE_RATIO: usize = 10;
const LIVE_NODE_START_BATCH_SIZE: usize = 8;
const LIVE_NODE_LISTENER_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Clone)]
struct NodeSpec {
    index: usize,
    port: u16,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
    transport: String,
    relay_server: bool,
}

struct StressNode {
    index: usize,
    address: String,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
    relay_server: bool,
    handle: DhtHandle,
    #[cfg(feature = "stress-core")]
    owner: Option<crate::OfflineLifecycle>,
}

impl StressNode {
    async fn request_file(&self, offer: &FileOffer, provider: &str, manual: bool) -> Result<()> {
        #[cfg(feature = "stress-core")]
        if self.owner.is_some() {
            let action = if manual { "manual" } else { "download" };
            self.sdk(action, provider, Some(offer), offer.total_bytes).await?;
            return Ok(());
        }
        if manual {
            self.handle.download_offer(offer.clone()).await
        } else {
            self.handle.download_offer_from_room_peers(
                offer.clone(), STRESS_ROOM_ID.to_owned(), vec![provider.to_owned()],
            ).await
        }
    }

    async fn discover(&self, offer: &FileOffer) -> Result<()> {
        #[cfg(feature = "stress-core")]
        if self.owner.is_some() {
            self.sdk("discover", "", Some(offer), 0).await?;
            return Ok(());
        }
        self.handle.discover_providers(offer.clone()).await
    }

    async fn cancel(&self, offer: &FileOffer) -> Result<bool> {
        #[cfg(feature = "stress-core")]
        if self.owner.is_some() {
            return self.sdk("cancel", "", Some(offer), 0).await;
        }
        self.handle.cancel_download(offer.transfer_id.clone()).await
    }

    async fn unseed(&self, offer: &FileOffer) -> Result<bool> {
        #[cfg(feature = "stress-core")]
        if self.owner.is_some() {
            return self.sdk("stop_seeding", "", Some(offer), 0).await;
        }
        self.handle.stop_seeding(offer.transfer_id.clone()).await
    }

    async fn block(&self, peer: &str, blocked: bool) -> Result<()> {
        #[cfg(feature = "stress-core")]
        if self.owner.is_some() {
            self.sdk(if blocked { "block" } else { "unblock" }, peer, None, 0).await?;
            return Ok(());
        }
        self.handle.set_peer_blocked(peer.to_owned(), blocked).await
    }

    async fn stop(&mut self) -> Result<()> {
        #[cfg(feature = "stress-core")]
        if let Some(engine) = self.owner.as_mut() {
            engine.suspend().await?;
            return Ok(());
        }
        self.handle.shutdown().await
    }
}

struct Settings {
    short_check: bool,
    live_nodes: usize,
    fanout: usize,
    transport: String,
    transfer_clients: usize,
    file_mib: usize,
    relay_nodes: usize,
    transfer_cycles: usize,
    activity_interval_secs: u64,
    max_rss_growth_mib: Option<f64>,
    max_growth_consecutive_samples: usize,
    soak_hours: u64,
    sample_secs: u64,
    restart_every_secs: u64,
    root: PathBuf,
    csv_output: PathBuf,
    report_output: PathBuf,
    soak_csv_output: PathBuf,
    worker_csv_output: PathBuf,
}

impl Settings {
    fn from_env() -> Result<Self> {
        let live_nodes = number("THEMATRIX_STRESS_LIVE_NODES", 10usize)?;
        let fanout_default = 3usize.min(live_nodes.saturating_sub(1));
        let fanout = number("THEMATRIX_STRESS_FANOUT", fanout_default)?;
        let transport = env::var("THEMATRIX_STRESS_TRANSPORT").unwrap_or_else(|_| "tcp".to_owned());
        let transfer_clients_default = 3usize.min(fanout);
        let transfer_clients = number("THEMATRIX_STRESS_TRANSFER_CLIENTS", transfer_clients_default)?;
        let file_mib = number("THEMATRIX_STRESS_FILE_MIB", 1usize)?;
        let relay_nodes_default = 2usize.min(live_nodes.saturating_sub(1));
        let relay_nodes = number("THEMATRIX_STRESS_RELAY_NODES", relay_nodes_default)?;
        let transfer_cycles = number("THEMATRIX_STRESS_TRANSFER_CYCLES", 5usize)?;
        let activity_interval_secs = number("THEMATRIX_STRESS_ACTIVITY_INTERVAL_SECS", 900_u64)?;
        let max_rss_growth_mib = match env::var("THEMATRIX_STRESS_MAX_RSS_GROWTH_MIB") {
            Ok(value) => {
                let parsed = value.parse::<f64>()
                    .map_err(|_| anyhow::anyhow!("THEMATRIX_STRESS_MAX_RSS_GROWTH_MIB has invalid numeric value {value:?}"))?;
                if !parsed.is_finite() || parsed <= 0.0 {
                    bail!("THEMATRIX_STRESS_MAX_RSS_GROWTH_MIB must be a finite positive number when set");
                }
                Some(parsed)
            }
            Err(env::VarError::NotPresent) => None,
            Err(error) => return Err(error.into()),
        };
        let max_growth_consecutive_samples = number("THEMATRIX_STRESS_MAX_GROWTH_CONSECUTIVE_SAMPLES", 5usize)?;
        let soak_hours = number("THEMATRIX_STRESS_HOURS", 8_u64)?;
        let sample_secs = number("THEMATRIX_STRESS_SAMPLE_SECS", 30_u64)?;
        let restart_every_secs = number("THEMATRIX_STRESS_RESTART_EVERY_SECS", 1_800_u64)?;
        let root = PathBuf::from(env::var("THEMATRIX_STRESS_DIR")
            .unwrap_or_else(|_| "./thematrix-stress-run".to_owned()));
        let csv_output = PathBuf::from(env::var("THEMATRIX_STRESS_OUTPUT")
            .unwrap_or_else(|_| root.join("milestones.csv").to_string_lossy().into_owned()));
        let report_output = PathBuf::from(env::var("THEMATRIX_STRESS_REPORT")
            .unwrap_or_else(|_| csv_output.with_extension("md").to_string_lossy().into_owned()));
        let soak_csv_output = PathBuf::from(env::var("THEMATRIX_STRESS_SOAK_OUTPUT")
            .unwrap_or_else(|_| root.join("live-soak.csv").to_string_lossy().into_owned()));
        let worker_csv_output = PathBuf::from(env::var("THEMATRIX_STRESS_WORKER_OUTPUT")
            .unwrap_or_else(|_| root.join("live-workers.csv").to_string_lossy().into_owned()));

        if !(2..=256).contains(&live_nodes) {
            bail!("THEMATRIX_STRESS_LIVE_NODES must be between 2 and 256");
        }
        if fanout == 0 || fanout > 8 || fanout >= live_nodes {
            bail!("THEMATRIX_STRESS_FANOUT must be between 1 and 8 and less than live-node count");
        }
        if !matches!(transport.as_str(), "tcp" | "quic") {
            bail!("THEMATRIX_STRESS_TRANSPORT must be either tcp or quic");
        }
        if transfer_clients == 0 || transfer_clients > fanout {
            bail!("THEMATRIX_STRESS_TRANSFER_CLIENTS must be between 1 and fanout so every consumer has a direct seed route");
        }
        if file_mib == 0 || file_mib > 32 {
            bail!("THEMATRIX_STRESS_FILE_MIB must be between 1 and 32");
        }
        if relay_nodes >= live_nodes {
            bail!("THEMATRIX_STRESS_RELAY_NODES must be less than live-node count (0 disables relay-server roles)");
        }
        if transfer_cycles == 0 || transfer_cycles > 1_000 {
            bail!("THEMATRIX_STRESS_TRANSFER_CYCLES must be between 1 and 1000");
        }
        if max_growth_consecutive_samples == 0 || max_growth_consecutive_samples > 100 {
            bail!("THEMATRIX_STRESS_MAX_GROWTH_CONSECUTIVE_SAMPLES must be between 1 and 100");
        }
        if !(1..=168).contains(&soak_hours) {
            bail!("THEMATRIX_STRESS_HOURS must be between 1 and 168");
        }
        if !(1..=3_600).contains(&sample_secs) {
            bail!("THEMATRIX_STRESS_SAMPLE_SECS must be between 1 and 3600");
        }
        Ok(Self {
            short_check: false, live_nodes, fanout, transport, transfer_clients, file_mib,
            relay_nodes, transfer_cycles, activity_interval_secs,
            max_rss_growth_mib, max_growth_consecutive_samples,
            soak_hours, sample_secs, restart_every_secs, root,
            csv_output, report_output, soak_csv_output, worker_csv_output,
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

#[derive(Debug, Clone, Copy, Default)]
struct ResourceSnapshot {
    rss_mib: Option<f64>,
    anonymous_rss_mib: Option<f64>,
    file_rss_mib: Option<f64>,
    virtual_size_mib: Option<f64>,
    cgroup_memory_mib: Option<f64>,
    high_water_rss_mib: Option<f64>,
    open_fds: Option<usize>,
    threads: Option<usize>,
    cpu_ticks: Option<u64>,
}

impl ResourceSnapshot {
    fn capture() -> Self {
        #[cfg(target_os = "linux")]
        {
            let status = fs::read_to_string("/proc/self/status").ok();
            let field_mib = |name: &str| -> Option<f64> {
                let value = status.as_ref()?.lines().find_map(|line| {
                    let value = line.strip_prefix(name)?.split_whitespace().next()?;
                    value.parse::<u64>().ok()
                })?;
                Some(value as f64 / 1024.0)
            };
            let field_usize = |name: &str| -> Option<usize> {
                status.as_ref()?.lines().find_map(|line| {
                    line.strip_prefix(name)?.split_whitespace().next()?.parse::<usize>().ok()
                })
            };
            let open_fds = fs::read_dir("/proc/self/fd").ok()
                .map(|entries| entries.filter_map(std::result::Result::ok).count());
            let cpu_ticks = fs::read_to_string("/proc/self/stat").ok().and_then(|stat| {
                let fields = stat.rsplit_once(')')?.1.split_whitespace().collect::<Vec<_>>();
                let user = fields.get(11)?.parse::<u64>().ok()?;
                let system = fields.get(12)?.parse::<u64>().ok()?;
                Some(user.saturating_add(system))
            });
            // cgroup v2 includes sibling processes in the same cgroup, if any.
            // It is contextual telemetry, not a per-process heap measurement.
            let cgroup_memory_mib = fs::read_to_string("/sys/fs/cgroup/memory.current").ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(|bytes| bytes as f64 / (1024.0 * 1024.0));
            Self {
                rss_mib: field_mib("VmRSS:"),
                anonymous_rss_mib: field_mib("RssAnon:"),
                file_rss_mib: field_mib("RssFile:"),
                virtual_size_mib: field_mib("VmSize:"),
                cgroup_memory_mib,
                high_water_rss_mib: field_mib("VmHWM:"),
                open_fds,
                threads: field_usize("Threads:"),
                cpu_ticks,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::default()
        }
    }
}

#[derive(Debug, Clone)]
struct MilestoneMetrics {
    peers: usize,
    edges: usize,
    min_degree: usize,
    average_degree: f64,
    max_degree: usize,
    directory_records: usize,
    tombstones: usize,
    pages: usize,
    response_bytes: usize,
    elapsed_ms: u128,
    records_per_second: f64,
    resources_before: ResourceSnapshot,
    resources_after: ResourceSnapshot,
}

fn build_sparse_topology(peer_count: usize, fanout: usize) -> Vec<HashSet<usize>> {
    let mut graph = vec![HashSet::new(); peer_count];
    for peer in 0..peer_count {
        for offset in 1..=fanout.min(peer_count.saturating_sub(1)) {
            let neighbor = (peer + offset) % peer_count;
            if neighbor != peer {
                graph[peer].insert(neighbor);
                graph[neighbor].insert(peer);
            }
        }
    }
    graph
}

fn topology_metrics(graph: &[HashSet<usize>]) -> Result<(usize, usize, f64, usize)> {
    if graph.is_empty() {
        bail!("empty synthetic swarm topology");
    }
    let mut visited = vec![false; graph.len()];
    let mut queue = VecDeque::from([0usize]);
    visited[0] = true;
    while let Some(peer) = queue.pop_front() {
        for neighbor in &graph[peer] {
            if !visited[*neighbor] {
                visited[*neighbor] = true;
                queue.push_back(*neighbor);
            }
        }
    }
    let connected = visited.iter().filter(|seen| **seen).count();
    if connected != graph.len() {
        bail!("synthetic overlay is disconnected: reached {connected} of {} peers", graph.len());
    }
    let min_degree = graph.iter().map(HashSet::len).min().unwrap_or(0);
    let max_degree = graph.iter().map(HashSet::len).max().unwrap_or(0);
    let degree_sum: usize = graph.iter().map(HashSet::len).sum();
    if min_degree == 0 {
        bail!("synthetic overlay contains a peer with no connections");
    }
    let edges = degree_sum / 2;
    Ok((edges, min_degree, degree_sum as f64 / graph.len() as f64, max_degree))
}

fn synthetic_announcement(index: usize, now: u64) -> (PeerId, VerifiedAnnouncement) {
    let peer = PeerId::random();
    let announcement = VerifiedAnnouncement {
        matrix_user_id: format!("@stress-{index}:example.org"),
        peer_id: peer.to_string(),
        kind: AnnouncementKind::Announce,
        addresses: vec![format!("/ip4/192.0.2.1/tcp/4001/p2p/{peer}")],
        capabilities: vec!["kad".to_owned(), "file-transfer".to_owned(), "relay".to_owned()],
        issued_at: now,
        expires_at: now + 900,
        relay_load: None,
        // Synthetic placeholders measure directory capacity and serialization.
        // They are not crypto-valid; the real-node phase verifies signed messages.
        signed_announcement: format!("THEMATRIX_DISCOVERY/1 {}", "s".repeat(2_048)),
    };
    (peer, announcement)
}

struct DirectoryCounts {
    records: usize,
    tombstones: usize,
    pages: usize,
    response_bytes: usize,
}

fn exercise_room_directory(room_id: &str, first_user: usize, peer_count: usize) -> Result<DirectoryCounts> {
    if peer_count > relay_directory::MAX_DIRECTORY_RECORDS {
        bail!("milestone {peer_count} exceeds the production room-directory cap of {}",
            relay_directory::MAX_DIRECTORY_RECORDS);
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut announcements = HashMap::with_capacity(peer_count);
    for index in 0..peer_count {
        let (peer_id, announcement) = synthetic_announcement(first_user + index, now);
        announcements.insert(peer_id, announcement);
    }
    let tombstone_count = (peer_count / SYNTHETIC_TOMBSTONE_RATIO).max(1);
    let tombstones = (0..tombstone_count).map(|index| {
        let peer_id = PeerId::random();
        RelayDirectoryTombstone {
            room_id: room_id.to_owned(),
            peer_id: peer_id.to_string(),
            matrix_user_id: format!("@stress-withdrawn-{}:example.org", first_user + index),
            issued_at: now,
            expires_at: now + 900,
            sequence: (now + index as u64 + 1).saturating_mul(1_000_000_000),
            signed_announcement: format!("THEMATRIX_DISCOVERY/1 {}", "w".repeat(2_048)),
        }
    }).collect::<Vec<_>>();

    let snapshot = relay_directory::snapshot_for_room_with_tombstones(
        room_id, &announcements, &tombstones, now,
    );
    if snapshot.total_records != peer_count || snapshot.total_tombstones != tombstone_count {
        bail!("directory builder returned {} records and {} tombstones; expected {peer_count} and {tombstone_count}",
            snapshot.total_records, snapshot.total_tombstones);
    }

    let mut record_cursor = 0usize;
    let mut tombstone_cursor = 0usize;
    let mut pages = 0usize;
    let mut response_bytes = 0usize;
    let mut records_seen = HashSet::with_capacity(peer_count);
    let mut tombstones_seen = HashSet::with_capacity(tombstone_count);
    loop {
        let path = format!(
            "/v1/relay-directory?cursor={record_cursor}&tombstone_cursor={tombstone_cursor}&limit={}",
            relay_directory::MAX_DIRECTORY_PAGE_SIZE,
        );
        let path = format!("{path}&snapshot_id={}", snapshot.snapshot_id);
        let response = relay_directory::handle_http_request(
            &relay_directory::build_http_request("GET", &path, ""),
            true,
            Some(snapshot.clone()),
        );
        let parsed = relay_directory::parse_http_response(&response)
            .context("parse paginated relay-directory stress response")?;
        if parsed.status != 200 {
            bail!("relay-directory stress page returned HTTP {}", parsed.status);
        }
        if response.len() > 8 * 1024 * 1024 {
            bail!("relay-directory stress response exceeded the production 8 MiB response bound");
        }
        let page: relay_directory::RelayDirectorySnapshot = serde_json::from_str(&parsed.body)
            .context("decode paginated relay-directory stress page")?;
        if page.room_id != room_id || page.snapshot_id != snapshot.snapshot_id {
            bail!("directory response changed room or snapshot at cursors {record_cursor}/{tombstone_cursor}");
        }
        if page.records.len() > relay_directory::MAX_DIRECTORY_PAGE_SIZE
            || page.tombstones.len() > relay_directory::MAX_DIRECTORY_PAGE_SIZE
        {
            bail!("relay-directory page exceeded the configured 64-record page bound");
        }
        for record in page.records {
            if !records_seen.insert(record.peer_id) {
                bail!("relay-directory pagination returned a duplicate record");
            }
        }
        for tombstone in page.tombstones {
            if !tombstones_seen.insert(tombstone.peer_id) {
                bail!("relay-directory pagination returned a duplicate tombstone");
            }
        }
        pages += 1;
        response_bytes = response_bytes.saturating_add(response.len());
        record_cursor = page.next_cursor.unwrap_or(page.total_records);
        tombstone_cursor = page.next_tombstone_cursor.unwrap_or(page.total_tombstones);
        if record_cursor >= snapshot.total_records && tombstone_cursor >= snapshot.total_tombstones {
            break;
        }
        if pages > (peer_count + tombstone_count).div_ceil(relay_directory::MAX_DIRECTORY_PAGE_SIZE) + 2 {
            bail!("relay-directory pagination failed to advance its cursor");
        }
    }
    if records_seen.len() != peer_count || tombstones_seen.len() != tombstone_count {
        bail!("pagination covered {}/{} records and {}/{} tombstones",
            records_seen.len(), peer_count, tombstones_seen.len(), tombstone_count);
    }
    Ok(DirectoryCounts {
        records: records_seen.len(),
        tombstones: tombstones_seen.len(),
        pages,
        response_bytes,
    })
}

fn benchmark_scale_milestone(peer_count: usize, fanout: usize, room_size: usize) -> Result<MilestoneMetrics> {
    let resources_before = ResourceSnapshot::capture();
    let started = Instant::now();
    // Keep all users in one connected topology, including edges across room boundaries.
    let graph = build_sparse_topology(peer_count, fanout);
    let (edges, min_degree, average_degree, max_degree) = topology_metrics(&graph)?;
    let mut directory_records = 0;
    let mut tombstones = 0;
    let mut pages = 0;
    let mut response_bytes = 0;
    for first_user in (0..peer_count).step_by(room_size) {
        let count = room_size.min(peer_count - first_user);
        let room_id = format!("!stress-room-{first_user}:example.org");
        let room = exercise_room_directory(&room_id, first_user, count)
            .with_context(|| format!("directory {room_id}, users {first_user}..{}", first_user + count))?;
        directory_records += room.records;
        tombstones += room.tombstones;
        pages += room.pages;
        response_bytes += room.response_bytes;
        if peer_count >= 100_000 && directory_records.is_multiple_of(100_000) {
            println!("[STRESS DIRECTORY] {directory_records}/{peer_count} users paginated");
        }
    }
    let elapsed_ms = started.elapsed().as_millis();
    let resources_after = ResourceSnapshot::capture();
    let elapsed_secs = started.elapsed().as_secs_f64().max(0.001);
    Ok(MilestoneMetrics {
        peers: peer_count,
        edges,
        min_degree,
        average_degree,
        max_degree,
        directory_records,
        tombstones,
        pages,
        response_bytes,
        elapsed_ms,
        records_per_second: peer_count as f64 / elapsed_secs,
        resources_before,
        resources_after,
    })
}

fn print_milestone(metrics: &MilestoneMetrics) {
    println!(
        "\n[STRESS MILESTONE: PASS] {:>5} virtual room peers | connected graph: {} edges, degree min/avg/max {}/{:.1}/{} | directory: {} records + {} tombstones across {} pages ({} KiB) | {:.2}s ({:.0} records/s)",
        metrics.peers, metrics.edges, metrics.min_degree, metrics.average_degree,
        metrics.max_degree, metrics.directory_records, metrics.tombstones, metrics.pages,
        metrics.response_bytes / 1024, metrics.elapsed_ms as f64 / 1000.0,
        metrics.records_per_second,
    );
    println!(
        "  Resources: RSS {:?} -> {:?} MiB (high-water {:?} MiB); open FDs {:?} -> {:?}; CPU ticks +{}",
        metrics.resources_before.rss_mib,
        metrics.resources_after.rss_mib,
        metrics.resources_after.high_water_rss_mib,
        metrics.resources_before.open_fds,
        metrics.resources_after.open_fds,
        metrics.resources_after.cpu_ticks.unwrap_or(0)
            .saturating_sub(metrics.resources_before.cpu_ticks.unwrap_or(0)),
    );
}

fn csv_header(writer: &mut BufWriter<File>) -> Result<()> {
    writeln!(writer, "milestone,passed,edges,min_degree,average_degree,max_degree,directory_records,tombstones,pages,response_bytes,elapsed_ms,records_per_second,rss_before_mib,rss_after_mib,rss_high_water_mib,open_fds_before,open_fds_after,cpu_ticks_delta")?;
    writer.flush()?;
    Ok(())
}

fn csv_milestone(writer: &mut BufWriter<File>, metrics: &MilestoneMetrics) -> Result<()> {
    let cpu_ticks = metrics.resources_after.cpu_ticks.unwrap_or(0)
        .saturating_sub(metrics.resources_before.cpu_ticks.unwrap_or(0));
    writeln!(writer, "{},{},{},{},{:.2},{},{},{},{},{},{},{:.2},{},{},{},{},{},{}",
        metrics.peers, true, metrics.edges, metrics.min_degree, metrics.average_degree,
        metrics.max_degree, metrics.directory_records, metrics.tombstones, metrics.pages,
        metrics.response_bytes, metrics.elapsed_ms, metrics.records_per_second,
        metrics.resources_before.rss_mib.map(|v| format!("{v:.2}")).unwrap_or_default(),
        metrics.resources_after.rss_mib.map(|v| format!("{v:.2}")).unwrap_or_default(),
        metrics.resources_after.high_water_rss_mib.map(|v| format!("{v:.2}")).unwrap_or_default(),
        metrics.resources_before.open_fds.map(|v| v.to_string()).unwrap_or_default(),
        metrics.resources_after.open_fds.map(|v| v.to_string()).unwrap_or_default(),
        cpu_ticks,
    )?;
    writer.flush()?;
    Ok(())
}

async fn start_node(
    spec: NodeSpec,
    listener_reservation: Option<dht::StressListenerReservation>,
) -> Result<StressNode> {
    fs::create_dir_all(&spec.data_dir)?;
    fs::create_dir_all(&spec.downloads_dir)?;
    let handle = dht::start_stress_offline_with_downloads_dir(
        spec.port, spec.data_dir.clone(), spec.downloads_dir.clone(), spec.relay_server, listener_reservation,
    ).await.with_context(|| format!("start live stress node {}", spec.index))?;
    Ok(node_with_handle(spec, handle))
}

fn node_with_handle(spec: NodeSpec, handle: DhtHandle) -> StressNode {
    let peer_id = handle.local_peer_id().to_owned();
    let address = if spec.transport == "quic" {
        format!("/ip4/127.0.0.1/udp/{}/quic-v1/p2p/{peer_id}", spec.port)
    } else {
        format!("/ip4/127.0.0.1/tcp/{}/p2p/{peer_id}", spec.port)
    };
    StressNode {
        index: spec.index,
        address,
        data_dir: spec.data_dir,
        downloads_dir: spec.downloads_dir,
        relay_server: spec.relay_server,
        handle,
        #[cfg(feature = "stress-core")]
        owner: None,
    }
}

async fn restart_node(node: &mut StressNode, transport: &str) -> Result<()> {
    // Allocate while the old listener is still bound. QUIC endpoints can
    // retain their UDP socket during draining even after the swarm is dropped.
    let (port, reservation) = dht::reserve_stress_listener_port()
        .with_context(|| format!("reserve replacement listener for peer {}", node.index))?;
    let spec = NodeSpec {
        index: node.index,
        port,
        data_dir: node.data_dir.clone(),
        downloads_dir: node.downloads_dir.clone(),
        transport: transport.to_owned(),
        relay_server: node.relay_server,
    };
    let peer_id = node.handle.local_peer_id().to_owned();
    node.stop().await?;
    #[cfg(feature = "stress-core")]
    let replacement = match node.owner.take() {
        Some(owner) => core::resume_node(spec, reservation, Some(owner)).await?,
        None => start_node(spec, Some(reservation)).await?,
    };
    #[cfg(not(feature = "stress-core"))]
    let replacement = start_node(spec, Some(reservation)).await?;
    *node = replacement;
    if node.handle.local_peer_id() != peer_id {
        bail!("live peer {} changed identity across restart", node.index);
    }
    wait_for_listeners(std::slice::from_ref(node)).await
}

fn missing_listener_indexes(readiness: &[(usize, bool)]) -> Vec<usize> {
    readiness.iter().filter_map(|(index, ready)| (!ready).then_some(*index)).collect()
}

async fn wait_for_listeners(nodes: &[StressNode]) -> Result<()> {
    let deadline = Instant::now() + LIVE_NODE_LISTENER_TIMEOUT;
    loop {
        let probes = join_all(nodes.iter().map(|node| async move {
            let ready = match timeout(Duration::from_secs(2), node.handle.stress_listener_ready(&node.address)).await {
                Ok(Ok(ready)) => ready,
                Err(_) => false,
                Ok(Err(error)) => {
                    let reason = node.handle.stress_exit_reason().await;
                    return Err(error).with_context(|| format!(
                        "live peer {} could not confirm listener {}: {reason}", node.index, node.address,
                    ));
                }
            };
            Ok((node.index, ready))
        })).await.into_iter().collect::<Result<Vec<_>>>()?;
        let missing = missing_listener_indexes(&probes);

        if missing.is_empty() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out waiting {:?} for advertised live stress-node listeners; still unavailable: {:?}",
                LIVE_NODE_LISTENER_TIMEOUT,
                missing,
            );
        }
        sleep(Duration::from_millis(250)).await;
    }
}

fn live_topology(count: usize, fanout: usize) -> Vec<HashSet<usize>> {
    build_sparse_topology(count, fanout)
}

async fn apply_signed_room_views(nodes: &[StressNode], graph: &[HashSet<usize>]) -> Result<()> {
    let mut announcements = Vec::with_capacity(nodes.len());
    for node in nodes {
        let user_id = format!("@thematrix-stress-{}:example.org", node.index);
        let announcement = dht::stress_create_signed_room_announcement(
            &node.data_dir, &user_id, vec![node.address.clone()], node.relay_server,
        ).await.with_context(|| format!("create signed room announcement for live peer {}", node.index))?;
        if announcement.peer_id != node.handle.local_peer_id() {
            bail!("stress announcement identity does not match live node {}", node.index);
        }
        announcements.push(announcement);
    }

    for (index, node) in nodes.iter().enumerate() {
        let mut neighbors = Vec::with_capacity(graph[index].len());
        for neighbor in &graph[index] {
            // Do not use add_bootstrap_address here: that creates a durable
            // operator-trusted exception which correctly survives room leave.
            // These edges must be admitted and dialed only from the signed room
            // snapshot so the membership-withdrawal scenario tests real policy.
            neighbors.push(announcements[*neighbor].clone());
        }
        if let Err(error) = node.handle.stress_apply_room_snapshot(STRESS_ROOM_ID.to_owned(), neighbors).await {
            let reason = node.handle.stress_exit_reason().await;
            return Err(error).with_context(|| format!(
                "apply verified room snapshot to live peer {index} ({}) at {}: {reason}",
                node.handle.local_peer_id(), node.address,
            ));
        }
    }
    Ok(())
}

async fn wait_for_overlay(nodes: &[StressNode], graph: &[HashSet<usize>]) -> Result<()> {
    timeout(Duration::from_secs(180), async {
        loop {
            let mut all_ready = true;
            for (index, node) in nodes.iter().enumerate() {
                let connected = node.handle.connected_peer_ids();
                let missing = graph[index].iter().any(|neighbor| {
                    !connected.contains(nodes[*neighbor].handle.local_peer_id())
                });
                if missing {
                    all_ready = false;
                    if let Some(error) = node.handle.worker_error() {
                        bail!("live stress node {index} stopped while forming its sparse overlay: {error}");
                    }
                }
            }
            if all_ready { return Ok(()); }
            sleep(Duration::from_millis(500)).await;
        }
    }).await.context("live libp2p overlay did not reach every expected sparse-neighbor connection")??;
    Ok(())
}

async fn wait_for_relay_reservations(
    nodes: &[StressNode],
    graph: &[HashSet<usize>],
    relay_nodes: usize,
) -> Result<String> {
    if relay_nodes == 0 {
        return Ok("skipped: no relay-server roles configured".to_owned());
    }
    let relay_client_index = nodes.iter().enumerate().find_map(|(index, node)| {
        (!node.relay_server && graph[index].iter().any(|peer| nodes[*peer].relay_server))
            .then_some(index)
    }).context("relay-server roles exist but no ordinary client is adjacent to a relay server")?;

    let result = timeout(Duration::from_secs(60), async {
        loop {
            let client_reservations = nodes[relay_client_index]
                .handle.stress_resource_counts().private_worker_state.accepted_client_relay_reservations;
            let server_reservations = nodes.iter()
                .map(|node| node.handle.stress_resource_counts().relay_server_reservations)
                .sum::<usize>();
            if client_reservations > 0 && server_reservations > 0 {
                return Ok((client_reservations, server_reservations));
            }
            for node in nodes {
                if let Some(error) = node.handle.worker_error() {
                    bail!("worker {} stopped while establishing relay reservations: {error}", node.index);
                }
            }
            sleep(Duration::from_millis(250)).await;
        }
    }).await;
    match result {
        Ok(result) => {
            let (client, servers) = result?;
            Ok(format!("client node {relay_client_index} has {client} accepted upstream reservation(s); relay servers report {servers} accepted reservation(s)"))
        }
        Err(error) => {
            let client = &nodes[relay_client_index];
            let mut diagnostics = Vec::new();
            for &index in &graph[relay_client_index] {
                if !nodes[index].relay_server { continue; }
                let id = nodes[index].handle.local_peer_id();
                let state = timeout(Duration::from_secs(2),
                    client.handle.stress_relay_reservation_state(id.to_owned())).await;
                diagnostics.push(format!("relay={index} connected={} state={state:?}",
                    client.handle.connected_peer_ids().contains(id)));
            }
            Err(error).with_context(|| format!(
                "client {relay_client_index} did not obtain an upstream Circuit Relay v2 reservation: {diagnostics:?}"
            ))
        }
    }
}


/// Return only the peers with a direct edge to this peer in the sparse room
/// overlay. Live room inventories are exchanged with authorized direct peers,
/// not flooded through the whole connected component.
fn sparse_room_neighbor_indexes(graph: &[HashSet<usize>], peer_index: usize) -> Vec<usize> {
    let mut neighbors = graph.get(peer_index)
        .map(|indexes| indexes.iter().copied().collect::<Vec<_>>())
        .unwrap_or_default();
    neighbors.sort_unstable();
    neighbors
}

/// Wait for a restored local seed to be advertised by each direct room
/// neighbor. Repeat explicit refreshes so transient request failures and stale
/// in-flight probes cannot turn a healthy restored seed into a false failure.
async fn wait_for_restored_seed_in_neighbor_inventories(
    nodes: &[StressNode],
    neighbor_indexes: &[usize],
    transfer_id: &str,
    provider_peer_id: &str,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut next_refresh = Instant::now();

    loop {
        let missing_neighbors = neighbor_indexes.iter().copied().filter(|index| {
            !nodes[*index].handle.room_seed_inventory().iter().any(|entry| {
                entry.offer.transfer_id == transfer_id
                    && entry.provider_peer_ids.iter().any(|peer| peer == provider_peer_id)
            })
        }).collect::<Vec<_>>();

        if missing_neighbors.is_empty() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "restored seed {transfer_id} from provider {provider_peer_id} was not visible to direct room neighbors; expected neighbors {neighbor_indexes:?}, still missing {missing_neighbors:?}"
            );
        }

        if Instant::now() >= next_refresh {
            for index in &missing_neighbors {
                nodes[*index].handle.refresh_room_seed_inventory().await
                    .with_context(|| format!(
                        "refresh room seed inventory from direct neighbor {index} after provider restart"
                    ))?;
            }
            next_refresh = Instant::now() + Duration::from_secs(15);
        }

        sleep(Duration::from_millis(250)).await;
    }
}

async fn live_seed_inventory_diagnostics(
    nodes: &[StressNode],
    missing_consumers: &[usize],
    provider_id: &str,
    transfer_id: &str,
    digest: &str,
) -> String {
    let source_registered = nodes[0].handle.seeded_files().iter()
        .any(|seed| seed.transfer_id == transfer_id);
    let source_counts = nodes[0].handle.stress_resource_counts();
    let mut consumer_states = Vec::with_capacity(missing_consumers.len());

    for index in missing_consumers {
        let node = &nodes[*index];
        let connected = node.handle.connected_peer_ids().contains(provider_id);
        let source_connected = nodes[0].handle.connected_peer_ids()
            .contains(node.handle.local_peer_id());
        let consumer_route = node.handle.peer_connection_details()
            .get(provider_id).copied();
        let source_route = nodes[0].handle.peer_connection_details()
            .get(node.handle.local_peer_id()).copied();
        let consumer_room = node.handle.active_room_id();
        let consumer_trust = node.handle.stress_peer_trust_level(provider_id.to_owned()).await
            .map(|trust| format!("{trust:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let provider_trust = nodes[0].handle.stress_peer_trust_level(
            node.handle.local_peer_id().to_owned()
        ).await
            .map(|trust| format!("{trust:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let counts = node.handle.stress_resource_counts();
        let consumer_pending_file_requests = counts.private_worker_state.pending_file_requests;
        let consumer_active_downloads = counts.private_worker_state.active_downloads;
        let consumer_pending_seed_inventory_requests = counts.private_worker_state.pending_seed_inventory_requests;
        let provider_inventory_state = node.handle.stress_seed_inventory_peer_state(provider_id.to_owned()).await
            .map(|state| format!("{state:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let source_view_of_consumer = nodes[0].handle.stress_seed_inventory_peer_state(
            node.handle.local_peer_id().to_owned()
        ).await
            .map(|state| format!("{state:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let inventory_rows = node.handle.room_seed_inventory().into_iter()
            .filter(|entry| entry.offer.sha256 == digest)
            .map(|entry| format!(
                "transfer={} providers={:?}",
                entry.offer.transfer_id,
                entry.provider_peer_ids,
            ))
            .collect::<Vec<_>>();

        consumer_states.push(format!(
            "peer={index} peer_id={} connected_to_provider={connected} source_connected_to_consumer={source_connected} consumer_route={consumer_route:?} source_route={source_route:?} consumer_pending_file_requests={consumer_pending_file_requests} consumer_active_downloads={consumer_active_downloads} consumer_pending_seed_inventory_requests={consumer_pending_seed_inventory_requests} active_room={consumer_room:?} consumer_trust_for_provider={consumer_trust} provider_trust_for_consumer={provider_trust} active_room_members={} room_inventory_entries={} pending_inventory_requests={} consumer_view_of_provider={provider_inventory_state} source_view_of_consumer={source_view_of_consumer} matching_digest_rows={inventory_rows:?} worker_error={:?}",
            node.handle.local_peer_id(),
            counts.private_worker_state.active_room_members,
            counts.room_seed_inventory_entries,
            counts.private_worker_state.pending_seed_inventory_requests,
            node.handle.worker_error(),
        ));
    }

    format!(
        "source_seed_registered={source_registered} source_local_seed_records={} source_published_provider_records={} source_pending_file_requests={} source_active_downloads={} source_pending_seed_inventory_requests={} source_worker_error={:?}; missing_consumer_states=[{}]",
        source_counts.private_worker_state.local_seed_records,
        source_counts.private_worker_state.published_provider_records,
        source_counts.private_worker_state.pending_file_requests,
        source_counts.private_worker_state.active_downloads,
        source_counts.private_worker_state.pending_seed_inventory_requests,
        nodes[0].handle.worker_error(),
        consumer_states.join("; "),
    )
}

fn build_offer(transfer_id: String, filename: String, bytes: &[u8]) -> Result<FileOffer> {
    offer_from_digest(transfer_id, filename, bytes.len() as u64, hex::encode(Sha256::digest(bytes)))
}

fn offer_from_digest(transfer_id: String, filename: String, size: u64, digest: String) -> Result<FileOffer> {
    let (key, nonce_prefix) = crypto::generate_transfer_material()?;
    let chunks = size.max(1).div_ceil(transfer::CHUNK_SIZE as u64);
    let total_chunks = u32::try_from(chunks).context("stress file has too many chunks")?;
    let encrypted_bytes = size
        .checked_add(chunks.checked_mul(16).context("encrypted stress file length overflow")?)
        .context("encrypted stress file length overflow")?;
    let mut capability = [0_u8; 32];
    rand::rngs::OsRng.try_fill_bytes(&mut capability)
        .context("random source failed while creating stress transfer capability")?;
    let offer = FileOffer {
        protocol_version: 3,
        transfer_id,
        origin_room_id: Some(STRESS_ROOM_ID.to_owned()),
        filename,
        total_bytes: size,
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

#[derive(Clone, Copy)]
enum Harness {
    Swarm,
    #[cfg(feature = "stress-core")]
    Core,
}

async fn start_reserved(
    spec: NodeSpec,
    reservation: dht::StressListenerReservation,
    harness: Harness,
) -> Result<StressNode> {
    match harness {
        Harness::Swarm => start_node(spec, Some(reservation)).await,
        #[cfg(feature = "stress-core")]
        Harness::Core => core::resume_node(spec, reservation, None).await,
    }
}

async fn start_live_nodes(settings: &Settings, harness: Harness) -> Result<Vec<StressNode>> {
    // Independent invocations must not inherit prior seed catalogues,
    // transfer receipts or signed room membership. Controlled restarts reuse
    // the exact NodeSpec paths within this run, including the peer identity.
    let reuse_state = match env::var("THEMATRIX_STRESS_REUSE_STATE") {
        Ok(value) if value == "1" => true,
        Ok(value) if value == "0" => false,
        Err(env::VarError::NotPresent) => false,
        Ok(other) => bail!("THEMATRIX_STRESS_REUSE_STATE must be 0 or 1, got {other:?}"),
        Err(error) => return Err(anyhow::anyhow!("could not read stress state reuse setting: {error}")),
    };
    let live_root = if reuse_state { settings.root.clone() }
        else { settings.root.join("runs").join(uuid::Uuid::new_v4().to_string()) };
    fs::create_dir_all(&live_root)?;
    println!("[STRESS LIVE STATE] {} (reuse={reuse_state})", live_root.display());
    let mut nodes = Vec::with_capacity(settings.live_nodes);
    if let Err(error) = start_batches(settings, harness, &live_root, &mut nodes).await {
        // Includes reserve and cache-preparation errors before a later batch.
        for node in &mut nodes {
            if let Err(stop) = node.stop().await {
                tracing::warn!(peer = node.index, %stop, "worker cleanup after startup error failed");
            }
        }
        return Err(error);
    }
    checkpoint("workers_started", 0);
    Ok(nodes)
}

async fn start_batches(
    settings: &Settings, harness: Harness, live_root: &std::path::Path, nodes: &mut Vec<StressNode>,
) -> Result<()> {
    for (batch_number, batch_start) in
        (0..settings.live_nodes).step_by(LIVE_NODE_START_BATCH_SIZE).enumerate()
    {
        let batch_end = (batch_start + LIVE_NODE_START_BATCH_SIZE).min(settings.live_nodes);
        let mut batch_specs = Vec::with_capacity(batch_end - batch_start);
        for index in batch_start..batch_end {
            let (port, reservation) = dht::reserve_stress_listener_port()
                .with_context(|| format!("reserve IPv4 TCP/UDP listener port for live stress node {index}"))?;
            batch_specs.push((
                NodeSpec {
                    index,
                    port,
                    data_dir: live_root.join(format!("live-peer-{index:04}/data")),
                    downloads_dir: live_root.join(format!("live-peer-{index:04}/downloads")),
                    transport: settings.transport.clone(),
                    relay_server: match harness {
                        Harness::Swarm => index < settings.relay_nodes,
                        #[cfg(feature = "stress-core")]
                        Harness::Core => core::relay(index, settings),
                    },
                },
                reservation,
            ));
        }

        // Each stress invocation creates a fresh room-membership experiment.
        // Earlier harness versions used AddBootstrap for every neighbor, which
        // persisted explicit operator trust in peer-directory.json. That trust
        // intentionally survives room withdrawal, so remove only this test
        // cache before startup. Keep identity keys and provider seed snapshots:
        // controlled restarts within this run must still prove their durability.
        for (spec, _) in &batch_specs {
            let peer_directory = spec.data_dir.join("peer-directory.json");
            match fs::remove_file(&peer_directory) {
                Ok(()) => tracing::debug!(
                    path = %peer_directory.display(),
                    "cleared prior stress peer-directory cache"
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).with_context(|| format!(
                    "clear prior stress peer-directory cache {}", peer_directory.display()
                )),
            }
        }

        let batch_indexes = batch_specs.iter().map(|(spec, _)| spec.index).collect::<Vec<_>>();
        let batch_results = join_all(batch_specs.into_iter().map(|(spec, reservation)| {
            start_reserved(spec, reservation, harness)
        })).await;
        let mut batch_nodes = Vec::with_capacity(batch_indexes.len());
        let mut batch_error = None;
        for (index, started) in batch_indexes.into_iter().zip(batch_results) {
            match started {
                Ok(node) => batch_nodes.push(node),
                Err(error) => {
                    batch_error.get_or_insert_with(|| error.context(format!(
                        "start live stress node {index} in startup batch {batch_number}",
                    )));
                }
            }
        }
        let first = nodes.len();
        nodes.extend(batch_nodes);
        if let Some(error) = batch_error {
            return Err(error);
        }
        wait_for_listeners(&nodes[first..]).await.with_context(|| format!(
            "live stress-node startup batch {batch_number} did not become ready"
        ))?;
    }
    nodes.sort_by_key(|node| node.index);
    Ok(())
}

// Compare every byte independently of the manifest digest, with constant
// scratch space even if files differ in the last chunk or have a longer tail.
async fn verify_bytes(source: &std::path::Path, installed: &std::path::Path) -> Result<()> {
    let mut source = tokio::fs::File::open(source).await?;
    let mut installed = tokio::fs::File::open(installed).await?;
    let mut left = vec![0_u8; 64 * 1024];
    let mut right = vec![0_u8; left.len()];
    loop {
        let n = source.read(&mut left).await?;
        if n == 0 {
            if installed.read(&mut right[..1]).await? != 0 {
                bail!("download has trailing data");
            }
            return Ok(());
        }
        installed.read_exact(&mut right[..n]).await?;
        if left[..n] != right[..n] {
            bail!("download differs from source");
        }
    }
}

struct Fixture {
    offer: FileOffer,
    source: PathBuf,
    snapshot: PathBuf,
    provider: String,
}

async fn seed_fixture(nodes: &[StressNode], settings: &Settings) -> Result<Fixture> {
    let size = settings.file_mib.checked_mul(1024 * 1024)
        .context("live stress file size overflow")?;
    let payload = (0..size)
        .map(|index| ((index.wrapping_mul(31).wrapping_add(17)) % 251) as u8)
        .collect::<Vec<_>>();
    let transfer_id = format!("thematrix-live-stress-{}", uuid::Uuid::new_v4());
    let filename = format!("thematrix-live-stress-{}.bin", &transfer_id[0..8]);
    let offer = build_offer(transfer_id.clone(), filename.clone(), &payload)?;
    let source = nodes[0].data_dir.join(&filename);
    tokio::fs::write(&source, &payload).await.context("write live stress source file")?;
    drop(payload);
    let snapshot = transfer::create_downloaded_provider_snapshot(&nodes[0].data_dir, &offer, &source)
        .await.context("create encrypted live stress provider snapshot")?;
    nodes[0].handle.advertise_file(offer.clone(), snapshot.clone()).await
        .context("register live stress file provider")?;

    Ok(Fixture {
        offer, source, snapshot, provider: nodes[0].handle.local_peer_id().to_owned(),
    })
}

async fn confirm_inventory(nodes: &[StressNode], settings: &Settings, fixture: &Fixture) -> Result<()> {
    let offer = &fixture.offer;
    let transfer_id = offer.transfer_id.clone();
    let provider_id = nodes[0].handle.local_peer_id().to_owned();
    let consumers = (1..=settings.transfer_clients).collect::<Vec<_>>();
    // Keep the inventory deadline independent of the recovery strategy;
    // the production worker owns negotiation and response watchdogs.
    let inventory_deadline = Instant::now() + Duration::from_secs(120);
    let mut next_inventory_refresh = Instant::now();
    loop {
        let missing_consumers = consumers.iter().copied().filter(|index| {
            !nodes[*index].handle.room_seed_inventory().iter().any(|entry| {
                entry.offer.transfer_id == offer.transfer_id
                    && entry.offer.sha256 == offer.sha256
                    && entry.provider_peer_ids.iter().any(|peer| peer == &provider_id)
            })
        }).collect::<Vec<_>>();
        if missing_consumers.is_empty() {
            break;
        }
        if Instant::now() >= inventory_deadline {
            let diagnostics = live_seed_inventory_diagnostics(
                nodes,
                &missing_consumers,
                &provider_id,
                &transfer_id,
                &offer.sha256,
            ).await;
            bail!(
                "live peers did not enumerate the actual libp2p seed inventory within 120 seconds; consumers still missing provider {provider_id}: {missing_consumers:?}; {diagnostics}"
            );
        }
        // The automatic connection probe may have happened before the new
        // seed was registered. Refresh only the known source peer rather than
        // fanning a full inventory request set out across every room neighbor
        // on each retry. The DHT worker deduplicates while a request is live;
        // if the peer is disconnected, it queues a bounded authorized probe.
        if Instant::now() >= next_inventory_refresh {
            for index in &missing_consumers {
                nodes[*index].handle.refresh_room_seed_inventory_from_peer(provider_id.clone()).await
                    .with_context(|| format!(
                        "refresh live seed inventory on consumer node {index} from provider {provider_id}"
                    ))?;
            }
            next_inventory_refresh = Instant::now() + Duration::from_secs(3);
        }
        sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

async fn verify_downloads(nodes: &[StressNode], settings: &Settings, fixture: &Fixture) -> Result<f64> {
    let offer = &fixture.offer;
    let provider_id = fixture.provider.clone();
    let consumers = (1..=settings.transfer_clients).collect::<Vec<_>>();
    let download_started = Instant::now();
    for index in &consumers {
        nodes[*index].handle.download_offer_from_room_peers(
            offer.clone(), STRESS_ROOM_ID.to_owned(), vec![provider_id.clone()],
        ).await.with_context(|| format!("queue encrypted test download on live peer {index}"))?;
    }

    verify_queued_downloads(nodes, settings, fixture, download_started).await
}

async fn verify_queued_downloads(
    nodes: &[StressNode], settings: &Settings, fixture: &Fixture, download_started: Instant,
) -> Result<f64> {
    let offer = &fixture.offer;
    let transfer_id = offer.transfer_id.clone();
    let filename = offer.filename.clone();
    let provider_id = fixture.provider.clone();
    let size = offer.total_bytes as usize;
    let consumers = (1..=settings.transfer_clients).collect::<Vec<_>>();
    let mut finished = HashSet::new();
    let mut failed = HashSet::new();
    let completion = timeout(Duration::from_secs(240), async {
        loop {
            for index in &consumers {
                if finished.contains(index) || failed.contains(index) { continue; }
                let phase = nodes[*index].handle.stress_transfer_phase(&transfer_id);
                match phase {
                    Some(TransferPhase::Complete) => { finished.insert(*index); }
                    Some(TransferPhase::Failed | TransferPhase::DiscoveryFailed | TransferPhase::Unavailable | TransferPhase::Cancelled) => { failed.insert(*index); }
                    _ => {}
                }
            }
            if finished.len() + failed.len() == consumers.len() { return; }
            sleep(Duration::from_millis(250)).await;
        }
    }).await;
    if completion.is_err() || !failed.is_empty() || finished.len() != consumers.len() {
        let unfinished = consumers.iter().copied()
            .filter(|index| !finished.contains(index))
            .collect::<Vec<_>>();
        let summary = repeated_cycle_diagnostics(nodes, &consumers, &transfer_id, &provider_id);
        let lifecycle = provider_lifecycle_diagnostics(nodes, &unfinished, &offer).await;
        let outcome = if completion.is_err() {
            "timed out waiting for live encrypted P2P downloads (240s)"
        } else {
            "live encrypted transfer entered a terminal failure"
        };
        bail!("{outcome}; completed={}/{} failed={failed:?} unfinished={unfinished:?}; {summary}; {lifecycle}",
            finished.len(), consumers.len());
    }
    for index in &consumers {
        let installed = crate::download_store::find_verified_existing_file(
            &nodes[*index].downloads_dir, &filename, offer.total_bytes, &offer.sha256,
        ).await.context("verify live stress download on consumer")?
            .with_context(|| format!("live stress download missing on peer {index}"))?;
        verify_bytes(&fixture.source, &installed).await
            .with_context(|| format!("verify live stress bytes on peer {index}"))?;
    }
    let transfer_seconds = download_started.elapsed().as_secs_f64().max(0.001);
    let aggregate_mib = (finished.len() * size) as f64 / (1024.0 * 1024.0);
    let throughput = aggregate_mib / transfer_seconds;
    Ok(throughput)
}

async fn recover_peer(nodes: &mut [StressNode], graph: &[HashSet<usize>], settings: &Settings, restart_index: usize) -> Result<(usize, usize, usize)> {
    restart_node(&mut nodes[restart_index], &settings.transport).await
        .with_context(|| format!("restart live stress peer {restart_index} using its persisted identity"))?;
    apply_signed_room_views(nodes, graph).await?;
    wait_for_overlay(nodes, graph).await?;
    let recovered_connections = nodes[restart_index].handle.connected_peer_ids().len();
    let min_degree = graph[restart_index].len();
    if recovered_connections < min_degree {
        bail!("restarted peer recovered only {recovered_connections}/{min_degree} neighbor connections");
    }

    Ok((restart_index, recovered_connections, min_degree))
}

async fn cleanup_fixture(nodes: &[StressNode], fixture: &Fixture) {
    let _ = nodes[0].handle.stop_seeding(fixture.offer.transfer_id.clone()).await;
    let _ = tokio::fs::remove_file(&fixture.source).await;
    let _ = tokio::fs::remove_file(&fixture.snapshot).await;
}

async fn run_live_network_test(settings: &Settings) -> Result<String> {
    let mut nodes = start_live_nodes(settings, Harness::Swarm).await?;
    let result: Result<String> = async {
        let graph = live_topology(nodes.len(), settings.fanout);
        apply_signed_room_views(&nodes, &graph).await?;
        wait_for_overlay(&nodes, &graph).await?;
        let relay_summary = wait_for_relay_reservations(&nodes, &graph, settings.relay_nodes).await
            .context("relay-server/client reservation scenario failed")?;
        let actual_connections: usize = nodes.iter()
            .map(|node| node.handle.connected_peer_ids().len()).sum();

        let fixture = seed_fixture(&nodes, settings).await?;
        confirm_inventory(&nodes, settings, &fixture).await?;
        let throughput = verify_downloads(&nodes, settings, &fixture).await?;
        let (restart_index, recovered_connections, min_degree) =
            recover_peer(&mut nodes, &graph, settings, settings.live_nodes / 2).await?;
        let control_plane_summary = run_control_plane_scenarios(&mut nodes, &graph).await
            .context("signed room churn / peer block-unblock control-plane scenarios failed")?;
        let forced_relay_summary = run_forced_relay_circuit(&mut nodes, &graph, settings).await
            .context("forced Circuit Relay v2 data-path scenario failed")?;
        let relay_summary = format!("{relay_summary}; {forced_relay_summary}");
        let soak_summary = run_live_soak(
            &mut nodes,
            &graph,
            settings,
            &fixture.offer.transfer_id,
            &fixture.provider,
            &fixture.source,
        ).await.context("overnight live overlay/resource soak failed")?;
        cleanup_fixture(&nodes, &fixture).await;

        Ok(format!(
            "PASS: {} live libp2p nodes over {}; sparse overlay {} aggregate connections; relay-server roles {}; {} encrypted transfers completed, {:.2} aggregate MiB/s; restarted peer {} retained Peer ID and recovered {}/{} neighbors. Control plane: {}. Relay reservations: {}. Overnight soak: {}",
            nodes.len(), settings.transport.to_uppercase(), actual_connections, settings.relay_nodes,
            settings.transfer_clients, throughput, restart_index, recovered_connections, min_degree,
            control_plane_summary, relay_summary, soak_summary,
        ))
    }.await;

    let mut failures = Vec::new();
    for mut node in nodes {
        if let Err(error) = node.stop().await {
            failures.push(format!("peer {}: {error:#}", node.index));
        }
    }
    observe_shutdown().await;
    if !failures.is_empty() {
        let message = format!("worker shutdown failed: {}", failures.join(", "));
        if let Err(error) = result {
            return Err(error.context(message));
        }
        bail!("{message}");
    }
    result
}

fn has_partial_in_flight_progress(
    progress: &transfer::TransferProgress,
    pending_requests: usize,
) -> bool {
    progress.phase == TransferPhase::Transferring
        && progress.completed_bytes > 0
        && progress.completed_bytes < progress.total_bytes
        && pending_requests > 0
}

#[cfg(any(test, feature = "stress-core"))]
fn partial_in_flight_consumers(
    candidates: &[(usize, Option<transfer::TransferProgress>, usize)],
) -> Vec<(usize, u64)> {
    candidates.iter().filter_map(|(index, progress, pending_requests)| {
        let progress = progress.as_ref()?;
        has_partial_in_flight_progress(progress, *pending_requests)
            .then_some((*index, progress.completed_bytes))
    }).collect()
}

fn repeated_cycle_diagnostics(
    nodes: &[StressNode],
    consumers: &[usize],
    transfer_id: &str,
    provider_id: &str,
) -> String {
    let mut entries = Vec::with_capacity(consumers.len());
    for index in consumers {
        let node = &nodes[*index];
        let progress = node.handle.stress_transfer_progress(transfer_id);
        let counts = node.handle.stress_resource_counts();
        let connected = node.handle.connected_peer_ids().contains(provider_id);
        let providers = node.handle.provider_peers()
            .get(transfer_id).cloned().unwrap_or_default();
        let phase = progress.as_ref().map(|item| format!("{:?}", item.phase))
            .unwrap_or_else(|| "no-status".to_owned());
        let bytes = progress.as_ref()
            .map(|item| format!("{}/{}", item.completed_bytes, item.total_bytes))
            .unwrap_or_else(|| "n/a".to_owned());
        let provider_count = progress.as_ref().and_then(|item| item.provider_count)
            .map(|count| count.to_string()).unwrap_or_else(|| "unknown".to_owned());
        entries.push(format!(
            "peer={index} id={} phase={phase} bytes={bytes} provider_count={provider_count} connected_to_source={connected} route={:?} source_connected_to_peer={} source_route={:?} provider_rows={providers:?} active_downloads={} pending_requests={} pending_offer_queries={} queued_offers={} room_offers={} room_discoveries={} worker_error={:?}",
            node.handle.local_peer_id(),
            node.handle.peer_connection_details().get(provider_id),
            nodes[0].handle.connected_peer_ids().contains(node.handle.local_peer_id()),
            nodes[0].handle.peer_connection_details().get(node.handle.local_peer_id()),
            counts.private_worker_state.active_downloads,
            counts.private_worker_state.pending_file_requests,
            counts.private_worker_state.pending_offer_queries,
            counts.private_worker_state.queued_download_offers,
            counts.private_worker_state.pending_room_offers,
            counts.private_worker_state.pending_room_discoveries,
            node.handle.worker_error(),
        ));
    }
    let source_counts = nodes[0].handle.stress_resource_counts();
    let source_has_seed = nodes[0].handle.seeded_files().iter()
        .any(|seed| seed.transfer_id == transfer_id);
    format!(
        "source seeded={source_has_seed} local_seed_records={} published_provider_records={} pending_provider_queries={} connected_consumers={:?}; consumers=[{}]",
        source_counts.private_worker_state.local_seed_records,
        source_counts.private_worker_state.published_provider_records,
        source_counts.private_worker_state.pending_provider_queries,
        consumers.iter().filter(|index| {
            nodes[**index].handle.connected_peer_ids().contains(provider_id)
        }).copied().collect::<Vec<_>>(),
        entries.join("; "),
    )
}

async fn provider_lifecycle_diagnostics(nodes: &[StressNode], consumers: &[usize], offer: &FileOffer) -> String {
    let mut states = Vec::new();
    for index in std::iter::once(0).chain(consumers.iter().copied()) {
        let node = &nodes[index];
        let state = timeout(Duration::from_secs(2), node.handle.stress_provider_lifecycle_state(offer)).await;
        states.push(format!("peer={index} id={} state={state:?} providers={:?} worker_error={:?}",
            node.handle.local_peer_id(), node.handle.provider_peers().get(&offer.transfer_id), node.handle.worker_error()));
    }
    format!("digest={} protocol={} transfer={} [{}]", offer.sha256, offer.protocol_version, offer.transfer_id, states.join("; "))
}

/// Repeatedly exercises the real provider registration -> room-authorized
/// download -> verification -> automatic-seed handoff -> StopSeeding lifecycle.
/// One cycle deliberately cancels and manually retries one client transfer.
/// The cancellation checkpoint is reached only after at least one verified
/// chunk has arrived while further requests remain in flight.
async fn run_repeated_transfer_cycle(
    nodes: &mut [StressNode],
    settings: &Settings,
    source_path: &PathBuf,
    cycle: usize,
) -> Result<()> {
    // Cycle 1 (action 2) intentionally reuses the original digest. Cycle 2
    // (action 3) must publish genuinely new content, not a cached provider key.
    let unique_source = if cycle == 2 {
        let path = nodes[0].data_dir.join(format!("thematrix-unique-{}.bin", uuid::Uuid::new_v4()));
        tokio::fs::copy(source_path, &path).await?;
        let mut file = tokio::fs::OpenOptions::new().append(true).open(&path).await?;
        file.write_all(uuid::Uuid::new_v4().as_bytes()).await?;
        file.flush().await?;
        Some(path)
    } else { None };
    let cycle_source = unique_source.as_ref().unwrap_or(source_path);
    let transfer_id = format!("thematrix-soak-{cycle}-{}", uuid::Uuid::new_v4());
    let filename = format!("thematrix-soak-{cycle:04}.bin");
    let size = tokio::fs::metadata(cycle_source).await?.len();
    let digest = crate::download_store::hash_file(cycle_source).await?;
    let offer = offer_from_digest(transfer_id.clone(), filename.clone(), size, digest)
        .with_context(|| format!("build encrypted repeated-transfer offer for cycle {cycle}"))?;
    let snapshot = transfer::create_downloaded_provider_snapshot(
        &nodes[0].data_dir,
        &offer,
        cycle_source,
    ).await.context("create repeated-cycle encrypted provider snapshot")?;
    nodes[0].handle.advertise_file(offer.clone(), snapshot.clone()).await
        .context("register repeated-cycle source as a live provider")?;
    let provider_id = nodes[0].handle.local_peer_id().to_owned();
    let consumers = (1..=settings.transfer_clients).collect::<Vec<_>>();

    let action = if settings.short_check { 1 } else { cycle + 1 };
    checkpoint("advertised", action);
    // Do not start a repeat cycle against a seed that has not reached the
    // production worker's live seed registry, or clients that have lost their
    // sparse direct source route during the idle soak interval.
    timeout(Duration::from_secs(30), async {
        loop {
            let source_seeded = nodes[0].handle.seeded_files().iter()
                .any(|seed| seed.transfer_id == transfer_id);
            let missing_connections = consumers.iter().copied().filter(|index| {
                !nodes[*index].handle.connected_peer_ids().contains(&provider_id)
            }).collect::<Vec<_>>();
            if source_seeded && missing_connections.is_empty() {
                return Ok(());
            }
            if let Some(error) = nodes[0].handle.worker_error() {
                bail!("source worker stopped while registering repeated-cycle seed: {error}");
            }
            for index in &consumers {
                if let Some(error) = nodes[*index].handle.worker_error() {
                    bail!("consumer {index} worker stopped before repeated-cycle download: {error}");
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    }).await.with_context(|| format!(
        "cycle {cycle}: source seed or direct room-peer links were not ready; {}",
        repeated_cycle_diagnostics(nodes, &consumers, &transfer_id, &provider_id),
    ))??;

    #[cfg(feature = "stress-core")]
    if nodes[0].owner.is_some() {
        for &index in &consumers {
            nodes[index].sdk("inventory", &provider_id, Some(&offer), offer.total_bytes).await?;
        }
    }

    // One cycle explicitly exercises the standalone Kademlia availability-query
    // API before the room-seed download command. This distinguishes provider
    // publication/discovery failures from room-inventory failures.
    if matches!(cycle, 1 | 2) {
        // Publication and remote lookup have independent deadlines. Do not
        // hide failed publication by treating a direct inventory hit as DHT success.
        let published = timeout(Duration::from_secs(60), async {
            loop {
                let state = nodes[0].handle.stress_provider_lifecycle_state(&offer).await?;
                if state.publication_completed && state.local_seed_references > 0 {
                    return Ok::<_, anyhow::Error>(());
                }
                if let Some(error) = nodes[0].handle.worker_error() {
                    bail!("source worker stopped while publishing provider: {error}");
                }
                sleep(Duration::from_millis(250)).await;
            }
        }).await;
        match published {
            Ok(result) => result?,
            Err(error) => {
                let diagnostics = provider_lifecycle_diagnostics(nodes, &consumers, &offer).await;
                return Err(error).with_context(|| format!("cycle {cycle}: Kademlia publication did not complete; {diagnostics}"));
            }
        }
        for index in &consumers {
            nodes[*index].discover(&offer).await
                .with_context(|| format!("start Kademlia provider discovery on client {index}"))?;
        }
        let discovery = timeout(Duration::from_secs(60), async {
            let mut next_refresh = Instant::now() + Duration::from_secs(5);
            let mut refresh_rounds = 0;
            loop {
                let missing: Vec<_> = consumers.iter().copied().filter(|index| {
                    !nodes[*index].handle.provider_peers()
                        .get(&transfer_id)
                        .is_some_and(|providers| providers.iter().any(|peer| peer == &provider_id))
                }).collect();
                if missing.is_empty() { return Ok(()); }
                for index in &missing {
                    if let Some(error) = nodes[*index].handle.worker_error() {
                        bail!("client {index} worker stopped during Kademlia provider discovery: {error}");
                    }
                }
                // A content key can contain an older seed from another
                // transfer. Production cannot know the expected source ID,
                // so only re-query positive terminal results missing it.
                // Empty or timed-out lookups must use production retries.
                if refresh_rounds < 3 && Instant::now() >= next_refresh {
                    next_refresh = Instant::now() + Duration::from_secs(5);
                    refresh_rounds += 1;
                    for index in missing {
                        let state = nodes[index].handle.stress_provider_lifecycle_state(&offer).await?;
                        if state.discovery_state.starts_with("terminal")
                            && nodes[index].handle.provider_peers().get(&transfer_id)
                                .is_some_and(|providers| !providers.is_empty()) {
                            nodes[index].discover(&offer).await?;
                        }
                    }
                }
                sleep(Duration::from_millis(100)).await;
            }
        }).await;
        match discovery {
            Ok(result) => result?,
            Err(error) => {
                let missing = consumers.iter().copied().filter(|&i| {
                    !nodes[i].handle.provider_peers().get(&transfer_id)
                        .is_some_and(|providers| providers.contains(&provider_id))
                }).collect::<Vec<_>>();
                let diagnostics = provider_lifecycle_diagnostics(nodes, &consumers, &offer).await;
                return Err(error).with_context(|| format!("cycle {cycle}: Kademlia provider discovery did not return the advertising peer; missing_consumers={missing:?}; {diagnostics}"));
            }
        }
    }

    // Arm the provider before the first SDK download is queued. A fast
    // loopback transfer must not outrun the cancellation observer. Only the
    // selected consumer's later batches are held; the others run normally.
    let cancellation_target = if cycle == 0 {
        let index = consumers[0];
        let peer = nodes[index].handle.local_peer_id().parse::<PeerId>()?;
        nodes[0].handle.stress_hold_cancellation_requests(Some((transfer_id.clone(), peer))).await?;
        Some(index)
    } else {
        None
    };

    let started_and_cancelled: Result<Option<(usize, u64)>> = async {
        for index in consumers.iter().filter(|&&index| Some(index) != cancellation_target)
            .chain(cancellation_target.iter())
        {
            let manual = matches!(cycle, 1 | 2);
            #[cfg(feature = "stress-core")]
            if manual && nodes[*index].owner.is_some() {
                nodes[*index].sdk("providers", &provider_id, Some(&offer), 0).await?;
            }
            nodes[*index].request_file(&offer, &provider_id, manual).await
                .with_context(|| format!("start download on peer {index} in cycle {cycle} (manual={manual})"))?;
        }

        let Some(index) = cancellation_target else { return Ok(None); };
        let checkpoint = timeout(Duration::from_secs(90), async {
            loop {
                let node = &nodes[index];
                if let Some(error) = node.handle.worker_error() {
                    bail!("consumer {index} worker stopped before cancellation test: {error}");
                }
                let progress = node.handle.stress_transfer_progress(&transfer_id);
                if let Some(progress) = &progress
                    && matches!(progress.phase, TransferPhase::Complete | TransferPhase::Failed
                        | TransferPhase::DiscoveryFailed | TransferPhase::Unavailable)
                {
                    bail!("consumer {index} reached {:?} before the controlled cancellation checkpoint: {}/{}",
                        progress.phase, progress.completed_bytes, progress.total_bytes);
                }
                if let Some((verified, pending)) = node.handle.stress_cancellation_checkpoint(&transfer_id).await?
                    && let Some(mut progress) = progress
                {
                    progress.completed_bytes = verified;
                    if has_partial_in_flight_progress(&progress, pending) {
                        if !node.cancel(&offer).await.context("cancel repeated-cycle transfer at partial-progress checkpoint")? {
                            bail!("consumer {index} did not cancel the controlled in-flight transfer");
                        }
                        // The production cancellation command publishes actual
                        // retained bytes; verify them rather than trusting the
                        // earlier observer's progress snapshot.
                        let cancelled = node.handle.stress_transfer_progress(&transfer_id)
                            .context("missing cancellation receipt")?;
                        if cancelled.phase != TransferPhase::Cancelled
                            || cancelled.completed_bytes < verified
                            || cancelled.completed_bytes >= cancelled.total_bytes
                        {
                            bail!("consumer {index} cancellation did not retain partial verified progress: {:?} {}/{}",
                                cancelled.phase, cancelled.completed_bytes, cancelled.total_bytes);
                        }
                        return Ok((index, cancelled.completed_bytes));
                    }
                }
                sleep(Duration::from_millis(10)).await;
            }
        }).await.with_context(|| format!(
            "cycle {cycle}: controlled consumer did not reach partial verified progress with requests still in flight; {}",
            repeated_cycle_diagnostics(nodes, &consumers, &transfer_id, &provider_id),
        ))??;
        Ok(Some(checkpoint))
    }.await;

    // Always disarm, including on a queue/cancellation error. No held channel
    // survives into the manual retry or any subsequent cycle.
    if cancellation_target.is_some() {
        let released = nodes[0].handle.stress_hold_cancellation_requests(None).await;
        if started_and_cancelled.is_ok() {
            released.context("release cancellation fixture")?;
        }
    }
    if let Some((cancel_index, cancel_checkpoint)) = started_and_cancelled? {
        tracing::info!(
            cycle,
            consumer = cancel_index,
            verified_bytes_before_cancel = cancel_checkpoint,
            "cancelling an active repeated transfer after partial verified progress"
        );
        timeout(Duration::from_secs(10), async {
            loop {
                if nodes[cancel_index].handle.stress_transfer_phase(&transfer_id)
                    == Some(TransferPhase::Cancelled)
                {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
            }
        }).await.context("cancelled transfer never published its terminal status")?;
        nodes[cancel_index].request_file(&offer, &provider_id, false).await.context("manually retry cancelled transfer")?;
        timeout(Duration::from_secs(30), async {
            loop {
                match nodes[cancel_index].handle.stress_transfer_phase(&transfer_id) {
                    Some(TransferPhase::Cancelled) | None => {}
                    Some(TransferPhase::Failed | TransferPhase::DiscoveryFailed | TransferPhase::Unavailable) => {
                        bail!(
                            "manual retry remained terminal after cancellation: {:?}",
                            nodes[cancel_index].handle.stress_transfer_phase(&transfer_id)
                        );
                    }
                    Some(_) => return Ok(()),
                }
                sleep(Duration::from_millis(25)).await;
            }
        }).await.with_context(|| format!(
            "cycle {cycle}: manual retry did not replace the cancelled status; {}",
            repeated_cycle_diagnostics(nodes, &consumers, &transfer_id, &provider_id),
        ))??;
    }

    let completion = timeout(Duration::from_secs(300), async {
        loop {
            let mut all_complete = true;
            for index in &consumers {
                match nodes[*index].handle.stress_transfer_phase(&transfer_id) {
                    Some(TransferPhase::Complete) => {}
                    Some(TransferPhase::Failed | TransferPhase::DiscoveryFailed | TransferPhase::Unavailable) => {
                        bail!(
                            "cycle {cycle}: consumer {index} entered terminal failure phase {:?}; {}",
                            nodes[*index].handle.stress_transfer_phase(&transfer_id),
                            repeated_cycle_diagnostics(nodes, &consumers, &transfer_id, &provider_id),
                        );
                    }
                    _ => all_complete = false,
                }
            }
            if all_complete { return Ok(()); }
            sleep(Duration::from_millis(100)).await;
        }
    }).await;
    match completion {
        Ok(result) => result?,
        Err(_) => bail!(
            "cycle {cycle}: encrypted transfers did not complete within 300s; {}",
            repeated_cycle_diagnostics(nodes, &consumers, &transfer_id, &provider_id),
        ),
    }

    for index in &consumers {
        let installed = crate::download_store::find_verified_existing_file(
            &nodes[*index].downloads_dir,
            &filename,
            offer.total_bytes,
            &offer.sha256,
        ).await.context("verify repeated-cycle downloaded file")?
            .with_context(|| format!("cycle {cycle}: verified download missing on peer {index}"))?;
        verify_bytes(cycle_source, &installed).await
            .with_context(|| format!("cycle {cycle}: verify bytes on peer {index}"))?;
    }

    checkpoint("verified", action);
    // Completed transfers must not leave provider-discovery UI metadata behind.
    timeout(Duration::from_secs(5), async {
        loop {
            let clean = consumers.iter().all(|index| {
                !nodes[*index].handle.stress_provider_transfer_present(&transfer_id)
            });
            if clean { return; }
            sleep(Duration::from_millis(50)).await;
        }
    }).await.context("completed transfer retained a provider-peer snapshot entry")?;

    // The production behavior under test is that completed downloads become
    // providers automatically. Wait for each handoff before stopping the seed.
    timeout(Duration::from_secs(45), async {
        loop {
            let all_seeded = consumers.iter().all(|index| {
                nodes[*index].handle.seeded_files().iter()
                    .any(|seed| seed.transfer_id == transfer_id)
            });
            if all_seeded { return; }
            sleep(Duration::from_millis(100)).await;
        }
    }).await.with_context(|| format!("cycle {cycle}: automatic seed handoff did not complete"))?;

    for index in &consumers {
        #[cfg(feature = "stress-core")]
        if nodes[*index].owner.is_some() {
            nodes[*index].sdk("receipt", "", Some(&offer), offer.total_bytes).await?;
        }
        let stopped = nodes[*index].unseed(&offer).await
            .with_context(|| format!("stop auto-seed on consumer {index} after cycle {cycle}"))?;
        if !stopped {
            bail!("cycle {cycle}: consumer {index} did not unregister its automatic seed");
        }
        if let Some(installed) = crate::download_store::find_verified_existing_file(
            &nodes[*index].downloads_dir,
            &filename,
            offer.total_bytes,
            &offer.sha256,
        ).await? {
            tokio::fs::remove_file(installed).await
                .context("remove temporary repeated-cycle plaintext after seeding test")?;
        }
    }
    if !nodes[0].unseed(&offer).await
        .context("remove repeated-cycle source provider")?
    {
        bail!("cycle {cycle}: source provider did not unregister its seed");
    }
    if let Some(path) = unique_source {
        tokio::fs::remove_file(path).await.context("remove unique-content stress source")?;
    }
    // Snapshot deletion is performed by StopSeeding; this is a defensive cleanup
    // for a failed registration path and is harmless when the file is absent.
    if tokio::fs::try_exists(&snapshot).await.unwrap_or(false) {
        tokio::fs::remove_file(&snapshot).await.context("remove repeated-cycle provider snapshot")?;
    }
    checkpoint("unseeded", action);
    Ok(())
}

async fn run_control_plane_scenarios(
    nodes: &mut [StressNode],
    graph: &[HashSet<usize>],
) -> Result<String> {
    if nodes.len() < 3 {
        return Ok("skipped: signed membership churn requires at least 3 live peers".to_owned());
    }
    if !graph.get(1).is_some_and(|neighbors| neighbors.contains(&0)) {
        bail!("control-plane stress scenarios require peer 1 to have peer 0 as a direct neighbor");
    }
    let client_index = 1usize;
    let provider_id = nodes[0].handle.local_peer_id().to_owned();

    // Exercise local block/unblock decisions and confirm the worker reports the
    // exact policy state before waiting for the room-authorized reconnect.
    nodes[client_index].block(&provider_id, true).await
        .context("block room peer in the production peer-directory path")?;
    if !nodes[client_index].handle.blocked_peer_ids().contains(&provider_id) {
        bail!("block-peer action returned successfully but the blocked-peer watch snapshot did not update");
    }
    timeout(Duration::from_secs(30), async {
        loop {
            if !nodes[client_index].handle.connected_peer_ids().contains(&provider_id) {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    }).await.context("blocked peer remained connected after local block action")?;
    let refreshed = signed_stress_room_snapshot(nodes, graph[client_index].iter().copied(), &HashMap::new()).await?;
    nodes[client_index].handle.stress_apply_room_snapshot(STRESS_ROOM_ID.to_owned(), refreshed)
        .await.context("refresh signed room while provider is locally blocked")?;
    // Observe more than the instant at which the room-update command returned.
    for _ in 0..20 {
        if !nodes[client_index].handle.blocked_peer_ids().contains(&provider_id)
            || nodes[client_index].handle.connected_peer_ids().contains(&provider_id)
        {
            bail!("signed room refresh lost local block isolation: client={client_index} provider={provider_id}");
        }
        sleep(Duration::from_millis(100)).await;
    }
    nodes[client_index].block(&provider_id, false).await
        .context("unblock room peer in the production peer-directory path")?;
    timeout(Duration::from_secs(60), async {
        loop {
            if nodes[client_index].handle.connected_peer_ids().contains(&provider_id) {
                return Ok(());
            }
            if let Some(error) = nodes[client_index].handle.worker_error() {
                bail!("client worker stopped while reconnecting after unblock: {error}");
            }
            sleep(Duration::from_millis(250)).await;
        }
    }).await.context("room-authorized peer did not reconnect after unblock")??;

    // Apply a real signed membership snapshot that temporarily omits one
    // neighbor, then restore it. This tests the same DHT room-reconciliation
    // command used by the Matrix bridge without pretending to run a homeserver.
    let omitted_peer = graph[client_index].iter().copied()
        .find(|peer| *peer != 0)
        .context("client has no second neighbor for membership churn test")?;
    let omitted_peer_id = nodes[omitted_peer].handle.local_peer_id().to_owned();
    let trust_before = nodes[client_index].handle
        .stress_peer_trust_level(omitted_peer_id.clone()).await
        .context("inspect omitted peer trust before signed membership withdrawal")?;
    if trust_before != Some(crate::peer_manager::TrustLevel::RoomTrusted) {
        bail!(
            "membership-withdrawal scenario requires a room-only peer, but {omitted_peer_id} had trust {trust_before:?}; do not use explicit bootstrap trust for room neighbors"
        );
    }
    let mut reduced = Vec::new();
    for peer in graph[client_index].iter().copied().filter(|peer| *peer != omitted_peer) {
        let user_id = format!("@thematrix-stress-{}:example.org", nodes[peer].index);
        reduced.push(dht::stress_create_signed_room_announcement(
            &nodes[peer].data_dir,
            &user_id,
            vec![nodes[peer].address.clone()],
            nodes[peer].relay_server,
        ).await.context("sign reduced membership snapshot announcement")?);
    }
    nodes[client_index].handle.stress_apply_room_snapshot(
        STRESS_ROOM_ID.to_owned(),
        reduced,
    ).await.context("apply reduced room membership snapshot")?;
    timeout(Duration::from_secs(30), async {
        loop {
            if !nodes[client_index].handle.connected_peer_ids().contains(&omitted_peer_id) {
                return Ok(());
            }
            if let Some(error) = nodes[client_index].handle.worker_error() {
                bail!("client worker stopped while enforcing membership withdrawal: {error}");
            }
            sleep(Duration::from_millis(100)).await;
        }
    }).await.context("removed room member remained connected after signed membership withdrawal")??;
    let trust_after = nodes[client_index].handle
        .stress_peer_trust_level(omitted_peer_id.clone()).await
        .context("inspect peer trust after signed membership withdrawal")?;
    if trust_after.is_some() {
        bail!("withdrawn room member {omitted_peer_id} still has a peer-directory trust record: {trust_after:?}");
    }

    let mut restored = Vec::new();
    for peer in graph[client_index].iter().copied() {
        let user_id = format!("@thematrix-stress-{}:example.org", nodes[peer].index);
        restored.push(dht::stress_create_signed_room_announcement(
            &nodes[peer].data_dir,
            &user_id,
            vec![nodes[peer].address.clone()],
            nodes[peer].relay_server,
        ).await.context("sign restored membership snapshot announcement")?);
    }
    nodes[client_index].handle.stress_apply_room_snapshot(
        STRESS_ROOM_ID.to_owned(),
        restored,
    ).await.context("restore full room membership snapshot")?;
    timeout(Duration::from_secs(60), async {
        loop {
            let connected = nodes[client_index].handle.connected_peer_ids();
            if graph[client_index].iter().all(|peer| {
                connected.contains(nodes[*peer].handle.local_peer_id())
            }) {
                return;
            }
            sleep(Duration::from_millis(250)).await;
        }
    }).await.context("client did not recover its sparse room neighbors after membership restoration")?;
    let restored_trust = nodes[client_index].handle
        .stress_peer_trust_level(omitted_peer_id.clone()).await
        .context("inspect peer trust after signed membership restoration")?;
    if restored_trust != Some(crate::peer_manager::TrustLevel::RoomTrusted) {
        bail!("restored room member {omitted_peer_id} did not return to room-only trust: {restored_trust:?}");
    }

    Ok(format!("block/unblock + signed room-member removal/restoration exercised on client node {client_index}; omitted peer {omitted_peer_id} transitioned RoomTrusted -> absent -> RoomTrusted"))
}

fn accumulate_worker(total: &mut dht::StressWorkerStateCounts, next: dht::StressWorkerStateCounts) {
    total.local_seed_records = total.local_seed_records.saturating_add(next.local_seed_records);
    total.active_downloads = total.active_downloads.saturating_add(next.active_downloads);
    total.pending_file_requests = total.pending_file_requests.saturating_add(next.pending_file_requests);
    total.pending_offer_queries = total.pending_offer_queries.saturating_add(next.pending_offer_queries);
    total.pending_discovery_queries = total.pending_discovery_queries.saturating_add(next.pending_discovery_queries);
    total.queued_download_offers = total.queued_download_offers.saturating_add(next.queued_download_offers);
    total.pending_room_offers = total.pending_room_offers.saturating_add(next.pending_room_offers);
    total.pending_room_discoveries = total.pending_room_discoveries.saturating_add(next.pending_room_discoveries);
    total.completed_transfer_receipts = total.completed_transfer_receipts.saturating_add(next.completed_transfer_receipts);
    total.pending_provider_queries = total.pending_provider_queries.saturating_add(next.pending_provider_queries);
    total.published_provider_records = total.published_provider_records.saturating_add(next.published_provider_records);
    total.pending_relay_directory_requests = total.pending_relay_directory_requests.saturating_add(next.pending_relay_directory_requests);
    total.directory_oldest_secs = total.directory_oldest_secs.max(next.directory_oldest_secs);
    total.directory_overdue = total.directory_overdue.saturating_add(next.directory_overdue);
    total.directory_overdue_untracked = total.directory_overdue_untracked.saturating_add(next.directory_overdue_untracked);
    total.inventory_outstanding = total.inventory_outstanding.saturating_add(next.inventory_outstanding);
    total.seed_jobs = total.seed_jobs.saturating_add(next.seed_jobs);
    total.finalizing_downloads = total.finalizing_downloads.saturating_add(next.finalizing_downloads);
    total.recipient_pairs = total.recipient_pairs.saturating_add(next.recipient_pairs);
    total.progress_pairs = total.progress_pairs.saturating_add(next.progress_pairs);
    total.progress_capacity = total.progress_capacity.saturating_add(next.progress_capacity);
    total.retry_entries = total.retry_entries.saturating_add(next.retry_entries);
    total.pending_seed_inventory_requests = total.pending_seed_inventory_requests.saturating_add(next.pending_seed_inventory_requests);
    total.fallback_sends_inflight = total.fallback_sends_inflight.saturating_add(next.fallback_sends_inflight);
    total.fallback_sends_queued = total.fallback_sends_queued.saturating_add(next.fallback_sends_queued);
    total.relay_reservation_listeners = total.relay_reservation_listeners.saturating_add(next.relay_reservation_listeners);
    total.accepted_client_relay_reservations = total.accepted_client_relay_reservations.saturating_add(next.accepted_client_relay_reservations);
    total.dialing_peers = total.dialing_peers.saturating_add(next.dialing_peers);
    total.active_room_members = total.active_room_members.saturating_add(next.active_room_members);
}

const SOAK_CSV_COLUMN_COUNT: usize = 65;

fn write_soak_event_row(
    writer: &mut BufWriter<File>,
    sample: u64,
    elapsed_secs: u64,
    event: &str,
    node_count: usize,
    relay_role_nodes: usize,
    average_degree: Option<f64>,
) -> Result<()> {
    let mut fields = vec![String::new(); SOAK_CSV_COLUMN_COUNT];
    fields[0] = sample.to_string();
    fields[1] = elapsed_secs.to_string();
    fields[2] = event.to_owned();
    fields[3] = node_count.to_string();
    fields[4] = relay_role_nodes.to_string();
    if let Some(average_degree) = average_degree {
        // average_degree is column 8 (zero-based index 7).
        fields[7] = format!("{average_degree:.3}");
    }
    writeln!(writer, "{}", fields.join(","))?;
    writer.flush()?;
    Ok(())
}

/// Build a complete, origin-signed room view for a selected set of stress peers.
/// Address overrides let a scenario force one peer through a specific relay route
/// without changing the production room-announcement or admission code.
async fn signed_stress_room_snapshot(
    nodes: &[StressNode],
    peer_indexes: impl IntoIterator<Item = usize>,
    address_overrides: &HashMap<usize, Vec<String>>,
) -> Result<Vec<VerifiedAnnouncement>> {
    let mut peer_indexes = peer_indexes.into_iter().collect::<Vec<_>>();
    peer_indexes.sort_unstable();
    peer_indexes.dedup();

    let mut snapshot = Vec::with_capacity(peer_indexes.len());
    for peer_index in peer_indexes {
        let peer = nodes.get(peer_index)
            .with_context(|| format!("stress room snapshot references missing peer {peer_index}"))?;
        let addresses = address_overrides.get(&peer_index).cloned()
            .unwrap_or_else(|| vec![peer.address.clone()]);
        if addresses.is_empty() {
            bail!("stress room snapshot for peer {peer_index} has no dial addresses");
        }
        let user_id = format!("@thematrix-stress-{}:example.org", peer.index);
        snapshot.push(dht::stress_create_signed_room_announcement(
            &peer.data_dir,
            &user_id,
            addresses,
            peer.relay_server,
        ).await.with_context(|| format!("sign stress room announcement for peer {peer_index}"))?);
    }
    Ok(snapshot)
}

/// Verify that a client can actually be reached through a relay circuit,
/// not merely that a reservation was accepted. All three participants must
/// authorize one another: both circuit endpoints must be room members at the
/// relay, and the receiver must authorize the relay as a transport hop.
async fn run_forced_relay_circuit(
    nodes: &mut [StressNode],
    graph: &[HashSet<usize>],
    settings: &Settings,
) -> Result<String> {
    if settings.relay_nodes == 0
        || crate::config::current().relay.max_client_reservations == 0
    {
        return Ok("skipped: relay server roles or client reservation capacity disabled".to_owned());
    }

    if nodes.len() < 3 {
        return Ok("reservation coverage passed; forced third-party circuit skipped because it needs a distinct relay server, client and receiver (at least 3 live peers)".to_owned());
    }

    let client_index = nodes.iter().enumerate().find_map(|(index, node)| {
        (!node.relay_server
            && graph[index].len() >= 2
            && graph[index].iter().any(|peer| nodes[*peer].relay_server))
            .then_some(index)
    }).context("no ordinary client has both a relay-server neighbor and a distinct receiver neighbor")?;
    let relay_neighbor_indexes = graph[client_index].iter().copied()
        .filter(|peer| nodes[*peer].relay_server)
        .collect::<Vec<_>>();
    if graph[client_index].len() < 2 {
        return Ok("reservation coverage passed; forced circuit skipped because the selected client has no second neighbor to act as a receiver".to_owned());
    }

    let client_peer_id = nodes[client_index].handle.local_peer_id().to_owned();
    let address_watch = nodes[client_index].handle.subscribe_bootstrap_address();
    let (circuit_address, upstream_relay_index) = timeout(Duration::from_secs(90), async {
        loop {
            if let Some(error) = nodes[client_index].handle.worker_error() {
                bail!("relay client worker stopped before reservation acceptance: {error}");
            }
            let advertised = address_watch.borrow().clone();
            if let Some(address) = advertised
                && let Some(index) = relay_neighbor_indexes.iter().copied().find(|peer| {
                    let id = nodes[*peer].handle.local_peer_id();
                    address.contains(&format!("/p2p/{id}/p2p-circuit/"))
                })
            {
                let relay_id = nodes[index].handle.local_peer_id().to_owned();
                let state = nodes[client_index].handle.stress_relay_reservation_state(relay_id).await?;
                if state.address_known && state.accepted {
                    return Ok((address, index));
                }
            }
            // Reservation events need not change the advertised address.
            sleep(Duration::from_millis(250)).await;
        }
    }).await.context("relay client did not advertise a circuit address with an accepted reservation at the selected adjacent relay within 90s")??;
    let receiver_index = graph[client_index].iter().copied()
        .find(|peer| *peer != upstream_relay_index)
        .context("selected relay client has no distinct receiver peer")?;

    let relay_peer_id = nodes[upstream_relay_index].handle.local_peer_id().to_owned();
    let receiver_peer_id = nodes[receiver_index].handle.local_peer_id().to_owned();
    // The normal stress overlay intentionally gives each worker only its
    // sparse neighbors, while the production room policy requires the relay
    // server to recognize BOTH circuit endpoints as members of the same room.
    // Temporarily add only the missing route participants to these three
    // signed room views. This mirrors the full membership snapshot a real
    // Matrix room delivers without making the entire stress graph all-to-all.
    let relay_members = graph[upstream_relay_index].iter().copied()
        .chain([client_index, receiver_index]);
    let receiver_members = graph[receiver_index].iter().copied()
        .chain([upstream_relay_index, client_index]);
    let client_members = graph[client_index].iter().copied()
        .chain([upstream_relay_index, receiver_index]);

    // Only the destination (client) must reserve this relay. The receiver is
    // the circuit dialer and does not need an upstream reservation of its own.
    let receiver_overrides = HashMap::from([
        (client_index, vec![circuit_address.clone()]),
    ]);
    let no_address_overrides = HashMap::new();
    let relay_snapshot = signed_stress_room_snapshot(
        nodes, relay_members, &no_address_overrides,
    ).await.context("build relay server's temporary signed room authorization view")?;
    let receiver_snapshot = signed_stress_room_snapshot(
        nodes, receiver_members, &receiver_overrides,
    ).await.context("build receiver's temporary circuit-only signed room view")?;
    let client_snapshot = signed_stress_room_snapshot(
        nodes, client_members, &no_address_overrides,
    ).await.context("build client's temporary room authorization view")?;

    let (relay_applied, receiver_applied, client_applied) = tokio::join!(
        nodes[upstream_relay_index].handle.stress_apply_room_snapshot(
            STRESS_ROOM_ID.to_owned(), relay_snapshot,
        ),
        nodes[receiver_index].handle.stress_apply_room_snapshot(
            STRESS_ROOM_ID.to_owned(), receiver_snapshot,
        ),
        nodes[client_index].handle.stress_apply_room_snapshot(
            STRESS_ROOM_ID.to_owned(), client_snapshot,
        ),
    );
    relay_applied.context("apply temporary room authorization at relay server")?;
    receiver_applied.context("apply receiver's relay-hop and circuit-only peer routes")?;
    client_applied.context("apply client's temporary relay-room authorization view")?;

    // The client is the circuit destination. Its accepted reservation provides
    // the /p2p-circuit address that the receiver (the dialer) will use. A dialer
    // does not need its own reservation at the same relay.
    // Applying the signed snapshots can restart a reservation listener.
    // The server and the client publish acceptance on separate event loops.
    let mut last_reservation = None;
    timeout(Duration::from_secs(60), async {
        loop {
            for index in [client_index, upstream_relay_index] {
                if let Some(error) = nodes[index].handle.worker_error() {
                    bail!("relay fixture worker {index} stopped during reservation recovery: {error}");
                }
            }
            let (client_state, server_state) = tokio::try_join!(
                nodes[client_index].handle.stress_relay_reservation_state(relay_peer_id.clone()),
                nodes[upstream_relay_index].handle.stress_relay_circuit_state(&receiver_peer_id, &client_peer_id),
            )?;
            if client_state.address_known && client_state.accepted && server_state.destination_reserved {
                return Ok::<_, anyhow::Error>(());
            }
            last_reservation = Some((client_state, server_state));
            sleep(Duration::from_millis(250)).await;
        }
    }).await.with_context(|| format!(
        "forced relay reservation did not converge within 60s after the signed room update: transport={} relay={relay_peer_id} destination={client_peer_id} last_client_and_server_states={last_reservation:?}",
        settings.transport,
    ))??;

    // Fail fast with the exact missing authorization rather than waiting for
    // a circuit dial that the room-membership gate will correctly reject.
    for (owner_index, member_index, relationship) in [
        (upstream_relay_index, client_index, "relay -> client endpoint"),
        (upstream_relay_index, receiver_index, "relay -> receiver endpoint"),
        (receiver_index, upstream_relay_index, "receiver -> relay hop"),
        (receiver_index, client_index, "receiver -> client endpoint"),
        (client_index, upstream_relay_index, "client -> relay hop"),
        (client_index, receiver_index, "client -> receiver endpoint"),
    ] {
        let trust = nodes[owner_index].handle
            .stress_peer_trust_level(nodes[member_index].handle.local_peer_id().to_owned())
            .await
            .with_context(|| format!("inspect signed room trust for {relationship}"))?;
        if trust != Some(crate::peer_manager::TrustLevel::RoomTrusted) {
            bail!(
                "forced relay precondition failed: {relationship} is not room-authorized (observed trust {trust:?}); participants client={client_index}, relay={upstream_relay_index}, receiver={receiver_index}"
            );
        }
    }

    // Wait until both endpoints and the relay have the required direct
    // control-plane links before forcing the data path through the circuit.
    timeout(Duration::from_secs(30), async {
        loop {
            let client_links = nodes[client_index].handle.connected_peer_ids();
            let relay_links = nodes[upstream_relay_index].handle.connected_peer_ids();
            let receiver_links = nodes[receiver_index].handle.connected_peer_ids();
            if client_links.contains(&relay_peer_id)
                && client_links.contains(&receiver_peer_id)
                && relay_links.contains(&client_peer_id)
                && relay_links.contains(&receiver_peer_id)
                && receiver_links.contains(&client_peer_id)
                && receiver_links.contains(&relay_peer_id)
            {
                return Ok(());
            }
            for index in [client_index, upstream_relay_index, receiver_index] {
                if let Some(error) = nodes[index].handle.worker_error() {
                    bail!("relay fixture worker {index} stopped before circuit setup: {error}");
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    }).await.context(
        "relay fixture did not establish its authorized client/relay/receiver control-plane links"
    )??;

    // Force exactly one direction: receiver dials the client through the
    // client's accepted relay reservation. Pinning the client's reverse route
    // to an empty set prevents a competing direct or reciprocal dial from
    // winning the race. The stress-only hook removes prior Kademlia/bootstrap
    // addresses, overrides cached retry candidates and rejects later Identify
    // addresses outside each endpoint's pin.
    nodes[receiver_index].handle.stress_set_peer_dial_addresses(
        client_peer_id.clone(),
        Some(vec![circuit_address.to_string()]),
    ).await.context("pin receiver's client route to the selected relay circuit")?;
    nodes[client_index].handle.stress_set_peer_dial_addresses(
        receiver_peer_id.clone(),
        Some(Vec::new()),
    ).await.context("suppress client's competing outbound dial to receiver")?;
    let receiver_dial_state = nodes[receiver_index].handle
        .stress_peer_dial_address_state(client_peer_id.clone()).await?;
    let client_dial_state = nodes[client_index].handle
        .stress_peer_dial_address_state(receiver_peer_id.clone()).await?;
    if !receiver_dial_state.forced
        || receiver_dial_state.effective_addresses != vec![circuit_address.to_string()]
        || !client_dial_state.forced
        || !client_dial_state.effective_addresses.is_empty()
    {
        bail!(
            "forced relay fixture did not install the one-way circuit dial pins: receiver={receiver_dial_state:?}, client={client_dial_state:?}"
        );
    }

    // Close both sides after the pins are installed. Closing only the receiver
    // side leaves room for the client to preserve or recreate its direct route
    // through another room-dial path. The DHT stress hook makes disconnect
    // idempotent so the two workers can race their close notifications safely.
    let (receiver_disconnect, client_disconnect) = tokio::join!(
        nodes[receiver_index].handle.stress_disconnect_peer(client_peer_id.clone()),
        nodes[client_index].handle.stress_disconnect_peer(receiver_peer_id.clone()),
    );
    receiver_disconnect.context("close receiver-side endpoint connection before relay-only redial")?;
    client_disconnect.context("close client-side endpoint connection before relay-only redial")?;

    // Do not begin accepting a relayed result while an old direct path is still
    // preferred in the connection metadata. The two room-routing peers must
    // first report no direct route (or an already-established relay route).
    timeout(Duration::from_secs(30), async {
        loop {
            let receiver_route = nodes[receiver_index].handle.peer_connection_details()
                .get(&client_peer_id).copied();
            let client_route = nodes[client_index].handle.peer_connection_details()
                .get(&receiver_peer_id).copied();
            let receiver_direct = receiver_route.is_some_and(|(is_relayed, _)| !is_relayed);
            let client_direct = client_route.is_some_and(|(is_relayed, _)| !is_relayed);
            if !receiver_direct && !client_direct {
                return Ok(());
            }
            for index in [client_index, receiver_index] {
                if let Some(error) = nodes[index].handle.worker_error() {
                    bail!("relay endpoint worker {index} stopped while closing the direct route: {error}");
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    }).await.context("direct endpoint route remained active after bidirectional stress disconnect")??;

    // Register a fresh seed only after the direct route is gone. The
    // inventory watchdog now competes with circuit reconnection in the same
    // worker, and the new offer cannot be satisfied by an old direct snapshot.
    let mut payload = vec![0u8; 8192];
    rand::rngs::OsRng.try_fill_bytes(&mut payload).context("generate fresh relay payload")?;
    let transfer_id = format!("thematrix-relay-inventory-{}", uuid::Uuid::new_v4());
    let filename = format!("{transfer_id}.bin");
    let offer = build_offer(transfer_id.clone(), filename.clone(), &payload)?;
    let source = nodes[client_index].data_dir.join(&filename);
    tokio::fs::write(&source, &payload).await?;
    let snapshot = transfer::create_downloaded_provider_snapshot(&nodes[client_index].data_dir, &offer, &source).await?;
    nodes[client_index].handle.advertise_file(offer.clone(), snapshot.clone()).await?;
    let mut next_inventory_refresh = Instant::now();
    let reconnect = timeout(Duration::from_secs(90), async {
        loop {
            if Instant::now() >= next_inventory_refresh {
                // Exercise targeted recovery without letting the test dial
                // directly or bypass the production priority scheduler.
                nodes[receiver_index].handle.refresh_room_seed_inventory_from_peer(client_peer_id.clone()).await?;
                next_inventory_refresh = Instant::now() + Duration::from_secs(5);
            }
            let receiver_relayed = nodes[receiver_index].handle.peer_connection_details()
                .get(&client_peer_id).is_some_and(|(is_relayed, _)| *is_relayed);
            let client_relayed = nodes[client_index].handle.peer_connection_details()
                .get(&receiver_peer_id).is_some_and(|(is_relayed, _)| *is_relayed);
            if receiver_relayed && client_relayed { return Ok(()); }
            for index in [client_index, upstream_relay_index, receiver_index] {
                if let Some(error) = nodes[index].handle.worker_error() {
                    bail!("relay path worker {index} stopped during circuit reconnection: {error}");
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    }).await;
    if reconnect.is_err() {
        let receiver_links = nodes[receiver_index].handle.connected_peer_ids()
            .into_iter().collect::<Vec<_>>();
        let client_links = nodes[client_index].handle.connected_peer_ids()
            .into_iter().collect::<Vec<_>>();
        let relay_links = nodes[upstream_relay_index].handle.connected_peer_ids()
            .into_iter().collect::<Vec<_>>();
        let relay_counts = nodes[upstream_relay_index].handle.stress_resource_counts();
        let client_counts = nodes[client_index].handle.stress_resource_counts();
        let receiver_route = nodes[receiver_index].handle.peer_connection_details()
            .get(&client_peer_id).copied();
        let client_route = nodes[client_index].handle.peer_connection_details()
            .get(&receiver_peer_id).copied();
        let receiver_dial_state = nodes[receiver_index].handle
            .stress_peer_dial_address_state(client_peer_id.clone()).await
            .map(|state| format!("{state:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let client_dial_state = nodes[client_index].handle
            .stress_peer_dial_address_state(receiver_peer_id.clone()).await
            .map(|state| format!("{state:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let receiver_trust_for_relay = nodes[receiver_index].handle
            .stress_peer_trust_level(relay_peer_id.clone()).await
            .map(|trust| format!("{trust:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let client_reservation_state = nodes[client_index].handle
            .stress_relay_reservation_state(relay_peer_id.clone()).await
            .map(|state| format!("{state:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let circuit_state = nodes[upstream_relay_index].handle
            .stress_relay_circuit_state(&receiver_peer_id, &client_peer_id).await
            .map(|state| format!("{state:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let inventory_state = nodes[receiver_index].handle
            .stress_seed_inventory_peer_state(client_peer_id.clone()).await
            .map(|state| format!("{state:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let relay_trust_for_client = nodes[upstream_relay_index].handle
            .stress_peer_trust_level(client_peer_id.clone()).await
            .map(|trust| format!("{trust:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        let relay_trust_for_receiver = nodes[upstream_relay_index].handle
            .stress_peer_trust_level(receiver_peer_id.clone()).await
            .map(|trust| format!("{trust:?}"))
            .unwrap_or_else(|error| format!("error:{error:#}"));
        bail!(
            "receiver failed to reconnect through the circuit-only address within 90s; client destination node={client_index} ({client_peer_id}) route={client_route:?} accepted_upstream_reservations={} selected_relay_reservation={client_reservation_state} reverse_dial_addresses={client_dial_state} links={client_links:?}, relay node={upstream_relay_index} ({relay_peer_id}) links={relay_links:?} server_enabled={} server_accepted_reservations={} active_circuits={} exact_circuit_state={circuit_state} relay_trust={{client:{relay_trust_for_client},receiver:{relay_trust_for_receiver}}}, receiver dialer node={receiver_index} ({receiver_peer_id}) route={receiver_route:?} dial_addresses={receiver_dial_state} trust_for_relay={receiver_trust_for_relay} links={receiver_links:?} inventory_recovery={inventory_state}",
            client_counts.private_worker_state.accepted_client_relay_reservations,
            nodes[upstream_relay_index].handle.is_relay_server_enabled(),
            relay_counts.relay_server_reservations,
            relay_counts.relay_server_circuits,
        );
    }
    reconnect.context("forced relay circuit reconnection timed out")??;

    timeout(Duration::from_secs(30), async {
        loop {
            let observed = nodes[upstream_relay_index].handle
                .stress_relay_circuit_state(&receiver_peer_id, &client_peer_id).await?;
            if observed.active_circuits > 0 { return Ok::<_, anyhow::Error>(observed.active_circuits); }
            sleep(Duration::from_millis(100)).await;
        }
    }).await.context(
        "upstream relay server did not observe this exact circuit after both endpoints reported relayed routes"
    )??;

    timeout(Duration::from_secs(120), async {
        loop {
            let receiver_relayed = nodes[receiver_index].handle.peer_connection_details()
                .get(&client_peer_id).is_some_and(|(relayed, _)| *relayed);
            let client_relayed = nodes[client_index].handle.peer_connection_details()
                .get(&receiver_peer_id).is_some_and(|(relayed, _)| *relayed);
            let observed = nodes[upstream_relay_index].handle
                .stress_relay_circuit_state(&receiver_peer_id, &client_peer_id).await?;
            let inventory_seen = nodes[receiver_index].handle.room_seed_inventory().iter().any(|entry|
                entry.offer.transfer_id == transfer_id && entry.provider_peer_ids.contains(&client_peer_id));
            if receiver_relayed && client_relayed && observed.active_circuits > 0 && inventory_seen {
                return Ok::<_, anyhow::Error>(());
            }
            if Instant::now() >= next_inventory_refresh {
                nodes[receiver_index].handle.refresh_room_seed_inventory_from_peer(client_peer_id.clone()).await?;
                next_inventory_refresh = Instant::now() + Duration::from_secs(5);
            }
            sleep(Duration::from_millis(250)).await;
        }
    }).await.context("fresh seed inventory did not converge over the forced relay circuit")??;
    let receiver = &nodes[receiver_index];
    let provider = &nodes[client_index];
    let diagnostics = || format!(
        "transfer={transfer_id} receiver={receiver_index} provider={client_index} relay={upstream_relay_index} phase={:?} receiver_route={:?} provider_route={:?} pending_requests={} receiver_error={:?} provider_error={:?} relay_error={:?}",
        receiver.handle.stress_transfer_phase(&transfer_id),
        receiver.handle.peer_connection_details().get(&client_peer_id),
        provider.handle.peer_connection_details().get(&receiver_peer_id),
        receiver.handle.stress_resource_counts().private_worker_state.pending_file_requests,
        receiver.handle.worker_error(), provider.handle.worker_error(), nodes[upstream_relay_index].handle.worker_error(),
    );
    timeout(Duration::from_secs(120), async {
        #[cfg(feature = "stress-core")]
        if receiver.owner.is_some() {
            receiver.sdk("relay", &client_peer_id, None, 0).await?;
            provider.sdk("relay", &receiver_peer_id, None, 0).await?;
        }
        receiver.request_file(&offer, &client_peer_id, false).await.context("request encrypted download from relayed provider")?;
        loop {
            for (node, remote) in [(receiver, &client_peer_id), (provider, &receiver_peer_id)] {
                if node.handle.peer_connection_details().get(remote).is_some_and(|(relayed, _)| !relayed) {
                    bail!("direct route appeared during circuit-only download");
                }
            }
            match receiver.handle.stress_transfer_phase(&transfer_id) {
                Some(TransferPhase::Complete) => break,
                Some(TransferPhase::Failed | TransferPhase::Unavailable | TransferPhase::DiscoveryFailed | TransferPhase::Cancelled) =>
                    bail!("circuit-only download entered a terminal failure phase"),
                _ => sleep(Duration::from_millis(100)).await,
            }
        }
        let installed = crate::download_store::find_verified_existing_file(
            &receiver.downloads_dir, &filename, offer.total_bytes, &offer.sha256,
        ).await?.context("verified relayed download missing")?;
        if tokio::fs::read(&installed).await? != payload {
            bail!("relayed file differs from source bytes");
        }
        while !receiver.handle.seeded_files().iter().any(|seed| seed.transfer_id == transfer_id) {
            sleep(Duration::from_millis(100)).await;
        }
        #[cfg(feature = "stress-core")]
        if receiver.owner.is_some() {
            receiver.sdk("receipt", "", Some(&offer), offer.total_bytes).await?;
        }
        if !receiver.unseed(&offer).await? {
            bail!("receiver could not stop automatic seed after relayed download");
        }
        tokio::fs::remove_file(installed).await?;
        Ok::<_, anyhow::Error>(())
    }).await.context("relay download or seed cleanup exceeded 120 seconds")
        .and_then(|result| result).with_context(diagnostics)?;
    let circuits = nodes[upstream_relay_index].handle
        .stress_relay_circuit_state(&receiver_peer_id, &client_peer_id).await?.active_circuits;
    nodes[client_index].unseed(&offer).await?;
    let _ = tokio::fs::remove_file(source).await;
    let _ = tokio::fs::remove_file(snapshot).await;
    apply_signed_room_views(nodes, graph).await
        .context("restore direct signed room addresses after relay-circuit scenario")?;
    nodes[receiver_index].handle
        .stress_set_peer_dial_addresses(client_peer_id.clone(), None).await
        .context("release receiver's temporary circuit-only route pin")?;
    nodes[client_index].handle
        .stress_set_peer_dial_addresses(receiver_peer_id.clone(), None).await
        .context("release client's temporary circuit-only route pin")?;
    wait_for_overlay(nodes, graph).await
        .context("direct sparse overlay did not recover after relay-circuit scenario")?;

    Ok(format!(
        "PASS: receiver {receiver_index} reconnected to client {client_index} through relay {upstream_relay_index}; both ends report the relayed connection and server observed {circuits} active circuit(s) for this pair; fresh inventory and verified encrypted payload received via relay; temporary room authorization restored to sparse membership"
    ))
}

// An 8h / 900s run needs a time-zero action to actually fit 32 cycles.
// Keep the initial idle interval when a smaller non-SDK workload fits.
fn activity_plan(seconds: u64, interval: u64, cap: usize, sdk: bool) -> (Option<Duration>, usize) {
    if interval == 0 || seconds == 0 {
        return (None, 0);
    }
    let slots = seconds.div_ceil(interval) as usize;
    let first = if sdk || cap >= slots { 0 } else { interval };
    (Some(Duration::from_secs(first)), cap.min(slots))
}

fn verify_cycles(actual: usize, expected: usize) -> Result<()> {
    if actual != expected {
        bail!("incomplete soak: ran {actual}/{expected} scheduled cycles");
    }
    Ok(())
}

async fn run_live_soak(
    nodes: &mut [StressNode],
    graph: &[HashSet<usize>],
    settings: &Settings,
    expected_seed_transfer_id: &str,
    expected_seed_peer_id: &str,
    reusable_source_path: &PathBuf,
) -> Result<String> {
    if nodes.is_empty() || nodes.len() != graph.len() {
        bail!("live soak requires a non-empty peer set and matching sparse topology");
    }
    if let Some(parent) = settings.soak_csv_output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut csv = BufWriter::new(File::create(&settings.soak_csv_output)
        .with_context(|| format!("create live soak CSV {}", settings.soak_csv_output.display()))?);
    if let Some(parent) = settings.worker_csv_output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut worker_csv = BufWriter::new(File::create(&settings.worker_csv_output)
        .with_context(|| format!("create per-worker stress CSV {}", settings.worker_csv_output.display()))?);
    writeln!(
        worker_csv,
        "sample,elapsed_secs,node_index,peer_id,role,connected_peers,peer_health_records,healthy_peers,seeded_files,provider_transfer_entries,room_seed_inventory_entries,relay_directory_records,transfer_status_rows,relay_client_reservation_listeners,relay_client_accepted_reservations,relay_server_reservations,relay_server_circuits,local_seed_records,active_downloads,pending_file_requests,pending_offer_queries,pending_discovery_queries,queued_download_offers,pending_room_offers,pending_room_discoveries,completed_transfer_receipts,pending_provider_queries,published_provider_records,pending_relay_directory_requests,pending_seed_inventory_requests,fallback_sends_inflight,fallback_sends_queued,relay_reservation_listeners,dialing_peers,active_room_members,directory_oldest_secs,directory_overdue,directory_overdue_untracked,inventory_outstanding,seed_jobs,finalizing_downloads,retry_entries"
    )?;
    worker_csv.flush()?;
    writeln!(
        csv,
        "sample,elapsed_secs,event,node_count,relay_role_nodes,total_connections,min_degree,average_degree,max_degree,inventory_entries,seeded_files,provider_transfer_entries,relay_directory_records,healthy_peers,transfer_status_rows,local_seed_records,active_downloads,pending_file_requests,pending_offer_queries,pending_discovery_queries,queued_download_offers,pending_room_offers,pending_room_discoveries,completed_transfer_receipts,pending_provider_queries,published_provider_records,pending_relay_directory_requests,pending_seed_inventory_requests,fallback_sends_inflight,fallback_sends_queued,relay_reservation_listeners,accepted_client_relay_reservations,dialing_peers,active_room_members,relay_client_reservations,relay_server_reservations,relay_server_circuits,rss_mib,rss_growth_mib,anonymous_rss_mib,anonymous_growth_mib,file_rss_mib,virtual_size_mib,cgroup_memory_mib,rss_high_water_mib,open_fds,threads,cpu_ticks,directory_oldest_secs,directory_overdue,directory_overdue_untracked,inventory_outstanding,seed_jobs,finalizing_downloads,retry_entries,runner,transport,file_mib,transfer_clients,cycle_cap,activity_interval_secs,cycles_scheduled,cycles_completed,rust_live_bytes,rust_peak_bytes"
    )?;
    csv.flush()?;

    let duration = Duration::from_secs(settings.soak_hours.saturating_mul(3_600));
    let sample_interval = Duration::from_secs(settings.sample_secs);
    let started = Instant::now();
    let mut next_restart = if settings.restart_every_secs == 0 {
        None
    } else {
        Some(Duration::from_secs(settings.restart_every_secs))
    };
    #[cfg(feature = "stress-core")]
    let sdk_soak = nodes[0].owner.is_some();
    #[cfg(not(feature = "stress-core"))]
    let sdk_soak = false;
    let (mut next_activity, expected_cycles) = activity_plan(
        duration.as_secs(), settings.activity_interval_secs, settings.transfer_cycles, sdk_soak,
    );
    let runner = if sdk_soak { "stress-core" } else { "swarm-stress" };
    println!("[OVERNIGHT SOAK] runner={runner} transport={} cycles_scheduled={expected_cycles} cycle_cap={} heap_tracking={}",
        settings.transport, settings.transfer_cycles, cfg!(feature = "stress-heap"));
    let mut activity_cycles = 0usize;
    let mut sample = 0_u64;
    let mut restarts = 0_u64;
    let mut min_degree_seen = usize::MAX;
    let mut degree_sum = 0_u128;
    let mut degree_samples = 0_u128;
    let mut zero_degree_samples = 0_u64;
    let mut zero_degree_streak = 0_u64;
    let mut max_zero_degree_streak = 0_u64;
    let mut next_restart_index = 0usize;
    let mut memory_baseline: Option<ResourceSnapshot> = None;
    let mut over_budget_streak = 0usize;
    let mut client_reservations = 0usize;
    let mut server_reservations = 0usize;
    let mut server_circuits = 0usize;

    println!(
        "[OVERNIGHT SOAK] {} live Swarms for {} hours; sample every {}s; restart every {}s; periodic transfer actions every {}s",
        nodes.len(), settings.soak_hours, settings.sample_secs, settings.restart_every_secs,
        settings.activity_interval_secs,
    );

    checkpoint("soak_start", 0);
    let mut snapshots = Vec::with_capacity(nodes.len());
    while started.elapsed() < duration {
        if let Some(restart_at) = next_restart
            && started.elapsed() >= restart_at
        {
            let index = next_restart_index % nodes.len();
            println!(
                "[OVERNIGHT SOAK] restarting node {} after {} seconds",
                index, started.elapsed().as_secs(),
            );
            checkpoint("before_restart", activity_cycles);
            restart_node(&mut nodes[index], &settings.transport).await
                .with_context(|| format!("restart soak peer {index}"))?;
            apply_signed_room_views(nodes, graph).await
                .context("reapply signed sparse-room snapshot after soak restart")?;
            wait_for_overlay(nodes, graph).await
                .context("sparse overlay did not recover after soak restart")?;
            if index == 0 {
                timeout(Duration::from_secs(30), async {
                    loop {
                        let restored = nodes[0].handle.seeded_files().iter()
                            .any(|file| file.transfer_id == expected_seed_transfer_id);
                        if restored { break; }
                        sleep(Duration::from_millis(200)).await;
                    }
                }).await.context("original seeder did not restore its completed-file seed after restart")?;
                if nodes[0].handle.local_peer_id() != expected_seed_peer_id {
                    bail!("original seeder changed Peer ID while restoring its durable seed");
                }
                let expected_neighbors = sparse_room_neighbor_indexes(graph, 0);
                if expected_neighbors.is_empty() {
                    bail!("restarted original seeder has no direct room neighbors in the configured sparse topology");
                }
                wait_for_restored_seed_in_neighbor_inventories(
                    nodes,
                    &expected_neighbors,
                    expected_seed_transfer_id,
                    expected_seed_peer_id,
                ).await.with_context(|| {
                    format!(
                        "restored seeder did not reappear in direct neighboring live inventories {:?}",
                        expected_neighbors,
                    )
                })?;
            }
            checkpoint("recovered", activity_cycles);
            restarts = restarts.saturating_add(1);
            next_restart_index = next_restart_index.saturating_add(1);
            next_restart = Some(restart_at + Duration::from_secs(settings.restart_every_secs));
            write_soak_event_row(
                &mut csv,
                sample,
                started.elapsed().as_secs(),
                "restart",
                nodes.len(),
                settings.relay_nodes,
                None,
            )?;
        }

        if let Some(activity_at) = next_activity
            && started.elapsed() >= activity_at
            && activity_cycles < expected_cycles
        {
            // Short host checks exercise the repeat path without requiring
            // an in-flight cancellation window on a tiny loopback fixture.
            let cycle = if settings.short_check { 3 } else { activity_cycles };
            checkpoint("before_transfer", activity_cycles + 1);
            run_repeated_transfer_cycle(nodes, settings, reusable_source_path, cycle)
                .await.with_context(|| format!("periodic transfer/seed lifecycle action {}", activity_cycles + 1))?;
            activity_cycles += 1;
            checkpoint("cycle_released", activity_cycles);
            next_activity = activity_at.checked_add(Duration::from_secs(settings.activity_interval_secs));
        }

        #[cfg(feature = "stress-core")]
        if sdk_soak {
            checkpoint("before_sdk_sample", activity_cycles);
            for node in nodes.iter() {
                node.sdk("sample", node.handle.local_peer_id(), None, sample + 1).await?;
            }
            checkpoint("after_sdk_sample", activity_cycles);
            println!("[stress-core] SDK sample={} checked={} restarts={} cycles={}",
                sample + 1, nodes.len(), restarts, activity_cycles);
        }

        // Count-only snapshots avoid allocating and sorting whole peer, inventory,
        // seed, relay-directory and transfer-progress collections on every sample.
        let mut total_connections = 0usize;
        let mut min_degree = usize::MAX;
        let mut max_degree = 0usize;
        let mut inventory_entries = 0usize;
        let mut seeded_files = 0usize;
        let mut provider_entries = 0usize;
        let mut relay_records = 0usize;
        let mut healthy_peers = 0usize;
        let mut transfer_rows = 0usize;
        let mut private_state = dht::StressWorkerStateCounts::default();
        client_reservations = 0;
        server_reservations = 0;
        server_circuits = 0;
        snapshots.clear();
        for (index, node) in nodes.iter().enumerate() {
            let counts = node.handle.stress_resource_counts();
            snapshots.push(counts);
            total_connections = total_connections.saturating_add(counts.connected_peers);
            min_degree = min_degree.min(counts.connected_peers);
            max_degree = max_degree.max(counts.connected_peers);
            inventory_entries = inventory_entries.saturating_add(counts.room_seed_inventory_entries);
            seeded_files = seeded_files.saturating_add(counts.seeded_files);
            provider_entries = provider_entries.saturating_add(counts.provider_transfer_entries);
            relay_records = relay_records.saturating_add(counts.relay_directory_records);
            healthy_peers = healthy_peers.saturating_add(counts.healthy_peers);
            transfer_rows = transfer_rows.saturating_add(counts.transfer_status_rows);
            accumulate_worker(&mut private_state, counts.private_worker_state);
            client_reservations = client_reservations.saturating_add(counts.relay_client_reservations);
            server_reservations = server_reservations.saturating_add(counts.relay_server_reservations);
            server_circuits = server_circuits.saturating_add(counts.relay_server_circuits);
            if counts.connected_peers < graph[index].len() {
                tracing::debug!(
                    node = index,
                    actual_degree = counts.connected_peers,
                    expected_degree = graph[index].len(),
                    "live soak observed a sparse-overlay degree reduction"
                );
            }
        }
        if min_degree == usize::MAX {
            min_degree = 0;
        }
        if min_degree == 0 {
            zero_degree_samples = zero_degree_samples.saturating_add(1);
            zero_degree_streak = zero_degree_streak.saturating_add(1);
            max_zero_degree_streak = max_zero_degree_streak.max(zero_degree_streak);
        } else {
            zero_degree_streak = 0;
        }
        min_degree_seen = min_degree_seen.min(min_degree);
        degree_sum = degree_sum.saturating_add(total_connections as u128);
        degree_samples = degree_samples.saturating_add(nodes.len() as u128);
        sample = sample.saturating_add(1);

        let worker_elapsed = started.elapsed().as_secs();
        for (node, counts) in nodes.iter().zip(&snapshots) {
            let state = counts.private_worker_state;
            writeln!(
                worker_csv,
                "{sample},{worker_elapsed},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                node.index,
                node.handle.local_peer_id(),
                if node.relay_server { "relay-server" } else { "client" },
                counts.connected_peers,
                counts.peer_health_records,
                counts.healthy_peers,
                counts.seeded_files,
                counts.provider_transfer_entries,
                counts.room_seed_inventory_entries,
                counts.relay_directory_records,
                counts.transfer_status_rows,
                counts.relay_client_reservations,
                state.accepted_client_relay_reservations,
                counts.relay_server_reservations,
                counts.relay_server_circuits,
                state.local_seed_records,
                state.active_downloads,
                state.pending_file_requests,
                state.pending_offer_queries,
                state.pending_discovery_queries,
                state.queued_download_offers,
                state.pending_room_offers,
                state.pending_room_discoveries,
                state.completed_transfer_receipts,
                state.pending_provider_queries,
                state.published_provider_records,
                state.pending_relay_directory_requests,
                state.pending_seed_inventory_requests,
                state.fallback_sends_inflight,
                state.fallback_sends_queued,
                state.relay_reservation_listeners,
                state.dialing_peers,
                state.active_room_members,
                state.directory_oldest_secs,
                state.directory_overdue,
                state.directory_overdue_untracked,
                state.inventory_outstanding,
                state.seed_jobs,
                state.finalizing_downloads,
                state.retry_entries,
            )?;
        }
        worker_csv.flush()?;

        #[cfg(feature = "stress-heap")]
        println!("[STRESS RETENTION] sample={sample} elapsed_secs={worker_elapsed} recipient_pairs={} progress_pairs={} progress_capacity={} runtime_tasks={}",
            private_state.recipient_pairs, private_state.progress_pairs, private_state.progress_capacity,
            tokio::runtime::Handle::current().metrics().num_alive_tasks());
        let (live_bytes, peak_bytes) = heap_bytes();
        let resources = ResourceSnapshot::capture();
        if sample == 5 {
            // Ignore initial startup and cache warm-up; growth is compared against
            // a settled five-sample baseline rather than the first post-boot sample.
            memory_baseline = Some(resources);
        }
        let rss_growth = memory_baseline.and_then(|baseline| {
            Some(resources.rss_mib? - baseline.rss_mib?)
        });
        let anonymous_growth = memory_baseline.and_then(|baseline| {
            Some(resources.anonymous_rss_mib? - baseline.anonymous_rss_mib?)
        });
        if let (Some(limit), Some(growth)) = (settings.max_rss_growth_mib, rss_growth) {
            if sample > 5 && growth > limit {
                over_budget_streak = over_budget_streak.saturating_add(1);
            } else {
                over_budget_streak = 0;
            }
        }
        let local_seed_records = private_state.local_seed_records;
        let active_downloads = private_state.active_downloads;
        let pending_file_requests = private_state.pending_file_requests;
        let pending_offer_queries = private_state.pending_offer_queries;
        let pending_discovery_queries = private_state.pending_discovery_queries;
        let queued_download_offers = private_state.queued_download_offers;
        let pending_room_offers = private_state.pending_room_offers;
        let pending_room_discoveries = private_state.pending_room_discoveries;
        let completed_transfer_receipts = private_state.completed_transfer_receipts;
        let pending_provider_queries = private_state.pending_provider_queries;
        let published_provider_records = private_state.published_provider_records;
        let pending_relay_directory_requests = private_state.pending_relay_directory_requests;
        let pending_seed_inventory_requests = private_state.pending_seed_inventory_requests;
        let fallback_sends_inflight = private_state.fallback_sends_inflight;
        let fallback_sends_queued = private_state.fallback_sends_queued;
        let relay_reservation_listeners = private_state.relay_reservation_listeners;
        let accepted_client_relay_reservations = private_state.accepted_client_relay_reservations;
        let dialing_peers = private_state.dialing_peers;
        let active_room_members = private_state.active_room_members;
        let elapsed = started.elapsed().as_secs();
        writeln!(
            csv,
            "{sample},{elapsed},sample,{},{},{total_connections},{min_degree},{:.3},{max_degree},{inventory_entries},{seeded_files},{provider_entries},{relay_records},{healthy_peers},{transfer_rows},{local_seed_records},{active_downloads},{pending_file_requests},{pending_offer_queries},{pending_discovery_queries},{queued_download_offers},{pending_room_offers},{pending_room_discoveries},{completed_transfer_receipts},{pending_provider_queries},{published_provider_records},{pending_relay_directory_requests},{pending_seed_inventory_requests},{fallback_sends_inflight},{fallback_sends_queued},{relay_reservation_listeners},{accepted_client_relay_reservations},{dialing_peers},{active_room_members},{client_reservations},{server_reservations},{server_circuits},{},{},{},{},{},{},{},{},{},{},{:?},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            nodes.len(),
            settings.relay_nodes,
            total_connections as f64 / nodes.len() as f64,
            resources.rss_mib.map(|v| format!("{v:.2}")).unwrap_or_default(),
            rss_growth.map(|v| format!("{v:.2}")).unwrap_or_default(),
            resources.anonymous_rss_mib.map(|v| format!("{v:.2}")).unwrap_or_default(),
            anonymous_growth.map(|v| format!("{v:.2}")).unwrap_or_default(),
            resources.file_rss_mib.map(|v| format!("{v:.2}")).unwrap_or_default(),
            resources.virtual_size_mib.map(|v| format!("{v:.2}")).unwrap_or_default(),
            resources.cgroup_memory_mib.map(|v| format!("{v:.2}")).unwrap_or_default(),
            resources.high_water_rss_mib.map(|v| format!("{v:.2}")).unwrap_or_default(),
            resources.open_fds.map(|v| v.to_string()).unwrap_or_default(),
            resources.threads.map(|v| v.to_string()).unwrap_or_default(),
            resources.cpu_ticks,
            private_state.directory_oldest_secs,
            private_state.directory_overdue,
            private_state.directory_overdue_untracked,
            private_state.inventory_outstanding,
            private_state.seed_jobs,
            private_state.finalizing_downloads,
            private_state.retry_entries,
            runner,
            settings.transport,
            settings.file_mib,
            settings.transfer_clients,
            settings.transfer_cycles,
            settings.activity_interval_secs,
            expected_cycles,
            activity_cycles,
            live_bytes,
            peak_bytes,
        )?;
        csv.flush()?;

        if sample == 1 || sample % 10 == 0 {
            println!(
                "[OVERNIGHT SOAK] sample={sample} elapsed={}h{}m degree={:.2} inventory={inventory_entries} seeds={seeded_files} provider_rows={provider_entries} active_downloads={active_downloads} pending_requests={pending_file_requests} completed_receipts={completed_transfer_receipts} fallback={fallback_sends_inflight}/{fallback_sends_queued} relays={server_reservations}/{server_circuits} RSS={} MiB anon_growth={} MiB",
                elapsed / 3600,
                (elapsed % 3600) / 60,
                total_connections as f64 / nodes.len() as f64,
                resources.rss_mib.map(|v| format!("{v:.1}")).unwrap_or_else(|| "n/a".to_owned()),
                anonymous_growth.map(|v| format!("{v:.1}")).unwrap_or_else(|| "n/a".to_owned()),
            );
        }

        if settings.max_rss_growth_mib.is_some()
            && over_budget_streak >= settings.max_growth_consecutive_samples
        {
            bail!(
                "sustained RSS growth exceeded {:.1} MiB for {} consecutive samples; baseline RSS {:?}, current RSS {:?}, anonymous growth {:?}, provider entries {}, active downloads {}, pending requests {}, completed receipts {}, queued offers {}, open FDs {:?}; inspect {}",
                settings.max_rss_growth_mib.unwrap_or_default(),
                settings.max_growth_consecutive_samples,
                memory_baseline.and_then(|baseline| baseline.rss_mib),
                resources.rss_mib,
                anonymous_growth,
                provider_entries,
                private_state.active_downloads,
                private_state.pending_file_requests,
                private_state.completed_transfer_receipts,
                private_state.queued_download_offers,
                resources.open_fds,
                settings.soak_csv_output.display(),
            );
        }

        if settings.short_check {
            break;
        }
        let remaining = duration.saturating_sub(started.elapsed());
        sleep(sample_interval.min(remaining)).await;
    }

    verify_cycles(activity_cycles, expected_cycles)?;
    let average_degree = if degree_samples == 0 {
        0.0
    } else {
        degree_sum as f64 / degree_samples as f64
    };
    if max_zero_degree_streak >= 3 {
        bail!(
            "overnight soak observed a zero-degree peer for {} consecutive samples ({} total); inspect {}",
            max_zero_degree_streak,
            zero_degree_samples,
            settings.soak_csv_output.display(),
        );
    }
    write_soak_event_row(
        &mut csv,
        sample,
        started.elapsed().as_secs(),
        "complete",
        nodes.len(),
        settings.relay_nodes,
        Some(average_degree),
    )?;
    Ok(format!(
        "{}, {} samples, {} controlled restarts, {} periodic transfer/auto-seed/cancel cycles, minimum per-node degree {}, mean per-node degree {:.2}, {} zero-degree samples, client relay reservations {}, server reservations {}, circuits {}; CSV {}",
        if settings.short_check { "short check".to_owned() } else { format!("{}h", settings.soak_hours) },
        sample,
        restarts,
        activity_cycles,
        min_degree_seen,
        average_degree,
        zero_degree_samples,
        client_reservations,
        server_reservations,
        server_circuits,
        settings.soak_csv_output.display(),
    ))
}

fn report_text(metrics: &[MilestoneMetrics], live_summary: &str, settings: &Settings) -> String {
    let host_cpus = std::thread::available_parallelism().map(|count| count.get().to_string())
        .unwrap_or_else(|_| "unknown".to_owned());
    let mut report = format!(
        "# TheMatrix staged large-swarm stress report\n\n- Result: **PASS** — all configured virtual swarm milestones, live encrypted transfer/restart check, and configured overnight live soak passed.\n- OS/architecture: {}/{}\n- Available logical CPUs: {}\n- Live transport: {}\n- Live nodes: {}\n- Sparse fanout: {}\n- Relay-server role nodes: {}\n- Test file size: {} MiB\n- Repeated transfer cycles: {} (activity interval {} seconds; 0 disables)\n- RSS growth allowance: {}\n- Consecutive over-limit samples: {}\n- Overnight soak duration: {} hours\n- Soak sample interval: {} seconds\n- Restart interval: {} seconds (0 disables)\n- Report generated (UTC epoch seconds): {}\n\n## Virtual scale milestones\n\nThe tiers represent virtual room members in the signed-directory and sparse-topology benchmark. They are not 10,000 simultaneous OS processes or live libp2p sockets. The optional custom tier processes room directories of up to 1,000 users on one connected graph. Each tier builds its directories and retrieves every record and tombstone through the production bounded HTTP pagination handler. Synthetic signatures are placeholders for serialization; actual signature verification is checked in the live-node phase.\n\n| Virtual peers | Edges | Degree min/avg/max | Records | Tombstones | Pages | Response MiB | Elapsed s | Records/s | RSS before→after MiB | RSS high-water MiB | Open FDs before→after | CPU ticks |\n|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n",
        env::consts::OS, env::consts::ARCH, host_cpus, settings.transport.to_uppercase(),
        settings.live_nodes, settings.fanout, settings.relay_nodes, settings.file_mib,
        settings.transfer_cycles, settings.activity_interval_secs,
        settings.max_rss_growth_mib.map(|value| format!("{value:.1} MiB"))
            .unwrap_or_else(|| "disabled".to_owned()),
        settings.max_growth_consecutive_samples,
        settings.soak_hours, settings.sample_secs, settings.restart_every_secs,
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    );
    for item in metrics {
        let rss = match (item.resources_before.rss_mib, item.resources_after.rss_mib) {
            (Some(before), Some(after)) => format!("{before:.1}→{after:.1}"),
            _ => "n/a".to_owned(),
        };
        let fds = match (item.resources_before.open_fds, item.resources_after.open_fds) {
            (Some(before), Some(after)) => format!("{before}→{after}"),
            _ => "n/a".to_owned(),
        };
        let ticks = item.resources_after.cpu_ticks.unwrap_or(0)
            .saturating_sub(item.resources_before.cpu_ticks.unwrap_or(0));
        report.push_str(&format!(
            "| {} | {} | {}/{:.1}/{} | {} | {} | {} | {:.2} | {:.2} | {:.0} | {} | {} | {} | {}\n",
            item.peers, item.edges, item.min_degree, item.average_degree, item.max_degree,
            item.directory_records, item.tombstones, item.pages,
            item.response_bytes as f64 / (1024.0 * 1024.0),
            item.elapsed_ms as f64 / 1000.0, item.records_per_second,
            rss, item.resources_after.high_water_rss_mib
                .map(|v| format!("{v:.1}")).unwrap_or_else(|| "n/a".to_owned()),
            fds, ticks,
        ));
    }
    report.push_str(&format!(
        "\n## Live libp2p validation\n\n{}\n\nThis stage runs separate production Swarm instances in one operating-system process and one Tokio runtime. The nodes have independent persistent identities, peer directories, listener ports and transfer state. The stage applies origin-signed peer announcements, uses room-scoped provider authorization, transfers a real encrypted v3 file to direct neighbors, verifies the downloaded bytes and digest, then restarts one node and verifies identity and neighbor recovery. It does not simulate a Matrix homeserver, room E2EE, or 10,000 separate processes or machines.\n\n## Outputs\n\n- Milestone CSV: {}\n- Live overnight soak CSV: {}\n- Per-worker state CSV: {}\n- Human-readable report: {}\n- Per-node state: {}\n\n## Resource metric notes\n\nRSS and high-water RSS are process resident memory as reported by Linux /proc/self/status. Open descriptors are counted from /proc/self/fd. CPU ticks are the raw process user+system jiffies from /proc/self/stat (not converted to seconds because the kernel tick rate varies). On non-Linux platforms, /proc resource measurements are reported as unavailable. Memory deltas include allocator behavior and should be compared on the same machine/build. Loopback throughput is not an Internet or CGNAT performance forecast.\n",
        live_summary, settings.csv_output.display(), settings.soak_csv_output.display(), settings.worker_csv_output.display(), settings.report_output.display(), settings.root.display(),
    ));
    report
}

fn run_directory(settings: &Settings) -> Result<Vec<MilestoneMetrics>> {
    fs::create_dir_all(&settings.root)
        .with_context(|| format!("create stress data root {}", settings.root.display()))?;
    if let Some(parent) = settings.csv_output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    if let Some(parent) = settings.report_output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut csv = BufWriter::new(File::create(&settings.csv_output)
        .with_context(|| format!("create milestone CSV {}", settings.csv_output.display()))?);
    csv_header(&mut csv)?;
    println!("TheMatrix staged swarm stress: virtual tiers {:?}; live libp2p nodes {} ({})",
        SCALE_MILESTONES, settings.live_nodes, settings.transport.to_uppercase());

    let mut milestones = Vec::with_capacity(SCALE_MILESTONES.len());
    let requested_users = number("THEMATRIX_STRESS_USERS", 0usize)?;
    if requested_users == 1 || requested_users > MAX_SIMULATED_USERS {
        bail!("THEMATRIX_STRESS_USERS must be 0 (default tiers only) or 2..={MAX_SIMULATED_USERS}");
    }
    let extra = (requested_users > 0 && !SCALE_MILESTONES.contains(&requested_users))
        .then_some(requested_users);
    for peers in SCALE_MILESTONES.into_iter().chain(extra) {
        println!("\nStarting {peers}-peer directory/topology milestone...");
        let room_size = if Some(peers) == extra { USERS_PER_SIMULATED_ROOM } else { peers };
        let metrics = benchmark_scale_milestone(peers, settings.fanout, room_size)
            .with_context(|| format!("virtual {peers}-peer milestone failed"))?;
        print_milestone(&metrics);
        csv_milestone(&mut csv, &metrics)?;
        milestones.push(metrics);
        checkpoint("directory_released", 0);
    }

    println!("\n[STRESS MILESTONE: PASS] all configured virtual populations paginated and reconciled successfully.");
    csv.flush()?;
    Ok(milestones)
}

pub async fn run() -> Result<()> {
    let settings = Settings::from_env()?;
    let milestones = run_directory(&settings)?;
    println!("\n[STRESS LIVE STAGE] Starting real libp2p inventory, encrypted transfer, restart recovery, and overnight soak...");
    let live_summary = run_live_network_test(&settings).await
        .context("live libp2p overlay/transfer/restart/overnight validation failed")?;
    println!("\n[LIVE NETWORK + OVERNIGHT SOAK: PASS] {live_summary}");
    println!("\n[STRESS] Building the final human-readable report.");
    let report = report_text(&milestones, &live_summary, &settings);
    fs::write(&settings.report_output, &report)
        .with_context(|| format!("write final stress report {}", settings.report_output.display()))?;
    println!("\n{}", report);
    println!("Final report written to {}", settings.report_output.display());
    println!("Milestone CSV written to {}", settings.csv_output.display());
    Ok(())
}


#[cfg(any(test, feature = "stress-core"))]
mod focused {
    use super::*;

    // A successful scenario must also have a clean worker shutdown. Attempt
    // all peers even after a failure so the next transport starts cleanly.
    async fn stop_all(nodes: &mut [StressNode]) -> Result<()> {
        let mut failures = Vec::new();
        for node in nodes {
            if let Err(error) = node.stop().await {
                failures.push(format!("peer {}: {error:#}", node.index));
            }
        }
        if !failures.is_empty() {
            bail!("stress worker shutdown failed: {}", failures.join(", "));
        }
        Ok(())
    }

    pub(super) async fn occupied_port_reports_worker_bind_failure_before_room_setup() -> Result<()> {
        let root = std::env::temp_dir().join(format!("thematrix-bind-{}", uuid::Uuid::new_v4()));
        let (port, occupied) = dht::reserve_stress_listener_port()?;
        // Keep the reserving sockets open and independent of the worker.
        let node = start_node(NodeSpec {
            index: 128, port, data_dir: root.join("data"), downloads_dir: root.join("downloads"),
            transport: "quic".to_owned(), relay_server: false,
        }, None).await?;
        let result = wait_for_listeners(std::slice::from_ref(&node)).await;
        let _ = node.handle.shutdown().await;
        drop(occupied);
        tokio::fs::remove_dir_all(root).await?;
        let error = format!("{:#}", result.expect_err("occupied listener must prevent readiness"));
        assert!(error.contains("live peer 128") && error.contains("could not bind required IPv4 DHT listener"), "{error}");
        Ok(())
    }

    pub(super) async fn quic_restart_preserves_identity_and_advertises_a_ready_new_listener(harness: Harness) -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut nodes = Vec::new();
        for index in 0..2 {
            let (port, reservation) = dht::reserve_stress_listener_port()?;
            let dir = root.path().join(index.to_string());
            nodes.push(start_reserved(NodeSpec {
                index, port, data_dir: dir.join("data"), downloads_dir: dir.join("downloads"),
                transport: "quic".into(), relay_server: false,
            }, reservation, harness).await?);
        }
        wait_for_listeners(&nodes).await?;
        let graph = [HashSet::from([1]), HashSet::from([0])];
        apply_signed_room_views(&nodes, &graph).await?;
        wait_for_overlay(&nodes, &graph).await?;

        let initial_id = nodes[1].handle.local_peer_id().to_owned();
        let initial_address = nodes[1].address.clone();
        restart_node(&mut nodes[1], "quic").await?;
        assert_eq!(nodes[1].handle.local_peer_id(), initial_id);
        assert_ne!(nodes[1].address, initial_address);
        assert!(nodes[1].handle.stress_listener_ready(&nodes[1].address).await?);
        apply_signed_room_views(&nodes, &graph).await?;
        wait_for_overlay(&nodes, &graph).await?;
        for mut node in nodes {
            node.stop().await?;
        }
        Ok(())
    }

    // Intentionally opt-in: actual local TCP/UDP listeners and circuit relay
    // transports, but no virtual milestones or multi-hour soak.
    pub(super) async fn inventory_push_recovers_suppressed_consumer_negotiation(harness: Harness) -> Result<()> {
        let root = std::env::temp_dir().join(format!("thematrix-inventory-push-{}", uuid::Uuid::new_v4()));
        let mut nodes = Vec::new();
        let result: Result<()> = async {
            for index in 0..2 {
                let (port, reservation) = dht::reserve_stress_listener_port()?;
                nodes.push(start_reserved(NodeSpec {
                    index, port, data_dir: root.join(format!("{index}/data")),
                    downloads_dir: root.join(format!("{index}/downloads")),
                    transport: "tcp".to_owned(), relay_server: index == 0,
                }, reservation, harness).await?);
            }
            wait_for_listeners(&nodes).await?;
            let provider = nodes[0].handle.local_peer_id().to_owned();
            nodes[1].handle.stress_suppress_inventory_pull(provider.clone()).await?;
            let graph = live_topology(2, 1);
            apply_signed_room_views(&nodes, &graph).await?;
            wait_for_overlay(&nodes, &graph).await?;
            let bytes = b"fresh seed received without consumer-initiated negotiation";
            let source = root.join("push-regression.bin");
            tokio::fs::write(&source, bytes).await?;
            let offer = build_offer(uuid::Uuid::new_v4().to_string(), "push-regression.bin".to_owned(), bytes)?;
            let snapshot = transfer::create_downloaded_provider_snapshot(&nodes[0].data_dir, &offer, &source).await?;
            nodes[1].handle.refresh_room_seed_inventory_from_peer(provider.clone()).await?;
            // Require the fault to reach the actual handler queue before
            // registering the seed. No pull can retrieve this new transfer.
            timeout(Duration::from_secs(20), async {
                loop {
                    let state = nodes[1].handle.stress_seed_inventory_peer_state(provider.clone()).await?;
                    if state.outstanding_requests.iter().any(|request| request.contains("HandlerQueued")) {
                        return Ok::<_, anyhow::Error>(());
                    }
                    sleep(Duration::from_millis(100)).await;
                }
            }).await.context("suppressed pull did not reach the connection handler queue")??;
            nodes[0].handle.advertise_file(offer.clone(), snapshot).await?;
            // Exercise the original one-minute incident window independently of the soak.
            timeout(Duration::from_secs(60), async {
                loop {
                    let exact = nodes[1].handle.room_seed_inventory().iter().any(|entry|
                        entry.offer.transfer_id == offer.transfer_id && entry.offer.sha256 == offer.sha256
                        && entry.provider_peer_ids.contains(&provider));
                    let state = nodes[1].handle.stress_seed_inventory_peer_state(provider.clone()).await?;
                    if exact && state.last_push_received.is_some() {
                        return Ok::<_, anyhow::Error>(());
                    }
                    sleep(Duration::from_millis(100)).await;
                }
            }).await.context("independent provider push did not recover suppressed consumer negotiation")??;
            let consumer = nodes[1].handle.local_peer_id().to_owned();
            let source_state = nodes[0].handle.stress_seed_inventory_peer_state(consumer).await?;
            if source_state.inbound_requests_received != 0 {
                bail!("fault-injected consumer unexpectedly completed a pull: {source_state:?}");
            }
            Ok(())
        }.await;
        let shutdown = stop_all(&mut nodes).await;
        let _ = tokio::fs::remove_dir_all(&root).await;
        result.and(shutdown)
    }

    pub(super) async fn forced_relay_recovery_with_inventory_tcp_and_quic(harness: Harness) -> Result<()> {
        for transport in ["tcp", "quic"] {
            let root = std::env::temp_dir().join(format!("thematrix-relay-{transport}-{}", uuid::Uuid::new_v4()));
            let mut settings = Settings::from_env()?;
            settings.relay_nodes = 1;
            settings.transport = transport.to_owned();
            let mut nodes = Vec::new();
            let result: Result<()> = async {
                for index in 0..3 {
                    let (port, reservation) = dht::reserve_stress_listener_port()?;
                    nodes.push(start_reserved(NodeSpec {
                        index, port,
                        data_dir: root.join(format!("{index}/data")),
                        downloads_dir: root.join(format!("{index}/downloads")),
                        transport: transport.to_owned(),
                        relay_server: index == 0,
                    }, reservation, harness).await?);
                }
                wait_for_listeners(&nodes).await?;
                let graph = live_topology(3, 2);
                apply_signed_room_views(&nodes, &graph).await?;
                wait_for_overlay(&nodes, &graph).await?;
                wait_for_relay_reservations(&nodes, &graph, 1).await?;
                run_forced_relay_circuit(&mut nodes, &graph, &settings).await?;
                Ok(())
            }.await;
            let shutdown = stop_all(&mut nodes).await;
            let _ = tokio::fs::remove_dir_all(&root).await;
            result.and(shutdown).with_context(|| format!("forced relay recovery over {transport}"))?;
        }
        Ok(())
    }

    pub(super) async fn kademlia_repeated_and_unique_content_lifecycle(harness: Harness) -> Result<()> {
        let root = std::env::temp_dir().join(format!("thematrix-provider-lifecycle-{}", uuid::Uuid::new_v4()));
        let mut settings = Settings::from_env()?;
        settings.live_nodes = 3;
        settings.fanout = 2;
        settings.transfer_clients = 2;
        // A loopback mobile worker never promotes to a Kademlia server. Keep a
        // second routing peer so provider publication has a remote store.
        settings.relay_nodes = match harness {
            Harness::Swarm => 1,
            #[cfg(feature = "stress-core")]
            Harness::Core => 2,
        };
        settings.transport = "tcp".to_owned();
        let mut nodes = Vec::new();
        let result: Result<()> = async {
            for index in 0..3 {
                let (port, reservation) = dht::reserve_stress_listener_port()?;
                nodes.push(start_reserved(NodeSpec {
                    index, port, data_dir: root.join(format!("{index}/data")),
                    downloads_dir: root.join(format!("{index}/downloads")),
                    transport: settings.transport.clone(), relay_server: index == 0 || (index == 2 && settings.relay_nodes == 2),
                }, reservation, harness).await?);
            }
            wait_for_listeners(&nodes).await?;
            let graph = live_topology(3, 2);
            apply_signed_room_views(&nodes, &graph).await?;
            wait_for_overlay(&nodes, &graph).await?;
            wait_for_relay_reservations(&nodes, &graph, settings.relay_nodes).await?;
            let source = root.join("shared-content.bin");
            #[cfg(feature = "stress-core")]
            if matches!(harness, Harness::Core) {
                tokio::fs::write(&source, vec![0x37_u8; 15 * 1024 * 1024]).await?;
                run_repeated_transfer_cycle(&mut nodes, &settings, &source, 0).await?;

                // Mirror the overnight precondition: all consumers still seed
                // the initial content when a fresh transfer reuses its digest.
                settings.file_mib = 1;
                let initial = seed_fixture(&nodes, &settings).await?;
                confirm_inventory(&nodes, &settings, &initial).await?;
                let started = Instant::now();
                for node in &nodes[1..] {
                    node.request_file(&initial.offer, &initial.provider, false).await?;
                }
                verify_queued_downloads(&nodes, &settings, &initial, started).await?;
                timeout(Duration::from_secs(45), async {
                    while !nodes.iter().all(|node| node.handle.seeded_files().iter()
                        .any(|seed| seed.transfer_id == initial.offer.transfer_id)) {
                        sleep(Duration::from_millis(100)).await;
                    }
                }).await.context("initial SDK seed handoff did not complete")?;
                run_repeated_transfer_cycle(&mut nodes, &settings, &initial.source, 1).await?;
                for node in &nodes {
                    if !node.unseed(&initial.offer).await? {
                        bail!("peer {} lost original seed after repeated digest", node.index);
                    }
                }
            }
            tokio::fs::write(&source, vec![0x5a_u8; 1024 * 1024]).await?;
            // Republish the same digest after the previous lifecycle removed it;
            // then verify a completely new content-addressed record.
            run_repeated_transfer_cycle(&mut nodes, &settings, &source, 1).await?;
            run_repeated_transfer_cycle(&mut nodes, &settings, &source, 1).await?;
            run_repeated_transfer_cycle(&mut nodes, &settings, &source, 2).await?;
            Ok(())
        }.await;
        let shutdown = stop_all(&mut nodes).await;
        let _ = tokio::fs::remove_dir_all(&root).await;
        result.and(shutdown)
    }

    pub(super) fn simulated_rooms_cover_partial_final_room_and_cross_room_edges() -> Result<()> {
        let metrics = benchmark_scale_milestone(135, 2, 66)?;
        assert_eq!(metrics.directory_records, 135);
        assert_eq!(metrics.edges, 270);
        assert_eq!(metrics.tombstones, 13);
        assert_eq!(metrics.pages, 5);
        Ok(())
    }

    pub(super) fn cancellation_checkpoint_requires_partial_verified_progress_and_in_flight_work() {
        let mut progress = transfer::TransferProgress {
            transfer_id: "stress-cancel-checkpoint".to_owned(),
            origin_room_id: Some(STRESS_ROOM_ID.to_owned()),
            filename: "checkpoint.bin".to_owned(),
            direction: transfer::TransferDirection::Incoming,
            phase: TransferPhase::Transferring,
            completed_bytes: 0,
            total_bytes: 100,
            provider_count: Some(1),
            sha256: None,
        };
        assert!(!has_partial_in_flight_progress(&progress, 1));

        progress.completed_bytes = 50;
        assert!(!has_partial_in_flight_progress(&progress, 0));
        assert!(has_partial_in_flight_progress(&progress, 1));

        progress.completed_bytes = progress.total_bytes;
        assert!(!has_partial_in_flight_progress(&progress, 1));

        progress.completed_bytes = 50;
        progress.phase = TransferPhase::Cancelled;
        assert!(!has_partial_in_flight_progress(&progress, 1));
    }

    pub(super) fn cancellation_checkpoint_selects_any_active_consumer_not_a_completed_first_client() {
        let make_progress = |phase, completed_bytes| transfer::TransferProgress {
            transfer_id: "stress-cancel-selection".to_owned(),
            origin_room_id: Some(STRESS_ROOM_ID.to_owned()),
            filename: "selection.bin".to_owned(),
            direction: transfer::TransferDirection::Incoming,
            phase,
            completed_bytes,
            total_bytes: 100,
            provider_count: Some(1),
            sha256: None,
        };
        let candidates = vec![
            (1, Some(make_progress(TransferPhase::Complete, 100)), 0),
            (2, None, 0),
            (7, Some(make_progress(TransferPhase::Transferring, 50)), 3),
            (8, Some(make_progress(TransferPhase::Transferring, 20)), 2),
        ];

        assert_eq!(
            partial_in_flight_consumers(&candidates),
            vec![(7, 50), (8, 20)],
        );
        assert_eq!(
            partial_in_flight_consumers(&candidates[..2]),
            Vec::<(usize, u64)>::new(),
        );
    }

    pub(super) fn restored_seed_inventory_targets_only_direct_sparse_room_neighbors() {
        let graph = build_sparse_topology(10, 3);
        let neighbors = sparse_room_neighbor_indexes(&graph, 0);

        assert_eq!(neighbors, vec![1, 2, 3, 7, 8, 9]);
        for neighbor in &neighbors {
            assert!(graph[*neighbor].contains(&0), "sparse graph must be symmetric");
        }
        for non_neighbor in [4, 5, 6] {
            assert!(!graph[non_neighbor].contains(&0));
            assert!(!neighbors.contains(&non_neighbor));
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streaming_comparison_checks_boundaries_and_both_lengths() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        let mut bytes = vec![7u8; 65537];
        tokio::fs::write(&source, &bytes).await?;
        tokio::fs::write(&target, &bytes).await?;
        verify_bytes(&source, &target).await?;
        bytes[65536] = 8;
        tokio::fs::write(&target, &bytes).await?;
        assert!(verify_bytes(&source, &target).await.is_err());
        tokio::fs::write(&target, &bytes[..65536]).await?;
        assert!(verify_bytes(&source, &target).await.is_err());
        assert!(verify_bytes(&target, &source).await.is_err());
        Ok(())
    }

    #[test]
    fn cycles_fit_the_window_and_missing_work_fails_both_runners() {
        for sdk in [false, true] {
            assert_eq!(activity_plan(28800, 900, 32, sdk), (Some(Duration::ZERO), 32));
            assert_eq!(activity_plan(28800, 0, 32, sdk), (None, 0));
            assert_eq!(activity_plan(3600, 900, 32, sdk).1, 4);
        }
        assert_eq!(activity_plan(28800, 900, 8, false), (Some(Duration::from_secs(900)), 8));
        assert_eq!(activity_plan(3600, 1, 1, true), (Some(Duration::ZERO), 1));
        assert!(verify_cycles(31, 32).is_err());
        assert!(verify_cycles(32, 32).is_ok());
    }

    #[test]
    fn rollup_counts_acceptances_and_preserves_oldest_pending_request() {
        let mut total = dht::StressWorkerStateCounts::default();
        for age in [91, 21] {
            accumulate_worker(&mut total, dht::StressWorkerStateCounts {
                accepted_client_relay_reservations: 3, relay_reservation_listeners: 4,
                directory_oldest_secs: age, directory_overdue: usize::from(age >= 60),
                ..Default::default()
            });
        }
        assert_eq!(total.accepted_client_relay_reservations, 6);
        assert_eq!(total.relay_reservation_listeners, 8);
        assert_eq!(total.directory_oldest_secs, 91);
        assert_eq!(total.directory_overdue, 1);
    }

    #[tokio::test]
    #[ignore = "uses an occupied local listener port; run explicitly with swarm-stress"]
    async fn occupied_port_reports_worker_bind_failure_before_room_setup() -> Result<()> {
        focused::occupied_port_reports_worker_bind_failure_before_room_setup().await
    }

    #[tokio::test]
    async fn quic_restart_preserves_identity_and_advertises_a_ready_new_listener() -> Result<()> {
        focused::quic_restart_preserves_identity_and_advertises_a_ready_new_listener(Harness::Swarm).await
    }

    #[tokio::test]
    #[ignore = "requires local TCP/QUIC listeners; run explicitly with swarm-stress"]
    async fn inventory_push_recovers_suppressed_consumer_negotiation() -> Result<()> {
        focused::inventory_push_recovers_suppressed_consumer_negotiation(Harness::Swarm).await
    }

    #[tokio::test]
    #[ignore = "requires local TCP/QUIC listeners; run explicitly with swarm-stress"]
    async fn forced_relay_recovery_with_inventory_tcp_and_quic() -> Result<()> {
        focused::forced_relay_recovery_with_inventory_tcp_and_quic(Harness::Swarm).await
    }

    #[tokio::test]
    #[ignore = "requires local TCP/UDP listeners; run explicitly with swarm-stress"]
    async fn kademlia_repeated_and_unique_content_lifecycle() -> Result<()> {
        focused::kademlia_repeated_and_unique_content_lifecycle(Harness::Swarm).await
    }

    #[test]
    fn simulated_rooms_cover_partial_final_room_and_cross_room_edges() -> Result<()> {
        focused::simulated_rooms_cover_partial_final_room_and_cross_room_edges()
    }

    #[test]
    fn cancellation_checkpoint_requires_partial_verified_progress_and_in_flight_work() {
        focused::cancellation_checkpoint_requires_partial_verified_progress_and_in_flight_work()
    }

    #[test]
    fn cancellation_checkpoint_selects_any_active_consumer_not_a_completed_first_client() {
        focused::cancellation_checkpoint_selects_any_active_consumer_not_a_completed_first_client()
    }

    #[test]
    fn restored_seed_inventory_targets_only_direct_sparse_room_neighbors() {
        focused::restored_seed_inventory_targets_only_direct_sparse_room_neighbors()
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn reserved_listener_ports_hold_tcp_and_udp_sockets_and_are_unique() {
        let (first_port, first_reservation) =
            dht::reserve_stress_listener_port().expect("reserve first listener port pair");
        let (second_port, second_reservation) =
            dht::reserve_stress_listener_port().expect("reserve second listener port pair");

        assert_ne!(first_port, second_port);
        assert!(std::net::TcpListener::bind(("0.0.0.0", first_port)).is_err());
        assert!(std::net::UdpSocket::bind(("0.0.0.0", first_port)).is_err());
        assert!(std::net::TcpListener::bind(("0.0.0.0", second_port)).is_err());
        assert!(std::net::UdpSocket::bind(("0.0.0.0", second_port)).is_err());

        drop(first_reservation);
        drop(second_reservation);
    }

    #[test]
    fn listener_readiness_reports_only_nodes_that_are_not_listening() {
        assert_eq!(
            missing_listener_indexes(&[(0, true), (1, false), (2, true), (7, false)]),
            vec![1, 7],
        );
    }

    #[test]
    fn live_node_start_batches_bound_concurrent_initialization() {
        let node_count: usize = 256;
        let batches = node_count.div_ceil(LIVE_NODE_START_BATCH_SIZE);
        assert_eq!(batches, 32);
        assert_eq!(LIVE_NODE_START_BATCH_SIZE, 8);
    }
}
