use std::{fmt, time::Duration};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use libp2p::{
    Multiaddr, SwarmBuilder,
    kad::{self, store::MemoryStore},
    multiaddr::Protocol,
    noise, tcp, yamux,
};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::matrix::MatrixController;

const FALLBACK_AFTER: Duration = Duration::from_secs(5 * 60);
const FALLBACK_PREFIX: &str = "THEMATRIX_DHT_BOOTSTRAP/1 ";

#[derive(Clone)]
pub struct DhtHandle {
    commands: mpsc::Sender<Command>,
    errors: watch::Sender<Option<String>>,
}

impl fmt::Debug for DhtHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DhtHandle").finish_non_exhaustive()
    }
}

#[derive(Debug)]
enum Command {
    Provide(String),
    FindProviders(String),
    AddBootstrap(String),
}

impl DhtHandle {
    pub fn subscribe_errors(&self) -> watch::Receiver<Option<String>> {
        self.errors.subscribe()
    }

    pub async fn advertise_file(&self, sha256: &str) -> Result<()> {
        self.commands
            .send(Command::Provide(sha256.to_owned()))
            .await
            .context("DHT worker is not running")
    }

    pub async fn find_file_providers(&self, sha256: &str) -> Result<()> {
        self.commands
            .send(Command::FindProviders(sha256.to_owned()))
            .await
            .context("DHT worker is not running")
    }
}

pub async fn start(
    bootstrap_addresses: &str,
    listen_port: u16,
    advertised_address: Option<&str>,
    matrix: MatrixController,
) -> Result<DhtHandle> {
    if listen_port == 0 {
        bail!("DHT listen port must be between 1 and 65535");
    }
    let bootstraps = parse_addresses(bootstrap_addresses)?;
    let advertised = advertised_address
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.parse::<Multiaddr>().context("invalid public advertised multiaddress"))
        .transpose()?;

    let (tx, rx) = mpsc::channel::<Command>(64);
    let (errors, _) = watch::channel::<Option<String>>(None);
    let (announcement_tx, mut announcement_rx) = mpsc::channel::<String>(64);
    matrix.subscribe_dht_announcements(announcement_tx);

    let command_tx = tx.clone();
    tokio::spawn(async move {
        while let Some(address) = announcement_rx.recv().await {
            if command_tx.send(Command::AddBootstrap(address)).await.is_err() {
                break;
            }
        }
    });

    let worker_errors = errors.clone();
    tokio::spawn(async move {
        if let Err(error) = run_node(bootstraps, listen_port, advertised, matrix, rx).await {
            let message = format!("{error:#}");
            let _ = worker_errors.send(Some(message.clone()));
            warn!(error = %message, "DHT worker stopped");
        }
    });
    Ok(DhtHandle { commands: tx, errors })
}

fn parse_addresses(input: &str) -> Result<Vec<Multiaddr>> {
    input
        .split(['\n', ';', ','])
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.parse::<Multiaddr>().with_context(|| format!("invalid bootstrap multiaddress: {value}")))
        .collect()
}

fn split_peer_address(address: &str) -> Result<(Multiaddr, libp2p::PeerId)> {
    let mut multiaddr = address.parse::<Multiaddr>().context("invalid DHT bootstrap multiaddress")?;
    let peer_id = match multiaddr.pop() {
        Some(Protocol::P2p(peer_id)) => peer_id,
        _ => bail!("bootstrap multiaddress must end in /p2p/<peer-id>"),
    };
    Ok((multiaddr, peer_id))
}

async fn run_node(
    bootstraps: Vec<Multiaddr>,
    listen_port: u16,
    advertised_address: Option<Multiaddr>,
    matrix: MatrixController,
    mut commands: mpsc::Receiver<Command>,
) -> Result<()> {
    let mut swarm = SwarmBuilder::with_new_identity()
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )?
        .with_behaviour(|key| {
            let peer_id = key.public().to_peer_id();
            kad::Behaviour::new(peer_id, MemoryStore::new(peer_id))
        })?
        .build();

    swarm.behaviour_mut().set_mode(Some(kad::Mode::Client));
    let listen_address: Multiaddr = format!("/ip4/0.0.0.0/tcp/{listen_port}")
        .parse()
        .context("could not construct DHT listen address")?;
    swarm.listen_on(listen_address).context("could not bind the DHT TCP listener")?;

    let mut bootstrap_ids = Vec::new();
    for address in bootstraps {
        let mut address_without_peer = address.clone();
        let peer_id = match address_without_peer.pop() {
            Some(Protocol::P2p(peer_id)) => peer_id,
            _ => bail!("bootstrap multiaddress must end in /p2p/<peer-id>: {address}"),
        };
        swarm.behaviour_mut().add_address(&peer_id, address_without_peer);
        swarm.dial(address).context("could not dial a configured DHT bootstrap peer")?;
        if !bootstrap_ids.contains(&peer_id) {
            bootstrap_ids.push(peer_id);
        }
    }

    info!(peer_id = %swarm.local_peer_id(), port = listen_port, "Kademlia node is listening");
    let fallback_timer = tokio::time::sleep(FALLBACK_AFTER);
    tokio::pin!(fallback_timer);
    let mut connected_to_bootstrap = false;
    let mut fallback_complete = false;
    let mut pending_providers: Vec<String> = Vec::new();

    loop {
        tokio::select! {
            _ = &mut fallback_timer, if !connected_to_bootstrap && !fallback_complete => {
                fallback_complete = true;
                swarm.behaviour_mut().set_mode(Some(kad::Mode::Server));
                for digest in pending_providers.drain(..) {
                    if let Err(error) = swarm.behaviour_mut().start_providing(provider_key(&digest)) {
                        warn!(%error, %digest, "could not announce queued file provider after fallback promotion");
                    }
                }
                warn!("no DHT bootstrap peer connected within five minutes; promoted this node to Kademlia server mode");
                if let Some(mut external) = advertised_address.clone() {
                    external.push(Protocol::P2p(*swarm.local_peer_id()));
                    let announcement = format!(
                        "{FALLBACK_PREFIX}{external}\nThis peer is now running a TheMatrix Kademlia bootstrap-capable node. Other authorized TheMatrix clients in this Matrix room will add it automatically."
                    );
                    matrix.send_dht_announcement(&announcement).await?;
                    info!(address = %external, "published fallback bootstrap address to the encrypted Matrix room");
                } else {
                    warn!("fallback server is listening but no public advertised address was configured; configure a reachable IP/DNS multiaddress and port-forward the TCP listen port");
                }
            }
            command = commands.recv() => {
                let Some(command) = command else { break; };
                match command {
                    Command::Provide(digest) => {
                        if connected_to_bootstrap || fallback_complete {
                            match swarm.behaviour_mut().start_providing(provider_key(&digest)) {
                                Ok(query) => info!(?query, %digest, "announced file provider in Kademlia"),
                                Err(error) => warn!(%error, %digest, "could not announce file provider"),
                            }
                        } else {
                            if !pending_providers.contains(&digest) {
                                pending_providers.push(digest.clone());
                            }
                            info!(%digest, "queued file-provider announcement until this node joins or hosts the DHT network");
                        }
                    }
                    Command::FindProviders(digest) => {
                        let query = swarm.behaviour_mut().get_providers(provider_key(&digest));
                        info!(?query, %digest, "started Kademlia provider lookup");
                    }
                    Command::AddBootstrap(address) => {
                        match split_peer_address(&address) {
                            Ok((transport_address, peer_id)) => {
                                if !bootstrap_ids.contains(&peer_id) && &peer_id != swarm.local_peer_id() {
                                    swarm.behaviour_mut().add_address(&peer_id, transport_address);
                                    match swarm.dial(address.parse::<Multiaddr>().context("invalid announced bootstrap multiaddress")?) {
                                        Ok(_connection_id) => {
                                            bootstrap_ids.push(peer_id);
                                            info!(%peer_id, "dialing DHT bootstrap peer announced in the encrypted Matrix room");
                                        }
                                        Err(error) => warn!(%error, %peer_id, "could not dial announced DHT bootstrap peer"),
                                    }
                                }
                            }
                            Err(error) => warn!(%error, "ignored invalid DHT bootstrap announcement"),
                        }
                    }
                }
            }
            event = swarm.select_next_some() => {
                match event {
                    libp2p::swarm::SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                        if bootstrap_ids.contains(&peer_id) && !connected_to_bootstrap {
                            connected_to_bootstrap = true;
                            swarm.behaviour_mut().set_mode(Some(kad::Mode::Server));
                            let _ = swarm.behaviour_mut().bootstrap();
                            for digest in pending_providers.drain(..) {
                                match swarm.behaviour_mut().start_providing(provider_key(&digest)) {
                                    Ok(query) => info!(?query, %digest, "announced queued file provider in Kademlia"),
                                    Err(error) => warn!(%error, %digest, "could not announce queued file provider"),
                                }
                            }
                            info!(%peer_id, "connected to a configured DHT bootstrap peer; this node is now a Kademlia server");
                        }
                    }
                    libp2p::swarm::SwarmEvent::NewListenAddr { address, .. } => {
                        info!(%address, "DHT listener address is active");
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(kad::Event::OutboundQueryProgressed {
                        result: kad::QueryResult::GetProviders(Ok(
                            kad::GetProvidersOk::FoundProviders { providers, .. }
                        )),
                        ..
                    }) => {
                        for provider in providers {
                            info!(%provider, "Kademlia returned a file provider");
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn provider_key(digest: &str) -> kad::RecordKey {
    let key = format!("thematrix:file:{digest}");
    kad::RecordKey::new(&key)
}
