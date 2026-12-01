use std::{
    collections::HashMap,
    fmt,
    net::Ipv4Addr,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use libp2p::{
    Multiaddr, StreamProtocol, SwarmBuilder,
    kad::{self, store::{MemoryStore, RecordStore}},
    multiaddr::Protocol,
    noise, request_response, tcp, yamux,
    swarm::NetworkBehaviour,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    sync::{broadcast, mpsc, oneshot, watch},
};
use tracing::{info, warn};

use crate::{
    matrix::MatrixController,
    transfer::{self, EncryptedChunk, FileOffer},
};

pub const DEFAULT_LISTEN_PORT: u16 = 4001;
const FALLBACK_AFTER: Duration = Duration::from_secs(5 * 60);
const EXTERNAL_IP_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(8);
const LOOKUP_RETRY_DELAY: Duration = Duration::from_secs(15);
const MAX_LOOKUP_RETRIES: u8 = 20;
const MAX_BATCH_CHUNKS: u32 = 4;
const FALLBACK_PREFIX: &str = "THEMATRIX_DHT_BOOTSTRAP/1 ";
const FILE_TRANSFER_PROTOCOL: &str = "/thematrix/file-transfer/1";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileRequest {
    sha256: String,
    transfer_id: String,
    capability_b64: String,
    first_chunk: u32,
    chunk_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileResponse {
    sha256: String,
    transfer_id: String,
    first_chunk: u32,
    chunks: Vec<EncryptedChunk>,
    error: Option<String>,
}

#[derive(NetworkBehaviour)]
#[behaviour(to_swarm = "BehaviourEvent")]
struct Behaviour {
    kademlia: kad::Behaviour<MemoryStore>,
    file_transfer: request_response::json::Behaviour<FileRequest, FileResponse>,
}

#[derive(Debug)]
enum BehaviourEvent {
    Kademlia(kad::Event),
    FileTransfer(request_response::Event<FileRequest, FileResponse>),
}

impl From<kad::Event> for BehaviourEvent {
    fn from(event: kad::Event) -> Self {
        Self::Kademlia(event)
    }
}

impl From<request_response::Event<FileRequest, FileResponse>> for BehaviourEvent {
    fn from(event: request_response::Event<FileRequest, FileResponse>) -> Self {
        Self::FileTransfer(event)
    }
}

#[derive(Clone)]
pub struct DhtHandle {
    commands: mpsc::Sender<Command>,
    errors: watch::Receiver<Option<String>>,
    bootstrap_address: watch::Receiver<Option<String>>,
    network_available: watch::Receiver<bool>,
    download_updates: broadcast::Sender<String>,
}

impl fmt::Debug for DhtHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DhtHandle").finish_non_exhaustive()
    }
}

#[derive(Debug)]
enum Command {
    ProvideFile { offer: FileOffer, path: PathBuf },
    DownloadOffer { offer: FileOffer, attempt: u8 },
    AddBootstrap(String),
    Shutdown { completed: oneshot::Sender<()> },
}

impl DhtHandle {
    pub fn subscribe_errors(&self) -> watch::Receiver<Option<String>> {
        self.errors.clone()
    }

    pub fn subscribe_bootstrap_address(&self) -> watch::Receiver<Option<String>> {
        self.bootstrap_address.clone()
    }

    pub fn subscribe_download_updates(&self) -> broadcast::Receiver<String> {
        self.download_updates.subscribe()
    }

    pub fn is_connected_to_network(&self) -> bool {
        *self.network_available.borrow()
    }

    pub async fn shutdown(&self) -> Result<()> {
        let (completed_tx, completed_rx) = oneshot::channel();
        self.commands
            .send(Command::Shutdown { completed: completed_tx })
            .await
            .context("DHT worker is not running during shutdown")?;
        completed_rx
            .await
            .context("DHT worker stopped before confirming shutdown")?;
        Ok(())
    }

    pub async fn advertise_file(&self, offer: FileOffer, path: PathBuf) -> Result<()> {
        self.commands
            .send(Command::ProvideFile { offer, path })
            .await
            .context("DHT worker is not running")
    }

}

pub async fn start(listen_port: u16, matrix: MatrixController) -> Result<DhtHandle> {
    if listen_port == 0 {
        bail!("DHT listen port must be between 1 and 65535");
    }

    // Discover the externally visible IPv4 address automatically. If discovery
    // fails, the DHT still starts and Matrix remains available as a fallback.
    let advertised = match discover_external_address(listen_port).await {
        Ok(address) => {
            info!(%address, "discovered external IPv4 address for Kademlia");
            Some(address)
        }
        Err(error) => {
            warn!(error = %error, "could not discover external IPv4 address; Matrix fallback remains available");
            None
        }
    };

    let (tx, rx) = mpsc::channel::<Command>(64);
    let (errors_tx, errors_rx) = watch::channel::<Option<String>>(None);
    let (bootstrap_tx, bootstrap_rx) = watch::channel::<Option<String>>(None);
    let (network_tx, network_rx) = watch::channel(false);
    let (download_updates, _) = broadcast::channel::<String>(128);
    let (announcement_tx, mut announcement_rx) = mpsc::channel::<String>(64);
    let (offer_tx, mut offer_rx) = mpsc::channel::<FileOffer>(64);
    matrix.subscribe_dht_announcements(announcement_tx, offer_tx);

    let command_tx = tx.clone();
    tokio::spawn(async move {
        while let Some(address) = announcement_rx.recv().await {
            if command_tx.send(Command::AddBootstrap(address)).await.is_err() {
                break;
            }
        }
    });

    let offer_commands = tx.clone();
    tokio::spawn(async move {
        while let Some(offer) = offer_rx.recv().await {
            if offer_commands
                .send(Command::DownloadOffer { offer, attempt: 0 })
                .await
                .is_err()
            {
                break;
            }
        }
    });

    let worker_errors = errors_tx.clone();
    let worker_updates = download_updates.clone();
    let worker_command_sender = tx.clone();
    tokio::spawn(async move {
        if let Err(error) = run_node(
            listen_port,
            advertised,
            matrix,
            rx,
            WorkerChannels {
                command_sender: worker_command_sender,
                bootstrap_address_tx: bootstrap_tx,
                network_available_tx: network_tx,
                download_updates: worker_updates.clone(),
            },
        )
        .await
        {
            let message = format!("{error:#}");
            let _ = worker_errors.send(Some(message.clone()));
            let _ = worker_updates.send(format!("Kademlia worker stopped: {message}"));
            warn!(error = %message, "DHT worker stopped");
        }
    });

    Ok(DhtHandle {
        commands: tx,
        errors: errors_rx,
        bootstrap_address: bootstrap_rx,
        network_available: network_rx,
        download_updates,
    })
}

async fn discover_external_address(listen_port: u16) -> Result<Multiaddr> {
    let client = reqwest::Client::builder()
        .timeout(EXTERNAL_IP_DISCOVERY_TIMEOUT)
        .build()
        .context("could not create external-IP discovery client")?;
    let response = client
        .get("https://api4.ipify.org")
        .send()
        .await
        .context("external-IP discovery request failed")?
        .error_for_status()
        .context("external-IP discovery service returned an error")?;
    let address: Ipv4Addr = response
        .text()
        .await
        .context("could not read external-IP discovery response")?
        .trim()
        .parse()
        .context("external-IP discovery service returned an invalid IPv4 address")?;

    format!("/ip4/{address}/tcp/{listen_port}")
        .parse()
        .context("could not construct the public Kademlia multiaddress")
}

fn split_peer_address(address: &str) -> Result<(Multiaddr, libp2p::PeerId)> {
    let mut multiaddr = address.parse::<Multiaddr>().context("invalid DHT bootstrap multiaddress")?;
    let peer_id = match multiaddr.pop() {
        Some(Protocol::P2p(peer_id)) => peer_id,
        _ => bail!("bootstrap multiaddress must end in /p2p/<peer-id>"),
    };
    Ok((multiaddr, peer_id))
}

struct SharedFile {
    offer: FileOffer,
    path: PathBuf,
}

struct DownloadState {
    offer: FileOffer,
    providers: Vec<libp2p::PeerId>,
    provider_addresses: HashMap<libp2p::PeerId, Vec<Multiaddr>>,
    provider_index: usize,
    next_chunk: u32,
    chunks: Vec<Option<Vec<u8>>>,
}

struct PendingFileRequest {
    transfer_id: String,
    provider: libp2p::PeerId,
    first_chunk: u32,
    chunk_count: u32,
}

struct WorkerChannels {
    command_sender: mpsc::Sender<Command>,
    bootstrap_address_tx: watch::Sender<Option<String>>,
    network_available_tx: watch::Sender<bool>,
    download_updates: broadcast::Sender<String>,
}

async fn run_node(
    listen_port: u16,
    advertised_address: Option<Multiaddr>,
    matrix: MatrixController,
    mut commands: mpsc::Receiver<Command>,
    channels: WorkerChannels,
) -> Result<()> {
    let WorkerChannels {
        command_sender,
        bootstrap_address_tx,
        network_available_tx,
        download_updates,
    } = channels;
    let mut swarm = SwarmBuilder::with_new_identity()
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )?
        .with_behaviour(|key| {
            let peer_id = key.public().to_peer_id();
            Behaviour {
                kademlia: kad::Behaviour::new(peer_id, MemoryStore::new(peer_id)),
                file_transfer: request_response::json::Behaviour::<FileRequest, FileResponse>::new(
                    [(
                        StreamProtocol::new(FILE_TRANSFER_PROTOCOL),
                        request_response::ProtocolSupport::Full,
                    )],
                    request_response::Config::default(),
                ),
            }
        })?
        .build();

    swarm.behaviour_mut().kademlia.set_mode(Some(kad::Mode::Client));
    let listen_address: Multiaddr = format!("/ip4/0.0.0.0/tcp/{listen_port}")
        .parse()
        .context("could not construct the DHT listen address")?;
    swarm.listen_on(listen_address).context("could not bind the DHT TCP listener")?;

    let mut bootstrap_ids = Vec::new();

    info!(peer_id = %swarm.local_peer_id(), port = listen_port, "DHT listener started");
    let mut connected_to_bootstrap = false;
    let mut server_mode = false;
    let mut pending_providers: Vec<String> = Vec::new();
    let mut provided_files: HashMap<String, SharedFile> = HashMap::new();
    let mut pending_offer_queries: HashMap<kad::QueryId, (FileOffer, u8)> = HashMap::new();
    let mut downloads: HashMap<String, DownloadState> = HashMap::new();
    let mut pending_requests: HashMap<request_response::OutboundRequestId, PendingFileRequest> =
        HashMap::new();
    let downloads_dir = matrix.downloads_dir();
    let fallback_timer = tokio::time::sleep(FALLBACK_AFTER);
    tokio::pin!(fallback_timer);
    let mut fallback_attempted = false;

    // An installation with a configured public address and no upstream peer is
    // the seed node. Start serving immediately rather than waiting five minutes.
    if bootstrap_ids.is_empty() && advertised_address.is_some() {
        promote_to_server(
            &mut swarm,
            &matrix,
            advertised_address.as_ref(),
            &bootstrap_address_tx,
        )
        .await?;
        server_mode = true;
    }

    loop {
        tokio::select! {
            _ = &mut fallback_timer, if !connected_to_bootstrap && !fallback_attempted && !server_mode => {
                promote_to_server(
                    &mut swarm,
                    &matrix,
                    advertised_address.as_ref(),
                    &bootstrap_address_tx,
                )
                .await?;
                fallback_attempted = true;
                server_mode = true;
                for digest in pending_providers.drain(..) {
                    match swarm.behaviour_mut().kademlia.start_providing(provider_key(&digest)) {
                        Ok(query) => info!(?query, %digest, "announced queued file provider after fallback promotion"),
                        Err(error) => warn!(%error, %digest, "could not announce queued file provider after fallback promotion"),
                    }
                }
            }
            command = commands.recv() => {
                let Some(command) = command else { break; };
                match command {
                    Command::ProvideFile { offer, path } => {
                        let digest = offer.sha256.clone();
                        provided_files.insert(offer.transfer_id.clone(), SharedFile { offer, path });
                        if server_mode {
                            match swarm.behaviour_mut().kademlia.start_providing(provider_key(&digest)) {
                                Ok(query) => info!(?query, %digest, "announced P2P file provider in Kademlia"),
                                Err(error) => warn!(%error, %digest, "could not announce P2P file provider"),
                            }
                        } else if !pending_providers.contains(&digest) {
                            pending_providers.push(digest.clone());
                            info!(%digest, "queued file provider until this node becomes a Kademlia server");
                        }
                    }
                    Command::DownloadOffer { offer, attempt } => {
                        if !server_mode && bootstrap_ids.is_empty() && attempt == 0 {
                            // A client may still search for providers. Its lookup below
                            // uses the DHT routing information learned via Matrix peers.
                        }
                        if downloads.contains_key(&offer.transfer_id) || pending_offer_queries.values().any(|(existing, _)| existing.transfer_id == offer.transfer_id) {
                            continue;
                        }
                        let _ = download_updates.send(format!("Looking for providers for {}…", offer.filename));
                        let query = swarm.behaviour_mut().kademlia.get_providers(provider_key(&offer.sha256));
                        pending_offer_queries.insert(query, (offer, attempt));
                    }
                    Command::AddBootstrap(address) => {
                        match split_peer_address(&address) {
                            Ok((transport_address, peer_id)) => {
                                if !bootstrap_ids.contains(&peer_id) && &peer_id != swarm.local_peer_id() {
                                    swarm.behaviour_mut().kademlia.add_address(&peer_id, transport_address);
                                    match swarm.dial(address.parse::<Multiaddr>().context("invalid announced bootstrap multiaddress")?) {
                                        Ok(_connection_id) => {
                                            bootstrap_ids.push(peer_id);
                                            info!(%peer_id, "dialing DHT bootstrap peer discovered in encrypted Matrix room");
                                        }
                                        Err(error) => warn!(%error, %peer_id, "could not dial announced bootstrap peer"),
                                    }
                                }
                            }
                            Err(error) => warn!(%error, "ignored invalid DHT bootstrap announcement"),
                        }
                    }
                    Command::Shutdown { completed } => {
                        if advertised_address.is_some() {
                            let announcement = format!(
                                "{FALLBACK_PREFIX}OFFLINE {}\nThis Kademlia node is shutting down.",
                                swarm.local_peer_id()
                            );
                            if let Err(error) = matrix.send_dht_announcement(&announcement).await {
                                warn!(%error, "could not publish Kademlia shutdown announcement");
                            }
                        }
                        let _ = network_available_tx.send(false);
                        let _ = bootstrap_address_tx.send(None);
                        let _ = completed.send(());
                        break;
                    }
                }
            }
            event = swarm.select_next_some() => {
                match event {
                    libp2p::swarm::SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                        let _ = network_available_tx.send(true);
                        if bootstrap_ids.contains(&peer_id) {
                            connected_to_bootstrap = true;
                            if !server_mode {
                                promote_to_server(
                                    &mut swarm,
                                    &matrix,
                                    advertised_address.as_ref(),
                                    &bootstrap_address_tx,
                                ).await?;
                                server_mode = true;
                            }
                            let _ = swarm.behaviour_mut().kademlia.bootstrap();
                            for digest in pending_providers.drain(..) {
                                match swarm.behaviour_mut().kademlia.start_providing(provider_key(&digest)) {
                                    Ok(query) => info!(?query, %digest, "announced queued file provider in Kademlia"),
                                    Err(error) => warn!(%error, %digest, "could not announce queued file provider"),
                                }
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::ConnectionClosed { .. } => {
                        let _ = network_available_tx.send(swarm.connected_peers().next().is_some());
                    }
                    libp2p::swarm::SwarmEvent::NewListenAddr { address, .. } => {
                        info!(%address, "DHT transport is listening");
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                        id,
                        result: kad::QueryResult::GetProviders(Ok(kad::GetProvidersOk::FoundProviders { providers, .. })),
                        ..
                    })) => {
                        if let Some((offer, attempt)) = pending_offer_queries.get_mut(&id) {
                            let records = swarm.behaviour_mut().kademlia.store_mut().providers(&provider_key(&offer.sha256));
                            let address_map: HashMap<libp2p::PeerId, Vec<Multiaddr>> = records
                                .into_iter()
                                .map(|record| (record.provider, record.addresses))
                                .collect();
                            let entry = downloads.entry(offer.transfer_id.clone()).or_insert_with(|| DownloadState {
                                offer: offer.clone(),
                                providers: Vec::new(),
                                provider_addresses: HashMap::new(),
                                provider_index: 0,
                                next_chunk: 0,
                                chunks: vec![None; offer.total_chunks as usize],
                            });
                            for provider in providers {
                                if provider != *swarm.local_peer_id() && !entry.providers.contains(&provider) {
                                    entry.providers.push(provider);
                                }
                                if let Some(addresses) = address_map.get(&provider) {
                                    entry.provider_addresses.insert(provider, addresses.clone());
                                }
                            }
                            if entry.next_chunk == 0 && !entry.providers.is_empty() && pending_requests.values().all(|request| request.transfer_id != offer.transfer_id) {
                                start_next_batch(&mut swarm, entry, &mut pending_requests);
                                let _ = download_updates.send(format!("Found {} provider(s) for {}; starting direct download…", entry.providers.len(), offer.filename));
                            }
                            let _ = attempt;
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                        id,
                        result: kad::QueryResult::GetProviders(Ok(kad::GetProvidersOk::FinishedWithNoAdditionalRecord { .. })),
                        ..
                    })) => {
                        if let Some((offer, attempt)) = pending_offer_queries.remove(&id) {
                            if !downloads.contains_key(&offer.transfer_id) && attempt < MAX_LOOKUP_RETRIES {
                                let _ = download_updates.send(format!("No provider found for {}; retrying discovery ({}/{})…", offer.filename, attempt + 1, MAX_LOOKUP_RETRIES));
                                let sender = command_sender.clone();
                                tokio::spawn(async move {
                                    tokio::time::sleep(LOOKUP_RETRY_DELAY).await;
                                    let _ = sender.send(Command::DownloadOffer { offer, attempt: attempt + 1 }).await;
                                });
                            } else if !downloads.contains_key(&offer.transfer_id) {
                                let _ = download_updates.send(format!("No provider found for {} after {} attempts.", offer.filename, MAX_LOOKUP_RETRIES));
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::FileTransfer(request_response::Event::Message { peer, message, .. })) => {
                        match message {
                            request_response::Message::Request { request, channel, .. } => {
                                let response = serve_file_request(&provided_files, peer, request).await;
                                let _ = swarm.behaviour_mut().file_transfer.send_response(channel, response);
                            }
                            request_response::Message::Response { request_id, response } => {
                                if let Some(pending) = pending_requests.remove(&request_id) {
                                    let valid = response.error.is_none()
                                        && response.transfer_id == pending.transfer_id
                                        && response.sha256 == downloads.get(&pending.transfer_id).map(|state| state.offer.sha256.clone()).unwrap_or_default()
                                        && response.first_chunk == pending.first_chunk
                                        && response.chunks.len() == pending.chunk_count as usize;
                                    if valid {
                                        if let Some(state) = downloads.get_mut(&pending.transfer_id) {
                                            let mut batch_ok = true;
                                            for (offset, chunk) in response.chunks.iter().enumerate() {
                                                if chunk.index != pending.first_chunk + offset as u32 {
                                                    batch_ok = false;
                                                    break;
                                                }
                                                match transfer::decrypt_offer_chunk(&state.offer, chunk) {
                                                    Ok(plaintext) => {
                                                        state.chunks[chunk.index as usize] = Some(plaintext);
                                                    }
                                                    Err(error) => {
                                                        warn!(%error, "provider returned an invalid encrypted chunk");
                                                        batch_ok = false;
                                                        break;
                                                    }
                                                }
                                            }
                                            if batch_ok {
                                                state.next_chunk = pending.first_chunk + pending.chunk_count;
                                                if state.next_chunk < state.offer.total_chunks {
                                                    start_next_batch(&mut swarm, state, &mut pending_requests);
                                                } else {
                                                    let complete = state.chunks.iter().all(Option::is_some);
                                                    if complete {
                                                        let finished = downloads.remove(&pending.transfer_id).expect("download state exists");
                                                        let chunks = finished.chunks.into_iter().map(|chunk| chunk.expect("complete download chunk")).collect();
                                                        let result = transfer::save_verified_file(
                                                            &downloads_dir,
                                                            &finished.offer.filename,
                                                            finished.offer.total_bytes,
                                                            &finished.offer.sha256,
                                                            chunks,
                                                        ).await;
                                                        match result {
                                                            Ok(path) => {
                                                                let _ = download_updates.send(format!("Downloaded {} from {} to {}", finished.offer.filename, pending.provider, path.display()));
                                                            }
                                                            Err(error) => {
                                                                let _ = download_updates.send(format!("Download of {} failed verification/save: {error:#}", finished.offer.filename));
                                                            }
                                                        }
                                                    }
                                                }
                                            } else {
                                                retry_provider(
                                                    &mut swarm,
                                                    &mut downloads,
                                                    &mut pending_requests,
                                                    &pending.transfer_id,
                                                    &download_updates,
                                                );
                                            }
                                        }
                                    } else {
                                        retry_provider(
                                            &mut swarm,
                                            &mut downloads,
                                            &mut pending_requests,
                                            &pending.transfer_id,
                                            &download_updates,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::FileTransfer(request_response::Event::OutboundFailure {
                        request_id,
                        error,
                        ..
                    })) => {
                        if let Some(pending) = pending_requests.remove(&request_id) {
                            let _ = download_updates.send(format!("Provider {} failed a file request ({error}); trying another provider.", pending.provider));
                            retry_provider(
                                &mut swarm,
                                &mut downloads,
                                &mut pending_requests,
                                &pending.transfer_id,
                                &download_updates,
                            );
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::FileTransfer(_)) => {}
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

async fn promote_to_server(
    swarm: &mut libp2p::Swarm<Behaviour>,
    matrix: &MatrixController,
    advertised_address: Option<&Multiaddr>,
    bootstrap_address_tx: &watch::Sender<Option<String>>,
) -> Result<()> {
    swarm.behaviour_mut().kademlia.set_mode(Some(kad::Mode::Server));
    let Some(mut external) = advertised_address.cloned() else {
        let _ = bootstrap_address_tx.send(None);
        warn!("Kademlia server mode enabled, but no public advertised address was configured");
        return Ok(());
    };
    // Register the configured public transport address with libp2p so Kademlia
    // includes it in the provider records it publishes to the DHT.
    swarm.add_external_address(external.clone());
    external.push(Protocol::P2p(*swarm.local_peer_id()));
    let address = external.to_string();
    let announcement = format!(
        "{FALLBACK_PREFIX}{address}\nThis TheMatrix client is advertising a Kademlia bootstrap node. Other authorized clients in this encrypted Matrix room can add it automatically."
    );
    matrix.send_dht_announcement(&announcement).await?;
    let _ = bootstrap_address_tx.send(Some(address.clone()));
    info!(%address, "automatically published Kademlia bootstrap address to the encrypted Matrix room");
    Ok(())
}

fn start_next_batch(
    swarm: &mut libp2p::Swarm<Behaviour>,
    state: &mut DownloadState,
    pending: &mut HashMap<request_response::OutboundRequestId, PendingFileRequest>,
) {
    if state.providers.is_empty() || state.provider_index >= state.providers.len() {
        return;
    }
    let first_chunk = state.next_chunk;
    let chunk_count = MAX_BATCH_CHUNKS.min(state.offer.total_chunks - first_chunk);
    let request = FileRequest {
        sha256: state.offer.sha256.clone(),
        transfer_id: state.offer.transfer_id.clone(),
        capability_b64: state.offer.capability_b64.clone(),
        first_chunk,
        chunk_count,
    };
    let provider = state.providers[state.provider_index];
    let addresses = state.provider_addresses.get(&provider).cloned().unwrap_or_default();
    let request_id = swarm.behaviour_mut().file_transfer.send_request_with_addresses(&provider, request, addresses);
    pending.insert(request_id, PendingFileRequest {
        transfer_id: state.offer.transfer_id.clone(),
        provider,
        first_chunk,
        chunk_count,
    });
}

fn retry_provider(
    swarm: &mut libp2p::Swarm<Behaviour>,
    downloads: &mut HashMap<String, DownloadState>,
    pending: &mut HashMap<request_response::OutboundRequestId, PendingFileRequest>,
    transfer_id: &str,
    updates: &broadcast::Sender<String>,
) {
    if let Some(state) = downloads.get_mut(transfer_id) {
        state.provider_index += 1;
        state.next_chunk = 0;
        state.chunks.fill(None);
        pending.retain(|_, request| request.transfer_id != transfer_id);
        if state.provider_index < state.providers.len() {
            let _ = updates.send(format!("Retrying {} from another provider…", state.offer.filename));
            start_next_batch(swarm, state, pending);
        } else {
            let name = state.offer.filename.clone();
            downloads.remove(transfer_id);
            let _ = updates.send(format!("All providers failed for {name}."));
        }
    }
}

async fn serve_file_request(
    files: &HashMap<String, SharedFile>,
    peer: libp2p::PeerId,
    request: FileRequest,
) -> FileResponse {
    let fail = |message: String| FileResponse {
        sha256: request.sha256.clone(),
        transfer_id: request.transfer_id.clone(),
        first_chunk: request.first_chunk,
        chunks: Vec::new(),
        error: Some(message),
    };
    let Some(shared) = files.get(&request.transfer_id) else {
        return fail("transfer is not available on this provider".to_owned());
    };
    if request.sha256 != shared.offer.sha256
        || request.capability_b64 != shared.offer.capability_b64
        || request.chunk_count == 0
        || request.chunk_count > MAX_BATCH_CHUNKS
        || request.first_chunk >= shared.offer.total_chunks
        || request.first_chunk.saturating_add(request.chunk_count) > shared.offer.total_chunks
    {
        warn!(%peer, transfer_id = %request.transfer_id, "rejected invalid or unauthorized P2P file request");
        return fail("file request is invalid or unauthorized".to_owned());
    }

    let mut file = match tokio::fs::File::open(&shared.path).await {
        Ok(file) => file,
        Err(error) => return fail(format!("provider could not open cached file: {error}")),
    };
    let mut chunks = Vec::with_capacity(request.chunk_count as usize);
    for index in request.first_chunk..request.first_chunk + request.chunk_count {
        let offset = index as u64 * transfer::CHUNK_SIZE as u64;
        let length = shared.offer.total_bytes.saturating_sub(offset)
            .min(transfer::CHUNK_SIZE as u64) as usize;
        let mut plaintext = vec![0; length];
        if file.seek(std::io::SeekFrom::Start(offset)).await.is_err()
            || file.read_exact(&mut plaintext).await.is_err()
        {
            return fail("provider could not read the requested file chunk".to_owned());
        }
        match transfer::encrypt_offer_chunk(&shared.offer, index, &plaintext) {
            Ok(chunk) => chunks.push(chunk),
            Err(error) => return fail(format!("provider could not encrypt the requested chunk: {error:#}")),
        }
    }
    FileResponse {
        sha256: shared.offer.sha256.clone(),
        transfer_id: shared.offer.transfer_id.clone(),
        first_chunk: request.first_chunk,
        chunks,
        error: None,
    }
}

fn provider_key(digest: &str) -> kad::RecordKey {
    let key = format!("thematrix:file:{digest}");
    kad::RecordKey::new(&key)
}
