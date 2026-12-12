//! Developer-only state behind the SDK's individual stress operations.
//! No worker handles, file capabilities or ciphertext cross the binding.
use super::*;
use crate::{OfflineLifecycle, OfflineOptions, StoragePaths};

pub(super) async fn resume_node(
    spec: NodeSpec,
    reservation: dht::StressListenerReservation,
    previous: Option<OfflineLifecycle>,
) -> Result<StressNode> {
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
    summary: Vec<String>,
    probe: Option<(StoragePaths, u16, OfflineLifecycle)>,
}

impl CoreStress {
    pub fn new(check: bool) -> Result<Self> {
        let mut settings = Settings::from_env()?;
        if check {
            settings.live_nodes = 2;
            settings.fanout = 1;
            settings.relay_nodes = 0;
            settings.transfer_clients = 1;
            settings.file_mib = 1;
        }
        Ok(Self {
            settings,
            check,
            next: if check { Step::Start } else { Step::Directory },
            milestones: Vec::new(),
            nodes: Vec::new(),
            graph: Vec::new(),
            fixture: None,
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
        let node = &mut self.nodes[self.settings.live_nodes / 2];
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
                Step::Download
            }
            Step::Download => {
                let rate = verify_downloads(nodes, settings, self.fixture.as_mut().context("missing seed")?).await?;
                self.summary.push(format!("{} verified transfers at {rate:.2} MiB/s", settings.transfer_clients));
                Step::Checkpoint
            }
            Step::Checkpoint => bail!("use the checkpoint binding"),
            Step::Restart => {
                if self.probe.is_some() {
                    bail!("SDK checkpoint was not claimed");
                }
                let (peer, recovered, required) = recover_peer(nodes, graph, settings).await?;
                self.summary.push(format!("peer {peer} retained identity and recovered {recovered}/{required} links"));
                if self.check { Step::Finish } else { Step::Membership }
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
        for mut node in self.nodes.drain(..) {
            if let Err(error) = node.stop().await {
                failure.get_or_insert(error);
            }
        }
        match failure {
            Some(error) => Err(error.context("core shutdown failed")),
            None => Ok(()),
        }
    }
}
