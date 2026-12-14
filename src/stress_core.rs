//! Developer-only state behind the SDK's individual stress operations.
//! No worker handles, file capabilities or ciphertext cross the binding.
use super::*;
use crate::{OfflineLifecycle, OfflineOptions, StoragePaths};

pub(super) async fn resume_node(
    spec: NodeSpec,
    reservation: dht::StressListenerReservation,
    previous: Option<OfflineLifecycle>,
) -> Result<StressNode> {
    fs::create_dir_all(&spec.data_dir)?;
    fs::create_dir_all(&spec.downloads_dir)?;
    let mut owner = previous.unwrap_or_else(|| {
        let paths = StoragePaths {
            data_dir: spec.data_dir.clone(),
            downloads_dir: spec.downloads_dir.clone(),
        };
        if spec.relay_server {
            OfflineLifecycle::new(OfflineOptions::with_paths(paths, spec.port, true))
        } else {
            OfflineLifecycle::mobile(paths, spec.port)
        }
    });
    owner.prepare_stress_listener(spec.port, reservation)?;
    let snapshot = timeout(LIVE_NODE_LISTENER_TIMEOUT, owner.resume())
        .await
        .context("core worker startup timed out")??;
    let handle = owner.stress_handle()?;
    if snapshot.peer_id != handle.local_peer_id()
        || snapshot.relay_server_enabled != spec.relay_server
        || owner.resume().await?.peer_id != snapshot.peer_id
    {
        bail!("core identity or role mismatch for worker {}", spec.index);
    }
    let mut node = node_with_handle(spec, handle);
    node.owner = Some(owner);
    Ok(node)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Directory,
    Start,
    SignedRoom,
    Reservations,
    Seed,
    Inventory,
    Download,
    Checkpoint,
    Restart,
    Membership,
    Circuit,
    Soak,
    Finish,
    Closed,
}

pub struct CoreStress {
    settings: Settings,
    check: bool,
    next: Step,
    milestones: Vec<MilestoneMetrics>,
    nodes: Vec<StressNode>,
    graph: Vec<HashSet<usize>>,
    fixture: Option<Fixture>,
    download_started: Option<Instant>,
    summary: Vec<String>,
    probe: Option<(StoragePaths, u16, OfflineLifecycle)>,
}

// Keep a second routing server within one hop of the source while
// reserving the first consumer slots for mobile clients.
pub(super) fn relay(index: usize, settings: &Settings) -> bool {
    let count = settings.relay_nodes;
    if count == 0 {
        return false;
    }
    let first = settings.fanout.max(2).min(settings.live_nodes - count + 1);
    index == 0 || (first..first + count - 1).contains(&index)
}

fn checkpoint_index(settings: &Settings) -> usize {
    // The SDK checkpoint must always exercise a mobile client.
    let middle = settings.live_nodes / 2;
    if relay(middle, settings) { 1 } else { middle }
}

pub struct Workload {
    pub peers: Vec<String>,
    pub relays: Vec<u32>,
    pub consumers: u32,
    pub transfer_id: String,
    pub digest: String,
    pub bytes: u64,
}

impl CoreStress {
    /// Called by the SDK session owner after the Tokio runtime has been dropped.
    pub fn record_runtime_drop() {
        checkpoint("runtime_dropped", 0);
    }

    pub fn network(&self, index: u32) -> Option<crate::NetworkSession> {
        self.nodes.get(index as usize)?.owner.as_ref()?.network()
    }

    pub fn workload(&self) -> Option<Workload> {
        let offer = &self.fixture.as_ref()?.offer;
        Some(Workload {
            peers: self.nodes.iter().map(|n| n.handle.local_peer_id().to_owned()).collect(),
            relays: (0..self.nodes.len()).filter(|&i| relay(i, &self.settings))
                .map(|i| i as u32).collect(),
            consumers: self.settings.transfer_clients as u32,
            transfer_id: offer.transfer_id.clone(),
            digest: offer.sha256.clone(),
            bytes: offer.total_bytes,
        })
    }

    pub async fn focused(case: u8) -> Result<()> {
        match case {
            0 => super::focused::occupied_port_reports_worker_bind_failure_before_room_setup().await,
            1 => super::focused::quic_restart_preserves_identity_and_advertises_a_ready_new_listener(Harness::Core).await,
            2 => super::focused::inventory_push_recovers_suppressed_consumer_negotiation(Harness::Core).await,
            3 => super::focused::forced_relay_recovery_with_inventory_tcp_and_quic(Harness::Core).await,
            4 => super::focused::kademlia_repeated_and_unique_content_lifecycle(Harness::Core).await,
            5 => super::focused::simulated_rooms_cover_partial_final_room_and_cross_room_edges(),
            6 => { super::focused::cancellation_checkpoint_requires_partial_verified_progress_and_in_flight_work(); Ok(()) },
            7 => { super::focused::cancellation_checkpoint_selects_any_active_consumer_not_a_completed_first_client(); Ok(()) },
            8 => { super::focused::restored_seed_inventory_targets_only_direct_sparse_room_neighbors(); Ok(()) },
            9 => {
                let mut settings = Settings::from_env()?;
                for n in 2..=256 {
                    settings.live_nodes = n;
                    settings.fanout = 8.min(n - 1);
                    for count in 0..n {
                        settings.relay_nodes = count;
                        if (0..n).filter(|&i| relay(i, &settings)).count() != count
                            || relay(1, &settings) || relay(checkpoint_index(&settings), &settings)
                        {
                            bail!("invalid SDK role assignment n={n} relays={count}");
                        }
                    }
                }
                Ok(())
            }
            10 => dht::check_mobile_discovery_transitions(),
            _ => bail!("unknown focused test {case}"),
        }
    }

    pub fn new(check: bool) -> Result<Self> {
        let mut settings = Settings::from_env()?;
        if check {
            settings.live_nodes = 2;
            settings.fanout = 1;
            settings.relay_nodes = 0;
            settings.transfer_clients = 1;
            settings.file_mib = 1;
            settings.short_check = true;
            settings.transfer_cycles = 1;
            settings.activity_interval_secs = 1;
            settings.restart_every_secs = 0;
            let root = settings.root.join(format!("check-{}", uuid::Uuid::new_v4()));
            settings.soak_csv_output = root.join("live-soak.csv");
            settings.worker_csv_output = root.join("live-workers.csv");
        }
        Ok(Self {
            settings,
            check,
            next: if check { Step::Start } else { Step::Directory },
            milestones: Vec::new(),
            nodes: Vec::new(),
            graph: Vec::new(),
            fixture: None,
            download_started: None,
            summary: Vec::new(),
            probe: None,
        })
    }

    /// Release a real participant for the normal UniFFI Engine API. Keep
    /// both sockets reserved until the matching constructor takes ownership.
    pub async fn checkpoint(&mut self) -> Result<(StoragePaths, u16, String)> {
        if self.next != Step::Checkpoint {
            bail!("checkpoint requested out of order");
        }
        self.next = Step::Closed;
        let node = &mut self.nodes[checkpoint_index(&self.settings)];
        let (port, lease) = dht::reserve_stress_listener_port()?;
        let id = node.handle.local_peer_id().to_owned();
        node.stop().await?;
        let paths = StoragePaths {
            data_dir: node.data_dir.canonicalize()?,
            downloads_dir: node.downloads_dir.canonicalize()?,
        };
        let mut engine = OfflineLifecycle::mobile(paths.clone(), port);
        engine.prepare_stress_listener(port, lease)?;
        self.probe = Some((paths.clone(), port, engine));
        self.next = Step::Restart;
        Ok((paths, port, id))
    }

    pub fn take_probe(&mut self, paths: &StoragePaths, port: u16) -> Option<OfflineLifecycle> {
        let (expected, reserved, _) = self.probe.as_ref()?;
        if paths != expected || *reserved != port {
            return None;
        }
        self.probe.take().map(|(_, _, engine)| engine)
    }

    pub async fn advance(&mut self, step: Step) -> Result<()> {
        if self.next != step || step == Step::Closed {
            bail!("unexpected stress-core step {step:?}, expected {:?}", self.next);
        }
        // Failed operations cannot be replayed on a partially mutated swarm.
        self.next = Step::Closed;
        let settings = &self.settings;
        let nodes = &mut self.nodes;
        let graph = &self.graph;
        self.next = match step {
            Step::Directory => {
                self.milestones = run_directory(settings)?;
                Step::Start
            }
            Step::Start => {
                *nodes = start_live_nodes(settings, Harness::Core).await?;
                self.graph = live_topology(nodes.len(), settings.fanout);
                self.summary.push(format!("stress-core v{} over {} with {} live engines",
                    env!("CARGO_PKG_VERSION"), settings.transport, nodes.len()));
                Step::SignedRoom
            }
            Step::SignedRoom => {
                apply_signed_room_views(nodes, graph).await?;
                wait_for_overlay(nodes, graph).await?;
                Step::Reservations
            }
            Step::Reservations => {
                self.summary.push(wait_for_relay_reservations(nodes, graph, settings.relay_nodes).await?);
                Step::Seed
            }
            Step::Seed => {
                self.fixture = Some(seed_fixture(nodes, settings).await?);
                Step::Inventory
            }
            Step::Inventory => {
                confirm_inventory(nodes, settings, self.fixture.as_ref().context("missing seed")?).await?;
                self.download_started = Some(Instant::now());
                Step::Download
            }
            Step::Download => {
                let rate = verify_queued_downloads(
                    nodes, settings, self.fixture.as_ref().context("missing seed")?,
                    self.download_started.take().context("missing download timer")?,
                ).await?;
                self.summary.push(format!("{} verified transfers at {rate:.2} MiB/s", settings.transfer_clients));
                Step::Checkpoint
            }
            Step::Checkpoint => bail!("use the checkpoint binding"),
            Step::Restart => {
                if self.probe.is_some() {
                    bail!("SDK checkpoint was not claimed");
                }
                let (peer, recovered, required) = recover_peer(nodes, graph, settings, checkpoint_index(settings)).await?;
                self.summary.push(format!("peer {peer} retained identity and recovered {recovered}/{required} links"));
                if self.check { Step::Soak } else { Step::Membership }
            }
            Step::Membership => {
                self.summary.push(run_control_plane_scenarios(nodes, graph).await?);
                Step::Circuit
            }
            Step::Circuit => {
                self.summary.push(run_forced_relay_circuit(nodes, graph, settings).await?);
                Step::Soak
            }
            Step::Soak => {
                let seed = self.fixture.as_ref().context("missing seed")?;
                self.summary.push(run_live_soak(
                    nodes, graph, settings, &seed.offer.transfer_id, &seed.provider, &seed.source,
                ).await?);
                Step::Finish
            }
            Step::Finish => {
                self.close().await?;
                let summary = self.summary.join("; ");
                if !self.check {
                    let report = report_text(&self.milestones, &summary, &self.settings);
                    fs::write(&self.settings.report_output, report)?;
                }
                println!("[stress-core] {summary}");
                Step::Closed
            }
            Step::Closed => bail!("closed session"),
        };
        Ok(())
    }

    pub async fn close(&mut self) -> Result<()> {
        self.next = Step::Closed;
        if let Some(seed) = self.fixture.take() {
            cleanup_fixture(&self.nodes, &seed).await;
        }
        let mut failure = None;
        let had_workers = !self.nodes.is_empty();
        for mut node in self.nodes.drain(..) {
            if let Err(error) = node.stop().await {
                failure.get_or_insert(error);
            }
        }
        self.graph.clear();
        self.probe = None;
        if had_workers {
            observe_shutdown().await;
        }
        match failure {
            Some(error) => Err(error.context("core shutdown failed")),
            None => Ok(()),
        }
    }
}

/// Single outstanding SDK operation. The client must reply before the
/// scenario continues. Only public metadata travels with the request.
pub struct SdkRequest {
    pub network: crate::NetworkSession,
    pub index: u32,
    pub action: &'static str,
    pub peer: String,
    pub transfer: String,
    pub digest: String,
    pub bytes: u64,
    pub reply: tokio::sync::oneshot::Sender<bool>,
}

tokio::task_local! {
    static DRIVER: fn(SdkRequest) -> bool;
}

pub async fn drive_sdk<F: std::future::Future>(send: fn(SdkRequest) -> bool, task: F) -> F::Output {
    DRIVER.scope(send, task).await
}

impl StressNode {
    pub(super) async fn sdk(
        &self, action: &'static str, peer: &str, offer: Option<&FileOffer>, bytes: u64,
    ) -> Result<bool> {
        let (reply, response) = tokio::sync::oneshot::channel();
        let request = SdkRequest {
            network: self.owner.as_ref().and_then(OfflineLifecycle::network)
                .context("SDK worker unavailable")?,
            index: self.index as u32,
            action,
            peer: peer.to_owned(),
            transfer: offer.map(|o| o.transfer_id.clone()).unwrap_or_default(),
            digest: offer.map(|o| o.sha256.clone()).unwrap_or_default(),
            bytes,
            reply,
        };
        if !DRIVER.try_with(|send| send(request)).unwrap_or(false) {
            bail!("SDK dispatcher unavailable for {action} peer {}", self.index);
        }
        timeout(Duration::from_secs(185), response).await
            .with_context(|| format!("SDK timeout {action} peer {}", self.index))?
            .with_context(|| format!("SDK failed {action} peer {}", self.index))
    }
}
