#![allow(unreachable_code)]

use std::{
    collections::{HashMap, HashSet, VecDeque},
    cmp::Reverse,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket},
    path::{Path, PathBuf},
    io::ErrorKind,
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use libp2p::{
    Multiaddr, StreamProtocol, SwarmBuilder, ping,
    identity::Keypair,
    autonat, dcutr, identify,
    kad::{self, store::{MemoryStore, RecordStore}},
    multiaddr::Protocol,
    noise, relay, request_response, tcp, yamux,
    swarm::{ConnectionId, NetworkBehaviour, behaviour::toggle::Toggle},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::{broadcast, mpsc, oneshot, watch},
};
use tracing::{info, warn};

use crate::{
    discovery,
    peer_manager::{PeerDirectory, unix_time},
    provider_store::ProviderCatalog,
    resume_store::{self, ResumeFiles},
    matrix::MatrixController,
    pqc::{self, PqcIdentity},
    transfer::{self, EncryptedChunk, FileOffer},
    relay_directory::{self, HttpCodec, RelayDirectorySnapshot},
};

#[cfg(test)]
const MAX_QUEUED_P2P_DOWNLOADS: usize = 256;
const MAX_CANCELLED_DOWNLOAD_IDS: usize = 2_500;
const MAX_PENDING_MATRIX_FALLBACKS: usize = 1_000;
const MAX_ACTIVE_PROVIDER_PUBLICATION_QUERIES: usize = 64;
const MAX_PENDING_PROVIDER_PUBLICATIONS: usize = 10_000;
const MAX_PENDING_DOWNLOAD_SEEDS: usize = 10_000;
const MAX_ACTIVE_DOWNLOAD_SEED_JOBS: usize = 2;
const MAX_DOWNLOAD_SEED_JOURNAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MATRIX_FALLBACK_SENDS_IN_FLIGHT: usize = 2;
const MAX_QUEUED_MATRIX_FALLBACK_SENDS: usize = 128;
const MAX_FALLBACK_SEND_HISTORY: usize = 1_000;
const MAX_FALLBACK_SEND_ATTEMPTS: u8 = 3;
const FALLBACK_SEND_COOLDOWN: Duration = Duration::from_secs(30);
const FALLBACK_ACK_RETRY_DELAY: Duration = Duration::from_secs(10);
const MAX_FALLBACK_ACKNOWLEDGEMENTS: usize = 10_000;
const MAX_PROVIDER_DISCOVERY_QUERIES: usize = 32;
const PROVIDER_RECOVERY_INTERVAL: Duration = Duration::from_secs(2);
const PROVIDER_PUBLICATION_DEADLINE: Duration = Duration::from_secs(25);
const PROVIDER_DISCOVERY_DEADLINE: Duration = Duration::from_secs(15);
const PROVIDER_DISCOVERY_MAX_ATTEMPTS: u8 = 3;
const PROVIDER_TOPOLOGY_REPUBLISH_INTERVAL: Duration = Duration::from_secs(30);
const PROVIDER_PERIODIC_REPUBLISH_INTERVAL: Duration = Duration::from_secs(300);
const MAX_PROVIDER_PUBLICATION_BATCH: usize = 8;
const MAX_FAILED_PROVIDER_KEYS: usize = 4096;
const FAILED_PROVIDER_COOLDOWN: Duration = Duration::from_secs(15);
type ProviderContentKey = (String, u8);
// A stale content record may refer to a different encrypted transfer.
type FailedProviderKey = (ProviderContentKey, String, libp2p::PeerId);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderPublicationPhase { Queued, Publishing, Published, Backoff }

#[derive(Debug)]
struct ProviderPublicationState {
    phase: ProviderPublicationPhase,
    queued_at: Instant,
    retry_at: Instant,
    started_at: Option<Instant>,
    last_success: Option<Instant>,
    failures: u8,
    topology_generation: u64,
    last_outcome: String,
}
impl ProviderPublicationState {
    fn new(now: Instant) -> Self {
        Self { phase: ProviderPublicationPhase::Queued, queued_at: now, retry_at: now,
            started_at: None, last_success: None, failures: 0, topology_generation: 0,
            last_outcome: "local seed registered".to_owned() }
    }
    fn failed(&mut self, now: Instant, reason: String) {
        self.failures = self.failures.saturating_add(1);
        self.phase = ProviderPublicationPhase::Backoff;
        self.started_at = None;
        self.retry_at = now + provider_retry_backoff(self.failures);
        self.queued_at = now;
        self.last_outcome = reason;
    }
    fn started(&mut self, now: Instant, topology_generation: u64) {
        self.phase = ProviderPublicationPhase::Publishing;
        self.started_at = Some(now);
        self.topology_generation = topology_generation;
        self.last_outcome = "publication query started".to_owned();
    }
    fn succeeded(&mut self, now: Instant) {
        self.phase = ProviderPublicationPhase::Published;
        self.started_at = None;
        self.last_success = Some(now);
        self.failures = 0;
        self.last_outcome = "publication query completed; remote visibility unverified".to_owned();
    }
    fn needs_republish(&self, now: Instant, topology_generation: u64) -> bool {
        self.phase == ProviderPublicationPhase::Published && self.last_success.is_some_and(|last| {
            let elapsed = now.saturating_duration_since(last);
            elapsed >= PROVIDER_PERIODIC_REPUBLISH_INTERVAL ||
                (self.topology_generation != topology_generation && elapsed >= PROVIDER_TOPOLOGY_REPUBLISH_INTERVAL)
        })
    }
}
fn provider_retry_backoff(failures: u8) -> Duration {
    Duration::from_secs(1_u64 << failures.min(3))
}
fn provider_key_has_local_seed(provided_files: &HashMap<String, SharedFile>, key: &ProviderContentKey) -> bool {
    provided_files.values().any(|shared| shared.offer.sha256 == key.0 && shared.offer.protocol_version == key.1)
}
fn kad_routing_peers(swarm: &mut libp2p::Swarm<Behaviour>) -> HashSet<libp2p::PeerId> {
    let mut peers = HashSet::new();
    for bucket in swarm.behaviour_mut().kademlia.kbuckets() {
        for entry in bucket.iter() { peers.insert(*entry.node.key.preimage()); }
    }
    peers
}
fn finish_kad_query(swarm: &mut libp2p::Swarm<Behaviour>, id: kad::QueryId) {
    if let Some(mut query) = swarm.behaviour_mut().kademlia.query_mut(&id) { query.finish(); }
}

struct ProviderDiscoveryState {
    rpc: Option<(u32, u32, u32)>,
    offer: FileOffer,
    attempts: u8,
    started_at: Option<Instant>,
    retry_at: Instant,
    last_outcome: String,
}
impl ProviderDiscoveryState {
    fn new(offer: FileOffer, now: Instant) -> Self {
        Self { offer, rpc: None, attempts: 0, started_at: None, retry_at: now, last_outcome: "queued".to_owned() }
    }
    fn record_rpc(&mut self, stats: &kad::QueryStats) {
        self.rpc = Some((stats.num_requests(), stats.num_successes(), stats.num_failures()));
    }
    fn started(&mut self, now: Instant) {
        self.rpc = None;
        self.attempts = self.attempts.saturating_add(1);
        self.started_at = Some(now);
        self.last_outcome = "lookup in flight".to_owned();
    }
    fn retry(&mut self, now: Instant, reason: String) -> bool {
        self.started_at = None;
        self.last_outcome = reason;
        self.retry_at = now + provider_retry_backoff(self.attempts);
        self.attempts < PROVIDER_DISCOVERY_MAX_ATTEMPTS
    }
}

#[cfg(feature = "swarm-stress")]
#[derive(Debug, Clone, Default)]
pub struct StressProviderLifecycleState {
    pub local_seed_references: usize,
    pub publication_completed: bool,
    pub publication_state: String,
    pub publication_queries: Vec<String>,
    pub discovery_state: String,
    pub discovery_queries: Vec<String>,
    pub local_provider_records: Vec<String>,
    pub routing_table_peers: usize,
    pub authorized_routing_table_peers: usize,
    pub connected_room_peers_missing_from_routing_table: Vec<String>,
    pub connected_peers: usize,
    pub active_room_members: usize,
    pub topology_generation: u64,
    pub server_mode: bool,
    pub known_addresses: usize,
    pub failed_provider_cooldowns: Vec<String>,
    pub active_download: Option<String>,
    pub pending_file_requests: Vec<String>,
    pub pending_download_queries: Vec<String>,
    pub serving_file_responses: usize,
    pub scheduled_download_retry: Option<String>,
    pub last_file_failure: Option<String>,
}
// Keep a sparse, bounded set of idle room connections instead of building an
// all-to-all mesh. File providers are dialed on demand by request-response.
// Keep a bounded room/bootstrap working set warm; excess idle provider
// connections expire after the ten-minute swarm idle timeout.
const P2P_IDLE_CONNECTION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
// libp2p 0.56 defaults to 128 concurrently negotiating inbound substreams per
// connection. Streams over that limit are reset before NetworkBehaviours (and
// request-response diagnostics) can observe them. Keep the Swarm-level limit
// aligned with the 512-stream inventory budget while retaining a hard bound.
const P2P_MAX_NEGOTIATING_INBOUND_STREAMS: usize = 512;
const P2P_PING_INTERVAL: Duration = Duration::from_secs(15);
const P2P_PING_TIMEOUT: Duration = Duration::from_secs(20);
// Older builds use libp2p's default 10-second idle timeout. Identify Push opens
// a normal protocol stream, unlike ping streams which are ignored for keep-alive.
const P2P_IDENTIFY_PUSH_INTERVAL: Duration = Duration::from_secs(4);
const MAX_REPORTED_PING_FAILURES: u8 = 2;
// A relay may advertise HOP support while its reservation/circuit limits are
// already consumed. Back off that upstream peer instead of retrying on every
// Identify Push or room-announcement refresh.
const RELAY_RESERVATION_RETRY_BASE_SECS: u64 = 60;
const RELAY_RESERVATION_RETRY_MAX_SECS: u64 = 30 * 60;
// Keep a recently AutoNAT-verified direct route in signed room announcements
// briefly after a transient Private result, while relay reservations recover.
const DIRECT_ROUTE_FALLBACK_GRACE_SECS: u64 = 5 * 60;

/// Resolve the listener port from the immutable startup configuration.
pub fn configured_listen_port() -> u16 {
    crate::config::current().network.listen_port
}

/// Holds an IPv4 TCP/UDP port pair until the stress worker is ready to bind
/// libp2p's matching listeners. The worker releases the pair immediately before binding.
#[allow(dead_code)]
pub(crate) struct StressListenerReservation {
    _tcp: TcpListener,
    _udp: UdpSocket,
}

/// Reserve a port that is free for both required IPv4 transports.
#[cfg(feature = "swarm-stress")]
pub(crate) fn reserve_stress_listener_port() -> Result<(u16, StressListenerReservation)> {
    const MAX_ATTEMPTS: usize = 128;

    for _ in 0..MAX_ATTEMPTS {
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .context("could not reserve an IPv4 TCP port for a stress worker")?;
        let port = tcp.local_addr()
            .context("could not inspect the reserved IPv4 TCP port")?
            .port();

        let udp = match UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(socket) => socket,
            Err(error) if error.kind() == ErrorKind::AddrInUse => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("could not reserve the IPv4 UDP port {port} for a stress worker"));
            }
        };

        return Ok((port, StressListenerReservation {
            _tcp: tcp,
            _udp: udp,
        }));
    }

    bail!("could not reserve an IPv4 TCP/UDP listener port pair after {MAX_ATTEMPTS} attempts")
}
const FALLBACK_AFTER: Duration = Duration::from_secs(5 * 60);
const LOOKUP_RETRY_DELAY: Duration = Duration::from_secs(15);
const P2P_REQUEST_STALL_TIMEOUT: Duration = Duration::from_secs(45);
const P2P_REQUEST_STALL_SCAN_INTERVAL: Duration = Duration::from_secs(5);
// Let the reciprocal room-inventory request/response finish before releasing a
// short-lived probe connection. The deadline is extended by inbound activity.
const ROOM_INVENTORY_PROBE_DRAIN_GRACE: Duration = Duration::from_secs(2);
const EXTERNAL_IP_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(8);
const UPNP_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
const UPNP_RETRY_INTERVAL: Duration = Duration::from_secs(5 * 60);
const UPNP_LEASE_DURATION_SECS: u32 = 60 * 60;
const UPNP_RENEW_INTERVAL: Duration = Duration::from_secs(30 * 60);
const UPNP_MAPPING_DESCRIPTION: &str = "TheMatrix libp2p";
const MAX_UPNP_MAPPING_ENTRIES: u32 = 1024;
const IDENTIFY_PROTOCOL: &str = "/thematrix/1.0.0";
const MAX_LOOKUP_RETRIES: u8 = 20;
// Keep each wire response bounded for compatibility with existing providers.
const MAX_BATCH_CHUNKS: u32 = 4;
// Bound stream concurrency independently of the number of discovered seeders.
// A provider can still be selected later by the rotating scheduler; these are
// concurrent batch limits, not limits on swarm size or provider count.
const INITIAL_PROVIDER_IN_FLIGHT_REQUESTS: usize = 4;
const MAX_PROVIDER_IN_FLIGHT_REQUESTS: usize = 8;
const MAX_TRANSFER_IN_FLIGHT_REQUESTS: usize = 24;
const MAX_WORKER_IN_FLIGHT_REQUESTS: usize = 64;
const FILE_NEGOTIATION_TIMEOUT: Duration = Duration::from_secs(12);
const FILE_NEGOTIATION_STALL_TIMEOUT: Duration = Duration::from_secs(15);
const PROVIDER_THROUGHPUT_EWMA_ALPHA: f64 = 0.35;
const PROVIDER_TARGET_BUFFER_SECS: f64 = 0.25;
const FILE_TRANSFER_PROTOCOL_V2: &str = "/thematrix/file-transfer/2";
const FILE_TRANSFER_PROTOCOL_V3: &str = "/thematrix/file-transfer/3";
const FILE_TRANSFER_PROTOCOL_V4: &str = "/thematrix/file-transfer/4";
const RECIPIENT_PROGRESS_PROTOCOL: &str = "/thematrix/transfer-progress/1.0.0";
const RECIPIENT_PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
const SEED_INVENTORY_PROTOCOL: &str = "/thematrix/seed-inventory/1.0.0";
const SEED_INVENTORY_PAGE_SIZE: usize = 64;
const INVENTORY_PUSH_PROTOCOL: &str = "/thematrix/seed-inventory-push/1.0.0";
const INVENTORY_PUSH_MAX_OFFERS: usize = 16_384;
const INVENTORY_PUSH_MAX_SESSIONS: usize = 16;
const INVENTORY_PUSH_INTERVAL: Duration = Duration::from_secs(30);
const INVENTORY_PUSH_RETRY: Duration = Duration::from_secs(8);
const INVENTORY_PUSH_DEADLINE: Duration = Duration::from_secs(20);
// Inventory is exchanged with many authorized room peers concurrently. The
// libp2p request-response default is 100 streams for the whole behaviour;
// allow a bounded 512 streams so large rooms do not starve late peer requests.
const SEED_INVENTORY_MAX_CONCURRENT_STREAMS: usize = 512;
// Large rooms can have many inventory streams in flight at once. Keep enough
// time for the request and response to be scheduled under a loaded swarm, and
// give the codec worker time to finish after negotiation.
const SEED_INVENTORY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
// Keep abandoned stream accounting until libp2p confirms completion; the
// negotiation watchdog below is independent of this accounting grace period.
const SEED_INVENTORY_STALE_REQUEST_TIMEOUT: Duration = Duration::from_secs(35);
const SEED_INVENTORY_RECOVERY_SCAN_INTERVAL: Duration = Duration::from_secs(2);
// The request-response timeout covers the codec worker, not necessarily time
// spent waiting to negotiate an outbound substream.
const SEED_INVENTORY_DISPATCH_DEADLINE: Duration = Duration::from_secs(15);
const SEED_INVENTORY_RESPONSE_DEADLINE: Duration = Duration::from_secs(30);
const SEED_INVENTORY_REPLACEMENT_DEADLINE: Duration = Duration::from_secs(12);
const SEED_INVENTORY_ADMISSION_WARN: Duration = Duration::from_secs(20);
const KADEMLIA_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
// GET_PROVIDERS can carry 20 closer peers plus 20 providers. Their
// qualified circuit routes share one frame. Keep a hard decoder bound
// while allowing ten to twelve relay routes per peer in a dense room.
const KADEMLIA_MAX_PACKET_BYTES: usize = 64 * 1024;

fn kademlia_behaviour(peer_id: libp2p::PeerId) -> kad::Behaviour<MemoryStore> {
    let mut config = kad::Config::new(kad::PROTOCOL_NAME);
    config.set_max_packet_size(KADEMLIA_MAX_PACKET_BYTES);
    kad::Behaviour::with_config(peer_id, kademlia_memory_store(peer_id), config)
}

fn kademlia_memory_store(peer_id: libp2p::PeerId) -> MemoryStore {
    // Keep a configurable, meaningful in-memory bound. The provider catalogue
    // remains durable on disk and direct room inventory is independent of Kademlia.
    let config = kad::store::MemoryStoreConfig {
        max_provided_keys: crate::config::current().network.max_kademlia_provided_keys,
        ..Default::default()
    };
    MemoryStore::with_config(peer_id, config)
}

fn default_file_protocol_version() -> u8 { 2 }

fn room_peer_connection_limit() -> usize {
    crate::config::current().network.max_idle_room_peer_connections
}

fn active_p2p_download_limit() -> usize {
    crate::config::current().network.max_active_p2p_downloads
}

fn queued_p2p_download_limit() -> usize {
    crate::config::current().network.max_queued_p2p_downloads
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileRequest {
    // Local substream instrumentation and cancellation; never sent to a peer.
    #[serde(skip)]
    progress: Option<FileStreamControl>,
    #[serde(default = "default_file_protocol_version")]
    protocol_version: u8,
    sha256: String,
    transfer_id: String,
    capability_b64: String,
    #[serde(default)]
    recipient_peer_id: String,
    first_chunk: u32,
    chunk_count: u32,
}

// A single developer-only cancellation fixture may retain later requests
// for one exact transfer and consumer. The first authenticated batch is
// served normally; all unrelated traffic continues through the normal path.
#[cfg(feature = "swarm-stress")]
fn stress_holds_file_request(
    target: Option<&(String, libp2p::PeerId)>,
    transfer_id: &str,
    peer: libp2p::PeerId,
    first_chunk: u32,
) -> bool {
    first_chunk != 0 && target.is_some_and(|(id, consumer)| id == transfer_id && *consumer == peer)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileResponse {
    sha256: String,
    transfer_id: String,
    first_chunk: u32,
    chunks: Vec<EncryptedChunk>,
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecipientProgressRequest {
    transfer_id: String,
    filename: String,
    completed_bytes: u64,
    total_bytes: u64,
    complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecipientProgressResponse {
    accepted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SeedInventoryRequest {
    cursor: u32,
    // Local instrumentation travels with the outbound request to the negotiated
    // substream. It is never serialized, so older peers use the same wire format.
    #[serde(skip)]
    progress: Option<InventoryStreamProgress>,
    #[serde(skip)]
    suppress_negotiation: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InventoryStreamStage {
    AwaitingNegotiation,
    Assigned,
    Dispatched,
    HandlerQueued,
    Negotiating,
    Negotiated,
    NegotiationFailed,
    WritingRequest,
    RequestWritten,
    ReadingResponse,
    ReceivingResponseBytes,
    ResponseDecoded,
}

// Stage, stage timestamp, actual connection, queued and negotiating counts.
type InventoryStreamProgress = Arc<std::sync::Mutex<(InventoryStreamStage, Instant, Option<ConnectionId>, usize, usize)>>;

fn inventory_stream_progress(now: Instant) -> InventoryStreamProgress {
    Arc::new(std::sync::Mutex::new((InventoryStreamStage::AwaitingNegotiation, now, None, 0, 0)))
}

fn inventory_stream_advance(progress: Option<&InventoryStreamProgress>, stage: InventoryStreamStage) {
    if let Some(progress) = progress
        && let Ok(mut state) = progress.lock()
    {
        state.0 = stage;
        state.1 = Instant::now();
    }
}

// Delegate the actual JSON framing and byte limits to libp2p. A codec write
// can only start after successful negotiation, so this distinguishes an
// unopened substream from request I/O and a missing response.
#[derive(Default)]
struct InventoryCodec {
    inner: request_response::json::codec::Codec<SeedInventoryRequest, SeedInventoryResponse>,
    progress: Option<InventoryStreamProgress>,
}

impl Clone for InventoryCodec {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone(), progress: None }
    }
}

impl request_response::Codec for InventoryCodec {
    type Protocol = StreamProtocol;
    type Request = SeedInventoryRequest;
    type Response = SeedInventoryResponse;
    fn outbound_progress(&mut self, request: &Self::Request, connection: ConnectionId,
        id: request_response::OutboundRequestId, stage: request_response::OutboundStage,
        queued: usize, negotiating: usize) {
        let stage = match stage {
            request_response::OutboundStage::Assigned => InventoryStreamStage::Assigned,
            request_response::OutboundStage::Dispatched => InventoryStreamStage::Dispatched,
            request_response::OutboundStage::HandlerQueued => InventoryStreamStage::HandlerQueued,
            request_response::OutboundStage::Negotiating => InventoryStreamStage::Negotiating,
            request_response::OutboundStage::Negotiated => InventoryStreamStage::Negotiated,
            request_response::OutboundStage::NegotiationFailed => InventoryStreamStage::NegotiationFailed,
        };
        if let Some(progress) = &request.progress && let Ok(mut state) = progress.lock() {
            *state = (stage, Instant::now(), Some(connection), queued, negotiating);
        }
        tracing::debug!(%connection, ?id, ?stage, queued, negotiating, "inventory connection handler progress");
    }
    fn max_negotiating_outbound(&self) -> usize { 2 }
    fn outbound_negotiation_timeout(&self) -> Option<Duration> { Some(Duration::from_secs(12)) }
    fn permit_outbound_negotiation(&self, request: &Self::Request) -> bool {
        !request.suppress_negotiation
    }

    fn read_request<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        protocol: &'b Self::Protocol,
        io: &'c mut T,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<Self::Request>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: futures::io::AsyncRead + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            tracing::debug!("inventory negotiated inbound stream; reading request");
            let result = request_response::Codec::read_request(&mut self.inner, protocol, io).await;
            tracing::debug!(success = result.is_ok(), "inventory codec read_request finished");
            result
        })
    }

    fn read_response<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        protocol: &'b Self::Protocol,
        io: &'c mut T,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<Self::Response>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: futures::io::AsyncRead + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            inventory_stream_advance(self.progress.as_ref(), InventoryStreamStage::ReadingResponse);
            tracing::debug!("inventory negotiated outbound stream; reading response");
            let result = request_response::Codec::read_response(&mut self.inner, protocol, io).await;
            if result.is_ok() { inventory_stream_advance(self.progress.as_ref(), InventoryStreamStage::ResponseDecoded); }
            tracing::debug!(success = result.is_ok(), "inventory codec read_response finished");
            result
        })
    }

    fn write_request<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        protocol: &'b Self::Protocol,
        io: &'c mut T,
        value: Self::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: futures::io::AsyncWrite + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.progress = value.progress.clone();
            inventory_stream_advance(self.progress.as_ref(), InventoryStreamStage::WritingRequest);
            tracing::debug!(cursor = value.cursor, "inventory negotiated outbound stream; writing request");
            let result = request_response::Codec::write_request(&mut self.inner, protocol, io, value).await;
            if result.is_ok() { inventory_stream_advance(self.progress.as_ref(), InventoryStreamStage::RequestWritten); }
            tracing::debug!(success = result.is_ok(), "inventory codec write_request finished");
            result
        })
    }

    fn write_response<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        protocol: &'b Self::Protocol,
        io: &'c mut T,
        value: Self::Response,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: futures::io::AsyncWrite + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            tracing::debug!("inventory negotiated inbound stream; writing response");
            let result = request_response::Codec::write_response(&mut self.inner, protocol, io, value).await;
            tracing::debug!(success = result.is_ok(), "inventory codec write_response finished");
            result
        })
    }
}


#[derive(Clone)]
struct FileStreamControl {
    retried_connection: bool,
    recovery_probe: bool,
    stage: InventoryStreamProgress,
    abort: futures::future::AbortHandle,
    registration: Arc<std::sync::Mutex<Option<futures::future::AbortRegistration>>>,
}

impl fmt::Debug for FileStreamControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileStreamControl").field("aborted", &self.abort.is_aborted()).finish_non_exhaustive()
    }
}

impl FileStreamControl {
    fn new(now: Instant) -> Self {
        let (abort, registration) = futures::future::AbortHandle::new_pair();
        Self { retried_connection: false, recovery_probe: false, stage: inventory_stream_progress(now), abort,
            registration: Arc::new(std::sync::Mutex::new(Some(registration))) }
    }
}

/// Keep the file watchdog informed while the JSON codec assembles a batch.
struct FileResponseReader<'a, T> {
    io: &'a mut T,
    progress: Option<&'a InventoryStreamProgress>,
}

impl<T: futures::io::AsyncRead + Unpin> futures::io::AsyncRead for FileResponseReader<'_, T> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut [u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let result = std::pin::Pin::new(&mut *this.io).poll_read(cx, buf);
        if let std::task::Poll::Ready(Ok(n)) = &result && *n > 0 {
            inventory_stream_advance(this.progress, InventoryStreamStage::ReceivingResponseBytes);
        }
        result
    }
}

#[derive(Default)]
struct FileTransferCodec {
    inner: request_response::json::codec::Codec<FileRequest, FileResponse>,
    progress: Option<FileStreamControl>,
}

impl Clone for FileTransferCodec {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone(), progress: None }
    }
}

impl request_response::Codec for FileTransferCodec {
    type Protocol = StreamProtocol;
    type Request = FileRequest;
    type Response = FileResponse;
    fn outbound_progress(&mut self, request: &Self::Request, connection: ConnectionId,
        id: request_response::OutboundRequestId, stage: request_response::OutboundStage,
        queued: usize, negotiating: usize) {
        let stage = match stage {
            request_response::OutboundStage::Assigned => InventoryStreamStage::Assigned,
            request_response::OutboundStage::Dispatched => InventoryStreamStage::Dispatched,
            request_response::OutboundStage::HandlerQueued => InventoryStreamStage::HandlerQueued,
            request_response::OutboundStage::Negotiating => InventoryStreamStage::Negotiating,
            request_response::OutboundStage::Negotiated => InventoryStreamStage::Negotiated,
            request_response::OutboundStage::NegotiationFailed => InventoryStreamStage::NegotiationFailed,
        };
        if let Some(progress) = &request.progress && let Ok(mut state) = progress.stage.lock() {
            *state = (stage, Instant::now(), Some(connection), queued, negotiating);
        }
        tracing::debug!(%connection, ?id, ?stage, queued, negotiating, "file transfer connection handler progress");
    }
    fn is_outbound_cancelled(&self, request: &Self::Request) -> bool {
        request.progress.as_ref().is_some_and(|control| control.abort.is_aborted())
    }

    fn take_outbound_abort_registration(&self, request: &Self::Request)
        -> Option<futures::future::AbortRegistration> {
        request.progress.as_ref().and_then(|control| control.registration.lock().ok())
            .and_then(|mut registration| registration.take())
    }

    fn max_negotiating_outbound(&self) -> usize { 2 }
    fn outbound_negotiation_timeout(&self) -> Option<Duration> { Some(FILE_NEGOTIATION_TIMEOUT) }

    fn read_request<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        protocol: &'b Self::Protocol,
        io: &'c mut T,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<Self::Request>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: futures::io::AsyncRead + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            tracing::debug!("file transfer negotiated inbound stream; reading request");
            let result = tokio::time::timeout(P2P_REQUEST_STALL_TIMEOUT,
                request_response::Codec::read_request(&mut self.inner, protocol, io)).await
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?;
            tracing::debug!(success = result.is_ok(), "file transfer codec read_request finished");
            result
        })
    }

    fn read_response<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        protocol: &'b Self::Protocol,
        io: &'c mut T,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<Self::Response>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: futures::io::AsyncRead + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            inventory_stream_advance(self.progress.as_ref().map(|control| &control.stage), InventoryStreamStage::ReadingResponse);
            tracing::debug!("file transfer negotiated outbound stream; reading response");
            let mut reader = FileResponseReader {
                io, progress: self.progress.as_ref().map(|control| &control.stage),
            };
            let result = request_response::Codec::read_response(&mut self.inner, protocol, &mut reader).await;
            if result.is_ok() { inventory_stream_advance(self.progress.as_ref().map(|control| &control.stage), InventoryStreamStage::ResponseDecoded); }
            tracing::debug!(success = result.is_ok(), "file transfer codec read_response finished");
            result
        })
    }

    fn write_request<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        protocol: &'b Self::Protocol,
        io: &'c mut T,
        value: Self::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: futures::io::AsyncWrite + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.progress = value.progress.clone();
            inventory_stream_advance(self.progress.as_ref().map(|control| &control.stage), InventoryStreamStage::WritingRequest);
            tracing::debug!(first_chunk = value.first_chunk, chunk_count = value.chunk_count, "file transfer negotiated outbound stream; writing request");
            let result = request_response::Codec::write_request(&mut self.inner, protocol, io, value).await;
            if result.is_ok() { inventory_stream_advance(self.progress.as_ref().map(|control| &control.stage), InventoryStreamStage::RequestWritten); }
            tracing::debug!(success = result.is_ok(), "file transfer codec write_request finished");
            result
        })
    }

    fn write_response<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        protocol: &'b Self::Protocol,
        io: &'c mut T,
        value: Self::Response,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: futures::io::AsyncWrite + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            tracing::debug!("file transfer negotiated inbound stream; writing response");
            let result = tokio::time::timeout(P2P_REQUEST_STALL_TIMEOUT,
                request_response::Codec::write_response(&mut self.inner, protocol, io, value)).await
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?;
            tracing::debug!(success = result.is_ok(), "file transfer codec write_response finished");
            result
        })
    }
}


#[derive(Debug, Clone, Serialize, Deserialize)]
struct SeedInventoryResponse {
    offers: Vec<FileOffer>,
    next_cursor: Option<u32>,
    error: Option<String>,
}

// A separate, provider-initiated protocol allows recovery even when the
// consumer's pull handler cannot open a substream. Only completed, room-bound
// snapshots become visible. No messages or keys are broadcast through Matrix.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct InventoryPushPage {
    room_id: String,
    snapshot_id: uuid::Uuid,
    revision: u64,
    cursor: u32,
    next_cursor: Option<u32>,
    offers: Vec<FileOffer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InventoryPushAck {
    snapshot_id: uuid::Uuid,
    cursor: u32,
    accepted: bool,
}

struct InventoryPushIncoming {
    snapshot_id: uuid::Uuid,
    revision: u64,
    expected_cursor: u32,
    connection: ConnectionId,
    offers: HashMap<String, FileOffer>,
    updated: Instant,
}

struct InventoryPushOutgoing {
    peer: libp2p::PeerId,
    connection: ConnectionId,
    snapshot_id: uuid::Uuid,
    revision: u64,
    cursor: u32,
    next_cursor: Option<u32>,
    started: Instant,
}

fn stage_inventory_push(
    incoming: &mut HashMap<libp2p::PeerId, InventoryPushIncoming>,
    peer: libp2p::PeerId, connection: ConnectionId, page: InventoryPushPage, local_peer: &str, now: Instant,
) -> Result<Option<HashMap<String, FileOffer>>> {
    let count = u32::try_from(page.offers.len())?;
    if page.offers.len() > SEED_INVENTORY_PAGE_SIZE
        || page.cursor as usize > INVENTORY_PUSH_MAX_OFFERS
        || page.cursor as usize + page.offers.len() > INVENTORY_PUSH_MAX_OFFERS
        || page.next_cursor.is_some_and(|next| count == 0 || next != page.cursor.saturating_add(count)) {
        bail!("invalid inventory push page bounds");
    }
    // Validate all offers before mutating the staging snapshot.
    if page.offers.iter().any(|offer| transfer::validate_file_offer(offer).is_err()
        || !pqc::offer_has_recipient(offer, local_peer).unwrap_or(false)) {
        bail!("invalid inventory push offer or recipient");
    }
    if page.cursor == 0 {
        if incoming.len() >= INVENTORY_PUSH_MAX_SESSIONS && !incoming.contains_key(&peer) {
            bail!("inventory push staging capacity exhausted");
        }
        incoming.insert(peer, InventoryPushIncoming {
            snapshot_id: page.snapshot_id, revision: page.revision, expected_cursor: 0, connection,
            offers: HashMap::new(), updated: now,
        });
    }
    let Some(state) = incoming.get_mut(&peer) else { bail!("inventory push has no starting page"); };
    if state.snapshot_id != page.snapshot_id || state.revision != page.revision || state.expected_cursor != page.cursor || state.connection != connection {
        bail!("inventory push snapshot or cursor mismatch");
    }
    for offer in page.offers {
        state.offers.insert(offer.transfer_id.clone(), offer);
    }
    state.updated = now;
    if let Some(next) = page.next_cursor {
        state.expected_cursor = next;
        Ok(None)
    } else {
        Ok(incoming.remove(&peer).map(|state| state.offers))
    }
}

fn send_inventory_push_page(
    swarm: &mut libp2p::Swarm<Behaviour>, files: &HashMap<String, SharedFile>,
    room_id: &str, mut state: InventoryPushOutgoing,
) -> Option<(request_response::OutboundRequestId, InventoryPushOutgoing)> {
    let recipient = state.peer.to_string();
    let offers: Vec<_> = live_seed_offers(files).into_iter()
        .filter_map(|offer| pqc::filter_offer_for_recipient(&offer, &recipient).ok().flatten()).collect();
    // Never publish a silently truncated snapshot as complete.
    if offers.len() > INVENTORY_PUSH_MAX_OFFERS {
        tracing::warn!(peer = %state.peer, offers = offers.len(), "inventory push snapshot exceeds bounded capacity; retaining pull protocol");
        return None;
    }
    let (start, end, next_cursor) = seed_inventory_page_bounds(offers.len(), state.cursor);
    state.next_cursor = next_cursor;
    state.started = Instant::now();
    let id = swarm.behaviour_mut().inventory_push.send_request_on_connection(&state.peer, state.connection,
        InventoryPushPage { room_id: room_id.to_owned(), snapshot_id: state.snapshot_id,
            revision: state.revision, cursor: state.cursor, next_cursor, offers: offers[start..end].to_vec() })?;
    Some((id, state))
}

/// A file currently registered in another authorized room peer's live seed set.
#[derive(Debug, Clone)]
pub struct RoomSeededFile {
    pub offer: FileOffer,
    pub provider_peer_ids: Vec<String>,
}

impl RoomSeededFile {
    /// Include a matching registered local seed in the displayed total. Keep
    /// the remote inventory itself usable as a list of download candidates.
    pub fn display_providers(&self, handle: Option<&DhtHandle>) -> Vec<String> {
        let mut providers = self.provider_peer_ids.clone();
        if let Some(handle) = handle
            && handle.seeded_files.borrow().get(&self.offer.transfer_id).is_some_and(|seed|
                seed.sha256 == self.offer.sha256 && seed.protocol_version == self.offer.protocol_version)
            && !providers.iter().any(|peer| peer == handle.local_peer_id())
        {
            providers.push(handle.local_peer_id().to_owned());
        }
        providers
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRecipientProgress {
    pub transfer_id: String,
    pub filename: String,
    pub recipient_peer_id: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub complete: bool,
}

fn record_remote_recipient(state: &watch::Sender<Vec<RemoteRecipientProgress>>, update: RemoteRecipientProgress) {
    state.send_modify(|recent| {
        recent.retain(|item| item.transfer_id != update.transfer_id || item.recipient_peer_id != update.recipient_peer_id);
        if recent.len() >= 200 { recent.remove(0); }
        recent.push(update);
    });
}

#[cfg(test)]
#[test]
fn lagging_recipient_watch_retains_terminal_updates() {
    let (state, mut reader) = watch::channel(Vec::new());
    let mut update = RemoteRecipientProgress {
        transfer_id: "a".into(), filename: "a".into(), recipient_peer_id: "peer".into(),
        completed_bytes: 0, total_bytes: 1000, complete: false,
    };
    for bytes in 0..=1000 {
        update.completed_bytes = bytes;
        update.complete = bytes == 1000;
        record_remote_recipient(&state, update.clone());
    }
    let mut other = update.clone();
    other.recipient_peer_id = "other".into();
    record_remote_recipient(&state, other.clone());
    assert_eq!(*reader.borrow_and_update(), vec![update, other]);
}

// Enforce route policy before any application protocol handler can use a
// connection, including autonomous Kademlia, request-response and DCUtR dials.
#[derive(Debug)]
struct RoutePolicyDenied;
impl std::fmt::Display for RoutePolicyDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("connection denied by relay route policy")
    }
}
impl std::error::Error for RoutePolicyDenied {}

#[derive(Debug, Default)]
struct RouteFailure {
    failures: u32,
    retry_at: Option<Instant>,
}

#[derive(Debug, Default)]
struct RelayRoutePolicy {
    // Mobile workers never inherit a process-global desktop setting.
    mobile_relay_only: Option<bool>,
    direct_control_peers: HashSet<libp2p::PeerId>,
    pins: HashMap<libp2p::PeerId, Vec<Multiaddr>>,
    pending: HashMap<ConnectionId, libp2p::PeerId>,
    required: HashSet<libp2p::PeerId>,
    last_priority_attempt: HashMap<libp2p::PeerId, Instant>,
    route_failures: HashMap<(libp2p::PeerId, Multiaddr), RouteFailure>,
    failed_content_providers: HashMap<FailedProviderKey, Instant>,
    #[cfg(feature = "swarm-stress")]
    denied_pending: HashMap<libp2p::PeerId, usize>,
    #[cfg(feature = "swarm-stress")]
    denied_established: HashMap<libp2p::PeerId, usize>,
    #[cfg(feature = "swarm-stress")]
    last_dial_error: HashMap<libp2p::PeerId, String>,
    #[cfg(feature = "swarm-stress")]
    priority_dials: HashMap<libp2p::PeerId, u64>,
}

fn normalized_peer_route(address: &Multiaddr, peer: libp2p::PeerId) -> Multiaddr {
    let mut address = address.clone();
    if address.iter().last() == Some(Protocol::P2p(peer)) { address.pop(); }
    address
}

impl RelayRoutePolicy {
    fn relay_only(&self) -> bool {
        self.mobile_relay_only.unwrap_or_else(crate::config::relay_only_mode_enabled)
    }

    fn pending_for(&self, peer: &libp2p::PeerId) -> bool {
        self.pending.values().any(|owner| owner == peer)
    }
    fn strict(&self, peer: &libp2p::PeerId, relay_only: bool) -> bool {
        self.pins.contains_key(peer) || (relay_only && !self.direct_control_peers.contains(peer))
    }
    fn allows_dial(&self, peer: libp2p::PeerId, addresses: &[Multiaddr], relay_only: bool) -> bool {
        if let Some(pin) = self.pins.get(&peer) {
            return !addresses.is_empty() && !pin.is_empty()
                && addresses.iter().all(|address| pin.contains(&normalized_peer_route(address, peer)));
        }
        !self.strict(&peer, relay_only)
            || (!addresses.is_empty() && addresses.iter().all(is_relay_circuit_address))
    }
    fn allows_endpoint(&self, peer: libp2p::PeerId, address: &Multiaddr, relay_only: bool) -> bool {
        if let Some(pin) = self.pins.get(&peer) {
            return is_relay_circuit_address(address)
                && (pin.is_empty() || relay_peer_from_multiaddr(address).is_some_and(|relay|
                    pin.iter().any(|allowed| relay_peer_from_multiaddr(allowed) == Some(relay))));
        }
        !self.strict(&peer, relay_only) || is_relay_circuit_address(address)
    }
    fn available_routes(&self, peer: libp2p::PeerId, routes: &[Multiaddr], now: Instant) -> Vec<Multiaddr> {
        let mut ready: Vec<_> = routes.iter().filter(|address| is_relay_circuit_address(address)
            && self.route_failures.get(&(peer, normalized_peer_route(address, peer)))
                .is_none_or(|state| state.retry_at.is_none_or(|until| now >= until)))
            .cloned().collect();
        ready.sort_by_key(|address| self.route_failures.get(&(peer, normalized_peer_route(address, peer)))
            .map_or(0, |state| state.failures));
        ready
    }
    fn record_route_failure(&mut self, peer: libp2p::PeerId, address: &Multiaddr, now: Instant) {
        if !is_relay_circuit_address(address) { return; }
        let state = self.route_failures.entry((peer, normalized_peer_route(address, peer))).or_default();
        state.failures = state.failures.saturating_add(1);
        state.retry_at = Some(now + Duration::from_secs(1_u64 << state.failures.min(3)));
    }
    fn clear_route_failure(&mut self, peer: libp2p::PeerId, address: &Multiaddr) {
        self.route_failures.remove(&(peer, normalized_peer_route(address, peer)));
    }
    fn admit_endpoint(&mut self, connection_id: ConnectionId, peer: libp2p::PeerId, route: &Multiaddr)
        -> std::result::Result<libp2p::swarm::dummy::ConnectionHandler, libp2p::swarm::ConnectionDenied> {
        if !self.allows_endpoint(peer, route, self.relay_only()) {
            #[cfg(feature = "swarm-stress")]
            if self.pins.contains_key(&peer) {
                let count = self.denied_established.entry(peer).or_default();
                *count = count.saturating_add(1);
            }
            tracing::debug!(%peer, %connection_id, %route, "denied negotiated connection outside relay route policy");
            return Err(libp2p::swarm::ConnectionDenied::new(RoutePolicyDenied));
        }
        Ok(libp2p::swarm::dummy::ConnectionHandler)
    }
}

impl NetworkBehaviour for RelayRoutePolicy {
    type ConnectionHandler = libp2p::swarm::dummy::ConnectionHandler;
    type ToSwarm = std::convert::Infallible;

    fn handle_pending_outbound_connection(
        &mut self, connection_id: ConnectionId, maybe_peer: Option<libp2p::PeerId>,
        addresses: &[Multiaddr], _: libp2p::core::Endpoint,
    ) -> std::result::Result<Vec<Multiaddr>, libp2p::swarm::ConnectionDenied> {
        if let Some(peer) = maybe_peer {
            if !self.allows_dial(peer, addresses, self.relay_only()) {
                if self.pins.get(&peer).is_none_or(|pin| !pin.is_empty()) {
                    self.required.insert(peer);
                }
                #[cfg(feature = "swarm-stress")]
                if self.pins.contains_key(&peer) {
                    let count = self.denied_pending.entry(peer).or_default();
                    *count = count.saturating_add(1);
                }
                tracing::debug!(%peer, %connection_id, ?addresses, "suppressed outbound dial outside relay route policy");
                return Err(libp2p::swarm::ConnectionDenied::new(RoutePolicyDenied));
            }
            self.pending.insert(connection_id, peer);
        }
        Ok(Vec::new())
    }

    fn handle_established_inbound_connection(
        &mut self, connection_id: ConnectionId, peer: libp2p::PeerId,
        local_addr: &Multiaddr, remote_addr: &Multiaddr,
    ) -> std::result::Result<Self::ConnectionHandler, libp2p::swarm::ConnectionDenied> {
        let route = if is_relay_circuit_address(remote_addr) { remote_addr } else { local_addr };
        self.admit_endpoint(connection_id, peer, route)
    }

    fn handle_established_outbound_connection(
        &mut self, connection_id: ConnectionId, peer: libp2p::PeerId, address: &Multiaddr,
        _: libp2p::core::Endpoint, _: libp2p::core::transport::PortUse,
    ) -> std::result::Result<Self::ConnectionHandler, libp2p::swarm::ConnectionDenied> {
        self.admit_endpoint(connection_id, peer, address)
    }

    fn on_swarm_event(&mut self, event: libp2p::swarm::behaviour::FromSwarm<'_>) {
        use libp2p::swarm::behaviour::FromSwarm;
        match event {
            FromSwarm::ConnectionEstablished(event) => {
                self.pending.remove(&event.connection_id);
                self.clear_route_failure(event.peer_id, event.endpoint.get_remote_address());
            }
            FromSwarm::DialFailure(event) => {
                self.pending.remove(&event.connection_id);
                if let (Some(peer), libp2p::swarm::DialError::Transport(errors)) = (event.peer_id, event.error) {
                    for (address, _) in errors {
                        self.record_route_failure(peer, address, Instant::now());
                    }
                }
                #[cfg(feature = "swarm-stress")]
                if let Some(peer) = event.peer_id
                    && self.pins.contains_key(&peer) && !intentional_dial_rejection(event.error) {
                    self.last_dial_error.insert(peer, format!("{:?}", event.error).chars().take(2048).collect());
                }
            }
            _ => {}
        }
    }

    fn on_connection_handler_event(&mut self, _: libp2p::PeerId, _: ConnectionId, event: std::convert::Infallible) {
        match event {}
    }

    fn poll(&mut self, _: &mut std::task::Context<'_>) -> std::task::Poll<libp2p::swarm::ToSwarm<Self::ToSwarm, std::convert::Infallible>> {
        std::task::Poll::Pending
    }
}

fn intentional_dial_rejection(error: &libp2p::swarm::DialError) -> bool {
    matches!(error, libp2p::swarm::DialError::DialPeerConditionFalse(_) | libp2p::swarm::DialError::Aborted)
        || matches!(error, libp2p::swarm::DialError::Denied { cause } if cause.downcast_ref::<RoutePolicyDenied>().is_some())
}

#[allow(unreachable_code)]
#[derive(NetworkBehaviour)]
#[behaviour(to_swarm = "BehaviourEvent")]
struct Behaviour {
    // The derive invokes connection hooks in declaration order. Run both
    // gates before any protocol records the connection or assigns requests.
    // A later denial produces no ConnectionClosed event for those handlers.
    route_policy: RelayRoutePolicy,
    peer_admission: Toggle<libp2p::allow_block_list::Behaviour<libp2p::allow_block_list::AllowedPeers>>,
    // Derived behaviours are polled in declaration order. Dispatch the bounded
    // file window before discovery traffic can consume another poll.
    file_transfer: request_response::Behaviour<FileTransferCodec>,
    kademlia: kad::Behaviour<MemoryStore>,
    ping: ping::Behaviour,
    recipient_progress: request_response::json::Behaviour<RecipientProgressRequest, RecipientProgressResponse>,
    seed_inventory: request_response::Behaviour<InventoryCodec>,
    inventory_push: request_response::json::Behaviour<InventoryPushPage, InventoryPushAck>,
    relay_directory: request_response::Behaviour<HttpCodec>,
    autonat: autonat::Behaviour,
    dcutr: dcutr::Behaviour,
    identify: identify::Behaviour,
    relay_client: relay::client::Behaviour,
    relay_server: relay::Behaviour,
}

#[derive(Debug)]
enum BehaviourEvent {
    Kademlia(kad::Event),
    Ping(ping::Event),
    FileTransfer(request_response::Event<FileRequest, FileResponse>),
    RecipientProgress(request_response::Event<RecipientProgressRequest, RecipientProgressResponse>),
    SeedInventory(request_response::Event<SeedInventoryRequest, SeedInventoryResponse>),
    InventoryPush(request_response::Event<InventoryPushPage, InventoryPushAck>),
    RelayDirectory(request_response::Event<String, String>),
    Autonat(autonat::Event),
    Dcutr(dcutr::Event),
    Identify(Box<identify::Event>),
    RelayClient(relay::client::Event),
    RelayServer(relay::Event),
    #[allow(dead_code)]
    PeerAdmission(std::convert::Infallible),
}

impl From<kad::Event> for BehaviourEvent {
    fn from(event: kad::Event) -> Self {
        Self::Kademlia(event)
    }
}

impl From<ping::Event> for BehaviourEvent {
    fn from(event: ping::Event) -> Self {
        Self::Ping(event)
    }
}

impl From<request_response::Event<RecipientProgressRequest, RecipientProgressResponse>> for BehaviourEvent {
    fn from(event: request_response::Event<RecipientProgressRequest, RecipientProgressResponse>) -> Self {
        Self::RecipientProgress(event)
    }
}

impl From<request_response::Event<InventoryPushPage, InventoryPushAck>> for BehaviourEvent {
    fn from(event: request_response::Event<InventoryPushPage, InventoryPushAck>) -> Self { Self::InventoryPush(event) }
}
impl From<request_response::Event<SeedInventoryRequest, SeedInventoryResponse>> for BehaviourEvent {
    fn from(event: request_response::Event<SeedInventoryRequest, SeedInventoryResponse>) -> Self {
        Self::SeedInventory(event)
    }
}

impl From<request_response::Event<String, String>> for BehaviourEvent {
    fn from(event: request_response::Event<String, String>) -> Self {
        Self::RelayDirectory(event)
    }
}

impl From<request_response::Event<FileRequest, FileResponse>> for BehaviourEvent {
    fn from(event: request_response::Event<FileRequest, FileResponse>) -> Self {
        Self::FileTransfer(event)
    }
}

impl From<autonat::Event> for BehaviourEvent {
    fn from(event: autonat::Event) -> Self {
        Self::Autonat(event)
    }
}

impl From<dcutr::Event> for BehaviourEvent {
    fn from(event: dcutr::Event) -> Self {
        Self::Dcutr(event)
    }
}

impl From<identify::Event> for BehaviourEvent {
    fn from(event: identify::Event) -> Self {
        Self::Identify(Box::new(event))
    }
}

impl From<relay::client::Event> for BehaviourEvent {
    fn from(event: relay::client::Event) -> Self {
        Self::RelayClient(event)
    }
}

impl From<relay::Event> for BehaviourEvent {
    fn from(event: relay::Event) -> Self {
        Self::RelayServer(event)
    }
}

impl From<std::convert::Infallible> for BehaviourEvent {
    fn from(event: std::convert::Infallible) -> Self {
        match event {}
    }
}

#[derive(Clone)]
pub struct DhtHandle {
    startup: watch::Receiver<bool>,
    commands: mpsc::Sender<Command>,
    local_peer_id: String,
    relay_server_enabled: Arc<AtomicBool>,
    errors: watch::Receiver<Option<String>>,
    bootstrap_address: watch::Receiver<Option<String>>,
    discovery_routes: watch::Receiver<Option<u32>>,
    network_available: watch::Receiver<bool>,
    connected_peer_ids: watch::Receiver<HashSet<String>>,
    blocked_peer_ids: watch::Receiver<HashSet<String>>,
    peer_connection_details: watch::Receiver<HashMap<String, (bool, u64)>>,
    peer_health: watch::Receiver<HashMap<String, PeerHealth>>,
    active_room_id: watch::Receiver<Option<String>>,
    download_updates: broadcast::Sender<String>,
    transfer_updates: transfer::TransferUpdateHub,
    remote_recipient_updates: watch::Sender<Vec<RemoteRecipientProgress>>,
    seeded_files: watch::Receiver<HashMap<String, SeededFile>>,
    provider_peers: watch::Receiver<HashMap<String, Vec<String>>>,
    room_seed_inventory: watch::Receiver<Vec<RoomSeededFile>>,
    relay_directory_records: watch::Receiver<Vec<relay_directory::RelayDirectoryRecord>>,
    #[cfg(feature = "swarm-stress")]
    relay_client_reservations: watch::Receiver<usize>,
    #[cfg(feature = "swarm-stress")]
    relay_server_reservations: watch::Receiver<usize>,
    #[cfg(feature = "swarm-stress")]
    relay_server_circuits: watch::Receiver<usize>,
    #[cfg(feature = "swarm-stress")]
    worker_state_counts: watch::Receiver<StressWorkerStateCounts>,
    downloads_dir: PathBuf,
}

/// Non-sensitive metadata for one encrypted provider snapshot currently being seeded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PeerHealthStatus {
    #[default]
    Checking,
    Healthy,
    Degraded,
    Unsupported,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PeerHealth {
    pub status: PeerHealthStatus,
    pub last_rtt_ms: Option<u64>,
    pub consecutive_failures: u8,
}

/// Cheap per-worker counters exported only in the opt-in stress build.
#[cfg(feature = "swarm-stress")]
#[derive(Debug, Clone, Copy, Default)]
pub struct StressWorkerStateCounts {
    pub local_seed_records: usize,
    pub active_downloads: usize,
    pub pending_file_requests: usize,
    pub pending_offer_queries: usize,
    pub pending_discovery_queries: usize,
    pub queued_download_offers: usize,
    pub pending_room_offers: usize,
    pub pending_room_discoveries: usize,
    pub completed_transfer_receipts: usize,
    pub pending_provider_queries: usize,
    pub published_provider_records: usize,
    pub pending_relay_directory_requests: usize,
    pub directory_oldest_secs: u64,
    pub directory_overdue: usize,
    pub directory_overdue_untracked: usize,
    pub inventory_outstanding: usize,
    pub seed_jobs: usize,
    pub finalizing_downloads: usize,
    pub retry_entries: usize,
    pub pending_seed_inventory_requests: usize,
    pub fallback_sends_inflight: usize,
    pub fallback_sends_queued: usize,
    pub relay_reservation_listeners: usize,
    pub accepted_client_relay_reservations: usize,
    pub dialing_peers: usize,
    pub active_room_members: usize,
}

#[cfg(feature = "swarm-stress")]
#[derive(Debug, Clone, Copy, Default)]
pub struct StressResourceCounts {
    pub connected_peers: usize,
    pub peer_health_records: usize,
    pub healthy_peers: usize,
    pub seeded_files: usize,
    pub provider_transfer_entries: usize,
    pub room_seed_inventory_entries: usize,
    pub relay_directory_records: usize,
    pub transfer_status_rows: usize,
    pub relay_client_reservations: usize,
    pub relay_server_reservations: usize,
    pub relay_server_circuits: usize,
    pub private_worker_state: StressWorkerStateCounts,
}

#[cfg(feature = "swarm-stress")]
#[derive(Debug, Clone, Default)]
pub struct StressSeedInventoryPeerState {
    pub pending_request_cursors: Vec<u32>,
    pub outstanding_requests: Vec<String>,
    pub cooldown_remaining_ms: Option<u128>,
    pub consecutive_stalls: u8,
    pub recovery_phase: String,
    pub admission_age_ms: Option<u128>,
    pub connection_generation: u64,
    pub worker_poll_lag_ms: u128,
    pub worker_max_poll_lag_ms: u128,
    pub connection_ids: Vec<String>,
    pub inventory_route_failures: Vec<String>,
    pub healthy_inventory_connection: Option<String>,
    pub candidate_inventory_connection: Option<String>,
    pub last_push_received: Option<String>,
    pub last_push_acknowledged: Option<String>,
    pub pending_push_pages: Vec<String>,
    pub refreshing: bool,
    pub queued: bool,
    pub probing: bool,
    pub dialing: bool,
    pub last_refresh_age_ms: Option<u64>,
    pub inbound_requests_received: u64,
    pub responses_queued: u64,
    pub responses_sent: u64,
    pub response_queue_failures: u64,
    pub responses_received: u64,
    pub outbound_failures: u64,
    pub inbound_failures: u64,
    pub last_request_cursor: Option<u32>,
    pub last_response_offer_count: Option<usize>,
    pub last_failure: Option<String>,
}

#[cfg(feature = "swarm-stress")]
#[derive(Debug, Clone, Default)]
struct StressSeedInventoryPeerCounters {
    inbound_requests_received: u64,
    responses_queued: u64,
    responses_sent: u64,
    response_queue_failures: u64,
    responses_received: u64,
    outbound_failures: u64,
    inbound_failures: u64,
    last_request_cursor: Option<u32>,
    last_response_offer_count: Option<usize>,
    last_failure: Option<String>,
}

#[cfg(feature = "swarm-stress")]
#[derive(Debug, Clone, Default)]
pub struct StressPeerDialAddressState {
    pub forced: bool,
    /// Complete addresses including the destination /p2p/<peer-id> component.
    pub effective_addresses: Vec<String>,
    pub rejected_identify_addresses: usize,
    /// Direct or wrong-relay connections that completed after a forced route was installed.
    pub rejected_connection_endpoints: usize,
    /// Whether the DHT worker currently has a dial attempt outstanding for this peer.
    pub dialing: bool,
    pub pending_connection_ids: Vec<String>,
    pub mandatory_reconnect: bool,
    pub denied_pending_dials: usize,
    pub priority_dials: u64,
    pub route_backoff: Vec<String>,
    pub last_dial_error: Option<String>,
}

#[cfg(feature = "swarm-stress")]
#[derive(Debug, Clone, Default)]
pub struct StressRelayReservationState {
    pub address_known: bool,
    pub dial_pending: bool,
    pub retry_in_secs: u64,
    pub last_failure: Option<String>,
    pub request_pending: bool,
    pub accepted: bool,
    pub accepted_age_ms: Option<u128>,
}

#[cfg(feature = "swarm-stress")]
#[derive(Debug, Clone, Default)]
pub struct StressRelayCircuitState {
    pub destination_reserved: bool,
    pub active_circuits: u32,
    pub accepted: u64,
    pub denied: u64,
    pub failed: u64,
    pub closed: u64,
    pub last_outcome: Option<String>,
}

const RELAY_THROUGHPUT_MAX_AGE_SECS: u64 = 5 * 60;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RelayThroughputSample {
    bytes_per_second: u64,
    sampled_at: u64,
}

#[derive(Debug, Default)]
struct RelayLoadTracker {
    // Observed lower-bound counters from libp2p relay events. The protocol
    // does not expose aggregate forwarded-byte totals.
    reservations: HashSet<libp2p::PeerId>,
    circuits: HashMap<(libp2p::PeerId, libp2p::PeerId), u32>,
    #[cfg(feature = "swarm-stress")]
    circuit_outcomes: HashMap<(libp2p::PeerId, libp2p::PeerId), StressRelayCircuitState>,
}

impl RelayLoadTracker {
    #[cfg(feature = "swarm-stress")]
    #[allow(deprecated)]
    fn observe_circuit_outcome(&mut self, event: &relay::Event) {
        let (source, destination, outcome, detail) = match event {
            relay::Event::CircuitReqAccepted { src_peer_id, dst_peer_id } =>
                (*src_peer_id, *dst_peer_id, 0, "accepted".to_owned()),
            relay::Event::CircuitReqDenied { src_peer_id, dst_peer_id, status } =>
                (*src_peer_id, *dst_peer_id, 1, format!("denied: {status:?}")),
            relay::Event::CircuitReqDenyFailed { src_peer_id, dst_peer_id, error } =>
                (*src_peer_id, *dst_peer_id, 2, format!("deny failed: {error:?}")),
            relay::Event::CircuitReqOutboundConnectFailed { src_peer_id, dst_peer_id, error } =>
                (*src_peer_id, *dst_peer_id, 2, format!("destination connect failed: {error:?}")),
            relay::Event::CircuitReqAcceptFailed { src_peer_id, dst_peer_id, error } =>
                (*src_peer_id, *dst_peer_id, 2, format!("accept failed: {error:?}")),
            relay::Event::CircuitClosed { src_peer_id, dst_peer_id, error } =>
                (*src_peer_id, *dst_peer_id, 3, format!("closed: {error:?}")),
            _ => return,
        };
        let pair = (source, destination);
        if self.circuit_outcomes.len() >= 4096 && !self.circuit_outcomes.contains_key(&pair)
            && let Some(old) = self.circuit_outcomes.keys().next().copied() {
            self.circuit_outcomes.remove(&old);
        }
        let state = self.circuit_outcomes.entry(pair).or_default();
        match outcome {
            0 => state.accepted = state.accepted.saturating_add(1),
            1 => state.denied = state.denied.saturating_add(1),
            2 => state.failed = state.failed.saturating_add(1),
            _ => state.closed = state.closed.saturating_add(1),
        }
        state.last_outcome = Some(detail.chars().take(2048).collect());
    }

    #[cfg(feature = "swarm-stress")]
    fn circuit_state(&self, source: libp2p::PeerId, destination: libp2p::PeerId) -> StressRelayCircuitState {
        let mut state = self.circuit_outcomes.get(&(source, destination)).cloned().unwrap_or_default();
        state.destination_reserved = self.reservations.contains(&destination);
        state.active_circuits = self.circuits.get(&(source, destination)).copied().unwrap_or(0);
        state
    }

    #[allow(deprecated)]
    fn apply_event(&mut self, event: relay::Event) -> bool {
        #[cfg(feature = "swarm-stress")]
        self.observe_circuit_outcome(&event);
        match event {
            relay::Event::ReservationReqAccepted { src_peer_id, renewed: _ } => {
                self.reservations.insert(src_peer_id)
            }
            relay::Event::ReservationClosed { src_peer_id }
            | relay::Event::ReservationTimedOut { src_peer_id } => {
                self.reservations.remove(&src_peer_id)
            }
            relay::Event::CircuitReqAccepted { src_peer_id, dst_peer_id } => {
                let count = self.circuits.entry((src_peer_id, dst_peer_id)).or_default();
                *count = count.saturating_add(1);
                true
            }
            relay::Event::CircuitClosed { src_peer_id, dst_peer_id, .. } => {
                let key = (src_peer_id, dst_peer_id);
                let should_remove = match self.circuits.get_mut(&key) {
                    Some(count) if *count > 1 => {
                        *count -= 1;
                        false
                    }
                    Some(_) => true,
                    None => return false,
                };
                if should_remove {
                    self.circuits.remove(&key);
                }
                true
            }
            _ => false,
        }
    }

    fn snapshot(&self, enabled: bool) -> Option<discovery::RelayLoad> {
        if !enabled {
            return None;
        }
        const MAX_REPORTED_CAPACITY: usize = 1_000_000;
        let config = &crate::config::current().relay;
        let max_reservations = config.max_reservations.min(MAX_REPORTED_CAPACITY) as u32;
        let max_circuits = config.max_circuits.min(MAX_REPORTED_CAPACITY) as u32;
        let active_circuits = self.circuits.values().copied()
            .fold(0_u32, u32::saturating_add);
        Some(discovery::RelayLoad {
            max_reservations,
            active_reservations: (self.reservations.len() as u32).min(max_reservations),
            max_circuits,
            active_circuits: active_circuits.min(max_circuits),
            sampled_at: unix_time(),
        })
    }
}

fn record_relay_throughput(
    samples: &mut HashMap<libp2p::PeerId, RelayThroughputSample>,
    relay_peer_id: libp2p::PeerId,
    transferred_bytes: u64,
    elapsed: Duration,
    now: u64,
) {
    let elapsed_millis = elapsed.as_millis().max(1);
    let measured = (u128::from(transferred_bytes).saturating_mul(1_000) / elapsed_millis)
        .min(u128::from(u64::MAX)) as u64;
    let previous = samples.get(&relay_peer_id).copied()
        .filter(|sample| now >= sample.sampled_at
            && now.saturating_sub(sample.sampled_at) <= RELAY_THROUGHPUT_MAX_AGE_SECS);
    let bytes_per_second = previous.map_or(measured, |sample| {
        ((u128::from(sample.bytes_per_second) * 3 + u128::from(measured)) / 4)
            .min(u128::from(u64::MAX)) as u64
    });
    samples.insert(relay_peer_id, RelayThroughputSample {
        bytes_per_second,
        sampled_at: now,
    });
}

fn prune_relay_throughput_samples(
    samples: &mut HashMap<libp2p::PeerId, RelayThroughputSample>,
    active_relays: &HashMap<libp2p::PeerId, Multiaddr>,
) {
    samples.retain(|peer_id, _| active_relays.contains_key(peer_id));
}

/// Extract the relay server's Peer ID from a relayed circuit multiaddress.
fn relay_peer_from_multiaddr(address: &Multiaddr) -> Option<libp2p::PeerId> {
    let mut last_peer = None;
    for protocol in address.iter() {
        match protocol {
            Protocol::P2p(peer_id) => last_peer = Some(peer_id),
            Protocol::P2pCircuit => return last_peer,
            _ => {}
        }
    }
    None
}

fn record_ping_success(health: &mut PeerHealth, rtt: Duration) {
    health.status = PeerHealthStatus::Healthy;
    health.last_rtt_ms = Some(rtt.as_millis().min(u128::from(u64::MAX)) as u64);
    health.consecutive_failures = 0;
}

fn next_ping_failure_count(failures: &mut u8) -> bool {
    *failures = (*failures).saturating_add(1);
    *failures == MAX_REPORTED_PING_FAILURES
}

/// A missed ping is not sufficient evidence to tear down an authorized room route.
/// Request/response and transfer protocols have their own bounded failure handling;
/// closing the shared multiplexed connection here can abort otherwise active streams.
fn should_close_peer_connection_after_ping_failures(
    close_threshold_reached: bool,
    current_room_peer: bool,
) -> bool {
    close_threshold_reached && !current_room_peer
}

fn record_ping_unsupported(health: &mut PeerHealth) {
    if health.last_rtt_ms.is_none() && health.consecutive_failures == 0 {
        health.status = PeerHealthStatus::Unsupported;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeededFile {
    sha256: String,
    protocol_version: u8,
    pub transfer_id: String,
    pub filename: String,
    pub total_bytes: u64,
    /// Exact verified plaintext file, when this provider was created from a local download.
    /// None means only the encrypted serving snapshot is tracked by this process.
    pub download_path: Option<PathBuf>,
}

/// Rank relay candidates from current libp2p ping measurements. A healthy
/// path with a recent RTT is preferred; unsupported/unmeasured paths remain
/// usable as fallbacks and degraded paths are retained as a last resort.
fn clear_relay_reservations_for_peer(
    swarm: &mut libp2p::Swarm<Behaviour>,
    relay_reservation_listeners: &mut HashMap<libp2p::core::transport::ListenerId, libp2p::PeerId>,
    relay_reservations: &mut HashSet<libp2p::PeerId>,
    accepted_relay_reservations: &mut HashSet<libp2p::PeerId>,
    active_relay_peer: &mut Option<libp2p::PeerId>,
    active_relay_address: &mut Option<Multiaddr>,
    peer_id: libp2p::PeerId,
) {
    let listeners = relay_reservation_listeners.iter()
        .filter_map(|(listener_id, known_peer)| {
            (*known_peer == peer_id).then_some(*listener_id)
        })
        .collect::<Vec<_>>();
    for listener_id in listeners {
        relay_reservation_listeners.remove(&listener_id);
        let _ = swarm.remove_listener(listener_id);
    }
    relay_reservations.remove(&peer_id);
    accepted_relay_reservations.remove(&peer_id);
    if *active_relay_peer == Some(peer_id) {
        *active_relay_peer = None;
        *active_relay_address = None;
    }
}

fn relay_candidate_score(
    peer_id: &libp2p::PeerId,
    peer_health: &HashMap<String, PeerHealth>,
    relay_load_by_peer: &HashMap<libp2p::PeerId, discovery::RelayLoad>,
    relay_throughput_by_peer: &HashMap<libp2p::PeerId, RelayThroughputSample>,
    now: u64,
) -> (u8, u8, u16, Reverse<u64>, u64, String) {
    let health = peer_health.get(&peer_id.to_string());
    let quality = match health.map(|health| health.status).unwrap_or(PeerHealthStatus::Checking) {
        PeerHealthStatus::Healthy => 0,
        PeerHealthStatus::Checking => 1,
        PeerHealthStatus::Unsupported => 2,
        PeerHealthStatus::Degraded => 3,
    };
    let failures = health.map(|health| health.consecutive_failures).unwrap_or(0);
    let load_pressure = relay_load_by_peer.get(peer_id)
        .filter(|load| load.is_fresh(now))
        .map(discovery::RelayLoad::pressure_basis_points)
        .unwrap_or(5_000);
    let throughput = relay_throughput_by_peer.get(peer_id)
        .filter(|sample| now >= sample.sampled_at
            && now.saturating_sub(sample.sampled_at) <= RELAY_THROUGHPUT_MAX_AGE_SECS)
        .map(|sample| sample.bytes_per_second)
        .unwrap_or(0);
    let rtt_ms = health.and_then(|health| health.last_rtt_ms).unwrap_or(u64::MAX);
    (
        quality,
        failures,
        load_pressure,
        Reverse(throughput),
        rtt_ms,
        peer_id.to_string(),
    )
}

fn relay_can_accept_reservation(
    peer_id: &libp2p::PeerId,
    relay_load_by_peer: &HashMap<libp2p::PeerId, discovery::RelayLoad>,
    now: u64,
) -> bool {
    relay_load_by_peer.get(peer_id)
        .is_none_or(|load| load.can_accept_reservation(now))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RelayReservationRetry {
    consecutive_failures: u8,
    retry_at: u64,
    #[cfg(feature = "swarm-stress")]
    last_failure: Option<String>,
}

// Identify can return multiple valid transport addresses in any order.
// Replacing a pending or accepted listener solely because the first Identify
// address differs can abandon an in-flight HOP request and create a second
// reservation on another connection. Signed route changes and revocations
// still go through the normal authoritative announcement handling.
fn identified_relay_address(
    existing: Option<&Multiaddr>,
    identified_base: Option<Multiaddr>,
    fallback_base: Option<Multiaddr>,
    peer: libp2p::PeerId,
    reservation_active: bool,
) -> Option<Multiaddr> {
    if reservation_active && let Some(existing) = existing {
        return Some(existing.clone());
    }
    identified_base.map(|address| address.with(Protocol::P2p(peer)))
        .or_else(|| existing.cloned())
        .or_else(|| fallback_base.map(|address| address.with(Protocol::P2p(peer))))
}

// The relay transport opens its own DisconnectedAndNotDialing dial if
// it has no direct connection. Racing a signed-room dial closes that
// listener before a reservation was ever requested from the relay.
fn relay_dial_ready(policy: &RelayRoutePolicy, peer: &libp2p::PeerId, connected: bool) -> bool {
    connected || !policy.pending_for(peer)
}

fn request_relay_listener(
    swarm: &mut libp2p::Swarm<Behaviour>,
    peer: libp2p::PeerId,
    address: &Multiaddr,
    loads: &HashMap<libp2p::PeerId, discovery::RelayLoad>,
    backoff: &HashMap<libp2p::PeerId, RelayReservationRetry>,
    reservations: &mut HashSet<libp2p::PeerId>,
    listeners: &mut HashMap<libp2p::core::transport::ListenerId, libp2p::PeerId>,
) {
    let now = unix_time();
    if reservations.contains(&peer)
        || reservations.len() >= relay_client_reservation_limit()
        || !relay_can_accept_reservation(&peer, loads, now)
        || !relay_reservation_retry_allowed(&peer, backoff, now)
        || !relay_dial_ready(&swarm.behaviour().route_policy, &peer, swarm.is_connected(&peer))
    {
        return;
    }
    match swarm.listen_on(address.clone().with(Protocol::P2pCircuit)) {
        Ok(listener) => {
            reservations.insert(peer);
            listeners.insert(listener, peer);
            info!(%peer, "requesting an upstream Circuit Relay v2 reservation");
        }
        Err(error) => warn!(%peer, %error, "could not request a relay reservation"),
    }
}

fn relay_reservation_retry_allowed(
    peer_id: &libp2p::PeerId,
    backoff: &HashMap<libp2p::PeerId, RelayReservationRetry>,
    now: u64,
) -> bool {
    backoff.get(peer_id).is_none_or(|retry| now >= retry.retry_at)
}

/// Record a failed reservation listener and return the delay before this peer
/// becomes eligible again. The backoff is per Peer ID, so alternate relays can
/// still be reserved while this peer is full or temporarily unreachable.
fn record_relay_reservation_failure(
    backoff: &mut HashMap<libp2p::PeerId, RelayReservationRetry>,
    peer_id: libp2p::PeerId,
    now: u64,
) -> u64 {
    let retry = backoff.entry(peer_id).or_default();
    retry.consecutive_failures = retry.consecutive_failures.saturating_add(1).min(8);
    let exponent = u32::from(retry.consecutive_failures.saturating_sub(1)).min(5);
    let delay = RELAY_RESERVATION_RETRY_BASE_SECS
        .saturating_mul(1_u64 << exponent)
        .min(RELAY_RESERVATION_RETRY_MAX_SECS);
    retry.retry_at = now.saturating_add(delay);
    delay
}

fn identify_protocols_support_relay(protocols: &[StreamProtocol]) -> bool {
    protocols.contains(&relay::HOP_PROTOCOL_NAME)
}

// A relay candidate must both speak the HOP protocol and have opted into
// relay service in its signed Matrix announcement, unless explicitly added
// as an operator bootstrap. HOP alone is not a reservation guarantee.
fn identified_peer_is_relay_candidate(
    protocols: &[StreamProtocol],
    signed_relay_capability: bool,
    explicit_bootstrap: bool,
) -> bool {
    identify_protocols_support_relay(protocols)
        && (signed_relay_capability || explicit_bootstrap)
}

/// Select an ordered primary and standby set. Current health remains the first
/// gate; fresh capacity pressure and locally observed path throughput then
/// improve the choice. Missing/stale telemetry is neutral and never excludes
/// a route. Peer ID is the stable final tie-breaker.
fn select_relay_routes(
    accepted: &HashSet<libp2p::PeerId>,
    relay_addresses: &HashMap<libp2p::PeerId, Multiaddr>,
    peer_health: &HashMap<String, PeerHealth>,
    relay_load_by_peer: &HashMap<libp2p::PeerId, discovery::RelayLoad>,
    relay_throughput_by_peer: &HashMap<libp2p::PeerId, RelayThroughputSample>,
    now: u64,
    limit: usize,
) -> Vec<(libp2p::PeerId, Multiaddr)> {
    let mut routes = accepted.iter()
        .filter_map(|peer_id| relay_addresses.get(peer_id)
            .map(|address| (*peer_id, address.clone())))
        .collect::<Vec<_>>();
    routes.sort_by_key(|(peer_id, _)| relay_candidate_score(
        peer_id, peer_health, relay_load_by_peer, relay_throughput_by_peer, now,
    ));
    routes.truncate(limit);
    routes
}

/// Circuit Relay v2 requires the relay Peer ID before /p2p-circuit, followed
/// by the destination Peer ID.
fn relay_circuit_address(relay_base: &Multiaddr, local_peer_id: libp2p::PeerId) -> Multiaddr {
    let mut address = relay_base.clone();
    address.push(Protocol::P2pCircuit);
    address.push(Protocol::P2p(local_peer_id));
    address
}

fn relay_circuit_addresses(
    routes: &[(libp2p::PeerId, Multiaddr)],
    local_peer_id: libp2p::PeerId,
) -> Vec<Multiaddr> {
    routes.iter()
        .map(|(_, relay_base)| relay_circuit_address(relay_base, local_peer_id))
        .collect()
}

/// Keep the last AutoNAT-confirmed direct address ahead of relay routes during
/// a short NAT-status transition grace period. A stale address is never kept
/// indefinitely, and relay circuits remain available as alternate routes.
fn announcement_addresses_with_direct_fallback(
    circuit_addresses: &[Multiaddr],
    candidates: &[String],
    direct_fallback: Option<&(String, u64)>,
    now: u64,
) -> Vec<String> {
    let mut addresses = Vec::with_capacity(circuit_addresses.len() + 1);
    if let Some((direct_address, expires_at)) = direct_fallback
        && now < *expires_at
    {
        addresses.push(direct_address.clone());
    }
    if addresses.is_empty() {
        addresses.extend_from_slice(candidates);
    }
    addresses.extend(circuit_addresses.iter().map(ToString::to_string));
    addresses.truncate(16); // signed discovery v1 address limit
    addresses
}

use crate::discovery::announcement_revision;

/// Order room peers by the oldest synchronization timestamp first.
/// Peers without a timestamp are preferred; Peer ID is a stable tie-breaker.
fn order_peers_by_oldest_activity(
    peers: impl IntoIterator<Item = libp2p::PeerId>,
    last_activity: &HashMap<libp2p::PeerId, Instant>,
) -> Vec<libp2p::PeerId> {
    let mut ordered = peers.into_iter().collect::<Vec<_>>();
    ordered.sort_by(|left, right| {
        match (last_activity.get(left), last_activity.get(right)) {
            (None, None) => left.cmp(right),
            (None, Some(_)) => std::cmp::Ordering::Less,
            (Some(_), None) => std::cmp::Ordering::Greater,
            (Some(left_at), Some(right_at)) => left_at.cmp(right_at).then_with(|| left.cmp(right)),
        }
    });
    ordered
}

struct PendingDirectoryPage {
    peer: libp2p::PeerId,
    #[cfg(feature = "swarm-stress")]
    started: Instant,
}

impl PendingDirectoryPage {
    fn new(peer: libp2p::PeerId) -> Self {
        Self {
            peer,
            #[cfg(feature = "swarm-stress")]
            started: Instant::now(),
        }
    }
}

fn request_relay_directory_sync(
    swarm: &mut libp2p::Swarm<Behaviour>,
    peer: libp2p::PeerId,
    pending: &mut HashMap<request_response::OutboundRequestId, PendingDirectoryPage>,
    last_sync: &mut HashMap<libp2p::PeerId, Instant>,
) {
    if pending.len() >= crate::config::current().network.max_pending_relay_directory_requests
        || pending.values().any(|candidate| candidate.peer == peer)
        || last_sync.get(&peer).is_some_and(|last| last.elapsed()
            < Duration::from_secs(crate::config::current().network.relay_directory_sync_interval_secs))
    {
        return;
    }
    let request = relay_directory::build_http_request(
        "GET",
        &format!("/v1/relay-directory?cursor=0&tombstone_cursor=0&limit={}", relay_directory::MAX_DIRECTORY_PAGE_SIZE),
        "",
    );
    let request_id = swarm.behaviour_mut().relay_directory.send_request(&peer, request);
    pending.insert(request_id, PendingDirectoryPage::new(peer));
    last_sync.insert(peer, Instant::now());
}

fn relay_client_reservation_limit() -> usize {
    crate::config::current().relay.max_client_reservations
}

fn relay_announcement_limit() -> usize {
    crate::config::current().relay.max_announced_relays
}

impl fmt::Debug for DhtHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DhtHandle").finish_non_exhaustive()
    }
}

#[derive(Debug)]
enum Command {
    ProvideFile {
        ciphertext_sha256: String,
        offer: FileOffer,
        path: PathBuf,
        download_path: Option<PathBuf>,
        completed: oneshot::Sender<Result<()>>,
    },
    ProviderRegistered {
        offer: FileOffer, path: PathBuf, download_path: Option<PathBuf>,
        result: Result<()>, completed: oneshot::Sender<Result<()>>,
    },
    ProviderUnregistered {
        transfer_id: String, result: Result<Option<(FileOffer, PathBuf)>>, completed: oneshot::Sender<Result<bool>>,
    },
    StopSeeding { transfer_id: String, completed: oneshot::Sender<Result<bool>> },
    CompletedDownloadSeedingFinished { transfer_id: String, success: bool },
    DiscoverProviders { offer: FileOffer },
    RefreshRoomSeedInventory,
    #[cfg(feature = "swarm-stress")]
    RefreshRoomSeedInventoryFromPeer {
        peer_id: libp2p::PeerId,
        completed: oneshot::Sender<Result<()>>,
    },
    #[cfg(feature = "swarm-stress")]
    StressSeedInventoryPeerState {
        peer_id: libp2p::PeerId,
        completed: oneshot::Sender<StressSeedInventoryPeerState>,
    },
    #[cfg(feature = "swarm-stress")]
    StressSuppressInventoryPull {
        peer_id: libp2p::PeerId,
        completed: oneshot::Sender<()>,
    },
    #[cfg(feature = "swarm-stress")]
    StressHoldCancellationRequests {
        target: Option<(String, libp2p::PeerId)>,
        completed: oneshot::Sender<()>,
    },
    #[cfg(feature = "swarm-stress")]
    StressCancellationCheckpoint {
        transfer_id: String,
        completed: oneshot::Sender<Option<(u64, usize)>>,
    },
    #[cfg(feature = "swarm-stress")]
    StressProviderLifecycleState {
        digest: String,
        protocol_version: u8,
        transfer_id: String,
        completed: oneshot::Sender<StressProviderLifecycleState>,
    },
    #[cfg(feature = "swarm-stress")]
    StressSetPeerDialAddresses {
        peer_id: libp2p::PeerId,
        addresses: Option<Vec<Multiaddr>>,
        completed: oneshot::Sender<Result<()>>,
    },
    #[cfg(feature = "swarm-stress")]
    StressPeerDialAddressState {
        peer_id: libp2p::PeerId,
        completed: oneshot::Sender<StressPeerDialAddressState>,
    },
    #[cfg(feature = "swarm-stress")]
    StressListenerReady { address: Multiaddr, completed: oneshot::Sender<bool> },
    #[cfg(feature = "swarm-stress")]
    StressRelayReservationState {
        relay_peer_id: libp2p::PeerId,
        completed: oneshot::Sender<StressRelayReservationState>,
    },
    #[cfg(feature = "swarm-stress")]
    StressRelayCircuitState {
        source: libp2p::PeerId,
        destination: libp2p::PeerId,
        completed: oneshot::Sender<StressRelayCircuitState>,
    },
    RoomOffer(crate::matrix::RoomFileOffer),
    DownloadOffer { offer: FileOffer, attempt: u8, manual: bool, room_hint: Option<RoomSeedHint> },
    DispatchDownloadRetry { transfer_id: String, due: Instant },
    DownloadOfferFromRoomPeers {
        offer: FileOffer,
        room_id: String,
        provider_peer_ids: Vec<String>,
        completed: oneshot::Sender<Result<()>>,
    },
    CancelDownload { transfer_id: String, completed: oneshot::Sender<Result<bool>> },
    AddBootstrap(String),
    AddCachedBootstrap(String),
    SetMobileRelayServer { enabled: bool, completed: oneshot::Sender<Result<()>> },
    SetRelayOnlyMode { enabled: bool, completed: oneshot::Sender<Result<()>> },
    RoomPeerUpdate(discovery::RoomPeerUpdate),
    SetPeerBlocked { peer_id: String, blocked: bool, completed: oneshot::Sender<Result<()>> },
    #[cfg(feature = "swarm-stress")]
    StressDisconnectPeer { peer_id: String, completed: oneshot::Sender<Result<()>> },
    #[cfg(feature = "swarm-stress")]
    StressPeerTrustLevel {
        peer_id: String,
        completed: oneshot::Sender<Result<Option<crate::peer_manager::TrustLevel>>>,
    },
    RequestMatrixFallback { offer: FileOffer },
    MatrixTransferUpdate(transfer::TransferProgress),
    FallbackRequested { transfer_id: String, sender: String, room_id: String },
    FallbackCompleted { transfer_id: String, sender: String, room_id: String },
    FallbackRetryReady { transfer_id: String, sender: String, room_id: String },
    FallbackAcknowledgementSent { transfer_id: String, success: bool },
    RetryFallbackAcknowledgement { transfer_id: String },
    FallbackSendFinished { transfer_id: String, sender: String, room_id: String, success: bool },
    AttachMatrix {
        matrix: MatrixController,
        completed: oneshot::Sender<Result<()>>,
    },
    DetachMatrix {
        completed: oneshot::Sender<Result<()>>,
    },
    AnnouncePeer { completed: oneshot::Sender<Result<()>> },
    Shutdown { completed: oneshot::Sender<()> },
}

impl DhtHandle {
    pub(crate) fn last_discovery_route_count(&self) -> Option<u32> {
        *self.discovery_routes.borrow()
    }

    /// Both mandatory IPv4 transports must bind before the service reports startup.
    pub(crate) async fn wait_for_startup(&self) -> Result<()> {
        let mut startup = self.startup.clone();
        if startup.wait_for(|ready| *ready).await.is_err() {
            let mut errors = self.errors.clone();
            let cause = errors.wait_for(Option::is_some).await.ok()
                .and_then(|value| value.clone())
                .unwrap_or_else(|| "worker exited before startup".to_owned());
            bail!("{cause}");
        }
        Ok(())
    }

    pub(crate) fn worker_stopped(&self) -> bool {
        self.commands.is_closed()
    }

    pub fn subscribe_errors(&self) -> watch::Receiver<Option<String>> {
        self.errors.clone()
    }

    pub fn subscribe_bootstrap_address(&self) -> watch::Receiver<Option<String>> {
        self.bootstrap_address.clone()
    }

    pub fn is_relay_server_enabled(&self) -> bool {
        self.relay_server_enabled.load(Ordering::Acquire)
    }

    /// Apply a signed synthetic selected-room snapshot for the opt-in stress
    /// harness. This uses the same RoomPeerUpdate path as Matrix sync, but does
    /// not contact a homeserver or claim to simulate E2EE room history.
    #[cfg(feature = "swarm-stress")]
    pub async fn stress_apply_room_snapshot(
        &self,
        room_id: String,
        announcements: Vec<discovery::VerifiedAnnouncement>,
    ) -> Result<()> {
        let (completed, acknowledged) = oneshot::channel();
        self.commands.send(Command::RoomPeerUpdate(discovery::RoomPeerUpdate::Snapshot {
            room_id,
            announcements,
            completed,
        })).await.context("DHT worker is not running while applying stress room snapshot")?;
        acknowledged.await.context("DHT worker stopped before applying stress room snapshot")?;
        Ok(())
    }

    #[cfg(feature = "swarm-stress")]
    pub async fn stress_listener_ready(&self, advertised: &str) -> Result<bool> {
        let mut address: Multiaddr = advertised.parse().context("invalid stress listener address")?;
        if !matches!(address.pop(), Some(Protocol::P2p(_))) {
            bail!("stress announcement is missing the listener peer ID");
        }
        let (completed, reply) = oneshot::channel();
        self.commands.send(Command::StressListenerReady { address, completed }).await
            .context("DHT worker stopped before the listener readiness check")?;
        reply.await.context("DHT worker stopped during the listener readiness check")
    }

    /// A command receiver can close before the worker publishes its terminal error.
    #[cfg(feature = "swarm-stress")]
    pub async fn stress_exit_reason(&self) -> String {
        if !self.commands.is_closed() {
            return "worker command channel still open".to_owned();
        }
        let mut errors = self.errors.clone();
        match tokio::time::timeout(Duration::from_secs(2), errors.wait_for(Option::is_some)).await {
            Ok(Ok(reason)) => reason.as_deref().unwrap_or_default().to_owned(),
            Ok(Err(_)) => "worker exited without publishing an error".to_owned(),
            Err(_) => "worker closed its command channel before reporting an exit reason".to_owned(),
        }
    }

    /// Stable libp2p identity for this worker.
    pub fn local_peer_id(&self) -> &str {
        &self.local_peer_id
    }

    /// Exact directory where verified plaintext downloads are installed.
    pub fn downloads_dir(&self) -> &Path {
        &self.downloads_dir
    }

    pub fn blocked_peer_ids(&self) -> HashSet<String> { self.blocked_peer_ids.borrow().clone() }
    pub fn peer_connection_details(&self) -> HashMap<String, (bool, u64)> {
        self.peer_connection_details.borrow().clone()
    }

    pub fn peer_health(&self) -> HashMap<String, PeerHealth> {
        self.peer_health.borrow().clone()
    }

    /// Last selected room with locally cached, previously verified peer identities.
    /// Offline mode can reuse this membership beyond the original signed lease;
    /// the stored signed expiry is not modified and Matrix reconnect reconciles it.
    pub fn active_room_id(&self) -> Option<String> {
        self.active_room_id.borrow().clone()
    }

    pub fn subscribe_download_updates(&self) -> broadcast::Receiver<String> {
        self.download_updates.subscribe()
    }

    pub fn subscribe_remote_recipient_progress(&self) -> watch::Receiver<Vec<RemoteRecipientProgress>> {
        self.remote_recipient_updates.subscribe()
    }

    pub fn subscribe_transfer_updates(
        &self,
    ) -> broadcast::Receiver<transfer::TransferProgress> {
        self.transfer_updates.subscribe()
    }

    pub(crate) fn network_counts(&self) -> (usize, usize) {
        (self.connected_peer_ids.borrow().len(), self.room_seed_inventory.borrow().len())
    }

    pub(crate) fn local_transfer_page(&self, after: &str) -> Vec<crate::LocalTransfer> {
        let updates = self.transfer_updates.snapshot();
        let seeds = self.seeded_files.borrow();
        crate::network::local_page(
            after,
            updates.iter().map(|(_, row)| row),
            seeds.keys().map(String::as_str),
        )
    }

    pub(crate) fn is_seeding(&self, id: &str) -> bool {
        self.seeded_files.borrow().contains_key(id)
    }

    pub(crate) fn download_progress(&self, id: &str) -> Option<transfer::TransferProgress> {
        self.transfer_updates.incoming_for(id)
    }

    pub fn transfer_status_snapshot(&self) -> Vec<(std::time::Instant, transfer::TransferProgress)> {
        self.transfer_updates.snapshot()
    }

    /// Allocation-light process-stress counters. These read watch collection
    /// lengths directly and never clone/sort the underlying snapshots.
    #[cfg(feature = "swarm-stress")]
    pub fn stress_resource_counts(&self) -> StressResourceCounts {
        StressResourceCounts {
            connected_peers: self.connected_peer_ids.borrow().len(),
            peer_health_records: self.peer_health.borrow().len(),
            healthy_peers: self.peer_health.borrow().values()
                .filter(|health| health.status == PeerHealthStatus::Healthy).count(),
            seeded_files: self.seeded_files.borrow().len(),
            provider_transfer_entries: self.provider_peers.borrow().len(),
            room_seed_inventory_entries: self.room_seed_inventory.borrow().len(),
            relay_directory_records: self.relay_directory_records.borrow().len(),
            transfer_status_rows: self.transfer_updates.retained_len(),
            relay_client_reservations: *self.relay_client_reservations.borrow(),
            relay_server_reservations: *self.relay_server_reservations.borrow(),
            relay_server_circuits: *self.relay_server_circuits.borrow(),
            private_worker_state: *self.worker_state_counts.borrow(),
        }
    }

    #[cfg(feature = "swarm-stress")]
    pub fn stress_transfer_phase(&self, transfer_id: &str) -> Option<transfer::TransferPhase> {
        self.transfer_updates.latest_for(transfer_id).map(|progress| progress.phase)
    }

    /// Latest complete progress record for stress failure diagnosis. This reads
    /// one transfer row only; it does not clone the worker's full status snapshot.
    #[cfg(feature = "swarm-stress")]
    pub fn stress_transfer_progress(&self, transfer_id: &str) -> Option<transfer::TransferProgress> {
        self.transfer_updates.latest_for(transfer_id)
    }

    #[cfg(feature = "swarm-stress")]
    pub fn stress_provider_transfer_present(&self, transfer_id: &str) -> bool {
        self.provider_peers.borrow().contains_key(transfer_id)
    }

    /// Return the currently registered local seeds, without exposing their
    /// encryption keys, capabilities, or on-disk snapshot paths.
    pub fn seeded_files(&self) -> Vec<SeededFile> {
        let mut files = self.seeded_files.borrow().values().cloned().collect::<Vec<_>>();
        files.sort_by(|left, right| left.filename.cmp(&right.filename)
            .then_with(|| left.transfer_id.cmp(&right.transfer_id)));
        files
    }

    /// Latest room-authorized Kademlia provider IDs for each advertised file.
    /// Provider records do not guarantee that every peer is currently reachable.
    pub fn provider_peers(&self) -> HashMap<String, Vec<String>> {
        self.provider_peers.borrow().clone()
    }

    /// Current live seed inventory reported directly by authorized room peers over libp2p.
    pub fn room_seed_inventory(&self) -> Vec<RoomSeededFile> {
        self.room_seed_inventory.borrow().clone()
    }

    /// Return the current set of verified, live relay announcements learned
    /// from the selected room and its authenticated P2P directory exchanges.
    pub fn relay_directory_records(&self) -> Vec<relay_directory::RelayDirectoryRecord> {
        self.relay_directory_records.borrow().clone()
    }

    /// Ask currently connected peers in the active Matrix room to refresh their live seed catalogue.
    pub async fn refresh_room_seed_inventory(&self) -> Result<()> {
        self.commands.send(Command::RefreshRoomSeedInventory).await
            .context("DHT worker is not running while refreshing the room seed inventory")
    }

    /// Refresh the live seed catalogue from one currently authorized room peer.
    /// If it is temporarily disconnected, the bounded inventory-probe queue will
    /// dial it using its verified room announcement address.
    #[cfg(feature = "swarm-stress")]
    pub async fn refresh_room_seed_inventory_from_peer(&self, peer_id: String) -> Result<()> {
        let peer_id = peer_id.parse::<libp2p::PeerId>()
            .context("invalid Peer ID while refreshing a room seed inventory")?;
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::RefreshRoomSeedInventoryFromPeer { peer_id, completed }).await
            .context("DHT worker is not running while refreshing a room peer seed inventory")?;
        result.await.context("DHT worker stopped before scheduling a targeted room seed inventory refresh")?
    }

    #[cfg(feature = "swarm-stress")]
    pub async fn stress_provider_lifecycle_state(&self, offer: &FileOffer) -> Result<StressProviderLifecycleState> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressProviderLifecycleState {
            digest: offer.sha256.clone(), protocol_version: offer.protocol_version,
            transfer_id: offer.transfer_id.clone(), completed,
        }).await.context("DHT worker unavailable while inspecting Kademlia lifecycle")?;
        result.await.context("DHT worker stopped before returning Kademlia lifecycle")
    }

    /// Hold later inbound batches for exactly one test transfer and consumer.
    /// Clearing the target drops held response channels after cancellation.
    #[cfg(feature = "swarm-stress")]
    pub(crate) async fn stress_hold_cancellation_requests(
        &self, target: Option<(String, libp2p::PeerId)>,
    ) -> Result<()> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressHoldCancellationRequests { target, completed }).await
            .context("cancellation fixture worker unavailable")?;
        result.await.context("cancellation fixture worker stopped")
    }

    /// Read verified bytes and pending requests for this exact active download
    /// atomically on its worker, not from a periodically sampled resource count.
    #[cfg(feature = "swarm-stress")]
    pub(crate) async fn stress_cancellation_checkpoint(&self, transfer_id: &str) -> Result<Option<(u64, usize)>> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressCancellationCheckpoint {
            transfer_id: transfer_id.to_owned(), completed,
        }).await.context("cancellation checkpoint worker unavailable")?;
        result.await.context("cancellation checkpoint worker stopped")
    }

    /// Stress-only fault injection: hold future pulls before outbound negotiation.
    #[cfg(feature = "swarm-stress")]
    pub async fn stress_suppress_inventory_pull(&self, peer_id: String) -> Result<()> {
        let peer_id = peer_id.parse().context("invalid inventory fault-injection Peer ID")?;
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressSuppressInventoryPull { peer_id, completed }).await
            .context("inventory fault-injection worker unavailable")?;
        result.await.context("inventory fault-injection worker stopped")
    }

    /// Inspect the live request state for one provider without exposing offer secrets.
    #[cfg(feature = "swarm-stress")]
    pub async fn stress_seed_inventory_peer_state(&self, peer_id: String) -> Result<StressSeedInventoryPeerState> {
        let peer_id = peer_id.parse::<libp2p::PeerId>()
            .context("invalid Peer ID while inspecting room seed inventory state")?;
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressSeedInventoryPeerState { peer_id, completed }).await
            .context("DHT worker is not running while inspecting room seed inventory state")?;
        result.await.context("DHT worker stopped before returning room seed inventory state")
    }

    /// Pin one peer to an exact set of addresses for the forced-circuit fixture.
    /// An empty set suppresses outbound dialing to that peer; None restores the
    /// currently signed room-address set. This hook is stress-only and does not
    /// alter production address-selection policy.
    #[cfg(feature = "swarm-stress")]
    pub async fn stress_set_peer_dial_addresses(
        &self,
        peer_id: String,
        addresses: Option<Vec<String>>,
    ) -> Result<()> {
        let target = peer_id.parse::<libp2p::PeerId>()
            .context("invalid Peer ID while pinning a stress dial route")?;
        let parsed = addresses.map(|addresses| -> Result<Vec<Multiaddr>> {
            let mut parsed = Vec::with_capacity(addresses.len());
            for address in addresses {
                let (transport, address_peer) = split_peer_address(&address)
                    .context("forced stress route must be a full /p2p/<peer-id> multiaddress")?;
                if address_peer != target {
                    bail!("forced stress route address names peer {address_peer}, expected {target}");
                }
                if !parsed.contains(&transport) {
                    parsed.push(transport);
                }
            }
            Ok(parsed)
        }).transpose()?;
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressSetPeerDialAddresses {
            peer_id: target,
            addresses: parsed,
            completed,
        }).await.context("DHT worker is not running while pinning a stress dial route")?;
        result.await.context("DHT worker stopped before applying a stress dial route")?
    }

    /// Inspect whether this worker has an upstream reservation at one exact relay.
    #[cfg(feature = "swarm-stress")]
    pub async fn stress_relay_reservation_state(
        &self,
        relay_peer_id: String,
    ) -> Result<StressRelayReservationState> {
        let relay_peer_id = relay_peer_id.parse::<libp2p::PeerId>()
            .context("invalid relay Peer ID while inspecting a stress reservation")?;
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressRelayReservationState { relay_peer_id, completed }).await
            .context("DHT worker is not running while inspecting a stress relay reservation")?;
        result.await.context("DHT worker stopped before returning stress relay reservation state")
    }

    #[cfg(feature = "swarm-stress")]
    pub async fn stress_relay_circuit_state(&self, source: &str, destination: &str) -> Result<StressRelayCircuitState> {
        let source = source.parse().context("invalid source Peer ID")?;
        let destination = destination.parse().context("invalid destination Peer ID")?;
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressRelayCircuitState { source, destination, completed }).await
            .context("DHT worker is not running while inspecting circuit outcomes")?;
        result.await.context("DHT worker stopped before returning circuit outcomes")
    }

    /// Inspect the exact address set used by the forced-circuit stress fixture.
    #[cfg(feature = "swarm-stress")]
    pub async fn stress_peer_dial_address_state(
        &self,
        peer_id: String,
    ) -> Result<StressPeerDialAddressState> {
        let peer_id = peer_id.parse::<libp2p::PeerId>()
            .context("invalid Peer ID while inspecting a stress dial route")?;
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressPeerDialAddressState { peer_id, completed }).await
            .context("DHT worker is not running while inspecting a stress dial route")?;
        result.await.context("DHT worker stopped before returning stress dial route state")
    }

    /// Return a terminal worker error to the loopback-only stress harness.
    #[cfg(feature = "swarm-stress")]
    pub fn worker_error(&self) -> Option<String> {
        self.errors.borrow().clone()
    }

    pub fn is_connected_to_network(&self) -> bool {
        *self.network_available.borrow() || !self.connected_peer_ids.borrow().is_empty()
    }

    /// Peer IDs with an active libp2p connection, independent of Matrix presence.
    pub fn connected_peer_ids(&self) -> HashSet<String> {
        self.connected_peer_ids.borrow().clone()
    }

    pub async fn add_bootstrap_address(&self, address: String) -> Result<()> {
        split_peer_address(&address).context("bootstrap address must be a valid multiaddress ending in /p2p/<peer-id>")?;
        self.commands.send(Command::AddBootstrap(address)).await
            .context("DHT worker is not running while adding a bootstrap peer")
    }

    pub async fn set_peer_blocked(&self, peer_id: String, blocked: bool) -> Result<()> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::SetPeerBlocked { peer_id, blocked, completed }).await
            .context("DHT worker is not running while changing peer trust")?;
        result.await.context("DHT worker stopped before applying peer trust")?
    }

    pub(crate) async fn set_mobile_relay_server(&self, enabled: bool) -> Result<()> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::SetMobileRelayServer { enabled, completed }).await
            .context("DHT worker is not running while changing relay service")?;
        result.await.context("DHT worker stopped before applying relay service")?
    }

    /// Apply the persisted relay-only routing policy to the running Swarm.
    pub async fn set_relay_only_mode(&self, enabled: bool) -> Result<()> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::SetRelayOnlyMode { enabled, completed }).await
            .context("DHT worker is not running while changing relay-only mode")?;
        result.await.context("DHT worker stopped before applying relay-only mode")?
    }

    /// Drop one established connection without revoking its room authorization.
    /// This is used by the stress harness to prove that a circuit-only route is
    /// genuinely used instead of silently remaining on an earlier direct path.
    #[cfg(feature = "swarm-stress")]
    pub async fn stress_disconnect_peer(&self, peer_id: String) -> Result<()> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressDisconnectPeer { peer_id, completed }).await
            .context("DHT worker is not running while forcing a stress connection transition")?;
        result.await.context("DHT worker stopped before confirming the stress disconnect")?
    }

    /// Inspect a peer's local trust level for room-withdrawal regression tests.
    /// This is deliberately stress-only; production admission and trust policy
    /// remain owned by the DHT worker.
    #[cfg(feature = "swarm-stress")]
    pub async fn stress_peer_trust_level(
        &self,
        peer_id: String,
    ) -> Result<Option<crate::peer_manager::TrustLevel>> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StressPeerTrustLevel { peer_id, completed }).await
            .context("DHT worker is not running while inspecting stress peer trust")?;
        result.await.context("DHT worker stopped before reporting stress peer trust")?
    }

    pub async fn attach_matrix(&self, matrix: MatrixController) -> Result<()> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::AttachMatrix { matrix, completed }).await
            .context("DHT worker is not running while attaching Matrix")?;
        result.await.context("DHT worker stopped before attaching Matrix")?
    }

    /// Stop Matrix sync and continue using this exact libp2p worker with the
    /// cached selected-room authorization. Existing P2P connections and relay
    /// reservations are deliberately left intact.
    pub async fn detach_matrix(&self) -> Result<()> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::DetachMatrix { completed }).await
            .context("DHT worker is not running while detaching Matrix")?;
        result.await.context("DHT worker stopped before detaching Matrix")?
    }

    /// Query Kademlia for remote peers advertising a P2P file.
    pub async fn discover_providers(&self, offer: FileOffer) -> Result<()> {
        transfer::validate_file_offer(&offer)?;
        self.commands.send(Command::DiscoverProviders { offer }).await
            .context("DHT worker is not running while discovering file providers")
    }

    /// Start a user-requested transfer even when automatic downloads are disabled.
    pub async fn download_offer(&self, offer: FileOffer) -> Result<()> {
        transfer::validate_file_offer(&offer)?;
        self.commands.send(Command::DownloadOffer {
            offer,
            attempt: 0,
            manual: true,
            room_hint: None,
        }).await.context("DHT worker is not running while starting a download")
    }

    /// Download a live room seed from peers advertising it in the current room.
    /// The offer's historical origin room is replaced with the current room as
    /// local transfer context; this field is not part of the encrypted manifest.
    /// Every provider is revalidated against live membership and block state.
    pub async fn download_offer_from_room_peers(
        &self,
        mut offer: FileOffer,
        room_id: String,
        provider_peer_ids: Vec<String>,
    ) -> Result<()> {
        transfer::validate_file_offer(&offer)?;
        offer = attach_room_seed_offer(offer, &room_id)?;
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::DownloadOfferFromRoomPeers {
            offer,
            room_id,
            provider_peer_ids,
            completed,
        }).await.context("DHT worker is not running while starting a room-seed download")?;
        result.await.context("DHT worker stopped before validating the current room seed")?
    }

    /// Cancel an active or queued P2P download. Authenticated v3 resume data is retained.
    pub async fn cancel_download(&self, transfer_id: String) -> Result<bool> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::CancelDownload { transfer_id, completed }).await
            .context("DHT worker is not running while cancelling a download")?;
        result.await.context("DHT worker stopped before confirming download cancellation")?
    }

    /// Stop advertising one completed download while retaining its plaintext
    /// file in the user's Downloads directory.
    pub async fn stop_seeding(&self, transfer_id: String) -> Result<bool> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::StopSeeding { transfer_id, completed }).await
            .context("DHT worker is not running while stopping a file seed")?;
        result.await.context("DHT worker stopped before confirming the seed was removed")?
    }

    /// Publish a fresh signed peer record after a Matrix room invitation.
    pub async fn announce_peer(&self) -> Result<()> {
        let (completed, result) = oneshot::channel();
        self.commands.send(Command::AnnouncePeer { completed }).await
            .context("DHT worker is not running while refreshing the peer announcement")?;
        result.await.context("DHT worker stopped before refreshing the peer announcement")?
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
        register_verified_snapshot(&self.commands, offer, path, None).await
    }

}

// Bound disk-intensive verification across callers without occupying the swarm loop.
static VERIFY_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

async fn register_verified_snapshot(
    commands: &mpsc::Sender<Command>, offer: FileOffer, path: PathBuf, download_path: Option<PathBuf>,
) -> Result<()> {
    let ciphertext_sha256 = {
        let _permit = VERIFY_SLOTS.acquire().await?;
        if let Some(plaintext) = download_path.as_ref() {
            crate::download_store::verify_installed_file(plaintext, offer.total_bytes, &offer.sha256).await?;
        }
        crate::provider_store::hash_file(&path).await?
    };
    let (completed, result) = oneshot::channel();
    commands
        .send(Command::ProvideFile { offer, path, ciphertext_sha256, download_path, completed })
            .await
            .context("DHT worker is not running")?;
    result.await.context("DHT worker stopped before persisting the P2P provider snapshot")?
}

async fn finish_download(
    directory: PathBuf, offer: FileOffer, providers: Vec<libp2p::PeerId>,
    resume: Option<ResumeFiles>, ciphertext: Option<Vec<u8>>,
) -> (FileOffer, Vec<libp2p::PeerId>, Result<PathBuf>) {
    let result = async {
        let _permit = VERIFY_SLOTS.acquire().await?;
        if matches!(offer.protocol_version, 3 | 4) {
            let mut files = resume.context("missing streaming resume state")?;
            resume_store::finalize(&directory, &offer, &mut files).await
        } else {
            transfer::save_verified_offer(&directory, &offer, ciphertext.context("missing ciphertext")?).await
        }
    }.await;
    (offer, providers, result)
}
pub async fn start(
    listen_port: u16,
    matrix: MatrixController,
    relay_server_enabled: bool,
) -> Result<DhtHandle> {
    let data_dir = matrix.data_dir();
    let downloads_dir = matrix.downloads_dir();
    start_worker(
        listen_port,
        Some(matrix),
        data_dir,
        downloads_dir,
        false,
        relay_server_enabled,
        WorkerNetwork::Production,
        None, None,
    ).await
}

/// Start the cached P2P node without logging in to Matrix. This mode restores
/// the persistent identity, peer directory, and encrypted provider snapshots;
/// it does not publish room announcements or perform Matrix fallback.
pub async fn start_offline(
    listen_port: u16,
    data_dir: PathBuf,
    relay_server_enabled: bool,
) -> Result<DhtHandle> {
    let downloads_dir = crate::download_store::default_downloads_dir(&data_dir);
    start_offline_with_downloads_dir(listen_port, data_dir, downloads_dir, relay_server_enabled).await
}

/// Start an offline worker for the loopback-only stress harness.
///
/// External IP discovery and UPnP setup are intentionally disabled: these
/// nodes advertise explicit loopback addresses and do not need gateway setup.
#[cfg(feature = "swarm-stress")]
pub(crate) async fn start_stress_offline_with_downloads_dir(
    listen_port: u16,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
    relay_server_enabled: bool,
    listener_reservation: Option<StressListenerReservation>,
) -> Result<DhtHandle> {
    start_worker(
        listen_port,
        None,
        data_dir,
        downloads_dir,
        false,
        relay_server_enabled,
        WorkerNetwork::LocalStress,
        listener_reservation, None,
    ).await
}

/// Start the offline worker with an explicit download destination.
pub async fn start_offline_with_downloads_dir(
    listen_port: u16,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
    relay_server_enabled: bool,
) -> Result<DhtHandle> {
    start_worker(
        listen_port,
        None,
        data_dir,
        downloads_dir,
        false,
        relay_server_enabled,
        WorkerNetwork::Production,
        None, None,
    ).await
}

pub(crate) async fn start_mobile(
    matrix: Option<MatrixController>,
    protected: Option<crate::mobile_identity::Identities>,
    relay_only: bool,
    listen_port: u16,
    reservation: Option<StressListenerReservation>,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
) -> Result<DhtHandle> {
    start_worker(
        listen_port, matrix, data_dir, downloads_dir, false, false,
        WorkerNetwork::Mobile { loopback_only: reservation.is_some(), relay_only }, reservation, protected,
    ).await
}

/// Protected desktop SDK profile uses the same gateway and AutoNAT path as Iced,
/// while retaining per-engine routing and explicit relay admission controls.
pub(crate) async fn start_sdk_desktop(
    matrix: Option<MatrixController>,
    protected: crate::mobile_identity::Identities,
    relay_only: bool,
    listen_port: u16,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
) -> Result<DhtHandle> {
    start_worker(
        listen_port, matrix, data_dir, downloads_dir, false, false,
        WorkerNetwork::DesktopSdk { relay_only }, None, Some(protected),
    ).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkerNetwork {
    Production,
    DesktopSdk { relay_only: bool },
    Mobile { loopback_only: bool, relay_only: bool },
    #[cfg(feature = "swarm-stress")]
    LocalStress,
    #[cfg(test)]
    LoopbackTest,
}

impl WorkerNetwork {
    // Admission carries the mobile identity and PQC bundle but no dial routes.
    fn discovery_kind(self, routes: &[String]) -> Option<&'static str> {
        if !routes.is_empty() {
            Some("announce")
        } else if matches!(self, Self::Mobile { .. } | Self::DesktopSdk { .. }) {
            Some("admission")
        } else {
            None
        }
    }

    fn desktop_setup(self) -> bool {
        matches!(self, Self::Production | Self::DesktopSdk { .. })
    }

    fn sdk_policy(self) -> Option<bool> {
        match self {
            Self::Mobile { relay_only, .. } | Self::DesktopSdk { relay_only } => Some(relay_only),
            _ => None,
        }
    }

    fn can_promote(self, android: bool) -> bool {
        !matches!(self, Self::Mobile { .. }) || self.android_device(android)
    }

    fn android_device(self, android: bool) -> bool {
        android && matches!(self, Self::Mobile { loopback_only: false, .. })
    }
}

// Keep the worker startup inputs explicit: the optional listener lease is only
// used by the stress harness and the other arguments mirror production startup.
#[allow(clippy::too_many_arguments)]
async fn start_worker(
    listen_port: u16,
    matrix: Option<MatrixController>,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
    offline_auto_download: bool,
    relay_server_enabled: bool,
    network: WorkerNetwork,
    port_reservation: Option<StressListenerReservation>,
    protected: Option<crate::mobile_identity::Identities>,
) -> Result<DhtHandle> {
    if listen_port == 0 {
        bail!("DHT listen port must be between 1 and 65535");
    }
    tokio::fs::create_dir_all(&data_dir).await
        .context("could not create P2P application data directory")?;
    restrict_data_directory_permissions(&data_dir)?;
    let (identity, pqc_identity) = match protected {
        Some(pair) => pair,
        None => (
            load_or_create_identity(&data_dir).await?,
            Arc::new(PqcIdentity::load_or_create(&data_dir).await?),
        ),
    };
    let local_peer_id = identity.public().to_peer_id().to_string();

    let (tx, rx) = mpsc::channel::<Command>(64);
    let relay_server_enabled_state = Arc::new(AtomicBool::new(relay_server_enabled));
    let (startup_tx, startup) = watch::channel(false);
    let (errors_tx, errors_rx) = watch::channel::<Option<String>>(None);
    let (discovery_tx, discovery_routes) = watch::channel(None);
    let (bootstrap_tx, bootstrap_rx) = watch::channel::<Option<String>>(None);
    let (network_tx, network_rx) = watch::channel(false);
    let (peer_ids_tx, peer_ids_rx) = watch::channel(HashSet::<String>::new());
    let (blocked_peer_ids_tx, blocked_peer_ids_rx) = watch::channel(HashSet::<String>::new());
    let (peer_connection_details_tx, peer_connection_details_rx) = watch::channel(HashMap::<String, (bool, u64)>::new());
    let (peer_health_tx, peer_health_rx) = watch::channel(HashMap::<String, PeerHealth>::new());
    // Seed the public handle with the cached selection before the worker task
    // starts. Offline UIs can then browse the retained room immediately instead
    // of racing the asynchronous peer-directory load inside run_node.
    let initial_active_room_id = if matrix.is_none() {
        PeerDirectory::load(&data_dir).await
            .context("could not load the cached selected room before starting P2P")?
            .active_room_id()
            .map(str::to_owned)
    } else {
        None
    };
    let (active_room_id_tx, active_room_id_rx) = watch::channel(initial_active_room_id);
    let (seeded_files_tx, seeded_files_rx) = watch::channel(HashMap::<String, SeededFile>::new());
    let (provider_peers_tx, provider_peers_rx) = watch::channel(HashMap::<String, Vec<String>>::new());
    let (room_seed_inventory_tx, room_seed_inventory_rx) = watch::channel(Vec::<RoomSeededFile>::new());
    let (relay_directory_records_tx, relay_directory_records_rx) =
        watch::channel(Vec::<relay_directory::RelayDirectoryRecord>::new());
    let (download_updates, _) = broadcast::channel::<String>(128);
    let transfer_updates = transfer::TransferUpdateHub::new(128);
    let (remote_recipient_updates, _) = watch::channel(Vec::new());
    #[cfg(feature = "swarm-stress")]
    let (relay_client_reservations_tx, relay_client_reservations_rx) = watch::channel(0usize);
    #[cfg(feature = "swarm-stress")]
    let (relay_server_reservations_tx, relay_server_reservations_rx) = watch::channel(0usize);
    #[cfg(feature = "swarm-stress")]
    let (relay_server_circuits_tx, relay_server_circuits_rx) = watch::channel(0usize);
    #[cfg(feature = "swarm-stress")]
    let (worker_state_counts_tx, worker_state_counts_rx) = watch::channel(StressWorkerStateCounts::default());

    if let Some(controller) = matrix.as_ref() {
        spawn_matrix_bridges(controller.clone(), tx.clone());
    }

    let worker_errors = errors_tx.clone();
    let worker_updates = download_updates.clone();
    let worker_network_status = network_tx.clone();
    let worker_connected_peers = peer_ids_tx.clone();
    let worker_connection_details = peer_connection_details_tx.clone();
    let worker_peer_health = peer_health_tx.clone();
    let worker_active_room_id = active_room_id_tx.clone();
    let worker_provider_peers = provider_peers_tx.clone();
    let worker_bootstrap_address = bootstrap_tx.clone();
    let worker_transfer_updates = transfer_updates.clone();
    let worker_remote_recipient_updates = remote_recipient_updates.clone();
    let worker_command_sender = tx.clone();
    let worker_matrix = matrix.clone();
    let worker_pqc_identity = pqc_identity.clone();
    let worker_relay_server_enabled_state = relay_server_enabled_state.clone();
    let handle_downloads_dir = downloads_dir.clone();
    tokio::spawn(async move {
        let worker = run_node(
            listen_port,
            matrix,
            data_dir,
            downloads_dir,
            offline_auto_download,
            network,
            port_reservation,
            rx,
            WorkerChannels {
                identity,
                startup_tx,
                relay_server_enabled: worker_relay_server_enabled_state,
                pqc_identity: worker_pqc_identity,
                command_sender: worker_command_sender,
                bootstrap_address_tx: bootstrap_tx,
                discovery_tx,
                network_available_tx: network_tx,
                connected_peer_ids_tx: peer_ids_tx,
                blocked_peer_ids_tx,
                peer_connection_details_tx,
                peer_health_tx,
                active_room_id_tx,
                seeded_files_tx,
                provider_peers_tx: provider_peers_tx.clone(),
                room_seed_inventory_tx: room_seed_inventory_tx.clone(),
                relay_directory_records_tx: relay_directory_records_tx.clone(),
                #[cfg(feature = "swarm-stress")]
                relay_client_reservations_tx: relay_client_reservations_tx.clone(),
                #[cfg(feature = "swarm-stress")]
                relay_server_reservations_tx: relay_server_reservations_tx.clone(),
                #[cfg(feature = "swarm-stress")]
                relay_server_circuits_tx: relay_server_circuits_tx.clone(),
                #[cfg(feature = "swarm-stress")]
                worker_state_counts_tx: worker_state_counts_tx.clone(),
                download_updates: worker_updates.clone(),
                transfer_updates: worker_transfer_updates.clone(),
                remote_recipient_updates: worker_remote_recipient_updates.clone(),
            },
        );
        #[cfg(feature = "swarm-stress")]
        let result = tokio::spawn(worker).await.context("DHT worker task terminated").and_then(|result| result);
        #[cfg(not(feature = "swarm-stress"))]
        let result = worker.await;
        if let Some(matrix) = worker_matrix {
            matrix.clear_dht_announcement_targets();
        }
        let _ = worker_active_room_id.send(None);
        clear_network_watch_state(
            &worker_network_status,
            &worker_connected_peers,
            &worker_connection_details,
            &worker_peer_health,
            &worker_bootstrap_address,
        );
        let _ = worker_provider_peers.send(HashMap::new());
        let _ = relay_directory_records_tx.send(Vec::new());
        if let Err(error) = result {
            let message = format!("{error:#}");
            let _ = worker_errors.send(Some(message.clone()));
            let _ = worker_updates.send(format!("Kademlia worker stopped: {message}"));
            warn!(error = %message, "DHT worker stopped");
        }
    });

    Ok(DhtHandle {
        startup,
        commands: tx,
        local_peer_id,
        relay_server_enabled: relay_server_enabled_state,
        errors: errors_rx,
        bootstrap_address: bootstrap_rx,
        discovery_routes,
        network_available: network_rx,
        connected_peer_ids: peer_ids_rx,
        blocked_peer_ids: blocked_peer_ids_rx,
        peer_connection_details: peer_connection_details_rx,
        peer_health: peer_health_rx,
        active_room_id: active_room_id_rx,
        download_updates,
        transfer_updates,
        remote_recipient_updates,
        seeded_files: seeded_files_rx,
        provider_peers: provider_peers_rx,
        room_seed_inventory: room_seed_inventory_rx,
        relay_directory_records: relay_directory_records_rx,
        #[cfg(feature = "swarm-stress")]
        relay_client_reservations: relay_client_reservations_rx,
        #[cfg(feature = "swarm-stress")]
        relay_server_reservations: relay_server_reservations_rx,
        #[cfg(feature = "swarm-stress")]
        relay_server_circuits: relay_server_circuits_rx,
        #[cfg(feature = "swarm-stress")]
        worker_state_counts: worker_state_counts_rx,
        downloads_dir: handle_downloads_dir,
    })
}

fn remove_provider_transfer_from_snapshot(
    snapshot: &mut HashMap<String, Vec<String>>,
    transfer_id: &str,
) -> bool {
    snapshot.remove(transfer_id).is_some()
}

fn remove_provider_peer_from_snapshot(
    snapshot: &mut HashMap<String, Vec<String>>,
    peer_id: &str,
) {
    for providers in snapshot.values_mut() {
        providers.retain(|provider| provider.as_str() != peer_id);
    }
}

#[cfg(test)]
#[test]
fn completed_transfer_removes_its_provider_snapshot_entry() {
    let mut snapshot = HashMap::from([
        ("transfer-a".to_owned(), vec!["peer-a".to_owned()]),
        ("transfer-b".to_owned(), vec!["peer-b".to_owned()]),
    ]);
    assert!(remove_provider_transfer_from_snapshot(&mut snapshot, "transfer-a"));
    assert!(!snapshot.contains_key("transfer-a"));
    assert!(snapshot.contains_key("transfer-b"));
    assert!(!remove_provider_transfer_from_snapshot(&mut snapshot, "missing"));
}

#[cfg(test)]
#[test]
fn removing_a_peer_prunes_its_provider_record_from_every_offer() {
    let mut snapshot = HashMap::from([
        ("file-a".to_owned(), vec!["peer-a".to_owned(), "peer-b".to_owned()]),
        ("file-b".to_owned(), vec!["peer-a".to_owned()]),
        ("file-c".to_owned(), vec!["peer-c".to_owned()]),
    ]);
    remove_provider_peer_from_snapshot(&mut snapshot, "peer-a");
    assert_eq!(snapshot["file-a"], vec!["peer-b".to_owned()]);
    assert!(snapshot["file-b"].is_empty());
    assert_eq!(snapshot["file-c"], vec!["peer-c".to_owned()]);
}

fn clear_network_watch_state(
    network_available: &watch::Sender<bool>,
    connected_peer_ids: &watch::Sender<HashSet<String>>,
    peer_connection_details: &watch::Sender<HashMap<String, (bool, u64)>>,
    peer_health: &watch::Sender<HashMap<String, PeerHealth>>,
    bootstrap_address: &watch::Sender<Option<String>>,
) {
    let _ = network_available.send(false);
    let _ = connected_peer_ids.send(HashSet::new());
    let _ = peer_connection_details.send(HashMap::new());
    let _ = peer_health.send(HashMap::new());
    let _ = bootstrap_address.send(None);
}

fn preferred_connection_details(
    connections: impl Iterator<Item = (bool, u64)>,
) -> Option<(bool, u64)> {
    // Prefer a direct path whenever one is still active; among paths of the
    // same kind, show the one with the shortest connection-establishment time.
    connections.min_by_key(|(relayed, established_ms)| (*relayed, *established_ms))
}

fn spawn_matrix_bridges(controller: MatrixController, command_sender: mpsc::Sender<Command>) {
    let (announcement_tx, mut announcement_rx) =
        mpsc::channel::<discovery::RoomPeerUpdate>(64);
    let (offer_tx, mut offer_rx) = mpsc::channel::<crate::matrix::RoomFileOffer>(64);
    let (fallback_tx, mut fallback_rx) = mpsc::channel::<(String, String, String)>(32);
    let (fallback_complete_tx, mut fallback_complete_rx) = mpsc::channel::<(String, String, String)>(32);
    controller.subscribe_dht_announcements(
        announcement_tx,
        offer_tx,
        fallback_tx,
        fallback_complete_tx,
    );

    let commands = command_sender.clone();
    tokio::spawn(async move {
        while let Some(update) = announcement_rx.recv().await {
            if commands.send(Command::RoomPeerUpdate(update)).await.is_err() {
                break;
            }
        }
    });

    let commands = command_sender.clone();
    tokio::spawn(async move {
        while let Some(offer) = offer_rx.recv().await {
            if commands.send(Command::RoomOffer(offer)).await.is_err() { break; }
        }
    });

    let fallback_commands = command_sender.clone();
    tokio::spawn(async move {
        while let Some((transfer_id, sender, room_id)) = fallback_rx.recv().await {
            if fallback_commands.send(Command::FallbackRequested { transfer_id, sender, room_id }).await.is_err() { break; }
        }
    });

    let completion_commands = command_sender.clone();
    tokio::spawn(async move {
        while let Some((transfer_id, sender, room_id)) = fallback_complete_rx.recv().await {
            if completion_commands.send(Command::FallbackCompleted { transfer_id, sender, room_id }).await.is_err() {
                break;
            }
        }
    });

    let mut transfer_updates = controller.subscribe_transfer_updates();
    let snapshot_controller = controller.clone();
    let initial_transfer_snapshot = controller.transfer_status_snapshot();
    let commands = command_sender.clone();
    tokio::spawn(async move {
        for (_, update) in initial_transfer_snapshot {
            if is_terminal_matrix_receive(&update)
                && commands.send(Command::MatrixTransferUpdate(update)).await.is_err()
            {
                return;
            }
        }
        loop {
            match transfer_updates.recv().await {
                Ok(update) => {
                    if is_terminal_matrix_receive(&update)
                        && commands.send(Command::MatrixTransferUpdate(update)).await.is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    for (_, update) in snapshot_controller.transfer_status_snapshot() {
                        if is_terminal_matrix_receive(&update)
                            && commands.send(Command::MatrixTransferUpdate(update)).await.is_err()
                        {
                            return;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

fn replay_pending_matrix_fallbacks(
    controller: MatrixController,
    pending: Vec<PendingMatrixFallback>,
    completed_ids: HashSet<String>,
    commands: mpsc::Sender<Command>,
) {
    tokio::spawn(async move {
        if controller.active_room_id().is_none() {
            return;
        }
        for expectation in pending {
            let Some(origin_room_id) = expectation.origin_room_id.as_deref() else {
                warn!(
                    transfer_id = %expectation.transfer_id,
                    "pending Matrix fallback has no originating room; refusing to redirect it to the currently selected room"
                );
                continue;
            };
            if completed_ids.contains(&expectation.transfer_id) {
                let success = match controller.acknowledge_matrix_fallback(
                    &expectation.transfer_id,
                    origin_room_id,
                ).await {
                    Ok(()) => true,
                    Err(error) => {
                        warn!(
                            %error,
                            transfer_id = %expectation.transfer_id,
                            "could not replay Matrix fallback completion acknowledgement"
                        );
                        false
                    }
                };
                let _ = commands.send(Command::FallbackAcknowledgementSent {
                    transfer_id: expectation.transfer_id,
                    success,
                }).await;
            } else if controller.auto_download_enabled()
                && let Err(error) = controller.request_matrix_fallback(
                    &expectation.transfer_id,
                    origin_room_id,
                ).await
            {
                warn!(
                    %error,
                    transfer_id = %expectation.transfer_id,
                    "could not replay pending Matrix fallback request after room attachment"
                );
            }
        }
    });
}

fn schedule_fallback_send_retry(
    commands: &mpsc::Sender<Command>,
    scheduled: &mut HashSet<(String, String, String)>,
    transfer_id: String,
    sender: String,
    room_id: String,
) {
    let key = (transfer_id.clone(), sender.clone(), room_id.clone());
    if scheduled.len() >= MAX_QUEUED_MATRIX_FALLBACK_SENDS
        || !scheduled.insert(key)
    {
        return;
    }
    let commands = commands.clone();
    tokio::spawn(async move {
        tokio::time::sleep(FALLBACK_SEND_COOLDOWN).await;
        let _ = commands.send(Command::FallbackRetryReady { transfer_id, sender, room_id }).await;
    });
}

fn schedule_fallback_ack_retry(
    commands: &mpsc::Sender<Command>,
    scheduled: &mut HashSet<String>,
    transfer_id: String,
) {
    if scheduled.len() >= MAX_PENDING_MATRIX_FALLBACKS
        || !scheduled.insert(transfer_id.clone())
    {
        return;
    }
    let commands = commands.clone();
    tokio::spawn(async move {
        tokio::time::sleep(FALLBACK_ACK_RETRY_DELAY).await;
        let _ = commands.send(Command::RetryFallbackAcknowledgement { transfer_id }).await;
    });
}

fn unwrap_v4_offer_for_local_device(
    offer: &mut FileOffer,
    identity: &PqcIdentity,
    local_peer_id: &str,
) -> Result<()> {
    pqc::unwrap_offer_for_device(offer, identity, local_peer_id)
        .context("could not unwrap this device's hybrid PQC file-key envelope")
}

fn should_defer_to_matrix_fallback(
    transfer_id: &str,
    pending_fallback_ids: &HashMap<String, PendingMatrixFallback>,
    manual: bool,
) -> bool {
    !manual && pending_fallback_ids.contains_key(transfer_id)
}

fn is_terminal_matrix_receive(update: &transfer::TransferProgress) -> bool {
    update.direction == transfer::TransferDirection::Incoming
        && matches!(
            update.phase,
            transfer::TransferPhase::Complete | transfer::TransferPhase::Failed
        )
}

async fn discover_external_ipv4() -> Result<Ipv4Addr> {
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

    anyhow::ensure!(public_candidate(&address), "discovery returned a non-public IPv4 address");
    Ok(address)
}

async fn discover_external_address(listen_port: u16) -> Result<Multiaddr> {
    let address = discover_external_ipv4().await?;
    format!("/ip4/{address}/tcp/{listen_port}")
        .parse()
        .context("could not construct a candidate libp2p multiaddress")
}

fn split_peer_address(address: &str) -> Result<(Multiaddr, libp2p::PeerId)> {
    let mut multiaddr = address.parse::<Multiaddr>().context("invalid DHT bootstrap multiaddress")?;
    let peer_id = match multiaddr.pop() {
        Some(Protocol::P2p(peer_id)) => peer_id,
        _ => bail!("bootstrap multiaddress must end in /p2p/<peer-id>"),
    };
    Ok((multiaddr, peer_id))
}

fn is_relay_circuit_address(address: &Multiaddr) -> bool {
    address.iter().any(|protocol| protocol == Protocol::P2pCircuit)
}

fn relay_circuit_transport_addresses(addresses: &[Multiaddr]) -> Vec<Multiaddr> {
    addresses.iter().filter(|address| is_relay_circuit_address(address)).cloned().collect()
}

/// Choose only routes present in both the signed announcement and the active
/// dial policy. The persisted peer record may also contain learned addresses.
fn inventory_recovery_routes(
    peer: libp2p::PeerId,
    announcement: Option<&discovery::VerifiedAnnouncement>,
    known: &[Multiaddr],
    failed: &Multiaddr,
    relay_only: bool,
) -> Vec<Multiaddr> {
    inventory_ranked_recovery_routes(peer, announcement, known, failed, relay_only, true)
}

fn inventory_ranked_recovery_routes(
    peer: libp2p::PeerId,
    announcement: Option<&discovery::VerifiedAnnouncement>,
    known: &[Multiaddr],
    failed: &Multiaddr,
    relay_only: bool,
    best_only: bool,
) -> Vec<Multiaddr> {
    let Some(signed) = announcement.and_then(|record| {
        discovery::verify_announcement_details(&record.signed_announcement, &record.matrix_user_id)
    }) else {
        return Vec::new();
    };
    // Cached membership may outlive a route lease. Only dial fresh signed endpoints.
    if signed.peer_id != peer.to_string() || signed.expires_at <= unix_time() {
        return Vec::new();
    }
    let failed_relay = relay_peer_from_multiaddr(failed);
    let mut routes: Vec<_> = signed.addresses.iter().filter_map(|address| split_peer_address(address).ok())
        .filter(|(address, owner)| *owner == peer && known.contains(address)
            && (!relay_only || is_relay_circuit_address(address)))
        .map(|(address, _)| address).collect();
    let mut failed_transport = failed.clone();
    if failed_transport.iter().last() == Some(Protocol::P2p(peer)) {
        failed_transport.pop();
    }
    let rank = |route: &Multiaddr| {
        let relay = relay_peer_from_multiaddr(route);
        if route == &failed_transport || (failed_relay.is_some() && relay == failed_relay) {
            2
        } else if failed_relay.is_none() && relay.is_none() {
            let was_quic = failed_transport.iter().any(|p| p == Protocol::QuicV1);
            let is_quic = route.iter().any(|p| p == Protocol::QuicV1);
            if was_quic != is_quic { 0 } else { 1 }
        } else {
            0
        }
    };
    routes.sort_by_key(&rank);
    if best_only && let Some(best) = routes.first().map(&rank) {
        routes.retain(|route| rank(route) == best);
    }
    routes
}

/// A transport failure preserves the peer relationship, but an immediate circuit
/// retry is only useful while the peer is authorized, disconnected, not already
/// being dialed, and has at least one signed circuit route.
fn should_start_immediate_relay_fallback(
    direct_path_failed: bool,
    peer_is_connected: bool,
    peer_is_dialing: bool,
    relay_fallback_is_pending: bool,
    peer_is_authorized: bool,
    has_signed_relay_route: bool,
) -> bool {
    direct_path_failed
        && !peer_is_connected
        && !peer_is_dialing
        && !relay_fallback_is_pending
        && peer_is_authorized
        && has_signed_relay_route
}

#[cfg(test)]
mod relay_circuit_route_tests {
    use super::*;

    #[test]
    fn mobile_routing_is_per_worker_and_keeps_relay_control_connections() {
        let peer = libp2p::PeerId::random();
        let relay = libp2p::PeerId::random();
        let direct: Multiaddr = "/ip4/127.0.0.1/tcp/4100".parse().unwrap();
        let circuit: Multiaddr = format!("{direct}/p2p/{relay}/p2p-circuit").parse().unwrap();
        let mut strict = RelayRoutePolicy { mobile_relay_only: Some(true), ..Default::default() };
        strict.direct_control_peers.insert(relay);
        let normal = RelayRoutePolicy { mobile_relay_only: Some(false), ..Default::default() };
        assert!(!strict.allows_dial(peer, std::slice::from_ref(&direct), strict.relay_only()));
        assert!(!strict.allows_endpoint(peer, &direct, strict.relay_only()));
        assert!(strict.allows_endpoint(peer, &circuit, strict.relay_only()));
        assert!(strict.allows_endpoint(relay, &direct, strict.relay_only()));
        assert!(normal.allows_endpoint(peer, &direct, normal.relay_only()));
    }

    #[test]
    fn relay_only_route_filter_drops_direct_addresses_and_keeps_circuit_addresses() {
        let relay_peer = libp2p::PeerId::random();
        let direct = "/ip4/127.0.0.1/tcp/4100".parse::<Multiaddr>().unwrap();
        let circuit = format!("/ip4/127.0.0.1/tcp/4101/p2p/{relay_peer}/p2p-circuit")
            .parse::<Multiaddr>()
            .unwrap();

        let routes = relay_circuit_transport_addresses(&[direct, circuit.clone()]);
        assert_eq!(routes, vec![circuit]);
    }

    #[test]
    fn relay_only_route_filter_returns_empty_without_a_circuit_route() {
        let direct = "/ip4/127.0.0.1/tcp/4100".parse::<Multiaddr>().unwrap();
        assert!(relay_circuit_transport_addresses(&[direct]).is_empty());
    }

    #[test]
    fn immediate_fallback_requires_a_disconnected_authorized_peer_and_a_signed_circuit() {
        assert!(should_start_immediate_relay_fallback(
            true, false, false, false, true, true,
        ));
        assert!(!should_start_immediate_relay_fallback(
            true, true, false, false, true, true,
        ));
        assert!(!should_start_immediate_relay_fallback(
            true, false, true, false, true, true,
        ));
        assert!(!should_start_immediate_relay_fallback(
            true, false, false, false, false, true,
        ));
        assert!(!should_start_immediate_relay_fallback(
            true, false, false, false, true, false,
        ));
        assert!(!should_start_immediate_relay_fallback(
            false, false, false, false, true, true,
        ));
    }

    #[test]
    fn failed_relay_fallback_is_not_recursively_retried_from_its_own_error() {
        assert!(!should_start_immediate_relay_fallback(
            true, false, false, true, true, true,
        ));
        // Once the pending circuit dial fails, the next direct-path failure
        // becomes eligible again; normal backoff handles a failed circuit dial.
        assert!(should_start_immediate_relay_fallback(
            true, false, false, false, true, true,
        ));
    }
}

#[cfg(any(feature = "swarm-stress", test))]
fn stress_forced_route_allows_address(
    address: &Multiaddr,
    allowed_addresses: Option<&[Multiaddr]>,
) -> bool {
    allowed_addresses.is_none_or(|allowed| allowed.contains(address))
}

/// Validate an established endpoint as well as its original dial candidate.
///
/// A dial can be in flight before the forced route pin is installed. Filtering
/// address learning and future dial candidates is not enough to prevent that
/// old direct dial from completing after the fixture disconnects the old link.
/// The empty client-side pin intentionally means "do not dial outbound"; it
/// still accepts an incoming relayed connection. A non-empty receiver pin
/// accepts only a relayed connection through the selected relay identity.
#[cfg(any(feature = "swarm-stress", test))]
fn stress_forced_route_allows_connection(
    is_relayed: bool,
    remote_address: &Multiaddr,
    allowed_addresses: Option<&[Multiaddr]>,
) -> bool {
    let Some(allowed) = allowed_addresses else {
        return true;
    };
    if !is_relayed {
        return false;
    }
    if allowed.is_empty() {
        return true;
    }

    let Some(actual_relay) = relay_peer_from_multiaddr(remote_address) else {
        return false;
    };
    allowed.iter().any(|address| {
        relay_peer_from_multiaddr(address) == Some(actual_relay)
    })
}

struct SharedFile {
    offer: FileOffer,
    path: PathBuf,
    download_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Default)]
struct ProviderThroughput {
    last_verified_connection: Option<ConnectionId>,
    // Lives exactly as long as this provider on this download, even on
    // cancellation, failed retries, or a transfer that never becomes a seed.
    last_progress_sent: Option<Instant>,
    ewma_bytes_per_second: f64,
    samples: u32,
}

impl ProviderThroughput {
    fn progress_due(&mut self, now: Instant) -> bool {
        if self.last_progress_sent.is_some_and(|last| now.saturating_duration_since(last) < RECIPIENT_PROGRESS_INTERVAL) {
            return false;
        }
        self.last_progress_sent = Some(now);
        true
    }
}

struct DownloadState {
    offer: FileOffer,
    providers: Vec<libp2p::PeerId>,
    provider_addresses: HashMap<libp2p::PeerId, Vec<Multiaddr>>,
    provider_throughput: HashMap<libp2p::PeerId, ProviderThroughput>,
    provider_index: usize,
    next_chunk: u32,
    ciphertext: Option<Vec<u8>>,
    received_chunks: Vec<bool>,
    in_flight_chunks: HashSet<u32>,
    resume_files: Option<ResumeFiles>,
    manual: bool,
    discovery_attempt: u8,
}

#[cfg(test)]
#[test]
fn pending_provider_queue_is_deduplicated_and_bounded() {
    let mut pending = Vec::new();
    let provider = ("a".repeat(64), 3);
    assert!(queue_pending_provider(&mut pending, provider.clone()));
    assert!(!queue_pending_provider(&mut pending, provider.clone()));
    assert_eq!(pending.len(), 1);

    for index in 0..MAX_PENDING_PROVIDER_PUBLICATIONS {
        let digest = format!("{index:064x}");
        queue_pending_provider(&mut pending, (digest, 2));
    }
    assert_eq!(pending.len(), MAX_PENDING_PROVIDER_PUBLICATIONS);
    assert!(!queue_pending_provider(
        &mut pending,
        ("f".repeat(64), 2),
    ));
    assert_eq!(pending.len(), MAX_PENDING_PROVIDER_PUBLICATIONS);
}

// Provider hints belong to a particular admission attempt. Keeping them in a
// worker-wide map used to pin IDs and provider sets on every early return.
type RoomSeedHint = (String, HashSet<libp2p::PeerId>);
type QueuedDownload = (FileOffer, u8, bool, Option<RoomSeedHint>);

fn queue_download_offer(
    queue: &mut VecDeque<QueuedDownload>,
    offer: FileOffer,
    attempt: u8,
    manual: bool,
    room_hint: Option<RoomSeedHint>,
) -> bool {
    if let Some((_, queued_attempt, queued_manual, queued_hint)) = queue
        .iter_mut()
        .find(|(queued, _, _, _)| queued.transfer_id == offer.transfer_id)
    {
        if room_hint.is_some() { *queued_hint = room_hint; }
        *queued_attempt = (*queued_attempt).min(attempt);
        *queued_manual |= manual;
        return true;
    }
    if queue.len() >= queued_p2p_download_limit() {
        return false;
    }
    queue.push_back((offer, attempt, manual, room_hint));
    true
}

fn active_download_slots_used(
    downloads: &HashMap<String, DownloadState>,
    pending_offer_queries: &HashMap<kad::QueryId, (FileOffer, u8, bool)>,
    pending_room_offers: &[(FileOffer, u8, bool)],
) -> usize {
    let mut transfer_ids = downloads.keys().cloned().collect::<HashSet<_>>();
    transfer_ids.extend(
        pending_offer_queries.values().map(|(offer, _, _)| offer.transfer_id.clone())
    );
    transfer_ids.extend(
        pending_room_offers.iter().map(|(offer, _, _)| offer.transfer_id.clone())
    );
    transfer_ids.len()
}

fn active_v2_buffer_bytes(
    downloads: &HashMap<String, DownloadState>,
    pending_offer_queries: &HashMap<kad::QueryId, (FileOffer, u8, bool)>,
    pending_room_offers: &[(FileOffer, u8, bool)],
) -> u64 {
    // Reservations follow transfer IDs across the lookup-to-download transition,
    // so a query and its DownloadState are never counted twice.
    let mut reservations = HashMap::<String, u64>::new();
    for (transfer_id, state) in downloads {
        if state.offer.protocol_version == 2 {
            reservations.insert(transfer_id.clone(), state.offer.encrypted_bytes);
        }
    }
    for (offer, _, _) in pending_offer_queries.values() {
        if offer.protocol_version == 2 {
            reservations.entry(offer.transfer_id.clone())
                .or_insert(offer.encrypted_bytes);
        }
    }
    for (offer, _, _) in pending_room_offers {
        if offer.protocol_version == 2 {
            reservations.entry(offer.transfer_id.clone())
                .or_insert(offer.encrypted_bytes);
        }
    }
    reservations.values().fold(0_u64, |total, bytes| total.saturating_add(*bytes))
}

/// Merge one incremental Kademlia result into a transfer's distinct remote
/// provider set. Returns true only when a new remote provider was added.
fn merge_provider_results(
    state: &mut DownloadState,
    providers: &HashSet<libp2p::PeerId>,
    address_map: &HashMap<libp2p::PeerId, Vec<Multiaddr>>,
    local_peer_id: &libp2p::PeerId,
    blocked_peer_ids: &HashSet<String>,
) -> bool {
    let previous_count = state.providers.len();
    for provider in providers {
        if provider == local_peer_id || blocked_peer_ids.contains(&provider.to_string()) {
            continue;
        }
        if !state.providers.contains(provider) {
            state.providers.push(*provider);
        }
        if let Some(addresses) = address_map.get(provider) {
            state.provider_addresses.insert(*provider, addresses.clone());
        }
    }
    state.providers.len() > previous_count
}

#[derive(Clone)]
struct PendingFileRequest {
    progress: Option<FileStreamControl>,
    transfer_id: String,
    provider: libp2p::PeerId,
    first_chunk: u32,
    chunk_count: u32,
    started_at: Instant,
}

impl PendingFileRequest {
    fn abort(&self) {
        if let Some(control) = &self.progress {
            control.abort.abort();
        }
    }
}

fn should_admit_cached_peer_at_startup(
    matrix_attached: bool,
    relay_member_gate: bool,
    explicit_bootstrap: bool,
    room_trusted: bool,
    is_blocked: bool,
    is_expired: bool,
) -> bool {
    !is_blocked
        && (explicit_bootstrap
            || (!matrix_attached
                && !is_expired
                && (!relay_member_gate || room_trusted)))
}

fn attach_room_seed_offer(mut offer: FileOffer, room_id: &str) -> Result<FileOffer> {
    if room_id.trim().is_empty() {
        bail!("a current Matrix room is required to download a live room seed");
    }
    // origin_room_id is local transfer context, not part of the encrypted
    // manifest. A live seed may have been first advertised in a different room.
    offer.origin_room_id = Some(room_id.to_owned());
    Ok(offer)
}

fn authorize_room_seed_providers(
    requested_room_id: &str,
    active_room_id: Option<&str>,
    provider_peer_ids: &[String],
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    peer_directory: &PeerDirectory,
    allow_expired_cached_room: bool,
) -> Result<HashSet<libp2p::PeerId>> {
    if active_room_id != Some(requested_room_id) {
        bail!("the selected live seed was advertised in a different or inactive room");
    }

    let now = unix_time();
    let providers = provider_peer_ids.iter()
        .filter_map(|peer_text| peer_text.parse::<libp2p::PeerId>().ok())
        .filter(|peer_id| {
            active_room_peer_ids.contains(peer_id)
                && (peer_directory.is_room_authorized(
                    &peer_id.to_string(), requested_room_id, now,
                ) || (allow_expired_cached_room
                    && peer_directory.is_cached_room_member(&peer_id.to_string(), requested_room_id)))
        })
        .collect::<HashSet<_>>();
    if providers.is_empty() {
        bail!("none of this live seed's advertising peers are still authorized in the current room");
    }
    Ok(providers)
}

fn peer_has_current_room_authorization(
    peer_id: &libp2p::PeerId,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    peer_directory: &PeerDirectory,
    allow_expired_cached_room: bool,
) -> bool {
    peer_has_current_room_authorization_at(
        peer_id, active_room_peer_ids, peer_directory, unix_time(), allow_expired_cached_room,
    )
}

fn peer_has_current_room_authorization_at(
    peer_id: &libp2p::PeerId,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    peer_directory: &PeerDirectory,
    now: u64,
    allow_expired_cached_room: bool,
) -> bool {
    let peer_text = peer_id.to_string();
    active_room_peer_ids.contains(peer_id)
        && peer_directory.active_room_id().is_some_and(|room_id| {
            peer_directory.is_room_authorized(&peer_text, room_id, now)
                || (allow_expired_cached_room && peer_directory.is_cached_room_member(&peer_text, room_id))
        })
}

// Only a connection to this account in this room counts. An upstream
// reservation, unrelated peer or expired announcement cannot stand in for it.
// The overlay tracks both direct and circuit connections by endpoint PeerId.
fn connected_room_devices(
    directory: &PeerDirectory,
    active: &HashSet<libp2p::PeerId>,
    connected: &HashSet<String>,
    room: &str,
    user: &str,
) -> HashSet<libp2p::PeerId> {
    let now = unix_time();
    directory.records().filter(|record| {
        record.matrix_user_id.as_deref() == Some(user)
            && connected.contains(&record.peer_id)
            && directory.is_room_authorized(&record.peer_id, room, now)
    }).filter_map(|record| record.peer_id.parse::<libp2p::PeerId>().ok())
        .filter(|peer| active.contains(peer)).collect()
}

fn peer_is_allowed_for_offer(
    peer_id: &libp2p::PeerId,
    offer: &FileOffer,
    matrix_attached: bool,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    peer_directory: &PeerDirectory,
) -> bool {
    if let Some(room_id) = offer.origin_room_id.as_deref() {
        peer_directory.active_room_id() == Some(room_id)
            && peer_has_current_room_authorization(peer_id, active_room_peer_ids, peer_directory, !matrix_attached)
    } else {
        peer_is_allowed_in_active_overlay(
            peer_id, matrix_attached, active_room_peer_ids, peer_directory,
        )
    }
}

/// A locally held file may have been first seeded in another room. Once it is
/// listed in the live inventory for this selected room, authorize the requester
/// against the provider's *current* room membership, not the seed's historical
/// origin_room_id. Generic offers without room context retain overlay policy.
fn peer_is_allowed_to_request_file(
    peer_id: &libp2p::PeerId,
    offer: &FileOffer,
    matrix_attached: bool,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    peer_directory: &PeerDirectory,
) -> bool {
    if offer.origin_room_id.is_some() && peer_directory.active_room_id().is_some() {
        peer_has_current_room_authorization(
            peer_id, active_room_peer_ids, peer_directory, !matrix_attached,
        )
    } else {
        peer_is_allowed_in_active_overlay(
            peer_id, matrix_attached, active_room_peer_ids, peer_directory,
        )
    }
}

fn peer_is_allowed_in_active_overlay(
    peer_id: &libp2p::PeerId,
    matrix_attached: bool,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    peer_directory: &PeerDirectory,
) -> bool {
    let peer_text = peer_id.to_string();
    !peer_directory.is_blocked(&peer_text)
        && (peer_directory.is_trusted(&peer_text)
            || peer_has_current_room_authorization(peer_id, active_room_peer_ids, peer_directory, !matrix_attached))
}

/// Retain authenticated room peers in the configured idle working set after
/// inventory probing. Only release Matrix-connected probe sessions when the
/// room connection cap is already exceeded; offline mode keeps cached peers.
fn should_keep_inventory_probe_connection(
    matrix_attached: bool,
    connected_room_peers: usize,
) -> bool {
    !matrix_attached || connected_room_peers <= room_peer_connection_limit()
}

fn schedule_room_seed_inventory_probe_disconnect(
    pending: &mut HashMap<libp2p::PeerId, Instant>,
    peer_id: libp2p::PeerId,
    now: Instant,
) {
    pending.insert(peer_id, now + ROOM_INVENTORY_PROBE_DRAIN_GRACE);
}

fn extend_room_seed_inventory_probe_disconnect(
    pending: &mut HashMap<libp2p::PeerId, Instant>,
    peer_id: &libp2p::PeerId,
    now: Instant,
) -> bool {
    let Some(deadline) = pending.get_mut(peer_id) else {
        return false;
    };
    *deadline = now + ROOM_INVENTORY_PROBE_DRAIN_GRACE;
    true
}

fn peer_has_remaining_connections(num_established: u32) -> bool {
    // Use the count attached to ConnectionClosed rather than querying the Swarm
    // while it is draining a batch of queued close events. The live Swarm view
    // may already reflect later events and can prematurely mark this peer down.
    num_established > 0
}

fn connected_peer_snapshot(
    connected_peers: impl IntoIterator<Item = libp2p::PeerId>,
    matrix_attached: bool,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    peer_directory: &PeerDirectory,
) -> HashSet<String> {
    connected_peers
        .into_iter()
        .filter(|peer_id| {
            peer_is_allowed_in_active_overlay(
                peer_id,
                matrix_attached,
                active_room_peer_ids,
                peer_directory,
            )
        })
        .map(|peer_id| peer_id.to_string())
        .collect()
}

// This helper deliberately publishes three coordinated watch channels from one authoritative snapshot.
#[allow(clippy::too_many_arguments)]
fn refresh_connection_watch_state(
    connected_peers: impl IntoIterator<Item = libp2p::PeerId>,
    matrix_attached: bool,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    peer_directory: &PeerDirectory,
    connected_peer_ids: &mut HashSet<String>,
    peer_connection_details: &mut HashMap<String, (bool, u64)>,
    peer_connection_routes: &mut HashMap<
        libp2p::PeerId,
        HashMap<ConnectionId, (bool, u64)>,
    >,
    network_available_tx: &watch::Sender<bool>,
    connected_peer_ids_tx: &watch::Sender<HashSet<String>>,
    peer_connection_details_tx: &watch::Sender<HashMap<String, (bool, u64)>>,
) {
    let snapshot = connected_peer_snapshot(
        connected_peers,
        matrix_attached,
        active_room_peer_ids,
        peer_directory,
    );
    *connected_peer_ids = snapshot.clone();

    // Route metadata is only meaningful while the corresponding peer remains
    // in the authoritative live snapshot. A peer can remain connected even if
    // route metadata was lost, so its ID must still be published as connected.
    peer_connection_details.retain(|peer_id, _| snapshot.contains(peer_id));
    peer_connection_routes.retain(|peer_id, _| snapshot.contains(&peer_id.to_string()));

    let _ = network_available_tx.send(!snapshot.is_empty());
    let _ = connected_peer_ids_tx.send(snapshot);
    let _ = peer_connection_details_tx.send(peer_connection_details.clone());
}

fn remember_active_room_announcement(
    peer_id: libp2p::PeerId,
    announcement: &discovery::VerifiedAnnouncement,
    owners: &mut HashMap<libp2p::PeerId, String>,
    announcements: &mut HashMap<libp2p::PeerId, discovery::VerifiedAnnouncement>,
) {
    owners.insert(peer_id, announcement.matrix_user_id.clone());
    announcements.insert(peer_id, announcement.clone());
}

fn pending_requests_for_peer(
    peer_id: libp2p::PeerId,
    downloads: &HashMap<String, DownloadState>,
    pending: &HashMap<request_response::OutboundRequestId, PendingFileRequest>,
) -> Vec<PendingFileRequest> {
    let mut transfer_ids: HashSet<String> = downloads.iter()
        .filter(|(_, state)| state.providers.contains(&peer_id))
        .map(|(transfer_id, _)| transfer_id.clone())
        .collect();
    transfer_ids.extend(
        pending.values()
            .filter(|request| request.provider == peer_id)
            .map(|request| request.transfer_id.clone()),
    );

    transfer_ids.into_iter().map(|transfer_id| {
        pending.values()
            .find(|request| request.transfer_id == transfer_id && request.provider == peer_id)
            .map(|request| PendingFileRequest {
                progress: request.progress.clone(),
                transfer_id: transfer_id.clone(),
                provider: peer_id,
                first_chunk: request.first_chunk,
                chunk_count: request.chunk_count,
                started_at: request.started_at,
            })
            .unwrap_or(PendingFileRequest {
                progress: None,
                transfer_id,
                provider: peer_id,
                first_chunk: 0,
                chunk_count: 0,
                started_at: Instant::now(),
            })
    }).collect()
}

type UpnpGateway = igd_next::aio::Gateway<igd_next::aio::tokio::Tokio>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpnpMappingState {
    Missing,
    Existing,
    Managed,
}

impl UpnpMappingState {
    fn label(self) -> &'static str {
        match self {
            Self::Missing => "unavailable",
            Self::Existing => "already configured",
            Self::Managed => "mapped",
        }
    }
}

struct UpnpPortMappings {
    gateway: UpnpGateway,
    local_addr: SocketAddr,
    tcp: UpnpMappingState,
    udp: UpnpMappingState,
}

async fn find_upnp_mapping(
    gateway: &UpnpGateway,
    protocol: igd_next::PortMappingProtocol,
    external_port: u16,
) -> Result<Option<igd_next::PortMappingEntry>> {
    for index in 0..MAX_UPNP_MAPPING_ENTRIES {
        match gateway.get_generic_port_mapping_entry(index).await {
            Ok(entry)
                if entry.external_port == external_port && entry.protocol == protocol =>
            {
                return Ok(Some(entry));
            }
            Ok(_) => {}
            Err(igd_next::GetGenericPortMappingEntryError::SpecifiedArrayIndexInvalid) => {
                return Ok(None);
            }
            Err(error) => {
                return Err(error).context("could not inspect existing UPnP port mappings");
            }
        }
    }

    bail!(
        "router has at least {MAX_UPNP_MAPPING_ENTRIES} UPnP entries; refusing to overwrite an uninspected mapping"
    );
}

async fn ensure_upnp_mapping(
    gateway: &UpnpGateway,
    protocol: igd_next::PortMappingProtocol,
    local_addr: SocketAddr,
) -> Result<UpnpMappingState> {
    if let Some(existing) =
        find_upnp_mapping(gateway, protocol, local_addr.port()).await?
    {
        let maps_to_this_listener = existing.enabled
            && existing.internal_client.parse::<IpAddr>().ok() == Some(local_addr.ip())
            && existing.internal_port == local_addr.port()
            && existing.remote_host.is_empty();

        if maps_to_this_listener {
            if existing.port_mapping_description == UPNP_MAPPING_DESCRIPTION {
                // A prior TheMatrix run may have exited before it could remove
                // its lease. Reassert the finite lease so this process owns it.
                gateway
                    .add_port(
                        protocol,
                        local_addr.port(),
                        local_addr,
                        UPNP_LEASE_DURATION_SECS,
                        UPNP_MAPPING_DESCRIPTION,
                    )
                    .await
                    .context("could not renew the existing TheMatrix UPnP mapping")?;
                return Ok(UpnpMappingState::Managed);
            }

            // Do not take ownership of or delete a user's pre-existing rule.
            return Ok(UpnpMappingState::Existing);
        }

        bail!(
            "external {protocol:?} port {} is already mapped to {}:{}; leaving that router rule unchanged",
            local_addr.port(),
            existing.internal_client,
            existing.internal_port
        );
    }

    gateway
        .add_port(
            protocol,
            local_addr.port(),
            local_addr,
            UPNP_LEASE_DURATION_SECS,
            UPNP_MAPPING_DESCRIPTION,
        )
        .await
        .with_context(|| format!("router refused the UPnP {protocol:?} mapping for port {}", local_addr.port()))?;

    Ok(UpnpMappingState::Managed)
}

impl UpnpPortMappings {
    async fn update_protocol(&mut self, protocol: igd_next::PortMappingProtocol) -> bool {
        let state = match protocol {
            igd_next::PortMappingProtocol::TCP => self.tcp,
            igd_next::PortMappingProtocol::UDP => self.udp,
        };

        if state == UpnpMappingState::Existing {
            return true;
        }

        if state == UpnpMappingState::Managed {
            return match self
                .gateway
                .add_port(
                    protocol,
                    self.local_addr.port(),
                    self.local_addr,
                    UPNP_LEASE_DURATION_SECS,
                    UPNP_MAPPING_DESCRIPTION,
                )
                .await
            {
                Ok(()) => {
                    tracing::debug!(?protocol, port = self.local_addr.port(), "renewed UPnP port mapping");
                    true
                }
                Err(error) => {
                    warn!(%error, ?protocol, port = self.local_addr.port(), "could not renew UPnP port mapping; it remains leased until its current expiry");
                    false
                }
            };
        }

        match ensure_upnp_mapping(&self.gateway, protocol, self.local_addr).await {
            Ok(new_state) => {
                tracing::info!(?protocol, state = new_state.label(), port = self.local_addr.port(), "UPnP mapping state updated");
                match protocol {
                    igd_next::PortMappingProtocol::TCP => self.tcp = new_state,
                    igd_next::PortMappingProtocol::UDP => self.udp = new_state,
                }
                true
            }
            Err(error) => {
                warn!(%error, ?protocol, port = self.local_addr.port(), "UPnP mapping attempt failed");
                false
            }
        }
    }

    async fn refresh(&mut self) -> bool {
        let tcp_ok = self.update_protocol(igd_next::PortMappingProtocol::TCP).await;
        let udp_ok = self.update_protocol(igd_next::PortMappingProtocol::UDP).await;
        tcp_ok && udp_ok
    }

    async fn remove_owned_mappings(&self) {
        for (protocol, state) in [
            (igd_next::PortMappingProtocol::TCP, self.tcp),
            (igd_next::PortMappingProtocol::UDP, self.udp),
        ] {
            if state == UpnpMappingState::Managed {
                if let Err(error) = self.gateway.remove_port(protocol, self.local_addr.port()).await {
                    warn!(%error, ?protocol, port = self.local_addr.port(), "could not remove TheMatrix UPnP mapping during shutdown");
                } else {
                    info!(?protocol, port = self.local_addr.port(), "removed TheMatrix UPnP mapping");
                }
            }
        }
    }
}

fn local_ipv4_for_gateway(gateway_ip: IpAddr) -> Result<Ipv4Addr> {
    let IpAddr::V4(gateway_ip) = gateway_ip else {
        bail!("UPnP gateway did not advertise an IPv4 address");
    };

    // A connected UDP socket asks the OS which interface it would use to
    // reach the router. No packet is sent; the selected address is used as
    // the internal client in the router's port-mapping table.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .context("could not open a UDP socket to identify the LAN interface")?;
    socket
        .connect((gateway_ip, 80))
        .context("could not determine the LAN route to the UPnP gateway")?;
    let IpAddr::V4(local_ip) = socket
        .local_addr()
        .context("could not read the selected LAN interface address")?
        .ip()
    else {
        bail!("selected LAN interface does not have an IPv4 address");
    };

    if local_ip.is_unspecified() || local_ip.is_loopback() {
        bail!("selected LAN interface address is not usable for an UPnP mapping");
    }
    Ok(local_ip)
}

async fn discover_upnp_port_mappings(
    listen_port: u16,
    updates: &broadcast::Sender<String>,
    report_unavailable: bool,
) -> Option<UpnpPortMappings> {
    use igd_next::{SearchOptions, aio::tokio::search_gateway};

    let mut search = SearchOptions::default();
    search.timeout = Some(UPNP_DISCOVERY_TIMEOUT);
    let gateway = match tokio::time::timeout(
        UPNP_DISCOVERY_TIMEOUT + Duration::from_secs(1),
        search_gateway(search),
    )
    .await
    {
        Ok(Ok(gateway)) => gateway,
        Ok(Err(error)) => {
            if report_unavailable {
                info!(%error, "no UPnP IGD gateway found; manual forwarding or relay connectivity remains available");
                let _ = updates.send(format!("UPnP unavailable: {error}. Manual port forwarding or relay connectivity remains available."));
            } else {
                tracing::debug!(%error, "UPnP gateway is still unavailable");
            }
            return None;
        }
        Err(_) => {
            if report_unavailable {
                info!("UPnP gateway discovery timed out; manual forwarding or relay connectivity remains available");
                let _ = updates.send("UPnP gateway discovery timed out. Manual port forwarding or relay connectivity remains available.".to_owned());
            } else {
                tracing::debug!("UPnP gateway discovery is still timing out");
            }
            return None;
        }
    };

    let local_ip = match local_ipv4_for_gateway(gateway.addr.ip()) {
        Ok(local_ip) => local_ip,
        Err(error) => {
            warn!(%error, gateway = %gateway.addr, "could not select the local IPv4 address for UPnP");
            let _ = updates.send(format!("UPnP unavailable: {error}"));
            return None;
        }
    };
    let local_addr = SocketAddr::new(IpAddr::V4(local_ip), listen_port);

    let mut mappings = UpnpPortMappings {
        gateway,
        local_addr,
        tcp: UpnpMappingState::Missing,
        udp: UpnpMappingState::Missing,
    };
    mappings.refresh().await;

    let message = format!(
        "UPnP router {} · TCP {listen_port}: {} · UDP {listen_port}: {}",
        mappings.gateway.addr,
        mappings.tcp.label(),
        mappings.udp.label()
    );
    let _ = updates.send(message);
    info!(
        gateway = %mappings.gateway.addr,
        local = %mappings.local_addr,
        tcp = mappings.tcp.label(),
        udp = mappings.udp.label(),
        "UPnP port mapping discovery completed"
    );

    Some(mappings)
}

// Keep these probes off the swarm event loop. Slow routers must not delay
// listener readiness, transfer responses or shutdown on the phone.
async fn android_discovery(
    port: u16,
    updates: broadcast::Sender<String>,
    routes: mpsc::Sender<AndroidRoute>,
) {
    let mut mappings: Option<UpnpPortMappings> = None;
    let mut renewed = Instant::now();
    let mut first = true;
    loop {
        let refresh_gateway = async {
            if let Some(current) = mappings.as_ref()
                && local_ipv4_for_gateway(current.gateway.addr.ip()).ok().map(IpAddr::V4) != Some(current.local_addr.ip())
            {
                // Do not renew an old LAN's lease through a different interface.
                mappings = None;
            }
            if let Some(current) = mappings.as_mut() {
                if (current.tcp == UpnpMappingState::Missing
                    || current.udp == UpnpMappingState::Missing
                    || renewed.elapsed() >= UPNP_RENEW_INTERVAL)
                    && current.refresh().await
                {
                    renewed = Instant::now();
                }
            } else {
                mappings = discover_upnp_port_mappings(port, &updates, first).await;
                renewed = Instant::now();
            }
            let current = mappings.as_ref()?;
            match current.gateway.get_external_ip().await.ok()? {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            }
        };
        let probe = async {
            let (external, gateway) = tokio::join!(
                discover_external_ipv4(),
                tokio::time::timeout(Duration::from_secs(15), refresh_gateway),
            );
            if let Err(error) = &external {
                warn!(%error, "Android public IPv4 lookup failed; checking gateway and relay routes");
            }
            if gateway.is_err() {
                warn!("Android gateway discovery or refresh timed out");
            }
            external.ok().or_else(|| gateway.ok().flatten().filter(public_candidate))
        };
        let ip = tokio::select! {
            _ = routes.closed() => break,
            ip = probe => ip,
        };
        let route = AndroidRoute {
            ip,
            tcp_mapped: mappings.as_ref().is_some_and(|m| m.tcp != UpnpMappingState::Missing),
            udp_mapped: mappings.as_ref().is_some_and(|m| m.udp != UpnpMappingState::Missing),
        };
        if routes.send(route).await.is_err() {
            break;
        }
        first = false;
        tokio::select! {
            _ = routes.closed() => break,
            _ = tokio::time::sleep(UPNP_RETRY_INTERVAL) => {}
        }
    }
    if let Some(current) = mappings {
        current.remove_owned_mappings().await;
    }
}

#[derive(Clone, Copy, Default)]
struct AndroidRoute {
    ip: Option<Ipv4Addr>,
    tcp_mapped: bool,
    udp_mapped: bool,
}

impl AndroidRoute {
    fn needs_probe_after(self, previous: Self) -> bool {
        self.ip != previous.ip
            || (self.tcp_mapped && !previous.tcp_mapped)
            || (self.udp_mapped && !previous.udp_mapped)
    }
}

fn public_candidate(ip: &Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a != 0 && a < 224 && !ip.is_private() && !ip.is_loopback()
        && !ip.is_link_local() && !ip.is_documentation()
        && !matches!((a, b, c), (100, 64..=127, _) | (198, 18..=19, _) | (192, 0, 0))
}

fn android_direct_candidates(ip: Ipv4Addr, port: u16, peer: libp2p::PeerId) -> Vec<String> {
    vec![
        format!("/ip4/{ip}/tcp/{port}/p2p/{peer}"),
        format!("/ip4/{ip}/udp/{port}/quic-v1/p2p/{peer}"),
    ]
}

struct WorkerChannels {
    identity: Keypair,
    startup_tx: watch::Sender<bool>,
    relay_server_enabled: Arc<AtomicBool>,
    pqc_identity: Arc<PqcIdentity>,
    command_sender: mpsc::Sender<Command>,
    bootstrap_address_tx: watch::Sender<Option<String>>,
    discovery_tx: watch::Sender<Option<u32>>,
    network_available_tx: watch::Sender<bool>,
    connected_peer_ids_tx: watch::Sender<HashSet<String>>,
    blocked_peer_ids_tx: watch::Sender<HashSet<String>>,
    peer_connection_details_tx: watch::Sender<HashMap<String, (bool, u64)>>,
    peer_health_tx: watch::Sender<HashMap<String, PeerHealth>>,
    active_room_id_tx: watch::Sender<Option<String>>,
    seeded_files_tx: watch::Sender<HashMap<String, SeededFile>>,
    provider_peers_tx: watch::Sender<HashMap<String, Vec<String>>>,
    room_seed_inventory_tx: watch::Sender<Vec<RoomSeededFile>>,
    relay_directory_records_tx: watch::Sender<Vec<relay_directory::RelayDirectoryRecord>>,
    #[cfg(feature = "swarm-stress")]
    relay_client_reservations_tx: watch::Sender<usize>,
    #[cfg(feature = "swarm-stress")]
    relay_server_reservations_tx: watch::Sender<usize>,
    #[cfg(feature = "swarm-stress")]
    relay_server_circuits_tx: watch::Sender<usize>,
    #[cfg(feature = "swarm-stress")]
    worker_state_counts_tx: watch::Sender<StressWorkerStateCounts>,
    download_updates: broadcast::Sender<String>,
    transfer_updates: transfer::TransferUpdateHub,
    remote_recipient_updates: watch::Sender<Vec<RemoteRecipientProgress>>,
}

struct ScheduledDownloadRetry {
    offer: FileOffer,
    attempt: u8,
    manual: bool,
    due: Instant,
    dispatched: bool,
}

struct RetryProviderContext {
    updates: broadcast::Sender<String>,
    transfer_updates: transfer::TransferUpdateHub,
    command_sender: mpsc::Sender<Command>,
    provider_peers: watch::Sender<HashMap<String, Vec<String>>>,
    scheduled: std::sync::Mutex<HashMap<String, ScheduledDownloadRetry>>,
    last_failures: std::sync::Mutex<VecDeque<(String, String)>>,
}

impl RetryProviderContext {
    fn schedule_download_retry(&self, offer: FileOffer, attempt: u8, manual: bool, completed_bytes: u64) {
        let mut scheduled = self.scheduled.lock().expect("download retry queue lock");
        let id = offer.transfer_id.clone();
        if let Some(existing) = scheduled.get_mut(&id) {
            // An already enqueued command owns this dispatch. Duplicate
            // failures must not mutate the attempt carried by that command.
            if !existing.dispatched {
                existing.attempt = existing.attempt.max(attempt);
                existing.manual |= manual;
            }
            return;
        }
        if scheduled.len() >= queued_p2p_download_limit().saturating_add(active_p2p_download_limit()).max(1) {
            let _ = self.updates.send(format!("Download retry queue is full for {}; retry manually.", offer.filename));
            let _ = self.transfer_updates.send(transfer::TransferProgress {
                transfer_id: id,
                origin_room_id: offer.origin_room_id,
                filename: offer.filename,
                direction: transfer::TransferDirection::Incoming,
                phase: transfer::TransferPhase::Failed,
                completed_bytes,
                total_bytes: offer.total_bytes,
                provider_count: Some(0),
                sha256: None,
            });
            return;
        }
        scheduled.insert(id, ScheduledDownloadRetry {
            offer, attempt, manual, due: Instant::now() + LOOKUP_RETRY_DELAY, dispatched: false,
        });
    }

    fn dispatch_due_download_retries(&self, now: Instant) {
        let mut scheduled = self.scheduled.lock().expect("download retry queue lock");
        let mut due: Vec<_> = scheduled.iter().filter(|(_, retry)| !retry.dispatched && retry.due <= now)
            .map(|(id, retry)| (retry.due, id.clone())).collect();
        due.sort_unstable();
        for (_, id) in due.into_iter().take(16) {
            let Some(retry) = scheduled.get(&id) else { continue; };
            // Never await a send into the worker's own command channel. A full
            // channel retains the intent for the next tick rather than losing it.
            if self.command_sender.try_send(Command::DispatchDownloadRetry {
                transfer_id: id.clone(), due: retry.due,
            }).is_err() {
                break;
            }
            if let Some(retry) = scheduled.get_mut(&id) {
                retry.dispatched = true;
            }
        }
    }

    fn take_download_retry(&self, id: &str) -> Option<ScheduledDownloadRetry> {
        self.scheduled.lock().expect("download retry queue lock").remove(id)
    }

    fn take_dispatched_retry(&self, id: &str, due: Instant) -> Option<ScheduledDownloadRetry> {
        let mut scheduled = self.scheduled.lock().expect("download retry queue lock");
        if scheduled.get(id).is_some_and(|retry| retry.dispatched && retry.due == due) {
            scheduled.remove(id)
        } else {
            None
        }
    }

    fn record_file_failure(&self, request: &PendingFileRequest, reason: &str) {
        let mut history = self.last_failures.lock().expect("file failure history lock");
        if let Some(index) = history.iter().position(|(id, _)| id == &request.transfer_id) {
            history.remove(index);
        }
        if history.len() >= 1024 {
            history.pop_front();
        }
        history.push_back((request.transfer_id.clone(), format!(
            "provider={} first_chunk={} chunk_count={} age_ms={} {} reason={reason}",
            request.provider, request.first_chunk, request.chunk_count, request.started_at.elapsed().as_millis(),
            file_request_stage(request, Instant::now())
        )));
    }
}

struct BootstrapRouting<'a> {
    swarm: &'a mut libp2p::Swarm<Behaviour>,
    peer_directory: &'a mut PeerDirectory,
    bootstrap_ids: &'a mut Vec<libp2p::PeerId>,
    dialing_peer_ids: &'a mut HashSet<libp2p::PeerId>,
    bootstrap_addresses: &'a mut HashMap<libp2p::PeerId, Vec<Multiaddr>>,
    relay_addresses: &'a mut HashMap<libp2p::PeerId, Multiaddr>,
    relay_load_by_peer: &'a mut HashMap<libp2p::PeerId, discovery::RelayLoad>,
    relay_reservation_backoff: &'a mut HashMap<libp2p::PeerId, RelayReservationRetry>,
    relay_reservations: &'a mut HashSet<libp2p::PeerId>,
    accepted_relay_reservations: &'a mut HashSet<libp2p::PeerId>,
    active_relay_peer: &'a mut Option<libp2p::PeerId>,
    active_relay_address: &'a mut Option<Multiaddr>,
    relay_reservation_listeners: &'a mut HashMap<libp2p::core::transport::ListenerId, libp2p::PeerId>,
    #[cfg(feature = "swarm-stress")]
    stress_forced_peer_dial_addresses: &'a HashMap<libp2p::PeerId, Vec<Multiaddr>>,
}

impl BootstrapRouting<'_> {
    fn add_address(
        &mut self,
        address: &str,
        ttl: u64,
        manually_trusted: bool,
        relay_eligible: bool,
    ) -> Result<bool> {
        let (transport_address, peer_id) = split_peer_address(address)?;
        if peer_id == *self.swarm.local_peer_id()
            || self.peer_directory.is_blocked(&peer_id.to_string())
        {
            return Ok(false);
        }
        #[cfg(feature = "swarm-stress")]
        if !stress_forced_route_allows_address(
            &transport_address,
            self.stress_forced_peer_dial_addresses.get(&peer_id).map(Vec::as_slice),
        ) {
            tracing::debug!(%peer_id, %transport_address, "ignored bootstrap route outside the stress-pinned address set");
            return Ok(false);
        }

        if !self.peer_directory.remember(address, ttl) {
            bail!("peer directory could not retain the bootstrap address");
        }
        if manually_trusted
            && !self.peer_directory.mark_explicit_bootstrap(&peer_id.to_string())
        {
            bail!("peer directory could not persist explicit bootstrap trust");
        }
        if let Some(admission) = self.swarm.behaviour_mut().peer_admission.as_mut() {
            admission.allow_peer(peer_id);
        }

        let is_relayed = is_relay_circuit_address(&transport_address);
        // Keep the signed address in PeerDirectory for policy changes and
        // reconnect diagnostics, but expose only circuits to the active routing
        // table when relay-only mode is enabled. Direct relay-server addresses
        // are retained separately below for reservation control traffic.
        if !self.swarm.behaviour().route_policy.relay_only() || is_relayed {
            let known_addresses = self.bootstrap_addresses.entry(peer_id).or_default();
            if !known_addresses.contains(&transport_address) {
                known_addresses.push(transport_address.clone());
                self.swarm.behaviour_mut().kademlia.add_address(&peer_id, transport_address.clone());
            }
        }

        // Keep a direct route as a potential relay server even when the same
        // peer also advertises one or more relay-circuit addresses. Explicitly
        // trusted operator bootstraps can be inspected as HOP candidates too.
        let relay_server_candidate = relay_eligible
            || self.peer_directory.is_explicit_bootstrap(&peer_id.to_string());
        if relay_server_candidate {
            self.swarm.behaviour_mut().route_policy.direct_control_peers.insert(peer_id);
        }
        if !is_relayed && relay_server_candidate {
            let relay_address = transport_address.clone().with(Protocol::P2p(peer_id));
            let changed = self.relay_addresses
                .insert(peer_id, relay_address.clone())
                .is_some_and(|previous| previous != relay_address);
            if changed {
                clear_relay_reservations_for_peer(
                    self.swarm,
                    self.relay_reservation_listeners,
                    self.relay_reservations,
                    self.accepted_relay_reservations,
                    self.active_relay_peer,
                    self.active_relay_address,
                    peer_id,
                );
            }

        }

        let is_room_peer = self.peer_directory.is_room_trusted(&peer_id.to_string());
        let connected_room_peers = self.swarm.connected_peers()
            .filter(|known| self.peer_directory.is_room_trusted(&known.to_string()))
            .count();
        let dialing_room_peers = self.dialing_peer_ids.iter()
            .filter(|known| self.peer_directory.is_room_trusted(&known.to_string()))
            .count();
        let connection_slot_available = !is_room_peer
            || connected_room_peers + dialing_room_peers < room_peer_connection_limit();
        if (!self.swarm.behaviour().route_policy.relay_only() || is_relayed || relay_server_candidate)
            && !self.swarm.is_connected(&peer_id)
            && !self.dialing_peer_ids.contains(&peer_id)
            && connection_slot_available
        {
            match self.swarm.dial(address.parse::<Multiaddr>()
                .context("invalid announced bootstrap multiaddress")?)
            {
                Ok(_) => {
                    self.peer_directory.mark_dialing(&peer_id.to_string(), unix_time());
                    if !self.bootstrap_ids.contains(&peer_id) { self.bootstrap_ids.push(peer_id); }
                    self.dialing_peer_ids.insert(peer_id);
                    info!(%peer_id, relayed = is_relayed, "dialing peer discovered in encrypted Matrix room");
                }
                Err(error) => {
                    self.peer_directory.mark_failed(&peer_id.to_string());
                    tracing::debug!(%error, %peer_id, "could not dial announced bootstrap peer");
                }
            }
        }
        if !is_relayed && relay_server_candidate {
            self.reserve_after_dial(peer_id);
        }
        Ok(true)
    }

    fn reserve_after_dial(&mut self, peer: libp2p::PeerId) {
        if let Some(address) = self.relay_addresses.get(&peer) {
            request_relay_listener(
                self.swarm, peer, address, self.relay_load_by_peer,
                self.relay_reservation_backoff, self.relay_reservations,
                self.relay_reservation_listeners,
            );
        }
    }

    fn replace_room_announcement(
        &mut self,
        announcement: &discovery::VerifiedAnnouncement,
        room_id: &str,
        now: u64,
    ) -> Result<Option<libp2p::PeerId>> {
        if announcement.kind != discovery::AnnouncementKind::Announce {
            return Ok(None);
        }
        let peer_id = announcement.peer_id.parse::<libp2p::PeerId>()
            .context("Matrix announcement contains an invalid Peer ID")?;
        if peer_id == *self.swarm.local_peer_id()
            || self.peer_directory.is_blocked(&announcement.peer_id)
        {
            return Ok(None);
        }
        let ttl = announcement.expires_at.saturating_sub(now);
        if ttl == 0 {
            return Ok(None);
        }

        let mut parsed = Vec::with_capacity(announcement.addresses.len());
        for address in &announcement.addresses {
            let (transport, address_peer) = split_peer_address(address)?;
            if address_peer != peer_id {
                bail!("signed Matrix address does not match its Peer ID");
            }
            parsed.push((address.clone(), transport));
        }
        let complete_addresses: Vec<String> = parsed.iter()
            .map(|(address, _)| address.clone()).collect();
        let offers_relay_service = announcement.capabilities.iter()
            .any(|capability| capability == "relay");
        let relay_only_mode = self.swarm.behaviour().route_policy.relay_only();
        let routing_parsed = parsed.iter()
            .filter(|(_, address)| {
                let relay_only_allows_address =
                    !relay_only_mode || is_relay_circuit_address(address);
                #[cfg(feature = "swarm-stress")]
                {
                    relay_only_allows_address && stress_forced_route_allows_address(
                        address,
                        self.stress_forced_peer_dial_addresses.get(&peer_id).map(Vec::as_slice),
                    )
                }
                #[cfg(not(feature = "swarm-stress"))]
                {
                    relay_only_allows_address
                }
            })
            .cloned()
            .collect::<Vec<_>>();
        if !self.peer_directory.replace_addresses(&announcement.peer_id, &complete_addresses, ttl) {
            return Ok(None);
        }
        // This announcement has already been signature-checked and is only
        // delivered by Matrix for a locally authorized user who is joined in
        // the selected room. Record trust locally without creating a permanent
        // operator-added bootstrap exception.
        if !self.peer_directory.mark_room_trusted(&announcement.peer_id)
            || !self.peer_directory.set_room_authorization_with_signed_announcement(
                &announcement.peer_id,
                room_id,
                &announcement.matrix_user_id,
                announcement.issued_at,
                announcement.expires_at,
                &announcement.capabilities,
                &announcement.signed_announcement,
            )
        {
            return Ok(None);
        }

        if let Some(admission) = self.swarm.behaviour_mut().peer_admission.as_mut() {
            admission.allow_peer(peer_id);
        }
        if offers_relay_service || self.peer_directory.is_explicit_bootstrap(&peer_id.to_string()) {
            self.swarm.behaviour_mut().route_policy.direct_control_peers.insert(peer_id);
        } else {
            self.swarm.behaviour_mut().route_policy.direct_control_peers.remove(&peer_id);
        }
        let new_transport_addresses: Vec<Multiaddr> =
            routing_parsed.iter().map(|(_, address)| address.clone()).collect();
        let old_transport_addresses = self.bootstrap_addresses
            .insert(peer_id, new_transport_addresses.clone())
            .unwrap_or_default();
        for stale in old_transport_addresses.iter()
            .filter(|address| !new_transport_addresses.contains(address))
        {
            self.swarm.behaviour_mut().kademlia.remove_address(&peer_id, stale);
        }
        for address in &new_transport_addresses {
            self.swarm.behaviour_mut().kademlia.add_address(&peer_id, address.clone());
        }

        // Keep signed load telemetry scoped to this selected-room relay record.
        // Missing data from pre-balancing clients restores health/RTT fallback.
        if offers_relay_service {
            if let Some(load) = announcement.relay_load {
                self.relay_load_by_peer.insert(peer_id, load);
            } else {
                self.relay_load_by_peer.remove(&peer_id);
            }
        } else {
            self.relay_load_by_peer.remove(&peer_id);
        }
        // A relay's direct HOP endpoint is still needed to reserve and maintain
        // upstream circuits, even when ordinary room-peer routes are circuit-only.
        let direct_address = parsed.iter().map(|(_, address)| address).find(|address| {
            !is_relay_circuit_address(address)
        });
        if let Some(direct_address) = direct_address.filter(|_| offers_relay_service) {
            let relay_address = direct_address.clone().with(Protocol::P2p(peer_id));
            let changed = self.relay_addresses
                .insert(peer_id, relay_address.clone())
                .is_some_and(|previous| previous != relay_address);
            if changed {
                clear_relay_reservations_for_peer(
                    self.swarm,
                    self.relay_reservation_listeners,
                    self.relay_reservations,
                    self.accepted_relay_reservations,
                    self.active_relay_peer,
                    self.active_relay_address,
                    peer_id,
                );
            }

        } else {
            self.relay_addresses.remove(&peer_id);
            self.relay_load_by_peer.remove(&peer_id);
            clear_relay_reservations_for_peer(
                self.swarm,
                self.relay_reservation_listeners,
                self.relay_reservations,
                self.accepted_relay_reservations,
                self.active_relay_peer,
                self.active_relay_address,
                peer_id,
            );
        }

        let connected_room_peers = self.swarm.connected_peers()
            .filter(|known| self.peer_directory.is_room_trusted(&known.to_string()))
            .count();
        let dialing_room_peers = self.dialing_peer_ids.iter()
            .filter(|known| self.peer_directory.is_room_trusted(&known.to_string()))
            .count();
        if !routing_parsed.is_empty()
            && connected_room_peers + dialing_room_peers < room_peer_connection_limit()
            && !self.swarm.is_connected(&peer_id)
            && !self.dialing_peer_ids.contains(&peer_id)
        {
            // Give libp2p every signed address for this peer in one dial
            // operation. In particular, the addresses after the first one
            // are independent relay standbys; attempting only the first route
            // here would make advertised redundancy ineffective on failure.
            let dial_addresses = routing_parsed.iter()
                .map(|(_, address)| address.clone())
                .collect::<Vec<_>>();
            #[cfg(feature = "swarm-stress")]
            let forced_route = self.stress_forced_peer_dial_addresses.contains_key(&peer_id);
            #[cfg(not(feature = "swarm-stress"))]
            let forced_route = false;
            if forced_route && dial_addresses.is_empty() {
                // An empty pin means this worker is not allowed to initiate
                // the connection; the other endpoint owns the one-way dial.
                return Ok(Some(peer_id));
            }
            let dial_builder = libp2p::swarm::dial_opts::DialOpts::peer_id(peer_id)
                .condition(libp2p::swarm::dial_opts::PeerCondition::Disconnected)
                .addresses(dial_addresses);
            let dial_opts = if relay_only_mode || forced_route {
                // Do not let behaviour address providers append a direct route
                // outside the stress-only allowlist or relay-only policy.
                dial_builder.build()
            } else {
                dial_builder.extend_addresses_through_behaviour().build()
            };
            match self.swarm.dial(dial_opts) {
                Ok(_) => {
                    self.peer_directory.mark_dialing(&peer_id.to_string(), now);
                    if !self.bootstrap_ids.contains(&peer_id) { self.bootstrap_ids.push(peer_id); }
                    self.dialing_peer_ids.insert(peer_id);
                    info!(
                        %peer_id,
                        routes = routing_parsed.len(),
                        relay_only_mode,
                        "started peer dial across signed peer routes"
                    );
                }
                Err(error) => {
                    tracing::debug!(%error, %peer_id, "could not start dial across signed peer routes");
                }
            }
        }
        self.reserve_after_dial(peer_id);
        Ok(Some(peer_id))
    }

    fn withdraw_room_peer(&mut self, peer_id: libp2p::PeerId) -> bool {
        let manually_trusted = self.peer_directory.records()
            .any(|record| record.peer_id == peer_id.to_string()
                && record.trust == crate::peer_manager::TrustLevel::Trusted);
        if manually_trusted {
            return false;
        }
        self.peer_directory.withdraw(&peer_id.to_string());
        self.swarm.behaviour_mut().route_policy.direct_control_peers.remove(&peer_id);
        self.swarm.behaviour_mut().route_policy.required.remove(&peer_id);
        self.bootstrap_ids.retain(|known| *known != peer_id);
        self.dialing_peer_ids.remove(&peer_id);
        self.relay_addresses.remove(&peer_id);
        self.relay_load_by_peer.remove(&peer_id);
        clear_relay_reservations_for_peer(
            self.swarm,
            self.relay_reservation_listeners,
            self.relay_reservations,
            self.accepted_relay_reservations,
            self.active_relay_peer,
            self.active_relay_address,
            peer_id,
        );
        if let Some(addresses) = self.bootstrap_addresses.remove(&peer_id) {
            for address in addresses {
                self.swarm.behaviour_mut().kademlia.remove_address(&peer_id, &address);
            }
        }
        self.swarm.behaviour_mut().kademlia.remove_peer(&peer_id);
        info!(%peer_id, "revoking Matrix room peer admission and closing its P2P connections");
        if let Some(admission) = self.swarm.behaviour_mut().peer_admission.as_mut() {
            admission.disallow_peer(peer_id);
        }
        let _ = self.swarm.disconnect_peer_id(peer_id);
        true
    }
}


/// When enabled, only peers admitted through verified Matrix room discovery or
/// explicit operator bootstrap entries may connect to this relay node. The gate
/// applies to all libp2p connections because Relay v2 has no per-reservation
/// Matrix-membership callback.
fn relay_room_admission_required(relay_server_enabled: bool) -> bool {
    relay_server_enabled && crate::config::current().relay.require_room_members
}

/// libp2p's current relay behaviour rejects a new reservation only when the
/// existing active count is strictly greater than this threshold. Translate
/// the user-facing maximum into that threshold so configured N means N active
/// reservations, not N + 1.
fn libp2p_reservation_peer_threshold(configured_max: usize) -> usize {
    configured_max.saturating_sub(1)
}

/// Relay server service is selected per worker startup mode. Circuit Relay v2
/// does not enforce Matrix room membership, so the caller installs the peer
/// admission policy and this function keeps resource limits bounded. Relay-client
/// behavior remains available whether or not local relay serving is enabled.
fn relay_server_config(
    relay_capacity_enabled: bool,
    relay_server_runtime_enabled: Arc<AtomicBool>,
) -> relay::Config {
    let settings = &crate::config::current().relay;
    let enabled = relay_capacity_enabled;
    let max_reservations = settings.max_reservations;
    let max_reservations_per_peer = settings.max_reservations_per_peer;
    let max_circuits = settings.max_circuits;
    let max_circuits_per_peer = settings.max_circuits_per_peer;
    let max_circuit_seconds = settings.max_circuit_seconds;
    let max_circuit_bytes = settings.max_circuit_bytes;
    let reservations_per_minute = settings.reservations_per_minute;
    let circuits_per_minute = settings.circuits_per_minute;
    let reservations_enabled = enabled && max_reservations > 0;

    info!(
        enabled,
        max_reservations,
        max_reservations_per_peer,
        max_circuits,
        max_circuit_seconds,
        max_circuit_bytes,
        reservations_per_minute,
        circuits_per_minute,
        "configured Circuit Relay v2 resource and abuse-rate policy"
    );

    let config = relay::Config {
        max_reservations: if reservations_enabled { max_reservations } else { 0 },
        max_reservations_per_peer: if reservations_enabled {
            libp2p_reservation_peer_threshold(max_reservations_per_peer)
        } else {
            0
        },
        max_circuits: if enabled { max_circuits } else { 0 },
        max_circuits_per_peer: if enabled { max_circuits_per_peer } else { 0 },
        max_circuit_duration: Duration::from_secs(max_circuit_seconds.max(1)),
        max_circuit_bytes,
        ..Default::default()
    };
    let mut config = if enabled {
        config
            .reservation_rate_per_peer(
                std::num::NonZeroU32::new(reservations_per_minute).expect("clamped to non-zero"),
                Duration::from_secs(60),
            )
            .circuit_src_per_peer(
                std::num::NonZeroU32::new(circuits_per_minute).expect("clamped to non-zero"),
                Duration::from_secs(60),
            )
    } else {
        config
    };

    // The Relay behaviour is constructed once with its bounded capacity so an
    // offline transition never rebuilds the Swarm. These runtime gates keep
    // pre-armed HOP/STOP handlers from accepting reservations or circuits until
    // relay serving is actually enabled for the current mode.
    let reservation_gate = relay_server_runtime_enabled.clone();
    config.reservation_rate_limiters.push(Box::new(move |
        _peer_id: libp2p::PeerId,
        _remote_addr: &Multiaddr,
        _now: Instant,
    | {
        reservation_gate.load(Ordering::Acquire)
    }));
    let circuit_gate = relay_server_runtime_enabled;
    config.circuit_src_rate_limiters.push(Box::new(move |
        _peer_id: libp2p::PeerId,
        _remote_addr: &Multiaddr,
        _now: Instant,
    | {
        circuit_gate.load(Ordering::Acquire)
    }));
    config
}

fn worker_behaviour(
    key: &Keypair,
    relay_client: relay::client::Behaviour,
    relay_config: relay::Config,
    initial_allowed_peers: &[libp2p::PeerId],
    initial_direct_control_peers: HashSet<libp2p::PeerId>,
) -> Behaviour {
    let peer_id = key.public().to_peer_id();
    Behaviour {
        route_policy: RelayRoutePolicy { direct_control_peers: initial_direct_control_peers, ..Default::default() },
        kademlia: kademlia_behaviour(peer_id),
        ping: ping::Behaviour::new(ping::Config::new().with_interval(P2P_PING_INTERVAL).with_timeout(P2P_PING_TIMEOUT)),
        recipient_progress: request_response::json::Behaviour::<RecipientProgressRequest, RecipientProgressResponse>::new(
            [(
                StreamProtocol::new(RECIPIENT_PROGRESS_PROTOCOL),
                request_response::ProtocolSupport::Full,
            )],
            request_response::Config::default(),
        ),
        seed_inventory: request_response::Behaviour::with_codec(
            InventoryCodec::default(),
            [(
                StreamProtocol::new(SEED_INVENTORY_PROTOCOL),
                request_response::ProtocolSupport::Full,
            )],
            request_response::Config::default()
                .with_request_timeout(SEED_INVENTORY_REQUEST_TIMEOUT)
                .with_max_concurrent_streams(SEED_INVENTORY_MAX_CONCURRENT_STREAMS),
        ),
        inventory_push: request_response::json::Behaviour::new(
            [(StreamProtocol::new(INVENTORY_PUSH_PROTOCOL), request_response::ProtocolSupport::Full)],
            request_response::Config::default().with_request_timeout(INVENTORY_PUSH_DEADLINE)
                .with_max_concurrent_streams(INVENTORY_PUSH_MAX_SESSIONS),
        ),
        relay_directory: request_response::Behaviour::with_codec(
            HttpCodec,
            [(
                StreamProtocol::new(relay_directory::PROTOCOL),
                request_response::ProtocolSupport::Full,
            )],
            request_response::Config::default()
                .with_request_timeout(Duration::from_secs(20))
                .with_max_concurrent_streams(8),
        ),
        file_transfer: request_response::Behaviour::with_codec(
            FileTransferCodec::default(),
            [
                (
                    StreamProtocol::new(FILE_TRANSFER_PROTOCOL_V4),
                    request_response::ProtocolSupport::Full,
                ),
                (
                    StreamProtocol::new(FILE_TRANSFER_PROTOCOL_V3),
                    request_response::ProtocolSupport::Full,
                ),
                (
                    StreamProtocol::new(FILE_TRANSFER_PROTOCOL_V2),
                    request_response::ProtocolSupport::Full,
                ),
            ],
            request_response::Config::default()
                // The worker enforces inactivity. Keep a separate absolute limit
                // for streams that only trickle bytes indefinitely.
                .with_request_timeout(Duration::from_secs(5 * 60)),
        ),
        autonat: autonat::Behaviour::new(peer_id, autonat::Config::default()),
        dcutr: dcutr::Behaviour::new(peer_id),
        identify: identify::Behaviour::new(
            identify::Config::new(IDENTIFY_PROTOCOL.to_owned(), key.public())
                .with_agent_version(format!("TheMatrix/{}", env!("CARGO_PKG_VERSION"))),
        ),
        relay_client,
        relay_server: relay::Behaviour::new(peer_id, relay_config),
        peer_admission: {
            let mut admission = libp2p::allow_block_list::Behaviour::<libp2p::allow_block_list::AllowedPeers>::default();
            for peer in initial_allowed_peers {
                admission.allow_peer(*peer);
            }
            Toggle::from(Some(admission))
        },
    }
}

// The worker owns several independent channels and state domains; keeping
// the listener-only startup toggle explicit avoids mixing it into production config.
#[allow(clippy::too_many_arguments)]
async fn run_node(
    listen_port: u16,
    mut matrix: Option<MatrixController>,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
    offline_auto_download: bool,
    network: WorkerNetwork,
    port_reservation: Option<StressListenerReservation>,
    mut commands: mpsc::Receiver<Command>,
    channels: WorkerChannels,
) -> Result<()> {
    let WorkerChannels {
        identity,
        startup_tx,
        command_sender,
        bootstrap_address_tx,
        discovery_tx,
        network_available_tx,
        connected_peer_ids_tx,
        blocked_peer_ids_tx,
        peer_connection_details_tx,
        peer_health_tx,
        active_room_id_tx,
        seeded_files_tx,
        provider_peers_tx,
        room_seed_inventory_tx,
        relay_directory_records_tx,
        #[cfg(feature = "swarm-stress")]
        relay_client_reservations_tx,
        #[cfg(feature = "swarm-stress")]
        relay_server_reservations_tx,
        #[cfg(feature = "swarm-stress")]
        relay_server_circuits_tx,
        #[cfg(feature = "swarm-stress")]
        worker_state_counts_tx,
        download_updates,
        transfer_updates,
        remote_recipient_updates,
        relay_server_enabled: relay_server_enabled_state,
        pqc_identity,
    } = channels;
    let mut relay_server_enabled = relay_server_enabled_state.load(Ordering::Acquire);
    let retry_context = RetryProviderContext {
        updates: download_updates.clone(),
        transfer_updates: transfer_updates.clone(),
        command_sender: command_sender.clone(),
        provider_peers: provider_peers_tx.clone(),
        scheduled: std::sync::Mutex::new(HashMap::new()),
        last_failures: std::sync::Mutex::new(VecDeque::new()),
    };

    let mut peer_directory = PeerDirectory::load(&data_dir).await
        .context("could not load peer discovery cache")?;
    let mut provider_catalog = ProviderCatalog::load(&data_dir).await
        .context("could not load persistent P2P provider catalog")?;
    let restored_providers = provider_catalog.restore().await;
    let mut idle_catalog = Some(provider_catalog);
    let mut catalog_write: Option<tokio::task::JoinHandle<(ProviderCatalog, Command)>> = None;
    let _ = seeded_files_tx.send(
        restored_providers.iter().map(|(offer, _)| (
            offer.transfer_id.clone(),
            SeededFile {
                transfer_id: offer.transfer_id.clone(),
                sha256: offer.sha256.clone(),
                protocol_version: offer.protocol_version,
                filename: offer.filename.clone(),
                total_bytes: offer.total_bytes,
                download_path: None,
            },
        )).collect(),
    );
    info!(count = restored_providers.len(), "restored persistent encrypted P2P provider snapshots");
    let _ = blocked_peer_ids_tx.send(peer_directory.blocked_peer_ids());
    let relay_member_gate = relay_room_admission_required(relay_server_enabled || network.sdk_policy().is_some());
    let cached_room_id = if matrix.is_none() {
        peer_directory.active_room_id().map(str::to_owned)
    } else {
        None
    };
    let cached_room_records = if matrix.is_none() {
        peer_directory.room_records(cached_room_id.as_deref(), unix_time())
    } else {
        Vec::new()
    };
    let _ = active_room_id_tx.send(cached_room_id.clone());
    // Keep the allow-list behaviour installed for the lifetime of the swarm.
    // That lets an offline-started worker tighten admission immediately when
    // Matrix attaches instead of waiting for connections to finish and then
    // disconnecting peers outside the selected room.
    let peer_admission_enabled = true;
    let now = unix_time();
    let initial_allowed_peers: Vec<libp2p::PeerId> = peer_directory.records()
        .filter(|record| should_admit_cached_peer_at_startup(
            matrix.is_some(),
            relay_member_gate,
            record.explicit_bootstrap,
            record.trust == crate::peer_manager::TrustLevel::RoomTrusted,
            record.trust == crate::peer_manager::TrustLevel::Blocked,
            record.is_expired(now) && !(matrix.is_none() && cached_room_id.as_deref()
                .is_some_and(|room_id| peer_directory.is_cached_room_member(&record.peer_id, room_id))),
        ))
        .filter(|record| {
            record.explicit_bootstrap
                || cached_room_id.as_deref().is_some_and(|room_id| {
                    peer_directory.is_cached_room_member(&record.peer_id, room_id)
                })
        })
        .filter(|record| !record.addresses.is_empty())
        .filter_map(|record| record.peer_id.parse().ok())
        .collect();
    info!(
        relay_member_gate,
        peer_admission_enabled,
        initial_allowed_peers = initial_allowed_peers.len(),
        "configured libp2p connection admission"
    );
    let cached_addresses: Vec<String> = peer_directory.records()
        .filter(|record| record.explicit_bootstrap
            || cached_room_id.as_deref().is_some_and(|room_id| {
                peer_directory.is_cached_room_member(&record.peer_id, room_id)
            }))
        .flat_map(|record| record.addresses.iter().cloned()).collect();
    // Queue cached peers asynchronously: filling the command channel before
    // the swarm enters its select loop would otherwise deadlock startup.
    let cached_command_sender = command_sender.clone();
    tokio::spawn(async move {
        for address in cached_addresses {
            if cached_command_sender.send(Command::AddCachedBootstrap(address)).await.is_err() {
                break;
            }
        }
    });

    // A discovered public address is only a candidate until AutoNAT verifies it.
    // Unit integration tests bypass this external lookup and inject a local
    // public-NAT assumption so they can exercise the real provider path offline.
    // Only real Android workers opt into desktop reachability. Host bindings,
    // iOS and isolated stress workers retain the mobile client policy.
    let android = network.android_device(cfg!(target_os = "android"));
    let mobile_policy = network.sdk_policy();
    let mobile = mobile_policy.is_some();
    let can_promote = network.can_promote(cfg!(target_os = "android"));
    let live_mobile_policy = mobile_policy.map(std::sync::atomic::AtomicBool::new);
    let relay_only = || live_mobile_policy.as_ref().map_or_else(
        crate::config::relay_only_mode_enabled,
        |value| value.load(std::sync::atomic::Ordering::Relaxed),
    );
    let skip_desktop_setup = !network.desktop_setup();
    let candidate_address = if skip_desktop_setup {
        None
    } else {
        match discover_external_address(listen_port).await {
            Ok(address) => Some(address),
            Err(error) => {
                warn!(%error, "could not discover a public dial candidate; relay and Matrix fallback remain available");
                None
            }
        }
    };

    let initial_direct_control_peers = peer_directory.records()
        .filter(|record| record.explicit_bootstrap || record.capabilities.iter().any(|capability| capability == "relay"))
        .filter_map(|record| record.peer_id.parse::<libp2p::PeerId>().ok())
        .filter(|peer| initial_allowed_peers.contains(peer))
        .collect::<HashSet<_>>();
    // Keep TCP for compatibility and add QUIC so DCUtR can try either
    // transport when peers are behind NAT or restrictive firewalls.
    let mut swarm = SwarmBuilder::with_existing_identity(identity.clone())
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )?
        .with_quic()
        .with_relay_client(noise::Config::new, yamux::Config::default)?
        .with_behaviour(|key, relay_client| {
            // Mobile can opt in during a session. Both admission gates stay
            // closed until then, without rebuilding the swarm on a change.
            let relay_capacity_enabled = mobile || relay_server_enabled
                || crate::config::current().relay.offline_server_enabled;
            let relay_config = relay_server_config(
                relay_capacity_enabled,
                relay_server_enabled_state.clone(),
            );

            worker_behaviour(key, relay_client, relay_config, &initial_allowed_peers, initial_direct_control_peers)
        })?
        .with_swarm_config(|config| {
            config
                .with_idle_connection_timeout(P2P_IDLE_CONNECTION_TIMEOUT)
                .with_max_negotiating_inbound_streams(P2P_MAX_NEGOTIATING_INBOUND_STREAMS)
        })
        .build();

    swarm.behaviour_mut().route_policy.mobile_relay_only = mobile_policy;
    swarm.behaviour_mut().kademlia.set_mode(Some(kad::Mode::Client));
    // The stress harness keeps both sockets reserved during directory,
    // identity, and Swarm setup. Release them only just before libp2p binds.
    drop(port_reservation);
    let test_assume_public = {
        #[cfg(test)]
        { network == WorkerNetwork::LoopbackTest }
        #[cfg(not(test))]
        { false }
    };
    let loopback_only = !matches!(
        network, WorkerNetwork::Production | WorkerNetwork::DesktopSdk { .. } | WorkerNetwork::Mobile { loopback_only: false, .. }
    );
    let listen_ip = if loopback_only { "127.0.0.1" } else { "0.0.0.0" };
    let listen_addresses = [
        format!("/ip4/{listen_ip}/tcp/{listen_port}"),
        format!("/ip4/{listen_ip}/udp/{listen_port}/quic-v1"),
    ];
    for address in listen_addresses {
        let multiaddr: Multiaddr = address.parse()
            .context("could not construct an IPv4 DHT listen address")?;
        swarm.listen_on(multiaddr)
            .with_context(|| format!("could not bind required IPv4 DHT listener {address}"))?;
    }

    let enable_ipv6 = crate::config::current().network.enable_ipv6;
    if enable_ipv6 && !loopback_only {
        for address in [
            format!("/ip6/::/tcp/{listen_port}"),
            format!("/ip6/::/udp/{listen_port}/quic-v1"),
        ] {
            match address.parse::<Multiaddr>() {
                Ok(multiaddr) => match swarm.listen_on(multiaddr) {
                    Ok(_) => info!(%address, "enabled IPv6 DHT listener"),
                    Err(error) => warn!(%address, %error, "IPv6 listener unavailable; IPv4 and relay paths remain active"),
                },
                Err(error) => warn!(%address, %error, "could not parse optional IPv6 listener"),
            }
        }
    }

    let mut bootstrap_ids = Vec::new();
    let mut dialing_peer_ids = HashSet::<libp2p::PeerId>::new();
    let mut intentionally_closed_routes = HashSet::<ConnectionId>::new();
    let mut active_room_id: Option<String> = cached_room_id.clone();
    let mut active_room_peer_ids = cached_room_records.iter()
        .filter_map(|record| record.peer_id.parse::<libp2p::PeerId>().ok())
        .collect::<HashSet<_>>();
    let mut active_room_peer_owners = cached_room_records.iter()
        .filter_map(|record| Some((
            record.peer_id.parse::<libp2p::PeerId>().ok()?,
            record.matrix_user_id.clone()?,
        )))
        .collect::<HashMap<_, _>>();
    let active_room_announcements = cached_room_records.iter()
        .filter_map(|record| Some((
            record.peer_id.parse::<libp2p::PeerId>().ok()?,
            discovery::VerifiedAnnouncement {
                matrix_user_id: record.matrix_user_id.clone()?,
                peer_id: record.peer_id.clone(),
                kind: discovery::AnnouncementKind::Announce,
                addresses: record.addresses.clone(),
                capabilities: record.capabilities.clone(),
                issued_at: record.room_issued_at,
                expires_at: record.room_expires_at,
                relay_load: None,
                signed_announcement: record.signed_announcement.clone(),
            },
        )))
        .collect::<HashMap<_, _>>();
    let relay_directory_tombstones_path = data_dir.join("relay-directory-tombstones.json");
    let relay_directory_tombstones = match relay_directory::load_tombstones(&relay_directory_tombstones_path).await {
        Ok(records) => records,
        Err(error) => {
            warn!(%error, "could not load signed relay-directory tombstones; starting with an empty journal");
            HashMap::new()
        }
    };
    let mut active_room_announcements = relay_directory::VersionedMap::from(active_room_announcements);
    let mut relay_directory_tombstones = relay_directory::VersionedMap::from(relay_directory_tombstones);
    let mut directory_cache = relay_directory::SnapshotCache::default();
    let mut displayed_snapshot = None;
    let mut pending_room_offers = Vec::<(FileOffer, u8, bool)>::new();
    let mut pending_room_discoveries = Vec::<FileOffer>::new();
    let mut bootstrap_addresses: HashMap<libp2p::PeerId, Vec<Multiaddr>> = HashMap::new();
    // The forced-circuit fixture pins only its two test endpoints. Production
    // builds do not compile this state or its address-learning restrictions.
    #[cfg(feature = "swarm-stress")]
    let mut stress_forced_peer_dial_addresses = HashMap::<libp2p::PeerId, Vec<Multiaddr>>::new();
    #[cfg(feature = "swarm-stress")]
    let mut stress_rejected_identify_addresses = HashMap::<libp2p::PeerId, usize>::new();
    #[cfg(feature = "swarm-stress")]
    let mut stress_rejected_connection_endpoints = HashMap::<libp2p::PeerId, usize>::new();
    // Direct bootstrap peers can provide relay reservations. A relayed peer
    // address is a valid DHT route but must not be mistaken for a relay server.
    let mut relay_addresses: HashMap<libp2p::PeerId, Multiaddr> = HashMap::new();
    let mut relay_load_by_peer = HashMap::<libp2p::PeerId, discovery::RelayLoad>::new();
    let mut relay_reservation_backoff = HashMap::<libp2p::PeerId, RelayReservationRetry>::new();
    // Tracks reservation listeners that are pending or currently active.
    // Swarm listener lifecycle events identify reservations that need retry.
    let mut relay_reservations = HashSet::new();
    let mut accepted_relay_reservations = HashSet::new();
    #[cfg(feature = "swarm-stress")]
    let mut accepted_relay_reservation_at = HashMap::<libp2p::PeerId, Instant>::new();
    let mut relay_load_tracker = RelayLoadTracker::default();
    let mut relay_reservation_listeners = HashMap::<libp2p::core::transport::ListenerId, libp2p::PeerId>::new();
    let mut active_relay_peer: Option<libp2p::PeerId> = None;
    let mut active_relay_address: Option<Multiaddr> = None;
    let mut public_address_announced = false;
    let mut candidate_address_announced = false;
    let mut publication = DiscoveryPublication { sent: discovery_tx, retry: false };
    // This address was previously verified by AutoNAT. Keep it as a short-lived
    // direct fallback if reconnecting causes a transient Private classification.
    let mut last_public_direct_address: Option<(String, u64)> = None;
    let mut nat_is_public = test_assume_public;
    let mut current_announcement_addresses = Vec::<String>::new();
    // Relay operators refresh signed capacity snapshots once a minute; ordinary
    // peer announcements retain the longer five-minute cadence.
    let announcement_interval = |serving: bool| Duration::from_secs(if serving { 60 } else { 300 });
    let mut announcement_timer = tokio::time::interval(announcement_interval(relay_server_enabled));
    announcement_timer.tick().await;

    info!(peer_id = %swarm.local_peer_id(), port = listen_port, "DHT TCP and QUIC listeners started");
    let mut connected_to_bootstrap = false;
    let mut server_mode = test_assume_public;
    if test_assume_public {
        promote_to_server(&mut swarm);
    }
    #[cfg(feature = "process-test")]
    if !mobile && std::env::var("THEMATRIX_PROCESS_TEST_FORCE_KADEMLIA_SERVER")
        .is_ok_and(|value| value == "1")
    {
        // Localhost process fixtures cannot pass public AutoNAT. Exercise the
        // real provider publication path without changing normal runtime policy.
        promote_to_server(&mut swarm);
        server_mode = true;
        nat_is_public = true;
    }
    let mut pending_providers: Vec<(String, u8)> = restored_providers
        .iter()
        .map(|(offer, _)| (offer.sha256.clone(), offer.protocol_version))
        .collect();
    pending_providers.sort_unstable();
    pending_providers.dedup();
    let mut pending_provider_queries: HashMap<kad::QueryId, (String, u8)> = HashMap::new();
    let mut published_providers = HashSet::<ProviderContentKey>::new();
    let mut provider_publications: HashMap<ProviderContentKey, ProviderPublicationState> =
        pending_providers.iter().cloned().map(|key| (key, ProviderPublicationState::new(Instant::now()))).collect();
    let mut provider_topology_generation = 0_u64;
    let mut last_provider_route_audit: Option<Instant> = None;
    let mut provider_retry_timer = tokio::time::interval(PROVIDER_RECOVERY_INTERVAL);
    provider_retry_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    provider_retry_timer.tick().await;
    let mut provided_files: HashMap<String, SharedFile> = HashMap::new();
    for (offer, path) in restored_providers {
        // Recover the user-visible plaintext path when a completed download is
        // still present. Provider snapshots are encrypted and live elsewhere.
        let download_path = match crate::download_store::find_verified_existing_file(
            &downloads_dir,
            &offer.filename,
            offer.total_bytes,
            &offer.sha256,
        ).await {
            Ok(path) => path,
            Err(error) => {
                warn!(%error, transfer_id = %offer.transfer_id, "could not locate the plaintext copy for a restored provider");
                None
            }
        };
        provided_files.insert(
            offer.transfer_id.clone(),
            SharedFile { offer, path, download_path },
        );
    }
    let _ = seeded_files_tx.send(
        provided_files.iter().map(|(transfer_id, shared)| (
            transfer_id.clone(),
            SeededFile {
                transfer_id: transfer_id.clone(),
                sha256: shared.offer.sha256.clone(),
                protocol_version: shared.offer.protocol_version,
                filename: shared.offer.filename.clone(),
                total_bytes: shared.offer.total_bytes,
                download_path: shared.download_path.clone(),
            },
        )).collect(),
    );
    let mut room_seed_inventory_by_peer = HashMap::<libp2p::PeerId, HashMap<String, FileOffer>>::new();
    let mut inventory_push_revision = 1_u64;
    let mut inventory_push_incoming = HashMap::<libp2p::PeerId, InventoryPushIncoming>::new();
    let mut inventory_push_outgoing = HashMap::<request_response::OutboundRequestId, InventoryPushOutgoing>::new();
    let mut inventory_push_last = HashMap::<libp2p::PeerId, (u64, Instant)>::new();
    let mut inventory_push_retry = HashMap::<libp2p::PeerId, Instant>::new();
    let mut inventory_push_received = HashMap::<libp2p::PeerId, (uuid::Uuid, u64, Instant, ConnectionId)>::new();
    // Publish only complete snapshots; an interrupted page sequence must not
    // replace previously verified inventory.
    let mut staged_seed_inventory = HashMap::<libp2p::PeerId, HashMap<String, FileOffer>>::new();
    let mut pending_seed_inventory_requests = InventoryRequests::<request_response::OutboundRequestId>::default();
    // Only a successfully flushed final-page response triggers the reciprocal
    // request. This serializes the first two directions without delaying pages.
    let mut pending_seed_inventory_reciprocals =
        HashMap::<request_response::InboundRequestId, libp2p::PeerId>::new();
    // Explicit peer-targeted refreshes must survive an asynchronous probe dial;
    // ConnectionEstablished consumes this marker and bypasses the automatic
    // deterministic initiator rule exactly once.
    let mut pending_explicit_seed_inventory_refreshes = HashSet::<libp2p::PeerId>::new();
    #[cfg(feature = "swarm-stress")]
    let mut stress_seed_inventory_peer_counters =
        HashMap::<libp2p::PeerId, StressSeedInventoryPeerCounters>::new();
    let mut inventory_uploads = HashMap::new();
    let mut inventory_recent_serving = HashMap::<libp2p::PeerId, Instant>::new();
    let mut inventory_stalls = HashMap::<libp2p::PeerId, u8>::new();
    let mut refreshing_seed_inventory_peers = HashSet::<libp2p::PeerId>::new();
    let mut queued_seed_inventory_peers = VecDeque::<libp2p::PeerId>::new();
    let mut queued_seed_inventory_peer_ids = HashSet::<libp2p::PeerId>::new();
    let mut inventory_probe_peer_ids = HashSet::<libp2p::PeerId>::new();
    // A completed probe is held briefly so a reciprocal request already in
    // flight on the same connection is not aborted by disconnect_peer_id().
    let mut pending_inventory_probe_disconnects = HashMap::<libp2p::PeerId, Instant>::new();
    let mut completed_inventory_probe_peer_ids = HashSet::<libp2p::PeerId>::new();
    let mut pending_offer_queries: HashMap<kad::QueryId, (FileOffer, u8, bool)> = HashMap::new();
    let mut download_query_started = HashMap::<kad::QueryId, Instant>::new();
    let mut pending_discovery_queries: HashMap<
        kad::QueryId,
        (FileOffer, HashSet<libp2p::PeerId>),
    > = HashMap::new();
    let mut standalone_discoveries = HashMap::<String, ProviderDiscoveryState>::new();
    let mut discovery_outcomes = VecDeque::<(String, String)>::new();
    // Live room seed providers are kept only for the active-room download attempt.
    let mut downloads: HashMap<String, DownloadState> = HashMap::new();
    // Explicit cancellation suppresses automatic replay/retry of the same offer;
    // a user-initiated retry clears this marker.
    // Bounded session-local suppression prevents automatic room replay from
    // immediately restarting a transfer the user just cancelled.
    let mut cancelled_download_ids = VecDeque::<String>::new();
    // Keep excess room offers in a bounded FIFO instead of failing them merely
    // because all active download/discovery slots are occupied.
    let mut queued_download_offers = VecDeque::<QueuedDownload>::new();
    let pending_download_seeds_path = data_dir.join("pending-download-seeds.json");
    let mut pending_download_seeds = match PendingDownloadSeeds::load(pending_download_seeds_path.clone()).await {
        Ok(journal) => journal,
        Err(error) => {
            warn!(%error, "could not load durable completed-download seed queue; new completions will still be queued");
            PendingDownloadSeeds::empty(pending_download_seeds_path)
        }
    };
    let mut pending_requests: HashMap<request_response::OutboundRequestId, PendingFileRequest> =
        HashMap::new();
    #[cfg(feature = "swarm-stress")]
    let mut stress_cancellation_target: Option<(String, libp2p::PeerId)> = None;
    #[cfg(feature = "swarm-stress")]
    let mut stress_held_file_responses = Vec::<request_response::ResponseChannel<FileResponse>>::new();
    // A peer is eligible to report progress only after this node has served it
    // an authenticated chunk request for the corresponding transfer.
    let mut authorized_recipients = HashMap::<String, HashSet<libp2p::PeerId>>::new();
    let mut latest_remote_progress = HashMap::<(String, libp2p::PeerId), (u64, bool)>::new();
    let completed_transfer_ids_path = data_dir.join("completed-p2p-transfers.json");
    let mut completed_transfer_ids = match load_completed_transfer_ids(&completed_transfer_ids_path).await {
        Ok(ids) => ids,
        Err(error) => {
            warn!(%error, "could not load completed P2P transfer journal; previously received offers may be replayed");
            CompletedTransferJournal::default()
        }
    };
    let fallback_pending_ids_path = data_dir.join("pending-matrix-fallbacks.json");
    let mut fallback_pending_ids = match load_pending_matrix_fallback_ids(&fallback_pending_ids_path).await {
        Ok(ids) => ids,
        Err(error) => {
            warn!(%error, "could not load pending Matrix fallback journal; automatic P2P discovery may resume");
            HashMap::new()
        }
    };
    // Full manifests remain in memory only while a Matrix fallback is active;
    // this avoids persisting transfer keys/capabilities in the fallback journal.
    let mut pending_fallback_offers = HashMap::<String, FileOffer>::new();
    match recover_installed_matrix_fallbacks(
        &downloads_dir,
        &completed_transfer_ids_path,
        &fallback_pending_ids_path,
        &mut completed_transfer_ids,
        &mut fallback_pending_ids,
    ).await {
        Ok(recovered) if !recovered.is_empty() => {
            info!(
                recovered = recovered.len(),
                "reconciled Matrix fallback files installed before the previous shutdown"
            );
        }
        Ok(_) => {}
        Err(error) => warn!(%error, "could not reconcile installed Matrix fallback files on startup"),
    }
    let fallback_acknowledgements_path = data_dir.join("completed-matrix-fallback-acks.json");
    let mut fallback_acknowledgements = match load_fallback_acknowledgements(&fallback_acknowledgements_path).await {
        Ok(journal) => journal,
        Err(error) => {
            warn!(%error, "could not load Matrix fallback acknowledgements; previously completed fallback sends may be retried");
            FallbackAcknowledgementJournal::default()
        }
    };
    let fallback_send_attempts_path = data_dir.join("matrix-fallback-send-attempts.json");
    let mut fallback_send_attempts = match load_fallback_send_attempts(&fallback_send_attempts_path).await {
        Ok(journal) => journal,
        Err(error) => {
            warn!(%error, "could not load Matrix fallback send-attempt journal; retry budget starts fresh");
            FallbackSendAttemptJournal::default()
        }
    };
    let mut fallback_inflight = HashSet::<(String, String, String)>::new();
    let mut fallback_queued_ids = HashSet::<(String, String, String)>::new();
    let mut pending_fallback_sends = VecDeque::<(String, String, String)>::new();
    let mut fallback_retry_scheduled = HashSet::<(String, String, String)>::new();
    let mut fallback_ack_retry_scheduled = HashSet::<String>::new();
    let mut fallback_last_sent = HashMap::<(String, String, String), Instant>::new();
    if let Some(controller) = matrix.as_ref() {
        replay_pending_matrix_fallbacks(
            controller.clone(),
            fallback_pending_ids.values().cloned().collect(),
            completed_transfer_ids.ids.clone(),
            command_sender.clone(),
        );
    }
    let fallback_timer = tokio::time::sleep(FALLBACK_AFTER);
    tokio::pin!(fallback_timer);
    let mut fallback_attempted = false;

    if let Err(error) = pending_download_seeds.schedule(
        &provided_files, &downloads_dir, &data_dir,
        command_sender.clone(), download_updates.clone(),
    ).await {
        warn!(%error, "could not resume pending completed-download seed jobs at startup");
    }

    if let Some(candidate) = candidate_address {
        // A candidate is deliberately not added as a confirmed external address.
        // Peers may try it to bootstrap; AutoNAT later decides whether it is public.
        let mut advertised = candidate;
        advertised.push(Protocol::P2p(*swarm.local_peer_id()));
        current_announcement_addresses = vec![advertised.to_string()];
        let _ = bootstrap_address_tx.send(Some(advertised.to_string()));
        if let Err(error) = publish_peer_announcement_if_online(
     matrix.as_ref(),
     &identity,
            pqc_identity.as_ref(),
     "announce",
     current_announcement_addresses.clone(),
     relay_server_enabled,
     relay_load_tracker.snapshot(relay_server_enabled),
 ).await {
            warn!(%error, "could not publish the candidate peer address");
        } else {
            if matrix.is_some() {
                publication.confirm(&current_announcement_addresses);
            }
            candidate_address_announced = matrix.is_some();
            info!(%advertised, offline = matrix.is_none(), "prepared an unverified peer candidate");
        }
    }

    let mut android_tasks = tokio::task::JoinSet::new();
    let (route_tx, mut route_rx) = mpsc::channel(1);
    if android {
        android_tasks.spawn(android_discovery(listen_port, download_updates.clone(), route_tx));
    }
    // Preserve the desktop startup candidate across relay reconciliation
    // until AutoNAT replaces it with a verified address or reports Private.
    let mut direct_candidates = current_announcement_addresses.clone();
    let mut android_route = AndroidRoute::default();
    let mut upnp_mappings = if skip_desktop_setup {
        None
    } else {
        discover_upnp_port_mappings(listen_port, &download_updates, true).await
    };
    let mut upnp_timer = tokio::time::interval(UPNP_RETRY_INTERVAL);
    upnp_timer.tick().await;
    let mut last_upnp_renewal = tokio::time::Instant::now();

    let mut connected_peer_ids = HashSet::<String>::new();
    let mut peer_connection_details = HashMap::<String, (bool, u64)>::new();
    let mut peer_health_by_id = HashMap::<String, PeerHealth>::new();
    let mut relay_throughput_by_peer = HashMap::<libp2p::PeerId, RelayThroughputSample>::new();
    let mut relay_by_connection = HashMap::<(libp2p::PeerId, ConnectionId), libp2p::PeerId>::new();
    let mut ping_failures_by_connection = HashMap::<(libp2p::PeerId, ConnectionId), u8>::new();
    let mut peer_connection_routes =
        HashMap::<libp2p::PeerId, HashMap<ConnectionId, (bool, u64)>>::new();
    // Track relay-only fallback dials while they are in flight. When one fails,
    // its OutgoingConnectionError must not recursively launch the same fallback;
    // the normal per-peer reconnect backoff will schedule the next attempt.
    let mut relay_fallback_pending = HashSet::<libp2p::PeerId>::new();
    let mut peer_cache_timer = tokio::time::interval(Duration::from_secs(1));
    peer_cache_timer.tick().await;
    // The retry policy itself applies exponential backoff per peer. Scan often
    // enough that a peer is retried shortly after its backoff becomes ready.
    let mut reconnect_timer = tokio::time::interval(Duration::from_secs(5));
    reconnect_timer.tick().await;
    // Re-request reservations after denial/closure and recover after a relay
    // address becomes available again. The retry is deliberately rate-limited.
    let mut relay_reservation_timer = tokio::time::interval(Duration::from_secs(30));
    relay_reservation_timer.tick().await;
    let mut identify_push_timer = tokio::time::interval(P2P_IDENTIFY_PUSH_INTERVAL);
    identify_push_timer.tick().await;
    let mut seed_inventory_timer = tokio::time::interval(Duration::from_secs(
        crate::config::current().network.seed_inventory_refresh_interval_secs,
    ));
    seed_inventory_timer.tick().await;
    let mut seed_inventory_recovery_timer =
        tokio::time::interval(SEED_INVENTORY_RECOVERY_SCAN_INTERVAL);
    seed_inventory_recovery_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    seed_inventory_recovery_timer.tick().await;
    #[cfg(feature = "swarm-stress")]
    let mut inventory_worker_poll_lag = Duration::ZERO;
    #[cfg(feature = "swarm-stress")]
    let mut inventory_worker_max_poll_lag = Duration::ZERO;
    let mut relay_directory_sync_timer = tokio::time::interval(Duration::from_secs(
        crate::config::current().network.relay_directory_sync_interval_secs,
    ));
    relay_directory_sync_timer.tick().await;
    let mut kademlia_refresh_timer = tokio::time::interval(KADEMLIA_REFRESH_INTERVAL);
    kademlia_refresh_timer.tick().await;
    let mut pending_relay_directory_requests =
        HashMap::<request_response::OutboundRequestId, PendingDirectoryPage>::new();
    let mut last_relay_directory_sync = HashMap::<libp2p::PeerId, Instant>::new();
    let mut last_seed_inventory_refresh = HashMap::<libp2p::PeerId, Instant>::new();
    let mut peer_directory_dirty = false;
    let mut peer_directory_save_timer = tokio::time::interval(Duration::from_secs(
        crate::config::current().network.peer_directory_save_interval_secs,
    ));
    peer_directory_save_timer.tick().await;
    // Periodic reconciliation is a safety net for state changes caused by
    // commands (room replacement, block/unblock, shutdown) as well as swarm
    // events. The Swarm's established-peer iterator is the source of truth.
    let mut finalizations = tokio::task::JoinSet::new();
    let mut finalizing = HashSet::new();
    let mut connection_snapshot_timer = tokio::time::interval(Duration::from_secs(1));
    connection_snapshot_timer.tick().await;
    let mut download_queue_timer = tokio::time::interval(Duration::from_secs(1));
    download_queue_timer.tick().await;
    let mut download_stall_timer = tokio::time::interval(P2P_REQUEST_STALL_SCAN_INTERVAL);
    download_stall_timer.tick().await;
    let mut download_dispatch_timer = tokio::time::interval(Duration::from_millis(250));
    download_dispatch_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut download_dispatch_cursor = 0_usize;

    // Cached addresses are re-added with a fresh local routing TTL above,
    // while their original signed room lease remains unchanged in the cache.

    // Startup covers successful listener registration and local initialization.
    // External reachability still requires separate AutoNAT or relay evidence.
    startup_tx.send_replace(true);
    let mut shutdown_ack = None;
    loop {
        let next_inventory_probe_disconnect =
            pending_inventory_probe_disconnects.values().copied().min();
        tokio::select! {
            _ = async {
                match next_inventory_probe_disconnect {
                    Some(deadline) => {
                        tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                let now = Instant::now();
                let due_peers = pending_inventory_probe_disconnects.iter()
                    .filter_map(|(peer_id, deadline)| (*deadline <= now).then_some(*peer_id))
                    .collect::<Vec<_>>();
                let mut queue_capacity_released = false;
                for peer_id in due_peers {
                    if !active_room_peer_ids.contains(&peer_id) {
                        pending_inventory_probe_disconnects.remove(&peer_id);
                        inventory_probe_peer_ids.remove(&peer_id);
                        continue;
                    }
                    let inventory_request_pending = pending_seed_inventory_requests.current.values()
                        .any(|(pending_peer, _)| *pending_peer == peer_id);
                    let relay_directory_request_pending =
                        pending_relay_directory_requests.values().any(|page| page.peer == peer_id);
                    if inventory_request_pending || relay_directory_request_pending
                        || inventory_recent_serving.contains_key(&peer_id)
                        || inventory_uploads.values().any(|owner| *owner == peer_id) {
                        schedule_room_seed_inventory_probe_disconnect(
                            &mut pending_inventory_probe_disconnects,
                            peer_id,
                            now,
                        );
                        continue;
                    }
                    pending_inventory_probe_disconnects.remove(&peer_id);
                    if !swarm.is_connected(&peer_id) {
                        inventory_probe_peer_ids.remove(&peer_id);
                        continue;
                    }
                    let used_by_download = downloads.values()
                        .any(|download| download.providers.contains(&peer_id));
                    let connected_room_peers = swarm.connected_peers()
                        .filter(|peer| active_room_peer_ids.contains(peer))
                        .count();
                    if used_by_download || should_keep_inventory_probe_connection(matrix.is_some(), connected_room_peers) {
                        inventory_probe_peer_ids.remove(&peer_id);
                        if !bootstrap_ids.contains(&peer_id) {
                            bootstrap_ids.push(peer_id);
                        }
                    } else {
                        inventory_probe_peer_ids.remove(&peer_id);
                        completed_inventory_probe_peer_ids.insert(peer_id);
                        tracing::debug!(
                            %peer_id,
                            grace_ms = ROOM_INVENTORY_PROBE_DRAIN_GRACE.as_millis(),
                            "releasing an idle room inventory probe connection after reciprocal exchange grace"
                        );
                        if !swarm.behaviour().route_policy.pins.contains_key(&peer_id) {
                            let _ = swarm.disconnect_peer_id(peer_id);
                        }
                    }
                    queue_capacity_released = true;
                }
                if queue_capacity_released {
                    drive_room_seed_inventory_queue(
                        &mut swarm,
                        &active_room_peer_ids,
                        &bootstrap_addresses,
                        &mut RoomSeedInventoryProbeQueue {
                            directory: &peer_directory,
                            allow_cached: matrix.is_none(),
                            allow_nonpreferred: false,
                            queue: &mut queued_seed_inventory_peers,
                            queued: &mut queued_seed_inventory_peer_ids,
                            probing: &mut inventory_probe_peer_ids,
                            dialing: &mut dialing_peer_ids,
                        },
                    );
                }
            }
            _ = peer_directory_save_timer.tick(), if peer_directory_dirty => {
                match peer_directory.save().await {
                    Ok(()) => peer_directory_dirty = false,
                    Err(error) => warn!(%error, "could not flush coalesced peer-directory updates"),
                }
            }
            _ = download_queue_timer.tick(), if !queued_download_offers.is_empty() => {
                let active = active_download_slots_used(
                    &downloads,
                    &pending_offer_queries,
                    &pending_room_offers,
                );
                let available = active_p2p_download_limit().saturating_sub(active + finalizing.len());
                for _ in 0..available {
                    let Ok(permit) = command_sender.try_reserve() else { break; };
                    let Some((offer, attempt, manual, room_hint)) = queued_download_offers.pop_front() else {
                        break;
                    };
                    permit.send(Command::DownloadOffer { offer, attempt, manual, room_hint });
                }
            }
            _ = download_dispatch_timer.tick(), if !downloads.is_empty() => {
                // Refill transfers that could not admit work when another
                // transfer held the shared worker/peer request budget.
                let mut ids: Vec<_> = downloads.keys().cloned().collect();
                ids.sort_unstable();
                if !ids.is_empty() {
                    let start = download_dispatch_cursor % ids.len();
                    for offset in 0..ids.len() {
                        if pending_requests.len() >= MAX_WORKER_IN_FLIGHT_REQUESTS { break; }
                        if let Some(state) = downloads.get_mut(&ids[(start + offset) % ids.len()]) {
                            start_next_batch(&mut swarm, state, &mut pending_requests);
                        }
                    }
                    download_dispatch_cursor = (start + 1) % ids.len();
                }
            }
            _ = download_stall_timer.tick() => {
                let stalled = stalled_provider_requests(
                    pending_requests.values().cloned(),
                    Instant::now(),
                    P2P_REQUEST_STALL_TIMEOUT,
                );
                for request in stalled {
                    if release_timeout_alongside_live_batch(&mut downloads, &mut pending_requests, &request, Instant::now()) {
                        continue;
                    }
                    if let Some(state) = downloads.get_mut(&request.transfer_id)
                        && state.providers.as_slice() == [request.provider]
                        && request.progress.as_ref().is_some_and(|p| !p.recovery_probe)
                        && peer_is_allowed_for_offer(&request.provider, &state.offer, matrix.is_some(), &active_room_peer_ids, &peer_directory)
                        && let Some(routes) = peer_connection_routes.get(&request.provider)
                    {
                        let previous = request.progress.as_ref().and_then(|p| p.stage.lock().ok()).and_then(|s| s.2);
                        let mut candidates: Vec<_> = routes.keys().copied()
                            .filter(|id| !intentionally_closed_routes.contains(id)).collect();
                        candidates.sort_by_key(|id| Some(*id) == previous);
                        let mut probe = FileStreamControl::new(Instant::now());
                        probe.recovery_probe = true;
                        probe.retried_connection = true;
                        let replacement = candidates.into_iter().find_map(|connection| {
                            let batch = file_batch_request(&state.offer, swarm.local_peer_id(), request.first_chunk, 1, probe.clone()).ok()?;
                            swarm.behaviour_mut().file_transfer.send_request_on_connection(&request.provider, connection, batch)
                        });
                        if let Some(id) = replacement {
                            // Retired IDs cannot consume or overwrite the probe response.
                            pending_requests.retain(|_, old| {
                                if old.transfer_id != request.transfer_id || old.provider != request.provider { return true; }
                                old.abort();
                                for index in old.first_chunk..old.first_chunk.saturating_add(old.chunk_count) {
                                    state.in_flight_chunks.remove(&index);
                                }
                                false
                            });
                            state.in_flight_chunks.insert(request.first_chunk);
                            let _ = download_updates.send(format!(
                                "Retrying chunk {} of {} on its connected seeder after {}.",
                                request.first_chunk, state.offer.filename, file_request_stage(&request, Instant::now())
                            ));
                            pending_requests.insert(id, PendingFileRequest {
                                progress: Some(probe), first_chunk: request.first_chunk, chunk_count: 1,
                                started_at: Instant::now(), transfer_id: request.transfer_id, provider: request.provider,
                            });
                            continue;
                        }
                    }
                    if let Some(state) = downloads.get(&request.transfer_id) {
                        warn!(
                            transfer_id = %request.transfer_id,
                            provider = %request.provider,
                            filename = %state.offer.filename,
                            "P2P provider request exceeded the no-response deadline"
                        );
                        let _ = download_updates.send(format!(
                            "Provider {} stopped responding for {} at chunk {} ({}); switching providers and resuming missing chunks.",
                            request.provider, state.offer.filename, request.first_chunk, file_request_stage(&request, Instant::now())
                        ));
                    }
                    retry_provider(
                        &mut swarm,
                        &mut downloads,
                        &mut pending_requests,
                        request,
                        &retry_context,
                        "request stalled without a response",
                    );
                }
            }
            Some(route) = route_rx.recv(), if android => {
                let previous = std::mem::replace(&mut android_route, route);
                if route.needs_probe_after(previous) {
                    let ip = route.ip;
                    let changed_network = previous.ip.is_some() && ip != previous.ip;
                    direct_candidates.clear();
                    if changed_network {
                        nat_is_public = false;
                        public_address_announced = false;
                        last_public_direct_address = None;
                    }
                    if !nat_is_public {
                        if let Some(ip) = ip {
                            direct_candidates = android_direct_candidates(ip, listen_port, *swarm.local_peer_id());
                            for candidate in &direct_candidates {
                                let (address, _) = split_peer_address(candidate)?;
                                swarm.behaviour_mut().autonat.probe_address(address);
                            }
                        }
                        candidate_address_announced = !direct_candidates.is_empty();
                        // Reconcile immediately, retaining accepted circuits and
                        // using the normal sequenced, signed Matrix publisher.
                        relay_reservation_timer.reset_immediately();
                    }
                }
            }
            _ = relay_reservation_timer.tick() => {
                // Re-rank accepted reservations as fresh ping RTT samples
                // arrive, then reserve independent upstream relays to the cap.
                if let Err(error) = refresh_relay_topology(
                    RelayTopologyContext {
                        accepted: &accepted_relay_reservations,
                        relay_addresses: &relay_addresses,
                        peer_health: &peer_health_by_id,
                                            relay_load_by_peer: &relay_load_by_peer,
                                            relay_throughput_by_peer: &relay_throughput_by_peer,
                                            now: unix_time(),
                                            relay_load: relay_load_tracker.snapshot(relay_server_enabled),
                        local_peer_id: *swarm.local_peer_id(),
                        max_announced_relays: relay_announcement_limit(),
                        nat_is_public,
                        matrix: matrix.as_ref(),
                        identity: &identity,
                        pqc_identity: pqc_identity.as_ref(),
                        relay_server_enabled,
                    },
                    RelayTopologyState {
                        current_announcement_addresses: &mut current_announcement_addresses,
                        network, direct_candidates: &direct_candidates,
                        last_public_direct_address: last_public_direct_address.as_ref(),
                        active_relay_peer: &mut active_relay_peer,
                        active_relay_address: &mut active_relay_address,
                        bootstrap_address_tx: &bootstrap_address_tx,
                        publication: &mut publication,
                    },
                ).await {
                    warn!(%error, "could not reconcile distributed relay routes");
                }

                let relay_slots = relay_client_reservation_limit()
                    .saturating_sub(relay_reservations.len());
                relay_reservation_backoff.retain(|peer_id, _| relay_addresses.contains_key(peer_id));
                // Throughput is only useful while a peer remains an eligible relay.
                // Expired samples are ignored by scoring, but without pruning the
                // keys themselves accumulate across room membership churn.
                prune_relay_throughput_samples(&mut relay_throughput_by_peer, &relay_addresses);
                let mut retry_peers: Vec<(libp2p::PeerId, Multiaddr)> = relay_addresses
                    .iter()
                    .filter(|(peer_id, _)| {
                        !relay_reservations.contains(*peer_id)
                            && relay_dial_ready(&swarm.behaviour().route_policy, peer_id, swarm.is_connected(peer_id))
                            && relay_can_accept_reservation(
                                peer_id, &relay_load_by_peer, unix_time(),
                            )
                            && relay_reservation_retry_allowed(
                                peer_id, &relay_reservation_backoff, unix_time(),
                            )
                    })
                    .map(|(peer_id, address)| (*peer_id, address.clone()))
                    .collect();
                retry_peers.sort_by_key(|(peer_id, _)| relay_candidate_score(
                    peer_id,
                    &peer_health_by_id,
                    &relay_load_by_peer,
                    &relay_throughput_by_peer,
                    unix_time(),
                ));
                retry_peers.truncate(relay_slots);
                for (peer_id, relay_address) in retry_peers {
                    request_relay_listener(
                        &mut swarm, peer_id, &relay_address, &relay_load_by_peer,
                        &relay_reservation_backoff, &mut relay_reservations,
                        &mut relay_reservation_listeners,
                    );
                }
            }
            _ = kademlia_refresh_timer.tick() => {
                if !bootstrap_ids.is_empty() {
                    match swarm.behaviour_mut().kademlia.bootstrap() {
                        Ok(query_id) => info!(?query_id, known_bootstrap_peers = bootstrap_ids.len(), "started periodic Kademlia routing-table refresh"),
                        Err(error) => tracing::debug!(%error, known_bootstrap_peers = bootstrap_ids.len(), "Kademlia refresh deferred because no routing-table peers are available"),
                    }
                }
            }
            _ = relay_directory_sync_timer.tick() => {
                if pending_relay_directory_requests.len()
                    < crate::config::current().network.max_pending_relay_directory_requests
                {
                    let peers = order_peers_by_oldest_activity(
                        active_room_peer_ids.iter()
                            .filter(|peer_id| swarm.is_connected(peer_id))
                            .copied(),
                        &last_relay_directory_sync,
                    );
                    for peer_id in peers {
                        if !refreshing_seed_inventory_peers.contains(&peer_id) && !pending_seed_inventory_requests.candidates.contains_key(&peer_id) {
                            request_relay_directory_sync(&mut swarm, peer_id, &mut pending_relay_directory_requests, &mut last_relay_directory_sync);
                        }
                    }
                }
            }
            _ = connection_snapshot_timer.tick() => {
                #[cfg(feature = "swarm-stress")]
                accepted_relay_reservation_at.retain(|peer, _| accepted_relay_reservations.contains(peer));
                let snapshot = active_room_id.as_deref().map(|room|
                    directory_cache.get(room, &active_room_announcements, &relay_directory_tombstones, unix_time()));
                let token = snapshot.map(|s| (&s.room_id, &s.snapshot_id, s.total_records));
                if displayed_snapshot.as_ref().map(|(r, id, count)| (r, id, *count)) != token {
                    displayed_snapshot = token.map(|(r, id, count)| (r.clone(), id.clone(), count));
                    relay_directory_records_tx.send_replace(snapshot
                        .filter(|s| s.total_records <= relay_directory::MAX_DIRECTORY_RECORDS)
                        .map(|s| s.records.clone()).unwrap_or_default());
                }
                refresh_connection_watch_state(
                    swarm.connected_peers().cloned(),
                    matrix.is_some(),
                    &active_room_peer_ids,
                    &peer_directory,
                    &mut connected_peer_ids,
                    &mut peer_connection_details,
                    &mut peer_connection_routes,
                    &network_available_tx,
                    &connected_peer_ids_tx,
                    &peer_connection_details_tx,
                );
                peer_health_by_id.retain(|peer_id, _| connected_peer_ids.contains(peer_id));
                let _ = peer_health_tx.send(peer_health_by_id.clone());
            }
            _ = peer_cache_timer.tick() => {
                #[cfg(feature = "swarm-stress")]
                {
                    // A flat pending count cannot distinguish turnover from stuck
                    // page IDs. Observe request age without cancelling live streams.
                    let now = Instant::now();
                    let mut directory_oldest_secs = 0;
                    let mut directory_overdue = 0;
                    let mut directory_overdue_untracked = 0;
                    for (id, page) in &pending_relay_directory_requests {
                        let age = now.saturating_duration_since(page.started).as_secs();
                        directory_oldest_secs = directory_oldest_secs.max(age);
                        if age >= 60 {
                            directory_overdue += 1;
                            if !swarm.behaviour().relay_directory.is_pending_outbound(&page.peer, id) {
                                directory_overdue_untracked += 1;
                            }
                        }
                    }
                    let _ = worker_state_counts_tx.send(StressWorkerStateCounts {
                        directory_oldest_secs,
                        directory_overdue,
                        directory_overdue_untracked,
                        inventory_outstanding: pending_seed_inventory_requests.outstanding.len(),
                        seed_jobs: pending_download_seeds.active.len(),
                        finalizing_downloads: finalizing.len(),
                        retry_entries: retry_context.scheduled.lock().expect("download retry queue lock").len(),
                        local_seed_records: provided_files.len(),
                        active_downloads: downloads.len(),
                        pending_file_requests: pending_requests.len(),
                        pending_offer_queries: pending_offer_queries.len(),
                        pending_discovery_queries: pending_discovery_queries.len(),
                        queued_download_offers: queued_download_offers.len(),
                        pending_room_offers: pending_room_offers.len(),
                        pending_room_discoveries: pending_room_discoveries.len(),
                        completed_transfer_receipts: completed_transfer_ids.ids.len(),
                        pending_provider_queries: pending_provider_queries.len(),
                        published_provider_records: published_providers.len(),
                        pending_relay_directory_requests: pending_relay_directory_requests.len(),
                        pending_seed_inventory_requests: pending_seed_inventory_requests.current.len(),
                        fallback_sends_inflight: fallback_inflight.len(),
                        fallback_sends_queued: pending_fallback_sends.len(),
                        relay_reservation_listeners: relay_reservation_listeners.len(),
                        accepted_client_relay_reservations: accepted_relay_reservations.len(),
                        dialing_peers: dialing_peer_ids.len(),
                        active_room_members: active_room_peer_ids.len(),
                    });
                }
                #[cfg(feature = "swarm-stress")]
                {
                    let _ = relay_client_reservations_tx.send(relay_reservations.len());
                }
                let now = unix_time();
                let expired_peers = peer_directory.expired_untrusted_peer_ids(now).into_iter()
                    .filter(|peer_text| !(matrix.is_none()
                        && active_room_id.as_deref().is_some_and(|room_id| {
                            peer_directory.is_cached_room_member(peer_text, room_id)
                        })))
                    .collect::<Vec<_>>();
                let mut removed_connection = false;
                let mut expired_peer_ids = Vec::new();
                for peer_id_text in expired_peers {
                    let Ok(peer_id) = peer_id_text.parse::<libp2p::PeerId>() else { continue; };
                    let removed = (BootstrapRouting {
                        swarm: &mut swarm,
                        peer_directory: &mut peer_directory,
                        bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                        bootstrap_addresses: &mut bootstrap_addresses,
                        relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                        relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                    }).withdraw_room_peer(peer_id);
                    if removed {
                        info!(%peer_id, "Matrix peer announcement lease expired; revoking peer route");
                        expired_peer_ids.push(peer_id);
                        active_room_peer_ids.remove(&peer_id);
                        pending_explicit_seed_inventory_refreshes.remove(&peer_id);
                        last_seed_inventory_refresh.remove(&peer_id);
                        room_seed_inventory_by_peer.remove(&peer_id);
                        refreshing_seed_inventory_peers.remove(&peer_id);
                        queued_seed_inventory_peers.retain(|peer| *peer != peer_id);
                        queued_seed_inventory_peer_ids.remove(&peer_id);
                        pending_inventory_probe_disconnects.remove(&peer_id);
                        if inventory_probe_peer_ids.remove(&peer_id) {
                            completed_inventory_probe_peer_ids.insert(peer_id);
                            let _ = swarm.disconnect_peer_id(peer_id);
                        }
                        pending_seed_inventory_requests.current.retain(|_, (peer, _)| *peer != peer_id);
                        publish_room_seed_inventory(
                            &room_seed_inventory_tx,
                            &room_seed_inventory_by_peer,
                            &active_room_peer_ids,
                        );
                        active_room_peer_owners.remove(&peer_id);
                        active_room_announcements.remove(&peer_id);
                        connected_peer_ids.remove(&peer_id.to_string());
                        peer_connection_details.remove(&peer_id.to_string());
                        removed_connection = true;
                    }
                }
                for peer_id in expired_peer_ids {
                    for failed_request in pending_requests_for_peer(
                        peer_id,
                        &downloads,
                        &pending_requests,
                    ) {
                        retry_provider(
                            &mut swarm,
                            &mut downloads,
                            &mut pending_requests,
                            failed_request,
                            &retry_context,
                            "Matrix peer announcement expired",
                        );
                    }
                    for (_, found) in pending_discovery_queries.values_mut() {
                        found.remove(&peer_id);
                    }
                    provider_peers_tx.send_modify(|snapshot| {
                        remove_provider_peer_from_snapshot(snapshot, &peer_id.to_string());
                    });
                }
                let expired_room_peers = if matrix.is_some() {
                    active_room_peer_ids.iter().copied()
                        .filter(|peer_id| {
                            active_room_id.as_deref().is_none_or(|room_id| {
                                !peer_directory.is_room_authorized(&peer_id.to_string(), room_id, now)
                            })
                        })
                        .collect::<Vec<_>>()
                } else {
                    // Offline mode overrides the signed announcement lease for
                    // this one persisted room; local blocks still win.
                    Vec::new()
                };
                for peer_id in &expired_room_peers {
                    active_room_peer_ids.remove(peer_id);
                    pending_explicit_seed_inventory_refreshes.remove(peer_id);
                    last_seed_inventory_refresh.remove(peer_id);
                    // Explicit bootstrap trust may keep a generic route alive,
                    // but it must never outlive the signed room capability.
                    if !peer_directory.is_trusted(&peer_id.to_string()) {
                        let _ = swarm.disconnect_peer_id(*peer_id);
                        connected_peer_ids.remove(&peer_id.to_string());
                        peer_connection_details.remove(&peer_id.to_string());
                        removed_connection = true;
                    }
                    room_seed_inventory_by_peer.remove(peer_id);
                    refreshing_seed_inventory_peers.remove(peer_id);
                    pending_seed_inventory_requests.current.retain(|_, (known, _)| *known != *peer_id);
                    active_room_peer_owners.remove(peer_id);
                    active_room_announcements.remove(peer_id);
                    publish_room_seed_inventory(
                        &room_seed_inventory_tx,
                        &room_seed_inventory_by_peer,
                        &active_room_peer_ids,
                    );
                    provider_peers_tx.send_modify(|snapshot| {
                        remove_provider_peer_from_snapshot(snapshot, &peer_id.to_string());
                    });
                }
                let expired_records = peer_directory.expire(now, matrix.is_none()) > 0;
                if expired_records || removed_connection || !expired_room_peers.is_empty() {
                    peer_directory_dirty = true;
                }
                if removed_connection {
                    let _ = connected_peer_ids_tx.send(connected_peer_ids.clone());
                    let _ = peer_connection_details_tx.send(peer_connection_details.clone());
                    let _ = network_available_tx.send(!connected_peer_ids.is_empty());
                }
            }
            _ = provider_retry_timer.tick() => {
                let now = Instant::now();
                retry_context.dispatch_due_download_retries(now);
                download_query_started.retain(|id, _| pending_offer_queries.contains_key(id));
                let expired_download_queries: Vec<_> = download_query_started.iter()
                    .filter(|(_, started)| now.saturating_duration_since(**started) >= PROVIDER_DISCOVERY_DEADLINE)
                    .map(|(id, _)| *id).collect();
                for id in expired_download_queries {
                    download_query_started.remove(&id);
                    if let Some((offer, attempt, manual)) = pending_offer_queries.remove(&id) {
                        finish_kad_query(&mut swarm, id);
                        if completed_transfer_ids.contains(&offer.transfer_id)
                            || downloads.contains_key(&offer.transfer_id)
                            || cancelled_download_ids.contains(&offer.transfer_id)
                        {
                            continue;
                        }
                        if let Some(next) = next_provider_discovery_attempt(attempt) {
                            retry_context.schedule_download_retry(offer, next, manual, 0);
                        } else {
                            let _ = download_updates.send(format!("Provider lookup deadline exhausted for {}.", offer.filename));
                            let _ = transfer_updates.send(transfer::TransferProgress {
                                transfer_id: offer.transfer_id.clone(),
                                origin_room_id: offer.origin_room_id.clone(),
                                filename: offer.filename.clone(),
                                direction: transfer::TransferDirection::Incoming,
                                phase: transfer::TransferPhase::DiscoveryFailed,
                                completed_bytes: 0,
                                total_bytes: offer.total_bytes,
                                provider_count: Some(0),
                                sha256: None,
                            });
                            if !manual && offer.total_bytes <= transfer::MATRIX_MAX_FILE_SIZE as u64 {
                                let sender = command_sender.clone();
                                tokio::spawn(async move {
                                    let _ = sender.send(Command::RequestMatrixFallback { offer }).await;
                                });
                            }
                        }
                    }
                }
                let expired: Vec<_> = pending_provider_queries.iter().filter_map(|(id, key)| {
                    provider_publications.get(key).and_then(|state| state.started_at)
                        .filter(|started| now.saturating_duration_since(*started) >= PROVIDER_PUBLICATION_DEADLINE)
                        .map(|_| (*id, key.clone()))
                }).collect();
                for (id, key) in expired {
                    pending_provider_queries.remove(&id);
                    finish_kad_query(&mut swarm, id);
                    if let Some(state) = provider_publications.get_mut(&key) {
                        state.failed(now, "publication watchdog expired".to_owned());
                    }
                    queue_pending_provider(&mut pending_providers, key.clone());
                    tracing::warn!(?id, digest = %key.0, protocol_version = key.1, "Kademlia publication deadline expired");
                }
                // Reconcile durable seeds even if the bounded queue was full.
                // Coalesce topology changes rather than publishing on every dial.
                let mut queued_keys: HashSet<_> = pending_providers.iter().cloned().collect();
                for shared in provided_files.values() {
                    let key = (shared.offer.sha256.clone(), shared.offer.protocol_version);
                    let state = provider_publications.entry(key.clone()).or_insert_with(|| ProviderPublicationState::new(now));
                    if state.needs_republish(now, provider_topology_generation) {
                        state.phase = ProviderPublicationPhase::Queued;
                        state.queued_at = now;
                        state.retry_at = now;
                    }
                    if matches!(state.phase, ProviderPublicationPhase::Queued | ProviderPublicationPhase::Backoff)
                        && pending_providers.len() < MAX_PENDING_PROVIDER_PUBLICATIONS && queued_keys.insert(key.clone()) {
                        pending_providers.push(key);
                    }
                }
                if (!pending_providers.is_empty() || !pending_provider_queries.is_empty() || !standalone_discoveries.is_empty())
                    && last_provider_route_audit.is_none_or(|last| now.saturating_duration_since(last) >= PROVIDER_TOPOLOGY_REPUBLISH_INTERVAL) {
                    last_provider_route_audit = Some(now);
                    let routed = kad_routing_peers(&mut swarm);
                    let mut missing: Vec<_> = swarm.connected_peers().copied().filter(|peer|
                        !routed.contains(peer) && peer_is_allowed_in_active_overlay(peer, matrix.is_some(), &active_room_peer_ids, &peer_directory)).collect();
                    missing.sort_by_key(|peer| peer.to_bytes());
                    let missing_count = missing.len();
                    for peer in missing.into_iter().take(64) {
                        // Existing authorized route cache; do not bypass policy.
                        let routes = bootstrap_addresses.get(&peer).cloned().unwrap_or_default();
                        for route in routes {
                            if swarm.behaviour().route_policy.allows_dial(peer, std::slice::from_ref(&route), relay_only()) {
                                let _ = swarm.behaviour_mut().kademlia.add_address(&peer, route);
                            }
                        }
                    }
                    tracing::debug!(routing_table_peers = routed.len(), missing_connected_authorized_routes = missing_count,
                        room_members = active_room_peer_ids.len(), "audited sparse Kademlia routing coverage");
                }
                if server_mode && swarm.connected_peers().next().is_some() {
                    publish_pending_providers(&mut swarm, &mut pending_providers, &mut pending_provider_queries,
                        &mut provider_publications, provider_topology_generation);
                }
                swarm.behaviour_mut().route_policy.failed_content_providers.retain(|_, until| *until > now);
                let retired: Vec<_> = standalone_discoveries.iter().filter_map(|(transfer_id, state)| {
                    (cancelled_download_ids.contains(transfer_id)
                        || completed_transfer_ids.contains(transfer_id)
                        || downloads.contains_key(transfer_id)
                        || pending_offer_queries.values().any(|(offer, _, _)| offer.transfer_id == *transfer_id)
                        || state.offer.origin_room_id.as_ref().is_some_and(|room| active_room_id.as_ref() != Some(room)))
                        .then_some(transfer_id.clone())
                }).collect();
                for transfer_id in retired {
                    retire_standalone_discovery(&mut swarm, &transfer_id, &mut standalone_discoveries, &mut pending_discovery_queries);
                }
                let expired: Vec<_> = pending_discovery_queries.iter().filter_map(|(id, (offer, _))| {
                    standalone_discoveries.get(&offer.transfer_id).and_then(|state| state.started_at)
                        .filter(|started| now.saturating_duration_since(*started) >= PROVIDER_DISCOVERY_DEADLINE)
                        .map(|_| *id)
                }).collect();
                for id in expired {
                    if let Some((offer, providers)) = pending_discovery_queries.remove(&id) {
                        finish_kad_query(&mut swarm, id);
                        complete_standalone_discovery(&mut standalone_discoveries, &mut discovery_outcomes, &transfer_updates, &offer,
                            providers.len(), Some("lookup watchdog expired".to_owned()), now);
                    }
                }
                let mut ready: Vec<_> = standalone_discoveries.iter().filter(|(_, state)| state.started_at.is_none()
                    && state.retry_at <= now).map(|(transfer_id, state)| (state.retry_at, transfer_id.clone())).collect();
                ready.sort_unstable();
                let available = MAX_PROVIDER_DISCOVERY_QUERIES.saturating_sub(pending_discovery_queries.len());
                for (_, transfer_id) in ready.into_iter().take(available.min(MAX_PROVIDER_PUBLICATION_BATCH)) {
                    if let Some(state) = standalone_discoveries.get_mut(&transfer_id) {
                        let query = swarm.behaviour_mut().kademlia.get_providers(provider_key(&state.offer.sha256, state.offer.protocol_version));
                        state.started(now);
                        tracing::debug!(?query, %transfer_id, attempt = state.attempts, "dispatched Kademlia availability retry");
                        pending_discovery_queries.insert(query, (state.offer.clone(), HashSet::new()));
                    }
                }
            }
            _ = seed_inventory_timer.tick() => {
                #[cfg(feature = "swarm-stress")]
                stress_seed_inventory_peer_counters.retain(|peer, _| active_room_peer_ids.contains(peer));
                schedule_room_seed_inventory_refresh(
                    &mut swarm,
                    &active_room_peer_ids,
                    &bootstrap_addresses,
                    &mut pending_seed_inventory_requests,
                    &mut refreshing_seed_inventory_peers,
                    &mut last_seed_inventory_refresh,
                    &mut RoomSeedInventoryProbeQueue {
                        directory: &peer_directory,
                        allow_cached: matrix.is_none(),
                        allow_nonpreferred: false,
                        queue: &mut queued_seed_inventory_peers,
                        queued: &mut queued_seed_inventory_peer_ids,
                        probing: &mut inventory_probe_peer_ids,
                        dialing: &mut dialing_peer_ids,
                    },
                );
            }
            scheduled = seed_inventory_recovery_timer.tick() => {
                let now = Instant::now();
                let poll_lag = now.saturating_duration_since(scheduled.into_std());
                #[cfg(feature = "swarm-stress")]
                {
                    inventory_worker_poll_lag = poll_lag;
                    inventory_worker_max_poll_lag = inventory_worker_max_poll_lag.max(poll_lag);
                }
                if poll_lag >= SEED_INVENTORY_RECOVERY_SCAN_INTERVAL {
                    tracing::warn!(lag_ms = poll_lag.as_millis() as u64,
                        "seed inventory recovery timer delayed; swarm worker may be starved");
                }
                inventory_recent_serving.retain(|peer, last| active_room_peer_ids.contains(peer) && now.saturating_duration_since(*last) < SEED_INVENTORY_STALE_REQUEST_TIMEOUT);
                pending_seed_inventory_requests.restore_refresh_intent(
                    &mut refreshing_seed_inventory_peers, &last_seed_inventory_refresh,
                    |peer| swarm.is_connected(peer) && peer_has_current_room_authorization(
                        peer, &active_room_peer_ids, &peer_directory, matrix.is_none()),
                );
                pending_seed_inventory_requests.reap_finished_superseded(now, |peer, id| {
                    swarm.behaviour().seed_inventory.is_pending_outbound(peer, id)
                });
                let authorized = |peer: &libp2p::PeerId| peer_has_current_room_authorization(
                    peer, &active_room_peer_ids, &peer_directory, matrix.is_none());
                // Independent push path, bounded per worker. A changed local
                // catalogue is sent promptly; otherwise refresh periodically.
                inventory_push_incoming.retain(|peer, state| authorized(peer) && now.saturating_duration_since(state.updated) < INVENTORY_PUSH_DEADLINE);
                inventory_push_received.retain(|peer, _| authorized(peer));
                inventory_push_last.retain(|peer, _| authorized(peer));
                inventory_push_retry.retain(|peer, _| authorized(peer));
                // Charge timed-out sessions until the behaviour emits a
                // terminal event or the connection closes; never flood it.
                inventory_push_outgoing.retain(|id, state| now.saturating_duration_since(state.started) < INVENTORY_PUSH_DEADLINE * 3
                    || swarm.behaviour().inventory_push.is_pending_outbound(&state.peer, id));
                if let Some(room_id) = active_room_id.as_deref() {
                    let mut peers: Vec<_> = swarm.connected_peers().copied().filter(|peer| authorized(peer)
                        && !inventory_push_outgoing.values().any(|state| state.peer == *peer)
                        && inventory_push_retry.get(peer).is_none_or(|until| now >= *until)
                        && (!provided_files.is_empty() || inventory_push_last.contains_key(peer))
                        && inventory_push_last.get(peer).is_none_or(|(revision, last)| *revision != inventory_push_revision
                            || now.saturating_duration_since(*last) >= INVENTORY_PUSH_INTERVAL)).collect();
                    peers.sort_by_key(|peer| (inventory_push_last.get(peer).map(|(_, at)| *at), peer.to_bytes()));
                    let available = INVENTORY_PUSH_MAX_SESSIONS.saturating_sub(inventory_push_outgoing.len());
                    for peer in peers.into_iter().take(available.min(4)) {
                        let Some(connection) = pending_seed_inventory_requests.selected_connection(&peer, now) else { continue; };
                        let state = InventoryPushOutgoing { peer, connection, snapshot_id: uuid::Uuid::new_v4(),
                            revision: inventory_push_revision, cursor: 0, next_cursor: None, started: now };
                        inventory_push_retry.insert(peer, now + INVENTORY_PUSH_RETRY);
                        if let Some((id, state)) = send_inventory_push_page(&mut swarm, &provided_files, room_id, state) {
                            inventory_push_outgoing.insert(id, state);
                        }
                    }
                }
                pending_seed_inventory_requests.cooldown.retain(|peer, _| authorized(peer));
                pending_seed_inventory_requests.admission.retain(|peer, _| authorized(peer));
                pending_explicit_seed_inventory_refreshes.retain(|peer| authorized(peer));
                pending_seed_inventory_requests.replacements.retain(|peer, replacement| authorized(peer) && now < replacement.deadline + SEED_INVENTORY_REPLACEMENT_DEADLINE);
                pending_seed_inventory_requests.endpoints.retain(|peer, _| authorized(peer) && swarm.is_connected(peer));
                pending_seed_inventory_requests.healthy_connections.retain(|peer, id| authorized(peer) && pending_seed_inventory_requests.endpoints.get(peer).is_some_and(|routes| routes.contains_key(id)));
                pending_seed_inventory_requests.route_failures.retain(|peer, _| authorized(peer));
                pending_seed_inventory_requests.candidates.retain(|peer, candidate| authorized(peer) && pending_seed_inventory_requests.endpoints.get(peer).is_some_and(|routes| routes.contains_key(&candidate.connection)));
                pending_seed_inventory_requests.generation.retain(|peer, _| authorized(peer));
                pending_seed_inventory_requests.refresh_again.retain(|peer| authorized(peer));
                inventory_stalls.retain(|peer, _| authorized(peer));
                // Revoke page eligibility immediately, keeping wire slots charged
                // until their terminal event. Re-authorization needs a fresh pull.
                pending_seed_inventory_requests.current.retain(|_, (peer, _)| authorized(peer));
                refreshing_seed_inventory_peers.retain(|peer| authorized(peer));
                last_seed_inventory_refresh.retain(|peer, _| authorized(peer));
                staged_seed_inventory.retain(|peer, _| authorized(peer) && refreshing_seed_inventory_peers.contains(peer));
                // Oldest waiting peer first; admission is not a failed protocol
                // attempt and must not advance the connection failure budget.
                let ready = pending_seed_inventory_requests.ready_admissions(now);
                for peer in ready {
                    if !swarm.is_connected(&peer) {
                        pending_explicit_seed_inventory_refreshes.insert(peer);
                        if !dialing_peer_ids.contains(&peer) && !inventory_probe_peer_ids.contains(&peer)
                            && queued_seed_inventory_peer_ids.insert(peer) {
                            queued_seed_inventory_peers.push_back(peer);
                        }
                        continue;
                    }
                    if pending_seed_inventory_requests.replacements.contains_key(&peer) { continue; }
                    if !pending_seed_inventory_requests.can_dispatch(peer, now) { continue; }
                    if refreshing_seed_inventory_peers.contains(&peer) { continue; }
                    if let Some(since) = pending_seed_inventory_requests.admission.get(&peer)
                        && now.saturating_duration_since(*since) >= SEED_INVENTORY_ADMISSION_WARN {
                        tracing::warn!(%peer, admission_age_ms = now.saturating_duration_since(*since).as_millis() as u64,
                            "room inventory request waited for a bounded admission slot");
                    }
                    request_room_seed_inventory(&mut swarm, peer, &mut pending_seed_inventory_requests,
                        &mut refreshing_seed_inventory_peers, &mut last_seed_inventory_refresh, true);
                }
                let stale_peers: Vec<_> = refreshing_seed_inventory_peers.iter().copied().collect();
                for peer_id in stale_peers {
                    if !authorized(&peer_id) || !swarm.is_connected(&peer_id) { continue; }
                    if let Some(replacement) = pending_seed_inventory_requests.replacements.get(&peer_id) {
                        if now < replacement.deadline { continue; }
                        // The dial may still finish; its late connection must not
                        // be mistaken for a newer replacement attempt.
                        let id = replacement.connection;
                        pending_seed_inventory_requests.fail_replacement(peer_id, id, now);
                        tracing::warn!(%peer_id, "inventory replacement dial exceeded its recovery deadline");
                    }
                    let delay = inventory_watchdog_delay(&peer_id, inventory_stalls.get(&peer_id).copied().unwrap_or(0));
                    if !pending_seed_inventory_requests.recovery_due(&peer_id, last_seed_inventory_refresh.get(&peer_id), now, delay) { continue; }
                    let stalls = inventory_stalls.entry(peer_id).or_default();
                    // Terminal failures already charged their attempt before releasing the slot.
                    let attempt = pending_seed_inventory_requests.current.iter()
                        .find_map(|(id, (owner, cursor))| (*owner == peer_id).then_some((*id, *cursor)));
                    if let Some((id, _)) = attempt
                        && pending_seed_inventory_requests.count_stall(id, peer_id, stalls)
                        && let Some(connection) = pending_seed_inventory_requests.current_connection(&peer_id)
                    {
                        pending_seed_inventory_requests.record_route_failure(peer_id, connection, now);
                    }
                    let transfer_active = downloads.values().any(|download| download.providers.contains(&peer_id))
                        || inventory_recent_serving.contains_key(&peer_id)
                        || inventory_uploads.values().any(|owner| *owner == peer_id);
                    tracing::warn!(%peer_id, ?attempt, consecutive_stalls = *stalls, transfer_active,
                        connection = ?pending_seed_inventory_requests.current_connection(&peer_id),
                        progress = ?attempt.and_then(|(id, _)| pending_seed_inventory_requests.stream_progress.get(&id))
                            .and_then(|state| state.lock().ok().map(|s| (s.0, s.1.elapsed().as_millis(), s.3, s.4))),
                        phase = ?pending_seed_inventory_requests.phase(&peer_id, now),
                        routes = ?peer_connection_routes.get(&peer_id),
                        worker_poll_lag_ms = poll_lag.as_millis() as u64,
                        "room inventory watchdog detected missing protocol completion");
                    // At the second stall try a different signed route, even if
                    // the current transport is established. Never close a link
                    // carrying an active file transfer for inventory alone.
                    if *stalls >= 2 && !dialing_peer_ids.contains(&peer_id) {
                        // A candidate is not healthy until a complete inventory
                        // round trip. A failed candidate can be retired without
                        // tearing down other routes or active file transfers.
                        if !transfer_active
                            && let Some(candidate) = pending_seed_inventory_requests.candidates.remove(&peer_id)
                        {
                            let _ = swarm.close_connection(candidate.connection);
                            clear_room_seed_inventory_peer_requests(&peer_id, &mut pending_seed_inventory_requests.current, &mut refreshing_seed_inventory_peers);
                            staged_seed_inventory.remove(&peer_id);
                            pending_seed_inventory_requests.admission.entry(peer_id).or_insert(now);
                            pending_seed_inventory_requests.cooldown.insert(peer_id, now + SEED_INVENTORY_RECOVERY_SCAN_INTERVAL);
                            continue;
                        }
                        let old = pending_seed_inventory_requests.endpoints.get(&peer_id);
                        let failed = pending_seed_inventory_requests.current_connection(&peer_id)
                            .and_then(|id| old.and_then(|routes| routes.get(&id)))
                            .or_else(|| old.and_then(|routes| routes.values().next()));
                        // Exclude in-use routes before ranking, so a lower-ranked
                        // signed direct/relay alternative is not accidentally lost.
                        let mut candidates = bootstrap_addresses.get(&peer_id).cloned().unwrap_or_default();
                        candidates.retain(|address| old.is_none_or(|routes| !routes.values().any(|used| used == address)));
                        #[cfg(feature = "swarm-stress")]
                        candidates.retain(|address| stress_forced_peer_dial_addresses.get(&peer_id)
                            .is_none_or(|allowed| allowed.contains(address)));
                        let mut alternatives = failed.map(|addr| inventory_ranked_recovery_routes(
                            peer_id, active_room_announcements.get(&peer_id), &candidates,
                            addr, relay_only(), false,
                        )).unwrap_or_default();
                        alternatives.retain(|address| !pending_seed_inventory_requests.route_failure_score(&peer_id, address, now).0);
                        alternatives.sort_by_key(|address| pending_seed_inventory_requests.route_failure_score(&peer_id, address, now));
                        alternatives.truncate(1);
                        let parallel = old.is_some_and(|routes| routes.len() > 1);
                        // Bound make-before-break to a single extra connection
                        // per peer and a small number of simultaneous replacements.
                        if !alternatives.is_empty()
                            && !parallel
                            && pending_seed_inventory_requests.replacements.len() + pending_seed_inventory_requests.candidates.len() < 16 {
                            let address = alternatives[0].clone();
                            let old_ids = peer_connection_routes.get(&peer_id).map(|routes| routes.keys().copied().collect()).unwrap_or_default();
                            let dial = libp2p::swarm::dial_opts::DialOpts::peer_id(peer_id)
                                .condition(libp2p::swarm::dial_opts::PeerCondition::Always)
                                .addresses(alternatives).build();
                            let id = dial.connection_id();
                            if let Err(error) = swarm.dial(dial) {
                                if !intentional_dial_rejection(&error) {
                                    pending_seed_inventory_requests.penalize_address(peer_id, address, now);
                                }
                                tracing::warn!(%peer_id, %id, %error, "inventory replacement dial rejected");
                            } else {
                                dialing_peer_ids.insert(peer_id);
                                pending_seed_inventory_requests.replacements.insert(peer_id, InventoryReplacement {
                                    address, connection: id, old_connections: old_ids,
                                    deadline: now + SEED_INVENTORY_REPLACEMENT_DEADLINE,
                                });
                                // A dial isn't protocol progress. Preserve the original
                                // deadline so an error can promptly try another route.
                                pending_seed_inventory_requests.cooldown.insert(peer_id, now + inventory_retry_backoff(*stalls));
                                continue;
                            }
                        }
                        // Do not churn a working transport indefinitely. A
                        // bounded breaker admits new trials after a cooling period.
                        if *stalls >= 4 && !(*stalls).is_multiple_of(4) {
                            clear_room_seed_inventory_peer_requests(&peer_id, &mut pending_seed_inventory_requests.current, &mut refreshing_seed_inventory_peers);
                            staged_seed_inventory.remove(&peer_id);
                            pending_seed_inventory_requests.admission.entry(peer_id).or_insert(now);
                            pending_seed_inventory_requests.cooldown.insert(peer_id, now + Duration::from_secs(8));
                            continue;
                        }
                        // With parallel sessions, let selected_connection try the
                        // lowest-penalty survivor before disrupting the whole peer.
                        if parallel && !transfer_active && pending_seed_inventory_requests.has_full_peer_slots(peer_id)
                            && let Some(id) = pending_seed_inventory_requests.current_connection(&peer_id)
                        {
                            // Both wire slots are charged. Retire only the stalled session.
                            let _ = swarm.close_connection(id);
                            pending_seed_inventory_requests.cooldown.insert(peer_id, now + inventory_retry_backoff(*stalls));
                            continue;
                        }
                        if !parallel && inventory_should_reconnect(*stalls, transfer_active) {
                            pending_explicit_seed_inventory_refreshes.insert(peer_id);
                            if swarm.disconnect_peer_id(peer_id).is_ok() {
                                last_seed_inventory_refresh.insert(peer_id, now);
                                continue;
                            }
                            pending_explicit_seed_inventory_refreshes.remove(&peer_id);
                        }
                    }
                    if !pending_seed_inventory_requests.can_dispatch(peer_id, now) {
                        // Keep the current response eligible during a short
                        // adaptive backoff. The next scan may recover the link
                        // even if libp2p never emits a failure for this ID.
                        pending_seed_inventory_requests.cooldown.insert(peer_id, now + inventory_retry_backoff(*stalls));
                        last_seed_inventory_refresh.insert(peer_id, now);
                        continue;
                    }
                    clear_room_seed_inventory_peer_requests(&peer_id, &mut pending_seed_inventory_requests.current,
                        &mut refreshing_seed_inventory_peers);
                    staged_seed_inventory.remove(&peer_id);
                    request_room_seed_inventory(&mut swarm, peer_id, &mut pending_seed_inventory_requests,
                        &mut refreshing_seed_inventory_peers, &mut last_seed_inventory_refresh, true);
                }
                drive_room_seed_inventory_queue(&mut swarm, &active_room_peer_ids, &bootstrap_addresses,
                    &mut RoomSeedInventoryProbeQueue {
                        directory: &peer_directory,
                        allow_cached: matrix.is_none(),
                        allow_nonpreferred: false, queue: &mut queued_seed_inventory_peers,
                        queued: &mut queued_seed_inventory_peer_ids, probing: &mut inventory_probe_peer_ids,
                        dialing: &mut dialing_peer_ids });
            }
            _ = identify_push_timer.tick() => {
                // Keep only the bounded idle working set warm. Active transfer
                // peers stay connected while requests are in flight; once idle,
                // excess provider connections are allowed to expire.
                let connected = swarm.connected_peers()
                    .filter(|peer| {
                        (peer_directory.is_room_trusted(&peer.to_string())
                            || peer_directory.is_trusted(&peer.to_string()))
                        && !refreshing_seed_inventory_peers.contains(peer)
                        && !pending_seed_inventory_requests.candidates.contains_key(peer)
                    })
                    .take(room_peer_connection_limit())
                    .copied()
                    .collect::<Vec<_>>();
                if !connected.is_empty() {
                    let peer_count = connected.len();
                    swarm.behaviour_mut().identify.push(connected);
                    tracing::debug!(peer_count, interval_seconds = P2P_IDENTIFY_PUSH_INTERVAL.as_secs(),
                        "sent Identify Push to retain the bounded idle peer working set");
                }
            }
            _ = reconnect_timer.tick() => {
                // A peer withdrawal or cancelled dial can clear the in-flight
                // dial without a matching completion event. Keep this guard bounded
                // to Peer IDs that are still actively being dialed.
                dialing_peer_ids = swarm.behaviour().route_policy.pending.values().copied().collect();
                relay_fallback_pending.retain(|peer_id| dialing_peer_ids.contains(peer_id));
                let now = Instant::now();
                let authorized = |peer: &libp2p::PeerId| peer_is_allowed_in_active_overlay(
                    peer, matrix.is_some(), &active_room_peer_ids, &peer_directory);
                {
                    let policy = &mut swarm.behaviour_mut().route_policy;
                    policy.required.retain(|peer| authorized(peer));
                    policy.last_priority_attempt.retain(|peer, _| policy.required.contains(peer));
                    policy.route_failures.retain(|(peer, address), _| authorized(peer)
                        && bootstrap_addresses.get(peer).is_some_and(|routes| routes.contains(address)));
                    policy.direct_control_peers.retain(|peer| authorized(peer));
                }
                // Required circuit recovery gets a dedicated, bounded budget
                // ahead of background expansion, independent of the idle cap.
                let mut required: Vec<_> = swarm.behaviour().route_policy.required.iter().copied().collect();
                required.sort_by_key(|peer| (swarm.behaviour().route_policy.last_priority_attempt.get(peer).copied(), peer.to_bytes()));
                let mut priority_inflight = required.iter().filter(|peer| swarm.behaviour().route_policy.pending_for(peer)).count();
                for peer_id in required {
                    if priority_inflight >= 8 { break; }
                    if swarm.is_connected(&peer_id) || dialing_peer_ids.contains(&peer_id) { continue; }
                    let candidates = bootstrap_addresses.get(&peer_id).map(Vec::as_slice).unwrap_or_default();
                    let policy = &swarm.behaviour().route_policy;
                    // An accepted remote reservation cannot be inferred from an
                    // address; the HOP handshake remains authoritative.
                    let signed = active_room_announcements.get(&peer_id).and_then(|record|
                        discovery::verify_announcement_details(&record.signed_announcement, &record.matrix_user_id));
                    let explicit = peer_directory.is_explicit_bootstrap(&peer_id.to_string());
                    let routes: Vec<_> = policy.available_routes(peer_id, candidates, now).into_iter().filter(|route|
                        (explicit || signed.as_ref().is_some_and(|record| record.addresses.iter()
                            .filter_map(|address| split_peer_address(address).ok())
                            .any(|(address, owner)| owner == peer_id && address == *route)))
                        && policy.allows_dial(peer_id, std::slice::from_ref(route), relay_only())).collect();
                    if routes.is_empty() { continue; }
                    let dial = libp2p::swarm::dial_opts::DialOpts::peer_id(peer_id)
                        .condition(libp2p::swarm::dial_opts::PeerCondition::Disconnected)
                        .addresses(routes.clone()).build();
                    let connection_id = dial.connection_id();
                    swarm.behaviour_mut().route_policy.last_priority_attempt.insert(peer_id, now);
                    match swarm.dial(dial) {
                        Ok(()) => {
                            dialing_peer_ids.insert(peer_id);
                            relay_fallback_pending.insert(peer_id);
                            priority_inflight += 1;
                            #[cfg(feature = "swarm-stress")]
                            if swarm.behaviour().route_policy.pins.contains_key(&peer_id) {
                                let count = swarm.behaviour_mut().route_policy.priority_dials.entry(peer_id).or_default();
                                *count = count.saturating_add(1);
                            }
                            tracing::info!(%peer_id, %connection_id, ?routes, "prioritized required circuit reconnect");
                        }
                        Err(error) => {
                            if !intentional_dial_rejection(&error)
                                && !matches!(&error, libp2p::swarm::DialError::Transport(_)) {
                                for route in &routes {
                                    swarm.behaviour_mut().route_policy.record_route_failure(peer_id, route, now);
                                }
                            }
                            tracing::debug!(%peer_id, %connection_id, %error, "required circuit dial could not start");
                        }
                    }
                }
                let connected_room_peers = swarm.connected_peers()
                    .filter(|peer| peer_directory.is_room_trusted(&peer.to_string()))
                    .count();
                let mut dialing_room_peers = dialing_peer_ids.iter()
                    .filter(|peer| peer_directory.is_room_trusted(&peer.to_string()))
                    .count();
                let reconnect_exclusions = swarm.connected_peers()
                    .map(ToString::to_string)
                    .chain(dialing_peer_ids.iter().map(ToString::to_string))
                    .chain(swarm.behaviour().route_policy.pins.keys().map(ToString::to_string))
                    .chain(swarm.behaviour().route_policy.required.iter().filter(|peer|
                        swarm.behaviour().route_policy.strict(peer, relay_only())).map(ToString::to_string))
                    .collect::<HashSet<_>>();
                let mut retry_state_changed = false;
                // retry_candidates_excluding returns every saved address for
                // a bounded set of peers. Group by Peer ID so a reconnect is
                // one multi-address attempt rather than a retry that repeatedly
                // gets stuck on the same primary relay.
                let mut retry_addresses_by_peer = HashMap::<libp2p::PeerId, Vec<Multiaddr>>::new();
                for address in peer_directory.retry_candidates_excluding_with_cached_room(
                    unix_time(),
                    crate::config::current().network.max_reconnect_peers_per_tick,
                    &reconnect_exclusions,
                    matrix.is_none(),
                ) {
                    let Ok((transport, peer_id)) = split_peer_address(&address) else { continue; };
                    let addresses = retry_addresses_by_peer.entry(peer_id).or_default();
                    if !addresses.contains(&transport) {
                        addresses.push(transport);
                    }
                }

                for (peer_id, addresses) in retry_addresses_by_peer {
                    #[cfg(feature = "swarm-stress")]
                    let addresses = stress_forced_peer_dial_addresses.get(&peer_id)
                        .cloned()
                        .unwrap_or(addresses);
                    // An empty stress pin means the peer must not initiate a
                    // competing connection in this one-way circuit scenario.
                    #[cfg(feature = "swarm-stress")]
                    if stress_forced_peer_dial_addresses.contains_key(&peer_id)
                        && addresses.is_empty()
                    {
                        continue;
                    }
                    let relay_only_mode = relay_only();
                    let addresses = if relay_only_mode {
                        relay_circuit_transport_addresses(&addresses)
                    } else {
                        addresses
                    };
                    if relay_only_mode && addresses.is_empty() {
                        continue;
                    }
                    if peer_id == *swarm.local_peer_id()
                        || swarm.is_connected(&peer_id)
                        || dialing_peer_ids.contains(&peer_id)
                        || !peer_is_allowed_in_active_overlay(
                            &peer_id,
                            matrix.is_some(),
                            &active_room_peer_ids,
                            &peer_directory,
                        )
                    {
                        continue;
                    }
                    let is_room_peer = peer_directory.is_room_trusted(&peer_id.to_string());
                    if is_room_peer
                        && connected_room_peers + dialing_room_peers >= room_peer_connection_limit()
                    {
                        continue;
                    }
                    let dial_builder = libp2p::swarm::dial_opts::DialOpts::peer_id(peer_id)
                        .condition(libp2p::swarm::dial_opts::PeerCondition::Disconnected)
                        .addresses(addresses.clone());
                    #[cfg(feature = "swarm-stress")]
                    let forced_route = stress_forced_peer_dial_addresses.contains_key(&peer_id);
                    #[cfg(not(feature = "swarm-stress"))]
                    let forced_route = false;
                    let dial_opts = if forced_route || relay_only() {
                        // Stress pins and production relay-only mode must not silently
                        // regain direct addresses from behaviour address providers.
                        dial_builder.build()
                    } else {
                        dial_builder.extend_addresses_through_behaviour().build()
                    };
                    match swarm.dial(dial_opts) {
                        Ok(_) => {
                            if !bootstrap_ids.contains(&peer_id) { bootstrap_ids.push(peer_id); }
                            dialing_peer_ids.insert(peer_id);
                            if is_room_peer { dialing_room_peers += 1; }
                            peer_directory.mark_dialing(&peer_id.to_string(), unix_time());
                            retry_state_changed = true;
                            info!(
                                %peer_id,
                                routes = addresses.len(),
                                "automatic P2P reconnect dial started across saved direct and relay routes"
                            );
                        }
                        Err(error) => {
                            peer_directory.mark_failed(&peer_id.to_string());
                            retry_state_changed = true;
                            warn!(%error, %peer_id, routes = addresses.len(), "automatic P2P multi-address reconnect dial failed");
                        }
                    }
                }
                if retry_state_changed {
                    peer_directory_dirty = true;
                }
            }
            _ = announcement_timer.tick(), if matrix.is_some()
                && (!current_announcement_addresses.is_empty() || publication.has_sent()) => {
                let Some(kind) = network.discovery_kind(&current_announcement_addresses) else {
                    tracing::debug!("deferred discovery refresh: no current P2P route");
                    continue;
                };
                match publish_peer_announcement_if_online(
                    matrix.as_ref(),
                    &identity,
                    pqc_identity.as_ref(),
                    kind,
                    current_announcement_addresses.clone(),
                    relay_server_enabled,
                    relay_load_tracker.snapshot(relay_server_enabled),
                ).await {
                    Ok(()) => {
                        publication.confirm(&current_announcement_addresses);
                        public_address_announced = nat_is_public;
                        candidate_address_announced = !nat_is_public
                            && active_relay_address.is_none()
                            && !current_announcement_addresses.is_empty();
                    }
                    Err(error) => warn!(%error, "could not refresh the signed Matrix peer announcement"),
                }
            }
            _ = upnp_timer.tick(), if !skip_desktop_setup => {
                if let Some(mappings) = upnp_mappings.as_mut() {
                    let mapping_missing = mappings.tcp == UpnpMappingState::Missing
                        || mappings.udp == UpnpMappingState::Missing;
                    if (mapping_missing || last_upnp_renewal.elapsed() >= UPNP_RENEW_INTERVAL)
                        && mappings.refresh().await
                    {
                        last_upnp_renewal = tokio::time::Instant::now();
                    }
                } else {
                    upnp_mappings = discover_upnp_port_mappings(listen_port, &download_updates, false).await;
                    last_upnp_renewal = tokio::time::Instant::now();
                }
            }
            _ = &mut fallback_timer, if can_promote && !connected_to_bootstrap && !fallback_attempted && !server_mode => {
                promote_to_server(&mut swarm);
                server_mode = true;
                publish_pending_providers(&mut swarm, &mut pending_providers, &mut pending_provider_queries, &mut provider_publications, provider_topology_generation);
                fallback_attempted = true;
            }
            Some(joined) = finalizations.join_next(), if !finalizations.is_empty() => {
                let (offer, providers, result): (FileOffer, Vec<libp2p::PeerId>, Result<PathBuf>) =
                    joined.context("download finalization task stopped unexpectedly")?;
                finalizing.remove(&offer.transfer_id);
                let phase = match result {
                    Ok(path) => {
                        for peer in providers {
                            if peer_is_allowed_in_active_overlay(&peer, matrix.is_some(), &active_room_peer_ids, &peer_directory)
                                && offer.origin_room_id.as_ref().is_none_or(|room| Some(room) == active_room_id.as_ref()) {
                                swarm.behaviour_mut().recipient_progress.send_request(&peer, RecipientProgressRequest {
                                    transfer_id: offer.transfer_id.clone(), filename: offer.filename.clone(),
                                    completed_bytes: offer.total_bytes, total_bytes: offer.total_bytes, complete: true,
                                });
                            }
                        }
                        match pending_download_seeds.enqueue_and_schedule(offer.clone(), &provided_files, &downloads_dir,
                            &data_dir, command_sender.clone(), download_updates.clone()).await {
                            Ok(()) => {
                                completed_transfer_ids.insert(offer.transfer_id.clone());
                                if let Err(error) = save_completed_transfer_ids(&completed_transfer_ids_path, &completed_transfer_ids).await {
                                    warn!(%error, "could not persist completed transfer receipt");
                                }
                            }
                            Err(error) => { warn!(%error, "could not queue verified download for seeding"); }
                        }
                        let _ = download_updates.send(format!("Downloaded {} to {}", offer.filename, path.display()));
                        transfer::TransferPhase::Complete
                    }
                    Err(error) => {
                        let _ = download_updates.send(format!("Download of {} failed verification/save: {error:#}", offer.filename));
                        transfer::TransferPhase::Failed
                    }
                };
                let _ = transfer_updates.send(transfer::TransferProgress {
                    transfer_id: offer.transfer_id, origin_room_id: offer.origin_room_id, filename: offer.filename,
                    direction: transfer::TransferDirection::Incoming, phase, completed_bytes: offer.total_bytes,
                    total_bytes: offer.total_bytes, provider_count: None, sha256: Some(offer.sha256),
                });
            }
            command = async {
                if let Some(task) = &mut catalog_write {
                    // Keep polling the swarm while committing. Process catalog completions
                    // before the next command, including shutdown and conflicting updates.
                    let (catalog, command) = task.await.context("provider catalog writer stopped")?;
                    idle_catalog = Some(catalog);
                    catalog_write = None;
                    Ok::<_, anyhow::Error>(Some(command))
                } else {
                    Ok(commands.recv().await)
                }
            } => {
                let Some(command) = command? else { break; };
                let mut room_sender = None;
                let command = match command {
                    Command::DownloadOfferFromRoomPeers { mut offer, room_id, provider_peer_ids, completed } => {
                        let providers = match authorize_room_seed_providers(
                            &room_id, active_room_id.as_deref(), &provider_peer_ids,
                            &active_room_peer_ids, &peer_directory, matrix.is_none(),
                        ) {
                            Ok(providers) => providers,
                            Err(error) => { let _ = completed.send(Err(error)); continue; }
                        };
                        offer.origin_room_id = Some(room_id.clone());
                        // Handle this command inline. Sending to our own full queue
                        // while waiting for space would stall the worker indefinitely.
                        let _ = completed.send(Ok(()));
                        Command::DownloadOffer {
                            offer, attempt: 0, manual: true, room_hint: Some((room_id, providers)),
                        }
                    }
                    Command::RoomOffer(item) => {
                        room_sender = Some(item.sender);
                        Command::DownloadOffer { offer: item.offer, attempt: 0, manual: false, room_hint: None }
                    }
                    Command::DispatchDownloadRetry { transfer_id, due } => {
                        let Some(retry) = retry_context.take_dispatched_retry(&transfer_id, due) else {
                            continue;
                        };
                        Command::DownloadOffer { offer: retry.offer, attempt: retry.attempt, manual: retry.manual, room_hint: None }
                    }
                    other => other,
                };
                match command {
                    Command::RoomOffer(_) | Command::DownloadOfferFromRoomPeers { .. } | Command::DispatchDownloadRetry { .. } => unreachable!("normalized above"),
                    Command::ProvideFile { offer, path, download_path, ciphertext_sha256, completed } => {
                        let mut catalog = idle_catalog.take().context("missing idle provider catalog")?;
                        catalog_write = Some(tokio::spawn(async move {
                            let result = catalog.register_verified(offer.clone(), &path, ciphertext_sha256).await;
                            (catalog, Command::ProviderRegistered { offer, path, download_path, result, completed })
                        }));
                    }
                    Command::ProviderRegistered { offer, path, download_path, result, completed } => {
                        // Keep an independent path for cleanup if registration fails;
                        // the async registration path moves the owned path on success.
                        let cleanup_path = path.clone();
                        let result: Result<()> = async {
                            let digest = offer.sha256.clone();
                            let protocol_version = offer.protocol_version;
                            let provider = (digest.clone(), protocol_version);
                            let transfer_id = offer.transfer_id.clone();
                            result.context("could not persist encrypted P2P provider snapshot")?;
                            provided_files.insert(transfer_id, SharedFile { offer, path, download_path });
                            inventory_push_revision = inventory_push_revision.saturating_add(1);
                            let _ = seeded_files_tx.send(
                                provided_files.iter().map(|(transfer_id, shared)| (
                                    transfer_id.clone(),
                                    SeededFile {
                                        transfer_id: transfer_id.clone(),
                                        sha256: shared.offer.sha256.clone(),
                                        protocol_version: shared.offer.protocol_version,
                                        filename: shared.offer.filename.clone(),
                                        total_bytes: shared.offer.total_bytes,
                                        download_path: shared.download_path.clone(),
                                    },
                                )).collect(),
                            );

                            // Shared content has one publication state, independently of local persistence.
                            let now = Instant::now();
                            let state = provider_publications.entry(provider.clone())
                                .or_insert_with(|| ProviderPublicationState::new(now));
                            if state.phase == ProviderPublicationPhase::Published {
                                state.phase = ProviderPublicationPhase::Queued;
                                state.queued_at = now;
                                state.retry_at = now;
                            }
                            if matches!(state.phase, ProviderPublicationPhase::Queued | ProviderPublicationPhase::Backoff) {
                                queue_pending_provider(&mut pending_providers, provider);
                            }
                            if server_mode && swarm.connected_peers().next().is_some() {
                                publish_pending_providers(&mut swarm, &mut pending_providers, &mut pending_provider_queries,
                                    &mut provider_publications, provider_topology_generation);
                            }
                            Ok(())
                        }.await;
                        if let Err(error) = &result {
                            warn!(%error, "could not register P2P file provider");
                            // The caller created this uniquely named encrypted snapshot
                            // for this registration attempt. Do not leave it orphaned
                            // when the persistent catalog rejects or cannot save it.
                            if let Err(cleanup_error) = tokio::fs::remove_file(&cleanup_path).await
                                && cleanup_error.kind() != ErrorKind::NotFound
                            {
                                warn!(%cleanup_error, path = %cleanup_path.display(), "could not remove unregistered provider snapshot");
                            }
                        }
                        let _ = completed.send(result);
                    }
                    Command::StopSeeding { transfer_id, completed } => {
                        let mut catalog = idle_catalog.take().context("missing idle provider catalog")?;
                        catalog_write = Some(tokio::spawn(async move {
                            let result = catalog.unregister(&transfer_id).await;
                            (catalog, Command::ProviderUnregistered { transfer_id, result, completed })
                        }));
                    }
                    Command::ProviderUnregistered { transfer_id, result, completed } => {
                        let result: Result<bool> = async {
                            let Some((offer, snapshot_path)) =
                                result?
                            else {
                                return Ok(false);
                            };

                            provided_files.remove(&transfer_id);
                            inventory_push_revision = inventory_push_revision.saturating_add(1);
                            authorized_recipients.remove(&transfer_id);
                            latest_remote_progress.retain(|(id, _), _| id != &transfer_id);
                            let provider = (offer.sha256.clone(), offer.protocol_version);
                            let another_seed_uses_same_content = provider_key_has_local_seed(&provided_files, &provider);
                            if !another_seed_uses_same_content {
                                pending_providers.retain(|pending| pending != &provider);
                                // Ignore any late completion event for a publication
                                // query that was started before the user stopped this seed.
                                let retired: Vec<_> = pending_provider_queries.iter().filter_map(|(id, pending)| (pending == &provider).then_some(*id)).collect();
                                for id in retired {
                                    pending_provider_queries.remove(&id);
                                    finish_kad_query(&mut swarm, id);
                                }
                                provider_publications.remove(&provider);
                                swarm.behaviour_mut().kademlia.stop_providing(
                                    &provider_key(&provider.0, provider.1),
                                );
                                published_providers.remove(&provider);
                            }

                            let _ = seeded_files_tx.send(
                                provided_files.iter().map(|(transfer_id, shared)| (
                                    transfer_id.clone(),
                                    SeededFile {
                                        transfer_id: transfer_id.clone(),
                                        sha256: shared.offer.sha256.clone(),
                                        protocol_version: shared.offer.protocol_version,
                                        filename: shared.offer.filename.clone(),
                                        total_bytes: shared.offer.total_bytes,
                                        download_path: shared.download_path.clone(),
                                    },
                                )).collect(),
                            );

                            if let Err(error) = tokio::fs::remove_file(&snapshot_path).await
                                && error.kind() != ErrorKind::NotFound
                            {
                                // The catalogue and Kademlia entry are already removed.
                                // A leftover encrypted snapshot is harmless; never touch
                                // the plaintext download in the Downloads directory.
                                warn!(
                                    %error,
                                    path = %snapshot_path.display(),
                                    transfer_id = %transfer_id,
                                    "could not remove encrypted snapshot after stopping its seed"
                                );
                            }
                            info!(%transfer_id, filename = %offer.filename, "stopped seeding completed download");
                            Ok(true)
                        }.await;
                        let _ = completed.send(result);
                    }
                    Command::CompletedDownloadSeedingFinished { transfer_id, success } => {
                        if let Err(error) = pending_download_seeds.finish(&transfer_id, success).await {
                            warn!(%error, %transfer_id, "could not update durable completed-download seed queue");
                        }
                        if let Err(error) = pending_download_seeds.schedule(
                            &provided_files, &downloads_dir, &data_dir,
                            command_sender.clone(), download_updates.clone(),
                        ).await {
                            warn!(%error, "could not schedule the next completed-download seed job");
                        }
                    }
                    Command::RequestMatrixFallback { offer } => {
                        let transfer_id = offer.transfer_id.clone();
                        if completed_transfer_ids.contains(&transfer_id)
                            || downloads.contains_key(&transfer_id)
                            || finalizing.contains(&transfer_id)
                            || cancelled_download_ids.contains(&transfer_id)
                            || fallback_pending_ids.contains_key(&transfer_id)
                            || !matrix.as_ref().map(|controller| controller.auto_download_enabled()).unwrap_or(offline_auto_download)
                        {
                            continue;
                        }
                        if fallback_pending_ids.len() >= MAX_PENDING_MATRIX_FALLBACKS {
                            let _ = download_updates.send(format!(
                                "Pending Matrix fallback limit reached; cannot queue fallback for {transfer_id} yet."
                            ));
                            continue;
                        }
                        let Some(matrix_controller) = matrix.as_ref() else {
                            let _ = download_updates.send(format!("P2P transfer {transfer_id} failed; Matrix fallback is unavailable in offline mode."));
                            continue;
                        };
                        let Some(origin_room_id) = offer.origin_room_id.as_deref() else {
                            warn!(%transfer_id, "cannot request Matrix fallback because the originating room ID is unknown");
                            let _ = download_updates.send(format!(
                                "Cannot request Matrix fallback for {} because its originating room is unknown; retry P2P manually.",
                                offer.filename
                            ));
                            continue;
                        };
                        fallback_pending_ids.insert(
                            transfer_id.clone(),
                            PendingMatrixFallback::from_offer(&offer),
                        );
                        if let Err(error) = save_pending_matrix_fallback_ids(
                            &fallback_pending_ids_path,
                            &fallback_pending_ids,
                        ).await {
                            fallback_pending_ids.remove(&transfer_id);
                            warn!(%error, %transfer_id, "could not persist pending Matrix fallback state");
                            continue;
                        }
                        pending_fallback_offers.insert(transfer_id.clone(), offer.clone());
                        match matrix_controller.request_matrix_fallback(
                            &transfer_id,
                            origin_room_id,
                        ).await {
                            Ok(()) => {
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: transfer_id.clone(),
                                    origin_room_id: offer.origin_room_id.clone(),
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::FallbackPending,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: None,
                                    sha256: None,
                                });
                                let _ = download_updates.send(format!(
                                    "No P2P provider completed transfer {transfer_id}; requested encrypted Matrix fallback. Waiting for the encrypted fallback to arrive."
                                ));
                                info!(%transfer_id, "requested Matrix fallback for failed P2P transfer");
                            }
                            Err(error) => {
                                fallback_pending_ids.remove(&transfer_id);
                                pending_fallback_offers.remove(&transfer_id);
                                if let Err(save_error) = save_pending_matrix_fallback_ids(
                                    &fallback_pending_ids_path,
                                    &fallback_pending_ids,
                                ).await {
                                    warn!(%save_error, %transfer_id, "could not roll back failed Matrix fallback request state");
                                }
                                warn!(%error, %transfer_id, "could not request Matrix fallback");
                            }
                        }
                    }
                    Command::MatrixTransferUpdate(update) => {
                        let Some(expected) = fallback_pending_ids.get(&update.transfer_id) else {
                            continue;
                        };
                        if !fallback_update_matches(expected, &update) {
                            warn!(
                                transfer_id = %update.transfer_id,
                                filename = %update.filename,
                                "ignored Matrix transfer status that did not match the pending P2P fallback manifest"
                            );
                            continue;
                        }
                        match update.phase {
                            transfer::TransferPhase::Complete => {
                                let fallback_seed_queued = if let Some(offer) = pending_fallback_offers.get(&update.transfer_id).cloned() {
                                    match pending_download_seeds.enqueue_and_schedule(
                                        offer,
                                        &provided_files,
                                        &downloads_dir,
                                        &data_dir,
                                        command_sender.clone(),
                                        download_updates.clone(),
                                    ).await {
                                        Ok(()) => true,
                                        Err(error) => {
                                            warn!(%error, transfer_id = %update.transfer_id, "could not persist completed Matrix fallback for automatic seeding");
                                            false
                                        }
                                    }
                                } else { false };
                                if pending_fallback_offers.contains_key(&update.transfer_id)
                                    && !fallback_seed_queued
                                {
                                    warn!(
                                        transfer_id = %update.transfer_id,
                                        "leaving completed Matrix fallback unacknowledged because its P2P seed handoff was not persisted"
                                    );
                                    continue;
                                }
                                let newly_completed = completed_transfer_ids.insert(update.transfer_id.clone());
                                if let Err(error) = save_completed_transfer_ids(
                                    &completed_transfer_ids_path,
                                    &completed_transfer_ids,
                                ).await {
                                    if newly_completed {
                                        completed_transfer_ids.ids.remove(&update.transfer_id);
                                        completed_transfer_ids.insertion_order.retain(|id| id != &update.transfer_id);
                                    }
                                    warn!(%error, transfer_id = %update.transfer_id, "could not persist completed Matrix fallback receipt");
                                    continue;
                                }
                                if let Some(controller) = matrix.as_ref()
                                    && let Some(origin_room_id) = expected.origin_room_id.as_deref()
                                {
                                    let success = match controller.acknowledge_matrix_fallback(
                                        &update.transfer_id,
                                        origin_room_id,
                                    ).await {
                                        Ok(()) => true,
                                        Err(error) => {
                                            warn!(
                                                %error,
                                                transfer_id = %update.transfer_id,
                                                "could not acknowledge received Matrix fallback to the original sender"
                                            );
                                            false
                                        }
                                    };
                                    let _ = command_sender.send(Command::FallbackAcknowledgementSent {
                                        transfer_id: update.transfer_id.clone(),
                                        success,
                                    }).await;
                                }
                                let _ = download_updates.send(format!(
                                    "Matrix fallback for {} was received, authenticated, and saved.",
                                    update.filename
                                ));
                                if fallback_seed_queued {
                                    pending_fallback_offers.remove(&update.transfer_id);
                                }                                let _ = transfer_updates.send(update);
                            }
                            transfer::TransferPhase::Failed => {
                                fallback_pending_ids.remove(&update.transfer_id);
                                pending_fallback_offers.remove(&update.transfer_id);
                                if let Err(error) = save_pending_matrix_fallback_ids(
                                    &fallback_pending_ids_path,
                                    &fallback_pending_ids,
                                ).await {
                                    warn!(%error, transfer_id = %update.transfer_id, "could not clear failed Matrix fallback state");
                                }
                                let _ = download_updates.send(format!(
                                    "Matrix fallback for {} failed; retry with P2P or request fallback again.",
                                    update.filename
                                ));
                                let _ = transfer_updates.send(update);
                            }
                            _ => {}
                        }
                    }
                    Command::FallbackRetryReady { transfer_id, sender, room_id } => {
                        let key = (transfer_id.clone(), sender.clone(), room_id.clone());
                        fallback_retry_scheduled.remove(&key);
                        if fallback_acknowledgements.contains(&transfer_id, &sender, &room_id)
                            || fallback_inflight.contains(&key)
                            || fallback_queued_ids.contains(&key)
                        {
                            continue;
                        }
                        let _ = command_sender.send(Command::FallbackRequested {
                            transfer_id,
                            sender,
                            room_id,
                        }).await;
                    }
                    Command::FallbackAcknowledgementSent { transfer_id, success } => {
                        fallback_ack_retry_scheduled.remove(&transfer_id);
                        if !success {
                            schedule_fallback_ack_retry(
                                &command_sender,
                                &mut fallback_ack_retry_scheduled,
                                transfer_id,
                            );
                            continue;
                        }
                        let Some(expected) = fallback_pending_ids.remove(&transfer_id) else {
                            continue;
                        };
                        if let Err(error) = save_pending_matrix_fallback_ids(
                            &fallback_pending_ids_path,
                            &fallback_pending_ids,
                        ).await {
                            fallback_pending_ids.insert(transfer_id.clone(), expected);
                            warn!(%error, %transfer_id, "could not persist completed Matrix fallback acknowledgement outbox");
                            schedule_fallback_ack_retry(
                                &command_sender,
                                &mut fallback_ack_retry_scheduled,
                                transfer_id,
                            );
                        } else {
                            info!(%transfer_id, "cleared pending Matrix fallback after its completion acknowledgement was sent");
                        }
                    }
                    Command::RetryFallbackAcknowledgement { transfer_id } => {
                        fallback_ack_retry_scheduled.remove(&transfer_id);
                        if !completed_transfer_ids.contains(&transfer_id)
                            || !fallback_pending_ids.contains_key(&transfer_id)
                        {
                            continue;
                        }
                        let Some(controller) = matrix.as_ref() else {
                            continue;
                        };
                        let Some(expected) = fallback_pending_ids.get(&transfer_id) else {
                            continue;
                        };
                        let Some(origin_room_id) = expected.origin_room_id.as_deref() else {
                            warn!(%transfer_id, "cannot retry Matrix fallback acknowledgement because its origin room is unknown");
                            continue;
                        };
                        let success = match controller.acknowledge_matrix_fallback(
                            &transfer_id,
                            origin_room_id,
                        ).await {
                            Ok(()) => true,
                            Err(error) => {
                                warn!(%error, %transfer_id, "retrying Matrix fallback completion acknowledgement failed");
                                false
                            }
                        };
                        let _ = command_sender.send(Command::FallbackAcknowledgementSent {
                            transfer_id,
                            success,
                        }).await;
                    }
                    Command::FallbackCompleted { transfer_id, sender, room_id } => {
                        let acknowledgement_key = (transfer_id.clone(), sender.clone(), room_id.clone());
                        if !fallback_send_attempts.contains_attempt_for(&acknowledgement_key) {
                            warn!(
                                %transfer_id,
                                %sender,
                                %room_id,
                                "ignored unsolicited Matrix fallback completion acknowledgement without a prior send attempt"
                            );
                            continue;
                        }
                        let previous_acknowledgements = fallback_acknowledgements.clone();
                        if fallback_acknowledgements.insert(
                            transfer_id.clone(),
                            sender.clone(),
                            room_id.clone(),
                        ) {
                            if let Err(error) = save_fallback_acknowledgements(
                                &fallback_acknowledgements_path,
                                &fallback_acknowledgements,
                            ).await {
                                fallback_acknowledgements = previous_acknowledgements;
                                warn!(%error, %transfer_id, %sender, "could not persist fallback completion acknowledgement");
                            } else {
                                let acknowledged = (transfer_id.clone(), sender.clone(), room_id.clone());
                                fallback_last_sent.remove(&acknowledged);
                                fallback_retry_scheduled.remove(&acknowledged);
                                let previous_attempts = fallback_send_attempts.clone();
                                fallback_send_attempts.remove(&acknowledged);
                                if let Err(error) = save_fallback_send_attempts(
                                    &fallback_send_attempts_path,
                                    &fallback_send_attempts,
                                ).await {
                                    fallback_send_attempts = previous_attempts;
                                    warn!(%error, %transfer_id, %sender, "could not clear acknowledged Matrix fallback send attempts");
                                }
                                fallback_queued_ids.remove(&acknowledged);
                                pending_fallback_sends.retain(|key| key != &acknowledged);
                                info!(%transfer_id, %sender, "recorded recipient acknowledgement for completed Matrix fallback");
                            }
                        }
                    }
                    Command::FallbackSendFinished { transfer_id, sender, room_id, success } => {
                        let key = (transfer_id.clone(), sender.clone(), room_id.clone());
                        fallback_inflight.remove(&key);
                        if !fallback_acknowledgements.contains(&transfer_id, &sender, &room_id) {
                            remember_fallback_send(&mut fallback_last_sent, key.clone(), Instant::now());
                            if fallback_send_attempts.attempts_for(&key) < MAX_FALLBACK_SEND_ATTEMPTS {
                                schedule_fallback_send_retry(
                                    &command_sender,
                                    &mut fallback_retry_scheduled,
                                    transfer_id.clone(),
                                    sender.clone(),
                                    room_id.clone(),
                                );
                            } else {
                                let _ = download_updates.send(format!(
                                    "Matrix fallback to {sender} reached its {}-attempt limit in room {room_id}; the recipient has not acknowledged receipt.",
                                    MAX_FALLBACK_SEND_ATTEMPTS
                                ));
                            }
                        }
                        if !success {
                            warn!(%transfer_id, %sender, "Matrix fallback delivery failed; a bounded retry is scheduled");
                        }
                        if let Some(next) = pending_fallback_sends.pop_front() {
                            fallback_queued_ids.remove(&next);
                            let _ = command_sender.send(Command::FallbackRequested {
                                transfer_id: next.0,
                                sender: next.1,
                                room_id: next.2,
                            }).await;
                        }
                    }
                    Command::FallbackRequested { transfer_id, sender, room_id } => {
                        let key = (transfer_id.clone(), sender.clone(), room_id.clone());
                        if fallback_acknowledgements.contains(&transfer_id, &sender, &room_id)
                            || fallback_inflight.contains(&key)
                            || fallback_queued_ids.contains(&key)
                            || fallback_send_attempts.attempts_for(&key) >= MAX_FALLBACK_SEND_ATTEMPTS
                            || fallback_send_recently_started(&fallback_last_sent, &key, Instant::now())
                        {
                            continue;
                        }
                        let Some(shared) = provided_files.get(&transfer_id) else {
                            let _ = download_updates.send(format!(
                                "Cannot fulfill Matrix fallback for {transfer_id} requested by {sender}: the encrypted provider snapshot is not available on this device."
                            ));
                            warn!(%transfer_id, %sender, "received Matrix fallback request but the encrypted P2P snapshot is not available locally");
                            continue;
                        };
                        let Some(matrix_controller) = matrix.clone() else {
                            let _ = download_updates.send(format!("Cannot fulfill Matrix fallback for {transfer_id} while running offline."));
                            continue;
                        };
                        // This also covers queued, replayed and delayed fallback requests.
                        // Do not spend a durable send attempt on a recovered P2P route.
                        if !connected_room_devices(&peer_directory, &active_room_peer_ids,
                            &connected_peer_ids, &room_id, &sender).is_empty()
                        {
                            info!(%transfer_id, "keeping connected recipient on P2P instead of Matrix fallback");
                            continue;
                        }
                        if fallback_inflight.len() >= MAX_MATRIX_FALLBACK_SENDS_IN_FLIGHT {
                            if pending_fallback_sends.len() >= MAX_QUEUED_MATRIX_FALLBACK_SENDS {
                                let _ = download_updates.send(format!(
                                    "Matrix fallback send queue is full; request for {} from {} was not queued.",
                                    shared.offer.filename, sender
                                ));
                                continue;
                            }
                            pending_fallback_sends.push_back(key.clone());
                            fallback_queued_ids.insert(key);
                            continue;
                        }
                        let previous_attempts = fallback_send_attempts.clone();
                        fallback_send_attempts.record_attempt(key.clone());
                        if let Err(error) = save_fallback_send_attempts(
                            &fallback_send_attempts_path,
                            &fallback_send_attempts,
                        ).await {
                            fallback_send_attempts = previous_attempts;
                            warn!(%error, %transfer_id, %sender, "could not persist Matrix fallback send attempt; refusing to send without a durable retry budget");
                            continue;
                        }
                        remember_fallback_send(&mut fallback_last_sent, key.clone(), Instant::now());
                        let offer = shared.offer.clone();
                        let path = shared.path.clone();
                        fallback_inflight.insert(key.clone());
                        let updates = download_updates.clone();
                        let commands = command_sender.clone();
                        tokio::spawn(async move {
                            let success = match matrix_controller.send_p2p_matrix_fallback(
                                &offer,
                                &path,
                                &room_id,
                            ).await {
                                Ok(()) => {
                                    info!(%transfer_id, %sender, "fulfilled P2P fallback request through encrypted Matrix transfer");
                                    true
                                }
                                Err(error) => {
                                    let _ = updates.send(format!(
                                        "Matrix fallback for {} requested by {} could not be sent: {error:#}",
                                        offer.filename, sender
                                    ));
                                    warn!(%error, %transfer_id, %sender, "could not fulfill P2P fallback request");
                                    false
                                }
                            };
                            let _ = commands.send(Command::FallbackSendFinished {
                                transfer_id,
                                sender,
                                room_id,
                                success,
                            }).await;
                        });
                    }
                    Command::CancelDownload { transfer_id, completed } => {
                        let mut cancelled_offer = retry_context.take_download_retry(&transfer_id).map(|retry| retry.offer);
                        let mut completed_bytes = 0_u64;
                        if let Some(state) = downloads.remove(&transfer_id) {
                            completed_bytes = completed_plaintext_bytes(&state.offer, &state.received_chunks);
                            cancelled_offer = Some(state.offer);
                        }
                        if cancelled_offer.is_none() {
                            cancelled_offer = pending_offer_queries.values()
                                .find(|(offer, _, _)| offer.transfer_id == transfer_id)
                                .map(|(offer, _, _)| offer.clone());
                        }
                        if cancelled_offer.is_none() {
                            cancelled_offer = pending_discovery_queries.values()
                                .find(|(offer, _)| offer.transfer_id == transfer_id)
                                .map(|(offer, _)| offer.clone());
                        }
                        if cancelled_offer.is_none() {
                            cancelled_offer = standalone_discoveries.get(&transfer_id).map(|state| state.offer.clone());
                        }
                        if cancelled_offer.is_none() {
                            cancelled_offer = pending_room_offers.iter()
                                .find(|(offer, _, _)| offer.transfer_id == transfer_id)
                                .map(|(offer, _, _)| offer.clone());
                        }
                        if cancelled_offer.is_none() {
                            cancelled_offer = pending_room_discoveries.iter()
                                .find(|offer| offer.transfer_id == transfer_id)
                                .cloned();
                        }
                        if cancelled_offer.is_none() {
                            cancelled_offer = queued_download_offers.iter()
                                .find(|(offer, _, _, _)| offer.transfer_id == transfer_id)
                                .map(|(offer, _, _, _)| offer.clone());
                        }
                        let cancelled_queries: Vec<_> = pending_offer_queries.iter()
                            .filter(|(_, (offer, _, _))| offer.transfer_id == transfer_id)
                            .map(|(id, _)| *id).collect();
                        for id in cancelled_queries {
                            pending_offer_queries.remove(&id);
                            download_query_started.remove(&id);
                            finish_kad_query(&mut swarm, id);
                        }
                        retire_standalone_discovery(&mut swarm, &transfer_id, &mut standalone_discoveries, &mut pending_discovery_queries);
                        pending_room_offers.retain(|(offer, _, _)| offer.transfer_id != transfer_id);
                        pending_room_discoveries.retain(|offer| offer.transfer_id != transfer_id);
                        queued_download_offers.retain(|(offer, _, _, _)| offer.transfer_id != transfer_id);
                        // Late request-response completions no longer have a pending
                        // request entry and are ignored by the normal response path.
                        pending_requests.retain(|_, request| {
                            let keep = request.transfer_id != transfer_id;
                            if !keep { request.abort(); }
                            keep
                        });
                        provider_peers_tx.send_modify(|snapshot| {
                            snapshot.remove(&transfer_id);
                        });
                        let cancelled = cancelled_offer.is_some();
                        if let Some(offer) = cancelled_offer {
                            if !cancelled_download_ids.contains(&transfer_id) {
                                if cancelled_download_ids.len() >= MAX_CANCELLED_DOWNLOAD_IDS {
                                    cancelled_download_ids.pop_front();
                                }
                                cancelled_download_ids.push_back(transfer_id.clone());
                            }
                            let _ = transfer_updates.send(transfer::TransferProgress {
                                transfer_id: offer.transfer_id,
                                origin_room_id: offer.origin_room_id,
                                filename: offer.filename.clone(),
                                direction: transfer::TransferDirection::Incoming,
                                phase: transfer::TransferPhase::Cancelled,
                                completed_bytes,
                                total_bytes: offer.total_bytes,
                                provider_count: None,
                                sha256: None,
                            });
                            let _ = download_updates.send(format!(
                                "Cancelled download {}; verified partial P2P chunks were retained for retry.",
                                offer.filename
                            ));
                        }
                        let _ = completed.send(Ok(cancelled));
                    }
                    Command::RefreshRoomSeedInventory => {
                        // Coalesce a newer catalogue request behind the in-flight exchange.
                        pending_seed_inventory_requests.refresh_again.extend(
                            refreshing_seed_inventory_peers.intersection(&active_room_peer_ids).copied(),
                        );
                        schedule_room_seed_inventory_refresh(
                            &mut swarm,
                            &active_room_peer_ids,
                            &bootstrap_addresses,
                            &mut pending_seed_inventory_requests,
                            &mut refreshing_seed_inventory_peers,
                            &mut last_seed_inventory_refresh,
                            &mut RoomSeedInventoryProbeQueue {
                                directory: &peer_directory,
                                allow_cached: matrix.is_none(),
                                allow_nonpreferred: true,
                                queue: &mut queued_seed_inventory_peers,
                                queued: &mut queued_seed_inventory_peer_ids,
                                probing: &mut inventory_probe_peer_ids,
                                dialing: &mut dialing_peer_ids,
                            },
                        );
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::RefreshRoomSeedInventoryFromPeer { peer_id, completed } => {
                        let result: Result<()> = (|| {
                            if !peer_has_current_room_authorization(
                                &peer_id,
                                &active_room_peer_ids,
                                &peer_directory,
                                matrix.is_none(),
                            ) {
                                bail!("peer {peer_id} is not authorized in the active room");
                            }

                            // Keep this operation scoped to the requested provider.
                            // Broad refreshes are still used for room-wide inventory
                            // sweeps, but a UI/stress retry for one known peer should
                            // not fan out another full request set to every neighbor.
                            if swarm.is_connected(&peer_id) {
                                // A previous targeted probe may have connected before this
                                // command was handled; fulfil that intent on this path.
                                pending_explicit_seed_inventory_refreshes.remove(&peer_id);
                                // Only the watchdog supersedes a silent request. Polling this
                                // command must not restart its clock or bypass escalation.
                                request_room_seed_inventory(
                                    &mut swarm,
                                    peer_id,
                                    &mut pending_seed_inventory_requests,
                                    &mut refreshing_seed_inventory_peers,
                                    &mut last_seed_inventory_refresh,
                                    true,
                                );
                            } else {
                                // Keep the explicit direction override while a queued or
                                // already-running dial establishes the transport route.
                                pending_explicit_seed_inventory_refreshes.insert(peer_id);
                                // A direct overlay connection can disappear while
                                // its inventory request is in flight. If it is no
                                // longer connected or dialing, discard only that
                                // peer's orphaned request/dedup state before queueing
                                // a new bounded probe.
                                if !dialing_peer_ids.contains(&peer_id) {
                                    clear_room_seed_inventory_peer_requests(
                                        &peer_id,
                                        &mut pending_seed_inventory_requests.current,
                                        &mut refreshing_seed_inventory_peers,
                                    );
                                    pending_inventory_probe_disconnects.remove(&peer_id);
                                    inventory_probe_peer_ids.remove(&peer_id);
                                }
                                if !inventory_probe_peer_ids.contains(&peer_id)
                                    && !dialing_peer_ids.contains(&peer_id)
                                    && queued_seed_inventory_peer_ids.insert(peer_id)
                                {
                                    if !bootstrap_addresses.contains_key(&peer_id) {
                                        queued_seed_inventory_peer_ids.remove(&peer_id);
                                        pending_explicit_seed_inventory_refreshes.remove(&peer_id);
                                        bail!("authorized peer {peer_id} has no verified dial address for inventory refresh");
                                    }
                                    queued_seed_inventory_peers.push_back(peer_id);
                                }
                            }

                            drive_room_seed_inventory_queue(
                                &mut swarm,
                                &active_room_peer_ids,
                                &bootstrap_addresses,
                                &mut RoomSeedInventoryProbeQueue {
                                    directory: &peer_directory,
                                    allow_cached: matrix.is_none(),
                                    allow_nonpreferred: false,
                                    queue: &mut queued_seed_inventory_peers,
                                    queued: &mut queued_seed_inventory_peer_ids,
                                    probing: &mut inventory_probe_peer_ids,
                                    dialing: &mut dialing_peer_ids,
                                },
                            );
                            Ok(())
                        })();
                        let _ = completed.send(result);
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressProviderLifecycleState { digest, protocol_version, transfer_id, completed } => {
                        let key = (digest, protocol_version);
                        let now = Instant::now();
                        let publication = provider_publications.get(&key);
                        let local_provider_records = swarm.behaviour_mut().kademlia.store_mut().providers(&provider_key(&key.0, key.1))
                            .into_iter().map(|record| format!("{} addresses={} address_bytes={} expires={:?}", record.provider, record.addresses.len(), record.addresses.iter().map(Multiaddr::len).sum::<usize>(), record.expires)).collect();
                        let routing_peers = kad_routing_peers(&mut swarm);
                        let mut missing_room_routes: Vec<_> = swarm.connected_peers()
                            .filter(|peer| active_room_peer_ids.contains(*peer) && !routing_peers.contains(*peer))
                            .map(ToString::to_string).collect();
                        missing_room_routes.sort_unstable();
                        missing_room_routes.truncate(64);
                        let discovery_state = standalone_discoveries.get(&transfer_id).map(|state| format!(
                            "attempts={} age_ms={:?} retry_ms={} outcome={}", state.attempts,
                            state.started_at.map(|started| started.elapsed().as_millis()),
                            state.retry_at.saturating_duration_since(now).as_millis(), state.last_outcome))
                            .or_else(|| discovery_outcomes.iter().rev().find(|(id, _)| id == &transfer_id).map(|(_, outcome)| outcome.clone()))
                            .unwrap_or_else(|| "no availability query".to_owned());
                        let _ = completed.send(StressProviderLifecycleState {
                            local_seed_references: provided_files.values().filter(|shared| shared.offer.sha256 == key.0 && shared.offer.protocol_version == key.1).count(),
                            publication_completed: publication.is_some_and(|state| state.phase == ProviderPublicationPhase::Published),
                            publication_state: publication.map(|state| format!("{state:?}")).unwrap_or_else(|| "no local publication".to_owned()),
                            publication_queries: pending_provider_queries.iter().filter(|(_, pending)| **pending == key).map(|(id, _)| format!("{id:?}")).collect(),
                            discovery_state,
                            discovery_queries: pending_discovery_queries.iter().filter(|(_, (offer, _))| offer.transfer_id == transfer_id)
                                .map(|(id, (_, found))| format!("{id:?} authorized_providers={found:?}")).collect(),
                            local_provider_records, routing_table_peers: routing_peers.len(),
                            authorized_routing_table_peers: routing_peers.intersection(&active_room_peer_ids).count(),
                            connected_room_peers_missing_from_routing_table: missing_room_routes,
                            connected_peers: swarm.connected_peers().count(),
                            active_room_members: active_room_peer_ids.len(), topology_generation: provider_topology_generation,
                            server_mode, known_addresses: bootstrap_addresses.values().map(Vec::len).sum(),
                            failed_provider_cooldowns: swarm.behaviour().route_policy.failed_content_providers.iter()
                                .filter(|((content, id, _), _)| content == &key && id == &transfer_id)
                                .map(|((_, _, peer), until)| format!("{peer} retry_ms={}", until.saturating_duration_since(now).as_millis())).collect(),
                            active_download: downloads.get(&transfer_id).map(|state| format!(
                                "attempt={} manual={} verified_chunks={}/{} in_flight_chunks={} next_chunk={} providers={:?}",
                                state.discovery_attempt, state.manual,
                                state.received_chunks.iter().filter(|received| **received).count(),
                                state.offer.total_chunks, state.in_flight_chunks.len(),
                                state.next_chunk, state.providers)),
                            pending_file_requests: pending_requests.iter()
                                .filter(|(_, request)| request.transfer_id == transfer_id)
                                .map(|(id, request)| format!(
                                    "{id:?} provider={} first_chunk={} chunk_count={} age_ms={} {}",
                                    request.provider, request.first_chunk, request.chunk_count,
                                    now.saturating_duration_since(request.started_at).as_millis(),
                                    file_request_stage(request, now)))
                                .collect(),
                            pending_download_queries: pending_offer_queries.iter()
                                .filter(|(_, (offer, _, _))| offer.transfer_id == transfer_id)
                                .map(|(id, (_, attempt, manual))| format!(
                                    "{id:?} attempt={attempt} manual={manual} age_ms={:?}",
                                    download_query_started.get(id).map(|started| now.saturating_duration_since(*started).as_millis())))
                                .collect(),
                            serving_file_responses: inventory_uploads.len(),
                            scheduled_download_retry: retry_context.scheduled.lock().expect("download retry queue lock")
                                .get(&transfer_id).map(|retry| format!(
                                    "attempt={} manual={} dispatched={} due_ms={}", retry.attempt, retry.manual,
                                    retry.dispatched, retry.due.saturating_duration_since(now).as_millis())),
                            last_file_failure: retry_context.last_failures.lock().expect("file failure history lock")
                                .iter().rev().find(|(id, _)| id == &transfer_id).map(|(_, reason)| reason.clone()),
                        });
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressHoldCancellationRequests { target, completed } => {
                        stress_held_file_responses.clear();
                        stress_cancellation_target = target;
                        let _ = completed.send(());
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressCancellationCheckpoint { transfer_id, completed } => {
                        let checkpoint = downloads.get(&transfer_id).map(|state| (
                            completed_plaintext_bytes(&state.offer, &state.received_chunks),
                            pending_requests.values().filter(|request| request.transfer_id == transfer_id).count(),
                        ));
                        let _ = completed.send(checkpoint);
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressSuppressInventoryPull { peer_id, completed } => {
                        pending_seed_inventory_requests.suppressed_pulls.insert(peer_id);
                        let _ = completed.send(());
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressSeedInventoryPeerState { peer_id, completed } => {
                        let mut pending_request_cursors = pending_seed_inventory_requests.current
                            .values()
                            .filter_map(|(peer, cursor)| (*peer == peer_id).then_some(*cursor))
                            .collect::<Vec<_>>();
                        pending_request_cursors.sort_unstable();
                        let last_refresh_age_ms = last_seed_inventory_refresh.get(&peer_id)
                            .map(|last| Instant::now().saturating_duration_since(*last)
                                .as_millis().min(u64::MAX as u128) as u64);
                        let counters = stress_seed_inventory_peer_counters.get(&peer_id)
                            .cloned().unwrap_or_default();
                        let _ = completed.send(StressSeedInventoryPeerState {
                            pending_request_cursors,
                            outstanding_requests: pending_seed_inventory_requests.outstanding.iter()
                                .filter(|(_, (owner, _))| *owner == peer_id)
                                 .map(|(id, (_, start))| format!("{id:?} age_ms={} current={} libp2p_pending={} generation={:?} stream_stage={:?}", start.elapsed().as_millis(),
                                    pending_seed_inventory_requests.current.contains_key(id), swarm.behaviour().seed_inventory.is_pending_outbound(&peer_id, id),
                                    pending_seed_inventory_requests.request_generation.get(id),
                                    pending_seed_inventory_requests.stream_progress.get(id).and_then(|progress| progress.lock().ok().map(|state| (state.0, state.1.elapsed().as_millis(), state.2.map(|id| id.to_string()), state.3, state.4))))).collect(),
                            cooldown_remaining_ms: pending_seed_inventory_requests.cooldown.get(&peer_id)
                                .map(|until| until.saturating_duration_since(Instant::now()).as_millis()),
                            consecutive_stalls: inventory_stalls.get(&peer_id).copied().unwrap_or(0),
                            recovery_phase: format!("{:?}", pending_seed_inventory_requests.phase(&peer_id, Instant::now())),
                            admission_age_ms: pending_seed_inventory_requests.admission.get(&peer_id).map(|at| at.elapsed().as_millis()),
                            connection_generation: pending_seed_inventory_requests.generation.get(&peer_id).copied().unwrap_or(0),
                            worker_poll_lag_ms: inventory_worker_poll_lag.as_millis(),
                            worker_max_poll_lag_ms: inventory_worker_max_poll_lag.as_millis(),
                            connection_ids: peer_connection_routes.get(&peer_id).into_iter()
                                .flat_map(|routes| routes.keys().map(ToString::to_string)).collect(),
                            inventory_route_failures: pending_seed_inventory_requests.route_failures.get(&peer_id).into_iter().flat_map(|routes| routes.iter().map(|(address, (count, until))| format!("{address} failures={count} retry_ms={}", until.saturating_duration_since(Instant::now()).as_millis()))).collect(),
                            healthy_inventory_connection: pending_seed_inventory_requests.healthy_connections.get(&peer_id).map(ToString::to_string),
                            candidate_inventory_connection: pending_seed_inventory_requests.candidates.get(&peer_id).map(|candidate| candidate.connection.to_string()),
                            last_push_received: inventory_push_received.get(&peer_id).map(|(id, revision, at, connection)| format!("{id} revision={revision} age_ms={} connection={connection}", at.elapsed().as_millis())),
                            last_push_acknowledged: inventory_push_last.get(&peer_id).map(|(revision, at)| format!("revision={revision} age_ms={}", at.elapsed().as_millis())),
                            pending_push_pages: inventory_push_outgoing.iter().filter(|(_, state)| state.peer == peer_id).map(|(id, state)| format!("{id:?} cursor={} snapshot={} age_ms={}", state.cursor, state.snapshot_id, state.started.elapsed().as_millis())).collect(),
                            refreshing: refreshing_seed_inventory_peers.contains(&peer_id),
                            queued: queued_seed_inventory_peer_ids.contains(&peer_id),
                            probing: inventory_probe_peer_ids.contains(&peer_id),
                            dialing: dialing_peer_ids.contains(&peer_id),
                            last_refresh_age_ms,
                            inbound_requests_received: counters.inbound_requests_received,
                            responses_queued: counters.responses_queued,
                            responses_sent: counters.responses_sent,
                            response_queue_failures: counters.response_queue_failures,
                            responses_received: counters.responses_received,
                            outbound_failures: counters.outbound_failures,
                            inbound_failures: counters.inbound_failures,
                            last_request_cursor: counters.last_request_cursor,
                            last_response_offer_count: counters.last_response_offer_count,
                            last_failure: counters.last_failure,
                        });
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressSetPeerDialAddresses { peer_id, addresses, completed } => {
                        let result: Result<()> = (|| {
                            if peer_id == *swarm.local_peer_id() {
                                bail!("refusing to pin a stress dial route for the local Peer ID");
                            }
                            let (effective_addresses, forced) = match addresses {
                                Some(addresses) => (addresses, true),
                                None => {
                                    let signed = peer_directory.records()
                                        .find(|record| record.peer_id == peer_id.to_string())
                                        .map(|record| record.addresses.clone())
                                        .unwrap_or_default();
                                    let mut restored = Vec::with_capacity(signed.len());
                                    for address in signed {
                                        let (transport, address_peer) = split_peer_address(&address)
                                            .context("cached signed address is invalid while restoring a stress route")?;
                                        if address_peer != peer_id {
                                            bail!("cached signed route names peer {address_peer}, expected {peer_id}");
                                        }
                                        if !restored.contains(&transport) {
                                            restored.push(transport);
                                        }
                                    }
                                    (restored, false)
                                }
                            };
                            let previous = bootstrap_addresses.remove(&peer_id).unwrap_or_default();
                            for address in &previous {
                                swarm.behaviour_mut().kademlia.remove_address(&peer_id, address);
                            }
                            for address in &effective_addresses {
                                let _ = swarm.behaviour_mut().kademlia.add_address(&peer_id, address.clone());
                            }
                            if !effective_addresses.is_empty() {
                                bootstrap_addresses.insert(peer_id, effective_addresses.clone());
                            }
                            if forced {
                                let policy = &mut swarm.behaviour_mut().route_policy;
                                policy.pins.insert(peer_id, effective_addresses.clone());
                                policy.route_failures.retain(|(owner, _), _| *owner != peer_id);
                                policy.denied_pending.remove(&peer_id);
                                policy.denied_established.remove(&peer_id);
                                policy.last_dial_error.remove(&peer_id);
                                policy.priority_dials.remove(&peer_id);
                                if effective_addresses.is_empty() { policy.required.remove(&peer_id); }
                                else { policy.required.insert(peer_id); }
                                stress_forced_peer_dial_addresses.insert(peer_id, effective_addresses);
                                stress_rejected_identify_addresses.insert(peer_id, 0);
                                stress_rejected_connection_endpoints.insert(peer_id, 0);
                            } else {
                                let policy = &mut swarm.behaviour_mut().route_policy;
                                policy.pins.remove(&peer_id);
                                policy.required.remove(&peer_id);
                                policy.route_failures.retain(|(owner, _), _| *owner != peer_id);
                                policy.denied_pending.remove(&peer_id);
                                policy.denied_established.remove(&peer_id);
                                policy.last_dial_error.remove(&peer_id);
                                policy.priority_dials.remove(&peer_id);
                                stress_forced_peer_dial_addresses.remove(&peer_id);
                                stress_rejected_identify_addresses.remove(&peer_id);
                                stress_rejected_connection_endpoints.remove(&peer_id);
                            }
                            Ok(())
                        })();
                        let _ = completed.send(result);
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressPeerDialAddressState { peer_id, completed } => {
                        let mut effective_addresses = bootstrap_addresses.get(&peer_id)
                            .into_iter()
                            .flatten()
                            .map(|address| address.clone().with(Protocol::P2p(peer_id)).to_string())
                            .collect::<Vec<_>>();
                        effective_addresses.sort();
                        let _ = completed.send(StressPeerDialAddressState {
                            forced: stress_forced_peer_dial_addresses.contains_key(&peer_id),
                            effective_addresses,
                            rejected_identify_addresses: stress_rejected_identify_addresses
                                .get(&peer_id).copied().unwrap_or(0),
                            rejected_connection_endpoints: stress_rejected_connection_endpoints
                                .get(&peer_id).copied().unwrap_or(0).saturating_add(swarm.behaviour().route_policy.denied_established.get(&peer_id).copied().unwrap_or(0)),
                            dialing: swarm.behaviour().route_policy.pending_for(&peer_id),
                            pending_connection_ids: swarm.behaviour().route_policy.pending.iter()
                                .filter(|(_, owner)| **owner == peer_id).map(|(id, _)| id.to_string()).collect(),
                            mandatory_reconnect: swarm.behaviour().route_policy.required.contains(&peer_id),
                            denied_pending_dials: swarm.behaviour().route_policy.denied_pending.get(&peer_id).copied().unwrap_or(0),
                            priority_dials: swarm.behaviour().route_policy.priority_dials.get(&peer_id).copied().unwrap_or(0),
                            route_backoff: swarm.behaviour().route_policy.route_failures.iter().filter(|((owner, _), _)| *owner == peer_id)
                                .map(|((_, route), state)| format!("{route} failures={} retry_ms={:?}", state.failures,
                                    state.retry_at.map(|until| until.saturating_duration_since(Instant::now()).as_millis()))).collect(),
                            last_dial_error: swarm.behaviour().route_policy.last_dial_error.get(&peer_id).cloned(),
                        });
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressListenerReady { address, completed } => {
                        let _ = completed.send(swarm.listeners().any(|listener| listener == &address));
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressRelayReservationState { relay_peer_id, completed } => {
                        let _ = completed.send(StressRelayReservationState {
                            address_known: relay_addresses.contains_key(&relay_peer_id),
                            dial_pending: swarm.behaviour().route_policy.pending_for(&relay_peer_id),
                            retry_in_secs: relay_reservation_backoff.get(&relay_peer_id)
                                .map_or(0, |b| b.retry_at.saturating_sub(unix_time())),
                            last_failure: relay_reservation_backoff.get(&relay_peer_id)
                                .and_then(|b| b.last_failure.clone()),
                            request_pending: relay_reservations.contains(&relay_peer_id),
                            accepted: accepted_relay_reservations.contains(&relay_peer_id),
                            accepted_age_ms: accepted_relay_reservation_at.get(&relay_peer_id)
                                .filter(|_| accepted_relay_reservations.contains(&relay_peer_id)).map(|at| at.elapsed().as_millis()),
                        });
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressRelayCircuitState { source, destination, completed } => {
                        let _ = completed.send(relay_load_tracker.circuit_state(source, destination));
                    }
                    Command::DiscoverProviders { mut offer } => {
                        if let Err(error) = unwrap_v4_offer_for_local_device(
                            &mut offer,
                            pqc_identity.as_ref(),
                            &swarm.local_peer_id().to_string(),
                        ).context("refused PQC provider discovery for a device without a valid recipient envelope") {
                            warn!(%error, transfer_id = %offer.transfer_id, "cannot use this v4 offer on the local device");
                            continue;
                        }
                        if standalone_discoveries.contains_key(&offer.transfer_id)
                            || pending_offer_queries.values().any(|(existing, _, _)| existing.transfer_id == offer.transfer_id)
                            || downloads.contains_key(&offer.transfer_id) {
                            continue;
                        }
                        provider_peers_tx.send_modify(|snapshot| {
                            snapshot.remove(&offer.transfer_id);
                        });
                        if completed_transfer_ids.contains(&offer.transfer_id) {
                            if !provided_files.contains_key(&offer.transfer_id)
                                && let Err(error) = pending_download_seeds.enqueue_and_schedule(
                                    offer.clone(),
                                    &provided_files,
                                    &downloads_dir,
                                    &data_dir,
                                    command_sender.clone(),
                                    download_updates.clone(),
                                ).await
                            {
                                warn!(%error, transfer_id = %offer.transfer_id, "could not repair completed download's automatic seed registration");
                            }
                            let _ = transfer_updates.send(transfer::TransferProgress {
                                transfer_id: offer.transfer_id.clone(),
                                origin_room_id: None,
                                filename: offer.filename.clone(),
                                direction: transfer::TransferDirection::Incoming,
                                phase: transfer::TransferPhase::Complete,
                                completed_bytes: offer.total_bytes,
                                total_bytes: offer.total_bytes,
                                provider_count: None,
                                sha256: Some(offer.sha256.clone()),
                            });
                            continue;
                        }
                        if offer.protocol_version != 4
                            && should_defer_to_matrix_fallback(
                                &offer.transfer_id,
                                &fallback_pending_ids,
                                false,
                            )
                        {
                            let _ = transfer_updates.send(transfer::TransferProgress {
                                transfer_id: offer.transfer_id.clone(),
                                origin_room_id: offer.origin_room_id.clone(),
                                filename: offer.filename.clone(),
                                direction: transfer::TransferDirection::Incoming,
                                phase: transfer::TransferPhase::FallbackPending,
                                completed_bytes: 0,
                                total_bytes: offer.total_bytes,
                                provider_count: None,
                                sha256: None,
                            });
                            continue;
                        }
                        if downloads.contains_key(&offer.transfer_id)
                            || pending_offer_queries.values().any(|(existing, _, _)| existing.transfer_id == offer.transfer_id)
                            || pending_discovery_queries.values().any(|(existing, _)| existing.transfer_id == offer.transfer_id)
                            || pending_room_discoveries.iter().any(|existing| existing.transfer_id == offer.transfer_id)
                        {
                            continue;
                        }
                        if matrix.is_some() && active_room_id.is_none() {
                            if pending_room_discoveries.len() >= MAX_PROVIDER_DISCOVERY_QUERIES {
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: None,
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::DiscoveryFailed,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: None,
                                    sha256: None,
                                });
                                let _ = download_updates.send(
                                    "Too many provider searches are queued while the Matrix room is changing.".to_owned()
                                );
                            } else {
                                pending_room_discoveries.push(offer);
                            }
                            continue;
                        }
                        if standalone_discoveries.len() >= MAX_PROVIDER_DISCOVERY_QUERIES {
                            let _ = transfer_updates.send(transfer::TransferProgress {
                                transfer_id: offer.transfer_id.clone(),
                                origin_room_id: None,
                                filename: offer.filename.clone(),
                                direction: transfer::TransferDirection::Incoming,
                                phase: transfer::TransferPhase::DiscoveryFailed,
                                completed_bytes: 0,
                                total_bytes: offer.total_bytes,
                                provider_count: None,
                                sha256: None,
                            });
                            let _ = download_updates.send(
                                "Provider-search limit reached; wait for a lookup to finish before searching again.".to_owned()
                            );
                            continue;
                        }
                        let _ = transfer_updates.send(transfer::TransferProgress {
                            transfer_id: offer.transfer_id.clone(),
                            origin_room_id: None,
                            filename: offer.filename.clone(),
                            direction: transfer::TransferDirection::Incoming,
                            phase: transfer::TransferPhase::Discovering,
                            completed_bytes: 0,
                            total_bytes: offer.total_bytes,
                            provider_count: None,
                            sha256: None,
                        });
                        if offer.origin_room_id.as_ref().is_some_and(|room| active_room_id.as_ref() != Some(room)) {
                            tracing::debug!(transfer_id = %offer.transfer_id, "ignored provider lookup for inactive room");
                            continue;
                        }
                        let now = Instant::now();
                        let query = swarm.behaviour_mut().kademlia.get_providers(
                            provider_key(&offer.sha256, offer.protocol_version),
                        );
                        let mut state = ProviderDiscoveryState::new(offer.clone(), now);
                        state.started(now);
                        discovery_outcomes.retain(|(id, _)| id != &offer.transfer_id);
                        standalone_discoveries.insert(offer.transfer_id.clone(), state);
                        tracing::debug!(?query, transfer_id = %offer.transfer_id, digest = %offer.sha256, "started Kademlia availability lookup");
                        pending_discovery_queries.insert(query, (offer, HashSet::new()));
                    }
                    Command::DownloadOffer { mut offer, attempt, manual, room_hint: mut room_seed_hint } => {
                        if finalizing.contains(&offer.transfer_id) { continue; }
                        // A delayed rediscovery from a manual download is still an
                        // internal retry, not a fresh user action. A competing
                        // provider lookup can already have restarted this transfer.
                        let explicit_manual_start = manual && attempt == 0;
                        if explicit_manual_start {
                            let _ = retry_context.take_download_retry(&offer.transfer_id);
                        }
                        if attempt > 0 && manual && offer.origin_room_id.as_ref()
                            .is_some_and(|room| active_room_id.as_ref() != Some(room))
                        {
                            let _ = transfer_updates.send(transfer::TransferProgress {
                                transfer_id: offer.transfer_id.clone(),
                                origin_room_id: offer.origin_room_id.clone(),
                                filename: offer.filename.clone(),
                                direction: transfer::TransferDirection::Incoming,
                                phase: transfer::TransferPhase::Failed,
                                completed_bytes: 0,
                                total_bytes: offer.total_bytes,
                                provider_count: Some(0),
                                sha256: None,
                            });
                            continue;
                        }
                        if attempt > 0
                            && (downloads.contains_key(&offer.transfer_id)
                                || pending_offer_queries.values().any(|(existing, _, _)| existing.transfer_id == offer.transfer_id)
                                || pending_room_offers.iter().any(|(existing, _, _)| existing.transfer_id == offer.transfer_id))
                        {
                            continue;
                        }
                        if cancelled_download_ids.contains(&offer.transfer_id) {
                            if explicit_manual_start {
                                cancelled_download_ids.retain(|id| id != &offer.transfer_id);
                            } else {
                                continue;
                            }
                        }
                        if !manual
                            && !matrix.as_ref().map(|controller| controller.auto_download_enabled()).unwrap_or(offline_auto_download)
                        {
                            continue;
                        }
                        // The room-visible v4 offer contains only recipient-specific
                        // hybrid envelopes. Unwrap this device's envelope before any
                        // download work; never fall back to a legacy shared-key path.
                        if let Err(error) = unwrap_v4_offer_for_local_device(
                            &mut offer,
                            pqc_identity.as_ref(),
                            &swarm.local_peer_id().to_string(),
                        ) {
                            warn!(
                                transfer_id = %offer.transfer_id,
                                %error,
                                "refused P2P v4 offer because no valid recipient envelope exists for this device"
                            );
                            let _ = transfer_updates.send(transfer::TransferProgress {
                                transfer_id: offer.transfer_id.clone(),
                                origin_room_id: offer.origin_room_id.clone(),
                                filename: offer.filename.clone(),
                                direction: transfer::TransferDirection::Incoming,
                                phase: transfer::TransferPhase::Failed,
                                completed_bytes: 0,
                                total_bytes: offer.total_bytes,
                                provider_count: None,
                                sha256: Some(offer.sha256.clone()),
                            });
                            let _ = download_updates.send(format!(
                                "Cannot download {}: this device has no valid hybrid PQC key envelope for the selected room.",
                                offer.filename
                            ));
                            continue;
                        }
                        provider_peers_tx.send_modify(|snapshot| {
                            snapshot.remove(&offer.transfer_id);
                        });
                        {
                            match crate::download_store::find_verified_existing_file(
                                &downloads_dir,
                                &offer.filename,
                                offer.total_bytes,
                                &offer.sha256,
                            ).await {
                                Ok(Some(path)) => {
                                    if let Err(error) = pending_download_seeds.enqueue_and_schedule(
                                        offer.clone(),
                                        &provided_files,
                                        &downloads_dir,
                                        &data_dir,
                                        command_sender.clone(),
                                        download_updates.clone(),
                                    ).await {
                                        warn!(%error, transfer_id = %offer.transfer_id, "verified completed file is installed but its seed handoff could not be persisted; leaving the offer eligible for replay");
                                        continue;
                                    }
                                    completed_transfer_ids.insert(offer.transfer_id.clone());
                                    if let Err(error) = save_completed_transfer_ids(
                                        &completed_transfer_ids_path,
                                        &completed_transfer_ids,
                                    ).await {
                                        warn!(%error, transfer_id = %offer.transfer_id, "recovered completed download but could not persist its receipt");
                                    }
                                    let _ = download_updates.send(format!(
                                        "Verified local copy found at {}; reusing it and resuming automatic seeding.",
                                        path.display()
                                    ));
                                    let _ = transfer_updates.send(transfer::TransferProgress {
                                        transfer_id: offer.transfer_id.clone(),
                                        origin_room_id: offer.origin_room_id.clone(),
                                        filename: offer.filename.clone(),
                                        direction: transfer::TransferDirection::Incoming,
                                        phase: transfer::TransferPhase::Complete,
                                        completed_bytes: offer.total_bytes,
                                        total_bytes: offer.total_bytes,
                                        provider_count: None,
                                        sha256: Some(offer.sha256.clone()),
                                    });
                                    continue;
                                }
                                Ok(None) => {
                                    // A completion receipt is only a hint. If the
                                    // verified plaintext is gone, clear the stale
                                    // receipt and let this request download again.
                                    if completed_transfer_ids.remove(&offer.transfer_id) {
                                        if let Err(error) = save_completed_transfer_ids(
                                            &completed_transfer_ids_path,
                                            &completed_transfer_ids,
                                        ).await {
                                            warn!(%error, transfer_id = %offer.transfer_id, "cleared stale in-memory completion receipt but could not persist the change");
                                        }
                                        let _ = download_updates.send(format!(
                                            "The previous completion receipt for {} had no matching file on disk; restarting the download.",
                                            offer.filename
                                        ));
                                    }
                                }
                                Err(error) => {
                                    warn!(%error, transfer_id = %offer.transfer_id, "could not verify an existing completed download before retrying");
                                    let _ = download_updates.send(format!(
                                        "Cannot safely check the local copy of {}; fix the Downloads folder permissions and retry: {error:#}",
                                        offer.filename
                                    ));
                                    let _ = transfer_updates.send(transfer::TransferProgress {
                                        transfer_id: offer.transfer_id.clone(),
                                        origin_room_id: offer.origin_room_id.clone(),
                                        filename: offer.filename.clone(),
                                        direction: transfer::TransferDirection::Incoming,
                                        phase: transfer::TransferPhase::Failed,
                                        completed_bytes: 0,
                                        total_bytes: offer.total_bytes,
                                        provider_count: None,
                                        sha256: Some(offer.sha256.clone()),
                                    });
                                    continue;
                                }
                            }
                        }
                        if offer.protocol_version != 4
                            && should_defer_to_matrix_fallback(
                                &offer.transfer_id,
                                &fallback_pending_ids,
                                manual,
                            )
                        {
                            pending_fallback_offers.insert(offer.transfer_id.clone(), offer.clone());
                            let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: offer.origin_room_id.clone(),
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::FallbackPending,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: None,
                                    sha256: None,
                                });
                            continue;
                        }
                        let manual_fallback_override = manual
                            && fallback_pending_ids.remove(&offer.transfer_id).is_some();
                        if manual_fallback_override {
                            pending_fallback_offers.remove(&offer.transfer_id);
                        }
                        if manual_fallback_override
                            && let Err(error) = save_pending_matrix_fallback_ids(
                                &fallback_pending_ids_path,
                                &fallback_pending_ids,
                            ).await
                        {
                            warn!(%error, transfer_id = %offer.transfer_id, "could not persist manual P2P override");
                        }
                        if let Some((_, queued_attempt, queued_manual, hint)) = queued_download_offers
                            .iter_mut()
                            .find(|(existing, _, _, _)| existing.transfer_id == offer.transfer_id)
                        {
                            if room_seed_hint.is_some() { *hint = room_seed_hint; }
                            *queued_attempt = (*queued_attempt).min(attempt);
                            *queued_manual |= manual;
                            continue;
                        }
                        if explicit_manual_start {
                            // A manual retry supersedes a stale automatic attempt.
                            // Verified protocol-v3 chunks remain in the resume journal
                            // and are reopened after this volatile state is retired.
                            let had_download = downloads.remove(&offer.transfer_id).is_some();
                            let had_requests = pending_requests.values().any(|request| {
                                request.transfer_id == offer.transfer_id
                            });
                            pending_requests.retain(|_, request| {
                                let keep = request.transfer_id != offer.transfer_id;
                                if !keep { request.abort(); }
                                keep
                            });
                            let had_lookup = pending_offer_queries.values().any(|(pending, _, _)| {
                                pending.transfer_id == offer.transfer_id
                            });
                            let superseded_queries = pending_offer_queries.iter()
                                .filter(|(_, (pending, _, _))| pending.transfer_id == offer.transfer_id)
                                .map(|(id, _)| *id)
                                .collect::<Vec<_>>();
                            for id in superseded_queries {
                                pending_offer_queries.remove(&id);
                                download_query_started.remove(&id);
                                finish_kad_query(&mut swarm, id);
                            }
                            retire_standalone_discovery(&mut swarm, &offer.transfer_id, &mut standalone_discoveries, &mut pending_discovery_queries);
                            pending_room_offers.retain(|(pending, _, _)| {
                                pending.transfer_id != offer.transfer_id
                            });
                            if had_download || had_requests || had_lookup {
                                let _ = download_updates.send(format!(
                                    "Manual retry is restarting {} from its verified resume data.",
                                    offer.filename
                                ));
                            }
                        }
                        if downloads.contains_key(&offer.transfer_id)
                            || pending_offer_queries.values().any(|(existing, _, _)| existing.transfer_id == offer.transfer_id)
                            || pending_room_offers.iter().any(|(existing, _, _)| existing.transfer_id == offer.transfer_id)
                        {
                            continue;
                        }
                        if finalizing.len() + active_download_slots_used(&downloads, &pending_offer_queries, &pending_room_offers)
                            >= active_p2p_download_limit()
                        {
                            if queue_download_offer(
                                &mut queued_download_offers,
                                offer.clone(),
                                attempt,
                                manual,
                                room_seed_hint,
                            ) {
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: offer.origin_room_id.clone(),
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::Preparing,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: None,
                                    sha256: None,
                                });
                                let _ = download_updates.send(format!(
                                    "Download queue: {} is waiting for an active slot ({}/{} queued).",
                                    offer.filename,
                                    queued_download_offers.len(),
                                    queued_p2p_download_limit(),
                                ));
                            } else {
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: offer.origin_room_id.clone(),
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::Failed,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: None,
                                    sha256: None,
                                });
                                let _ = download_updates.send(format!(
                                    "Download queue is full ({} waiting); retry {} when capacity is available.",
                                    queued_p2p_download_limit(),
                                    offer.filename
                                ));
                            }
                            continue;
                        }
                        if offer.protocol_version == 2 {
                            let reserved = active_v2_buffer_bytes(
                                &downloads,
                                &pending_offer_queries,
                                &pending_room_offers,
                            );
                            if offer.encrypted_bytes
                                > transfer::MAX_P2P_V2_BUFFER_BYTES.saturating_sub(reserved)
                            {
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: None,
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::Failed,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: None,
                                    sha256: None,
                                });
                                let _ = download_updates.send(format!(
                                    "Legacy P2P v2 memory budget is full; retry {} after another legacy transfer finishes.",
                                    offer.filename
                                ));
                                continue;
                            }
                        }
                        if matrix.is_some() && active_room_id.is_none() {
                            pending_room_offers.push((offer, attempt, manual));
                            continue;
                        }
                        // A process may exit after persisting the final chunk bitmap
                        // but before renaming the partial file. Finalize that fully
                        // received transfer directly on replay without requiring a
                        // fresh provider response.
                        if matches!(offer.protocol_version, 3 | 4) {
                            match resume_store::prepare(&downloads_dir, &offer).await {
                                Ok(files) if files.received_chunks.iter().all(|received| *received) => {
                                    finalizing.insert(offer.transfer_id.clone());
                                    finalizations.spawn(finish_download(downloads_dir.clone(), offer, Vec::new(), Some(files), None));
                                    continue;
                                }
                                Ok(_) => {}
                                Err(error) => warn!(%error, transfer_id = %offer.transfer_id, "could not inspect existing P2P resume state; starting a fresh receive state"),
                            }
                        }
                        if !server_mode && bootstrap_ids.is_empty() && attempt == 0 {
                            // A client may still search for providers. Its lookup below
                            // uses the DHT routing information learned via Matrix peers.
                        }
                        // A user may start a download while a standalone availability
                        // query is still running. Retire that query's UI bookkeeping so
                        // a late result cannot overwrite the active transfer status.
                        retire_standalone_discovery(&mut swarm, &offer.transfer_id, &mut standalone_discoveries, &mut pending_discovery_queries);
                        let _ = download_updates.send(format!("Looking for providers for {}…", offer.filename));
                        let _ = transfer_updates.send(transfer::TransferProgress {
                            transfer_id: offer.transfer_id.clone(),
                            origin_room_id: None,
                            filename: offer.filename.clone(),
                            direction: transfer::TransferDirection::Incoming,
                            phase: transfer::TransferPhase::Discovering,
                            completed_bytes: 0,
                            total_bytes: offer.total_bytes,
                            provider_count: None,
                            sha256: None,
                        });
                        // Prefer the exact live inventory over a DHT lookup even
                        // on the first automatic attempt. The room manifest may
                        // beat inventory propagation, so also try its signed sender.
                        if room_seed_hint.is_none() && (!manual || attempt > 0)
                            && let Some(room_id) = offer.origin_room_id.as_ref()
                            && active_room_id.as_ref() == Some(room_id)
                        {
                            let mut providers = exact_inventory_providers(&room_seed_inventory_by_peer, &offer);
                            if !manual {
                                providers.retain(|peer| connected_peer_ids.contains(&peer.to_string()));
                                if providers.is_empty() && let Some(sender) = room_sender.as_deref() {
                                    providers = connected_room_devices(&peer_directory, &active_room_peer_ids,
                                        &connected_peer_ids, room_id, sender);
                                }
                            }
                            if !providers.is_empty() {
                                room_seed_hint = Some((room_id.clone(), providers));
                            }
                        }
                        if let Some((seed_room_id, room_providers)) = room_seed_hint
                            && active_room_id.as_deref() == Some(seed_room_id.as_str())
                        {
                            let direct_providers = room_providers.iter().copied()
                                .filter(|provider| {
                                    let failed_key = ((offer.sha256.clone(), offer.protocol_version), offer.transfer_id.clone(), *provider);
                                    swarm.behaviour().route_policy.failed_content_providers.get(&failed_key)
                                        .is_none_or(|until| *until <= Instant::now())
                                    && peer_is_allowed_for_offer(
                                        provider,
                                        &offer,
                                        matrix.is_some(),
                                        &active_room_peer_ids,
                                        &peer_directory,
                                    )
                                })
                                .collect::<HashSet<_>>();
                            if !direct_providers.is_empty() {
                                let resume_files = if matches!(offer.protocol_version, 3 | 4) {
                                    match resume_store::prepare(&downloads_dir, &offer).await {
                                        Ok(files) => Some(files),
                                        Err(error) => {
                                            warn!(%error, transfer_id = %offer.transfer_id, "could not prepare room-seed download resume state");
                                            let _ = download_updates.send(format!(
                                                "Could not prepare the download for {}: {error:#}. Check Downloads storage and retry.",
                                                offer.filename
                                            ));
                                            None
                                        }
                                    }
                                } else {
                                    None
                                };
                                if !matches!(offer.protocol_version, 3 | 4) || resume_files.is_some() {
                                    let received_chunks = resume_files.as_ref()
                                        .map(|files| files.received_chunks.clone())
                                        .unwrap_or_else(|| vec![false; offer.total_chunks as usize]);
                                    let next_chunk = received_chunks.iter().position(|received| !received)
                                        .unwrap_or(offer.total_chunks as usize) as u32;
                                    let mut provider_addresses = HashMap::new();
                                    for provider in &direct_providers {
                                        if let Some(addresses) = bootstrap_addresses.get(provider) {
                                            provider_addresses.insert(*provider, addresses.clone());
                                        }
                                    }
                                    let state = DownloadState {
                                        offer: offer.clone(),
                                        providers: direct_providers.iter().copied().collect(),
                                        provider_addresses,
                                        provider_throughput: HashMap::new(),
                                        provider_index: 0,
                                        next_chunk,
                                        ciphertext: None,
                                        received_chunks,
                                        in_flight_chunks: HashSet::new(),
                                        resume_files,
                                        manual,
                                        discovery_attempt: attempt,
                                    };
                                    let provider_count = state.providers.len();
                                    let provider_ids = state.providers.iter()
                                        .map(|provider| provider.to_string())
                                        .collect::<Vec<_>>();
                                    downloads.insert(offer.transfer_id.clone(), state);
                                    provider_peers_tx.send_modify(|snapshot| {
                                        snapshot.insert(offer.transfer_id.clone(), provider_ids);
                                    });
                                    if let Some(state) = downloads.get_mut(&offer.transfer_id) {
                                        start_next_batch(&mut swarm, state, &mut pending_requests);
                                        let _ = transfer_updates.send(transfer::TransferProgress {
                                            transfer_id: offer.transfer_id.clone(),
                                            origin_room_id: offer.origin_room_id.clone(),
                                            filename: offer.filename.clone(),
                                            direction: transfer::TransferDirection::Incoming,
                                            phase: transfer::TransferPhase::Transferring,
                                            completed_bytes: completed_plaintext_bytes(&offer, &state.received_chunks),
                                            total_bytes: offer.total_bytes,
                                            provider_count: Some(provider_count),
                                            sha256: None,
                                        });
                                    }
                                    let _ = download_updates.send(format!(
                                        "Starting {} directly from {} authorized room seed peer(s).",
                                        offer.filename,
                                        provider_count
                                    ));
                                    // The exact room seed already owns this attempt.
                                    // Do not race its failure/retry against a second
                                    // Kademlia owner for the same transfer.
                                    continue;
                                }
                            }
                        }
                        let query = swarm.behaviour_mut().kademlia.get_providers(provider_key(&offer.sha256, offer.protocol_version));
                        download_query_started.insert(query, Instant::now());
                        pending_offer_queries.insert(query, (offer, attempt, manual));
                    }
                    Command::RoomPeerUpdate(update) => {
                        match update {
                            discovery::RoomPeerUpdate::RefreshInventory { room_id, completed } => {
                                if active_room_id.as_deref() == Some(room_id.as_str()) {
                                    schedule_room_seed_inventory_refresh(
                                        &mut swarm,
                                        &active_room_peer_ids,
                                        &bootstrap_addresses,
                                        &mut pending_seed_inventory_requests,
                                        &mut refreshing_seed_inventory_peers,
                                        &mut last_seed_inventory_refresh,
                                        &mut RoomSeedInventoryProbeQueue {
                                            directory: &peer_directory,
                                            allow_cached: matrix.is_none(),
                                            allow_nonpreferred: false,
                                            queue: &mut queued_seed_inventory_peers,
                                            queued: &mut queued_seed_inventory_peer_ids,
                                            probing: &mut inventory_probe_peer_ids,
                                            dialing: &mut dialing_peer_ids,
                                        },
                                    );
                                    publish_room_seed_inventory(
                                        &room_seed_inventory_tx,
                                        &room_seed_inventory_by_peer,
                                        &active_room_peer_ids,
                                    );
                                }
                                let _ = completed.send(());
                            }
                            discovery::RoomPeerUpdate::BeginSnapshot { room_id, completed } => {
                                if active_room_id.as_deref() != Some(room_id.as_str()) {
                                    // Queued offers belong to the room whose history
                                    // produced them. Do not carry an unstarted transfer
                                    // across a room switch; the new snapshot will replay
                                    // that room's own offers.
                                    for (offer, _, _, _) in queued_download_offers.drain(..) {
                                        let _ = transfer_updates.send(transfer::TransferProgress {
                                            transfer_id: offer.transfer_id,
                                            origin_room_id: offer.origin_room_id,
                                            filename: offer.filename,
                                            direction: transfer::TransferDirection::Incoming,
                                            phase: transfer::TransferPhase::Failed,
                                            completed_bytes: 0,
                                            total_bytes: offer.total_bytes,
                                            provider_count: None,
                                            sha256: None,
                                        });
                                    }
                                    // Remove every route that was admitted by the
                                    // previous room (or an offline cache) before
                                    // the replacement history is replayed. Explicit
                                    // local bootstraps remain trusted across rooms.
                                    let mut stale_peer_ids = active_room_peer_ids.clone();
                                    stale_peer_ids.extend(
                                        peer_directory.untrusted_peer_ids().into_iter()
                                            .filter_map(|peer| peer.parse::<libp2p::PeerId>().ok()),
                                    );
                                    stale_peer_ids.extend(
                                        connected_peer_ids.iter().filter_map(|peer| {
                                            let peer_id = peer.parse::<libp2p::PeerId>().ok()?;
                                            (!peer_directory.is_trusted(peer)).then_some(peer_id)
                                        }),
                                    );
                                    stale_peer_ids.extend(
                                        bootstrap_ids.iter().filter(|peer| {
                                            !peer_directory.is_trusted(&peer.to_string())
                                        }).copied(),
                                    );
                                    stale_peer_ids.extend(
                                        downloads.values().flat_map(|state| state.providers.iter().copied())
                                            .chain(pending_requests.values().map(|request| request.provider))
                                            .filter(|peer| !peer_directory.is_trusted(&peer.to_string())),
                                    );

                                    // Capture outstanding source requests before
                                    // pruning providers from transfer state.
                                    let stale_requests: Vec<(libp2p::PeerId, PendingFileRequest)> =
                                        stale_peer_ids.iter().flat_map(|peer_id| {
                                            pending_requests_for_peer(
                                                *peer_id,
                                                &downloads,
                                                &pending_requests,
                                            ).into_iter().map(|request| (*peer_id, request))
                                        }).collect();

                                    // Immediately make the previous room ineligible.
                                    // Explicit bootstraps still pass the local-trust
                                    // branch of peer_is_allowed_in_active_overlay.
                                    active_room_id = None;
                                    last_seed_inventory_refresh.clear();
                                    active_room_peer_ids.clear();
                                    room_seed_inventory_by_peer.clear();
                                    inventory_push_incoming.clear();
                                    inventory_push_outgoing.clear();
                                    inventory_push_last.clear();
                                    inventory_push_retry.clear();
                                    inventory_push_received.clear();
                                    refreshing_seed_inventory_peers.clear();
                                    queued_seed_inventory_peers.clear();
                                    queued_seed_inventory_peer_ids.clear();
                                    pending_inventory_probe_disconnects.clear();
                                    for peer in inventory_probe_peer_ids.drain() {
                                        completed_inventory_probe_peer_ids.insert(peer);
                                        let _ = swarm.disconnect_peer_id(peer);
                                    }
                                    pending_seed_inventory_requests.current.clear();
                                    pending_seed_inventory_requests.refresh_again.clear();
                                    pending_seed_inventory_requests.cooldown.clear();
                                    pending_seed_inventory_requests.admission.clear();
                                    pending_seed_inventory_requests.replacements.clear();
                                    pending_seed_inventory_requests.candidates.clear();
                                    pending_seed_inventory_requests.healthy_connections.clear();
                                    pending_seed_inventory_requests.route_failures.clear();
                                    pending_seed_inventory_requests.generation.clear();
                                    staged_seed_inventory.clear();
                                    inventory_stalls.clear();
                                    pending_seed_inventory_reciprocals.clear();
                                    let _ = room_seed_inventory_tx.send(Vec::new());
                                    active_room_peer_owners.clear();
                                    active_room_announcements.clear();
                                    for state in downloads.values_mut() {
                                        state.providers.retain(|provider| {
                                            peer_directory.is_trusted(&provider.to_string())
                                        });
                                        state.provider_addresses.retain(|provider, _| {
                                            peer_directory.is_trusted(&provider.to_string())
                                        });
                                    }

                                    let mut removed_connection = false;
                                    for peer_id in stale_peer_ids {
                                        let removed = (BootstrapRouting {
                                            swarm: &mut swarm,
                                            peer_directory: &mut peer_directory,
                                            bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                                            bootstrap_addresses: &mut bootstrap_addresses,
                                            relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                                            relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                        }).withdraw_room_peer(peer_id);
                                        if removed {
                                            provider_peers_tx.send_modify(|snapshot| {
                                                remove_provider_peer_from_snapshot(snapshot, &peer_id.to_string());
                                            });
                                            connected_peer_ids.remove(&peer_id.to_string());
                                            peer_connection_details.remove(&peer_id.to_string());
                                            removed_connection = true;
                                            for (_, failed_request) in stale_requests.iter()
                                                .filter(|(provider, _)| *provider == peer_id)
                                            {
                                                retry_provider(
                                                    &mut swarm,
                                                    &mut downloads,
                                                    &mut pending_requests,
                                                    failed_request.clone(),
                                                    &retry_context,
                                                    "previous Matrix room is no longer selected",
                                                );
                                            }
                                        }
                                        for (_, found) in pending_discovery_queries.values_mut() {
                                            found.remove(&peer_id);
                                        }
                                    }
                                    for id in pending_discovery_queries.keys().copied().collect::<Vec<_>>() {
                                finish_kad_query(&mut swarm, id);
                            }
                            pending_discovery_queries.clear();
                            standalone_discoveries.clear();
                            discovery_outcomes.clear();
                                    let _ = provider_peers_tx.send(HashMap::new());
                                    connected_to_bootstrap =
                                        bootstrap_ids.iter().any(|known| swarm.is_connected(known));
                                    if removed_connection {
                                        let _ = connected_peer_ids_tx.send(connected_peer_ids.clone());
                                        let _ = peer_connection_details_tx.send(peer_connection_details.clone());
                                        let _ = network_available_tx.send(!connected_peer_ids.is_empty());
                                    }
                                    if let Err(error) = peer_directory.save().await {
                                        warn!(%error, %room_id, "could not persist old-room peer revocations");
                                    }
                                }
                                let _ = peer_directory.set_active_room_id(Some(&room_id));
                                if let Err(error) = peer_directory.save().await {
                                    warn!(%error, %room_id, "could not persist the newly selected room scope");
                                }
                                let _ = completed.send(());
                            }
                            discovery::RoomPeerUpdate::Snapshot { room_id, announcements, completed } => {
                                let _ = provider_peers_tx.send(HashMap::new());
                                let now = unix_time();
                                let mut next_peer_ids = HashSet::new();
                                let mut next_peer_owners = HashMap::new();
                                let mut next_peer_announcements = HashMap::new();
                                for announcement in &announcements {
                                    if announcement.kind != discovery::AnnouncementKind::Announce
                                        || announcement.expires_at <= now
                                    {
                                        continue;
                                    }
                                    let Ok(peer_id) = announcement.peer_id.parse::<libp2p::PeerId>() else {
                                        continue;
                                    };
                                    if peer_id == *swarm.local_peer_id() {
                                        continue;
                                    }
                                    // Remember the signed room state even when a
                                    // local block prevents it from becoming an active
                                    // route. An explicit unblock can then restore this
                                    // still-valid room record without waiting for the
                                    // remote's next periodic announcement.
                                    next_peer_owners.insert(peer_id, announcement.matrix_user_id.clone());
                                    next_peer_announcements.insert(peer_id, announcement.clone());
                                    if peer_directory.is_blocked(&announcement.peer_id) {
                                        continue;
                                    }
                                    next_peer_ids.insert(peer_id);
                                }

                                // Remove peers from the old room and cached unknown
                                // records that are not present in this authoritative
                                // snapshot. Explicit operator-trusted peers are kept.
                                let mut stale_peer_ids: HashSet<libp2p::PeerId> =
                                    active_room_peer_ids.difference(&next_peer_ids).copied().collect();
                                for peer_id in peer_directory.untrusted_peer_ids() {
                                    if let Ok(peer_id) = peer_id.parse::<libp2p::PeerId>()
                                        && !next_peer_ids.contains(&peer_id)
                                    {
                                        stale_peer_ids.insert(peer_id);
                                    }
                                }
                                // Connections and in-flight dials established before
                                // the Matrix snapshot may not yet have peer-cache records.
                                for peer_id_text in connected_peer_ids.iter() {
                                    if let Ok(peer_id) = peer_id_text.parse::<libp2p::PeerId>()
                                        && !next_peer_ids.contains(&peer_id)
                                        && !peer_directory.is_trusted(peer_id_text)
                                    {
                                        stale_peer_ids.insert(peer_id);
                                    }
                                }
                                for peer_id in &bootstrap_ids {
                                    if !next_peer_ids.contains(peer_id)
                                        && !peer_directory.is_trusted(&peer_id.to_string())
                                    {
                                        stale_peer_ids.insert(*peer_id);
                                    }
                                }
                                let mut removed_connection = false;
                                for peer_id in stale_peer_ids {
                                    let removed = (BootstrapRouting {
                                        swarm: &mut swarm,
                                        peer_directory: &mut peer_directory,
                                        bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                                        bootstrap_addresses: &mut bootstrap_addresses,
                                        relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                                        relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                    }).withdraw_room_peer(peer_id);
                                    if removed {
                                        info!(
                                            %peer_id,
                                            %room_id,
                                            "peer absent from selected Matrix room snapshot; revoking stale route"
                                        );
                                        connected_peer_ids.remove(&peer_id.to_string());
                                        peer_connection_details.remove(&peer_id.to_string());
                                        removed_connection = true;
                                    }
                                }

                                let room_changed = active_room_id.as_deref() != Some(room_id.as_str());
                                if room_changed {
                                    relay_directory_tombstones.retain(|_, tombstone| tombstone.room_id == room_id);
                                    if let Err(error) = relay_directory::save_tombstones(&relay_directory_tombstones_path, &relay_directory_tombstones).await {
                                        warn!(%error, "could not persist tombstone room-scope reconciliation");
                                    }
                                }
                                active_room_id = Some(room_id.clone());
                                let _ = peer_directory.set_active_room_id(Some(&room_id));
                                let _ = active_room_id_tx.send(Some(room_id.clone()));
                                active_room_peer_ids.clear();
                                active_room_peer_owners = next_peer_owners;
                                *active_room_announcements = next_peer_announcements;
                                for announcement in active_room_announcements.values() {
                                    let id = announcement.peer_id.clone();
                                    if relay_directory_tombstones.get(&id).is_some_and(|tombstone| {
                                        announcement_revision(announcement) > tombstone.sequence
                                    }) {
                                        relay_directory_tombstones.remove(&id);
                                    }
                                }
                                if let Err(error) = relay_directory::save_tombstones(&relay_directory_tombstones_path, &relay_directory_tombstones).await {
                                    warn!(%error, "could not persist relay-directory tombstone reconciliation");
                                }

                                // Apply the complete signed address list for every
                                // currently announced and locally unblocked peer. The
                                // DHT cache is a lease mirror of this room snapshot,
                                // not an independent authority for Matrix-connected operation.
                                for announcement in announcements {
                                    if peer_directory.is_blocked(&announcement.peer_id) {
                                        continue;
                                    }
                                    let applied = (BootstrapRouting {
                                        swarm: &mut swarm,
                                        peer_directory: &mut peer_directory,
                                        bootstrap_ids: &mut bootstrap_ids,
                                        dialing_peer_ids: &mut dialing_peer_ids,
                                        bootstrap_addresses: &mut bootstrap_addresses,
                                        relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                                        relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                    }).replace_room_announcement(&announcement, &room_id, now);
                                    match applied {
                                        Ok(Some(peer_id)) => {
                                            active_room_peer_ids.insert(peer_id);
                                        }
                                        Ok(None) => {
                                            tracing::debug!(
                                                peer_id = %announcement.peer_id,
                                                sender = %announcement.matrix_user_id,
                                                "verified Matrix room peer announcement did not produce an active route"
                                            );
                                        }
                                        Err(error) => {
                                            warn!(
                                                %error,
                                                peer_id = %announcement.peer_id,
                                                sender = %announcement.matrix_user_id,
                                                "could not apply verified Matrix room peer announcement"
                                            );
                                        }
                                    }
                                }

                                // Remove providers from previous rooms from active
                                // transfers and pending availability queries as well as
                                // from the routing table.
                                let stale_download_providers: HashSet<libp2p::PeerId> =
                                    downloads.values().flat_map(|state| state.providers.iter().copied())
                                        .chain(pending_requests.values().map(|request| request.provider))
                                        .filter(|provider| !peer_is_allowed_in_active_overlay(
                                            provider,
                                            matrix.is_some(),
                                            &active_room_peer_ids,
                                            &peer_directory,
                                        ))
                                        .collect();
                                for provider in stale_download_providers {
                                    for failed_request in pending_requests_for_peer(
                                        provider,
                                        &downloads,
                                        &pending_requests,
                                    ) {
                                        retry_provider(
                                            &mut swarm,
                                            &mut downloads,
                                            &mut pending_requests,
                                            failed_request,
                                            &retry_context,
                                            "provider left the active Matrix room",
                                        );
                                    }
                                }
                                for (_, found) in pending_discovery_queries.values_mut() {
                                    found.retain(|provider| peer_is_allowed_in_active_overlay(
                                        provider,
                                        matrix.is_some(),
                                        &active_room_peer_ids,
                                        &peer_directory,
                                    ));
                                }
                                connected_to_bootstrap =
                                    bootstrap_ids.iter().any(|known| swarm.is_connected(known));
                                if room_changed {
                                    last_seed_inventory_refresh.clear();
                                    room_seed_inventory_by_peer.clear();
                                    inventory_push_incoming.clear();
                                    inventory_push_outgoing.clear();
                                    inventory_push_last.clear();
                                    inventory_push_retry.clear();
                                    inventory_push_received.clear();
                                    refreshing_seed_inventory_peers.clear();
                                    queued_seed_inventory_peers.clear();
                                    queued_seed_inventory_peer_ids.clear();
                                    pending_inventory_probe_disconnects.clear();
                                    for peer in inventory_probe_peer_ids.drain() {
                                        completed_inventory_probe_peer_ids.insert(peer);
                                        let _ = swarm.disconnect_peer_id(peer);
                                    }
                                    pending_seed_inventory_requests.current.clear();
                                    pending_seed_inventory_requests.refresh_again.clear();
                                    pending_seed_inventory_requests.cooldown.clear();
                                    pending_seed_inventory_requests.admission.clear();
                                    pending_seed_inventory_requests.replacements.clear();
                                    pending_seed_inventory_requests.candidates.clear();
                                    pending_seed_inventory_requests.healthy_connections.clear();
                                    pending_seed_inventory_requests.route_failures.clear();
                                    pending_seed_inventory_requests.generation.clear();
                                    staged_seed_inventory.clear();
                                    inventory_stalls.clear();
                                    pending_seed_inventory_reciprocals.clear();
                                    pending_explicit_seed_inventory_refreshes.clear();
                                } else {
                                    room_seed_inventory_by_peer.retain(|peer, _| active_room_peer_ids.contains(peer));
                                    refreshing_seed_inventory_peers.retain(|peer| active_room_peer_ids.contains(peer));
                                    pending_seed_inventory_requests.current.retain(|_, (peer, _)| active_room_peer_ids.contains(peer));
                                    last_seed_inventory_refresh.retain(|peer, _| active_room_peer_ids.contains(peer));
                                }
                                pending_explicit_seed_inventory_refreshes
                                    .retain(|peer| active_room_peer_ids.contains(peer));
                                publish_room_seed_inventory(
                                    &room_seed_inventory_tx,
                                    &room_seed_inventory_by_peer,
                                    &active_room_peer_ids,
                                );
                                schedule_room_seed_inventory_refresh(
                                    &mut swarm,
                                    &active_room_peer_ids,
                                    &bootstrap_addresses,
                                    &mut pending_seed_inventory_requests,
                                    &mut refreshing_seed_inventory_peers,
                                    &mut last_seed_inventory_refresh,
                                    &mut RoomSeedInventoryProbeQueue {
                                        directory: &peer_directory,
                                        allow_cached: matrix.is_none(),
                                        allow_nonpreferred: false,
                                        queue: &mut queued_seed_inventory_peers,
                                        queued: &mut queued_seed_inventory_peer_ids,
                                        probing: &mut inventory_probe_peer_ids,
                                        dialing: &mut dialing_peer_ids,
                                    },
                                );
                                // This complete Matrix-authenticated room snapshot can
                                // revoke cached members. Persist it immediately because offline
                                // startup uses this snapshot as its selected-room authorization cache.
                                match peer_directory.save().await {
                                    Ok(()) => peer_directory_dirty = false,
                                    Err(error) => {
                                        peer_directory_dirty = true;
                                        warn!(%error, "could not immediately persist the authoritative active Matrix room snapshot");
                                    }
                                }
                                if removed_connection {
                                    let _ = connected_peer_ids_tx.send(connected_peer_ids.clone());
                                    let _ = peer_connection_details_tx.send(peer_connection_details.clone());
                                    let _ = network_available_tx.send(!connected_peer_ids.is_empty());
                                }

                                // Offers and explicit availability requests can arrive
                                // from Matrix as soon as replay begins. Run them only
                                // after the authoritative room peer set is installed.
                                if !pending_room_offers.is_empty() || !pending_room_discoveries.is_empty() {
                                    let sender = command_sender.clone();
                                    let offers = std::mem::take(&mut pending_room_offers);
                                    let searches = std::mem::take(&mut pending_room_discoveries);
                                    tokio::spawn(async move {
                                        for (offer, attempt, manual) in offers {
                                            if sender.send(Command::DownloadOffer { offer, attempt, manual, room_hint: None }).await.is_err() {
                                                return;
                                            }
                                        }
                                        for offer in searches {
                                            if sender.send(Command::DiscoverProviders { offer }).await.is_err() {
                                                return;
                                            }
                                        }
                                    });
                                }
                                if let Some(controller) = matrix.clone() {
                                    replay_pending_matrix_fallbacks(
                                        controller,
                                        fallback_pending_ids.values().cloned().collect(),
                                        completed_transfer_ids.ids.clone(),
                                        command_sender.clone(),
                                    );
                                }
                                let _ = completed.send(());
                            }
                            discovery::RoomPeerUpdate::Event { room_id, announcement, completed } => {
                                if active_room_id.as_deref() != Some(room_id.as_str()) {
                                    let _ = completed.send(());
                                    continue;
                                }
                                let Ok(peer_id) = announcement.peer_id.parse::<libp2p::PeerId>() else {
                                    let _ = completed.send(());
                                    continue;
                                };
                                if peer_id == *swarm.local_peer_id() {
                                    let _ = completed.send(());
                                    continue;
                                }
                                let current_owner = active_room_peer_owners.get(&peer_id);
                                if let Some(owner) = current_owner
                                    && owner != &announcement.matrix_user_id
                                {
                                    warn!(%peer_id, announced_by = %announcement.matrix_user_id,
                                        current_owner = %owner,
                                        "ignored Matrix peer update that conflicts with the active room owner");
                                    let _ = completed.send(());
                                    continue;
                                }

                                match announcement.kind {
                                    discovery::AnnouncementKind::Announce => {
                                        if relay_directory_tombstones.get(&announcement.peer_id)
                                            .is_some_and(|tombstone| announcement_revision(&announcement) > tombstone.sequence)
                                        {
                                            relay_directory_tombstones.remove(&announcement.peer_id);
                                            if let Err(error) = relay_directory::save_tombstones(&relay_directory_tombstones_path, &relay_directory_tombstones).await {
                                                warn!(%error, "could not persist relay-directory tombstone removal");
                                            }
                                        }
                                        // Keep the latest signed room state even when
                                        // local policy currently blocks its route. An
                                        // explicit unblock can restore this exact record
                                        // without waiting for another remote announcement.
                                        remember_active_room_announcement(
                                            peer_id,
                                            &announcement,
                                            &mut active_room_peer_owners,
                                            &mut active_room_announcements,
                                        );
                                        let applied = (BootstrapRouting {
                                            swarm: &mut swarm,
                                            peer_directory: &mut peer_directory,
                                            bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                                            bootstrap_addresses: &mut bootstrap_addresses,
                                            relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                                            relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                        }).replace_room_announcement(&announcement, &room_id, unix_time());
                                        match applied {
                                            Ok(Some(peer_id)) => {
                                                active_room_peer_ids.insert(peer_id);
                                                // Put the newly announced room member at the front of the
                                                // inventory probe queue so its seeds are not delayed by a
                                                // large room's existing reconciliation backlog.
                                                if !swarm.is_connected(&peer_id)
                                                    && !inventory_probe_peer_ids.contains(&peer_id)
                                                    && !dialing_peer_ids.contains(&peer_id)
                                                    && queued_seed_inventory_peer_ids.insert(peer_id)
                                                {
                                                    queued_seed_inventory_peers.retain(|queued| *queued != peer_id);
                                                    queued_seed_inventory_peers.push_front(peer_id);
                                                }
                                                schedule_room_seed_inventory_refresh(
                                                    &mut swarm,
                                                    &active_room_peer_ids,
                                                    &bootstrap_addresses,
                                                    &mut pending_seed_inventory_requests,
                                                    &mut refreshing_seed_inventory_peers,
                                                    &mut last_seed_inventory_refresh,
                                                    &mut RoomSeedInventoryProbeQueue {
                                                        directory: &peer_directory,
                                                        allow_cached: matrix.is_none(),
                                                        allow_nonpreferred: false,
                                                        queue: &mut queued_seed_inventory_peers,
                                                        queued: &mut queued_seed_inventory_peer_ids,
                                                        probing: &mut inventory_probe_peer_ids,
                                                        dialing: &mut dialing_peer_ids,
                                                    },
                                                );
                                                peer_directory_dirty = true;
                                            }
                                            Ok(None) => tracing::debug!(
                                                %peer_id,
                                                sender = %announcement.matrix_user_id,
                                                "live Matrix peer announcement did not produce an active route"
                                            ),
                                            Err(error) => warn!(
                                                %error,
                                                %peer_id,
                                                sender = %announcement.matrix_user_id,
                                                "could not apply live Matrix peer announcement"
                                            ),
                                        }
                                    }
                                    discovery::AnnouncementKind::Withdraw => {
                                        if current_owner != Some(&announcement.matrix_user_id) {
                                            let _ = completed.send(());
                                            continue;
                                        }
                                        let sequence = announcement_revision(&announcement);
                                        let current_announcement_revision = active_room_announcements
                                            .get(&peer_id)
                                            .map(announcement_revision)
                                            .unwrap_or(0);
                                        let current_tombstone_revision = relay_directory_tombstones
                                            .get(&announcement.peer_id)
                                            .map(|tombstone| tombstone.sequence)
                                            .unwrap_or(0);
                                        if sequence <= current_announcement_revision.max(current_tombstone_revision) {
                                            tracing::debug!(
                                                %peer_id,
                                                sequence,
                                                current_announcement_revision,
                                                current_tombstone_revision,
                                                "ignored stale or replayed signed peer withdrawal"
                                            );
                                            let _ = completed.send(());
                                            continue;
                                        }
                                        if !announcement.signed_announcement.is_empty() {
                                            relay_directory_tombstones.insert(announcement.peer_id.clone(), relay_directory::RelayDirectoryTombstone {
                                                room_id: room_id.clone(),
                                                peer_id: announcement.peer_id.clone(),
                                                matrix_user_id: announcement.matrix_user_id.clone(),
                                                issued_at: announcement.issued_at,
                                                expires_at: announcement.expires_at,
                                                sequence,
                                                signed_announcement: announcement.signed_announcement.clone(),
                                            });
                                            relay_directory::prune_tombstones(&mut relay_directory_tombstones, unix_time());
                                            if let Err(error) = relay_directory::save_tombstones(&relay_directory_tombstones_path, &relay_directory_tombstones).await {
                                                warn!(%error, "could not persist signed relay-directory withdrawal");
                                            }
                                        }
                                        info!(
                                            %room_id,
                                            %peer_id,
                                            sender = %announcement.matrix_user_id,
                                            issued_at = announcement.issued_at,
                                            "received signed Matrix peer withdrawal"
                                        );
                                        active_room_peer_ids.remove(&peer_id);
                                        pending_explicit_seed_inventory_refreshes.remove(&peer_id);
                                        last_seed_inventory_refresh.remove(&peer_id);
                                        room_seed_inventory_by_peer.remove(&peer_id);
                                        refreshing_seed_inventory_peers.remove(&peer_id);
                                        queued_seed_inventory_peers.retain(|peer| *peer != peer_id);
                                        queued_seed_inventory_peer_ids.remove(&peer_id);
                                        pending_inventory_probe_disconnects.remove(&peer_id);
                                        if inventory_probe_peer_ids.remove(&peer_id) {
                                            completed_inventory_probe_peer_ids.insert(peer_id);
                                            let _ = swarm.disconnect_peer_id(peer_id);
                                        }
                                        pending_seed_inventory_requests.current.retain(|_, (peer, _)| *peer != peer_id);
                                        publish_room_seed_inventory(
                                            &room_seed_inventory_tx,
                                            &room_seed_inventory_by_peer,
                                            &active_room_peer_ids,
                                        );
                                        active_room_peer_owners.remove(&peer_id);
                                        active_room_announcements.remove(&peer_id);
                                        let removed = BootstrapRouting {
                                            swarm: &mut swarm,
                                            peer_directory: &mut peer_directory,
                                            bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                                            bootstrap_addresses: &mut bootstrap_addresses,
                                            relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                                            relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                        }.withdraw_room_peer(peer_id);
                                        if removed {
                                            provider_peers_tx.send_modify(|snapshot| {
                                                remove_provider_peer_from_snapshot(snapshot, &peer_id.to_string());
                                            });
                                            connected_peer_ids.remove(&peer_id.to_string());
                                            peer_connection_details.remove(&peer_id.to_string());
                                            let _ = connected_peer_ids_tx.send(connected_peer_ids.clone());
                                            let _ = peer_connection_details_tx.send(peer_connection_details.clone());
                                            let _ = network_available_tx.send(!connected_peer_ids.is_empty());
                                            for failed_request in pending_requests_for_peer(
                                                peer_id,
                                                &downloads,
                                                &pending_requests,
                                            ) {
                                                retry_provider(
                                                    &mut swarm,
                                                    &mut downloads,
                                                    &mut pending_requests,
                                                    failed_request,
                                                    &retry_context,
                                                    "provider withdrew from the active Matrix room",
                                                );
                                            }
                                            for (_, found) in pending_discovery_queries.values_mut() {
                                                found.remove(&peer_id);
                                            }
                                        }
                                        connected_to_bootstrap =
                                            bootstrap_ids.iter().any(|known| swarm.is_connected(known));
                                        if let Err(error) = peer_directory.save().await {
                                            warn!(%error, "could not persist a Matrix peer withdrawal");
                                        }
                                    }
                                }
                                // Matrix only publishes the corresponding UI/member
                                // update after the DHT has applied this signed state.
                                let _ = completed.send(());
                            }
                        }
                    }
                    Command::AddBootstrap(address) => {
                        let result = BootstrapRouting {
                            swarm: &mut swarm,
                            peer_directory: &mut peer_directory,
                            bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                            bootstrap_addresses: &mut bootstrap_addresses,
                            relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                            relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                        }.add_address(&address, discovery::ANNOUNCEMENT_TTL_SECS, true, false);
                        match result {
                            Ok(true) => {
                                if let Err(error) = peer_directory.save().await {
                                    warn!(%error, "could not persist manually trusted bootstrap peer");
                                }
                            }
                            Ok(false) => {}
                            Err(error) => warn!(%error, address, "ignored invalid manual bootstrap address"),
                        }
                    }
                    Command::AddCachedBootstrap(address) => {
                        let Ok((_, peer_id)) = split_peer_address(&address) else {
                            warn!(address, "ignored invalid cached bootstrap address");
                            continue;
                        };
                        // Once Matrix is attached, unknown cache records are no
                        // longer proof of room membership. Keep only explicit
                        // operator-trusted bootstrap entries outside the room set.
                        if !peer_directory.is_trusted(&peer_id.to_string())
                            && !active_room_id.as_deref().is_some_and(|room_id| {
                                (matrix.is_none() && peer_directory.is_cached_room_member(&peer_id.to_string(), room_id))
                                    || peer_directory.is_room_authorized(&peer_id.to_string(), room_id, unix_time())
                            })
                        {
                            continue;
                        }
                        let relay_eligible = peer_directory.supports_capability(&peer_id.to_string(), "relay");
                        let result = BootstrapRouting {
                            swarm: &mut swarm,
                            peer_directory: &mut peer_directory,
                            bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                            bootstrap_addresses: &mut bootstrap_addresses,
                            relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                            relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                        }.add_address(&address, discovery::ANNOUNCEMENT_TTL_SECS, false, relay_eligible);
                        match result {
                            Ok(true) => {
                                if let Err(error) = peer_directory.save().await {
                                    warn!(%error, "could not refresh cached peer address");
                                }
                            }
                            Ok(false) => {}
                            Err(error) => warn!(%error, address, "ignored invalid cached bootstrap address"),
                        }
                    }
                    Command::SetMobileRelayServer { enabled, completed } => {
                        let limits = &crate::config::current().relay;
                        let result = if !mobile {
                            Err(anyhow::anyhow!("SDK worker required"))
                        } else if enabled && (limits.max_reservations == 0
                            || limits.max_circuits == 0 || limits.max_circuits_per_peer == 0)
                        {
                            Err(anyhow::anyhow!("relay capacity is disabled"))
                        } else {
                            if enabled != relay_server_enabled {
                                relay_server_enabled_state.store(enabled, Ordering::Release);
                                relay_server_enabled = enabled;
                                // First tick is immediate. The existing signed refresh
                                // path waits for Matrix and a route, then retries on
                                // cadence. A failed send must never undo a local stop.
                                announcement_timer = tokio::time::interval(announcement_interval(enabled));
                            }
                            Ok(())
                        };
                        let _ = completed.send(result);
                    }
                    Command::SetRelayOnlyMode { enabled, completed } => {
                        if let Some(value) = &live_mobile_policy {
                            value.store(enabled, std::sync::atomic::Ordering::Relaxed);
                            swarm.behaviour_mut().route_policy.mobile_relay_only = Some(enabled);
                        }
                        if enabled {
                            // Remove direct peer routes from Kademlia and the worker's
                            // active dial cache. Keep direct addresses for upstream
                            // relay servers in relay_addresses: Circuit Relay v2 still
                            // needs that direct HOP control connection for reservations.
                            let mut stale_direct_routes = Vec::new();
                            for (peer_id, addresses) in &mut bootstrap_addresses {
                                let direct = addresses.iter()
                                    .filter(|address| !is_relay_circuit_address(address))
                                    .cloned()
                                    .collect::<Vec<_>>();
                                stale_direct_routes.extend(direct.into_iter().map(|address| (*peer_id, address)));
                                addresses.retain(is_relay_circuit_address);
                            }
                            for (peer_id, address) in stale_direct_routes {
                                swarm.behaviour_mut().kademlia.remove_address(&peer_id, &address);
                            }
                            // Close established direct room-peer sessions immediately.
                            // Selected upstream relay servers are exempt because the
                            // relay client must maintain a direct control transport to HOP.
                            let direct_connections = peer_connection_routes.iter()
                                .filter(|(peer_id, _)| !swarm.behaviour().route_policy.direct_control_peers.contains(peer_id))
                                .flat_map(|(peer, routes)| routes.iter()
                                    .filter_map(move |(connection_id, (relayed, _))| (!*relayed).then_some((*peer, *connection_id))))
                                .collect::<Vec<_>>();
                            for (peer, connection_id) in direct_connections {
                                intentionally_closed_routes.insert(connection_id);
                                swarm.behaviour_mut().route_policy.required.insert(peer);
                                let _ = swarm.close_connection(connection_id);
                            }
                        } else {
                            let policy = &mut swarm.behaviour_mut().route_policy;
                            policy.required.retain(|peer| policy.pins.contains_key(peer));
                            // Restore verified, authorized signed/direct routes from
                            // the durable peer directory when returning to direct-first.
                            for record in peer_directory.records() {
                                let Ok(peer_id) = record.peer_id.parse::<libp2p::PeerId>() else { continue; };
                                if peer_directory.is_blocked(&record.peer_id)
                                    || (!peer_directory.is_explicit_bootstrap(&record.peer_id)
                                        && !active_room_peer_ids.contains(&peer_id))
                                {
                                    continue;
                                }
                                for address in &record.addresses {
                                    let Ok((transport, address_peer_id)) = split_peer_address(address) else { continue; };
                                    if address_peer_id != peer_id { continue; }
                                    let known = bootstrap_addresses.entry(peer_id).or_default();
                                    if !known.contains(&transport) {
                                        known.push(transport.clone());
                                        swarm.behaviour_mut().kademlia.add_address(&peer_id, transport);
                                    }
                                }
                            }
                        }
                        info!(enabled, "updated live production Circuit Relay v2 routing policy");
                        let _ = completed.send(Ok(()));
                    }
                    Command::SetPeerBlocked { peer_id, blocked, completed } => {
                        let result: Result<()> = async {
                            let peer_id = peer_id.parse::<libp2p::PeerId>()
                                .context("invalid Peer ID in local trust command")?;
                            if peer_id == *swarm.local_peer_id() {
                                anyhow::bail!("refusing to block the local Peer ID");
                            }
                            if blocked {
                                if !peer_directory.remember_block(&peer_id.to_string()) {
                                    anyhow::bail!("peer trust directory is full; remove old blocks before adding another");
                                }
                                // Keep the signed room record for a later unblock,
                                // but do not treat it as an active room member while
                                // the local block policy is in force.
                                active_room_peer_ids.remove(&peer_id);
                                pending_explicit_seed_inventory_refreshes.remove(&peer_id);
                                room_seed_inventory_by_peer.remove(&peer_id);
                                refreshing_seed_inventory_peers.remove(&peer_id);
                                queued_seed_inventory_peers.retain(|known| *known != peer_id);
                                queued_seed_inventory_peer_ids.remove(&peer_id);
                                pending_seed_inventory_requests.current.retain(|_, (known, _)| *known != peer_id);
                                publish_room_seed_inventory(
                                    &room_seed_inventory_tx,
                                    &room_seed_inventory_by_peer,
                                    &active_room_peer_ids,
                                );
                                bootstrap_ids.retain(|known| *known != peer_id);
                                dialing_peer_ids.remove(&peer_id);
                                swarm.behaviour_mut().route_policy.required.remove(&peer_id);
                                swarm.behaviour_mut().route_policy.direct_control_peers.remove(&peer_id);
                                active_room_peer_ids.remove(&peer_id);
                                if let Some(admission) = swarm.behaviour_mut().peer_admission.as_mut() {
                                    admission.disallow_peer(peer_id);
                                }
                                if let Some(addresses) = bootstrap_addresses.remove(&peer_id) {
                                    for address in addresses {
                                        swarm.behaviour_mut().kademlia.remove_address(&peer_id, &address);
                                    }
                                }
                                relay_addresses.remove(&peer_id);
                                relay_reservations.remove(&peer_id);
                                peer_connection_routes.remove(&peer_id);
                                peer_connection_details.remove(&peer_id.to_string());
                                let _ = peer_connection_details_tx.send(peer_connection_details.clone());
                                let _ = swarm.disconnect_peer_id(peer_id);
                                swarm.behaviour_mut().kademlia.remove_peer(&peer_id);
                                provider_peers_tx.send_modify(|snapshot| {
                                    remove_provider_peer_from_snapshot(snapshot, &peer_id.to_string());
                                });
                                // Retire availability lookups that may already include
                                // this peer; an open Downloads window will re-query using
                                // the updated trust list.
                                for id in pending_discovery_queries.keys().copied().collect::<Vec<_>>() {
                                finish_kad_query(&mut swarm, id);
                            }
                            pending_discovery_queries.clear();
                            standalone_discoveries.clear();
                            discovery_outcomes.clear();

                                let affected_transfers: Vec<String> = downloads.iter()
                                    .filter(|&(transfer_id, state)| {
                                        state.providers.contains(&peer_id)
                                            || pending_requests.values().any(|request| {
                                                request.transfer_id == *transfer_id && request.provider == peer_id
                                            })
                                    })
                                    .map(|(transfer_id, _)| transfer_id.clone())
                                    .collect();
                                for transfer_id in affected_transfers {
                                    let blocked_request = pending_requests.values()
                                        .find(|request| {
                                            request.transfer_id == transfer_id && request.provider == peer_id
                                        })
                                        .map(|request| PendingFileRequest {
                                            progress: request.progress.clone(),
                                            transfer_id: transfer_id.clone(),
                                            provider: peer_id,
                                            first_chunk: request.first_chunk,
                                            chunk_count: request.chunk_count,
                                            started_at: request.started_at,
                                        })
                                        .unwrap_or(PendingFileRequest {
                                            progress: None,
                                            transfer_id,
                                            provider: peer_id,
                                            first_chunk: 0,
                                            chunk_count: 0,
                                            started_at: Instant::now(),
                                        });
                                    retry_provider(
                                        &mut swarm,
                                        &mut downloads,
                                        &mut pending_requests,
                                        blocked_request,
                                        &retry_context,
                                        "blocked locally",
                                    );
                                }
                            } else {
                                let room_announcement = active_room_announcements.get(&peer_id).cloned();
                                let restored_trust = if peer_directory.is_explicit_bootstrap(&peer_id.to_string()) {
                                    crate::peer_manager::TrustLevel::Trusted
                                } else if room_announcement.is_some() {
                                    // An explicit unblock restores the persisted room
                                    // membership, including its offline cached override.
                                    crate::peer_manager::TrustLevel::RoomTrusted
                                } else {
                                    crate::peer_manager::TrustLevel::Unknown
                                };
                                if !peer_directory.set_trust(&peer_id.to_string(), restored_trust) {
                                    anyhow::bail!("peer trust record was not found");
                                }
                                if let Some(announcement) = room_announcement
                                    && active_room_id.as_deref().is_some_and(|room_id| {
                                        (matrix.is_none() && peer_directory.is_cached_room_member(&peer_id.to_string(), room_id))
                                            || peer_directory.is_room_authorized(&peer_id.to_string(), room_id, unix_time())
                                    })
                                {
                                    let room_id = active_room_id.as_deref().unwrap_or_default();
                                    if matrix.is_none() {
                                        for address in &announcement.addresses {
                                            BootstrapRouting {
                                                swarm: &mut swarm,
                                                peer_directory: &mut peer_directory,
                                                bootstrap_ids: &mut bootstrap_ids,
                                                dialing_peer_ids: &mut dialing_peer_ids,
                                                bootstrap_addresses: &mut bootstrap_addresses,
                                                relay_addresses: &mut relay_addresses,
                                                relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                                                relay_reservations: &mut relay_reservations,
                                                accepted_relay_reservations: &mut accepted_relay_reservations,
                                                active_relay_peer: &mut active_relay_peer,
                                                active_relay_address: &mut active_relay_address,
                                                relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                            }.add_address(
                                                address,
                                                discovery::ANNOUNCEMENT_TTL_SECS,
                                                false,
                                                announcement.capabilities.iter().any(|capability| capability == "relay"),
                                            )?;
                                        }
                                        active_room_peer_ids.insert(peer_id);
                                    } else {
                                        let restored = BootstrapRouting {
                                            swarm: &mut swarm,
                                            peer_directory: &mut peer_directory,
                                            bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                                            bootstrap_addresses: &mut bootstrap_addresses,
                                            relay_addresses: &mut relay_addresses,
                                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                                            relay_reservations: &mut relay_reservations,
                                            accepted_relay_reservations: &mut accepted_relay_reservations,
                                            active_relay_peer: &mut active_relay_peer,
                                            active_relay_address: &mut active_relay_address,
                                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                        }.replace_room_announcement(&announcement, room_id, unix_time())?;
                                        if restored.is_some() {
                                            active_room_peer_ids.insert(peer_id);
                                        }
                                    }
                                } else if peer_directory.is_explicit_bootstrap(&peer_id.to_string()) {
                                    let cached_addresses = peer_directory.records()
                                        .find(|record| record.peer_id == peer_id.to_string())
                                        .map(|record| record.addresses.clone())
                                        .unwrap_or_default();
                                    for address in cached_addresses {
                                        BootstrapRouting {
                                            swarm: &mut swarm,
                                            peer_directory: &mut peer_directory,
                                            bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                                            bootstrap_addresses: &mut bootstrap_addresses,
                                            relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                                            relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                        }.add_address(
                                            &address,
                                            discovery::ANNOUNCEMENT_TTL_SECS,
                                            false,
                                            false,
                                        )?;
                                    }
                                }
                            }
                            let blocked_snapshot = peer_directory.blocked_peer_ids();
                            let save_result = peer_directory.save().await
                                .context("could not persist peer trust decision");
                            let _ = blocked_peer_ids_tx.send(blocked_snapshot);
                            save_result?;
                            info!(%peer_id, blocked, "updated local peer trust");
                            Ok(())
                        }.await;
                        if let Err(error) = &result {
                            warn!(%error, "could not apply local peer trust decision");
                        }
                        let _ = completed.send(result);
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressDisconnectPeer { peer_id, completed } => {
                        let result: Result<()> = async {
                            let peer_id = peer_id.parse::<libp2p::PeerId>()
                                .context("invalid Peer ID in stress disconnect command")?;
                            if peer_id == *swarm.local_peer_id() {
                                anyhow::bail!("refusing to disconnect the local Peer ID");
                            }
                            // Both fixture endpoints can race teardown. Once
                            // pinned, close only disallowed connections so a new
                            // valid circuit is not destroyed by a late command.
                            if let Some(pin) = swarm.behaviour().route_policy.pins.get(&peer_id) {
                                let stale: Vec<_> = peer_connection_routes.get(&peer_id).into_iter()
                                    .flat_map(|routes| routes.iter())
                                    .filter_map(|(id, (relayed, _))| {
                                        let endpoint = pending_seed_inventory_requests.endpoints.get(&peer_id)
                                            .and_then(|routes| routes.get(id));
                                        (!*relayed || (!pin.is_empty() && endpoint.is_some_and(|address|
                                            !swarm.behaviour().route_policy.allows_endpoint(peer_id, address, false))))
                                            .then_some(*id)
                                    }).collect();
                                for id in stale {
                                    if swarm.close_connection(id) { intentionally_closed_routes.insert(id); }
                                }
                            } else if swarm.is_connected(&peer_id) {
                                let _ = swarm.disconnect_peer_id(peer_id);
                            }
                            Ok(())
                        }.await;
                        let _ = completed.send(result);
                    }
                    #[cfg(feature = "swarm-stress")]
                    Command::StressPeerTrustLevel { peer_id, completed } => {
                        let result: Result<Option<crate::peer_manager::TrustLevel>> = (|| {
                            let peer_id = peer_id.parse::<libp2p::PeerId>()
                                .context("invalid Peer ID in stress trust-inspection command")?;
                            let peer_id = peer_id.to_string();
                            Ok(peer_directory.records()
                                .find(|record| record.peer_id == peer_id)
                                .map(|record| record.trust))
                        })();
                        let _ = completed.send(result);
                    }
                    Command::DetachMatrix { completed } => {
                        // Remove Matrix callbacks from the DHT worker immediately,
                        // then pause the Matrix SDK out-of-band. Never block the
                        // Swarm event loop while waiting for sync/crypto shutdown.
                        let controller = matrix.take();
                        if let Some(controller) = controller.as_ref() {
                            controller.clear_dht_announcement_targets();
                        }
                        relay_server_enabled |= !mobile && crate::config::current().relay.offline_server_enabled;
                        relay_server_enabled_state.store(relay_server_enabled, Ordering::Release);
                        info!(
                            relay_server_enabled,
                            active_room = ?active_room_id,
                            "detached Matrix synchronization; retaining the cached room P2P overlay"
                        );
                        tokio::spawn(async move {
                            let result = match controller {
                                Some(controller) => controller.pause_for_offline().await
                                    .context("offline P2P is active, but Matrix cleanup reported an error"),
                                None => Ok(()),
                            };
                            if let Err(error) = &result {
                                warn!(%error, "Matrix-to-offline transition reported a shutdown error");
                            }
                            let _ = completed.send(result);
                        });
                    }
                    Command::AttachMatrix { matrix: controller, completed } => {
                        let result: Result<()> = async {
                            if matrix.is_some() {
                                bail!("Matrix is already attached to this P2P worker");
                            }
                            let addresses = current_announcement_addresses.clone();
                            if !addresses.is_empty() {
                                // Publish first so a failed Matrix operation leaves
                                // this worker fully offline and safe to retry.
                                publish_peer_announcement(
                                    &controller,
                                    &identity,
            pqc_identity.as_ref(),
                                    "announce",
                                    addresses.clone(),
                                    relay_server_enabled,
                                    relay_load_tracker.snapshot(relay_server_enabled),
                                ).await?;
                                publication.confirm(&addresses);
                                candidate_address_announced = !nat_is_public && active_relay_address.is_none();
                                public_address_announced = nat_is_public;
                                let _ = bootstrap_address_tx.send(addresses.first().cloned());
                            }

                            // The offline swarm may have connections admitted from
                            // an older room's cache. Revoke every non-explicitly-trusted
                            // peer before enabling Matrix mode; the selected-room
                            // snapshot will re-admit only its current signed members.
                            let mut stale_peers: HashSet<libp2p::PeerId> =
                                peer_directory.untrusted_peer_ids().into_iter()
                                    .filter_map(|peer| peer.parse().ok())
                                    .collect();
                            for peer_text in &connected_peer_ids {
                                if let Ok(peer_id) = peer_text.parse::<libp2p::PeerId>()
                                    && !peer_directory.is_trusted(peer_text)
                                {
                                    stale_peers.insert(peer_id);
                                }
                            }
                            for peer_id in &bootstrap_ids {
                                if !peer_directory.is_trusted(&peer_id.to_string()) {
                                    stale_peers.insert(*peer_id);
                                }
                            }
                            let mut removed_connection = false;
                            for peer_id in stale_peers {
                                active_room_peer_ids.remove(&peer_id);
                                pending_explicit_seed_inventory_refreshes.remove(&peer_id);
                                active_room_peer_owners.remove(&peer_id);
                                active_room_announcements.remove(&peer_id);
                                let removed = (BootstrapRouting {
                                    swarm: &mut swarm,
                                    peer_directory: &mut peer_directory,
                                    bootstrap_ids: &mut bootstrap_ids,
                                            dialing_peer_ids: &mut dialing_peer_ids,
                                    bootstrap_addresses: &mut bootstrap_addresses,
                                    relay_addresses: &mut relay_addresses,
                            relay_load_by_peer: &mut relay_load_by_peer,
                            relay_reservation_backoff: &mut relay_reservation_backoff,
                                    relay_reservations: &mut relay_reservations,
                            accepted_relay_reservations: &mut accepted_relay_reservations,
                            active_relay_peer: &mut active_relay_peer,
                            active_relay_address: &mut active_relay_address,
                            relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                }).withdraw_room_peer(peer_id);
                                if removed {
                                    provider_peers_tx.send_modify(|snapshot| {
                                        remove_provider_peer_from_snapshot(snapshot, &peer_id.to_string());
                                    });
                                    connected_peer_ids.remove(&peer_id.to_string());
                                    peer_connection_details.remove(&peer_id.to_string());
                                    removed_connection = true;
                                    for failed_request in pending_requests_for_peer(
                                        peer_id,
                                        &downloads,
                                        &pending_requests,
                                    ) {
                                        retry_provider(
                                            &mut swarm,
                                            &mut downloads,
                                            &mut pending_requests,
                                            failed_request,
                                            &retry_context,
                                            "offline cache peer is not yet verified in the selected Matrix room",
                                        );
                                    }
                                    for (_, found) in pending_discovery_queries.values_mut() {
                                        found.remove(&peer_id);
                                    }
                                }
                            }
                            for id in pending_discovery_queries.keys().copied().collect::<Vec<_>>() {
                                finish_kad_query(&mut swarm, id);
                            }
                            pending_discovery_queries.clear();
                            standalone_discoveries.clear();
                            discovery_outcomes.clear();
                            if removed_connection {
                                let _ = connected_peer_ids_tx.send(connected_peer_ids.clone());
                                let _ = peer_connection_details_tx.send(peer_connection_details.clone());
                                let _ = network_available_tx.send(!connected_peer_ids.is_empty());
                            }
                            if let Err(error) = peer_directory.save().await {
                                warn!(%error, "could not persist offline peer revocations during Matrix attachment");
                            }

                            spawn_matrix_bridges(controller.clone(), command_sender.clone());
                            matrix = Some(controller);
                            if server_mode {
                                publish_pending_providers(&mut swarm, &mut pending_providers, &mut pending_provider_queries, &mut provider_publications, provider_topology_generation);
                            }
                            Ok(())
                        }.await;
                        if let Err(error) = &result {
                            warn!(%error, "could not attach Matrix discovery to the running P2P worker");
                        }
                        let _ = completed.send(result);
                    }
                    Command::AnnouncePeer { completed } => {
                        let result: Result<()> = async {
                            let controller = matrix.as_ref()
                                .context("Matrix is not attached to the P2P worker")?;
                            let kind = network.discovery_kind(&current_announcement_addresses)
                                .context("no current P2P route is available for a peer announcement")?;
                            publish_peer_announcement(
                                controller,
                                &identity,
                                pqc_identity.as_ref(),
                                kind,
                                current_announcement_addresses.clone(),
                                relay_server_enabled,
                                relay_load_tracker.snapshot(relay_server_enabled),
                            ).await?;
                            publication.confirm(&current_announcement_addresses);
                            Ok(())
                        }.await;
                        if let Err(error) = &result {
                            warn!(%error, "could not refresh the signed peer announcement after an invitation");
                        }
                        let _ = completed.send(result);
                    }
                    Command::Shutdown { completed } => {
                        info!(
                            local_peer_id = %swarm.local_peer_id(),
                            published_discovery = publication.has_sent(),
                            matrix_attached = matrix.is_some(),
                            "DHT worker received an explicit application shutdown command"
                        );
                        if publication.has_sent()
                            && let Err(error) = publish_peer_announcement_if_online(
     matrix.as_ref(),
     &identity,
            pqc_identity.as_ref(),
     "withdraw",
     Vec::new(),
     relay_server_enabled,
     None,
 ).await
                        {
                            warn!(%error, "could not publish signed peer withdrawal");
                        }
                        connected_peer_ids.clear();
                        peer_connection_routes.clear();
                        peer_connection_details.clear();
                        clear_network_watch_state(
                            &network_available_tx,
                            &connected_peer_ids_tx,
                            &peer_connection_details_tx,
                            &peer_health_tx,
                            &bootstrap_address_tx,
                        );
                        shutdown_ack = Some(completed);
                        break;
                    }
                }
            }
            event = swarm.select_next_some() => {
                match event {
                    libp2p::swarm::SwarmEvent::Dialing { peer_id: Some(peer_id), connection_id } => {
                        // Autonomous and application dials share the same
                        // connection-ID registry maintained by route_policy.
                        if swarm.behaviour().route_policy.pending.contains_key(&connection_id) {
                            dialing_peer_ids.insert(peer_id);
                        }
                    }
                    libp2p::swarm::SwarmEvent::ConnectionEstablished {
                        peer_id,
                        connection_id,
                        endpoint,
                        established_in,
                        ..
                    } => {
                        #[cfg(feature = "swarm-stress")]
                        if let Some(allowed_addresses) = stress_forced_peer_dial_addresses.get(&peer_id)
                            && !stress_forced_route_allows_connection(
                                endpoint.is_relayed(),
                                match &endpoint {
                                    libp2p::core::ConnectedPoint::Listener { local_addr, .. }
                                        if !is_relay_circuit_address(endpoint.get_remote_address()) => local_addr,
                                    _ => endpoint.get_remote_address(),
                                },
                                Some(allowed_addresses.as_slice()),
                            )
                        {
                            let rejected = stress_rejected_connection_endpoints.entry(peer_id).or_default();
                            *rejected = rejected.saturating_add(1);
                            if !swarm.behaviour().route_policy.pending_for(&peer_id) {
                                dialing_peer_ids.remove(&peer_id);
                            }
                            intentionally_closed_routes.insert(connection_id);
                            warn!(
                                %peer_id,
                                ?connection_id,
                                relayed = endpoint.is_relayed(),
                                remote_address = %endpoint.get_remote_address(),
                                rejected_connection_endpoints = *rejected,
                                "closed connection established outside the forced stress relay route; it may have been dialing before the pin was installed"
                            );
                            // Close only this connection. The peer may already have a
                            // valid relay circuit, which must not be torn down with a
                            // stale direct connection.
                            let _ = swarm.close_connection(connection_id);
                            continue;
                        }
                        if !swarm.behaviour().route_policy.pending_for(&peer_id) {
                            dialing_peer_ids.remove(&peer_id);
                        }
                        // Any successful connection completes an outstanding
                        // relay fallback attempt, whether the connection arrived
                        // through a circuit or another concurrently completed path.
                        relay_fallback_pending.remove(&peer_id);
                        let peer_text = peer_id.to_string();
                        let relay_server_candidate = peer_directory.supports_capability(&peer_text, "relay")
                            || peer_directory.is_explicit_bootstrap(&peer_text);
                        if relay_only()
                            && !endpoint.is_relayed()
                            && !relay_server_candidate
                        {
                            info!(%peer_id, ?connection_id, "closing direct peer connection because production relay-only mode is enabled");
                            intentionally_closed_routes.insert(connection_id);
                            swarm.behaviour_mut().route_policy.required.insert(peer_id);
                            let _ = swarm.close_connection(connection_id);
                            continue;
                        }
                        if endpoint.is_relayed()
                            && let Some(relay_peer_id) =
                                relay_peer_from_multiaddr(endpoint.get_remote_address())
                        {
                            relay_by_connection.insert((peer_id, connection_id), relay_peer_id);
                        }
                        // Inbound-first peers with an admitted directory record are
                        // bootstrap candidates too, not just peers we dialed ourselves.
                        let connected_room_peers = swarm.connected_peers()
                            .filter(|peer| active_room_peer_ids.contains(peer))
                            .count();
                        if peer_directory.records().any(|record| record.peer_id == peer_id.to_string())
                            && (!inventory_probe_peer_ids.contains(&peer_id)
                                || should_keep_inventory_probe_connection(matrix.is_some(), connected_room_peers))
                            && !bootstrap_ids.contains(&peer_id)
                        {
                            bootstrap_ids.push(peer_id);
                        }
                        if !peer_is_allowed_in_active_overlay(
                            &peer_id,
                            matrix.is_some(),
                            &active_room_peer_ids,
                            &peer_directory,
                        ) {
                            // After Matrix is attached, room membership and signed
                            // announcements are the allow-list for the libp2p overlay.
                            // This also rejects dials that finish after a withdrawal.
                            let blocked = peer_directory.is_blocked(&peer_id.to_string());
                            let room_member = active_room_peer_ids.contains(&peer_id);
                            let trusted = peer_directory.is_trusted(&peer_id.to_string());
                            let reason = if blocked {
                                "locally blocked"
                            } else if matrix.is_some() && !room_member && !trusted {
                                "not announced in the active Matrix room or explicitly trusted"
                            } else {
                                "not admitted by the active P2P policy"
                            };
                            let _ = download_updates.send(format!(
                                "Rejected P2P connection from {peer_id}: {reason}."
                            ));
                            tracing::warn!(
                                %peer_id,
                                blocked,
                                room_member,
                                trusted,
                                matrix_attached = matrix.is_some(),
                                "rejected P2P connection by active overlay policy"
                            );
                            let _ = swarm.disconnect_peer_id(peer_id);
                            continue;
                        }
                        // The direct handler now exists and the active overlay
                        // has authorized this peer. Resume any deferred reservation.
                        if !endpoint.is_relayed()
                            && let Some(address) = relay_addresses.get(&peer_id)
                        {
                            request_relay_listener(
                                &mut swarm, peer_id, address, &relay_load_by_peer,
                                &relay_reservation_backoff, &mut relay_reservations,
                                &mut relay_reservation_listeners,
                            );
                        }
                        let policy = &mut swarm.behaviour_mut().route_policy;
                        policy.required.remove(&peer_id);
                        policy.last_priority_attempt.remove(&peer_id);
                        if !connected_peer_ids.contains(&peer_id.to_string()) {
                            provider_topology_generation = provider_topology_generation.saturating_add(1);
                        }
                        let _ = network_available_tx.send(true);
                        connected_peer_ids.insert(peer_id.to_string());
                        peer_health_by_id.entry(peer_id.to_string()).or_default();
                        let _ = peer_health_tx.send(peer_health_by_id.clone());
                        let route_details = (endpoint.is_relayed(), established_in.as_millis() as u64);
                        let routes = peer_connection_routes.entry(peer_id).or_default();
                        routes.insert(connection_id, route_details);
                        let mut remote = match &endpoint {
                            libp2p::core::ConnectedPoint::Listener { local_addr, .. }
                                if endpoint.is_relayed() && !is_relay_circuit_address(endpoint.get_remote_address()) => local_addr.clone(),
                            _ => endpoint.get_remote_address().clone(),
                        };
                        if remote.iter().last() == Some(Protocol::P2p(peer_id)) { remote.pop(); }
                        // An inbound TCP/QUIC source port is ephemeral. Associate
                        // a uniquely matching permitted advertised route when
                        // available, rather than repeatedly penalizing that port.
                        if !endpoint.is_dialer() && !is_relay_circuit_address(&remote) {
                            let quic = remote.iter().any(|p| p == Protocol::QuicV1);
                            if let Some(routes) = bootstrap_addresses.get(&peer_id) {
                                let mut same_transport = routes.iter().filter(|route|
                                    !is_relay_circuit_address(route) && route.iter().any(|p| p == Protocol::QuicV1) == quic);
                                if let Some(route) = same_transport.next() && same_transport.next().is_none() {
                                    remote = route.clone();
                                }
                            }
                        }
                        pending_seed_inventory_requests.endpoints.entry(peer_id).or_default().insert(connection_id, remote);
                        if let Some(preferred) = preferred_connection_details(routes.values().copied()) {
                            peer_connection_details.insert(peer_id.to_string(), preferred);
                        }
                        let _ = peer_connection_details_tx.send(peer_connection_details.clone());
                        peer_directory.mark_connected(&peer_id.to_string(), Some(established_in.as_millis() as u64));
                        peer_directory_dirty = true;
                        let _ = connected_peer_ids_tx.send(connected_peer_ids.clone());
                        if peer_has_current_room_authorization(&peer_id, &active_room_peer_ids, &peer_directory, matrix.is_none()) {
                            let replacement_ready = pending_seed_inventory_requests.replacements.get(&peer_id)
                                .is_some_and(|replacement| replacement.connection == connection_id);
                            if replacement_ready {
                                let replacement = pending_seed_inventory_requests.replacements.remove(&peer_id).expect("checked replacement");
                                pending_seed_inventory_requests.candidates.insert(peer_id, replacement);
                                pending_seed_inventory_requests.advance_generation(peer_id);
                                refreshing_seed_inventory_peers.remove(&peer_id);
                                staged_seed_inventory.remove(&peer_id);
                                pending_seed_inventory_requests.admission.entry(peer_id).or_insert(Instant::now());
                                pending_seed_inventory_requests.cooldown.insert(peer_id, Instant::now() + SEED_INVENTORY_RECOVERY_SCAN_INTERVAL);
                                tracing::info!(%peer_id, %connection_id, "candidate inventory connection established; awaiting protocol validation");
                            }
                            let allow_inventory_request =
                                should_request_room_seed_inventory_after_connection(
                                    swarm.local_peer_id(),
                                    &peer_id,
                                    &mut pending_explicit_seed_inventory_refreshes,
                                );
                            request_room_seed_inventory(
                                &mut swarm,
                                peer_id,
                                &mut pending_seed_inventory_requests,
                                &mut refreshing_seed_inventory_peers,
                                &mut last_seed_inventory_refresh,
                                allow_inventory_request,
                            );
                            if !refreshing_seed_inventory_peers.contains(&peer_id) {
                                request_relay_directory_sync(
                                    &mut swarm, peer_id, &mut pending_relay_directory_requests, &mut last_relay_directory_sync,
                                );
                            }
                        }
                        if bootstrap_ids.contains(&peer_id) {
                            connected_to_bootstrap = true;
                            if can_promote && !server_mode {
                                promote_to_server(&mut swarm);
                                server_mode = true;
                            }
                            publish_pending_providers(&mut swarm, &mut pending_providers, &mut pending_provider_queries, &mut provider_publications, provider_topology_generation);
                            info!(%peer_id, relayed = endpoint.is_relayed(), "connected to a Matrix-discovered bootstrap peer");
                        }
                    }
                    libp2p::swarm::SwarmEvent::OutgoingConnectionError { peer_id: Some(peer_id), connection_id, error, .. } => {
                        if pending_seed_inventory_requests.replacements.get(&peer_id)
                            .is_some_and(|replacement| replacement.connection == connection_id) {
                            if intentional_dial_rejection(&error) {
                                pending_seed_inventory_requests.replacements.remove(&peer_id);
                            } else {
                                pending_seed_inventory_requests.fail_replacement(peer_id, connection_id, Instant::now());
                            }
                            // Existing session remains eligible for a late response;
                            // the next watchdog tick can try a different recovery path.
                            tracing::warn!(%peer_id, %connection_id, "inventory replacement connection failed");
                        }
                        if swarm.behaviour().route_policy.pending_for(&peer_id) {
                            // Failure of an older attempt must not clear another
                            // live connection attempt or the inventory probe.
                            dialing_peer_ids.insert(peer_id);
                            tracing::debug!(%peer_id, %connection_id, %error, "dial failed while another connection attempt remains pending");
                            continue;
                        }
                        dialing_peer_ids.remove(&peer_id);
                        if intentional_dial_rejection(&error) {
                            relay_fallback_pending.remove(&peer_id);
                            if !swarm.is_connected(&peer_id) && inventory_probe_peer_ids.remove(&peer_id) {
                                refreshing_seed_inventory_peers.remove(&peer_id);
                                pending_explicit_seed_inventory_refreshes.insert(peer_id);
                                pending_seed_inventory_requests.admission.entry(peer_id).or_insert(Instant::now());
                            }
                            // Local policy denial is not evidence of remote
                            // unreachability; do not grow directory backoff.
                            tracing::debug!(%peer_id, %connection_id, %error, "intentional dial rejection; preserving reconnect intent");
                            continue;
                        }
                        pending_inventory_probe_disconnects.remove(&peer_id);
                        // Consume the marker before deciding whether to fall back.
                        // If this was the circuit attempt itself, do not recursively
                        // start another circuit dial; let bounded reconnect backoff
                        // retry it after the current attempt has conclusively failed.
                        let failed_relay_fallback = relay_fallback_pending.remove(&peer_id);
                        // A room transition can mark an in-flight probe as
                        // intentionally completed before its dial fails. Consume
                        // that marker here because no ConnectionClosed event follows.
                        completed_inventory_probe_peer_ids.remove(&peer_id);
                        if inventory_probe_peer_ids.remove(&peer_id) && !swarm.is_connected(&peer_id) {
                            refreshing_seed_inventory_peers.remove(&peer_id);
                            pending_seed_inventory_requests.current.retain(|_, (peer, _)| *peer != peer_id);
                            // A transient probe dial failure is not an inventory revocation.
                        }
                        drive_room_seed_inventory_queue(
                            &mut swarm,
                            &active_room_peer_ids,
                            &bootstrap_addresses,
                            &mut RoomSeedInventoryProbeQueue {
                                directory: &peer_directory,
                                allow_cached: matrix.is_none(),
                                allow_nonpreferred: false,
                                queue: &mut queued_seed_inventory_peers,
                                queued: &mut queued_seed_inventory_peer_ids,
                                probing: &mut inventory_probe_peer_ids,
                                dialing: &mut dialing_peer_ids,
                            },
                        );
                        if !swarm.is_connected(&peer_id) {
                            peer_directory.mark_failed(&peer_id.to_string());
                        }
                        peer_directory_dirty = true;
                        // A direct-first dial may fail because of NAT/firewall or
                        // transport reachability even though this peer has a valid
                        // signed circuit route. Start that relay retry immediately
                        // rather than waiting for the periodic reconnect backoff.
                        let relay_routes = bootstrap_addresses.get(&peer_id)
                            .map(|addresses| relay_circuit_transport_addresses(addresses))
                            .unwrap_or_default();
                        if !relay_only()
                            && !swarm.behaviour().route_policy.required.contains(&peer_id)
                            && should_start_immediate_relay_fallback(
                                true,
                                swarm.is_connected(&peer_id),
                                dialing_peer_ids.contains(&peer_id),
                                failed_relay_fallback,
                                peer_is_allowed_in_active_overlay(
                                    &peer_id, matrix.is_some(), &active_room_peer_ids, &peer_directory,
                                ),
                                !relay_routes.is_empty(),
                            )
                        {
                            let retry = libp2p::swarm::dial_opts::DialOpts::peer_id(peer_id)
                                .condition(libp2p::swarm::dial_opts::PeerCondition::Disconnected)
                                .addresses(relay_routes.clone())
                                .build();
                            match swarm.dial(retry) {
                                Ok(_) => {
                                    relay_fallback_pending.insert(peer_id);
                                    swarm.behaviour_mut().route_policy.required.insert(peer_id);
                                    dialing_peer_ids.insert(peer_id);
                                    peer_directory.mark_dialing(&peer_id.to_string(), unix_time());
                                    if !bootstrap_ids.contains(&peer_id) { bootstrap_ids.push(peer_id); }
                                    info!(%peer_id, relay_routes = relay_routes.len(), "direct-first dial failed; immediately retrying signed Circuit Relay v2 routes");
                                }
                                Err(relay_error) => tracing::warn!(
                                    %peer_id,
                                    %relay_error,
                                    relay_routes = relay_routes.len(),
                                    "immediate Circuit Relay v2 fallback dial could not be started"
                                ),
                            }
                        }
                        #[cfg(feature = "swarm-stress")]
                        if let Some(addresses) = stress_forced_peer_dial_addresses.get(&peer_id) {
                            let forced_addresses = addresses.iter()
                                .map(|address| address.clone().with(Protocol::P2p(peer_id)).to_string())
                                .collect::<Vec<_>>();
                            tracing::warn!(
                                %peer_id,
                                ?connection_id,
                                ?error,
                                ?forced_addresses,
                                "outgoing connection failed for a stress-pinned peer route"
                            );
                        } else {
                            tracing::debug!(%peer_id, ?connection_id, %error, "outgoing peer connection failed");
                        }
                        #[cfg(not(feature = "swarm-stress"))]
                        tracing::debug!(%peer_id, ?connection_id, %error, "outgoing peer connection failed");
                    }
                    libp2p::swarm::SwarmEvent::ConnectionClosed {
                        peer_id,
                        connection_id,
                        endpoint,
                        num_established,
                        cause,
                    } => {
                        // libp2p reports None for a successful active close (it
                        // does not identify which side initiated it); Some(cause)
                        // identifies an error. Keep this detail in the Activity log.
                        // A close can arrive before OutboundFailure. Charge only the
                        // affected current pull while its endpoint is still available.
                        if let Some((id, cursor)) = pending_seed_inventory_requests.pull_on_closed_connection(
                            peer_id, connection_id, num_established,
                        )
                            && peer_has_current_room_authorization(&peer_id, &active_room_peer_ids, &peer_directory, matrix.is_none())
                        {
                            let now = Instant::now();
                            let stalls = inventory_stalls.entry(peer_id).or_default();
                            if pending_seed_inventory_requests.count_stall(id, peer_id, stalls) {
                                pending_seed_inventory_requests.record_route_failure(peer_id, connection_id, now);
                            }
                            tracing::warn!(%peer_id, %connection_id, ?id, cursor, ?cause, num_established,
                                consecutive_stalls = *stalls, "inventory connection closed during current pull");
                            if peer_has_remaining_connections(num_established) {
                                // Keep the wire charge until libp2p retires the ID.
                                pending_seed_inventory_requests.current.remove(&id);
                                refreshing_seed_inventory_peers.remove(&peer_id);
                                staged_seed_inventory.remove(&peer_id);
                                last_seed_inventory_refresh.remove(&peer_id);
                                pending_seed_inventory_requests.admission.entry(peer_id).or_insert(now);
                                pending_seed_inventory_requests.cooldown.insert(peer_id, now + inventory_retry_backoff(*stalls));
                            }
                        }
                        if let Some(endpoints) = pending_seed_inventory_requests.endpoints.get_mut(&peer_id) {
                            endpoints.remove(&connection_id);
                            if endpoints.is_empty() { pending_seed_inventory_requests.endpoints.remove(&peer_id); }
                        }
                        relay_by_connection.remove(&(peer_id, connection_id));
                        pending_relay_directory_requests.retain(|_, page| page.peer != peer_id);
                        last_relay_directory_sync.remove(&peer_id);
                        tracing::info!(
                            %peer_id,
                            %connection_id,
                            ?endpoint,
                            num_established,
                            ?cause,
                            "P2P connection closed"
                        );
                        let intentional = intentionally_closed_routes.remove(&connection_id);
                        // Rejected endpoints never entered accepted metadata.
                        // Their close must not alter other accepted routes.
                        if intentional && !peer_connection_routes.get(&peer_id)
                            .is_some_and(|routes| routes.contains_key(&connection_id)) {
                            continue;
                        }
                        let preferred = peer_connection_routes
                            .get_mut(&peer_id)
                            .and_then(|routes| {
                                routes.remove(&connection_id);
                                preferred_connection_details(routes.values().copied())
                            });
                        if let Some(preferred) = preferred {
                            peer_connection_details.insert(peer_id.to_string(), preferred);
                        } else {
                            peer_connection_routes.remove(&peer_id);
                            peer_connection_details.remove(&peer_id.to_string());
                        }
                        let _ = peer_connection_details_tx.send(peer_connection_details.clone());

                        // The event's num_established is authoritative here.
                        // Avoid a stale/advanced Swarm query while several close
                        // events for the same peer are being drained.
                        let still_connected = peer_has_remaining_connections(num_established);
                        ping_failures_by_connection.remove(&(peer_id, connection_id));
                        if inventory_push_incoming.get(&peer_id).is_some_and(|state| state.connection == connection_id) {
                            inventory_push_incoming.remove(&peer_id);
                        }
                        if pending_seed_inventory_requests.healthy_connections.get(&peer_id) == Some(&connection_id) {
                            pending_seed_inventory_requests.healthy_connections.remove(&peer_id);
                        }
                        if pending_seed_inventory_requests.candidates.get(&peer_id).is_some_and(|candidate| candidate.connection == connection_id) {
                            pending_seed_inventory_requests.candidates.remove(&peer_id);
                        }
                        if !still_connected {
                            // Keep the last acknowledged revision so a subsequent
                            // reconnect can push a withdrawal even if no seeds remain.
                            if let Some((_, at)) = inventory_push_last.get_mut(&peer_id) {
                                *at = Instant::now() - INVENTORY_PUSH_INTERVAL;
                            }
                            inventory_push_retry.remove(&peer_id);
                            if refreshing_seed_inventory_peers.contains(&peer_id)
                                && peer_has_current_room_authorization(&peer_id, &active_room_peer_ids, &peer_directory, matrix.is_none()) {
                                pending_explicit_seed_inventory_refreshes.insert(peer_id);
                                pending_seed_inventory_requests.admission.entry(peer_id).or_insert(Instant::now());
                                pending_seed_inventory_requests.cooldown.remove(&peer_id);
                            }
                            staged_seed_inventory.remove(&peer_id);
                            pending_seed_inventory_requests.advance_generation(peer_id);
                            inventory_uploads.retain(|_, owner| *owner != peer_id);
                            pending_seed_inventory_requests.outstanding.retain(|_, (owner, _)| *owner != peer_id);
                            // Any outbound inventory request is bound to a live
                            // connection. Clear its per-peer dedup state when the
                            // final connection closes, not only for short-lived
                            // inventory-probe connections; otherwise a normal
                            // overlay peer can remain marked "refreshing" after
                            // its request stream has been torn down.
                            pending_inventory_probe_disconnects.remove(&peer_id);
                            clear_room_seed_inventory_peer_requests(
                                &peer_id,
                                &mut pending_seed_inventory_requests.current,
                                &mut refreshing_seed_inventory_peers,
                            );
                            pending_seed_inventory_reciprocals.retain(|_, pending_peer| *pending_peer != peer_id);
                            inventory_probe_peer_ids.remove(&peer_id);
                            // Retain the last complete authorized inventory across transport loss.
                            drive_room_seed_inventory_queue(
                                &mut swarm,
                                &active_room_peer_ids,
                                &bootstrap_addresses,
                                &mut RoomSeedInventoryProbeQueue {
                                    directory: &peer_directory,
                                    allow_cached: matrix.is_none(),
                                    allow_nonpreferred: false,
                                    queue: &mut queued_seed_inventory_peers,
                                    queued: &mut queued_seed_inventory_peer_ids,
                                    probing: &mut inventory_probe_peer_ids,
                                    dialing: &mut dialing_peer_ids,
                                },
                            );
                            // Fail active downloads over immediately when the last
                            // connection to a provider disappears. Do not wait for
                            // request-response timeouts: release its in-flight chunks
                            // now so another discovered provider can fetch them.
                            for failed_request in pending_requests_for_peer(
                                peer_id,
                                &downloads,
                                &pending_requests,
                            ) {
                                retry_provider(
                                    &mut swarm,
                                    &mut downloads,
                                    &mut pending_requests,
                                    failed_request,
                                    &retry_context,
                                    "provider disconnected",
                                );
                            }
                            peer_health_by_id.remove(&peer_id.to_string());
                            let _ = peer_health_tx.send(peer_health_by_id.clone());
                            // A final transport close is not a trust revocation.
                            // Keep the candidate for the retry loop; dialing state is
                            // cleared only by ConnectionEstablished/OutgoingConnectionError.
                            if connected_peer_ids.remove(&peer_id.to_string()) {
                                provider_topology_generation = provider_topology_generation.saturating_add(1);
                            }
                            if !completed_inventory_probe_peer_ids.remove(&peer_id) && !intentional {
                                peer_directory.mark_failed(&peer_id.to_string());
                                peer_directory_dirty = true;
                            }
                            // A live direct session can fail after initial setup (for
                            // example, a NAT mapping expires). Try the stored signed
                            // circuit route immediately instead of waiting for backoff.
                            let recovering = inventory_stalls.get(&peer_id).copied().unwrap_or(0) >= 2
                                && pending_explicit_seed_inventory_refreshes.contains(&peer_id);
                            let (retry_routes, remains_authorized) = if recovering {
                                let allowed = peer_has_current_room_authorization(&peer_id, &active_room_peer_ids,
                                    &peer_directory, matrix.is_none());
                                let routes = inventory_recovery_routes(
                                    peer_id, active_room_announcements.get(&peer_id),
                                    bootstrap_addresses.get(&peer_id).map(Vec::as_slice).unwrap_or_default(),
                                    endpoint.get_remote_address(), relay_only(),
                                );
                                (routes, allowed)
                            } else {
                                (bootstrap_addresses.get(&peer_id)
                                    .map(|addresses| relay_circuit_transport_addresses(addresses)).unwrap_or_default(),
                                 peer_is_allowed_in_active_overlay(&peer_id, matrix.is_some(), &active_room_peer_ids, &peer_directory))
                            };
                            let has_circuit = bootstrap_addresses.get(&peer_id)
                                .is_some_and(|routes| routes.iter().any(is_relay_circuit_address));
                            let policy = &mut swarm.behaviour_mut().route_policy;
                            let may_initiate = policy.pins.get(&peer_id).is_none_or(|pin| !pin.is_empty());
                            if remains_authorized && has_circuit && may_initiate
                                && (!endpoint.is_relayed() || policy.strict(&peer_id, relay_only()) || recovering) {
                                policy.required.insert(peer_id);
                            }
                            // A forced/required route is serviced by the priority
                            // scheduler with its independent per-route backoff.
                            if !policy.pins.contains_key(&peer_id) && should_start_immediate_relay_fallback(
                                recovering || !endpoint.is_relayed(),
                                swarm.is_connected(&peer_id),
                                dialing_peer_ids.contains(&peer_id),
                                relay_fallback_pending.contains(&peer_id),
                                remains_authorized,
                                !retry_routes.is_empty(),
                            ) {
                                let retry = libp2p::swarm::dial_opts::DialOpts::peer_id(peer_id)
                                    .condition(libp2p::swarm::dial_opts::PeerCondition::Disconnected)
                                    .addresses(retry_routes.clone())
                                    .build();
                                match swarm.dial(retry) {
                                    Ok(_) => {
                                        relay_fallback_pending.insert(peer_id);
                                        dialing_peer_ids.insert(peer_id);
                                        peer_directory.mark_dialing(&peer_id.to_string(), unix_time());
                                        if !bootstrap_ids.contains(&peer_id) { bootstrap_ids.push(peer_id); }
                                        info!(%peer_id, retry_routes = retry_routes.len(), "redialing signed routes after final session close");
                                    }
                                    Err(error) => tracing::warn!(%peer_id, %error, "immediate relay fallback after direct session loss could not be started"),
                                }
                            }
                            let _ = connected_peer_ids_tx.send(connected_peer_ids.clone());
                            connected_to_bootstrap = bootstrap_ids.iter().any(|known| swarm.is_connected(known));
                            if connected_to_bootstrap {
                                }
                        }
                        let _ = network_available_tx.send(!connected_peer_ids.is_empty());
                    }
                    libp2p::swarm::SwarmEvent::NewListenAddr { address, .. } => {
                        // In a loopback-only worker all participants can reach
                        // the bound direct listener. Publish it immediately so
                        // the relay cannot answer the first HOP request with an
                        // empty address list while Identify is still in flight.
                        // Never infer public reachability for production binds.
                        if loopback_only && relay_server_enabled && !is_relay_circuit_address(&address) {
                            swarm.add_external_address(address.clone());
                        }
                        info!(%address, "DHT transport is listening");
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Ping(event)) => {
                        let peer_id = event.peer;
                        let connection_id = event.connection;
                        if !swarm.is_connected(&peer_id)
                            || !peer_is_allowed_in_active_overlay(
                                &peer_id, matrix.is_some(), &active_room_peer_ids, &peer_directory,
                            )
                        {
                            continue;
                        }
                        let health = peer_health_by_id.entry(peer_id.to_string()).or_default();
                        match event.result {
                            Ok(rtt) => {
                                ping_failures_by_connection.remove(&(peer_id, connection_id));
                                record_ping_success(health, rtt);
                                tracing::debug!(%peer_id, ?connection_id, ?rtt, "P2P libp2p ping succeeded");
                            }
                            Err(ping::Failure::Unsupported) => {
                                ping_failures_by_connection.remove(&(peer_id, connection_id));
                                record_ping_unsupported(health);
                                tracing::info!(%peer_id, ?connection_id, "peer does not support libp2p ping; retaining connection");
                            }
                            Err(error) => {
                                let failures = ping_failures_by_connection.entry((peer_id, connection_id)).or_default();
                                let close = next_ping_failure_count(failures);
                                health.status = PeerHealthStatus::Degraded;
                                health.consecutive_failures = *failures;
                                tracing::warn!(%peer_id, ?connection_id, consecutive_failures = *failures, %error, "P2P health check failed");
                                if should_close_peer_connection_after_ping_failures(
                                    close,
                                    active_room_peer_ids.contains(&peer_id),
                                ) {
                                    tracing::warn!(%peer_id, ?connection_id, "closing unresponsive non-room P2P connection after consecutive health-check failures");
                                    let _ = swarm.close_connection(connection_id);
                                } else if close {
                                    tracing::info!(
                                        %peer_id,
                                        ?connection_id,
                                        "retaining authorized room-peer connection after consecutive ping failures; protocol and transport outcomes remain authoritative"
                                    );
                                }
                            }
                        }
                        let _ = peer_health_tx.send(peer_health_by_id.clone());
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Identify(event)) => {
                        if let identify::Event::Received { peer_id, connection_id, info, .. } = *event {
                            info!(
                                %peer_id,
                                %connection_id,
                                agent_version = %info.agent_version,
                                protocol_version = %info.protocol_version,
                                protocols = ?info.protocols,
                                "identified remote P2P peer"
                            );
                            let peer_id_text = peer_id.to_string();
                            let identify_supports_relay = identify_protocols_support_relay(&info.protocols);
                            // Identify reports protocol availability, not whether this peer
                            // has opted into serving relay reservations. The signed room
                            // announcement is authoritative; explicit operator bootstraps
                            // remain eligible without a room capability.
                            let remote_supports_relay = identified_peer_is_relay_candidate(
                                &info.protocols,
                                peer_directory.supports_capability(&peer_id_text, "relay"),
                                peer_directory.is_explicit_bootstrap(&peer_id_text),
                            );
                            if identify_supports_relay && !remote_supports_relay {
                                tracing::debug!(
                                    %peer_id,
                                    "peer supports Relay HOP but has not advertised relay service; keeping it as a direct P2P peer only"
                                );
                            }
                            if peer_is_allowed_in_active_overlay(
                                &peer_id, matrix.is_some(), &active_room_peer_ids, &peer_directory,
                            ) {
                                let mut learned_addresses = 0usize;
                                // Direct addresses for a confirmed HOP peer are
                                // retained only as relay-control endpoints in strict
                                // mode; circuit addresses remain normal peer routes.
                                let mut identified_relay_base: Option<Multiaddr> = None;
                                for mut address in info.listen_addrs {
                                    if let Some(Protocol::P2p(address_peer)) = address.iter().last() {
                                        if address_peer != peer_id { continue; }
                                        let _ = address.pop();
                                    }
                                    #[cfg(feature = "swarm-stress")]
                                    if !stress_forced_route_allows_address(
                                        &address,
                                        stress_forced_peer_dial_addresses.get(&peer_id).map(Vec::as_slice),
                                    ) {
                                        let rejected = stress_rejected_identify_addresses.entry(peer_id).or_default();
                                        *rejected = rejected.saturating_add(1);
                                        tracing::info!(
                                            %peer_id,
                                            %address,
                                            rejected_identify_addresses = *rejected,
                                            "ignored Identify listen address outside the stress-pinned route set"
                                        );
                                        continue;
                                    }
                                    if address.iter().next().is_none()
                                        || matches!(address.iter().next(), Some(Protocol::Ip4(ip)) if ip.is_unspecified())
                                        || matches!(address.iter().next(), Some(Protocol::Ip6(ip)) if ip.is_unspecified())
                                    {
                                        continue;
                                    }
                                    let is_circuit = is_relay_circuit_address(&address);
                                    if !is_circuit && remote_supports_relay && identified_relay_base.is_none() {
                                        identified_relay_base = Some(address.clone());
                                    }
                                    if relay_only() && !is_circuit {
                                        continue;
                                    }
                                    let addresses = bootstrap_addresses.entry(peer_id).or_default();
                                    if !addresses.contains(&address) {
                                        addresses.push(address.clone());
                                        learned_addresses += 1;
                                    }
                                    // Kademlia's add_address inserts inbound-first peers and
                                    // automatically starts bootstrap for newly inserted peers.
                                    let _ = swarm.behaviour_mut().kademlia.add_address(&peer_id, address);
                                }
                                if learned_addresses > 0 {
                                    info!(%peer_id, learned_addresses,
                                        "learned remote listen addresses for Kademlia routing");
                                }
                                // A direct address alone does not make a peer a
                                // Circuit Relay v2 server. Confirm the HOP protocol
                                // through Identify before enrolling it as an upstream
                                // relay in the offline cached topology.
                                if remote_supports_relay {
                                    if let Some(relay_address) = identified_relay_address(
                                        relay_addresses.get(&peer_id),
                                        identified_relay_base,
                                        bootstrap_addresses.get(&peer_id)
                                            .and_then(|addresses| addresses.iter().find(|address| !is_relay_circuit_address(address)))
                                            .cloned(),
                                        peer_id,
                                        relay_reservations.contains(&peer_id),
                                    ) {
                                        let changed = relay_addresses
                                            .insert(peer_id, relay_address.clone())
                                            .is_some_and(|previous| previous != relay_address);
                                        if changed {
                                            clear_relay_reservations_for_peer(
                                                &mut swarm,
                                                &mut relay_reservation_listeners,
                                                &mut relay_reservations,
                                                &mut accepted_relay_reservations,
                                                &mut active_relay_peer,
                                                &mut active_relay_address,
                                                peer_id,
                                            );
                                        }
                                        request_relay_listener(
                                            &mut swarm, peer_id, &relay_address, &relay_load_by_peer,
                                            &relay_reservation_backoff, &mut relay_reservations,
                                            &mut relay_reservation_listeners,
                                        );
                                    }
                                } else if relay_addresses.remove(&peer_id).is_some() {
                                    relay_load_by_peer.remove(&peer_id);
                                    clear_relay_reservations_for_peer(
                                        &mut swarm,
                                        &mut relay_reservation_listeners,
                                        &mut relay_reservations,
                                        &mut accepted_relay_reservations,
                                        &mut active_relay_peer,
                                        &mut active_relay_address,
                                        peer_id,
                                    );
                                    info!(%peer_id, "Identify did not advertise Circuit Relay v2 HOP support; removed it from upstream relay candidates");
                                }
                                if relay_only() && !remote_supports_relay {
                                    let direct_connections = peer_connection_routes.get(&peer_id)
                                        .map(|routes| routes.iter()
                                            .filter_map(|(connection_id, (relayed, _))| (!*relayed).then_some(*connection_id))
                                            .collect::<Vec<_>>())
                                        .unwrap_or_default();
                                    for connection_id in direct_connections {
                                        info!(%peer_id, ?connection_id, "closing identified non-relay direct connection under relay-only policy");
                                        let _ = swarm.close_connection(connection_id);
                                    }
                                }
                            }
                            // Identify observations are candidates. AutoNAT, not an IP lookup
                            // service, decides whether they are externally reachable.
                            swarm.behaviour_mut().autonat.probe_address(info.observed_addr.clone());
                            swarm.add_external_address(info.observed_addr);
                        } else {
                            tracing::debug!(?event, "Identify event");
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Autonat(
                        autonat::Event::StatusChanged { new, .. },
                    )) => {
                        match new {
                            autonat::NatStatus::Public(address) => {
                                nat_is_public = true;
                                direct_candidates.clear();
                                swarm.add_external_address(address.clone());
                                if can_promote && !server_mode {
                                    promote_to_server(&mut swarm);
                                    server_mode = true;
                                }

                                let mut advertised = address;
                                if advertised.iter().last()
                                    != Some(Protocol::P2p(*swarm.local_peer_id()))
                                {
                                    advertised.push(Protocol::P2p(*swarm.local_peer_id()));
                                }
                                let advertised_direct = advertised.to_string();
                                current_announcement_addresses = vec![advertised_direct.clone()];
                                last_public_direct_address = Some((
                                    advertised_direct,
                                    u64::MAX,
                                ));
                                match publish_peer_announcement_if_online(
     matrix.as_ref(),
     &identity,
            pqc_identity.as_ref(),
     "announce",
     current_announcement_addresses.clone(),
     relay_server_enabled,
     relay_load_tracker.snapshot(relay_server_enabled),
 ).await {
                                    Ok(()) => {
                                        public_address_announced = true;
                                        candidate_address_announced = false;
                                        if matrix.is_some() {
                                            publication.confirm(&current_announcement_addresses);
                                        }
                                        let _ = bootstrap_address_tx.send(Some(advertised.to_string()));
                                        info!(%advertised, "published AutoNAT-verified direct address");
                                    }
                                    Err(error) => warn!(%error, "could not publish AutoNAT-verified direct address"),
                                }
                                publish_pending_providers(&mut swarm, &mut pending_providers, &mut pending_provider_queries, &mut provider_publications, provider_topology_generation);
                            }
                            autonat::NatStatus::Private => {
                                nat_is_public = false;
                                if public_address_announced || candidate_address_announced
                                    || !direct_candidates.is_empty()
                                    || last_public_direct_address.as_ref().is_some_and(|(_, expiry)| *expiry == u64::MAX)
                                {
                                    direct_candidates.clear();
                                    public_address_announced = false;
                                    candidate_address_announced = false;
                                    if let Some((_, expires_at)) = last_public_direct_address.as_mut() {
                                        *expires_at = unix_time()
                                            .saturating_add(DIRECT_ROUTE_FALLBACK_GRACE_SECS);
                                    }
                                    match refresh_relay_topology(
                                        RelayTopologyContext {
                                            accepted: &accepted_relay_reservations,
                                            relay_addresses: &relay_addresses,
                                            peer_health: &peer_health_by_id,
                                            relay_load_by_peer: &relay_load_by_peer,
                                            relay_throughput_by_peer: &relay_throughput_by_peer,
                                            now: unix_time(),
                                            relay_load: relay_load_tracker.snapshot(relay_server_enabled),
                                            local_peer_id: *swarm.local_peer_id(),
                                            max_announced_relays: relay_announcement_limit(),
                                            nat_is_public: false,
                                            matrix: matrix.as_ref(),
                                            identity: &identity,
                                            pqc_identity: pqc_identity.as_ref(),
                                            relay_server_enabled,
                                        },
                                        RelayTopologyState {
                                            current_announcement_addresses: &mut current_announcement_addresses,
                                            network, direct_candidates: &direct_candidates,
                                            last_public_direct_address: last_public_direct_address.as_ref(),
                                            active_relay_peer: &mut active_relay_peer,
                                            active_relay_address: &mut active_relay_address,
                                            bootstrap_address_tx: &bootstrap_address_tx,
                                            publication: &mut publication,
                                        },
                                    ).await {
                                        Ok(_) => {
                                            if let Some(relayed) = active_relay_address.as_ref() {
                                                info!(
                                                    %relayed,
                                                    routes = current_announcement_addresses.len(),
                                                    "AutoNAT classified this peer as private; published the distributed relay route set"
                                                );
                                            } else {
                                                info!(
                                                    peer_id = %swarm.local_peer_id(),
                                                    "AutoNAT classified this peer as private; no accepted relay route"
                                                );
                                            }
                                        }
                                        Err(error) => warn!(
                                            %error,
                                            "could not publish distributed relay routes after AutoNAT classified this peer as private"
                                        ),
                                    }
                                }
                            }
                            autonat::NatStatus::Unknown => {}
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::RelayClient(
                        relay::client::Event::ReservationReqAccepted { relay_peer_id, .. },
                    )) => {
                        if !relay_addresses.contains_key(&relay_peer_id) {
                            // A room withdrawal or signed capability change may
                            // race an already queued reservation event. Do not
                            // resurrect a relay route whose admission was revoked.
                            clear_relay_reservations_for_peer(
                                &mut swarm,
                                &mut relay_reservation_listeners,
                                &mut relay_reservations,
                                &mut accepted_relay_reservations,
                                &mut active_relay_peer,
                                &mut active_relay_address,
                                relay_peer_id,
                            );
                            warn!(%relay_peer_id, "ignored stale Circuit Relay v2 reservation acceptance after relay eligibility was revoked");
                        } else {
                            relay_reservations.insert(relay_peer_id);
                            accepted_relay_reservations.insert(relay_peer_id);
                            #[cfg(feature = "swarm-stress")]
                            accepted_relay_reservation_at.insert(relay_peer_id, Instant::now());
                            relay_reservation_backoff.remove(&relay_peer_id);
                            info!(%relay_peer_id, "Circuit Relay v2 reservation accepted");

                            if let Err(error) = refresh_relay_topology(
                                RelayTopologyContext {
                                    accepted: &accepted_relay_reservations,
                                    relay_addresses: &relay_addresses,
                                    peer_health: &peer_health_by_id,
                                            relay_load_by_peer: &relay_load_by_peer,
                                            relay_throughput_by_peer: &relay_throughput_by_peer,
                                            now: unix_time(),
                                            relay_load: relay_load_tracker.snapshot(relay_server_enabled),
                                    local_peer_id: *swarm.local_peer_id(),
                                    max_announced_relays: relay_announcement_limit(),
                                    nat_is_public,
                                    matrix: matrix.as_ref(),
                                    identity: &identity,
                                    pqc_identity: pqc_identity.as_ref(),
                                    relay_server_enabled,
                                },
                                RelayTopologyState {
                                    current_announcement_addresses: &mut current_announcement_addresses,
                                    network, direct_candidates: &direct_candidates,
                                    last_public_direct_address: last_public_direct_address.as_ref(),
                                    active_relay_peer: &mut active_relay_peer,
                                    active_relay_address: &mut active_relay_address,
                                    bootstrap_address_tx: &bootstrap_address_tx,
                                    publication: &mut publication,
                                },
                            ).await {
                                warn!(%error, %relay_peer_id, "could not publish accepted distributed relay routes");
                            }

                            if can_promote && !server_mode {
                                promote_to_server(&mut swarm);
                                server_mode = true;
                            }
                            publish_pending_providers(&mut swarm, &mut pending_providers, &mut pending_provider_queries, &mut provider_publications, provider_topology_generation);
                        }
                    }
                    libp2p::swarm::SwarmEvent::ExpiredListenAddr { listener_id, address } => {
                        if loopback_only && !is_relay_circuit_address(&address) {
                            swarm.remove_external_address(&address);
                        }
                        if let Some(relay_peer_id) = relay_reservation_listeners.remove(&listener_id) {
                            relay_reservations.remove(&relay_peer_id);
                            accepted_relay_reservations.remove(&relay_peer_id);
                            warn!(%relay_peer_id, %address, "Circuit Relay v2 reservation expired; recovery scheduled");
                            if let Err(error) = refresh_relay_topology(
                                RelayTopologyContext {
                                    accepted: &accepted_relay_reservations,
                                    relay_addresses: &relay_addresses,
                                    peer_health: &peer_health_by_id,
                                            relay_load_by_peer: &relay_load_by_peer,
                                            relay_throughput_by_peer: &relay_throughput_by_peer,
                                            now: unix_time(),
                                            relay_load: relay_load_tracker.snapshot(relay_server_enabled),
                                    local_peer_id: *swarm.local_peer_id(),
                                    max_announced_relays: relay_announcement_limit(),
                                    nat_is_public,
                                    matrix: matrix.as_ref(),
                                    identity: &identity,
                                    pqc_identity: pqc_identity.as_ref(),
                                    relay_server_enabled,
                                },
                                RelayTopologyState {
                                    current_announcement_addresses: &mut current_announcement_addresses,
                                    network, direct_candidates: &direct_candidates,
                                    last_public_direct_address: last_public_direct_address.as_ref(),
                                    active_relay_peer: &mut active_relay_peer,
                                    active_relay_address: &mut active_relay_address,
                                    bootstrap_address_tx: &bootstrap_address_tx,
                                    publication: &mut publication,
                                },
                            ).await {
                                warn!(%error, %relay_peer_id, "could not publish distributed relay routes after reservation expiry");
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::ListenerClosed { listener_id, addresses, reason } => {
                        if loopback_only {
                            for address in &addresses {
                                if !is_relay_circuit_address(address) {
                                    swarm.remove_external_address(address);
                                }
                            }
                        }
                        if let Some(relay_peer_id) = relay_reservation_listeners.remove(&listener_id) {
                            relay_reservations.remove(&relay_peer_id);
                            accepted_relay_reservations.remove(&relay_peer_id);
                            let retry_after_secs = record_relay_reservation_failure(
                                &mut relay_reservation_backoff,
                                relay_peer_id,
                                unix_time(),
                            );
                            #[cfg(feature = "swarm-stress")]
                            if let Some(retry) = relay_reservation_backoff.get_mut(&relay_peer_id) {
                                retry.last_failure = Some(format!("{reason:?}").chars().take(2048).collect());
                            }
                            warn!(
                                %relay_peer_id,
                                ?reason,
                                ?addresses,
                                retry_after_secs,
                                "Circuit Relay v2 reservation failed; backing off this relay while alternatives remain eligible"
                            );
                            if let Err(error) = refresh_relay_topology(
                                RelayTopologyContext {
                                    accepted: &accepted_relay_reservations,
                                    relay_addresses: &relay_addresses,
                                    peer_health: &peer_health_by_id,
                                            relay_load_by_peer: &relay_load_by_peer,
                                            relay_throughput_by_peer: &relay_throughput_by_peer,
                                            now: unix_time(),
                                            relay_load: relay_load_tracker.snapshot(relay_server_enabled),
                                    local_peer_id: *swarm.local_peer_id(),
                                    max_announced_relays: relay_announcement_limit(),
                                    nat_is_public,
                                    matrix: matrix.as_ref(),
                                    identity: &identity,
                                    pqc_identity: pqc_identity.as_ref(),
                                    relay_server_enabled,
                                },
                                RelayTopologyState {
                                    current_announcement_addresses: &mut current_announcement_addresses,
                                    network, direct_candidates: &direct_candidates,
                                    last_public_direct_address: last_public_direct_address.as_ref(),
                                    active_relay_peer: &mut active_relay_peer,
                                    active_relay_address: &mut active_relay_address,
                                    bootstrap_address_tx: &bootstrap_address_tx,
                                    publication: &mut publication,
                                },
                            ).await {
                                warn!(%error, %relay_peer_id, "could not publish distributed relay routes after listener close");
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Dcutr(event)) => {
                        match event.result {
                            Ok(connection_id) => info!(peer = %event.remote_peer_id, ?connection_id, "DCUtR established a direct connection"),
                            Err(error) => info!(peer = %event.remote_peer_id, %error, "DCUtR could not punch through; relay connection remains available"),
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::RelayServer(event)) => {
                        #[allow(deprecated)]
                        match &event {
                            relay::Event::ReservationReqAccepted { src_peer_id, renewed } => {
                                info!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    renewed,
                                    "Circuit Relay v2 server accepted a reservation"
                                );
                            }
                            relay::Event::ReservationReqDenied { src_peer_id, status } => {
                                if !relay_server_enabled {
                                    tracing::debug!(
                                        relay_peer_id = %swarm.local_peer_id(),
                                        source_peer_id = %src_peer_id,
                                        ?status,
                                        "incoming Circuit Relay v2 reservation rejected while relay serving is disabled"
                                    );
                                } else {
                                    let settings = &crate::config::current().relay;
                                    warn!(
                                        relay_peer_id = %swarm.local_peer_id(),
                                        source_peer_id = %src_peer_id,
                                        ?status,
                                        relay_serving_enabled = true,
                                        observed_active_reservations = relay_load_tracker.reservations.len(),
                                        max_reservations = settings.max_reservations,
                                        max_reservations_per_peer = settings.max_reservations_per_peer,
                                        reservations_per_minute = settings.reservations_per_minute,
                                        "incoming Circuit Relay v2 reservation denied; check global capacity, per-peer capacity, and reservation rate limits"
                                    );
                                }
                            }
                            relay::Event::ReservationReqAcceptFailed { src_peer_id, error } => {
                                warn!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    ?error,
                                    "Circuit Relay v2 server failed to accept a reservation"
                                );
                            }
                            relay::Event::ReservationReqDenyFailed { src_peer_id, error } => {
                                warn!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    ?error,
                                    "Circuit Relay v2 server failed to deny a reservation"
                                );
                            }
                            relay::Event::ReservationClosed { src_peer_id } => {
                                info!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    "Circuit Relay v2 server closed a reservation"
                                );
                            }
                            relay::Event::ReservationTimedOut { src_peer_id } => {
                                warn!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    "Circuit Relay v2 server reservation timed out"
                                );
                            }
                            relay::Event::CircuitReqDenied { src_peer_id, dst_peer_id, status } => {
                                warn!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    destination_peer_id = %dst_peer_id,
                                    ?status,
                                    "Circuit Relay v2 server denied a circuit request"
                                );
                            }
                            relay::Event::CircuitReqDenyFailed { src_peer_id, dst_peer_id, error } => {
                                warn!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    destination_peer_id = %dst_peer_id,
                                    ?error,
                                    "Circuit Relay v2 server failed to deny a circuit request"
                                );
                            }
                            relay::Event::CircuitReqAccepted { src_peer_id, dst_peer_id } => {
                                info!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    destination_peer_id = %dst_peer_id,
                                    "Circuit Relay v2 server accepted a circuit request"
                                );
                            }
                            relay::Event::CircuitReqOutboundConnectFailed { src_peer_id, dst_peer_id, error } => {
                                warn!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    destination_peer_id = %dst_peer_id,
                                    ?error,
                                    "Circuit Relay v2 server could not connect outbound to the destination"
                                );
                            }
                            relay::Event::CircuitReqAcceptFailed { src_peer_id, dst_peer_id, error } => {
                                warn!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    destination_peer_id = %dst_peer_id,
                                    ?error,
                                    "Circuit Relay v2 server failed to accept a circuit request"
                                );
                            }
                            relay::Event::CircuitClosed { src_peer_id, dst_peer_id, error } => {
                                info!(
                                    relay_peer_id = %swarm.local_peer_id(),
                                    source_peer_id = %src_peer_id,
                                    destination_peer_id = %dst_peer_id,
                                    ?error,
                                    "Circuit Relay v2 server closed a circuit"
                                );
                            }
                        }
                        if relay_load_tracker.apply_event(event) {
                            #[cfg(feature = "swarm-stress")]
                            {
                                let circuits = relay_load_tracker.circuits.values()
                                    .copied().fold(0_u32, u32::saturating_add) as usize;
                                let _ = relay_server_reservations_tx.send(relay_load_tracker.reservations.len());
                                let _ = relay_server_circuits_tx.send(circuits);
                            }
                            tracing::debug!(
                                reservations = relay_load_tracker.reservations.len(),
                                circuits = relay_load_tracker.circuits.values()
                                    .copied().fold(0_u32, u32::saturating_add),
                                "updated observed Circuit Relay v2 capacity counters"
                            );
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::SeedInventory(
                        request_response::Event::ResponseSent { peer, request_id, connection_id }
                    )) => {
                        extend_room_seed_inventory_probe_disconnect(
                            &mut pending_inventory_probe_disconnects,
                            &peer,
                            Instant::now(),
                        );
                        if pending_seed_inventory_reciprocals.remove(&request_id) == Some(peer)
                            && peer_has_current_room_authorization(
                                &peer,
                                &active_room_peer_ids,
                                &peer_directory,
                                matrix.is_none(),
                            )
                        {
                            tracing::debug!(%peer, ?request_id, "starting reciprocal room seed inventory request after the inbound response was flushed");
                            request_room_seed_inventory(
                                &mut swarm,
                                peer,
                                &mut pending_seed_inventory_requests,
                                &mut refreshing_seed_inventory_peers,
                                &mut last_seed_inventory_refresh,
                                true,
                            );
                        }
                        #[cfg(feature = "swarm-stress")]
                        {
                            let counters = stress_seed_inventory_peer_counters.entry(peer).or_default();
                            counters.responses_sent = counters.responses_sent.saturating_add(1);
                        }
                        tracing::debug!(%peer, %connection_id, ?request_id, "flushed inventory response locally; remote receipt unconfirmed");
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::SeedInventory(
                        request_response::Event::InboundFailure { peer, request_id, error, connection_id }
                    )) => {
                        pending_seed_inventory_reciprocals.remove(&request_id);
                        #[cfg(feature = "swarm-stress")]
                        {
                            let counters = stress_seed_inventory_peer_counters.entry(peer).or_default();
                            counters.inbound_failures = counters.inbound_failures.saturating_add(1);
                            counters.last_failure = Some(format!("inbound seed-inventory stream failed: {error}"));
                        }
                        tracing::warn!(%peer, %connection_id, ?request_id, %error, "inbound room seed inventory stream failed");
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::RelayClient(event)) => {
                        tracing::info!(
                            local_peer_id = %swarm.local_peer_id(),
                            ?event,
                            "Circuit Relay v2 client reservation/circuit event"
                        );
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Autonat(event)) => {
                        tracing::debug!(?event, "AutoNAT event");
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Kademlia(kad::Event::RoutingUpdated { is_new_peer, old_peer, .. })) => {
                        if is_new_peer || old_peer.is_some() {
                            provider_topology_generation = provider_topology_generation.saturating_add(1);
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                        id,
                        result: kad::QueryResult::StartProviding(Ok(_)),
                        ..
                    })) => {
                        if let Some((digest, protocol_version)) = pending_provider_queries.remove(&id) {
                            published_providers.insert((digest.clone(), protocol_version));
                            if let Some(state) = provider_publications.get_mut(&(digest.clone(), protocol_version)) {
                                state.succeeded(Instant::now());
                            }
                            info!(?id, %digest, protocol_version, "Kademlia provider announcement completed");
                            if server_mode && (nat_is_public || active_relay_address.is_some()) {
                                publish_pending_providers(&mut swarm, &mut pending_providers, &mut pending_provider_queries, &mut provider_publications, provider_topology_generation);
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                        id,
                        result: kad::QueryResult::StartProviding(Err(error)),
                        ..
                    })) => {
                        if let Some(provider) = pending_provider_queries.remove(&id) {
                            if let Some(state) = provider_publications.get_mut(&provider) {
                                state.failed(Instant::now(), error.to_string());
                                queue_pending_provider(&mut pending_providers, provider.clone());
                            }
                            warn!(?id, %error, digest = %provider.0, protocol_version = provider.1, "Kademlia provider publication failed; retry queued");
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                        id,
                        result: kad::QueryResult::GetProviders(Ok(kad::GetProvidersOk::FoundProviders { providers, .. })),
                        ..
                    })) => {
                        let query_offer = pending_discovery_queries.get(&id).map(|(offer, _)| offer)
                            .or_else(|| pending_offer_queries.get(&id).map(|(offer, _, _)| offer));
                        let raw_provider_count = providers.len();
                        let providers: HashSet<libp2p::PeerId> = providers.into_iter()
                            .filter(|provider| {
                                provider != swarm.local_peer_id()
                                    && query_offer.is_some_and(|offer| {
                                        let failed_key = ((offer.sha256.clone(), offer.protocol_version), offer.transfer_id.clone(), *provider);
                                        swarm.behaviour().route_policy.failed_content_providers.get(&failed_key)
                                            .is_none_or(|until| *until <= Instant::now())
                                            && peer_is_allowed_for_offer(
                                            provider,
                                            offer,
                                            matrix.is_some(),
                                            &active_room_peer_ids,
                                            &peer_directory,
                                        )
                                    })
                            })
                            .collect();
                        tracing::debug!(?id, raw_provider_count, authorized_usable = providers.len(), "Kademlia provider result");
                        if let Some((offer, found)) = pending_discovery_queries.get_mut(&id) {
                            for provider in &providers {
                                found.insert(*provider);
                            }
                            let count = found.len();
                            let mut provider_ids = found.iter()
                                .map(|provider| provider.to_string())
                                .collect::<Vec<_>>();
                            provider_ids.sort();
                            provider_peers_tx.send_modify(|snapshot| {
                                snapshot.insert(offer.transfer_id.clone(), provider_ids);
                            });
                            let download_in_progress = downloads.contains_key(&offer.transfer_id)
                                || pending_offer_queries.values().any(|(pending, _, _)| pending.transfer_id == offer.transfer_id);
                            if !download_in_progress {
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: None,
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    // Keep showing that the query is still running while
                                    // publishing the cumulative provider count.
                                    phase: transfer::TransferPhase::Discovering,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: Some(count),
                                    sha256: None,
                                });
                            }
                        }
                        if let Some((offer, attempt, manual)) = pending_offer_queries.get_mut(&id) {
                            // The final chunk can complete before Kademlia finishes
                            // streaming provider records. Do not recreate a completed
                            // DownloadState or schedule duplicate requests for it.
                            if finalizing.contains(&offer.transfer_id) || completed_transfer_ids.contains(&offer.transfer_id) {
                                continue;
                            }
                            // Do not create an empty DownloadState when Kademlia only
                            // reports the local node (or no remote peers). The terminal
                            // query event must still be able to retry or report zero.
                            if providers.is_empty() {
                                continue;
                            }
                            let records = swarm.behaviour_mut().kademlia.store_mut().providers(&provider_key(&offer.sha256, offer.protocol_version));
                            let address_map: HashMap<libp2p::PeerId, Vec<Multiaddr>> = records
                                .into_iter()
                                .map(|record| (record.provider, record.addresses))
                                .collect();
                            if !downloads.contains_key(&offer.transfer_id) {
                                let resume_files = if matches!(offer.protocol_version, 3 | 4) {
                                    match resume_store::prepare(&downloads_dir, offer).await {
                                        Ok(files) => Some(files),
                                        Err(error) => {
                                            warn!(%error, transfer_id = %offer.transfer_id, "could not prepare disk-backed P2P resume state");
                                            let _ = download_updates.send(format!(
                                                "Could not prepare the resumable download for {}: {error:#}. Check the Downloads directory, then retry the download.",
                                                offer.filename
                                            ));
                                            continue;
                                        }
                                    }
                                } else {
                                    None
                                };
                                let received_chunks = resume_files.as_ref()
                                    .map(|files| files.received_chunks.clone())
                                    .unwrap_or_else(|| vec![false; offer.total_chunks as usize]);
                                let next_chunk = received_chunks.iter().position(|received| !received)
                                    .unwrap_or(offer.total_chunks as usize) as u32;
                                downloads.insert(offer.transfer_id.clone(), DownloadState {
                                    offer: offer.clone(),
                                    providers: Vec::new(),
                                    provider_addresses: HashMap::new(),
                                    provider_throughput: HashMap::new(),
                                    provider_index: 0,
                                    next_chunk,
                                    ciphertext: None,
                                    received_chunks,
                                    in_flight_chunks: HashSet::new(),
                                    resume_files,
                                    manual: *manual,
                                    discovery_attempt: *attempt,
                                });
                            }
                            let Some(entry) = downloads.get_mut(&offer.transfer_id) else {
                                continue;
                            };
                            if merge_provider_results(
                                entry,
                                &providers,
                                &address_map,
                                swarm.local_peer_id(),
                                &peer_directory.blocked_peer_ids(),
                            ) {
                                let provider_count = entry.providers.len();
                                let mut provider_ids = entry.providers.iter()
                                    .map(|provider| provider.to_string())
                                    .collect::<Vec<_>>();
                                provider_ids.sort();
                                provider_peers_tx.send_modify(|snapshot| {
                                    snapshot.insert(offer.transfer_id.clone(), provider_ids);
                                });
                                // Kademlia may stream provider results over several
                                // query-progress events. Publish every increase, not
                                // just the first batch, and let the scheduler use newly
                                // discovered peers as soon as slots become available.
                                start_next_batch(&mut swarm, entry, &mut pending_requests);
                                let completed_bytes = completed_plaintext_bytes(&entry.offer, &entry.received_chunks);
                                let _ = download_updates.send(format!(
                                    "Discovered {provider_count} provider(s) for {}; updating parallel download…",
                                    offer.filename
                                ));
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: None,
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::Transferring,
                                    completed_bytes,
                                    total_bytes: offer.total_bytes,
                                    provider_count: Some(provider_count),
                                    sha256: None,
                                });
                            }
                            let _ = attempt;
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                        id,
                        result: kad::QueryResult::GetProviders(Ok(kad::GetProvidersOk::FinishedWithNoAdditionalRecord { .. })),
                        stats, ..
                    })) => {
                        if let Some((offer, providers)) = pending_discovery_queries.remove(&id) {
                            if let Some(state) = standalone_discoveries.get_mut(&offer.transfer_id) {
                                state.record_rpc(&stats);
                            }
                            complete_standalone_discovery(&mut standalone_discoveries, &mut discovery_outcomes,
                                &transfer_updates, &offer, providers.len(), None, Instant::now());
                        }
                        if let Some((offer, attempt, manual)) = pending_offer_queries.remove(&id) {
                            if !finalizing.contains(&offer.transfer_id) && !completed_transfer_ids.contains(&offer.transfer_id)
                                && !downloads.contains_key(&offer.transfer_id)
                                && attempt < MAX_LOOKUP_RETRIES
                            {
                                let _ = download_updates.send(format!("No provider found for {}; retrying discovery ({}/{})…", offer.filename, attempt + 1, MAX_LOOKUP_RETRIES));
                                retry_context.schedule_download_retry(offer, attempt + 1, manual, 0);
                            } else if !finalizing.contains(&offer.transfer_id) && !completed_transfer_ids.contains(&offer.transfer_id)
                                && !downloads.contains_key(&offer.transfer_id)
                            {
                                let _ = download_updates.send(format!("No provider found for {} after {} attempts.", offer.filename, MAX_LOOKUP_RETRIES));
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: None,
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::Failed,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: Some(0),
                                    sha256: None,
                                });
                                if !manual && offer.total_bytes <= transfer::MATRIX_MAX_FILE_SIZE as u64 {
                                    let _ = command_sender.send(Command::RequestMatrixFallback {
                                        offer: offer.clone(),
                                    }).await;
                                } else if !manual {
                                    let _ = download_updates.send(format!(
                                        "Matrix fallback is unavailable for {} because it exceeds the 512 MiB Matrix transfer limit.",
                                        offer.filename
                                    ));
                                }
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                        id,
                        result: kad::QueryResult::GetProviders(Err(error)),
                        stats, ..
                    })) => {
                        if let Some((offer, providers)) = pending_discovery_queries.remove(&id) {
                            if let Some(state) = standalone_discoveries.get_mut(&offer.transfer_id) {
                                state.record_rpc(&stats);
                            }
                            complete_standalone_discovery(&mut standalone_discoveries, &mut discovery_outcomes,
                                &transfer_updates, &offer, providers.len(), Some(error.to_string()), Instant::now());
                        }
                        if let Some((offer, attempt, manual)) = pending_offer_queries.remove(&id) {
                            if finalizing.contains(&offer.transfer_id) || completed_transfer_ids.contains(&offer.transfer_id)
                                || downloads.contains_key(&offer.transfer_id)
                            {
                                // A transfer may have completed or acquired a usable
                                // provider while this lookup was still in flight.
                            } else if attempt < MAX_LOOKUP_RETRIES {
                                let _ = download_updates.send(format!(
                                    "Provider lookup for {} failed ({error}); retrying discovery ({}/{})…",
                                    offer.filename,
                                    attempt + 1,
                                    MAX_LOOKUP_RETRIES
                                ));
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: None,
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::Discovering,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: None,
                                    sha256: None,
                                });
                                retry_context.schedule_download_retry(offer, attempt + 1, manual, 0);
                            } else {
                                let _ = download_updates.send(format!(
                                    "Provider lookup for {} failed after {} attempts: {error}",
                                    offer.filename,
                                    MAX_LOOKUP_RETRIES
                                ));
                                let _ = transfer_updates.send(transfer::TransferProgress {
                                    transfer_id: offer.transfer_id.clone(),
                                    origin_room_id: None,
                                    filename: offer.filename.clone(),
                                    direction: transfer::TransferDirection::Incoming,
                                    phase: transfer::TransferPhase::DiscoveryFailed,
                                    completed_bytes: 0,
                                    total_bytes: offer.total_bytes,
                                    provider_count: None,
                                    sha256: None,
                                });
                                if !manual && offer.total_bytes <= transfer::MATRIX_MAX_FILE_SIZE as u64 {
                                    let _ = command_sender.send(Command::RequestMatrixFallback {
                                        offer: offer.clone(),
                                    }).await;
                                } else if !manual {
                                    let _ = download_updates.send(format!(
                                        "Matrix fallback is unavailable for {} because it exceeds the 512 MiB Matrix transfer limit.",
                                        offer.filename
                                    ));
                                }
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::RecipientProgress(request_response::Event::Message { peer, message, .. })) => {
                        match message {
                            request_response::Message::Request { request, channel, .. } => {
                                let progress_key = (request.transfer_id.clone(), peer);
                                let monotonic = latest_remote_progress.get(&progress_key).is_none_or(
                                    |(previous_bytes, was_complete)| {
                                        (!*was_complete && request.completed_bytes >= *previous_bytes)
                                            || (*was_complete && request.complete && request.completed_bytes == *previous_bytes)
                                    },
                                );
                                let accepted = monotonic && provided_files.get(&request.transfer_id).is_some_and(|shared| {
                                    authorized_recipients.get(&request.transfer_id).is_some_and(|peers| peers.contains(&peer))
                                        && peer_is_allowed_in_active_overlay(&peer, matrix.is_some(), &active_room_peer_ids, &peer_directory)
                                        && valid_recipient_progress(shared, &request)
                                });
                                if accepted {
                                    latest_remote_progress.insert(
                                        progress_key,
                                        (request.completed_bytes, request.complete),
                                    );
                                    let update = RemoteRecipientProgress {
                                        transfer_id: request.transfer_id.clone(),
                                        filename: request.filename.clone(),
                                        recipient_peer_id: peer.to_string(),
                                        completed_bytes: request.completed_bytes,
                                        total_bytes: request.total_bytes,
                                        complete: request.complete,
                                    };
                                    record_remote_recipient(&remote_recipient_updates, update);
                                }
                                let _ = swarm.behaviour_mut().recipient_progress.send_response(
                                    channel,
                                    RecipientProgressResponse { accepted },
                                );
                            }
                            request_response::Message::Response { .. } => {}
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::RecipientProgress(_)) => {}
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::RelayDirectory(
                        request_response::Event::Message { peer, message, .. }
                    )) => {
                        match message {
                            request_response::Message::Request { request, channel, .. } => {
                                // Directory HTTP is available only to an authenticated peer
                                // whose identity is authorized in the selected room.
                                let authorized = peer_has_current_room_authorization(
                                    &peer,
                                    &active_room_peer_ids,
                                    &peer_directory,
                                    matrix.is_none(),
                                );
                                let snapshot = active_room_id.as_deref().filter(|_| authorized).map(|room|
                                    directory_cache.get(room, &active_room_announcements, &relay_directory_tombstones, unix_time()));
                                let response = relay_directory::handle_cached_request(
                                    &request,
                                    authorized,
                                    snapshot,
                                );
                                let _ = swarm.behaviour_mut().relay_directory.send_response(channel, response);
                            }
                            request_response::Message::Response { request_id, response } => {
                                let expected_peer = pending_relay_directory_requests.remove(&request_id).map(|page| page.peer);
                                if expected_peer != Some(peer)
                                    || !peer_has_current_room_authorization(
                                        &peer,
                                        &active_room_peer_ids,
                                        &peer_directory,
                                        matrix.is_none(),
                                    )
                                {
                                    continue;
                                }

                                let parsed = match relay_directory::parse_http_response(&response) {
                                    Ok(parsed) if parsed.status == 200 => parsed,
                                    Ok(parsed) if parsed.status == 409 => {
                                        tracing::debug!(%peer, "relay directory changed between pages; restarting full snapshot pagination");
                                        last_relay_directory_sync.remove(&peer);
                                        request_relay_directory_sync(
                                            &mut swarm,
                                            peer,
                                            &mut pending_relay_directory_requests,
                                            &mut last_relay_directory_sync,
                                        );
                                        continue;
                                    }
                                    Ok(parsed) => {
                                        tracing::debug!(
                                            %peer,
                                            status = parsed.status,
                                            "remote relay-directory endpoint returned a non-success status"
                                        );
                                        continue;
                                    }
                                    Err(error) => {
                                        tracing::warn!(%peer, %error, "remote relay-directory response was malformed");
                                        continue;
                                    }
                                };
                                let snapshot: RelayDirectorySnapshot = match serde_json::from_str(&parsed.body) {
                                    Ok(snapshot) => snapshot,
                                    Err(error) => {
                                        tracing::warn!(%peer, %error, "remote relay-directory JSON could not be decoded");
                                        continue;
                                    }
                                };
                                let Some(room_id) = active_room_id.as_deref() else {
                                    continue;
                                };
                                let has_next_page = snapshot.next_cursor.is_some()
                                    || snapshot.next_tombstone_cursor.is_some();
                                let legacy_unpaged = snapshot.snapshot_id.is_empty() && !has_next_page;
                                let snapshot_id_valid = (snapshot.snapshot_id.len() == 64
                                    && snapshot.snapshot_id.bytes().all(|byte| byte.is_ascii_hexdigit()))
                                    || legacy_unpaged;
                                let page_size_valid = if legacy_unpaged {
                                    snapshot.records.len() <= relay_directory::LEGACY_DIRECTORY_SNAPSHOT_LIMIT
                                        && snapshot.tombstones.len() <= relay_directory::LEGACY_DIRECTORY_SNAPSHOT_LIMIT
                                } else {
                                    snapshot.records.len() <= relay_directory::MAX_DIRECTORY_PAGE_SIZE
                                        && snapshot.tombstones.len() <= relay_directory::MAX_DIRECTORY_PAGE_SIZE
                                };
                                if snapshot.api_version != relay_directory::API_VERSION
                                    || snapshot.room_id != room_id
                                    || snapshot.total_records > relay_directory::MAX_DIRECTORY_RECORDS
                                    || snapshot.total_tombstones > relay_directory::MAX_DIRECTORY_RECORDS
                                    || !page_size_valid
                                    || !snapshot_id_valid
                                {
                                    tracing::warn!(
                                        %peer,
                                        remote_room = %snapshot.room_id,
                                        local_room = %room_id,
                                        record_count = snapshot.records.len(),
                                        "discarded relay-directory snapshot with incompatible version, room, or size"
                                    );
                                    continue;
                                }

                                let next_record_cursor = snapshot.next_cursor.unwrap_or(snapshot.total_records);
                                let next_tombstone_cursor = snapshot.next_tombstone_cursor.unwrap_or(snapshot.total_tombstones);
                                let snapshot_id = snapshot.snapshot_id.clone();
                                let mut applied = 0usize;
                                let mut changed_tombstones = false;
                                let now = unix_time();
                                let mut rejected = 0usize;
                                for record in snapshot.records {
                                    if record.signed_announcement.len() > relay_directory::MAX_SIGNED_ANNOUNCEMENT_BYTES {
                                        rejected += 1;
                                        continue;
                                    }
                                    let Some(announcement) = discovery::verify_announcement_details(
                                        &record.signed_announcement,
                                        &record.matrix_user_id,
                                    ) else {
                                        rejected += 1;
                                        continue;
                                    };
                                    let Ok(origin_peer_id) = announcement.peer_id.parse::<libp2p::PeerId>() else {
                                        rejected += 1;
                                        continue;
                                    };
                                    // The origin signature authenticates the forwarded record.
                                    // This node's own Matrix snapshot must additionally bind the
                                    // same Peer ID to the same Matrix user in this selected room.
                                    let origin_id = announcement.peer_id.as_str();
                                    let locally_authorized_origin = active_room_peer_ids.contains(&origin_peer_id)
                                        && active_room_peer_owners.get(&origin_peer_id)
                                            .is_some_and(|user_id| user_id == &announcement.matrix_user_id)
                                        && !peer_directory.is_blocked(origin_id);
                                    let origin_revision = announcement_revision(&announcement);
                                    let exact_record_match = announcement.kind == discovery::AnnouncementKind::Announce
                                        && announcement.capabilities.iter().any(|capability| capability == "relay")
                                        && announcement.peer_id == record.peer_id
                                        && announcement.matrix_user_id == record.matrix_user_id
                                        && announcement.issued_at == record.issued_at
                                        && announcement.expires_at == record.expires_at
                                        && announcement.addresses == record.addresses
                                        // Sequence zero identifies a legacy response shape; derive its
                                        // revision from the original signed body for interoperability.
                                        && (record.sequence == 0 || origin_revision == record.sequence);
                                    if !locally_authorized_origin
                                        || !exact_record_match
                                        || (matrix.is_some() && announcement.expires_at <= now)
                                    {
                                        rejected += 1;
                                        continue;
                                    }
                                    let current_revision = active_room_announcements.get(&origin_peer_id)
                                        .map(announcement_revision)
                                        .or_else(|| relay_directory_tombstones.get(origin_id).map(|tombstone| tombstone.sequence))
                                        .unwrap_or(0);
                                    let is_newer = origin_revision > current_revision;
                                    if !is_newer {
                                        continue;
                                    }
                                    let result = (BootstrapRouting {
                                        swarm: &mut swarm,
                                        peer_directory: &mut peer_directory,
                                        bootstrap_ids: &mut bootstrap_ids,
                                        dialing_peer_ids: &mut dialing_peer_ids,
                                        bootstrap_addresses: &mut bootstrap_addresses,
                                        relay_addresses: &mut relay_addresses,
                                        relay_load_by_peer: &mut relay_load_by_peer,
                                        relay_reservation_backoff: &mut relay_reservation_backoff,
                                        relay_reservations: &mut relay_reservations,
                                        accepted_relay_reservations: &mut accepted_relay_reservations,
                                        active_relay_peer: &mut active_relay_peer,
                                        active_relay_address: &mut active_relay_address,
                                        relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                    }).replace_room_announcement(&announcement, room_id, now);
                                    match result {
                                        Ok(Some(_)) => {
                                            active_room_announcements.insert(origin_peer_id, announcement);
                                            applied += 1;
                                        }
                                        Ok(None) => { rejected += 1; }
                                        Err(error) => {
                                            rejected += 1;
                                            tracing::debug!(%origin_peer_id, %error, "could not apply a signed relay-directory update");
                                        }
                                    }
                                }
                                let record_rejections = rejected;
                                for tombstone in snapshot.tombstones {
                                    if tombstone.room_id != room_id
                                        || tombstone.signed_announcement.len() > relay_directory::MAX_SIGNED_ANNOUNCEMENT_BYTES
                                    {
                                        rejected += 1;
                                        continue;
                                    }
                                    let Some(announcement) = discovery::verify_announcement_details(
                                        &tombstone.signed_announcement,
                                        &tombstone.matrix_user_id,
                                    ) else {
                                        rejected += 1;
                                        continue;
                                    };
                                    let Ok(origin_peer_id) = announcement.peer_id.parse::<libp2p::PeerId>() else {
                                        rejected += 1;
                                        continue;
                                    };
                                    let exact_tombstone = announcement.kind == discovery::AnnouncementKind::Withdraw
                                        && announcement.peer_id == tombstone.peer_id
                                        && announcement.matrix_user_id == tombstone.matrix_user_id
                                        && announcement.issued_at == tombstone.issued_at
                                        && announcement.expires_at == tombstone.expires_at
                                        && announcement_revision(&announcement) == tombstone.sequence;
                                    let locally_bound_owner = active_room_peer_owners.get(&origin_peer_id)
                                        .is_some_and(|user_id| user_id == &tombstone.matrix_user_id);
                                    let previous_revision = active_room_announcements.get(&origin_peer_id)
                                        .map(announcement_revision)
                                        .unwrap_or(0);
                                    let previous_tombstone_revision = relay_directory_tombstones
                                        .get(&tombstone.peer_id)
                                        .map(|current| current.sequence)
                                        .unwrap_or(0);
                                    if exact_tombstone && tombstone.sequence <= previous_revision.max(previous_tombstone_revision) {
                                        continue;
                                    }
                                    if !exact_tombstone || !locally_bound_owner
                                        || peer_directory.is_blocked(&tombstone.peer_id)
                                    {
                                        rejected += 1;
                                        continue;
                                    }
                                    let withdrawn_peer = tombstone.peer_id.clone();
                                    active_room_peer_ids.remove(&origin_peer_id);
                                    pending_explicit_seed_inventory_refreshes.remove(&origin_peer_id);
                                    active_room_peer_owners.remove(&origin_peer_id);
                                    active_room_announcements.remove(&origin_peer_id);
                                    pending_inventory_probe_disconnects.remove(&origin_peer_id);
                                    room_seed_inventory_by_peer.remove(&origin_peer_id);
                                    refreshing_seed_inventory_peers.remove(&origin_peer_id);
                                    queued_seed_inventory_peers.retain(|candidate| *candidate != origin_peer_id);
                                    queued_seed_inventory_peer_ids.remove(&origin_peer_id);
                                    pending_seed_inventory_requests.current.retain(|_, (candidate, _)| *candidate != origin_peer_id);
                                    if inventory_probe_peer_ids.remove(&origin_peer_id) {
                                        completed_inventory_probe_peer_ids.insert(origin_peer_id);
                                        let _ = swarm.disconnect_peer_id(origin_peer_id);
                                    }
                                    for failed_request in pending_requests_for_peer(
                                        origin_peer_id,
                                        &downloads,
                                        &pending_requests,
                                    ) {
                                        retry_provider(
                                            &mut swarm,
                                            &mut downloads,
                                            &mut pending_requests,
                                            failed_request,
                                            &retry_context,
                                            "room peer withdrew its signed announcement",
                                        );
                                    }
                                    for (_, found) in pending_discovery_queries.values_mut() {
                                        found.remove(&origin_peer_id);
                                    }
                                    provider_peers_tx.send_modify(|snapshot| {
                                        remove_provider_peer_from_snapshot(snapshot, &withdrawn_peer);
                                    });
                                    let _ = (BootstrapRouting {
                                        swarm: &mut swarm,
                                        peer_directory: &mut peer_directory,
                                        bootstrap_ids: &mut bootstrap_ids,
                                        dialing_peer_ids: &mut dialing_peer_ids,
                                        bootstrap_addresses: &mut bootstrap_addresses,
                                        relay_addresses: &mut relay_addresses,
                                        relay_load_by_peer: &mut relay_load_by_peer,
                                        relay_reservation_backoff: &mut relay_reservation_backoff,
                                        relay_reservations: &mut relay_reservations,
                                        accepted_relay_reservations: &mut accepted_relay_reservations,
                                        active_relay_peer: &mut active_relay_peer,
                                        active_relay_address: &mut active_relay_address,
                                        relay_reservation_listeners: &mut relay_reservation_listeners,
                            #[cfg(feature = "swarm-stress")]
                            stress_forced_peer_dial_addresses: &stress_forced_peer_dial_addresses,
                                    }).withdraw_room_peer(origin_peer_id);
                                    relay_directory_tombstones.insert(withdrawn_peer, tombstone);
                                    relay_directory::prune_tombstones(&mut relay_directory_tombstones, now);
                                    changed_tombstones = true;
                                    applied += 1;
                                }
                                if changed_tombstones {
                                    publish_room_seed_inventory(
                                        &room_seed_inventory_tx,
                                        &room_seed_inventory_by_peer,
                                        &active_room_peer_ids,
                                    );
                                }
                                if changed_tombstones
                                    && let Err(error) = relay_directory::save_tombstones(&relay_directory_tombstones_path, &relay_directory_tombstones).await
                                {
                                    warn!(%error, %peer, "could not persist gossiped relay-directory tombstones");
                                }

                                if applied > 0 {
                                    peer_directory_dirty = true;
                                }
                                if applied > 0 || rejected > 0 {
                                    let withdrawal_rejections = rejected - record_rejections;
                                    let _ = download_updates.send(format!(
                                        "Relay directory sync from {peer}: applied {applied} signed record/tombstone updates; rejected {record_rejections} relay records and {withdrawal_rejections} withdrawals."
                                    ));
                                }
                                if has_next_page {
                                    let next_request = relay_directory::build_http_request(
                                        "GET",
                                        &format!(
                                            "/v1/relay-directory?cursor={next_record_cursor}&tombstone_cursor={next_tombstone_cursor}&limit={}&snapshot_id={snapshot_id}",
                                            relay_directory::MAX_DIRECTORY_PAGE_SIZE,
                                        ),
                                        "",
                                    );
                                    let next_id = swarm.behaviour_mut().relay_directory.send_request(&peer, next_request);
                                    pending_relay_directory_requests.insert(next_id, PendingDirectoryPage::new(peer));
                                }
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::RelayDirectory(
                        request_response::Event::OutboundFailure { peer, request_id, error, .. }
                    )) => {
                        pending_relay_directory_requests.remove(&request_id);
                        tracing::debug!(%peer, %error, "relay-directory request failed");
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::RelayDirectory(
                        request_response::Event::InboundFailure { peer, error, .. }
                    )) => {
                        tracing::debug!(%peer, %error, "inbound relay-directory stream failed");
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::InventoryPush(request_response::Event::Message { peer, connection_id, message })) => {
                        match message {
                            request_response::Message::Request { request, channel, .. } => {
                                let mut ack = InventoryPushAck { snapshot_id: request.snapshot_id, cursor: request.cursor, accepted: false };
                                if active_room_id.as_deref() == Some(request.room_id.as_str())
                                    && peer_has_current_room_authorization(&peer, &active_room_peer_ids, &peer_directory, matrix.is_none()) {
                                    let snapshot_id = request.snapshot_id;
                                    let revision = request.revision;
                                    // Reject a completed snapshot replay. Different
                                    // snapshot IDs permit identity-preserving process restarts.
                                    if !inventory_push_received.get(&peer).is_some_and(|(id, previous_revision, _, previous_connection)| {
                                        *id == snapshot_id || (revision < *previous_revision &&
                                            pending_seed_inventory_requests.endpoints.get(&peer).is_some_and(|routes| routes.contains_key(previous_connection)))
                                    }) {
                                        match stage_inventory_push(&mut inventory_push_incoming, peer, connection_id, request, &swarm.local_peer_id().to_string(), Instant::now()) {
                                            Ok(snapshot) => {
                                                ack.accepted = true;
                                                if let Some(snapshot) = snapshot {
                                                    room_seed_inventory_by_peer.insert(peer, snapshot);
                                                    inventory_push_received.insert(peer, (snapshot_id, revision, Instant::now(), connection_id));
                                                    // Retire an older pull generation so a late page
                                                    // cannot replace this complete authorized snapshot.
                                                    pending_seed_inventory_requests.advance_generation(peer);
                                                    // Push proves inventory delivery, not pull
                                                    // health. Release candidate bookkeeping
                                                    // without declaring a failed direction healthy.
                                                    pending_seed_inventory_requests.candidates.remove(&peer);
                                                    pending_seed_inventory_requests.admission.remove(&peer);
                                                    pending_seed_inventory_requests.cooldown.insert(peer, Instant::now() + INVENTORY_PUSH_INTERVAL);
                                                    pending_explicit_seed_inventory_refreshes.remove(&peer);
                                                    refreshing_seed_inventory_peers.remove(&peer);
                                                    staged_seed_inventory.remove(&peer);
                                                    last_seed_inventory_refresh.insert(peer, Instant::now());
                                                    publish_room_seed_inventory(&room_seed_inventory_tx, &room_seed_inventory_by_peer, &active_room_peer_ids);
                                                    tracing::info!(%peer, %connection_id, %snapshot_id, revision, "accepted complete provider-initiated room inventory snapshot");
                                                }
                                            }
                                            Err(error) => tracing::debug!(%peer, %error, "rejected inventory push page"),
                                        }
                                    }
                                }
                                let _ = swarm.behaviour_mut().inventory_push.send_response(channel, ack);
                            }
                            request_response::Message::Response { request_id, response } => {
                                if let Some(mut state) = inventory_push_outgoing.remove(&request_id)
                                    && state.peer == peer && state.connection == connection_id
                                    && response.accepted && response.snapshot_id == state.snapshot_id && response.cursor == state.cursor
                                    && state.revision == inventory_push_revision
                                    && peer_has_current_room_authorization(&peer, &active_room_peer_ids, &peer_directory, matrix.is_none())
                                    && let Some(room_id) = active_room_id.as_deref() {
                                    if let Some(cursor) = state.next_cursor {
                                        state.cursor = cursor;
                                        if let Some((id, state)) = send_inventory_push_page(&mut swarm, &provided_files, room_id, state) {
                                            inventory_push_outgoing.insert(id, state);
                                        }
                                    } else {
                                        inventory_push_last.insert(peer, (state.revision, Instant::now()));
                                        inventory_push_retry.remove(&peer);
                                        tracing::debug!(%peer, %connection_id, "provider inventory push acknowledged");
                                    }
                                }
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::InventoryPush(request_response::Event::OutboundFailure { peer, request_id, error, .. })) => {
                        inventory_push_outgoing.remove(&request_id);
                        let delay = if matches!(error, request_response::OutboundFailure::UnsupportedProtocols) { INVENTORY_PUSH_INTERVAL } else { INVENTORY_PUSH_RETRY };
                        inventory_push_retry.insert(peer, Instant::now() + delay);
                        tracing::debug!(%peer, %error, "inventory push unavailable; pull protocol remains enabled");
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::SeedInventory(request_response::Event::Message { peer, connection_id, message })) => {

                        match message {
                            request_response::Message::Request { request_id, request, channel } => {
                                extend_room_seed_inventory_probe_disconnect(
                                    &mut pending_inventory_probe_disconnects,
                                    &peer,
                                    Instant::now(),
                                );
                                #[cfg(feature = "swarm-stress")]
                                {
                                    let counters = stress_seed_inventory_peer_counters.entry(peer).or_default();
                                    counters.inbound_requests_received = counters.inbound_requests_received.saturating_add(1);
                                    counters.last_request_cursor = Some(request.cursor);
                                }
                                let requester_authorized = peer_has_current_room_authorization(
                                    &peer, &active_room_peer_ids, &peer_directory, matrix.is_none(),
                                );
                                let response = if requester_authorized {
                                    // Live inventory is exchanged directly over authenticated
                                    // libp2p connections. Kademlia publication is an additional
                                    // discovery path, not a prerequisite for a room peer to see
                                    // a file that this worker is already serving.
                                    let offers = live_seed_offers(&provided_files).into_iter()
                                        .filter_map(|offer| pqc::filter_offer_for_recipient(&offer, &peer.to_string()).ok().flatten())
                                        .collect::<Vec<_>>();
                                    let (start, end, next_cursor) = seed_inventory_page_bounds(
                                        offers.len(), request.cursor,
                                    );
                                    tracing::debug!(
                                        %peer,
                                        cursor = request.cursor,
                                        page_offers = end.saturating_sub(start),
                                        local_seed_offers = offers.len(),
                                        "serving authorized live room seed inventory request"
                                    );
                                    SeedInventoryResponse {
                                        offers: offers[start..end].to_vec(),
                                        next_cursor,
                                        error: None,
                                    }
                                } else {
                                    tracing::warn!(
                                        %peer,
                                        active_room_id = ?peer_directory.active_room_id(),
                                        "refusing live room seed inventory request from an unauthorized peer"
                                    );
                                    SeedInventoryResponse {
                                        offers: Vec::new(),
                                        next_cursor: None,
                                        error: Some("peer is blocked or has no verified membership in the selected room cache".to_owned()),
                                    }
                                };
                                let response_offer_count = response.offers.len();
                                let should_start_reciprocal = should_start_reciprocal_room_seed_inventory(
                                    swarm.local_peer_id(),
                                    &peer,
                                    &response,
                                );
                                match swarm.behaviour_mut().seed_inventory.send_response(channel, response) {
                                    Ok(()) => {
                                        if should_start_reciprocal {
                                            pending_seed_inventory_reciprocals.insert(request_id, peer);
                                        }
                                        #[cfg(feature = "swarm-stress")]
                                        {
                                            let counters = stress_seed_inventory_peer_counters.entry(peer).or_default();
                                            counters.responses_queued = counters.responses_queued.saturating_add(1);
                                            counters.last_response_offer_count = Some(response_offer_count);
                                        }
                                        tracing::debug!(
                                            %peer,
                                            %connection_id, ?request_id, cursor = request.cursor,
                                            response_offers = response_offer_count,
                                            "queued live room seed inventory response"
                                        );
                                    }
                                    Err(response) => {
                                        #[cfg(feature = "swarm-stress")]
                                        {
                                            let counters = stress_seed_inventory_peer_counters.entry(peer).or_default();
                                            counters.response_queue_failures = counters.response_queue_failures.saturating_add(1);
                                            counters.last_failure = Some("libp2p rejected the seed-inventory response channel".to_owned());
                                        }
                                        tracing::warn!(
                                            %peer,
                                            cursor = request.cursor,
                                            rejected_response_offers = response.offers.len(),
                                            "could not queue live room seed inventory response"
                                        );
                                    }
                                }
                            }
                            request_response::Message::Response { request_id, response } => {
                                #[cfg(feature = "swarm-stress")]
                                {
                                    let counters = stress_seed_inventory_peer_counters.entry(peer).or_default();
                                    counters.responses_received = counters.responses_received.saturating_add(1);
                                    counters.last_response_offer_count = Some(response.offers.len());
                                    if let Some(error) = response.error.as_ref() {
                                        counters.last_failure = Some(format!("remote seed-inventory error: {error}"));
                                    }
                                }
                                tracing::debug!(%peer, %connection_id, ?request_id, current = pending_seed_inventory_requests.current.contains_key(&request_id), "inventory response arrived");
                                if let Some((expected_peer, cursor)) = pending_seed_inventory_requests.completed(&request_id) {
                                    let peer_authorized = peer_has_current_room_authorization(
                                        &peer, &active_room_peer_ids, &peer_directory, matrix.is_none(),
                                    );
                                    tracing::debug!(%peer, %connection_id, ?request_id, cursor, "received current inventory response");
                                    if expected_peer == peer && peer_authorized && response.error.is_none()
                                        && response.next_cursor.is_none_or(|next| next > cursor) {
                                        pending_seed_inventory_requests.cooldown.remove(&peer);
                                        if response.next_cursor.is_none() {
                                            inventory_stalls.remove(&peer);
                                            pending_seed_inventory_requests.healthy_connections.insert(peer, connection_id);
                                            if let Some(address) = pending_seed_inventory_requests.endpoints.get(&peer).and_then(|routes| routes.get(&connection_id))
                                                && let Some(failures) = pending_seed_inventory_requests.route_failures.get_mut(&peer) {
                                                failures.remove(address);
                                            }
                                            if let Some(candidate) = pending_seed_inventory_requests.candidates.remove(&peer)
                                                && candidate.connection == connection_id {
                                                let transfer_active = downloads.values().any(|download| download.providers.contains(&peer))
                                                    || inventory_recent_serving.contains_key(&peer)
                                                    || inventory_uploads.values().any(|owner| *owner == peer);
                                                if !transfer_active {
                                                    for old in candidate.old_connections {
                                                        if old != connection_id { let _ = swarm.close_connection(old); }
                                                    }
                                                }
                                                tracing::info!(%peer, %connection_id, "replacement inventory route passed full protocol validation");
                                            }
                                        }
                                        let page_received = Instant::now();
                                        last_seed_inventory_refresh.insert(peer, page_received);
                                        let entries = staged_seed_inventory.entry(peer).or_default();
                                        if cursor == 0 {
                                            entries.clear();
                                        }
                                        let local_peer_id = swarm.local_peer_id().to_string();
                                        for offer in response.offers {
                                            let valid_for_this_device =
                                                transfer::validate_file_offer(&offer).is_ok()
                                                    && pqc::offer_has_recipient(&offer, &local_peer_id)
                                                        .unwrap_or(false);
                                            if valid_for_this_device {
                                                entries.insert(offer.transfer_id.clone(), offer);
                                            }
                                        }
                                        if let Some(next_cursor) = response.next_cursor {
                                            let progress = inventory_stream_progress(page_received);
                                            let Some(next_id) = swarm.behaviour_mut().seed_inventory.send_request_on_connection(
                                                &peer, connection_id, SeedInventoryRequest { cursor: next_cursor, progress: Some(progress.clone()), suppress_negotiation: pending_seed_inventory_requests.suppress_negotiation(&peer) },
                                            ) else {
                                                refreshing_seed_inventory_peers.remove(&peer);
                                                staged_seed_inventory.remove(&peer);
                                                pending_seed_inventory_requests.admission.entry(peer).or_insert(page_received);
                                                continue;
                                            };
                                            pending_seed_inventory_requests.stream_progress.insert(next_id, progress);
                                            pending_seed_inventory_requests.dispatched(next_id, peer, next_cursor, page_received);
                                            tracing::debug!(%peer, ?next_id, cursor = next_cursor, "dispatched inventory continuation");
                                        } else {
                                            if let Some(snapshot) = staged_seed_inventory.remove(&peer) {
                                                room_seed_inventory_by_peer.insert(peer, snapshot);
                                            }
                                            // A pull completed after any staged push began;
                                            // require that sender to restart its push snapshot.
                                            inventory_push_incoming.remove(&peer);
                                            pending_seed_inventory_requests.admission.remove(&peer);
                                            publish_room_seed_inventory(&room_seed_inventory_tx, &room_seed_inventory_by_peer, &active_room_peer_ids);
                                            refreshing_seed_inventory_peers.remove(&peer);
                                            if pending_seed_inventory_requests.refresh_again.remove(&peer) {
                                                request_room_seed_inventory(&mut swarm, peer, &mut pending_seed_inventory_requests,
                                                    &mut refreshing_seed_inventory_peers, &mut last_seed_inventory_refresh, true);
                                            }
                                            if inventory_probe_peer_ids.contains(&peer) {
                                                let used_by_download = downloads.values()
                                                    .any(|download| download.providers.contains(&peer));
                                                let connected_room_peers = swarm.connected_peers()
                                                    .filter(|candidate| active_room_peer_ids.contains(candidate))
                                                    .count();
                                                if used_by_download || should_keep_inventory_probe_connection(matrix.is_some(), connected_room_peers) {
                                                    inventory_probe_peer_ids.remove(&peer);
                                                    pending_inventory_probe_disconnects.remove(&peer);
                                                    if !bootstrap_ids.contains(&peer) {
                                                        bootstrap_ids.push(peer);
                                                    }
                                                } else {
                                                    schedule_room_seed_inventory_probe_disconnect(
                                                        &mut pending_inventory_probe_disconnects,
                                                        peer,
                                                        Instant::now(),
                                                    );
                                                }
                                            }
                                            drive_room_seed_inventory_queue(
                                                &mut swarm,
                                                &active_room_peer_ids,
                                                &bootstrap_addresses,
                                                &mut RoomSeedInventoryProbeQueue {
                                                    directory: &peer_directory,
                                                    allow_cached: matrix.is_none(),
                                                    allow_nonpreferred: false,
                                                    queue: &mut queued_seed_inventory_peers,
                                                    queued: &mut queued_seed_inventory_peer_ids,
                                                    probing: &mut inventory_probe_peer_ids,
                                                    dialing: &mut dialing_peer_ids,
                                                },
                                            );
                                        }
                                    } else {
                                        tracing::warn!(
                                            %peer,
                                            %expected_peer,
                                            peer_authorized,
                                            remote_error = ?response.error,
                                            "discarding live room seed inventory response because peer identity or room authorization did not validate"
                                        );
                                        pending_inventory_probe_disconnects.remove(&peer);
                                        refreshing_seed_inventory_peers.remove(&peer);
                                        staged_seed_inventory.remove(&peer);
                                        if !peer_authorized { room_seed_inventory_by_peer.remove(&peer); }
                                        publish_room_seed_inventory(
                                            &room_seed_inventory_tx,
                                            &room_seed_inventory_by_peer,
                                            &active_room_peer_ids,
                                        );
                                        if inventory_probe_peer_ids.remove(&peer) {
                                            completed_inventory_probe_peer_ids.insert(peer);
                                            if !peer_authorized || !(downloads.values().any(|state| state.providers.contains(&peer))
                                                || inventory_uploads.values().any(|owner| *owner == peer)
                                                || inventory_recent_serving.contains_key(&peer)
                                                || swarm.behaviour().route_policy.pins.contains_key(&peer)) {
                                                let _ = swarm.disconnect_peer_id(peer);
                                            }
                                        }
                                        drive_room_seed_inventory_queue(
                                            &mut swarm,
                                            &active_room_peer_ids,
                                            &bootstrap_addresses,
                                            &mut RoomSeedInventoryProbeQueue {
                                                directory: &peer_directory,
                                                allow_cached: matrix.is_none(),
                                                allow_nonpreferred: false,
                                                queue: &mut queued_seed_inventory_peers,
                                                queued: &mut queued_seed_inventory_peer_ids,
                                                probing: &mut inventory_probe_peer_ids,
                                                dialing: &mut dialing_peer_ids,
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::SeedInventory(request_response::Event::OutboundFailure { peer, request_id, error, connection_id })) => {
                        tracing::warn!(%peer, %connection_id, ?request_id, %error,
                            current = pending_seed_inventory_requests.current.contains_key(&request_id),
                            age_ms = ?pending_seed_inventory_requests.outstanding.get(&request_id).map(|(_, at)| at.elapsed().as_millis()),
                            "seed inventory outbound protocol failure");
                        #[cfg(feature = "swarm-stress")]
                        {
                            let counters = stress_seed_inventory_peer_counters.entry(peer).or_default();
                            counters.outbound_failures = counters.outbound_failures.saturating_add(1);
                            counters.last_failure = Some(format!("outbound seed-inventory request failed: {error}"));
                        }
                        // A manually superseded request can still fail later. Do
                        // not let that stale failure clear the state or inventory
                        // belonging to the newer request for the same peer.
                        let already_counted = pending_seed_inventory_requests.counted_stalls.contains(&request_id);
                        if pending_seed_inventory_requests.completed(&request_id).is_some() {
                            if matches!(error, request_response::OutboundFailure::Timeout | request_response::OutboundFailure::ConnectionClosed | request_response::OutboundFailure::Io(_))
                                && peer_has_current_room_authorization(&peer, &active_room_peer_ids, &peer_directory, matrix.is_none()) {
                                // A terminal wire event releases its slot immediately.
                                // Preserve the intent and retry through the fair admission path.
                                staged_seed_inventory.remove(&peer);
                                let now = Instant::now();
                                let stalls = inventory_stalls.entry(peer).or_default();
                                if !already_counted {
                                    *stalls = stalls.saturating_add(1);
                                    pending_seed_inventory_requests.record_route_failure(peer, connection_id, now);
                                }
                                if *stalls >= 2 && swarm.is_connected(&peer) {
                                    // Repeated explicit timeout must reach the same
                                    // connection recovery path as silent negotiation.
                                    refreshing_seed_inventory_peers.insert(peer);
                                    last_seed_inventory_refresh.insert(peer, now.checked_sub(inventory_watchdog_delay(&peer, *stalls)).unwrap_or(now));
                                } else {
                                    refreshing_seed_inventory_peers.remove(&peer);
                                    pending_seed_inventory_requests.admission.entry(peer).or_insert(now);
                                }
                                pending_seed_inventory_requests.cooldown.insert(peer, now + inventory_retry_backoff(*stalls));
                                continue;
                            }
                            refreshing_seed_inventory_peers.remove(&peer);
                            let was_probe = inventory_probe_peer_ids.contains(&peer);
                            staged_seed_inventory.remove(&peer);
                            if !peer_has_current_room_authorization(&peer, &active_room_peer_ids, &peer_directory, matrix.is_none()) {
                                room_seed_inventory_by_peer.remove(&peer);
                            }
                            let connected_room_peers = swarm.connected_peers()
                                .filter(|candidate| active_room_peer_ids.contains(candidate))
                                .count();
                            if was_probe && !should_keep_inventory_probe_connection(matrix.is_some(), connected_room_peers) {
                                schedule_room_seed_inventory_probe_disconnect(
                                    &mut pending_inventory_probe_disconnects,
                                    peer,
                                    Instant::now(),
                                );
                            } else if was_probe {
                                inventory_probe_peer_ids.remove(&peer);
                                pending_inventory_probe_disconnects.remove(&peer);
                                if !bootstrap_ids.contains(&peer) {
                                    bootstrap_ids.push(peer);
                                }
                            }
                            publish_room_seed_inventory(
                                &room_seed_inventory_tx,
                                &room_seed_inventory_by_peer,
                                &active_room_peer_ids,
                            );
                            tracing::debug!(%peer, %error, "room seed inventory request failed");
                            drive_room_seed_inventory_queue(
                                &mut swarm,
                                &active_room_peer_ids,
                                &bootstrap_addresses,
                                &mut RoomSeedInventoryProbeQueue {
                                    directory: &peer_directory,
                                    allow_cached: matrix.is_none(),
                                    allow_nonpreferred: false,
                                    queue: &mut queued_seed_inventory_peers,
                                    queued: &mut queued_seed_inventory_peer_ids,
                                    probing: &mut inventory_probe_peer_ids,
                                    dialing: &mut dialing_peer_ids,
                                },
                            );
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::FileTransfer(request_response::Event::Message { peer, connection_id, message })) => {
                        match message {
                            request_response::Message::Request { request_id, request, channel } => {
                                let transfer_id = request.transfer_id.clone();
                                let requester_is_authorized = provided_files.get(&request.transfer_id)
                                    .is_some_and(|shared| peer_is_allowed_to_request_file(
                                        &peer,
                                        &shared.offer,
                                        matrix.is_some(),
                                        &active_room_peer_ids,
                                        &peer_directory,
                                    ));
                                #[cfg(feature = "swarm-stress")]
                                if requester_is_authorized && stress_holds_file_request(
                                    stress_cancellation_target.as_ref(), &request.transfer_id, peer, request.first_chunk,
                                ) {
                                    // Keep genuine requests outstanding without blocking the
                                    // swarm event loop or buffering encrypted payloads. This
                                    // is bounded by the normal worker request budget.
                                    if stress_held_file_responses.len() < MAX_WORKER_IN_FLIGHT_REQUESTS {
                                        stress_held_file_responses.push(channel);
                                    }
                                    continue;
                                }
                                let response = if requester_is_authorized {
                                    serve_file_request(&provided_files, peer, request).await
                                } else {
                                    FileResponse {
                                        sha256: request.sha256,
                                        transfer_id: request.transfer_id,
                                        first_chunk: request.first_chunk,
                                        chunks: Vec::new(),
                                        error: Some("peer is blocked or is not authorized for this file's room".to_owned()),
                                    }
                                };
                                if response.error.is_none() {
                                    let recipients = authorized_recipients.entry(transfer_id).or_default();
                                    recipients.insert(peer);
                                    inventory_recent_serving.insert(peer, Instant::now());
                                }
                                let serving = response.error.is_none();
                                if swarm.behaviour_mut().file_transfer.send_response(channel, response).is_ok() && serving {
                                    inventory_uploads.insert(request_id, peer);
                                }
                            }
                            request_response::Message::Response { request_id, response } => {
                                if let Some(pending) = pending_requests.remove(&request_id) {
                                    let request_elapsed = pending.started_at.elapsed();
                                    let provider_is_still_authorized = downloads.get(&pending.transfer_id)
                                        .is_some_and(|state| peer_is_allowed_for_offer(
                                            &peer,
                                            &state.offer,
                                            matrix.is_some(),
                                            &active_room_peer_ids,
                                            &peer_directory,
                                        ));
                                    let valid = provider_is_still_authorized
                                        && response.error.is_none()
                                        && response.transfer_id == pending.transfer_id
                                        && response.sha256 == downloads.get(&pending.transfer_id).map(|state| state.offer.sha256.clone()).unwrap_or_default()
                                        && response.first_chunk == pending.first_chunk
                                        && response.chunks.len() == pending.chunk_count as usize;
                                    if valid {
                                        let accepted = if let Some(state) = downloads.get_mut(&pending.transfer_id) {
                                            accept_download_batch(state, &pending, &response.chunks).await
                                        } else {
                                            Err(anyhow::anyhow!("download state disappeared while a request was in flight"))
                                        };
                                        match accepted {
                                            Ok(complete) => {
                                                if let Some(state) = downloads.get_mut(&pending.transfer_id) {
                                                    let transferred_bytes = response.chunks.iter()
                                                        .filter_map(|chunk| {
                                                            transfer::p2p_chunk_bounds(&state.offer, chunk.index)
                                                                .ok()
                                                                .map(|(_, encrypted_len, _)| encrypted_len as u64)
                                                        })
                                                        .sum::<u64>();
                                                    state.provider_throughput.entry(pending.provider).or_default()
                                                        .last_verified_connection = Some(connection_id);
                                                    record_provider_throughput(
                                                        &mut state.provider_throughput,
                                                        pending.provider,
                                                        transferred_bytes,
                                                        request_elapsed,
                                                    );
                                                    if let Some(relay_peer_id) =
                                                        relay_by_connection.get(&(peer, connection_id)).copied()
                                                    {
                                                        record_relay_throughput(
                                                            &mut relay_throughput_by_peer,
                                                            relay_peer_id,
                                                            transferred_bytes,
                                                            request_elapsed,
                                                            unix_time(),
                                                        );
                                                    }
                                                    let completed_bytes = completed_plaintext_bytes(&state.offer, &state.received_chunks);
                                                    if state.provider_throughput.entry(pending.provider).or_default()
                                                        .progress_due(Instant::now())
                                                    {
                                                        let _ = swarm.behaviour_mut().recipient_progress.send_request(
                                                            &pending.provider,
                                                            RecipientProgressRequest {
                                                                transfer_id: state.offer.transfer_id.clone(),
                                                                filename: state.offer.filename.clone(),
                                                                completed_bytes,
                                                                total_bytes: state.offer.total_bytes,
                                                                complete: false,
                                                            },
                                                        );
                                                    }
                                                    let _ = transfer_updates.send(transfer::TransferProgress {
                                                        transfer_id: state.offer.transfer_id.clone(),
                                                        origin_room_id: None,
                                                        filename: state.offer.filename.clone(),
                                                        direction: transfer::TransferDirection::Incoming,
                                                        phase: transfer::TransferPhase::Transferring,
                                                        completed_bytes,
                                                        total_bytes: state.offer.total_bytes,
                                                        provider_count: Some(state.providers.len()),
                                                        sha256: None,
                                                    });
                                                }
                                                if complete {
                                                    if let Some(finished) = downloads.remove(&pending.transfer_id) {
                                                        provider_peers_tx.send_modify(|snapshot| {
                                                            remove_provider_transfer_from_snapshot(snapshot, &pending.transfer_id);
                                                        });
                                                        finalizing.insert(finished.offer.transfer_id.clone());
                                                        finalizations.spawn(finish_download(downloads_dir.clone(), finished.offer,
                                                            finished.providers, finished.resume_files, finished.ciphertext));
                                                    }
                                                } else if let Some(state) = downloads.get_mut(&pending.transfer_id) {
                                                    start_next_batch(&mut swarm, state, &mut pending_requests);
                                                }
                                            }
                                            Err(error) => {
                                                warn!(%error, provider = %pending.provider, "provider response failed validation or disk write");
                                                retry_provider(&mut swarm, &mut downloads, &mut pending_requests, pending, &retry_context, "response validation or disk write failed");
                                            }
                                        }
                                    } else {
                                        let reason = if !provider_is_still_authorized {
                                            "provider authorization no longer valid"
                                        } else if response.error.is_some() {
                                            "provider rejected file request"
                                        } else {
                                            "response identity or chunk range mismatch"
                                        };
                                        retry_provider(&mut swarm, &mut downloads, &mut pending_requests, pending, &retry_context, reason);
                                    }
                                }
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::FileTransfer(request_response::Event::OutboundFailure {
                        request_id,
                        error, connection_id,
                        ..
                    })) => {
                        if let Some(mut pending) = pending_requests.remove(&request_id) {
                            // A request belongs to one connection. Losing that connection
                            // does not invalidate the provider on a surviving admitted route.
                            if matches!(error, request_response::OutboundFailure::ConnectionClosed)
                                && pending.progress.as_ref().is_some_and(|control| !control.retried_connection)
                                && let Some(state) = downloads.get(&pending.transfer_id)
                                && peer_is_allowed_for_offer(&pending.provider, &state.offer, matrix.is_some(), &active_room_peer_ids, &peer_directory)
                                && let Some(routes) = peer_connection_routes.get(&pending.provider)
                            {
                                let mut control = FileStreamControl::new(Instant::now());
                                control.retried_connection = true;
                                let alternate = routes.keys().copied().filter(|route| *route != connection_id && !intentionally_closed_routes.contains(route))
                                    .find_map(|route| {
                                        let request = file_batch_request(&state.offer, swarm.local_peer_id(), pending.first_chunk,
                                            pending.chunk_count, control.clone()).ok()?;
                                        let id = swarm.behaviour_mut().file_transfer.send_request_on_connection(&pending.provider, route, request)?;
                                        Some((id, route))
                                    });
                                if let Some((id, route)) = alternate {
                                    info!(transfer_id = %pending.transfer_id, provider = %pending.provider, first_chunk = pending.first_chunk,
                                        %connection_id, replacement = %route, "retrying file batch on surviving connection");
                                    pending.progress = Some(control);
                                    pending.started_at = Instant::now();
                                    pending_requests.insert(id, pending);
                                    continue;
                                }
                            }
                            if matches!(error, request_response::OutboundFailure::Timeout)
                                && release_timeout_alongside_live_batch(&mut downloads, &mut pending_requests, &pending, Instant::now()) {
                                continue;
                            }
                            let _ = download_updates.send(format!("Provider {} failed a file request ({error}); trying another provider.", pending.provider));
                            retry_provider(
                                &mut swarm,
                                &mut downloads,
                                &mut pending_requests,
                                pending,
                                &retry_context,
                                &format!("file request outbound failure: {error}"),
                            );
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(BehaviourEvent::FileTransfer(
                        request_response::Event::ResponseSent { request_id, .. }
                        | request_response::Event::InboundFailure { request_id, .. }
                    )) => { inventory_uploads.remove(&request_id); }
                    _ => {}
                }
            }
        }
    }

    if peer_directory_dirty
        && let Err(error) = peer_directory.save().await
    {
        warn!(%error, "could not flush peer directory during DHT worker shutdown");
    }
    if android {
        route_rx.close();
        match tokio::time::timeout(Duration::from_secs(5), android_tasks.join_next()).await {
            Ok(Some(Ok(()))) => {}
            Ok(result) => warn!(?result, "Android discovery stopped unexpectedly"),
            Err(_) => warn!("Android mapping cleanup timed out; finite leases will expire"),
        }
    }
    if let Some(mappings) = upnp_mappings.as_ref() {
        mappings.remove_owned_mappings().await;
    }
    drop(swarm);
    if let Some(completed) = shutdown_ack {
        let _ = completed.send(());
    }
    Ok(())
}


fn restrict_data_directory_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("could not restrict permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Return this data directory's stable libp2p Peer ID. Matrix's encrypted
/// fallback receiver uses the same identity as the P2P worker to select its
/// recipient-specific PQC envelope.
pub async fn local_peer_id(data_dir: &Path) -> Result<String> {
    Ok(load_or_create_identity(data_dir).await?.public().to_peer_id().to_string())
}

/// Serialize sequence allocation within this process. The sequence file is
/// atomically replaced and synced before a signed event is returned, so every
/// announcement from this device has a durable, strictly increasing revision.
static ANNOUNCEMENT_SEQUENCE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn next_persisted_announcement_sequence(data_dir: &Path) -> Result<u64> {
    let _guard = ANNOUNCEMENT_SEQUENCE_LOCK.lock().await;
    tokio::fs::create_dir_all(data_dir).await
        .context("create peer data directory for discovery sequence")?;
    let path = data_dir.join("discovery-sequence");
    let (previous, committed_len) = match tokio::fs::read_to_string(&path).await {
        Ok(contents) => {
            // Keep only newline-terminated journal entries. A crash during the
            // final append may leave a partial tail, which is discarded below.
            let committed_len = if contents.ends_with('\n') {
                contents.len()
            } else {
                contents.rfind('\n').map(|index| index + 1).unwrap_or(0)
            };
            let mut maximum = 0_u64;
            for line in contents[..committed_len].lines() {
                let value = line.trim().parse::<u64>()
                    .context("persisted discovery-sequence journal contains an invalid committed line")?;
                maximum = maximum.max(value);
            }
            (maximum, committed_len as u64)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => (0, 0),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let wall_clock = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)
        .context("system clock is before the Unix epoch")?.as_nanos())
        .context("discovery sequence exceeds u64")?;
    let sequence = wall_clock.max(previous.saturating_add(1));
    let mut file = tokio::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).await
        .with_context(|| format!("open durable sequence journal {}", path.display()))?;
    file.set_len(committed_len).await.context("truncate an incomplete discovery-sequence journal tail")?;
    file.seek(std::io::SeekFrom::Start(committed_len)).await
        .context("seek to end of durable discovery-sequence journal")?;
    let line = format!("{sequence}\n");
    file.write_all(line.as_bytes()).await.context("append durable discovery sequence")?;
    file.sync_all().await.context("sync durable discovery sequence")?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .context("restrict discovery sequence journal permissions")?;
        std::fs::File::open(data_dir)
            .and_then(|directory| directory.sync_all())
            .context("sync peer data directory after discovery sequence update")?;
    }
    Ok(sequence)
}

/// Exercise the real mobile selector, signer, receiver and SDK status without
/// sending synthetic identities or addresses to a homeserver.
#[cfg(any(test, feature = "stress-core"))]
pub(crate) fn check_mobile_discovery_transitions() -> Result<()> {
    let identity = Keypair::generate_ed25519();
    let pqc = PqcIdentity::generate()?;
    let peer = identity.public().to_peer_id();
    let relay = libp2p::PeerId::random();
    let user = "@mobile:example.org";
    let direct = android_direct_candidates(Ipv4Addr::new(203, 0, 113, 7), 4001, peer);
    let circuit = format!("/ip4/203.0.113.4/tcp/4001/p2p/{relay}/p2p-circuit/p2p/{peer}");
    for relay_only in [false, true] {
        let mobile = WorkerNetwork::Mobile { loopback_only: false, relay_only };
        let (sent, observed) = watch::channel(None);
        let mut publication = DiscoveryPublication { sent, retry: false };
        let initial = if relay_only { vec![circuit.clone()] } else { direct.clone() };
        for (index, routes) in [vec![], initial, vec![], vec![circuit.clone()]].into_iter().enumerate() {
            let kind = mobile.discovery_kind(&routes).context("missing mobile discovery kind")?;
            let body = discovery::create_announcement_with_pqc_and_relay_load_sequence(
                &identity, user, kind, routes.clone(), true, None,
                Some(&pqc.announcement_capability()), index as u64 + 1,
            )?;
            let verified = discovery::verify_announcement_details(&body, user)
                .context("mobile discovery verification failed")?;
            let envelope: serde_json::Value = serde_json::from_str(
                body.strip_prefix(discovery::ANNOUNCEMENT_PREFIX).context("missing prefix")?,
            )?;
            let payload = &envelope["payload"];
            if verified.addresses != routes
                || verified.kind != discovery::AnnouncementKind::Announce
                || (index % 2 == 0 && (payload["kind"] != "admission" || payload.get("addresses").is_some()))
                || (index % 2 == 1 && (payload["kind"] != "announce" || routes.is_empty()))
            {
                bail!("invalid discovery event at mobile transition {index}");
            }
            publication.confirm(&routes);
            if *observed.borrow() != Some(routes.len() as u32) {
                bail!("SDK discovery count mismatch at mobile transition {index}");
            }
        }
    }
    Ok(())
}

/// Create and immediately verify a signed room announcement using the
/// persistent identity of a stress node. This ensures the live-network
/// harness exercises the exact origin signature parser used in production.
#[cfg(feature = "swarm-stress")]
pub async fn stress_create_signed_room_announcement(
    data_dir: &Path,
    matrix_user_id: &str,
    addresses: Vec<String>,
    relay_server_enabled: bool,
) -> Result<discovery::VerifiedAnnouncement> {
    let identity = load_or_create_identity(data_dir).await?;
    let sequence = next_persisted_announcement_sequence(data_dir).await?;
    let body = discovery::create_announcement_with_pqc_and_relay_load_sequence(
        &identity,
        matrix_user_id,
        "announce",
        addresses,
        relay_server_enabled,
        None,
        None,
        sequence,
    ).context("create signed stress room announcement")?;
    let verified = discovery::verify_announcement_details(&body, matrix_user_id)
        .context("verify signed stress room announcement")?;
    if verified.addresses.is_empty() {
        bail!("signed stress route announcement has no addresses");
    }
    Ok(verified)
}

async fn load_or_create_identity(data_dir: &Path) -> Result<Keypair> {
    crate::mobile_identity::require_unprotected(data_dir)?;
    let path = data_dir.join(crate::mobile_identity::PEER_FILE);
    match tokio::fs::read(&path).await {
        Ok(bytes) => Keypair::from_protobuf_encoding(&bytes)
            .context("saved libp2p identity is invalid; preserve this file to retain the peer ID"),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let identity = Keypair::generate_ed25519();
            let encoded = identity.to_protobuf_encoding()
                .context("could not encode new libp2p identity")?;
            let temporary = path.with_extension(format!("key.{}.tmp", uuid::Uuid::new_v4()));
            tokio::fs::write(&temporary, encoded).await
                .context("could not persist new libp2p identity")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Err(error) = std::fs::set_permissions(
                    &temporary,
                    std::fs::Permissions::from_mode(0o600),
                ) {
                    let _ = tokio::fs::remove_file(&temporary).await;
                    return Err(error).context("could not restrict libp2p identity file permissions");
                }
            }
            tokio::fs::rename(&temporary, &path).await
                .context("could not atomically install libp2p identity")?;
            info!(peer_id = %identity.public().to_peer_id(), "created persistent libp2p identity");
            Ok(identity)
        }
        Err(error) => Err(error).context("could not read persistent libp2p identity"),
    }
}

struct RelayTopologyContext<'a> {
    accepted: &'a HashSet<libp2p::PeerId>,
    relay_addresses: &'a HashMap<libp2p::PeerId, Multiaddr>,
    peer_health: &'a HashMap<String, PeerHealth>,
    relay_load_by_peer: &'a HashMap<libp2p::PeerId, discovery::RelayLoad>,
    relay_throughput_by_peer: &'a HashMap<libp2p::PeerId, RelayThroughputSample>,
    now: u64,
    relay_load: Option<discovery::RelayLoad>,
    local_peer_id: libp2p::PeerId,
    max_announced_relays: usize,
    nat_is_public: bool,
    matrix: Option<&'a MatrixController>,
    identity: &'a Keypair,
    pqc_identity: &'a PqcIdentity,
    relay_server_enabled: bool,
}

// Per worker generation. A failed send must not erase a previous successful
// lease (needed for shutdown), nor defer retries until the five-minute refresh.
struct DiscoveryPublication {
    sent: watch::Sender<Option<u32>>,
    retry: bool,
}

impl DiscoveryPublication {
    fn has_sent(&self) -> bool {
        self.sent.borrow().is_some()
    }

    fn confirm(&mut self, routes: &[String]) {
        self.sent.send_replace(Some(routes.len() as u32));
        self.retry = false;
    }
}

struct RelayTopologyState<'a> {
    current_announcement_addresses: &'a mut Vec<String>,
    network: WorkerNetwork,
    direct_candidates: &'a [String],
    last_public_direct_address: Option<&'a (String, u64)>,
    active_relay_peer: &'a mut Option<libp2p::PeerId>,
    active_relay_address: &'a mut Option<Multiaddr>,
    bootstrap_address_tx: &'a watch::Sender<Option<String>>,
    publication: &'a mut DiscoveryPublication,
}

/// Keep the local active relay and signed room announcement synchronized with
/// the best accepted reservations. The announcement contains an ordered list,
/// providing a primary circuit address plus independent standby relay routes.
async fn refresh_relay_topology(
    context: RelayTopologyContext<'_>,
    state: RelayTopologyState<'_>,
) -> Result<bool> {
    let RelayTopologyContext {
        accepted,
        relay_addresses,
        peer_health,
        relay_load_by_peer,
        relay_throughput_by_peer,
        now,
        relay_load,
        local_peer_id,
        max_announced_relays,
        nat_is_public,
        matrix,
        identity,
        pqc_identity,
        relay_server_enabled,
    } = context;
    let RelayTopologyState {
        current_announcement_addresses,
        network,
        direct_candidates,
        last_public_direct_address,
        active_relay_peer,
        active_relay_address,
        bootstrap_address_tx,
        publication,
    } = state;
    let routes = select_relay_routes(
        accepted,
        relay_addresses,
        peer_health,
        relay_load_by_peer,
        relay_throughput_by_peer,
        now,
        max_announced_relays,
    );
    let circuit_addresses = relay_circuit_addresses(&routes, local_peer_id);
    let next_primary_peer = routes.first().map(|(peer_id, _)| *peer_id);
    let next_primary_address = circuit_addresses.first().cloned();
    let primary_changed = *active_relay_peer != next_primary_peer
        || *active_relay_address != next_primary_address;

    *active_relay_peer = next_primary_peer;
    *active_relay_address = next_primary_address;

    let mut announcement_changed = false;
    if !nat_is_public {
        let next_announcement_addresses = announcement_addresses_with_direct_fallback(
            &circuit_addresses,
            direct_candidates,
            last_public_direct_address,
            now,
        );
        let changed = *current_announcement_addresses != next_announcement_addresses;
        // Even if Matrix is unavailable, subsequent refreshes must use the
        // current topology, never the last successfully published routes.
        *current_announcement_addresses = next_announcement_addresses;
        if let Some(controller) = matrix
            && (changed || publication.retry || !publication.has_sent())
        {
            if let Some(kind) = network.discovery_kind(current_announcement_addresses) {
                publication.retry = true;
                publish_peer_announcement(
                    controller,
                    identity,
                    pqc_identity,
                    kind,
                    current_announcement_addresses.clone(),
                    relay_server_enabled,
                    relay_load,
                ).await.context("publish distributed relay route set")?;
                publication.confirm(current_announcement_addresses);
                announcement_changed = true;
            } else if changed {
                tracing::debug!("deferred discovery publication: last P2P route lost");
            }
        }
        let _ = bootstrap_address_tx.send(
            circuit_addresses.first().map(ToString::to_string)
                .or_else(|| last_public_direct_address
                    .filter(|(_, expires_at)| now < *expires_at)
                    .map(|(address, _)| address.clone()))
                .or_else(|| direct_candidates.first().cloned()),
        );
    }

    if primary_changed || announcement_changed {
        let selected_relays = routes.iter()
            .map(|(peer_id, _)| peer_id.to_string())
            .collect::<Vec<_>>();
        info!(
            ?selected_relays,
            primary_relay = ?active_relay_peer,
            published_routes = current_announcement_addresses.len(),
            "reconciled distributed Circuit Relay v2 topology"
        );
    }
    Ok(primary_changed || announcement_changed)
}

async fn publish_peer_announcement_if_online(
    matrix: Option<&MatrixController>,
    identity: &Keypair,
    pqc_identity: &PqcIdentity,
    kind: &str,
    addresses: Vec<String>,
    relay_server_enabled: bool,
    relay_load: Option<discovery::RelayLoad>,
) -> Result<()> {
    match matrix {
        Some(matrix) => publish_peer_announcement(
            matrix,
            identity,
            pqc_identity,
            kind,
            addresses,
            relay_server_enabled,
            relay_load,
        ).await,
        None => Ok(()),
    }
}

async fn publish_peer_announcement(
    matrix: &MatrixController,
    identity: &Keypair,
    pqc_identity: &PqcIdentity,
    kind: &str,
    addresses: Vec<String>,
    relay_server_enabled: bool,
    relay_load: Option<discovery::RelayLoad>,
) -> Result<()> {
    if kind == "admission" {
        tracing::debug!("no current P2P route: publishing signed admission only");
    }
    let pqc_capability = matches!(kind, "announce" | "admission")
        .then(|| pqc_identity.announcement_capability());
    let sequence = next_persisted_announcement_sequence(&matrix.data_dir()).await?;
    let message = discovery::create_announcement_with_pqc_and_relay_load_sequence(
        identity,
        &matrix.user_id(),
        kind,
        addresses,
        relay_server_enabled,
        relay_load,
        pqc_capability.as_deref(),
        sequence,
    )?;
    matrix.send_dht_announcement(&message).await
}

fn promote_to_server(swarm: &mut libp2p::Swarm<Behaviour>) {
    // Routing participation is independent of verified direct reachability.
    info!(peer_id = %swarm.local_peer_id(), "promoting Kademlia to server mode");
    swarm.behaviour_mut().kademlia.set_mode(Some(kad::Mode::Server));
}

fn queue_pending_provider(
    pending_providers: &mut Vec<(String, u8)>,
    provider: (String, u8),
) -> bool {
    if pending_providers.contains(&provider) {
        return false;
    }
    if pending_providers.len() >= MAX_PENDING_PROVIDER_PUBLICATIONS {
        warn!(
            digest = %provider.0,
            protocol_version = provider.1,
            "pending Kademlia provider publication queue is full"
        );
        return false;
    }
    pending_providers.push(provider);
    true
}

fn publish_pending_providers(
    swarm: &mut libp2p::Swarm<Behaviour>,
    pending_providers: &mut Vec<ProviderContentKey>,
    pending_queries: &mut HashMap<kad::QueryId, ProviderContentKey>,
    states: &mut HashMap<ProviderContentKey, ProviderPublicationState>,
    topology_generation: u64,
) {
    let now = Instant::now();
    let available = MAX_ACTIVE_PROVIDER_PUBLICATION_QUERIES.saturating_sub(pending_queries.len()).min(MAX_PROVIDER_PUBLICATION_BATCH);
    if available == 0 || swarm.connected_peers().next().is_none() { return; }
    pending_providers.retain(|key| states.get(key).is_some_and(|state| matches!(state.phase, ProviderPublicationPhase::Queued | ProviderPublicationPhase::Backoff)));
    pending_providers.sort_by_key(|key| states.get(key).map(|state| state.queued_at));
    let ready: Vec<_> = pending_providers.iter().filter(|key| states.get(*key).is_some_and(|state| state.retry_at <= now)).take(available).cloned().collect();
    pending_providers.retain(|key| !ready.contains(key));
    for key in ready {
        let Some(state) = states.get_mut(&key) else { continue; };
        match swarm.behaviour_mut().kademlia.start_providing(provider_key(&key.0, key.1)) {
            Ok(query) => {
                state.started(now, topology_generation);
                info!(?query, digest = %key.0, protocol_version = key.1, "announced queued file provider in Kademlia");
                pending_queries.insert(query, key);
            }
            Err(error) => {
                state.failed(now, error.to_string());
                warn!(%error, digest = %key.0, protocol_version = key.1, "provider publication retained for retry");
                queue_pending_provider(pending_providers, key);
            }
        }
    }
}

fn retire_standalone_discovery(
    swarm: &mut libp2p::Swarm<Behaviour>, transfer_id: &str,
    states: &mut HashMap<String, ProviderDiscoveryState>,
    pending: &mut HashMap<kad::QueryId, (FileOffer, HashSet<libp2p::PeerId>)>,
) {
    states.remove(transfer_id);
    let retired: Vec<_> = pending.iter().filter_map(|(id, (offer, _))| (offer.transfer_id == transfer_id).then_some(*id)).collect();
    for id in retired {
        pending.remove(&id);
        finish_kad_query(swarm, id);
    }
}

fn complete_standalone_discovery(
    states: &mut HashMap<String, ProviderDiscoveryState>,
    outcomes: &mut VecDeque<(String, String)>,
    updates: &transfer::TransferUpdateHub,
    offer: &FileOffer, count: usize, error: Option<String>, now: Instant,
) {
    let Some(state) = states.get_mut(&offer.transfer_id) else { return; };
    let reason = error.clone().unwrap_or_else(|| "lookup returned no authorized providers".to_owned());
    if count == 0 && state.retry(now, reason.clone()) {
        tracing::debug!(transfer_id = %offer.transfer_id, attempts = state.attempts, %reason, "retrying Kademlia availability query");
        return;
    }
    let attempts = state.attempts;
    let rpc = state.rpc.map(|(requests, successes, failures)| {
        format!("requests={requests} successes={successes} failures={failures}")
    }).unwrap_or_else(|| "no terminal RPC statistics".to_owned());
    states.remove(&offer.transfer_id);
    if outcomes.len() >= 128 { outcomes.pop_front(); }
    outcomes.push_back((offer.transfer_id.clone(), format!("terminal attempts={attempts} authorized_providers={count} {rpc} error={error:?}")));
    tracing::info!(transfer_id = %offer.transfer_id, count, attempts, ?error, "Kademlia availability query completed");
    let _ = updates.send(transfer::TransferProgress {
        transfer_id: offer.transfer_id.clone(), origin_room_id: offer.origin_room_id.clone(),
        filename: offer.filename.clone(), direction: transfer::TransferDirection::Incoming,
        phase: if count > 0 { transfer::TransferPhase::Available }
            else if error.is_some() { transfer::TransferPhase::DiscoveryFailed }
            else { transfer::TransferPhase::Unavailable },
        completed_bytes: 0, total_bytes: offer.total_bytes, provider_count: Some(count), sha256: None,
    });
}

/// Record a provider's end-to-end response rate using an exponentially weighted average.
fn record_provider_throughput(
    throughput: &mut HashMap<libp2p::PeerId, ProviderThroughput>,
    provider: libp2p::PeerId,
    transferred_bytes: u64,
    elapsed: Duration,
) {
    if transferred_bytes == 0 {
        return;
    }
    let sample_seconds = elapsed.as_secs_f64().max(0.001);
    let sample_rate = transferred_bytes as f64 / sample_seconds;
    if !sample_rate.is_finite() || sample_rate <= 0.0 {
        return;
    }

    let performance = throughput.entry(provider).or_default();
    performance.ewma_bytes_per_second = if performance.samples == 0 {
        sample_rate
    } else {
        performance.ewma_bytes_per_second * (1.0 - PROVIDER_THROUGHPUT_EWMA_ALPHA)
            + sample_rate * PROVIDER_THROUGHPUT_EWMA_ALPHA
    };
    performance.samples = performance.samples.saturating_add(1);
}

/// Calculate all provider windows once per scheduling pass. This keeps larger
/// swarms linear after the one-time throughput sort.
fn adaptive_provider_request_limits(
    providers: &[libp2p::PeerId],
    throughput: &HashMap<libp2p::PeerId, ProviderThroughput>,
) -> HashMap<libp2p::PeerId, usize> {
    let mut known_rates = providers.iter()
        .filter_map(|peer| throughput.get(peer))
        .filter(|sample| sample.samples > 0 && sample.ewma_bytes_per_second.is_finite())
        .map(|sample| sample.ewma_bytes_per_second)
        .filter(|sample| *sample > 0.0)
        .collect::<Vec<_>>();
    known_rates.sort_by(|left, right| left.total_cmp(right));
    let median_rate = if known_rates.is_empty() {
        1.0
    } else if known_rates.len() % 2 == 0 {
        let middle = known_rates.len() / 2;
        (known_rates[middle - 1] + known_rates[middle]) / 2.0
    } else {
        known_rates[known_rates.len() / 2]
    }.max(1.0);

    providers.iter().map(|provider| {
        let Some(performance) = throughput.get(provider) else {
            // Do not begin at one request: that measures RTT as though it were
            // provider capacity and can create a self-reinforcing low-rate window.
            return (*provider, INITIAL_PROVIDER_IN_FLIGHT_REQUESTS);
        };

        // Each successful batch opens one more slot. This additive ramp is
        // deliberately independent of the per-request rate estimate: request
        // completion time includes RTT, so using that estimate as the sole
        // controller deadlocks a single-provider transfer at one batch in flight.
        let ramp_window = INITIAL_PROVIDER_IN_FLIGHT_REQUESTS
            .saturating_add(performance.samples.min(
                (MAX_PROVIDER_IN_FLIGHT_REQUESTS - INITIAL_PROVIDER_IN_FLIGHT_REQUESTS) as u32,
            ) as usize)
            .min(MAX_PROVIDER_IN_FLIGHT_REQUESTS);

        let rate = performance.ewma_bytes_per_second.max(0.0);
        if rate == 0.0 || !rate.is_finite() {
            return (*provider, ramp_window);
        }

        // Keep the existing relative-provider and bandwidth-delay heuristics as
        // accelerators for providers which demonstrate high throughput. They can
        // raise the ramped window, but a low per-request sample can never lower it.
        let relative_rate = rate / median_rate;
        let relative_limit = if relative_rate < 1.5 {
            1
        } else {
            2 + (relative_rate / 1.5).log2().floor() as usize
        };
        let batch_bytes = transfer::CHUNK_SIZE as f64 * MAX_BATCH_CHUNKS as f64;
        let bandwidth_limit = (rate * PROVIDER_TARGET_BUFFER_SECS / batch_bytes)
            .ceil()
            .max(1.0) as usize;
        (
            *provider,
            ramp_window
                .max(relative_limit)
                .max(bandwidth_limit)
                .clamp(INITIAL_PROVIDER_IN_FLIGHT_REQUESTS, MAX_PROVIDER_IN_FLIGHT_REQUESTS),
        )
    }).collect()
}

fn next_available_provider_offset(
    providers: &[libp2p::PeerId],
    provider_index: usize,
    active_by_provider: &HashMap<libp2p::PeerId, usize>,
    request_limits: &HashMap<libp2p::PeerId, usize>,
) -> Option<usize> {
    if providers.is_empty() {
        return None;
    }
    (0..providers.len())
        .map(|offset| (provider_index + offset) % providers.len())
        .find(|index| {
            let provider = providers[*index];
            let active = active_by_provider.get(&provider).copied().unwrap_or(0);
            active < request_limits.get(&provider).copied().unwrap_or(1)
        })
}

fn file_request_budget_available(worker_requests: usize, transfer_requests: usize) -> bool {
    worker_requests < MAX_WORKER_IN_FLIGHT_REQUESTS
        && transfer_requests < MAX_TRANSFER_IN_FLIGHT_REQUESTS
}

fn file_batch_request(
    offer: &FileOffer, local_peer: &libp2p::PeerId, first_chunk: u32, chunk_count: u32,
    progress: FileStreamControl,
) -> Result<FileRequest> {
    Ok(FileRequest {
        progress: Some(progress), protocol_version: offer.protocol_version,
        sha256: offer.sha256.clone(), transfer_id: offer.transfer_id.clone(),
        capability_b64: pqc::capability_for_file_request(offer)?,
        recipient_peer_id: if offer.protocol_version == 4 { local_peer.to_string() } else { String::new() },
        first_chunk, chunk_count,
    })
}

fn dispatch_file_batch(
    files: &mut request_response::Behaviour<FileTransferCodec>,
    peer: &libp2p::PeerId, preferred: Option<ConnectionId>, request: FileRequest, addresses: Vec<Multiaddr>,
) -> request_response::OutboundRequestId {
    if let Some(connection) = preferred
        && let Some(id) = files.send_request_on_connection(peer, connection, request.clone()) {
        return id;
    }
    files.send_request_with_addresses(peer, request, addresses)
}

fn start_next_batch(
    swarm: &mut libp2p::Swarm<Behaviour>,
    state: &mut DownloadState,
    pending: &mut HashMap<request_response::OutboundRequestId, PendingFileRequest>,
) {
    if state.providers.is_empty() {
        return;
    }

    let request_limits = adaptive_provider_request_limits(
        &state.providers,
        &state.provider_throughput,
    );
    let mut active_by_provider = HashMap::<libp2p::PeerId, usize>::new();
    let mut active_for_transfer = 0;
    // Count the worker's requests to this peer across all concurrent downloads.
    for request in pending.values() {
        *active_by_provider.entry(request.provider).or_default() += 1;
        if request.transfer_id == state.offer.transfer_id {
            if request.progress.as_ref().is_some_and(|control| control.recovery_probe) { return; }
            active_for_transfer += 1;
        }
    }

    // A rotating provider cursor retains access to all discovered seeders,
    // while aggregate request budgets prevent one retry wave from opening
    // every missing chunk's stream at once.
    while file_request_budget_available(pending.len(), active_for_transfer)
        && let Some(provider_offset) = next_available_provider_offset(
        &state.providers,
        state.provider_index,
        &active_by_provider,
        &request_limits,
    ) {
        let provider = state.providers[provider_offset];

        let Some(first_chunk) = (state.next_chunk..state.offer.total_chunks)
            .chain(0..state.next_chunk)
            .find(|index| !state.received_chunks[*index as usize] && !state.in_flight_chunks.contains(index))
        else {
            break;
        };
        let mut chunk_count = 0_u32;
        while chunk_count < MAX_BATCH_CHUNKS
            && first_chunk + chunk_count < state.offer.total_chunks
            && !state.received_chunks[(first_chunk + chunk_count) as usize]
            && !state.in_flight_chunks.contains(&(first_chunk + chunk_count))
        {
            chunk_count += 1;
        }
        if chunk_count == 0 {
            break;
        }

        let progress = FileStreamControl::new(Instant::now());
        let request = match file_batch_request(&state.offer, swarm.local_peer_id(), first_chunk, chunk_count, progress.clone()) {
            Ok(request) => request,
            Err(error) => {
                warn!(transfer_id = %state.offer.transfer_id, %error, "could not prepare file request");
                return;
            }
        };
        let addresses = state.provider_addresses.get(&provider).cloned().unwrap_or_default();
        let preferred = state.provider_throughput.get(&provider).and_then(|sample| sample.last_verified_connection);
        let request_id = dispatch_file_batch(&mut swarm.behaviour_mut().file_transfer, &provider, preferred, request, addresses);
        pending.insert(request_id, PendingFileRequest {
            progress: Some(progress),
            transfer_id: state.offer.transfer_id.clone(),
            provider,
            first_chunk,
            chunk_count,
            started_at: Instant::now(),
        });
        *active_by_provider.entry(provider).or_default() += 1;
        active_for_transfer += 1;
        for index in first_chunk..first_chunk + chunk_count {
            state.in_flight_chunks.insert(index);
        }
        state.provider_index = (provider_offset + 1) % state.providers.len();
        state.next_chunk = first_chunk + chunk_count;
    }
}


fn completed_plaintext_bytes(offer: &FileOffer, received: &[bool]) -> u64 {
    received.iter().enumerate().filter(|(_, done)| **done).fold(0_u64, |total, (index, _)| {
        let offset = (index as u64).saturating_mul(transfer::CHUNK_SIZE as u64);
        total.saturating_add(offer.total_bytes.saturating_sub(offset).min(transfer::CHUNK_SIZE as u64))
    })
}

async fn accept_download_batch(
    state: &mut DownloadState,
    pending: &PendingFileRequest,
    chunks: &[EncryptedChunk],
) -> Result<bool> {
    if chunks.len() != pending.chunk_count as usize {
        bail!("provider returned an incomplete chunk batch");
    }

    let mut newly_received = Vec::<usize>::new();
    let mut newly_received_bytes = 0_u64;
    let mut processing_error = None;

    for (offset, chunk) in chunks.iter().enumerate() {
        let result: Result<()> = async {
            let expected_index = pending.first_chunk + offset as u32;
            if chunk.index != expected_index {
                bail!("provider returned chunks out of order");
            }
            let index = chunk.index as usize;
            let ciphertext = transfer::validate_offer_chunk(&state.offer, chunk)?;

            if matches!(state.offer.protocol_version, 3 | 4) {
                let plaintext = transfer::decrypt_p2p_chunk(&state.offer, chunk.index, &ciphertext)?;
                let plaintext_len = plaintext.len() as u64;
                let plaintext_offset = (chunk.index as u64)
                    .checked_mul(transfer::CHUNK_SIZE as u64)
                    .context("plaintext chunk offset overflow")?;
                let resume = state.resume_files.as_mut()
                    .context("streaming transfer has no disk-backed resume state")?;
                resume_store::write_chunk(&resume.partial_path, plaintext_offset, &plaintext).await?;
                if !state.received_chunks[index] {
                    state.received_chunks[index] = true;
                    resume.received_chunks[index] = true;
                    newly_received.push(index);
                    newly_received_bytes = newly_received_bytes.saturating_add(plaintext_len);
                }
            } else {
                if state.ciphertext.is_none() {
                    let capacity = usize::try_from(state.offer.encrypted_bytes)
                        .context("encrypted P2P file size does not fit this platform")?;
                    state.ciphertext = Some(vec![0_u8; capacity]);
                }
                if !state.received_chunks[index] {
                    let buffer_offset = index.checked_mul(transfer::CHUNK_SIZE)
                        .context("ciphertext chunk offset overflow")?;
                    let end = buffer_offset.checked_add(ciphertext.len())
                        .context("ciphertext chunk end overflow")?;
                    let destination = state.ciphertext.as_mut()
                        .and_then(|buffer| buffer.get_mut(buffer_offset..end))
                        .context("provider chunk exceeds the v2 ciphertext buffer")?;
                    destination.copy_from_slice(&ciphertext);
                    state.received_chunks[index] = true;
                    newly_received.push(index);
                }
            }
            state.in_flight_chunks.remove(&chunk.index);
            Ok(())
        }.await;

        if let Err(error) = result {
            processing_error = Some(error);
            break;
        }
    }

    if let Some(resume) = state.resume_files.as_mut() {
        let previous_unsaved_bytes = resume.unsaved_bytes;
        resume.unsaved_bytes = resume.unsaved_bytes.saturating_add(newly_received_bytes);
        let all_chunks_received = state.received_chunks.iter().all(|received| *received);
        let checkpoint_due = resume.unsaved_bytes >= resume_store::checkpoint_threshold_bytes()
            || all_chunks_received
            || processing_error.is_some();
        if checkpoint_due
            && let Err(error) = resume_store::save_progress(&state.offer, resume).await
        {
            // Do not claim a chunk is resumably complete unless its bitmap was
            // durably committed. The authenticated bytes remain safe to request again.
            for index in newly_received {
                state.received_chunks[index] = false;
                resume.received_chunks[index] = false;
            }
            resume.unsaved_bytes = previous_unsaved_bytes;
            state.next_chunk = state.received_chunks.iter().position(|received| !received)
                .unwrap_or(state.offer.total_chunks as usize) as u32;
            return Err(error);
        }
    }

    state.next_chunk = state.received_chunks.iter().position(|received| !received)
        .unwrap_or(state.offer.total_chunks as usize) as u32;

    if let Some(error) = processing_error {
        return Err(error);
    }
    Ok(state.received_chunks.iter().all(|received| *received))
}

fn release_failed_provider<K: Eq + std::hash::Hash>(
    state: &mut DownloadState,
    pending: &mut HashMap<K, PendingFileRequest>,
    failed_provider: libp2p::PeerId,
    failed_range: (u32, u32),
) {
    for index in failed_range.0..failed_range.0.saturating_add(failed_range.1) {
        state.in_flight_chunks.remove(&index);
    }
    state.providers.retain(|provider| *provider != failed_provider);
    state.provider_addresses.remove(&failed_provider);
    state.provider_throughput.remove(&failed_provider);

    // Requests from this peer may cover disjoint batches. Release every one
    // before scheduling the missing chunks against the remaining providers.
    let cancelled: Vec<(u32, u32)> = pending.values()
        .filter(|request| request.transfer_id == state.offer.transfer_id && request.provider == failed_provider)
        .map(|request| (request.first_chunk, request.chunk_count))
        .collect();
    for (first_chunk, chunk_count) in &cancelled {
        for index in *first_chunk..first_chunk.saturating_add(*chunk_count) {
            state.in_flight_chunks.remove(&index);
        }
    }
    pending.retain(|_, request| {
        let keep = !(request.transfer_id == state.offer.transfer_id && request.provider == failed_provider);
        if !keep { request.abort(); }
        keep
    });
    state.next_chunk = 0;
}

fn next_provider_discovery_attempt(attempt: u8) -> Option<u8> {
    attempt.checked_add(1).filter(|next| *next <= MAX_LOOKUP_RETRIES)
}

#[cfg(test)]
#[test]
fn provider_exhaustion_rediscovery_is_bounded() {
    assert_eq!(next_provider_discovery_attempt(0), Some(1));
    assert_eq!(next_provider_discovery_attempt(MAX_LOOKUP_RETRIES - 1), Some(MAX_LOOKUP_RETRIES));
    assert_eq!(next_provider_discovery_attempt(MAX_LOOKUP_RETRIES), None);
    assert_eq!(next_provider_discovery_attempt(u8::MAX), None);
}

fn file_request_is_stalled(request: &PendingFileRequest, now: Instant, timeout: Duration) -> bool {
    let Some(stage) = request.progress.as_ref().and_then(|progress| progress.stage.lock().ok()) else {
        return now.saturating_duration_since(request.started_at) >= timeout;
    };
    let limit = match stage.0 {
        InventoryStreamStage::Negotiating => FILE_NEGOTIATION_STALL_TIMEOUT,
        InventoryStreamStage::ResponseDecoded => return false,
        _ => timeout,
    };
    now.saturating_duration_since(stage.1) >= limit
}

fn file_request_stage(request: &PendingFileRequest, now: Instant) -> String {
    request.progress.as_ref().and_then(|progress| progress.stage.lock().ok())
        .map(|state| format!("stage={:?} stage_age_ms={} connection={:?} handler_queued={} handler_negotiating={}",
            state.0, now.saturating_duration_since(state.1).as_millis(), state.2, state.3, state.4))
        .unwrap_or_else(|| "stage=unknown".to_owned())
}

fn stalled_provider_requests(
    pending: impl IntoIterator<Item = PendingFileRequest>,
    now: Instant,
    timeout: Duration,
) -> Vec<PendingFileRequest> {
    let mut stalled = HashMap::<(String, libp2p::PeerId), PendingFileRequest>::new();
    for request in pending {
        if !file_request_is_stalled(&request, now, timeout) {
            continue;
        }
        let key = (request.transfer_id.clone(), request.provider);
        let replace = stalled.get(&key)
            .is_none_or(|existing| request.started_at < existing.started_at);
        if replace {
            stalled.insert(key, request);
        }
    }
    stalled.into_values().collect()
}

// One expired substream is not proof that all concurrent batches failed.
fn release_timeout_alongside_live_batch<K: Eq + std::hash::Hash>(
    downloads: &mut HashMap<String, DownloadState>,
    pending: &mut HashMap<K, PendingFileRequest>,
    failed: &PendingFileRequest,
    now: Instant,
) -> bool {
    let Some(state) = downloads.get_mut(&failed.transfer_id) else { return false; };
    let live_sibling = pending.values().any(|other| {
        other.transfer_id == failed.transfer_id && other.provider == failed.provider
            && other.first_chunk != failed.first_chunk
            && other.progress.as_ref().and_then(|control| control.stage.lock().ok()).is_some_and(|stage|
                matches!(stage.0, InventoryStreamStage::ReceivingResponseBytes | InventoryStreamStage::ResponseDecoded)
                    && now.saturating_duration_since(stage.1) < P2P_REQUEST_STALL_TIMEOUT)
    });
    if !live_sibling { return false; }
    failed.abort();
    pending.retain(|_, other| !(other.transfer_id == failed.transfer_id
        && other.provider == failed.provider && other.first_chunk == failed.first_chunk));
    for index in failed.first_chunk..failed.first_chunk.saturating_add(failed.chunk_count) {
        state.in_flight_chunks.remove(&index);
    }
    state.next_chunk = state.next_chunk.min(failed.first_chunk);
    true
}

fn retry_provider(
    swarm: &mut libp2p::Swarm<Behaviour>,
    downloads: &mut HashMap<String, DownloadState>,
    pending: &mut HashMap<request_response::OutboundRequestId, PendingFileRequest>,
    failed_request: PendingFileRequest,
    context: &RetryProviderContext,
    reason: &str,
) {
    let transfer_id = failed_request.transfer_id.as_str();
    let failed_provider = failed_request.provider;
    if let Some(state) = downloads.get_mut(transfer_id) {
        warn!(%transfer_id, provider = %failed_provider, first_chunk = failed_request.first_chunk,
            chunk_count = failed_request.chunk_count, verified_chunks = state.received_chunks.iter().filter(|done| **done).count(),
            stage = %file_request_stage(&failed_request, Instant::now()), %reason, "retiring file provider");
        context.record_file_failure(&failed_request, reason);
        failed_request.abort();
        let failed_key = ((state.offer.sha256.clone(), state.offer.protocol_version), state.offer.transfer_id.clone(), failed_provider);
        let failures = &mut swarm.behaviour_mut().route_policy.failed_content_providers;
        if failures.len() >= MAX_FAILED_PROVIDER_KEYS && !failures.contains_key(&failed_key)
            && let Some(oldest) = failures.iter().min_by_key(|(_, until)| **until).map(|(key, _)| key.clone()) {
            failures.remove(&oldest);
        }
        failures.insert(failed_key, Instant::now() + FAILED_PROVIDER_COOLDOWN);
        context.provider_peers.send_modify(|snapshot| {
            if let Some(providers) = snapshot.get_mut(transfer_id) {
                providers.retain(|peer| peer != &failed_provider.to_string());
            }
        });
        for index in failed_request.first_chunk..failed_request.first_chunk.saturating_add(failed_request.chunk_count) {
            state.in_flight_chunks.remove(&index);
        }
        release_failed_provider(
            state,
            pending,
            failed_provider,
            (failed_request.first_chunk, failed_request.chunk_count),
        );

        if !state.providers.is_empty() {
            let _ = context.updates.send(format!(
                "Provider {failed_provider} is no longer usable ({reason}); continuing {} across remaining providers…",
                state.offer.filename
            ));
            let _ = context.transfer_updates.send(transfer::TransferProgress {
                transfer_id: state.offer.transfer_id.clone(),
                origin_room_id: None,
                filename: state.offer.filename.clone(),
                direction: transfer::TransferDirection::Incoming,
                phase: transfer::TransferPhase::Transferring,
                completed_bytes: completed_plaintext_bytes(&state.offer, &state.received_chunks),
                total_bytes: state.offer.total_bytes,
                provider_count: Some(state.providers.len()),
                sha256: None,
            });
            // Refill on the shared dispatch tick, after the entire current
            // stall scan has retired failed providers. Avoid opening fresh
            // streams to another provider already in the same expired batch.
        } else {
            let active_requests = pending.values().any(|request| request.transfer_id == transfer_id);
            if !active_requests {
                let name = state.offer.filename.clone();
                let offer = state.offer.clone();
                let manual = state.manual;
                let completed_bytes = completed_plaintext_bytes(&state.offer, &state.received_chunks);
                let next_attempt = next_provider_discovery_attempt(state.discovery_attempt);
                downloads.remove(transfer_id);
                context.provider_peers.send_modify(|snapshot| {
                    snapshot.remove(transfer_id);
                });

                if let Some(attempt) = next_attempt {
                    let _ = context.updates.send(format!(
                        "All known providers for {name} failed; retaining verified chunks and rediscovering providers ({attempt}/{MAX_LOOKUP_RETRIES})…"
                    ));
                    let _ = context.transfer_updates.send(transfer::TransferProgress {
                        transfer_id: offer.transfer_id.clone(),
                        origin_room_id: None,
                        filename: name,
                        direction: transfer::TransferDirection::Incoming,
                        phase: transfer::TransferPhase::Discovering,
                        completed_bytes,
                        total_bytes: offer.total_bytes,
                        provider_count: Some(0),
                        sha256: None,
                    });
                    context.schedule_download_retry(offer, attempt, manual, completed_bytes);
                } else {
                    let failed = transfer::TransferProgress {
                        transfer_id: offer.transfer_id.clone(),
                        origin_room_id: None,
                        filename: name.clone(),
                        direction: transfer::TransferDirection::Incoming,
                        phase: transfer::TransferPhase::Failed,
                        completed_bytes,
                        total_bytes: offer.total_bytes,
                        provider_count: Some(0),
                        sha256: None,
                    };
                    let automatic_fallback = !manual;
                    let fallback_allowed = automatic_fallback
                        && offer.total_bytes <= transfer::MATRIX_MAX_FILE_SIZE as u64;
                    let _ = context.updates.send(format!(
                        "No usable providers remain for {name} after {MAX_LOOKUP_RETRIES} rediscovery attempts; verified partial chunks remain resumable."
                    ));
                    if fallback_allowed {
                        let sender = context.command_sender.clone();
                        tokio::spawn(async move {
                            let _ = sender.send(Command::RequestMatrixFallback { offer }).await;
                        });
                    } else if automatic_fallback {
                        let _ = context.updates.send(format!("Matrix fallback is unavailable for {name} because it exceeds the 512 MiB limit."));
                    }
                    let _ = context.transfer_updates.send(failed);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn stalled_provider_requests_are_deduplicated_by_transfer_and_provider() {
    let now = Instant::now();
    let slow_peer = libp2p::PeerId::random();
    let other_peer = libp2p::PeerId::random();
    let pending = vec![
        PendingFileRequest {
            progress: None,
            transfer_id: "transfer-a".to_owned(),
            provider: slow_peer,
            first_chunk: 0,
            chunk_count: 4,
            started_at: now - Duration::from_secs(90),
        },
        PendingFileRequest {
            progress: None,
            transfer_id: "transfer-a".to_owned(),
            provider: slow_peer,
            first_chunk: 4,
            chunk_count: 4,
            started_at: now - Duration::from_secs(60),
        },
        PendingFileRequest {
            progress: None,
            transfer_id: "transfer-a".to_owned(),
            provider: other_peer,
            first_chunk: 8,
            chunk_count: 4,
            started_at: now - Duration::from_secs(10),
        },
        PendingFileRequest {
            progress: None,
            transfer_id: "transfer-b".to_owned(),
            provider: slow_peer,
            first_chunk: 0,
            chunk_count: 4,
            started_at: now - Duration::from_secs(60),
        },
    ];

    let stalled = stalled_provider_requests(pending, now, Duration::from_secs(45));
    assert_eq!(stalled.len(), 2);
    assert!(stalled.iter().all(|request| request.provider == slow_peer));
    assert!(stalled.iter().any(|request| request.transfer_id == "transfer-a"));
    assert!(stalled.iter().any(|request| request.transfer_id == "transfer-b"));
}

#[cfg(test)]
#[test]
fn failed_provider_releases_in_flight_chunks_without_discarding_verified_chunks() {
    let failed = libp2p::PeerId::random();
    let alternate = libp2p::PeerId::random();
    let offer = FileOffer {
        protocol_version: 3,
        transfer_id: "provider-failover-resume".to_owned(),
        origin_room_id: None,
        filename: "resume.bin".to_owned(),
        total_bytes: (3 * transfer::CHUNK_SIZE) as u64,
        encrypted_bytes: (3 * (transfer::CHUNK_SIZE + crate::crypto::GCM_TAG_LEN)) as u64,
        total_chunks: 3,
        sha256: "a".repeat(64),
        key_b64: String::new(),
        nonce_b64: String::new(),
        capability_b64: String::new(),
    };
    let mut state = DownloadState {
        offer,
        providers: vec![failed, alternate],
        provider_addresses: HashMap::from([
            (failed, vec!["/ip4/127.0.0.1/tcp/4101".parse().unwrap()]),
            (alternate, vec!["/ip4/127.0.0.1/tcp/4102".parse().unwrap()]),
        ]),
        provider_throughput: HashMap::new(),
        provider_index: 0,
        next_chunk: 2,
        ciphertext: None,
        received_chunks: vec![true, false, false],
        in_flight_chunks: HashSet::from([1, 2]),
        resume_files: None,
        manual: true,
        discovery_attempt: 0,
    };
    let mut pending = HashMap::from([(
        7_u8,
        PendingFileRequest {
            progress: None,
            transfer_id: state.offer.transfer_id.clone(),
            provider: alternate,
            first_chunk: 2,
            chunk_count: 1,
            started_at: Instant::now(),
        },
    )]);

    release_failed_provider(&mut state, &mut pending, failed, (1, 1));

    assert_eq!(state.providers, vec![alternate]);
    assert!(!state.provider_addresses.contains_key(&failed));
    assert_eq!(state.received_chunks, vec![true, false, false],
        "verified chunks must survive provider failure");
    assert_eq!(state.in_flight_chunks, HashSet::from([2]),
        "only the failed provider's chunks should be released");
    assert_eq!(pending.len(), 1);
    assert!(pending.values().all(|request| request.provider == alternate));
    assert_eq!(state.next_chunk, 0);
}

fn valid_recipient_progress(shared: &SharedFile, request: &RecipientProgressRequest) -> bool {
    request.transfer_id == shared.offer.transfer_id
        && request.filename == shared.offer.filename
        && request.total_bytes == shared.offer.total_bytes
        && request.completed_bytes <= request.total_bytes
        && (!request.complete || request.completed_bytes == request.total_bytes)
}

#[cfg(test)]
#[test]
fn recipient_progress_is_bound_to_the_shared_manifest() {
    let offer = FileOffer {
        protocol_version: 3,
        transfer_id: "transfer-1".to_owned(),
        origin_room_id: Some("!room:example.org".to_owned()),
        filename: "payload.bin".to_owned(),
        total_bytes: 100,
        encrypted_bytes: 116,
        total_chunks: 1,
        sha256: "a".repeat(64),
        key_b64: "key".to_owned(),
        nonce_b64: "nonce".to_owned(),
        capability_b64: "capability".to_owned(),
    };
    let shared = SharedFile { offer, path: PathBuf::from("unused"), download_path: None };
    let valid = RecipientProgressRequest {
        transfer_id: "transfer-1".to_owned(),
        filename: "payload.bin".to_owned(),
        completed_bytes: 50,
        total_bytes: 100,
        complete: false,
    };
    assert!(valid_recipient_progress(&shared, &valid));
    let mut invalid = valid.clone();
    invalid.transfer_id = "another-transfer".to_owned();
    assert!(!valid_recipient_progress(&shared, &invalid));
    let mut invalid = valid.clone();
    invalid.total_bytes = 101;
    assert!(!valid_recipient_progress(&shared, &invalid));
    let mut invalid = valid.clone();
    invalid.completed_bytes = 101;
    assert!(!valid_recipient_progress(&shared, &invalid));
    let mut invalid = valid;
    invalid.complete = true;
    assert!(!valid_recipient_progress(&shared, &invalid));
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
    let capability_is_valid = if request.protocol_version == 4 {
        request.recipient_peer_id == peer.to_string()
            && pqc::verify_file_request_capability(
                &shared.offer,
                &request.recipient_peer_id,
                &request.capability_b64,
            ).unwrap_or(false)
    } else {
        request.capability_b64 == shared.offer.capability_b64
    };
    if request.protocol_version != shared.offer.protocol_version
        || request.sha256 != shared.offer.sha256
        || !capability_is_valid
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
        let (offset, length, _) = match transfer::p2p_chunk_bounds(&shared.offer, index) {
            Ok(bounds) => bounds,
            Err(error) => return fail(format!("invalid requested chunk: {error:#}")),
        };
        let mut ciphertext = vec![0; length];
        if file.seek(std::io::SeekFrom::Start(offset)).await.is_err()
            || file.read_exact(&mut ciphertext).await.is_err()
        {
            return fail("provider could not read the requested encrypted file chunk".to_owned());
        }
        match transfer::encrypted_offer_chunk(&shared.offer, index, &ciphertext) {
            Ok(chunk) => chunks.push(chunk),
            Err(error) => return fail(format!("provider could not prepare the ciphertext chunk: {error:#}")),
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


/// Durable local outbox for verified downloads that still need a provider snapshot.
///
/// These records contain legacy transfer keys/capabilities or the local
/// recipient's unwrapped v4 file key/capability, plus public envelope metadata.
/// Keep the file owner-only; only the sanitized public v4 offer is registered
/// in the provider catalogue.
struct PendingDownloadSeeds {
    path: PathBuf,
    entries: HashMap<String, FileOffer>,
    queue: VecDeque<String>,
    active: HashSet<String>,
    /// Failed jobs remain durable for the next start, but are not retried in a
    /// tight loop during the same application run.
    attempted: HashSet<String>,
}

impl PendingDownloadSeeds {
    fn empty(path: PathBuf) -> Self {
        Self { path, entries: HashMap::new(), queue: VecDeque::new(), active: HashSet::new(), attempted: HashSet::new() }
    }

    async fn load(path: PathBuf) -> Result<Self> {
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::empty(path)),
            Err(error) => return Err(error).context("could not read pending completed-download seed journal"),
        };
        if bytes.len() as u64 > MAX_DOWNLOAD_SEED_JOURNAL_BYTES {
            bail!("pending completed-download seed journal exceeds its size limit");
        }
        let offers: Vec<FileOffer> = serde_json::from_slice(&bytes)
            .context("pending completed-download seed journal is not valid JSON")?;
        if offers.len() > MAX_PENDING_DOWNLOAD_SEEDS {
            bail!("pending completed-download seed journal exceeds its entry limit");
        }
        let mut journal = Self::empty(path);
        for offer in offers {
            transfer::validate_file_offer(&offer)
                .context("pending completed-download seed journal contains an invalid P2P manifest")?;
            let transfer_id = offer.transfer_id.clone();
            if let Some(previous) = journal.entries.get(&transfer_id) {
                if previous != &offer {
                    bail!("pending completed-download seed journal contains conflicting manifests for one transfer ID");
                }
            } else {
                journal.entries.insert(transfer_id, offer);
            }
        }
        let mut ids = journal.entries.keys().cloned().collect::<Vec<_>>();
        ids.sort_unstable();
        journal.queue = VecDeque::from(ids);
        Ok(journal)
    }

    async fn persist(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            tokio::fs::create_dir_all(parent).await.context("could not create pending seed journal directory")?;
        }
        let mut offers = self.entries.values().cloned().collect::<Vec<_>>();
        offers.sort_by(|left, right| left.transfer_id.cmp(&right.transfer_id));
        let bytes = serde_json::to_vec_pretty(&offers).context("could not serialize pending completed-download seed journal")?;
        if bytes.len() as u64 > MAX_DOWNLOAD_SEED_JOURNAL_BYTES {
            bail!("pending completed-download seed journal would exceed its size limit");
        }
        let temporary = self.path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&temporary).await.context("could not create temporary pending seed journal")?;
        if let Err(error) = file.write_all(&bytes).await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not write pending completed-download seed journal");
        }
        if let Err(error) = file.sync_all().await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not sync pending completed-download seed journal");
        }
        drop(file);

        #[cfg(windows)]
        if tokio::fs::try_exists(&self.path).await.unwrap_or(false) {
            if let Err(error) = tokio::fs::remove_file(&self.path).await {
                let _ = tokio::fs::remove_file(&temporary).await;
                return Err(error).context("could not replace pending completed-download seed journal");
            }
        }
        if let Err(error) = tokio::fs::rename(&temporary, &self.path).await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not atomically install pending completed-download seed journal");
        }
        #[cfg(unix)]
        if let Some(parent) = self.path.parent() {
            let directory = tokio::fs::File::open(parent).await.context("could not open pending seed journal directory for synchronization")?;
            directory.sync_all().await.context("could not sync pending seed journal directory after rename")?;
        }
        Ok(())
    }

    async fn enqueue(&mut self, offer: FileOffer) -> Result<()> {
        transfer::validate_file_offer(&offer).context("refusing to queue an invalid completed-download manifest")?;
        let transfer_id = offer.transfer_id.clone();
        if let Some(existing) = self.entries.get(&transfer_id) {
            if existing != &offer {
                bail!("refusing to replace a pending seed with a different manifest for the same transfer ID");
            }
            if !self.active.contains(&transfer_id) && !self.attempted.contains(&transfer_id) && !self.queue.contains(&transfer_id) {
                self.queue.push_back(transfer_id);
            }
            return Ok(());
        }
        if self.entries.len() >= MAX_PENDING_DOWNLOAD_SEEDS {
            bail!("pending completed-download seed queue reached its {}-entry limit", MAX_PENDING_DOWNLOAD_SEEDS);
        }
        self.entries.insert(transfer_id.clone(), offer);
        if let Err(error) = self.persist().await {
            self.entries.remove(&transfer_id);
            return Err(error);
        }
        self.queue.push_back(transfer_id);
        Ok(())
    }

    async fn enqueue_and_schedule(
        &mut self,
        offer: FileOffer,
        provided_files: &HashMap<String, SharedFile>,
        downloads_dir: &Path,
        data_dir: &Path,
        command_sender: mpsc::Sender<Command>,
        download_updates: broadcast::Sender<String>,
    ) -> Result<()> {
        let transfer_id = offer.transfer_id.clone();
        self.enqueue(offer).await?;
        if let Err(error) = self.schedule(
            provided_files,
            downloads_dir,
            data_dir,
            command_sender,
            download_updates,
        ).await {
            warn!(%error, %transfer_id, "pending completed-download seed is durable but could not be scheduled immediately");
        }
        Ok(())
    }

    async fn finish(&mut self, transfer_id: &str, success: bool) -> Result<()> {
        self.active.remove(transfer_id);
        if !success { return Ok(()); }
        let Some(offer) = self.entries.remove(transfer_id) else {
            self.attempted.remove(transfer_id);
            return Ok(());
        };
        self.queue.retain(|queued| queued != transfer_id);
        if let Err(error) = self.persist().await {
            self.entries.insert(transfer_id.to_owned(), offer);
            return Err(error);
        }
        self.attempted.remove(transfer_id);
        Ok(())
    }

    async fn schedule(
        &mut self,
        provided_files: &HashMap<String, SharedFile>,
        downloads_dir: &Path,
        data_dir: &Path,
        command_sender: mpsc::Sender<Command>,
        download_updates: broadcast::Sender<String>,
    ) -> Result<()> {
        let mut journal_changed = false;
        while self.active.len() < MAX_ACTIVE_DOWNLOAD_SEED_JOBS {
            let Some(transfer_id) = self.queue.pop_front() else { break; };
            if self.active.contains(&transfer_id) || self.attempted.contains(&transfer_id) { continue; }
            let Some(offer) = self.entries.get(&transfer_id).cloned() else { continue; };
            if provided_files.contains_key(&transfer_id) {
                self.entries.remove(&transfer_id);
                self.attempted.remove(&transfer_id);
                journal_changed = true;
                continue;
            }
            self.active.insert(transfer_id.clone());
            self.attempted.insert(transfer_id);
            spawn_completed_download_seeding(command_sender.clone(), data_dir.to_path_buf(),
                offer, downloads_dir.to_path_buf(), download_updates.clone());
        }
        if journal_changed { self.persist().await.context("could not persist pruned pending seed journal")?; }
        Ok(())
    }
}

/// Reconstruct and register provider snapshots away from the swarm event loop.
/// Failed jobs remain in the durable journal and are retried at the next start.
fn spawn_completed_download_seeding(
    command_sender: mpsc::Sender<Command>,
    data_dir: PathBuf,
    offer: FileOffer,
    downloads_dir: PathBuf,
    download_updates: broadcast::Sender<String>,
) {
    tokio::spawn(async move {
        let transfer_id = offer.transfer_id.clone();
        let downloaded_path = match crate::download_store::find_verified_existing_file(
            &downloads_dir, &offer.filename, offer.total_bytes, &offer.sha256,
        ).await {
            Ok(Some(path)) => path,
            lookup => {
                let retire = matches!(lookup, Ok(None));
                if let Err(error) = lookup { warn!(%error, %transfer_id, "cannot inspect seed source"); }
                let _ = command_sender.send(Command::CompletedDownloadSeedingFinished { transfer_id, success: retire }).await;
                return;
            }
        };
        let mut success = false;
        match transfer::create_downloaded_provider_snapshot(&data_dir, &offer, &downloaded_path).await {
            Err(error) => {
                warn!(%error, transfer_id = %transfer_id, filename = %offer.filename, "completed P2P download could not be prepared for seeding");
                let _ = download_updates.send(format!("Downloaded {}, but this peer could not prepare a seed: {error:#}", offer.filename));
            }
            Ok(snapshot) => {
                let mut provider_offer = offer.clone();
                if provider_offer.protocol_version == 4 {
                    // Provider catalogue entries and seed inventories need the
                    // public envelope list, not this recipient's unwrapped secrets.
                    provider_offer.capability_b64.clear();
                }
                match register_verified_snapshot(&command_sender, provider_offer, snapshot.clone(), Some(downloaded_path.clone())).await {
                    Ok(()) => {
                        success = true;
                        let _ = download_updates.send(format!("Now seeding {} as a P2P provider", offer.filename));
                    }
                    Err(error) => {
                        let _ = tokio::fs::remove_file(snapshot).await;
                        warn!(%error, %transfer_id, "completed download seed registration failed");
                        let _ = download_updates.send(format!("Downloaded {}, but seed registration failed: {error:#}", offer.filename));
                    }
                }
            }
        }
        let _ = command_sender.send(Command::CompletedDownloadSeedingFinished { transfer_id, success }).await;
    });
}


const MAX_COMPLETED_TRANSFER_IDS: usize = 10_000;

/// Bounded in-memory and on-disk receipts for completed or handed-off transfers.
/// The ordered queue keeps the newest receipts while retaining the legacy JSON
/// array format for migration from earlier releases.
#[derive(Debug, Default, PartialEq, Eq)]
struct CompletedTransferJournal {
    ids: HashSet<String>,
    insertion_order: VecDeque<String>,
}

impl CompletedTransferJournal {
    fn contains(&self, transfer_id: &str) -> bool {
        self.ids.contains(transfer_id)
    }

    fn insert(&mut self, transfer_id: String) -> bool {
        if !self.ids.insert(transfer_id.clone()) {
            return false;
        }
        self.insertion_order.push_back(transfer_id);
        while self.insertion_order.len() > MAX_COMPLETED_TRANSFER_IDS {
            if let Some(expired) = self.insertion_order.pop_front() {
                self.ids.remove(&expired);
            }
        }
        true
    }

    fn remove(&mut self, transfer_id: &str) -> bool {
        let removed = self.ids.remove(transfer_id);
        if removed {
            self.insertion_order.retain(|id| id != transfer_id);
        }
        removed
    }
}

async fn load_completed_transfer_ids(path: &Path) -> Result<CompletedTransferJournal> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(CompletedTransferJournal::default()),
        Err(error) => return Err(error).context("could not read completed P2P transfer journal"),
    };
    let ids: Vec<String> = serde_json::from_slice(&bytes)
        .context("completed P2P transfer journal is not valid JSON")?;
    let mut journal = CompletedTransferJournal::default();
    for id in ids.into_iter().filter(|id| !id.trim().is_empty()) {
        journal.insert(id);
    }
    Ok(journal)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PendingMatrixFallback {
    transfer_id: String,
    filename: String,
    total_bytes: u64,
    sha256: String,
    #[serde(default)]
    origin_room_id: Option<String>,
}

impl PendingMatrixFallback {
    fn from_offer(offer: &FileOffer) -> Self {
        Self {
            transfer_id: offer.transfer_id.clone(),
            filename: offer.filename.clone(),
            total_bytes: offer.total_bytes,
            sha256: offer.sha256.clone(),
            origin_room_id: offer.origin_room_id.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StoredPendingMatrixFallback {
    Detailed(PendingMatrixFallback),
    LegacyId(String),
}

fn fallback_update_matches(
    expected: &PendingMatrixFallback,
    update: &transfer::TransferProgress,
) -> bool {
    update.transfer_id == expected.transfer_id
        && update.direction == transfer::TransferDirection::Incoming
        && update.filename == expected.filename
        && update.total_bytes == expected.total_bytes
        && update.sha256.as_deref() == Some(expected.sha256.as_str())
        && expected.origin_room_id.as_deref().is_some_and(|room_id| {
            update.origin_room_id.as_deref() == Some(room_id)
        })
}

fn installed_fallback_filename_matches(filename: &str, expected: &PendingMatrixFallback) -> bool {
    let safe_name = Path::new(&expected.filename)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .unwrap_or("received-file.bin");
    if filename == safe_name {
        return true;
    }

    let name_path = Path::new(safe_name);
    let stem = name_path.file_stem().and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("received-file");
    let extension = name_path.extension().and_then(|value| value.to_str());
    let digest_suffix: String = expected.sha256.chars().take(12).collect();
    let deterministic_name = match extension {
        Some(extension) => format!("{stem}-{digest_suffix}.{extension}"),
        None => format!("{stem}-{digest_suffix}"),
    };
    if filename == deterministic_name {
        return true;
    }

    let unique_prefix = format!("{stem}-{digest_suffix}-");
    let Some(unique_name) = filename.strip_prefix(&unique_prefix) else {
        return false;
    };
    let unique_id = match extension {
        Some(extension) => {
            let suffix = format!(".{extension}");
            let Some(value) = unique_name.strip_suffix(&suffix) else {
                return false;
            };
            value
        }
        None => unique_name,
    };
    uuid::Uuid::parse_str(unique_id).is_ok()
}

async fn recover_installed_matrix_fallbacks(
    downloads_dir: &Path,
    completed_path: &Path,
    _pending_path: &Path,
    completed: &mut CompletedTransferJournal,
    pending: &mut HashMap<String, PendingMatrixFallback>,
) -> Result<Vec<String>> {
    if pending.is_empty() {
        return Ok(Vec::new());
    }

    let mut directory = match tokio::fs::read_dir(downloads_dir).await {
        Ok(directory) => directory,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("could not scan Downloads for completed Matrix fallbacks"),
    };
    let mut candidates = Vec::new();
    while let Some(entry) = directory.next_entry().await
        .context("could not enumerate Downloads while reconciling Matrix fallbacks")?
    {
        let is_file = match entry.file_type().await {
            Ok(file_type) => file_type.is_file(),
            Err(_) => false,
        };
        if !is_file {
            continue;
        }
        let metadata = match entry.metadata().await {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        candidates.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry.path(),
            metadata.len(),
        ));
    }

    let mut recovered = HashSet::new();
    for (filename, path, file_size) in &candidates {
        // A candidate may satisfy several pending offers. Hash it only once,
        // even if many transfer IDs refer to identical name/size/content.
        let matching_offers = pending.iter()
            .filter(|(_, expected)| {
                *file_size == expected.total_bytes
                    && installed_fallback_filename_matches(filename, expected)
            })
            .collect::<Vec<_>>();
        if matching_offers.is_empty() {
            continue;
        }
        match crate::provider_store::hash_file(path).await {
            Ok(digest) => {
                for (transfer_id, expected) in matching_offers {
                    if digest.eq_ignore_ascii_case(&expected.sha256) {
                        recovered.insert(transfer_id.clone());
                    }
                }
            }
            Err(error) => warn!(
                %error,
                path = %path.display(),
                "could not verify candidate installed Matrix fallback"
            ),
        }
    }
    let mut recovered = recovered.into_iter().collect::<Vec<_>>();
    recovered.sort_unstable();

    if recovered.is_empty() {
        return Ok(recovered);
    }

    let mut newly_completed = Vec::new();
    for transfer_id in &recovered {
        if completed.insert(transfer_id.clone()) {
            newly_completed.push(transfer_id.clone());
        }
    }
    if let Err(error) = save_completed_transfer_ids(completed_path, completed).await {
        for transfer_id in newly_completed {
            completed.ids.remove(&transfer_id);
            completed.insertion_order.retain(|id| id != &transfer_id);
        }
        return Err(error).context("could not persist recovered Matrix fallback receipts");
    }

    // Keep recovered entries in the pending journal as a durable ACK outbox.
    // The sender-side completion acknowledgement is the final transition; if
    // the process exits before that post succeeds, startup will retry it.
    Ok(recovered)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FallbackAcknowledgementJournal {
    keys: HashSet<(String, String, String)>,
    insertion_order: VecDeque<(String, String, String)>,
}

impl FallbackAcknowledgementJournal {
    fn contains(&self, transfer_id: &str, recipient: &str, room_id: &str) -> bool {
        self.keys.contains(&(
            transfer_id.to_owned(),
            recipient.to_owned(),
            room_id.to_owned(),
        ))
    }

    fn insert(&mut self, transfer_id: String, recipient: String, room_id: String) -> bool {
        let key = (transfer_id, recipient, room_id);
        if !self.keys.insert(key.clone()) {
            return false;
        }
        self.insertion_order.push_back(key);
        while self.insertion_order.len() > MAX_FALLBACK_ACKNOWLEDGEMENTS {
            if let Some(expired) = self.insertion_order.pop_front() {
                self.keys.remove(&expired);
            }
        }
        true
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FallbackSendAttemptJournal {
    attempts: HashMap<(String, String, String), u8>,
    insertion_order: VecDeque<(String, String, String)>,
}

impl FallbackSendAttemptJournal {
    fn contains_attempt_for(&self, key: &(String, String, String)) -> bool {
        self.attempts_for(key) > 0
    }

    fn attempts_for(&self, key: &(String, String, String)) -> u8 {
        self.attempts.get(key).copied().unwrap_or(0)
    }

    fn record_attempt(&mut self, key: (String, String, String)) -> u8 {
        let attempts = self.attempts_for(&key).saturating_add(1).min(MAX_FALLBACK_SEND_ATTEMPTS);
        if self.attempts.contains_key(&key) {
            self.insertion_order.retain(|entry| entry != &key);
        } else {
            while self.attempts.len() >= MAX_FALLBACK_SEND_HISTORY {
                if let Some(expired) = self.insertion_order.pop_front() {
                    self.attempts.remove(&expired);
                } else {
                    break;
                }
            }
        }
        self.attempts.insert(key.clone(), attempts);
        self.insertion_order.push_back(key);
        attempts
    }

    fn remove(&mut self, key: &(String, String, String)) -> bool {
        let removed = self.attempts.remove(key).is_some();
        if removed {
            self.insertion_order.retain(|entry| entry != key);
        }
        removed
    }
}

async fn load_fallback_send_attempts(path: &Path) -> Result<FallbackSendAttemptJournal> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(FallbackSendAttemptJournal::default()),
        Err(error) => return Err(error).context("could not read Matrix fallback send-attempt journal"),
    };
    let entries: Vec<(String, String, String, u8)> = serde_json::from_slice(&bytes)
        .context("Matrix fallback send-attempt journal is not valid JSON")?;
    let mut journal = FallbackSendAttemptJournal::default();
    for (transfer_id, recipient, room_id, attempts) in entries {
        if uuid::Uuid::parse_str(&transfer_id).is_ok()
            && !recipient.trim().is_empty()
            && recipient.len() <= 255
            && !room_id.trim().is_empty()
            && room_id.len() <= 255
            && (1..=MAX_FALLBACK_SEND_ATTEMPTS).contains(&attempts)
        {
            for _ in 0..attempts {
                journal.record_attempt((transfer_id.clone(), recipient.clone(), room_id.clone()));
            }
        }
    }
    Ok(journal)
}

async fn save_fallback_send_attempts(
    path: &Path,
    journal: &FallbackSendAttemptJournal,
) -> Result<()> {
    let mut entries = journal.insertion_order.iter().filter_map(|key| {
        journal.attempts.get(key).map(|attempts| (
            key.0.clone(),
            key.1.clone(),
            key.2.clone(),
            *attempts,
        ))
    }).collect::<Vec<_>>();
    // Each key appears once in insertion_order; sorting makes persistence stable.
    entries.sort_unstable();
    let bytes = serde_json::to_vec_pretty(&entries)
        .context("could not serialize Matrix fallback send attempts")?;
    let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
    tokio::fs::write(&temporary, bytes).await
        .context("could not write Matrix fallback send-attempt journal")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = std::fs::set_permissions(
            &temporary,
            std::fs::Permissions::from_mode(0o600),
        ) {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not restrict fallback send-attempt journal permissions");
        }
    }

    #[cfg(windows)]
    if tokio::fs::try_exists(path).await.unwrap_or(false) {
        if let Err(error) = tokio::fs::remove_file(path).await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not replace fallback send-attempt journal");
        }
    }

    if let Err(error) = tokio::fs::rename(&temporary, path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error).context("could not atomically update fallback send-attempt journal");
    }
    Ok(())
}

fn fallback_send_recently_started(
    last_sent: &HashMap<(String, String, String), Instant>,
    key: &(String, String, String),
    now: Instant,
) -> bool {
    last_sent.get(key).is_some_and(|sent| now.saturating_duration_since(*sent) < FALLBACK_SEND_COOLDOWN)
}

fn remember_fallback_send(
    last_sent: &mut HashMap<(String, String, String), Instant>,
    key: (String, String, String),
    now: Instant,
) {
    if last_sent.len() >= MAX_FALLBACK_SEND_HISTORY && !last_sent.contains_key(&key)
        && let Some(oldest) = last_sent.iter()
            .min_by_key(|(_, sent)| *sent)
            .map(|(oldest, _)| oldest.clone())
    {
        last_sent.remove(&oldest);
    }
    last_sent.insert(key, now);
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StoredFallbackAcknowledgement {
    RoomScoped((String, String, String)),
    LegacyUnscoped((String, String)),
}

async fn load_fallback_acknowledgements(path: &Path) -> Result<FallbackAcknowledgementJournal> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(FallbackAcknowledgementJournal::default()),
        Err(error) => return Err(error).context("could not read completed Matrix fallback acknowledgements"),
    };
    let entries: Vec<StoredFallbackAcknowledgement> = serde_json::from_slice(&bytes)
        .context("completed Matrix fallback acknowledgement journal is not valid JSON")?;
    let mut journal = FallbackAcknowledgementJournal::default();
    for entry in entries {
        match entry {
            StoredFallbackAcknowledgement::RoomScoped((transfer_id, recipient, room_id))
                if uuid::Uuid::parse_str(&transfer_id).is_ok()
                    && !recipient.trim().is_empty()
                    && recipient.len() <= 255
                    && !room_id.trim().is_empty()
                    && room_id.len() <= 255 =>
            {
                journal.insert(transfer_id, recipient, room_id);
            }
            StoredFallbackAcknowledgement::LegacyUnscoped((transfer_id, recipient)) => {
                warn!(
                    %transfer_id,
                    %recipient,
                    "ignored legacy Matrix fallback acknowledgement without room provenance"
                );
            }
            _ => {}
        }
    }
    Ok(journal)
}

async fn save_fallback_acknowledgements(
    path: &Path,
    journal: &FallbackAcknowledgementJournal,
) -> Result<()> {
    let mut entries = journal.insertion_order.iter().cloned().collect::<Vec<_>>();
    entries.sort_unstable();
    let bytes = serde_json::to_vec_pretty(&entries)
        .context("could not serialize completed Matrix fallback acknowledgements")?;
    let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
    tokio::fs::write(&temporary, bytes).await
        .context("could not write completed Matrix fallback acknowledgement journal")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = std::fs::set_permissions(
            &temporary,
            std::fs::Permissions::from_mode(0o600),
        ) {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not restrict fallback acknowledgement journal permissions");
        }
    }

    #[cfg(windows)]
    if tokio::fs::try_exists(path).await.unwrap_or(false) {
        if let Err(error) = tokio::fs::remove_file(path).await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not replace fallback acknowledgement journal");
        }
    }

    if let Err(error) = tokio::fs::rename(&temporary, path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error).context("could not atomically update fallback acknowledgement journal");
    }
    Ok(())
}

async fn load_pending_matrix_fallback_ids(path: &Path) -> Result<HashMap<String, PendingMatrixFallback>> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(error) => return Err(error).context("could not read pending Matrix fallback journal"),
    };
    let entries: Vec<StoredPendingMatrixFallback> = serde_json::from_slice(&bytes)
        .context("pending Matrix fallback journal is not valid JSON")?;
    let mut pending = HashMap::new();
    for stored in entries {
        let entry = match stored {
            StoredPendingMatrixFallback::Detailed(entry)
                if uuid::Uuid::parse_str(&entry.transfer_id).is_ok()
                    && entry.sha256.len() == 64
                    && entry.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) => entry,
            StoredPendingMatrixFallback::LegacyId(transfer_id) => {
                if uuid::Uuid::parse_str(&transfer_id).is_ok() {
                    warn!(
                        %transfer_id,
                        "ignored legacy pending Matrix fallback ID without an expected file digest"
                    );
                }
                continue;
            }
            _ => continue,
        };
        pending.insert(entry.transfer_id.clone(), entry);
        if pending.len() >= MAX_PENDING_MATRIX_FALLBACKS {
            break;
        }
    }
    Ok(pending)
}

async fn save_pending_matrix_fallback_ids(
    path: &Path,
    ids: &HashMap<String, PendingMatrixFallback>,
) -> Result<()> {
    if ids.len() > MAX_PENDING_MATRIX_FALLBACKS {
        bail!("pending Matrix fallback journal exceeds its configured capacity");
    }
    let mut ordered_entries = ids.values().cloned().collect::<Vec<_>>();
    ordered_entries.sort_by(|left, right| left.transfer_id.cmp(&right.transfer_id));
    let bytes = serde_json::to_vec_pretty(&ordered_entries)
        .context("could not serialize pending Matrix fallback entries")?;
    let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
    tokio::fs::write(&temporary, bytes).await
        .context("could not write pending Matrix fallback journal")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = std::fs::set_permissions(
            &temporary,
            std::fs::Permissions::from_mode(0o600),
        ) {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not restrict pending Matrix fallback journal permissions");
        }
    }

    #[cfg(windows)]
    if tokio::fs::try_exists(path).await.unwrap_or(false) {
        if let Err(error) = tokio::fs::remove_file(path).await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not replace pending Matrix fallback journal");
        }
    }

    if let Err(error) = tokio::fs::rename(&temporary, path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error).context("could not atomically update pending Matrix fallback journal");
    }
    Ok(())
}

async fn save_completed_transfer_ids(path: &Path, ids: &CompletedTransferJournal) -> Result<()> {
    let ordered_ids = ids.insertion_order.iter().cloned().collect::<Vec<_>>();
    let bytes = serde_json::to_vec_pretty(&ordered_ids)
        .context("could not serialize completed P2P transfer IDs")?;
    let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
    tokio::fs::write(&temporary, bytes).await
        .context("could not write completed P2P transfer journal")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = std::fs::set_permissions(
            &temporary,
            std::fs::Permissions::from_mode(0o600),
        ) {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not restrict completed P2P transfer journal permissions");
        }
    }

    // Windows rename does not replace an existing destination. Remove the old
    // small receipt file first; on Unix the rename atomically replaces it.
    #[cfg(windows)]
    if tokio::fs::try_exists(path).await.unwrap_or(false) {
        if let Err(error) = tokio::fs::remove_file(path).await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not replace completed P2P transfer journal");
        }
    }

    if let Err(error) = tokio::fs::rename(&temporary, path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error).context("could not atomically update completed P2P transfer journal");
    }
    Ok(())
}

fn should_initiate_room_seed_inventory(
    local_peer_id: &libp2p::PeerId,
    remote_peer_id: &libp2p::PeerId,
) -> bool {
    // Both endpoints derive the same ordering from their authenticated Peer IDs.
    // The higher ID opens the first stream; the other endpoint sends its request
    // only after its response to that first request has been flushed.
    local_peer_id.to_bytes() > remote_peer_id.to_bytes()
}

fn should_request_room_seed_inventory_after_connection(
    local_peer_id: &libp2p::PeerId,
    remote_peer_id: &libp2p::PeerId,
    pending_explicit_refreshes: &mut HashSet<libp2p::PeerId>,
) -> bool {
    pending_explicit_refreshes.remove(remote_peer_id)
        || should_initiate_room_seed_inventory(local_peer_id, remote_peer_id)
}

fn should_start_reciprocal_room_seed_inventory(
    local_peer_id: &libp2p::PeerId,
    remote_peer_id: &libp2p::PeerId,
    response: &SeedInventoryResponse,
) -> bool {
    response.error.is_none()
        && response.next_cursor.is_none()
        && !should_initiate_room_seed_inventory(local_peer_id, remote_peer_id)
}

// Keep superseded IDs charged against admission until libp2p completes them or
// their final transport closes. Removing a logical request does not cancel a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InventoryRecoveryPhase {
    Idle,
    AwaitingAdmission,
    AwaitingCompletion,
    Backoff,
    ReplacingConnection,
}

struct InventoryReplacement {
    address: Multiaddr,
    connection: ConnectionId,
    old_connections: Vec<ConnectionId>,
    deadline: Instant,
}

struct InventoryRequests<K> {
    current: HashMap<K, (libp2p::PeerId, u32)>,
    outstanding: HashMap<K, (libp2p::PeerId, Instant)>,
    cooldown: HashMap<libp2p::PeerId, Instant>,
    refresh_again: HashSet<libp2p::PeerId>,
    admission: HashMap<libp2p::PeerId, Instant>,
    replacements: HashMap<libp2p::PeerId, InventoryReplacement>,
    candidates: HashMap<libp2p::PeerId, InventoryReplacement>,
    healthy_connections: HashMap<libp2p::PeerId, ConnectionId>,
    route_failures: HashMap<libp2p::PeerId, HashMap<Multiaddr, (u8, Instant)>>,
    #[cfg(feature = "swarm-stress")]
    suppressed_pulls: HashSet<libp2p::PeerId>,
    endpoints: HashMap<libp2p::PeerId, HashMap<ConnectionId, Multiaddr>>,
    generation: HashMap<libp2p::PeerId, u64>,
    counted_stalls: HashSet<K>,
    request_generation: HashMap<K, u64>,
    stream_progress: HashMap<K, InventoryStreamProgress>,
}

impl<K> Default for InventoryRequests<K> {
    fn default() -> Self {
        Self {
            current: HashMap::new(),
            outstanding: HashMap::new(),
            cooldown: HashMap::new(),
            refresh_again: HashSet::new(),
            admission: HashMap::new(),
            replacements: HashMap::new(),
            candidates: HashMap::new(),
            healthy_connections: HashMap::new(),
            route_failures: HashMap::new(),
            #[cfg(feature = "swarm-stress")]
            suppressed_pulls: HashSet::new(),
            endpoints: HashMap::new(),
            generation: HashMap::new(),
            counted_stalls: HashSet::new(),
            request_generation: HashMap::new(),
            stream_progress: HashMap::new(),
        }
    }
}

impl<K: Eq + std::hash::Hash + Copy> InventoryRequests<K> {
    // This is a logical transport generation, not an assertion about which
    // connection libp2p selected. Only final close or deliberate replacement
    // invalidates the generation; adding a second route alone does not.
    fn advance_generation(&mut self, peer: libp2p::PeerId) {
        let generation = self.generation.entry(peer).or_default();
        *generation = generation.saturating_add(1);
        self.current.retain(|_, (owner, _)| *owner != peer);
    }

    fn pull_on_closed_connection(
        &self,
        peer: libp2p::PeerId,
        connection: ConnectionId,
        remaining: u32,
    ) -> Option<(K, u32)> {
        if peer_has_remaining_connections(remaining)
            && self.current_connection(&peer) != Some(connection)
        {
            return None;
        }
        self.current.iter().find_map(|(id, (owner, cursor))| {
            (*owner == peer).then_some((*id, *cursor))
        })
    }

    // The same attempt can time out in the watchdog and later fail on the wire.
    fn count_stall(&mut self, id: K, peer: libp2p::PeerId, stalls: &mut u8) -> bool {
        if self.current.get(&id).is_none_or(|(owner, _)| *owner != peer)
            || !self.counted_stalls.insert(id)
        {
            return false;
        }
        *stalls = stalls.saturating_add(1);
        true
    }

    fn fail_replacement(&mut self, peer: libp2p::PeerId, id: ConnectionId, now: Instant) {
        if self.replacements.get(&peer).is_some_and(|dial| dial.connection == id)
            && let Some(dial) = self.replacements.remove(&peer)
        {
            self.penalize_address(peer, dial.address, now);
        }
    }

    fn record_route_failure(&mut self, peer: libp2p::PeerId, connection: ConnectionId, now: Instant) {
        let Some(address) = self.endpoints.get(&peer).and_then(|routes| routes.get(&connection)).cloned() else { return; };
        self.penalize_address(peer, address, now);
        if self.healthy_connections.get(&peer) == Some(&connection) {
            self.healthy_connections.remove(&peer);
        }
    }

    fn penalize_address(&mut self, peer: libp2p::PeerId, address: Multiaddr, now: Instant) {
        let routes = self.route_failures.entry(peer).or_default();
        if routes.len() >= 8 && !routes.contains_key(&address)
            && let Some(old) = routes.iter().min_by_key(|(_, (_, until))| *until).map(|(address, _)| address.clone()) {
            routes.remove(&old);
        }
        let state = routes.entry(address).or_insert((0, now));
        state.0 = state.0.saturating_add(1);
        state.1 = now + Duration::from_secs((1_u64 << state.0.min(5)).min(30));
    }

    fn route_failure_score(&self, peer: &libp2p::PeerId, address: &Multiaddr, now: Instant) -> (bool, u8) {
        self.route_failures.get(peer).and_then(|routes| routes.get(address))
            .map_or((false, 0), |(count, until)| (*until > now, *count))
    }

    fn suppress_negotiation(&self, peer: &libp2p::PeerId) -> bool {
        #[cfg(feature = "swarm-stress")]
        { self.suppressed_pulls.contains(peer) }
        #[cfg(not(feature = "swarm-stress"))]
        { let _ = peer; false }
    }

    fn selected_connection(&self, peer: &libp2p::PeerId, now: Instant) -> Option<ConnectionId> {
        let routes = self.endpoints.get(peer)?;
        if let Some(candidate) = self.candidates.get(peer).filter(|candidate| routes.contains_key(&candidate.connection)) {
            return Some(candidate.connection);
        }
        routes.iter().min_by_key(|(id, address)| {
            (self.route_failure_score(peer, address, now), self.healthy_connections.get(peer) != Some(*id), id.to_string())
        }).map(|(id, _)| *id)
    }

    fn current_connection(&self, peer: &libp2p::PeerId) -> Option<ConnectionId> {
        self.current.iter().find_map(|(id, (owner, _))| {
            if owner != peer { return None; }
            self.stream_progress.get(id)?.lock().ok()?.2
        })
    }

    fn phase(&self, peer: &libp2p::PeerId, now: Instant) -> InventoryRecoveryPhase {
        if self.replacements.contains_key(peer) { InventoryRecoveryPhase::ReplacingConnection }
        else if self.cooldown.get(peer).is_some_and(|until| now < *until) { InventoryRecoveryPhase::Backoff }
        else if self.current.values().any(|(owner, _)| owner == peer) { InventoryRecoveryPhase::AwaitingCompletion }
        else if self.admission.contains_key(peer) { InventoryRecoveryPhase::AwaitingAdmission }
        else { InventoryRecoveryPhase::Idle }
    }

    fn ready_admissions(&self, now: Instant) -> Vec<libp2p::PeerId> {
        let mut ready: Vec<_> = self.admission.iter()
            .filter(|(peer, _)| self.cooldown.get(*peer).is_none_or(|until| now >= *until))
            .map(|(peer, since)| (*peer, *since)).collect();
        ready.sort_by_key(|(peer, since)| (*since, peer.to_bytes()));
        ready.into_iter().map(|(peer, _)| peer).collect()
    }

    fn reap_finished_superseded(
        &mut self, now: Instant, pending_on_wire: impl Fn(&libp2p::PeerId, &K) -> bool,
    ) {
        self.outstanding.retain(|id, (peer, start)| {
            self.current.contains_key(id)
                || now.saturating_duration_since(*start) < SEED_INVENTORY_STALE_REQUEST_TIMEOUT
                || pending_on_wire(peer, id)
        });
        self.counted_stalls.retain(|id| self.outstanding.contains_key(id));
        self.request_generation.retain(|id, _| self.outstanding.contains_key(id));
        self.stream_progress.retain(|id, _| self.outstanding.contains_key(id));
    }

    fn restore_refresh_intent(
        &self,
        refreshing: &mut HashSet<libp2p::PeerId>,
        last_refresh: &HashMap<libp2p::PeerId, Instant>,
        eligible: impl Fn(&libp2p::PeerId) -> bool,
    ) {
        for (peer, started) in self.outstanding.values() {
            if !refreshing.contains(peer) && last_refresh.get(peer) == Some(started) && eligible(peer) {
                refreshing.insert(*peer);
            }
        }
    }

    fn recovery_due(&self, peer: &libp2p::PeerId, last: Option<&Instant>, now: Instant, delay: Duration) -> bool {
        if self.cooldown.get(peer).is_some_and(|until| now < *until) { return false; }
        // Measure the most recent genuine protocol progress, never reset by
        // refresh polling. After successful negotiation, allow a separate
        // response deadline. An already-decoded page is waiting on the worker.
        let progress = self.current.iter().find_map(|(id, (owner, _))| {
            if owner != peer { return None; }
            self.stream_progress.get(id)?.lock().ok().map(|state| (state.0, state.1))
        });
        let (stage, at) = match progress {
            Some(progress) => progress,
            None => match last {
                Some(at) => (InventoryStreamStage::AwaitingNegotiation, *at),
                None => return true,
            },
        };
        let deadline = match stage {
            InventoryStreamStage::RequestWritten | InventoryStreamStage::ReadingResponse => SEED_INVENTORY_RESPONSE_DEADLINE,
            _ => delay,
        };
        let since = last.copied().map_or(at, |last| at.max(last));
        now.saturating_duration_since(since) >= deadline
    }

    fn has_full_peer_slots(&self, peer: libp2p::PeerId) -> bool {
        self.outstanding.values().filter(|(owner, _)| *owner == peer).nth(1).is_some()
    }

    fn can_dispatch(&self, peer: libp2p::PeerId, now: Instant) -> bool {
        !self.replacements.contains_key(&peer)
            && self.cooldown.get(&peer).is_none_or(|until| now >= *until)
            && self.outstanding.len() < SEED_INVENTORY_MAX_CONCURRENT_STREAMS
            && !self.has_full_peer_slots(peer)
    }

    fn dispatched(&mut self, id: K, peer: libp2p::PeerId, cursor: u32, now: Instant) {
        self.current.insert(id, (peer, cursor));
        self.outstanding.insert(id, (peer, now));
        self.request_generation.insert(id, self.generation.get(&peer).copied().unwrap_or(0));
    }

    fn completed(&mut self, id: &K) -> Option<(libp2p::PeerId, u32)> {
        self.counted_stalls.remove(id);
        self.outstanding.remove(id);
        self.stream_progress.remove(id);
        let generation = self.request_generation.remove(id);
        let (peer, cursor) = self.current.remove(id)?;
        (generation == Some(self.generation.get(&peer).copied().unwrap_or(0))).then_some((peer, cursor))
    }
}

fn request_room_seed_inventory(
    swarm: &mut libp2p::Swarm<Behaviour>,
    peer_id: libp2p::PeerId,
    pending: &mut InventoryRequests<request_response::OutboundRequestId>,
    refreshing: &mut HashSet<libp2p::PeerId>,
    last_refreshed: &mut HashMap<libp2p::PeerId, Instant>,
    allow_nonpreferred: bool,
) {
    if !swarm.is_connected(&peer_id)
        || (!allow_nonpreferred && !should_initiate_room_seed_inventory(swarm.local_peer_id(), &peer_id))
        || refreshing.contains(&peer_id)
    {
        return;
    }
    let now = Instant::now();
    if !pending.can_dispatch(peer_id, now) {
        pending.admission.entry(peer_id).or_insert(now);
        return;
    }
    refreshing.insert(peer_id);
    let progress = inventory_stream_progress(now);
    let Some(connection) = pending.selected_connection(&peer_id, now) else {
        refreshing.remove(&peer_id);
        pending.admission.entry(peer_id).or_insert(now);
        return;
    };
    let Some(request_id) = swarm.behaviour_mut().seed_inventory.send_request_on_connection(
        &peer_id, connection, SeedInventoryRequest { cursor: 0, progress: Some(progress.clone()), suppress_negotiation: pending.suppress_negotiation(&peer_id) },
    ) else {
        refreshing.remove(&peer_id);
        pending.admission.entry(peer_id).or_insert(now);
        return;
    };
    pending.stream_progress.insert(request_id, progress);
    pending.cooldown.remove(&peer_id);
    pending.admission.remove(&peer_id);
    pending.dispatched(request_id, peer_id, 0, now);
    last_refreshed.insert(peer_id, now);
    tracing::debug!(%peer_id, %connection, ?request_id, cursor = 0, "requested live room seed inventory from authorized room peer");
}

fn clear_room_seed_inventory_peer_requests<K>(
    peer_id: &libp2p::PeerId,
    pending: &mut HashMap<K, (libp2p::PeerId, u32)>,
    refreshing: &mut HashSet<libp2p::PeerId>,
) {
    pending.retain(|_, (peer, _)| peer != peer_id);
    refreshing.remove(peer_id);
}

// Stable per-peer jitter avoids synchronized watchdog retries without a shared RNG.
fn inventory_watchdog_delay(peer: &libp2p::PeerId, stalls: u8) -> Duration {
    let jitter = peer.to_bytes().iter().fold(u64::from(stalls), |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(u64::from(*byte))
    }) % 4;
    SEED_INVENTORY_DISPATCH_DEADLINE + Duration::from_secs(u64::from(stalls.min(3)) + jitter)
}

fn inventory_retry_backoff(stalls: u8) -> Duration {
    Duration::from_secs((1_u64 << stalls.min(3)).min(8))
}

fn inventory_should_reconnect(stalls: u8, transfer_active: bool) -> bool {
    stalls >= 2 && !transfer_active
}

#[cfg(test)]
#[test]
fn inventory_watchdog_escalates_silent_stalls_but_preserves_transfers() {
    assert!(!inventory_should_reconnect(1, false));
    assert!(inventory_should_reconnect(2, false));
    assert!(!inventory_should_reconnect(u8::MAX, true));
}

struct RoomSeedInventoryProbeQueue<'a> {
    directory: &'a PeerDirectory,
    allow_cached: bool,
    queue: &'a mut VecDeque<libp2p::PeerId>,
    queued: &'a mut HashSet<libp2p::PeerId>,
    probing: &'a mut HashSet<libp2p::PeerId>,
    dialing: &'a mut HashSet<libp2p::PeerId>,
    allow_nonpreferred: bool,
}

fn schedule_room_seed_inventory_refresh(
    swarm: &mut libp2p::Swarm<Behaviour>,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    bootstrap_addresses: &HashMap<libp2p::PeerId, Vec<Multiaddr>>,
    pending: &mut InventoryRequests<request_response::OutboundRequestId>,
    refreshing: &mut HashSet<libp2p::PeerId>,
    last_refreshed: &mut HashMap<libp2p::PeerId, Instant>,
    probe_queue: &mut RoomSeedInventoryProbeQueue<'_>,
) {
    last_refreshed.retain(|peer_id, _| active_room_peer_ids.contains(peer_id));
    let peers = order_peers_by_oldest_activity(
        active_room_peer_ids.iter().copied(),
        last_refreshed,
    );
    for peer_id in peers {
        if peer_id == *swarm.local_peer_id()
            || !peer_has_current_room_authorization(
                &peer_id, active_room_peer_ids, probe_queue.directory, probe_queue.allow_cached,
            )
        {
            continue;
        }
        if swarm.is_connected(&peer_id) {
            request_room_seed_inventory(
                swarm,
                peer_id,
                pending,
                refreshing,
                last_refreshed,
                probe_queue.allow_nonpreferred,
            );
        } else if !refreshing.contains(&peer_id)
            && !probe_queue.probing.contains(&peer_id)
            && !probe_queue.dialing.contains(&peer_id)
            && probe_queue.queued.insert(peer_id)
        {
            probe_queue.queue.push_back(peer_id);
        }
    }
    drive_room_seed_inventory_queue(
        swarm,
        active_room_peer_ids,
        bootstrap_addresses,
        probe_queue,
    );
}

fn drive_room_seed_inventory_queue(
    swarm: &mut libp2p::Swarm<Behaviour>,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
    bootstrap_addresses: &HashMap<libp2p::PeerId, Vec<Multiaddr>>,
    probe_queue: &mut RoomSeedInventoryProbeQueue<'_>,
) {
    while probe_queue.probing.len() < crate::config::current().network.max_concurrent_room_inventory_probes {
        let connected_room_peers = swarm.connected_peers()
            .filter(|peer| active_room_peer_ids.contains(peer))
            .count();
        let dialing_room_peers = probe_queue.dialing.iter()
            .filter(|peer| active_room_peer_ids.contains(peer))
            .count();
        if connected_room_peers + dialing_room_peers >= room_peer_connection_limit() {
            break;
        }
        let Some(peer_id) = probe_queue.queue.pop_front() else {
            break;
        };
        probe_queue.queued.remove(&peer_id);
        // A queued probe can outlive a block, withdrawal or lease.
        if !peer_has_current_room_authorization(
            &peer_id, active_room_peer_ids, probe_queue.directory, probe_queue.allow_cached,
        ) || swarm.is_connected(&peer_id)
            || probe_queue.dialing.contains(&peer_id)
            || probe_queue.probing.contains(&peer_id)
        {
            continue;
        }
        if swarm.behaviour().route_policy.required.contains(&peer_id)
            && swarm.behaviour().route_policy.strict(&peer_id, swarm.behaviour().route_policy.relay_only()) {
            // Required strict reconnects have an independent route-aware budget.
            continue;
        }
        let Some(addresses) = bootstrap_addresses.get(&peer_id) else {
            continue;
        };
        let mut started = false;
        for address in addresses {
            let dial_address = if address.iter().any(
                |protocol| matches!(protocol, Protocol::P2p(existing) if existing == peer_id)
            ) {
                address.clone()
            } else {
                address.clone().with(Protocol::P2p(peer_id))
            };
            match swarm.dial(dial_address.clone()) {
                Ok(_) => {
                    probe_queue.probing.insert(peer_id);
                    probe_queue.dialing.insert(peer_id);
                    tracing::debug!(%peer_id, %dial_address, "dialing room peer for bounded seed inventory refresh");
                    started = true;
                    break;
                }
                Err(error) => {
                    tracing::debug!(%peer_id, %dial_address, %error, "seed inventory probe dial failed; trying another room address");
                }
            }
        }
        if !started {
            tracing::debug!(%peer_id, "no usable signed address for room seed inventory probe");
        }
    }
}

/// Return every locally registered file snapshot that this worker can serve.
/// Live room inventory is connection-scoped; Kademlia publication remains a
/// separate, supplementary discovery mechanism.
fn live_seed_offers(
    provided_files: &HashMap<String, SharedFile>,
) -> Vec<FileOffer> {
    let mut offers = provided_files.values()
        .map(|shared| shared.offer.clone())
        .collect::<Vec<_>>();
    offers.sort_by(|left, right| left.filename.cmp(&right.filename)
        .then_with(|| left.transfer_id.cmp(&right.transfer_id)));
    offers
}

fn exact_inventory_providers(
    by_peer: &HashMap<libp2p::PeerId, HashMap<String, FileOffer>>,
    offer: &FileOffer,
) -> HashSet<libp2p::PeerId> {
    by_peer.iter().filter_map(|(peer, offers)| {
        offers.get(&offer.transfer_id).filter(|candidate| {
            candidate.transfer_id == offer.transfer_id
                && candidate.sha256 == offer.sha256
                && candidate.protocol_version == offer.protocol_version
                && candidate.total_bytes == offer.total_bytes
                && candidate.encrypted_bytes == offer.encrypted_bytes
                && candidate.total_chunks == offer.total_chunks
        }).map(|_| *peer)
    }).collect()
}

fn publish_room_seed_inventory(
    output: &watch::Sender<Vec<RoomSeededFile>>,
    by_peer: &HashMap<libp2p::PeerId, HashMap<String, FileOffer>>,
    active_room_peer_ids: &HashSet<libp2p::PeerId>,
) {
    let mut inventory = HashMap::<(String, String, u8), RoomSeededFile>::new();
    for (peer_id, offers) in by_peer {
        if !active_room_peer_ids.contains(peer_id) {
            continue;
        }
        for offer in offers.values() {
            let key = (
                offer.transfer_id.clone(),
                offer.sha256.clone(),
                offer.protocol_version,
            );
            let entry = inventory.entry(key).or_insert_with(|| RoomSeededFile {
                offer: offer.clone(),
                provider_peer_ids: Vec::new(),
            });
            entry.provider_peer_ids.push(peer_id.to_string());
        }
    }
    let mut files = inventory.into_values().collect::<Vec<_>>();
    for file in &mut files {
        file.provider_peer_ids.sort();
        file.provider_peer_ids.dedup();
    }
    files.sort_by(|left, right| left.offer.filename.cmp(&right.offer.filename)
        .then_with(|| left.offer.transfer_id.cmp(&right.offer.transfer_id)));
    let _ = output.send(files);
}

fn seed_inventory_page_bounds(total: usize, cursor: u32) -> (usize, usize, Option<u32>) {
    let start = (cursor as usize).min(total);
    let end = start.saturating_add(SEED_INVENTORY_PAGE_SIZE).min(total);
    (start, end, (end < total).then_some(end as u32))
}

fn provider_key(digest: &str, protocol_version: u8) -> kad::RecordKey {
    let key = format!("thematrix:file:v{protocol_version}:{digest}");
    kad::RecordKey::new(&key)
}


#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use sha2::Digest as _;
    use std::collections::{HashMap, HashSet};
    use std::time::Duration;

    #[tokio::test]
    async fn durable_discovery_sequence_advances_and_survives_reloads() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-discovery-sequence-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create sequence test directory");
        let first = next_persisted_announcement_sequence(&directory).await
            .expect("allocate first durable sequence");
        let second = next_persisted_announcement_sequence(&directory).await
            .expect("reload and advance durable sequence");
        assert!(second > first);

        // Simulate a wall clock moving backwards: the persistent counter still
        // advances beyond the last signed revision.
        tokio::fs::write(directory.join("discovery-sequence"), format!("{second}\n"))
            .await.expect("restore persisted counter value");
        let third = next_persisted_announcement_sequence(&directory).await
            .expect("advance beyond persisted sequence");
        assert!(third > second);
        let saved = tokio::fs::read_to_string(directory.join("discovery-sequence"))
            .await.expect("read final durable sequence");
        let saved_sequences = saved.lines()
            .map(str::parse::<u64>)
            .collect::<std::result::Result<Vec<_>, _>>()
            .expect("parse persisted sequence journal");
        assert_eq!(saved_sequences, vec![second, third]);
        tokio::fs::remove_dir_all(directory).await.expect("remove sequence test directory");
    }

    #[tokio::test]
    async fn inventory_codec_preserves_wire_format_and_records_negotiated_write() -> Result<()> {
        let now = Instant::now();
        let progress = inventory_stream_progress(now);
        let request = SeedInventoryRequest { cursor: 7, progress: Some(progress.clone()), suppress_negotiation: false };
        assert_eq!(serde_json::to_value(&request)?, serde_json::json!({"cursor": 7}));
        let mut codec = InventoryCodec::default();
        let mut output = futures::io::Cursor::new(Vec::<u8>::new());
        let protocol = StreamProtocol::new(SEED_INVENTORY_PROTOCOL);
        request_response::Codec::write_request(&mut codec, &protocol, &mut output, request).await?;
        assert_eq!(progress.lock().unwrap().0, InventoryStreamStage::RequestWritten);
        let mut input = futures::io::Cursor::new(output.into_inner());
        let received = request_response::Codec::read_request(&mut InventoryCodec::default(), &protocol, &mut input).await?;
        assert_eq!(received.cursor, 7);
        assert!(received.progress.is_none());
        let response = SeedInventoryResponse { offers: Vec::new(), next_cursor: None, error: None };
        let mut input = futures::io::Cursor::new(serde_json::to_vec(&response)?);
        request_response::Codec::read_response(&mut codec, &protocol, &mut input).await?;
        assert_eq!(progress.lock().unwrap().0, InventoryStreamStage::ResponseDecoded);
        Ok(())
    }

    #[test]
    fn inventory_push_stages_only_complete_bound_snapshots() -> Result<()> {
        let peer = libp2p::PeerId::random();
        let connection = libp2p::swarm::dial_opts::DialOpts::peer_id(peer).build().connection_id();
        let other_connection = libp2p::swarm::dial_opts::DialOpts::peer_id(peer).build().connection_id();
        let local = libp2p::PeerId::random().to_string();
        let id = uuid::Uuid::new_v4();
        let now = Instant::now();
        let mut incoming = HashMap::new();
        let first = InventoryPushPage { room_id: "!test:example.org".to_owned(), snapshot_id: id,
            revision: 1, cursor: 0, next_cursor: Some(1), offers: vec![seed_offer("one", &"a".repeat(64))] };
        assert!(stage_inventory_push(&mut incoming, peer, connection, first, &local, now)?.is_none());
        let last = InventoryPushPage { room_id: "!test:example.org".to_owned(), snapshot_id: id,
            revision: 1, cursor: 1, next_cursor: None, offers: vec![seed_offer("two", &"b".repeat(64))] };
        assert!(stage_inventory_push(&mut incoming, peer, other_connection, last.clone(), &local, now).is_err());
        assert_eq!(stage_inventory_push(&mut incoming, peer, connection, last, &local, now)?.unwrap().len(), 2);
        assert!(incoming.is_empty());
        Ok(())
    }

    #[test]
    fn inventory_close_before_wire_failure_only_affects_the_bound_pull() {
        let peer = libp2p::PeerId::random();
        let now = Instant::now();
        let mut requests = InventoryRequests::default();
        let bound = ConnectionId::new_unchecked(1);
        let other = ConnectionId::new_unchecked(2);
        requests.dispatched(17_u32, peer, 64, now);
        let progress = inventory_stream_progress(now);
        progress.lock().unwrap().2 = Some(bound);
        requests.stream_progress.insert(17, progress);
        assert_eq!(requests.pull_on_closed_connection(peer, other, 1), None);
        assert_eq!(requests.pull_on_closed_connection(peer, bound, 1), Some((17, 64)));
        assert_eq!(requests.pull_on_closed_connection(peer, other, 0), Some((17, 64)));
        requests.current.remove(&17);
        assert!(requests.outstanding.contains_key(&17));
        requests.dispatched(18, peer, 0, now);
        assert_eq!(requests.completed(&17), None);
        assert_eq!(requests.completed(&18), Some((peer, 0)));
    }

    #[test]
    fn inventory_counts_each_current_attempt_only_once() {
        let peer = libp2p::PeerId::random();
        let mut requests = InventoryRequests::default();
        let mut stalls = 0;
        requests.dispatched(1_u32, peer, 0, Instant::now());
        assert!(requests.count_stall(1, peer, &mut stalls));
        assert!(!requests.count_stall(1, peer, &mut stalls));
        assert_eq!(stalls, 1);
        requests.advance_generation(peer);
        requests.dispatched(2, peer, 0, Instant::now());
        assert_eq!(requests.completed(&1), None);
        assert!(!requests.count_stall(1, peer, &mut stalls));
        assert!(requests.count_stall(2, peer, &mut stalls));
        assert_eq!(stalls, 2);
        assert_eq!(requests.completed(&2), Some((peer, 0)));
        assert!(requests.counted_stalls.is_empty());
    }

    #[test]
    fn inventory_failed_replacement_penalizes_only_matching_dial() -> Result<()> {
        let peer = libp2p::PeerId::random();
        let now = Instant::now();
        let mut requests = InventoryRequests::<u32>::default();
        let address: Multiaddr = "/ip4/127.0.0.1/tcp/5001".parse()?;
        let connection = ConnectionId::new_unchecked(4);
        requests.replacements.insert(peer, InventoryReplacement {
            address: address.clone(),
            connection,
            old_connections: vec![],
            deadline: now + SEED_INVENTORY_REPLACEMENT_DEADLINE,
        });
        requests.fail_replacement(peer, ConnectionId::new_unchecked(3), now);
        assert!(requests.replacements.contains_key(&peer));
        assert!(requests.route_failures.is_empty());
        requests.fail_replacement(peer, connection, now);
        requests.fail_replacement(peer, connection, now);
        assert_eq!(requests.route_failure_score(&peer, &address, now), (true, 1));
        let later = now + Duration::from_secs(3);
        assert_eq!(requests.route_failure_score(&peer, &address, later), (false, 1));
        Ok(())
    }

    #[test]
    fn inventory_uses_surviving_session_after_current_route_stalls() -> Result<()> {
        let peer = libp2p::PeerId::random();
        let now = Instant::now();
        let mut requests = InventoryRequests::<u32>::default();
        let first = ConnectionId::new_unchecked(1);
        let other = ConnectionId::new_unchecked(2);
        requests.endpoints.insert(peer, HashMap::from([
            (first, "/ip4/127.0.0.1/tcp/5001".parse()?),
            (other, "/ip4/127.0.0.1/tcp/5002".parse()?),
        ]));
        requests.healthy_connections.insert(peer, first);
        requests.record_route_failure(peer, first, now);
        assert_eq!(requests.selected_connection(&peer, now), Some(other));
        Ok(())
    }

    #[test]
    fn inventory_negotiation_and_response_deadlines_are_independent() {
        let peer = libp2p::PeerId::random();
        let now = Instant::now();
        let mut requests = InventoryRequests::default();
        requests.dispatched(1_u32, peer, 0, now);
        let progress = inventory_stream_progress(now);
        requests.stream_progress.insert(1, progress.clone());
        let delay = inventory_watchdog_delay(&peer, 0);
        assert!(requests.recovery_due(&peer, Some(&now), now + delay, delay));
        { let mut state = progress.lock().unwrap(); state.0 = InventoryStreamStage::ReadingResponse; state.1 = now + delay; }
        assert!(!requests.recovery_due(&peer, Some(&now), now + delay + Duration::from_secs(1), delay));
        assert!(requests.recovery_due(&peer, Some(&now), now + delay + SEED_INVENTORY_RESPONSE_DEADLINE, delay));
    }

    #[test]
    fn inventory_replacement_generation_rejects_late_completion_without_losing_new_request() {
        let peer = libp2p::PeerId::random();
        let now = Instant::now();
        let mut requests = InventoryRequests::default();
        requests.dispatched(1_u32, peer, 0, now);
        requests.advance_generation(peer);
        requests.dispatched(2_u32, peer, 0, now);
        assert_eq!(requests.completed(&1), None);
        assert_eq!(requests.completed(&2), Some((peer, 0)));
        assert!(requests.request_generation.is_empty());
        assert!(requests.outstanding.is_empty());
    }

    #[test]
    fn inventory_admission_is_fifo_and_backoff_is_bounded() {
        let first = libp2p::PeerId::random();
        let second = libp2p::PeerId::random();
        let now = Instant::now();
        let mut requests = InventoryRequests::<u32>::default();
        requests.admission.insert(second, now + Duration::from_secs(1));
        requests.admission.insert(first, now);
        assert_eq!(requests.ready_admissions(now + Duration::from_secs(2)), vec![first, second]);
        assert_eq!(requests.phase(&first, now), InventoryRecoveryPhase::AwaitingAdmission);
        requests.cooldown.insert(first, now + inventory_retry_backoff(3));
        assert_eq!(requests.phase(&first, now), InventoryRecoveryPhase::Backoff);
        assert_eq!(requests.ready_admissions(now + Duration::from_secs(2)), vec![second]);
        assert_eq!(inventory_retry_backoff(u8::MAX), Duration::from_secs(8));
        assert!(inventory_watchdog_delay(&first, 2) < SEED_INVENTORY_REQUEST_TIMEOUT);
    }

    #[test]
    fn inventory_watchdog_recovers_silence_despite_targeted_polling_and_late_events() {
        let peer = libp2p::PeerId::random();
        let start = Instant::now();
        let mut requests = InventoryRequests::default();
        let mut refreshing = HashSet::from([peer]);
        let mut last = HashMap::from([(peer, start)]);
        requests.dispatched(1, peer, 0, start);
        let delay = inventory_watchdog_delay(&peer, 0);
        for seconds in (0..delay.as_secs()).step_by(3) {
            assert!(refreshing.contains(&peer));
            assert!(!requests.recovery_due(&peer, last.get(&peer), start + Duration::from_secs(seconds), delay));
        }
        let retry = start + delay;
        assert!(requests.recovery_due(&peer, last.get(&peer), retry, delay));
        clear_room_seed_inventory_peer_requests(&peer, &mut requests.current, &mut refreshing);
        assert!(requests.can_dispatch(peer, retry));
        requests.dispatched(2, peer, 0, retry);
        last.insert(peer, retry);
        refreshing.insert(peer);
        assert!(!requests.can_dispatch(peer, retry));
        assert_eq!(requests.completed(&1), None);
        assert_eq!(requests.current.get(&2), Some(&(peer, 0)));
        let second_delay = inventory_watchdog_delay(&peer, 1);
        assert!(requests.recovery_due(&peer, last.get(&peer), retry + second_delay, second_delay));
        clear_room_seed_inventory_peer_requests(&peer, &mut requests.current, &mut refreshing);
        assert!(inventory_should_reconnect(2, false));
        assert!(!inventory_should_reconnect(2, true));
        assert_eq!(requests.completed(&2), None);
    }

    #[test]
    fn inventory_recovery_uses_an_alternative_verified_route_within_dial_policy() -> Result<()> {
        let key = Keypair::generate_ed25519();
        let peer = key.public().to_peer_id();
        let user = "@provider:example.org";
        let direct: Multiaddr = "/ip4/127.0.0.1/tcp/5001".parse()?;
        let other: Multiaddr = "/ip4/127.0.0.1/tcp/5002".parse()?;
        let relay = libp2p::PeerId::random();
        let circuit: Multiaddr = format!("/ip4/127.0.0.1/tcp/5003/p2p/{relay}/p2p-circuit").parse()?;
        let learned: Multiaddr = "/ip4/127.0.0.1/tcp/5999".parse()?;
        let known = [direct.clone(), other.clone(), circuit.clone(), learned.clone()];
        let addresses = known[..3].iter().map(|addr| format!("{addr}/p2p/{peer}")).collect();
        let body = discovery::create_announcement(&key, user, "announce", addresses, false)?;
        let mut record = discovery::verify_announcement_details(&body, user).unwrap();
        record.addresses.push(format!("{learned}/p2p/{peer}"));
        assert_eq!(inventory_recovery_routes(peer, Some(&record), &known, &direct, false), vec![circuit.clone()]);
        assert_eq!(inventory_recovery_routes(peer, Some(&record), &known, &circuit, true), vec![circuit.clone()]);
        assert_eq!(inventory_recovery_routes(peer, Some(&record), &known[..2], &direct, false), vec![other]);
        assert!(inventory_recovery_routes(peer, Some(&record), &[learned], &circuit, false).is_empty());
        Ok(())
    }

    #[test]
    fn inventory_watchdog_finds_unfinished_wire_request_after_probe_state_is_lost() {
        let peer = libp2p::PeerId::random();
        let start = Instant::now();
        let mut requests = InventoryRequests::default();
        requests.dispatched(58, peer, 0, start);
        requests.current.clear();
        let mut refreshing = HashSet::new();
        let last = HashMap::from([(peer, start)]);
        requests.restore_refresh_intent(&mut refreshing, &last, |_| false);
        assert!(refreshing.is_empty());
        requests.restore_refresh_intent(&mut refreshing, &last, |_| true);
        assert_eq!(refreshing, HashSet::from([peer]));
        let now = start + Duration::from_millis(47_790);
        requests.reap_finished_superseded(now, |_, _| false);
        assert!(refreshing.contains(&peer) && requests.recovery_due(&peer, last.get(&peer), now, inventory_watchdog_delay(&peer, 0)));
        // An accepted newer page, or leaving the room, must not revive old requests.
        requests.dispatched(59, peer, 0, start);
        refreshing.clear();
        requests.restore_refresh_intent(&mut refreshing, &HashMap::from([(peer, now)]), |_| true);
        requests.restore_refresh_intent(&mut refreshing, &HashMap::new(), |_| true);
        assert!(refreshing.is_empty());
    }

    #[test]
    fn inventory_admission_limits_total_streams_and_honors_peer_cooldown() {
        let now = Instant::now();
        let peer = libp2p::PeerId::random();
        let mut requests = InventoryRequests::default();
        requests.cooldown.insert(peer, now + Duration::from_secs(60));
        assert!(!requests.can_dispatch(peer, now));
        assert!(requests.can_dispatch(peer, now + Duration::from_secs(60)));
        for id in 0..SEED_INVENTORY_MAX_CONCURRENT_STREAMS {
            requests.dispatched(id, libp2p::PeerId::random(), 0, now);
        }
        assert!(!requests.can_dispatch(peer, now + Duration::from_secs(60)));
        assert!(requests.completed(&0).is_some());
        assert!(requests.can_dispatch(peer, now + Duration::from_secs(60)));
    }

    #[test]
    fn final_peer_disconnect_clears_only_that_peers_pending_inventory_state() {
        let disconnected = libp2p::PeerId::random();
        let retained = libp2p::PeerId::random();
        let mut pending = HashMap::from([
            (1_u8, (disconnected, 0_u32)),
            (2_u8, (retained, 0_u32)),
            (3_u8, (disconnected, 128_u32)),
        ]);
        let mut refreshing = HashSet::from([disconnected, retained]);

        clear_room_seed_inventory_peer_requests(
            &disconnected,
            &mut pending,
            &mut refreshing,
        );

        assert_eq!(pending.len(), 1);
        assert_eq!(pending.get(&2), Some(&(retained, 0)));
        assert!(!refreshing.contains(&disconnected));
        assert!(refreshing.contains(&retained));
    }

    #[test]
    fn inventory_cooldown_accepts_current_reply_and_reclaims_only_abandoned_slots() {
        let peer = libp2p::PeerId::random();
        let start = Instant::now();
        let delay = SEED_INVENTORY_STALE_REQUEST_TIMEOUT;
        let now = start + delay;
        let mut requests = InventoryRequests::default();
        requests.dispatched(57, peer, 0, start);
        requests.current.remove(&57);
        requests.dispatched(58, peer, 0, start);
        requests.cooldown.insert(peer, now + Duration::from_secs(60));
        assert!(!requests.recovery_due(&peer, Some(&start), now, delay));
        requests.reap_finished_superseded(now, |_, _| true);
        assert!(requests.has_full_peer_slots(peer));
        requests.reap_finished_superseded(now, |_, _| false);
        assert!(!requests.has_full_peer_slots(peer));
        assert_eq!(requests.completed(&58), Some((peer, 0)));
        assert_eq!(requests.completed(&57), None);
    }

    #[test]
    fn live_inventory_retry_window_exceeds_wire_timeout_with_scheduling_margin() {
        assert!(SEED_INVENTORY_REQUEST_TIMEOUT >= Duration::from_secs(30));
        assert!(SEED_INVENTORY_STALE_REQUEST_TIMEOUT >= Duration::from_secs(35));
        assert!(
            SEED_INVENTORY_STALE_REQUEST_TIMEOUT
                >= SEED_INVENTORY_REQUEST_TIMEOUT + Duration::from_secs(5)
        );
    }

    #[test]
    fn distributed_relay_selection_ranks_healthy_low_latency_routes_first() {
        let peers = (0..5).map(|_| libp2p::PeerId::random()).collect::<Vec<_>>();
        let addresses = peers.iter().enumerate().map(|(index, peer)| (
            *peer,
            format!("/ip4/192.0.2.{}/tcp/4001", 10 + index).parse::<Multiaddr>().unwrap(),
        )).collect::<HashMap<_, _>>();
        let accepted = peers.iter().copied().collect::<HashSet<_>>();
        let health = HashMap::from([
            (peers[0].to_string(), PeerHealth { status: PeerHealthStatus::Healthy, last_rtt_ms: Some(48), consecutive_failures: 0 }),
            (peers[1].to_string(), PeerHealth { status: PeerHealthStatus::Healthy, last_rtt_ms: Some(9), consecutive_failures: 0 }),
            (peers[2].to_string(), PeerHealth { status: PeerHealthStatus::Unsupported, last_rtt_ms: None, consecutive_failures: 0 }),
            (peers[3].to_string(), PeerHealth { status: PeerHealthStatus::Checking, last_rtt_ms: None, consecutive_failures: 0 }),
            (peers[4].to_string(), PeerHealth { status: PeerHealthStatus::Degraded, last_rtt_ms: Some(2), consecutive_failures: 2 }),
        ]);

        let no_load = HashMap::new();
        let no_throughput = HashMap::new();
        let selected = select_relay_routes(
            &accepted, &addresses, &health, &no_load, &no_throughput, 1_000, 4,
        );
        assert_eq!(selected.len(), 4);
        assert_eq!(selected[0].0, peers[1], "fast healthy relay is the primary");
        assert_eq!(selected[1].0, peers[0], "next healthy relay is the first standby");
        assert_eq!(selected[2].0, peers[3], "unmeasured relay remains a fallback");
        assert_eq!(selected[3].0, peers[2], "unsupported ping remains usable");
        assert!(!selected.iter().any(|(peer, _)| *peer == peers[4]),
            "degraded relay should be excluded when the advertised route cap is full");
        assert!(select_relay_routes(
            &accepted, &addresses, &health, &no_load, &no_throughput, 1_000, 0,
        ).is_empty());
    }

    #[test]
    fn intelligent_relay_selection_prefers_capacity_then_observed_path_throughput() {
        let peers = (0..3).map(|_| libp2p::PeerId::random()).collect::<Vec<_>>();
        let addresses = peers.iter().enumerate().map(|(index, peer)| (
            *peer,
            format!("/ip4/198.51.100.{}/tcp/4001", 20 + index).parse::<Multiaddr>().unwrap(),
        )).collect::<HashMap<_, _>>();
        let accepted = peers.iter().copied().collect::<HashSet<_>>();
        let health = peers.iter().map(|peer| (
            peer.to_string(),
            PeerHealth {
                status: PeerHealthStatus::Healthy,
                last_rtt_ms: Some(10),
                consecutive_failures: 0,
            },
        )).collect::<HashMap<_, _>>();
        let loads = HashMap::from([
            (peers[0], discovery::RelayLoad {
                max_reservations: 4, active_reservations: 3,
                max_circuits: 10, active_circuits: 8, sampled_at: 1_000,
            }),
            (peers[1], discovery::RelayLoad {
                max_reservations: 20, active_reservations: 2,
                max_circuits: 20, active_circuits: 2, sampled_at: 1_000,
            }),
            (peers[2], discovery::RelayLoad {
                max_reservations: 20, active_reservations: 2,
                max_circuits: 20, active_circuits: 2, sampled_at: 1_000,
            }),
        ]);
        let throughput = HashMap::from([
            (peers[1], RelayThroughputSample { bytes_per_second: 8_000_000, sampled_at: 1_000 }),
            (peers[2], RelayThroughputSample { bytes_per_second: 2_000_000, sampled_at: 1_000 }),
        ]);

        let selected = select_relay_routes(
            &accepted, &addresses, &health, &loads, &throughput, 1_000, 3,
        );
        assert_eq!(selected.iter().map(|(peer, _)| *peer).collect::<Vec<_>>(),
            vec![peers[1], peers[2], peers[0]],
            "low-pressure relays win first; throughput breaks an equal-load tie");
    }

    #[test]
    fn stale_or_missing_relay_load_falls_back_to_health_and_rtt() {
        let peers = (0..2).map(|_| libp2p::PeerId::random()).collect::<Vec<_>>();
        let addresses = peers.iter().enumerate().map(|(index, peer)| (
            *peer,
            format!("/ip4/203.0.113.{}/tcp/4001", 30 + index).parse::<Multiaddr>().unwrap(),
        )).collect::<HashMap<_, _>>();
        let accepted = peers.iter().copied().collect::<HashSet<_>>();
        let health = HashMap::from([
            (peers[0].to_string(), PeerHealth { status: PeerHealthStatus::Healthy, last_rtt_ms: Some(100), consecutive_failures: 0 }),
            (peers[1].to_string(), PeerHealth { status: PeerHealthStatus::Healthy, last_rtt_ms: Some(10), consecutive_failures: 0 }),
        ]);
        let stale_load = HashMap::from([(
            peers[0],
            discovery::RelayLoad {
                max_reservations: 1, active_reservations: 1,
                max_circuits: 1, active_circuits: 1, sampled_at: 700,
            },
        )]);
        let selected = select_relay_routes(
            &accepted, &addresses, &health, &stale_load, &HashMap::new(), 1_000, 2,
        );
        assert_eq!(selected[0].0, peers[1],
            "a stale saturated report must not disable or penalize a fallback relay");
    }

    #[test]
    fn relay_reservation_admission_skips_freshly_reported_full_relays_only() {
        let full = libp2p::PeerId::random();
        let available = libp2p::PeerId::random();
        let stale = libp2p::PeerId::random();
        let loads = HashMap::from([
            (full, discovery::RelayLoad {
                max_reservations: 2, active_reservations: 2,
                max_circuits: 4, active_circuits: 1, sampled_at: 1_000,
            }),
            (available, discovery::RelayLoad {
                max_reservations: 2, active_reservations: 1,
                max_circuits: 4, active_circuits: 3, sampled_at: 1_000,
            }),
            (stale, discovery::RelayLoad {
                max_reservations: 2, active_reservations: 2,
                max_circuits: 4, active_circuits: 4, sampled_at: 700,
            }),
        ]);
        assert!(!relay_can_accept_reservation(&full, &loads, 1_000));
        assert!(relay_can_accept_reservation(&available, &loads, 1_000));
        assert!(relay_can_accept_reservation(&stale, &loads, 1_000));
        assert!(relay_can_accept_reservation(&libp2p::PeerId::random(), &loads, 1_000));
    }

    #[test]
    fn configured_reservation_per_peer_limit_matches_effective_libp2p_limit() {
        assert_eq!(libp2p_reservation_peer_threshold(1), 0);
        assert_eq!(libp2p_reservation_peer_threshold(2), 1);
        assert_eq!(libp2p_reservation_peer_threshold(8), 7);
    }

    #[test]
    fn android_discovery_and_kademlia_are_scoped_to_device_workers() {
        for relay_only in [false, true] {
            let device = WorkerNetwork::Mobile { loopback_only: false, relay_only };
            let isolated = WorkerNetwork::Mobile { loopback_only: true, relay_only };
            assert!(device.android_device(true));
            assert!(device.can_promote(true));
            assert!(!device.android_device(false));
            assert!(!device.can_promote(false));
            assert!(!isolated.android_device(true));
            assert!(!isolated.can_promote(true));
        }
        for relay_only in [false, true] {
            let desktop = WorkerNetwork::DesktopSdk { relay_only };
            assert!(desktop.desktop_setup());
            assert!(desktop.can_promote(false));
            assert!(!desktop.android_device(false));
            assert_eq!(desktop.sdk_policy(), Some(relay_only));
            assert_eq!(desktop.discovery_kind(&[]), Some("admission"));
            assert!(!WorkerNetwork::Mobile { loopback_only: false, relay_only }.desktop_setup());
        }
        assert!(WorkerNetwork::Production.desktop_setup());
        assert!(WorkerNetwork::Production.can_promote(false));
        assert!(!WorkerNetwork::Production.android_device(true));
    }

    #[test]
    fn android_reprobes_new_leases_and_reconciles_lost_ips() {
        let candidate = AndroidRoute {
            ip: Some(Ipv4Addr::new(1, 1, 1, 1)),
            ..Default::default()
        };
        let tcp = AndroidRoute { tcp_mapped: true, ..candidate };
        let both = AndroidRoute { udp_mapped: true, ..tcp };
        assert!(candidate.needs_probe_after(AndroidRoute::default()));
        assert!(tcp.needs_probe_after(candidate));
        assert!(both.needs_probe_after(tcp));
        assert!(!both.needs_probe_after(both));
        assert!(AndroidRoute::default().needs_probe_after(both));
    }

    #[test]
    fn android_rejects_unroutable_router_and_lookup_results() {
        for ip in ["0.0.0.0", "10.0.0.2", "127.0.0.1", "100.64.1.2", "100.127.255.254",
                   "169.254.1.1", "172.20.1.1", "192.168.1.1", "198.18.0.1", "203.0.113.9",
                   "224.0.0.1", "255.255.255.255"] {
            assert!(!public_candidate(&ip.parse().unwrap()), "{ip}");
        }
        assert!(public_candidate(&Ipv4Addr::new(1, 1, 1, 1)));
    }

    #[test]
    fn desktop_discovery_waits_for_a_route_and_resumes_after_loss() -> Result<()> {
        let network = WorkerNetwork::Production;
        let peer = libp2p::PeerId::random();
        let candidate = format!("/ip4/203.0.113.8/tcp/4001/p2p/{peer}");
        let startup = announcement_addresses_with_direct_fallback(
            &[], std::slice::from_ref(&candidate), None, 1,
        );
        assert_eq!(startup, vec![candidate.clone()]);
        assert_eq!(network.discovery_kind(&startup), Some("announce"));
        assert_eq!(network.discovery_kind(&[]), None);

        let fallback = (candidate, 30);
        let lost = announcement_addresses_with_direct_fallback(&[], &[], Some(&fallback), 30);
        assert_eq!(network.discovery_kind(&lost), None);
        let relay = libp2p::PeerId::random();
        let circuit: Multiaddr = format!("/ip4/203.0.113.9/tcp/4001/p2p/{relay}/p2p-circuit/p2p/{peer}").parse()?;
        let restored = announcement_addresses_with_direct_fallback(
            std::slice::from_ref(&circuit), &[], Some(&fallback), 31,
        );
        assert_eq!(network.discovery_kind(&restored), Some("announce"));
        assert_eq!(restored, vec![circuit.to_string()]);
        Ok(())
    }

    #[test]
    fn mobile_discovery_switches_between_admission_and_routes() -> Result<()> {
        check_mobile_discovery_transitions()
    }

    #[test]
    fn android_direct_routes_survive_reconciliation_and_signed_round_trip() -> Result<()> {
        let key = Keypair::generate_ed25519();
        let peer = key.public().to_peer_id();
        let user = "@android:example.org";
        let candidates = android_direct_candidates(Ipv4Addr::new(203, 0, 113, 7), 43210, peer);
        assert_eq!(candidates, vec![
            format!("/ip4/203.0.113.7/tcp/43210/p2p/{peer}"),
            format!("/ip4/203.0.113.7/udp/43210/quic-v1/p2p/{peer}"),
        ]);
        assert_eq!(announcement_addresses_with_direct_fallback(&[], &candidates, None, 30), candidates);
        let relay = libp2p::PeerId::random();
        let circuit: Multiaddr = format!("/ip4/203.0.113.9/tcp/4001/p2p/{relay}/p2p-circuit/p2p/{peer}").parse()?;
        let circuits = std::slice::from_ref(&circuit);
        let addresses = announcement_addresses_with_direct_fallback(circuits, &candidates, None, 60);
        let body = discovery::create_announcement(&key, user, "announce", addresses, false)?;
        let verified = discovery::verify_announcement_details(&body, user).unwrap();
        assert_eq!(&verified.addresses[..2], candidates.as_slice());
        assert_eq!(verified.addresses[2], circuit.to_string());
        assert_eq!(announcement_addresses_with_direct_fallback(circuits, &[], None, 90), vec![circuit.to_string()]);
        assert_eq!(announcement_addresses_with_direct_fallback(&vec![circuit; 16], &candidates, None, 60).len(), 16);
        Ok(())
    }

    #[test]
    fn direct_announcement_fallback_survives_transient_private_nat_status() {
        let local_peer = libp2p::PeerId::random();
        let relay_peer = libp2p::PeerId::random();
        let direct: Multiaddr = format!("/ip4/203.0.113.10/tcp/4001/p2p/{local_peer}")
            .parse()
            .expect("valid direct address");
        let relay: Multiaddr = format!(
            "/ip4/203.0.113.20/tcp/4001/p2p/{relay_peer}/p2p-circuit/p2p/{local_peer}"
        )
        .parse()
        .expect("valid relay circuit address");
        let direct_fallback = (direct.to_string(), 500);

        assert_eq!(
            announcement_addresses_with_direct_fallback(&[], &[], Some(&direct_fallback), 499),
            vec![direct.to_string()],
            "a transient relay outage must not erase a recently verified direct route",
        );
        assert_eq!(
            announcement_addresses_with_direct_fallback(std::slice::from_ref(&relay), &[], Some(&direct_fallback), 499),
            vec![direct.to_string(), relay.to_string()],
            "direct and relay routes should both remain available during recovery",
        );
        assert_eq!(
            announcement_addresses_with_direct_fallback(std::slice::from_ref(&relay), &[], Some(&direct_fallback), 500),
            vec![relay.to_string()],
            "the direct fallback must expire instead of being advertised forever",
        );
        assert_eq!(
            announcement_addresses_with_direct_fallback(std::slice::from_ref(&relay), &[], None, 499),
            vec![relay.to_string()],
            "relay-only peers must retain their normal route announcement",
        );
    }

    #[test]
    fn identify_does_not_replace_an_active_relay_listener_with_another_transport() {
        let relay = libp2p::PeerId::random();
        let tcp: Multiaddr = "/ip4/127.0.0.1/tcp/4001".parse().unwrap();
        let quic: Multiaddr = "/ip4/127.0.0.1/udp/4001/quic-v1".parse().unwrap();
        let existing = tcp.clone().with(Protocol::P2p(relay));
        let alternative = quic.clone().with(Protocol::P2p(relay));
        assert_eq!(
            identified_relay_address(Some(&existing), Some(quic.clone()), None, relay, true),
            Some(existing.clone()),
        );
        assert_eq!(
            identified_relay_address(Some(&existing), Some(quic), None, relay, false),
            Some(alternative),
        );
        assert_eq!(
            identified_relay_address(None, None, Some(tcp), relay, false),
            Some(existing),
        );
    }

    #[cfg(feature = "swarm-stress")]
    #[test]
    fn cancellation_fixture_holds_only_later_batches_for_exact_target() {
        let consumer = libp2p::PeerId::random();
        let other = libp2p::PeerId::random();
        let target = ("cycle".to_owned(), consumer);
        assert!(!stress_holds_file_request(Some(&target), "cycle", consumer, 0));
        assert!(stress_holds_file_request(Some(&target), "cycle", consumer, MAX_BATCH_CHUNKS));
        assert!(!stress_holds_file_request(Some(&target), "other", consumer, MAX_BATCH_CHUNKS));
        assert!(!stress_holds_file_request(Some(&target), "cycle", other, MAX_BATCH_CHUNKS));
        assert!(!stress_holds_file_request(None, "cycle", consumer, MAX_BATCH_CHUNKS));
    }

    #[test]
    fn upstream_reservation_waits_for_the_existing_room_dial() {
        let mut policy = RelayRoutePolicy::default();
        let relay = libp2p::PeerId::random();
        let other = libp2p::PeerId::random();
        let connection = ConnectionId::new_unchecked(7);
        assert!(relay_dial_ready(&policy, &relay, false));
        policy.pending.insert(connection, relay);
        assert!(!relay_dial_ready(&policy, &relay, false));
        assert!(relay_dial_ready(&policy, &other, false));
        // An inbound connection can win before the outbound dial finishes.
        assert!(relay_dial_ready(&policy, &relay, true));
        policy.pending.remove(&connection);
        assert!(relay_dial_ready(&policy, &relay, false));
    }

    #[test]
    fn rejected_relay_reservations_use_exponential_peer_specific_backoff() {
        let relay_a = libp2p::PeerId::random();
        let relay_b = libp2p::PeerId::random();
        let mut backoff = HashMap::<libp2p::PeerId, RelayReservationRetry>::new();

        assert!(relay_reservation_retry_allowed(&relay_a, &backoff, 100));
        let first_delay = record_relay_reservation_failure(&mut backoff, relay_a, 100);
        assert_eq!(first_delay, 60);
        assert!(!relay_reservation_retry_allowed(&relay_a, &backoff, 159));
        assert!(relay_reservation_retry_allowed(&relay_a, &backoff, 160));

        let second_delay = record_relay_reservation_failure(&mut backoff, relay_a, 160);
        assert_eq!(second_delay, 120);
        assert!(!relay_reservation_retry_allowed(&relay_a, &backoff, 279));
        assert!(relay_reservation_retry_allowed(&relay_a, &backoff, 280));

        // A saturated relay does not block a distinct candidate.
        assert!(relay_reservation_retry_allowed(&relay_b, &backoff, 160));

        let mut delay = second_delay;
        for _ in 0..8 {
            delay = record_relay_reservation_failure(&mut backoff, relay_a, 1_000);
        }
        assert_eq!(delay, RELAY_RESERVATION_RETRY_MAX_SECS);
        assert!(!relay_reservation_retry_allowed(&relay_a, &backoff, 1_000));
        backoff.remove(&relay_a);
        assert!(relay_reservation_retry_allowed(&relay_a, &backoff, 1_000));
    }

    #[test]
    fn relay_route_policy_rejects_direct_and_autonomous_dials_without_penalizing_other_routes() -> Result<()> {
        let peer = libp2p::PeerId::random();
        let relay = libp2p::PeerId::random();
        let other = libp2p::PeerId::random();
        let direct: Multiaddr = "/ip4/127.0.0.1/tcp/41001".parse()?;
        let circuit: Multiaddr = format!("/ip4/127.0.0.1/tcp/41002/p2p/{relay}/p2p-circuit").parse()?;
        let quic: Multiaddr = format!("/ip4/127.0.0.1/udp/41003/quic-v1/p2p/{other}/p2p-circuit").parse()?;
        let mut policy = RelayRoutePolicy::default();
        assert!(policy.allows_dial(peer, std::slice::from_ref(&direct), false));
        assert!(!policy.allows_dial(peer, &[], true));
        assert!(!policy.allows_dial(peer, &[direct.clone(), circuit.clone()], true));
        assert!(policy.allows_dial(peer, std::slice::from_ref(&quic), true));
        policy.direct_control_peers.insert(peer);
        assert!(policy.allows_dial(peer, std::slice::from_ref(&direct), true));
        policy.pins.insert(peer, vec![circuit.clone()]);
        assert!(!policy.allows_endpoint(peer, &direct, false));
        assert!(!policy.allows_endpoint(peer, &quic, false));
        assert!(policy.allows_endpoint(peer, &circuit, false));
        assert!(policy.allows_dial(peer, &[circuit.clone().with(Protocol::P2p(peer))], false));
        let now = Instant::now();
        policy.record_route_failure(peer, &circuit, now);
        assert_eq!(policy.available_routes(peer, &[circuit.clone(), quic.clone()], now), vec![quic]);
        policy.clear_route_failure(peer, &circuit);
        assert_eq!(policy.available_routes(peer, std::slice::from_ref(&circuit), now), vec![circuit]);
        policy.pins.insert(peer, Vec::new());
        assert!(!policy.allows_dial(peer, &[direct], false));
        Ok(())
    }

    #[test]
    fn relay_route_policy_keeps_competing_dial_ids_independent() {
        let peer = libp2p::PeerId::random();
        let first = libp2p::swarm::dial_opts::DialOpts::peer_id(peer).build().connection_id();
        let second = libp2p::swarm::dial_opts::DialOpts::peer_id(peer).build().connection_id();
        let mut policy = RelayRoutePolicy::default();
        policy.pending.insert(first, peer);
        policy.pending.insert(second, peer);
        policy.required.insert(peer);
        policy.pending.remove(&first);
        assert!(policy.pending_for(&peer));
        assert!(policy.required.contains(&peer));
        assert!(intentional_dial_rejection(&libp2p::swarm::DialError::Denied {
            cause: libp2p::swarm::ConnectionDenied::new(RoutePolicyDenied),
        }));
        policy.pending.remove(&second);
        assert!(!policy.pending_for(&peer));
        assert!(policy.required.contains(&peer));
    }

    #[test]
    fn forced_stress_route_rejects_identify_learned_direct_addresses() {
        let direct = "/ip4/127.0.0.1/tcp/41001".parse::<Multiaddr>().unwrap();
        let circuit = "/ip4/127.0.0.1/tcp/41002/p2p-circuit".parse::<Multiaddr>().unwrap();
        let allowed = vec![circuit.clone()];

        assert!(stress_forced_route_allows_address(&circuit, Some(&allowed)));
        assert!(!stress_forced_route_allows_address(&direct, Some(&allowed)));
        let no_outbound_routes = Vec::new();
        assert!(!stress_forced_route_allows_address(&direct, Some(&no_outbound_routes)));
        assert!(!stress_forced_route_allows_address(&circuit, Some(&no_outbound_routes)));
        assert!(stress_forced_route_allows_address(&direct, None));
    }

    #[test]
    fn forced_stress_route_rejects_late_direct_and_wrong_relay_connections() {
        let selected_relay = libp2p::PeerId::random();
        let other_relay = libp2p::PeerId::random();
        let destination = libp2p::PeerId::random();
        let selected_route = format!(
            "/ip4/127.0.0.1/tcp/41002/p2p/{selected_relay}/p2p-circuit"
        ).parse::<Multiaddr>().unwrap();
        let selected_remote = format!(
            "/ip4/127.0.0.1/tcp/41002/p2p/{selected_relay}/p2p-circuit/p2p/{destination}"
        ).parse::<Multiaddr>().unwrap();
        let wrong_remote = format!(
            "/ip4/127.0.0.1/tcp/41003/p2p/{other_relay}/p2p-circuit/p2p/{destination}"
        ).parse::<Multiaddr>().unwrap();
        let direct_remote = format!(
            "/ip4/127.0.0.1/tcp/41004/p2p/{destination}"
        ).parse::<Multiaddr>().unwrap();
        let allowed = vec![selected_route];

        assert!(stress_forced_route_allows_connection(true, &selected_remote, Some(&allowed)));
        assert!(!stress_forced_route_allows_connection(false, &direct_remote, Some(&allowed)));
        assert!(!stress_forced_route_allows_connection(true, &wrong_remote, Some(&allowed)));

        // An empty pin suppresses this endpoint's outbound dials but must still
        // permit the incoming relay circuit initiated by the other endpoint.
        let no_outbound_routes = Vec::new();
        assert!(!stress_forced_route_allows_connection(false, &direct_remote, Some(&no_outbound_routes)));
        assert!(stress_forced_route_allows_connection(true, &selected_remote, Some(&no_outbound_routes)));
        assert!(stress_forced_route_allows_connection(false, &direct_remote, None));
    }

    #[test]
    fn relay_load_tracker_counts_reservations_and_active_circuits() {
        #[allow(deprecated)]
        fn event_tests() {
            let relay_a = libp2p::PeerId::random();
            let relay_b = libp2p::PeerId::random();
            let mut tracker = RelayLoadTracker::default();
            assert!(tracker.apply_event(relay::Event::ReservationReqAccepted {
                src_peer_id: relay_a, renewed: false,
            }));
            assert!(!tracker.apply_event(relay::Event::ReservationReqAccepted {
                src_peer_id: relay_a, renewed: true,
            }));
            assert_eq!(tracker.reservations.len(), 1);
            assert!(tracker.apply_event(relay::Event::CircuitReqAccepted {
                src_peer_id: relay_a, dst_peer_id: relay_b,
            }));
            assert!(tracker.apply_event(relay::Event::CircuitReqAccepted {
                src_peer_id: relay_a, dst_peer_id: relay_b,
            }));
            assert_eq!(tracker.circuits.values().copied().sum::<u32>(), 2);
            assert!(tracker.apply_event(relay::Event::CircuitClosed {
                src_peer_id: relay_a, dst_peer_id: relay_b, error: None,
            }));
            assert_eq!(tracker.circuits.values().copied().sum::<u32>(), 1);
            assert!(tracker.apply_event(relay::Event::ReservationClosed { src_peer_id: relay_a }));
            assert!(tracker.reservations.is_empty());
        }
        event_tests();
    }

    #[test]
    fn relay_throughput_uses_a_smoothed_recent_path_sample() {
        let relay_peer = libp2p::PeerId::random();
        let mut samples = HashMap::new();
        record_relay_throughput(&mut samples, relay_peer, 1_000, Duration::from_secs(1), 100);
        assert_eq!(samples[&relay_peer].bytes_per_second, 1_000);
        record_relay_throughput(&mut samples, relay_peer, 3_000, Duration::from_secs(1), 101);
        assert_eq!(samples[&relay_peer].bytes_per_second, 1_500);
        record_relay_throughput(&mut samples, relay_peer, 4_000, Duration::from_secs(1), 500);
        assert_eq!(samples[&relay_peer].bytes_per_second, 4_000,
            "expired samples must not distort a new route measurement");
    }

    #[test]
    fn relay_throughput_samples_are_pruned_when_a_relay_leaves_the_directory() {
        let active_peer = libp2p::PeerId::random();
        let departed_peer = libp2p::PeerId::random();
        let mut samples = HashMap::new();
        samples.insert(active_peer, RelayThroughputSample {
            bytes_per_second: 10,
            sampled_at: 100,
        });
        samples.insert(departed_peer, RelayThroughputSample {
            bytes_per_second: 20,
            sampled_at: 100,
        });
        let mut active_relays = HashMap::new();
        active_relays.insert(
            active_peer,
            "/ip4/127.0.0.1/tcp/4001".parse::<Multiaddr>().unwrap(),
        );

        prune_relay_throughput_samples(&mut samples, &active_relays);

        assert_eq!(samples.len(), 1);
        assert!(samples.contains_key(&active_peer));
        assert!(!samples.contains_key(&departed_peer));
    }

    #[test]
    fn relay_peer_is_extracted_only_before_the_circuit_boundary() {
        let relay_peer = libp2p::PeerId::random();
        let destination = libp2p::PeerId::random();
        let address = format!(
            "/ip4/192.0.2.40/tcp/4001/p2p/{relay_peer}/p2p-circuit/p2p/{destination}"
        ).parse::<Multiaddr>().unwrap();
        assert_eq!(relay_peer_from_multiaddr(&address), Some(relay_peer));
        let direct = format!("/ip4/192.0.2.40/tcp/4001/p2p/{relay_peer}")
            .parse::<Multiaddr>().unwrap();
        assert_eq!(relay_peer_from_multiaddr(&direct), None);
    }

    #[test]
    fn distributed_relay_multiaddresses_preserve_relay_and_destination_peer_ids() {
        let local_peer = libp2p::PeerId::random();
        let relay_peer = libp2p::PeerId::random();
        let relay_base = format!("/ip4/192.0.2.40/tcp/4001/p2p/{relay_peer}")
            .parse::<Multiaddr>().unwrap();
        let address = relay_circuit_address(&relay_base, local_peer);
        assert_eq!(
            address.to_string(),
            format!("{relay_base}/p2p-circuit/p2p/{local_peer}"),
        );
    }

    #[test]
    fn live_seed_offer_is_attached_to_the_current_room_not_its_historical_room() {
        let mut offer = seed_offer("cross-room-seed", &"c".repeat(64));
        offer.origin_room_id = Some("!previous-room:example.org".to_owned());
        let transfer_id = offer.transfer_id.clone();
        let key = offer.key_b64.clone();
        let nonce = offer.nonce_b64.clone();

        let attached = attach_room_seed_offer(offer, "!current-room:example.org")
            .expect("live seed can be attached to the room that advertised it");

        assert_eq!(attached.transfer_id, transfer_id);
        assert_eq!(attached.origin_room_id.as_deref(), Some("!current-room:example.org"));
        assert_eq!(attached.key_b64, key);
        assert_eq!(attached.nonce_b64, nonce);
        assert!(attach_room_seed_offer(
            seed_offer("invalid-room", &"d".repeat(64)),
            " ",
        ).is_err());
    }

    #[tokio::test]
    async fn room_seed_providers_must_be_current_room_members_and_not_blocked() {
        let current_peer = libp2p::PeerId::random();
        let old_room_peer = libp2p::PeerId::random();
        let blocked_peer = libp2p::PeerId::random();
        let room_id = "!current:example.org";
        let directory_path = std::env::temp_dir()
            .join(format!("thematrix-room-seed-auth-{}", uuid::Uuid::new_v4()));
        let mut directory = PeerDirectory::load(&directory_path).await
            .expect("load room seed authorization test directory");
        assert!(directory.set_active_room_id(Some(room_id)));
        for (peer, port) in [(current_peer, 4101), (blocked_peer, 4102)] {
            let address = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{peer}");
            assert!(directory.remember(&address, discovery::ANNOUNCEMENT_TTL_SECS));
            assert!(directory.mark_room_trusted(&peer.to_string()));
            assert!(directory.set_room_authorization(
                &peer.to_string(), room_id, "@member:example.org", unix_time(),
                unix_time().saturating_add(discovery::ANNOUNCEMENT_TTL_SECS), &["kad".to_owned()],
            ));
        }
        assert!(directory.remember_block(&blocked_peer.to_string()));
        let active_room_peers = HashSet::from([current_peer, blocked_peer]);
        let connected = HashSet::from([current_peer.to_string(), blocked_peer.to_string(), old_room_peer.to_string()]);
        let devices = |room: &str, user: &str| connected_room_devices(
            &directory, &active_room_peers, &connected, room, user,
        );
        assert_eq!(devices(room_id, "@member:example.org"), HashSet::from([current_peer]));
        assert!(devices(room_id, "@other:example.org").is_empty());
        assert!(devices("!other:example.org", "@member:example.org").is_empty());
        assert!(connected_room_devices(&directory, &active_room_peers, &HashSet::new(),
            room_id, "@member:example.org").is_empty());
        let requested = vec![
            current_peer.to_string(),
            old_room_peer.to_string(),
            blocked_peer.to_string(),
            "not-a-peer-id".to_owned(),
        ];

        let authorized = authorize_room_seed_providers(
            room_id,
            Some(room_id),
            &requested,
            &active_room_peers,
            &directory,
            false,
        ).expect("one current room seeder should be authorized");
        assert_eq!(authorized, HashSet::from([current_peer]));

        assert!(authorize_room_seed_providers(
            "!previous:example.org",
            Some(room_id),
            &requested,
            &active_room_peers,
            &directory,
            false,
        ).is_err());
        let _ = tokio::fs::remove_dir_all(directory_path).await;
    }

    #[test]
    fn room_seed_inventory_lists_registered_files_after_kademlia_publication() {
        let first = seed_offer("live-unpublished-a", &"a".repeat(64));
        let second = seed_offer("live-unpublished-b", &"b".repeat(64));
        let provided_files = HashMap::from([
            (first.transfer_id.clone(), SharedFile {
                offer: first.clone(),
                path: PathBuf::from("seed-a.snapshot"),
                download_path: None,
            }),
            (second.transfer_id.clone(), SharedFile {
                offer: second.clone(),
                path: PathBuf::from("seed-b.snapshot"),
                download_path: None,
            }),
        ]);

        // Both snapshots are locally servable before Kademlia provider
        // publication completes. Directly connected room peers must see them.
        let offers = live_seed_offers(&provided_files);
        assert_eq!(offers.len(), 2);
        assert_eq!(offers[0].transfer_id, first.transfer_id);
        assert_eq!(offers[1].transfer_id, second.transfer_id);

        // Once a seed is unregistered from the serving map it disappears from
        // the next inventory response.
        let remaining = HashMap::from([(
            first.transfer_id.clone(),
            SharedFile {
                offer: first.clone(),
                path: PathBuf::from("seed-a.snapshot"),
                download_path: None,
            },
        )]);
        let offers = live_seed_offers(&remaining);
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].transfer_id, first.transfer_id);
    }

    #[test]
    fn room_seed_inventory_merges_seeders_and_excludes_non_members() {
        let first_peer = libp2p::PeerId::random();
        let second_peer = libp2p::PeerId::random();
        let outside_peer = libp2p::PeerId::random();
        let mut offer = seed_offer("room-shared-seed", &"a".repeat(64));
        offer.origin_room_id = Some("!historical-room:example.org".to_owned());
        let outside_offer = seed_offer("outside-room-seed", &"b".repeat(64));
        let by_peer = HashMap::from([
            (first_peer, HashMap::from([(offer.transfer_id.clone(), offer.clone())])),
            (second_peer, HashMap::from([(offer.transfer_id.clone(), offer.clone())])),
            (outside_peer, HashMap::from([(outside_offer.transfer_id.clone(), outside_offer)])),
        ]);
        let active_room_peer_ids = HashSet::from([first_peer, second_peer]);
        let (output, snapshot) = watch::channel(Vec::new());

        publish_room_seed_inventory(&output, &by_peer, &active_room_peer_ids);

        let files = snapshot.borrow().clone();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].offer.transfer_id, offer.transfer_id);
        assert_eq!(
            files[0].offer.origin_room_id.as_deref(),
            Some("!historical-room:example.org"),
            "inventory must not discard a live seed just because its offer originated elsewhere",
        );
        let mut expected_providers = vec![first_peer.to_string(), second_peer.to_string()];
        expected_providers.sort();
        assert_eq!(files[0].provider_peer_ids, expected_providers);

        // A room withdrawal removes that peer from the aggregate immediately,
        // while retaining the same file if another active room peer still seeds it.
        let remaining_room_peers = HashSet::from([second_peer]);
        publish_room_seed_inventory(&output, &by_peer, &remaining_room_peers);
        let files = snapshot.borrow().clone();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].provider_peer_ids, vec![second_peer.to_string()]);

        // Once every provider leaves the selected room, its live seed disappears.
        publish_room_seed_inventory(&output, &by_peer, &HashSet::new());
        assert!(snapshot.borrow().is_empty());
    }

    fn seed_offer(transfer_id: &str, digest: &str) -> FileOffer {
        FileOffer {
            protocol_version: 3,
            transfer_id: transfer_id.to_owned(),
            origin_room_id: Some("!seed-room:example.org".to_owned()),
            filename: "seeded.bin".to_owned(),
            total_bytes: 5,
            encrypted_bytes: 21,
            total_chunks: 1,
            sha256: digest.to_owned(),
            key_b64: base64::engine::general_purpose::STANDARD.encode([7_u8; 32]),
            nonce_b64: base64::engine::general_purpose::STANDARD.encode([8_u8; 4]),
            capability_b64: base64::engine::general_purpose::STANDARD.encode([9_u8; 32]),
        }
    }

    #[test]
    fn download_retry_queue_retains_intent_during_command_backpressure() {
        let (command_sender, mut commands) = mpsc::channel(1);
        let (updates, _) = broadcast::channel(1);
        let (provider_peers, _) = watch::channel(HashMap::new());
        let context = RetryProviderContext {
            updates,
            transfer_updates: transfer::TransferUpdateHub::new(1),
            command_sender,
            provider_peers,
            scheduled: std::sync::Mutex::new(HashMap::new()),
            last_failures: std::sync::Mutex::new(VecDeque::new()),
        };
        let offer = seed_offer("target", &"a".repeat(64));
        assert!(context.command_sender.try_send(Command::DownloadOffer {
            offer: offer.clone(), attempt: 0, manual: true, room_hint: None,
        }).is_ok());
        context.schedule_download_retry(offer.clone(), 1, true, 0);
        context.schedule_download_retry(offer, 2, true, 0);
        let now = Instant::now() + LOOKUP_RETRY_DELAY + Duration::from_secs(1);
        context.dispatch_due_download_retries(now);
        assert!(!context.scheduled.lock().unwrap()["target"].dispatched);
        let _ = commands.try_recv().expect("drain occupied command");
        context.dispatch_due_download_retries(now);
        assert!(context.scheduled.lock().unwrap()["target"].dispatched);
        context.dispatch_due_download_retries(now);
        let Ok(Command::DispatchDownloadRetry { transfer_id, due }) = commands.try_recv() else {
            panic!("expected one retry dispatch");
        };
        assert_eq!(transfer_id, "target");
        assert!(commands.try_recv().is_err());
        let retry = context.take_dispatched_retry(&transfer_id, due).expect("owned retry");
        assert_eq!(retry.attempt, 2);
        assert!(retry.manual);
        assert!(context.take_dispatched_retry(&transfer_id, due).is_none());
        assert!(context.scheduled.lock().unwrap().is_empty());

        context.schedule_download_retry(seed_offer("cancelled", &"b".repeat(64)), 1, true, 0);
        context.dispatch_due_download_retries(Instant::now() + LOOKUP_RETRY_DELAY + Duration::from_secs(1));
        let Ok(Command::DispatchDownloadRetry { transfer_id, due }) = commands.try_recv() else {
            panic!("expected cancellable retry dispatch");
        };
        assert!(context.take_download_retry(&transfer_id).is_some());
        assert!(context.take_dispatched_retry(&transfer_id, due).is_none());
    }

    #[test]
    fn exact_inventory_retry_rejects_same_digest_different_transfer_and_manifest() {
        let offer = seed_offer("target", &"a".repeat(64));
        let exact = libp2p::PeerId::random();
        let wrong_id = libp2p::PeerId::random();
        let wrong_manifest = libp2p::PeerId::random();
        let other = seed_offer("other", &offer.sha256);
        let mut mismatch = offer.clone();
        mismatch.total_chunks += 1;
        let inventory = HashMap::from([
            (exact, HashMap::from([(offer.transfer_id.clone(), offer.clone())])),
            (wrong_id, HashMap::from([(other.transfer_id.clone(), other)])),
            (wrong_manifest, HashMap::from([(mismatch.transfer_id.clone(), mismatch)])),
        ]);
        assert_eq!(exact_inventory_providers(&inventory, &offer), HashSet::from([exact]));
    }

    #[test]
    fn provider_lifecycle_retries_and_republishes_on_topology_change() {
        let now = Instant::now();
        let mut state = ProviderPublicationState::new(now);
        assert_eq!(state.phase, ProviderPublicationPhase::Queued);
        state.started(now, 7);
        assert_eq!(state.phase, ProviderPublicationPhase::Publishing);
        state.failed(now + PROVIDER_PUBLICATION_DEADLINE, "timeout".to_owned());
        assert_eq!(state.phase, ProviderPublicationPhase::Backoff);
        assert_eq!(state.retry_at, now + PROVIDER_PUBLICATION_DEADLINE + Duration::from_secs(2));
        assert_eq!(provider_retry_backoff(u8::MAX), Duration::from_secs(8));
        state.started(now + Duration::from_secs(30), 7);
        state.succeeded(now + Duration::from_secs(31));
        assert!(!state.needs_republish(now + Duration::from_secs(32), 8));
        assert!(state.needs_republish(now + Duration::from_secs(61), 8));
        assert!(!state.needs_republish(now + Duration::from_secs(61), 7));
        assert!(state.needs_republish(now + Duration::from_secs(331), 7));
    }

    #[test]
    fn provider_lifecycle_preserves_shared_content_until_final_seed_removal() {
        let a = seed_offer("first", &"a".repeat(64));
        let b = seed_offer("second", &a.sha256);
        let unique = seed_offer("unique", &"b".repeat(64));
        let key = (a.sha256.clone(), a.protocol_version);
        let mut files = HashMap::new();
        for offer in [a, b, unique] {
            files.insert(offer.transfer_id.clone(), SharedFile {
                offer, path: PathBuf::from("test.snapshot"), download_path: None,
            });
        }
        files.remove("first");
        assert!(provider_key_has_local_seed(&files, &key));
        files.remove("second");
        assert!(!provider_key_has_local_seed(&files, &key));
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn provider_lifecycle_standalone_retries_have_a_bounded_budget() {
        let now = Instant::now();
        let mut state = ProviderDiscoveryState::new(seed_offer("retry", &"c".repeat(64)), now);
        state.started(now);
        assert!(state.retry(now + PROVIDER_DISCOVERY_DEADLINE, "empty".to_owned()));
        assert_eq!(state.retry_at, now + PROVIDER_DISCOVERY_DEADLINE + Duration::from_secs(2));
        state.started(state.retry_at);
        assert!(state.retry(now + Duration::from_secs(32), "timeout".to_owned()));
        state.started(state.retry_at);
        assert!(!state.retry(now + Duration::from_secs(52), "empty".to_owned()));
        assert_eq!(state.attempts, PROVIDER_DISCOVERY_MAX_ATTEMPTS);
        assert!(state.started_at.is_none());
    }

    #[tokio::test]
    async fn pending_completed_download_seeds_survive_restart_with_manifest_secrets() {
        let directory = std::env::temp_dir().join(format!("thematrix-pending-seeds-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create seed journal directory");
        let path = directory.join("pending-download-seeds.json");
        let offer = seed_offer("durable-seed-transfer", &"a".repeat(64));
        let mut journal = PendingDownloadSeeds::load(path.clone()).await.expect("load empty journal");
        journal.enqueue(offer.clone()).await.expect("persist pending seed");
        let restored = PendingDownloadSeeds::load(path.clone()).await.expect("reload pending seed");
        assert_eq!(restored.entries.get(&offer.transfer_id), Some(&offer));
        assert!(restored.queue.contains(&offer.transfer_id));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("inspect seed journal").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "manifest keys and capabilities must be owner-only");
        }
        tokio::fs::remove_dir_all(directory).await.expect("remove seed journal directory");
    }

    #[tokio::test]
    async fn pending_completed_download_seeds_reject_conflicts_and_enforce_capacity() {
        let directory = std::env::temp_dir().join(format!("thematrix-pending-seeds-bounds-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create seed journal directory");
        let path = directory.join("pending-download-seeds.json");
        let offer = seed_offer("same-transfer", &"a".repeat(64));
        let conflicting = seed_offer("same-transfer", &"b".repeat(64));
        let mut journal = PendingDownloadSeeds::load(path.clone()).await.expect("load empty journal");
        journal.enqueue(offer.clone()).await.expect("persist first manifest");
        assert!(journal.enqueue(conflicting).await.is_err());
        assert_eq!(journal.entries.get("same-transfer"), Some(&offer));
        let mut full = PendingDownloadSeeds::empty(path.clone());
        for index in 0..MAX_PENDING_DOWNLOAD_SEEDS {
            let id = format!("capacity-{index}");
            full.entries.insert(id.clone(), seed_offer(&id, &"c".repeat(64)));
            full.queue.push_back(id);
        }
        assert!(full.enqueue(seed_offer("capacity-overflow", &"d".repeat(64))).await.is_err());
        assert_eq!(full.entries.len(), MAX_PENDING_DOWNLOAD_SEEDS);
        tokio::fs::remove_dir_all(directory).await.expect("remove seed journal directory");
    }

    fn v2_offer(transfer_id: &str, encrypted_bytes: u64) -> FileOffer {
        FileOffer {
            protocol_version: 2,
            transfer_id: transfer_id.to_owned(),
            origin_room_id: None,
            filename: format!("{transfer_id}.bin"),
            total_bytes: encrypted_bytes.saturating_sub(16),
            encrypted_bytes,
            total_chunks: 1,
            sha256: "0".repeat(64),
            key_b64: String::new(),
            nonce_b64: String::new(),
            capability_b64: String::new(),
        }
    }

    #[test]
    fn progress_throttle_is_scoped_to_one_provider_attempt() {
        let now = Instant::now();
        let mut provider = ProviderThroughput::default();
        assert!(provider.progress_due(now));
        assert!(!provider.progress_due(now));
        assert!(provider.progress_due(now + RECIPIENT_PROGRESS_INTERVAL));
        assert!(ProviderThroughput::default().progress_due(now));
    }

    #[test]
    fn queued_download_offers_are_bounded_deduplicated_and_manual_retry_wins() {
        let mut queue = VecDeque::new();
        assert!(queue_download_offer(&mut queue, v2_offer("queued-first", 32), 4, false, None));
        assert!(queue_download_offer(&mut queue, v2_offer("queued-first", 32), 1, true,
            Some(("room".to_owned(), HashSet::from([libp2p::PeerId::random()])))));
        assert_eq!(queue[0].3.as_ref().unwrap().1.len(), 1);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.front().map(|(_, attempt, manual, _)| (*attempt, *manual)), Some((1, true)));

        for index in 0..(MAX_QUEUED_P2P_DOWNLOADS - 1) {
            assert!(queue_download_offer(
                &mut queue,
                v2_offer(&format!("queued-{index}"), 32),
                0,
                false,
                None,
            ));
        }
        assert_eq!(queue.len(), MAX_QUEUED_P2P_DOWNLOADS);
        assert!(!queue_download_offer(
            &mut queue,
            v2_offer("queue-overflow", 32),
            0,
            false,
            None,
        ));
        assert_eq!(queue.len(), MAX_QUEUED_P2P_DOWNLOADS);
    }

    #[test]
    fn automatic_p2p_replay_waits_for_pending_matrix_fallback_but_manual_retry_overrides() {
        let pending = HashMap::from([(
            "pending-transfer".to_owned(),
            PendingMatrixFallback {
                transfer_id: "pending-transfer".to_owned(),
                filename: "pending.bin".to_owned(),
                total_bytes: 42,
                sha256: "a".repeat(64),
                origin_room_id: Some("!room-a:example.org".to_owned()),
            },
        )]);
        assert!(should_defer_to_matrix_fallback("pending-transfer", &pending, false));
        assert!(!should_defer_to_matrix_fallback("pending-transfer", &pending, true));
        assert!(!should_defer_to_matrix_fallback("other-transfer", &pending, false));
    }

    #[test]
    fn only_terminal_incoming_matrix_transfers_resolve_fallback_requests() {
        let mut update = transfer::TransferProgress {
            transfer_id: "fallback-transfer".to_owned(),
            origin_room_id: None,
            filename: "fallback.bin".to_owned(),
            direction: transfer::TransferDirection::Incoming,
            phase: transfer::TransferPhase::Transferring,
            completed_bytes: 10,
            total_bytes: 20,
            provider_count: None,
            sha256: None,
        };
        assert!(!is_terminal_matrix_receive(&update));
        update.phase = transfer::TransferPhase::Complete;
        assert!(is_terminal_matrix_receive(&update));
        update.direction = transfer::TransferDirection::Outgoing;
        assert!(!is_terminal_matrix_receive(&update));
        update.direction = transfer::TransferDirection::Incoming;
        update.phase = transfer::TransferPhase::Failed;
        assert!(is_terminal_matrix_receive(&update));
    }

    #[test]
    fn fallback_filename_recovery_matches_only_installer_name_variants() {
        let expected = PendingMatrixFallback {
            transfer_id: "fallback-transfer".to_owned(),
            filename: "archive.tar.gz".to_owned(),
            total_bytes: 20,
            sha256: "0123456789abcdef".repeat(4),
            origin_room_id: Some("!room-a:example.org".to_owned()),
        };
        assert!(installed_fallback_filename_matches("archive.tar.gz", &expected));
        assert!(installed_fallback_filename_matches("archive.tar-0123456789ab.gz", &expected));
        assert!(installed_fallback_filename_matches(
            "archive.tar-0123456789ab-550e8400-e29b-41d4-a716-446655440000.gz",
            &expected,
        ));
        assert!(!installed_fallback_filename_matches(
            "archive.tar-0123456789ab-not-a-uuid.gz", &expected,
        ));
        assert!(!installed_fallback_filename_matches(
            "archive.tar-ffffffffffff.gz", &expected,
        ));
        assert!(!installed_fallback_filename_matches("unrelated.bin", &expected));
    }

    #[tokio::test]
    async fn startup_reconciles_an_installed_fallback_after_a_crash_before_receipt_save() {
        use sha2::Digest as _;

        let directory = std::env::temp_dir()
            .join(format!("thematrix-fallback-recovery-{}", uuid::Uuid::new_v4()));
        let downloads = directory.join("Downloads");
        tokio::fs::create_dir_all(&downloads).await.expect("create test Downloads");
        let bytes = b"verified fallback bytes";
        let digest = hex::encode(sha2::Sha256::digest(bytes));
        let expected = PendingMatrixFallback {
            transfer_id: uuid::Uuid::new_v4().to_string(),
            filename: "archive.bin".to_owned(),
            total_bytes: bytes.len() as u64,
            sha256: digest.clone(),
            origin_room_id: Some("!room-a:example.org".to_owned()),
        };
        // The installer uses the first 12 digest characters in collision-safe names.
        let digest_suffix = &digest[..12];
        let installed_name = format!("archive-{digest_suffix}-550e8400-e29b-41d4-a716-446655440000.bin");
        tokio::fs::write(downloads.join(&installed_name), bytes)
            .await.expect("write already-installed fallback");

        let completed_path = directory.join("completed-p2p-transfers.json");
        let pending_path = directory.join("pending-matrix-fallbacks.json");
        let mut completed = CompletedTransferJournal::default();
        let mut pending = HashMap::from([(expected.transfer_id.clone(), expected.clone())]);
        // Simulate the durable pending state loaded by the next process after a crash.
        save_pending_matrix_fallback_ids(&pending_path, &pending)
            .await.expect("persist pending fallback before simulated restart");

        let recovered = recover_installed_matrix_fallbacks(
            &downloads, &completed_path, &pending_path, &mut completed, &mut pending,
        ).await.expect("reconcile installed fallback");

        assert_eq!(recovered, vec![expected.transfer_id.clone()]);
        assert!(completed.contains(&expected.transfer_id));
        assert!(pending.contains_key(&expected.transfer_id), "the ACK outbox must survive file recovery");
        let reloaded_completed = load_completed_transfer_ids(&completed_path)
            .await.expect("reload completed receipt");
        let reloaded_pending = load_pending_matrix_fallback_ids(&pending_path)
            .await.expect("reload pending journal");
        assert!(reloaded_completed.contains(&expected.transfer_id));
        assert!(reloaded_pending.contains_key(&expected.transfer_id), "restart must still be able to send the completion acknowledgement");

        tokio::fs::remove_dir_all(directory).await.expect("remove recovery test directory");
    }

    #[tokio::test]
    async fn startup_reconciliation_rejects_same_name_and_size_with_wrong_digest() {
        use sha2::Digest as _;

        let directory = std::env::temp_dir()
            .join(format!("thematrix-fallback-recovery-mismatch-{}", uuid::Uuid::new_v4()));
        let downloads = directory.join("Downloads");
        tokio::fs::create_dir_all(&downloads).await.expect("create test Downloads");
        let expected_bytes = b"expected-payload";
        let wrong_bytes = b"XXXXXXXXXXXXXXXX";
        assert_eq!(expected_bytes.len(), wrong_bytes.len());
        let digest = hex::encode(sha2::Sha256::digest(expected_bytes));
        let expected = PendingMatrixFallback {
            transfer_id: uuid::Uuid::new_v4().to_string(),
            filename: "archive.bin".to_owned(),
            total_bytes: expected_bytes.len() as u64,
            sha256: digest,
            origin_room_id: Some("!room-a:example.org".to_owned()),
        };
        tokio::fs::write(downloads.join("archive.bin"), wrong_bytes)
            .await.expect("write mismatched file");

        let completed_path = directory.join("completed-p2p-transfers.json");
        let pending_path = directory.join("pending-matrix-fallbacks.json");
        let mut completed = CompletedTransferJournal::default();
        let mut pending = HashMap::from([(expected.transfer_id.clone(), expected.clone())]);
        let recovered = recover_installed_matrix_fallbacks(
            &downloads, &completed_path, &pending_path, &mut completed, &mut pending,
        ).await.expect("reconcile mismatched fallback");

        assert!(recovered.is_empty());
        assert!(!completed.contains(&expected.transfer_id));
        assert!(pending.contains_key(&expected.transfer_id));
        tokio::fs::remove_dir_all(directory).await.expect("remove mismatch test directory");
    }

    #[test]
    fn fallback_acknowledgements_are_scoped_to_transfer_recipient_and_room() {
        let mut journal = FallbackAcknowledgementJournal::default();
        let transfer_id = uuid::Uuid::new_v4().to_string();

        assert!(journal.insert(
            transfer_id.clone(),
            "@alice:example.org".to_owned(),
            "!room-a:example.org".to_owned(),
        ));
        assert!(journal.contains(&transfer_id, "@alice:example.org", "!room-a:example.org"));
        assert!(!journal.contains(&transfer_id, "@bob:example.org", "!room-a:example.org"));
        assert!(!journal.contains(&transfer_id, "@alice:example.org", "!room-b:example.org"));
        assert!(!journal.insert(
            transfer_id.clone(),
            "@alice:example.org".to_owned(),
            "!room-a:example.org".to_owned(),
        ));

        assert!(journal.insert(
            transfer_id.clone(),
            "@alice:example.org".to_owned(),
            "!room-b:example.org".to_owned(),
        ));
        assert!(journal.contains(&transfer_id, "@alice:example.org", "!room-b:example.org"));
    }

    #[tokio::test]
    async fn legacy_unscoped_fallback_acknowledgements_do_not_suppress_any_room() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-legacy-fallback-acks-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create test directory");
        let path = directory.join("completed-matrix-fallback-acks.json");
        let transfer_id = uuid::Uuid::new_v4().to_string();

        // Prior preview records contained only transfer ID and recipient. They
        // cannot safely suppress a fallback send in a room whose identity is unknown.
        tokio::fs::write(
            &path,
            serde_json::to_vec(&vec![(transfer_id.clone(), "@alice:example.org".to_owned())])
                .expect("serialize legacy acknowledgements"),
        ).await.expect("write legacy acknowledgement journal");
        let loaded = load_fallback_acknowledgements(&path)
            .await.expect("load legacy acknowledgement journal");
        assert!(!loaded.contains(&transfer_id, "@alice:example.org", "!room-a:example.org"));
        assert!(!loaded.contains(&transfer_id, "@alice:example.org", "!room-b:example.org"));

        let mut scoped = FallbackAcknowledgementJournal::default();
        scoped.insert(
            transfer_id.clone(),
            "@alice:example.org".to_owned(),
            "!room-a:example.org".to_owned(),
        );
        save_fallback_acknowledgements(&path, &scoped)
            .await.expect("save room-scoped acknowledgement");
        let reloaded = load_fallback_acknowledgements(&path)
            .await.expect("reload room-scoped acknowledgement");
        assert!(reloaded.contains(&transfer_id, "@alice:example.org", "!room-a:example.org"));
        assert!(!reloaded.contains(&transfer_id, "@alice:example.org", "!room-b:example.org"));

        tokio::fs::remove_dir_all(directory).await.expect("remove test directory");
    }

    #[test]
    fn fallback_acknowledgement_journal_is_bounded() {
        let mut journal = FallbackAcknowledgementJournal::default();
        for index in 0..=MAX_FALLBACK_ACKNOWLEDGEMENTS {
            journal.insert(
                uuid::Uuid::new_v4().to_string(),
                format!("@user-{index}:example.org"),
                format!("!room-{index}:example.org"),
            );
        }

        assert_eq!(journal.keys.len(), MAX_FALLBACK_ACKNOWLEDGEMENTS);
        assert_eq!(journal.insertion_order.len(), MAX_FALLBACK_ACKNOWLEDGEMENTS);
    }

    #[test]
    fn fallback_acknowledgement_requires_a_send_attempt_for_that_recipient_and_room() {
        let mut journal = FallbackSendAttemptJournal::default();
        let key = (
            uuid::Uuid::new_v4().to_string(),
            "@alice:example.org".to_owned(),
            "!room-a:example.org".to_owned(),
        );
        let other_room = (key.0.clone(), key.1.clone(), "!room-b:example.org".to_owned());
        let other_recipient = (key.0.clone(), "@bob:example.org".to_owned(), key.2.clone());

        assert!(!journal.contains_attempt_for(&key));
        assert!(!journal.contains_attempt_for(&other_room));
        assert!(!journal.contains_attempt_for(&other_recipient));
        journal.record_attempt(key.clone());
        assert!(journal.contains_attempt_for(&key));
        assert!(!journal.contains_attempt_for(&other_room));
        assert!(!journal.contains_attempt_for(&other_recipient));
    }

    #[test]
    fn fallback_send_attempts_stop_at_the_durable_retry_budget() {
        let mut journal = FallbackSendAttemptJournal::default();
        let key = (
            uuid::Uuid::new_v4().to_string(),
            "@alice:example.org".to_owned(),
            "!room:example.org".to_owned(),
        );

        assert_eq!(journal.attempts_for(&key), 0);
        assert_eq!(journal.record_attempt(key.clone()), 1);
        assert_eq!(journal.record_attempt(key.clone()), 2);
        assert_eq!(journal.record_attempt(key.clone()), MAX_FALLBACK_SEND_ATTEMPTS);
        assert_eq!(journal.attempts_for(&key), MAX_FALLBACK_SEND_ATTEMPTS);

        // A caller must check the limit before starting another send; recording
        // again remains capped rather than wrapping or growing the count.
        assert_eq!(journal.record_attempt(key.clone()), MAX_FALLBACK_SEND_ATTEMPTS);
        assert_eq!(journal.attempts_for(&key), MAX_FALLBACK_SEND_ATTEMPTS);
        assert!(journal.remove(&key));
        assert_eq!(journal.attempts_for(&key), 0);
    }

    #[tokio::test]
    async fn fallback_send_attempt_budget_survives_restart() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-fallback-attempts-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create test directory");
        let path = directory.join("matrix-fallback-send-attempts.json");
        let key = (
            uuid::Uuid::new_v4().to_string(),
            "@alice:example.org".to_owned(),
            "!room:example.org".to_owned(),
        );
        let mut journal = FallbackSendAttemptJournal::default();
        journal.record_attempt(key.clone());
        journal.record_attempt(key.clone());

        save_fallback_send_attempts(&path, &journal).await.expect("persist attempt journal");
        let restored = load_fallback_send_attempts(&path).await.expect("restore attempt journal");
        assert_eq!(restored.attempts_for(&key), 2);

        restored_not_mutated(&restored, &key);
        tokio::fs::remove_dir_all(directory).await.expect("remove test directory");
    }

    fn restored_not_mutated(journal: &FallbackSendAttemptJournal, key: &(String, String, String)) {
        assert_eq!(journal.attempts_for(key), 2);
    }

    #[test]
    fn fallback_sender_cooldown_prevents_duplicate_sends_until_retry_window() {
        let now = Instant::now();
        let key = (
            "transfer-id".to_owned(),
            "@peer:example.org".to_owned(),
            "!room:example.org".to_owned(),
        );
        let mut last_sent = HashMap::new();

        assert!(!fallback_send_recently_started(&last_sent, &key, now));
        remember_fallback_send(&mut last_sent, key.clone(), now);
        assert!(fallback_send_recently_started(&last_sent, &key, now));
        assert!(fallback_send_recently_started(
            &last_sent,
            &key,
            now + FALLBACK_SEND_COOLDOWN - Duration::from_millis(1),
        ));
        assert!(!fallback_send_recently_started(
            &last_sent,
            &key,
            now + FALLBACK_SEND_COOLDOWN,
        ));
    }

    #[test]
    fn fallback_completion_requires_the_original_digest_size_and_filename() {
        let expected = PendingMatrixFallback {
            transfer_id: "fallback-transfer".to_owned(),
            filename: "archive.bin".to_owned(),
            total_bytes: 20,
            sha256: "a".repeat(64),
            origin_room_id: Some("!room-a:example.org".to_owned()),
        };
        let mut update = transfer::TransferProgress {
            transfer_id: expected.transfer_id.clone(),
            origin_room_id: Some("!room-a:example.org".to_owned()),
            filename: expected.filename.clone(),
            direction: transfer::TransferDirection::Incoming,
            phase: transfer::TransferPhase::Complete,
            completed_bytes: expected.total_bytes,
            total_bytes: expected.total_bytes,
            provider_count: None,
            sha256: Some(expected.sha256.clone()),
        };
        assert!(fallback_update_matches(&expected, &update));

        update.sha256 = Some("b".repeat(64));
        assert!(!fallback_update_matches(&expected, &update));
        update.sha256 = Some(expected.sha256.clone());
        update.total_bytes += 1;
        assert!(!fallback_update_matches(&expected, &update));
        update.total_bytes = expected.total_bytes;
        update.filename = "different.bin".to_owned();
        assert!(!fallback_update_matches(&expected, &update));
        update.filename = expected.filename.clone();
        update.direction = transfer::TransferDirection::Outgoing;
        assert!(!fallback_update_matches(&expected, &update));
        update.direction = transfer::TransferDirection::Incoming;
        update.sha256 = None;
        assert!(!fallback_update_matches(&expected, &update));
        update.sha256 = Some(expected.sha256.clone());
        update.origin_room_id = Some("!room-b:example.org".to_owned());
        assert!(!fallback_update_matches(&expected, &update));
    }

    #[tokio::test]
    async fn pending_matrix_fallback_journal_round_trips_expected_file_metadata() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-fallback-journal-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create test directory");
        let path = directory.join("pending-matrix-fallbacks.json");
        let first = uuid::Uuid::new_v4().to_string();
        let second = uuid::Uuid::new_v4().to_string();
        let first_entry = PendingMatrixFallback {
            transfer_id: first.clone(),
            filename: "first.bin".to_owned(),
            total_bytes: 100,
            sha256: "a".repeat(64),
            origin_room_id: Some("!room-a:example.org".to_owned()),
        };
        let second_entry = PendingMatrixFallback {
            transfer_id: second.clone(),
            filename: "second.bin".to_owned(),
            total_bytes: 200,
            sha256: "b".repeat(64),
            origin_room_id: Some("!room-b:example.org".to_owned()),
        };
        let entries = HashMap::from([
            (first.clone(), first_entry.clone()),
            (second.clone(), second_entry.clone()),
        ]);

        save_pending_matrix_fallback_ids(&path, &entries).await.expect("save pending metadata");
        let loaded = load_pending_matrix_fallback_ids(&path).await.expect("load pending metadata");
        assert_eq!(loaded, entries);

        // Older preview builds stored bare IDs; those are deliberately ignored
        // because they cannot prove that the received file matches the P2P offer.
        tokio::fs::write(&path, serde_json::to_vec(&vec![
            first.clone(),
            "not-a-transfer-id".to_owned(),
            second.clone(),
        ]).expect("serialize legacy test journal")).await.expect("write legacy journal");
        let loaded = load_pending_matrix_fallback_ids(&path).await.expect("load legacy journal");
        assert!(loaded.is_empty());

        tokio::fs::remove_dir_all(directory).await.expect("remove test directory");
    }

    #[test]
    fn completed_transfer_journal_retains_only_the_newest_receipts() {
        let mut journal = CompletedTransferJournal::default();
        for index in 0..(MAX_COMPLETED_TRANSFER_IDS + 2) {
            journal.insert(format!("transfer-{index}"));
        }

        assert_eq!(journal.ids.len(), MAX_COMPLETED_TRANSFER_IDS);
        assert_eq!(journal.insertion_order.len(), MAX_COMPLETED_TRANSFER_IDS);
        assert!(!journal.contains("transfer-0"));
        assert!(!journal.contains("transfer-1"));
        assert!(journal.contains(&format!("transfer-{MAX_COMPLETED_TRANSFER_IDS}")));
        assert!(journal.contains(&format!("transfer-{}", MAX_COMPLETED_TRANSFER_IDS + 1)));
    }

    #[test]
    fn removing_completed_transfer_keeps_journal_indexes_in_sync() {
        let mut journal = CompletedTransferJournal::default();
        journal.insert("first".to_owned());
        journal.insert("second".to_owned());
        journal.insert("third".to_owned());

        assert!(journal.remove("second"));
        assert!(!journal.remove("missing"));
        assert!(!journal.contains("second"));
        assert_eq!(
            journal.insertion_order,
            VecDeque::from(["first".to_owned(), "third".to_owned()])
        );
        assert_eq!(
            journal.ids,
            HashSet::from(["first".to_owned(), "third".to_owned()])
        );
    }

    #[test]
    fn legacy_v2_memory_reservations_are_aggregate_and_deduplicated() {
        let downloads = HashMap::new();
        let pending_queries = HashMap::new();
        let first = v2_offer("v2-a", 300 * 1024 * 1024);
        let second = v2_offer("v2-b", 250 * 1024 * 1024);
        let pending_room_offers = vec![
            (first.clone(), 0, false),
            (first, 0, false),
            (second, 0, false),
        ];

        assert_eq!(
            active_v2_buffer_bytes(&downloads, &pending_queries, &pending_room_offers),
            550 * 1024 * 1024,
        );
        assert!(
            active_v2_buffer_bytes(&downloads, &pending_queries, &pending_room_offers)
                > transfer::MAX_P2P_V2_BUFFER_BYTES
        );
    }

    #[test]
    fn connection_closed_uses_event_remaining_count_for_peer_state() {
        assert!(peer_has_remaining_connections(1));
        assert!(peer_has_remaining_connections(2));
        assert!(!peer_has_remaining_connections(0));
    }

    #[test]
    fn network_watch_snapshot_is_cleared_when_the_worker_stops() {
        let (network_tx, network_rx) = watch::channel(true);
        let (peer_ids_tx, peer_ids_rx) = watch::channel(HashSet::from(["peer-a".to_owned()]));
        let (details_tx, details_rx) =
            watch::channel(HashMap::from([("peer-a".to_owned(), (true, 42))]));
        let (health_tx, health_rx) = watch::channel(HashMap::from([(
            "peer-a".to_owned(),
            PeerHealth {
                status: PeerHealthStatus::Healthy,
                last_rtt_ms: Some(18),
                consecutive_failures: 0,
            },
        )]));
        let (address_tx, address_rx) =
            watch::channel(Some("/ip4/192.0.2.1/tcp/4001".to_owned()));

        clear_network_watch_state(&network_tx, &peer_ids_tx, &details_tx, &health_tx, &address_tx);

        assert!(!*network_rx.borrow());
        assert!(peer_ids_rx.borrow().is_empty());
        assert!(details_rx.borrow().is_empty());
        assert!(health_rx.borrow().is_empty());
        assert!(address_rx.borrow().is_none());
    }

    #[test]
    fn network_route_selection_prefers_direct_connections_and_reselects_after_close() {
        let relay_route = (true, 18);
        let direct_route = (false, 64);
        let second_direct_route = (false, 91);

        assert_eq!(
            preferred_connection_details([relay_route, direct_route, second_direct_route].into_iter()),
            Some(direct_route)
        );
        assert_eq!(
            preferred_connection_details([relay_route, second_direct_route].into_iter()),
            Some(second_direct_route)
        );
        assert_eq!(
            preferred_connection_details([relay_route].into_iter()),
            Some(relay_route)
        );
        assert_eq!(preferred_connection_details(std::iter::empty()), None);
    }

    #[tokio::test]
    async fn connected_peer_snapshot_reconciles_only_live_authorized_overlay_peers() {
        let directory_path = std::env::temp_dir()
            .join(format!("thematrix-connection-snapshot-{}", uuid::Uuid::new_v4()));
        let mut directory = PeerDirectory::load(&directory_path)
            .await.expect("load connection snapshot peer directory");
        let room_peer = libp2p::identity::Keypair::generate_ed25519()
            .public().to_peer_id();
        let trusted_peer = libp2p::identity::Keypair::generate_ed25519()
            .public().to_peer_id();
        let unknown_peer = libp2p::identity::Keypair::generate_ed25519()
            .public().to_peer_id();
        let blocked_peer = libp2p::identity::Keypair::generate_ed25519()
            .public().to_peer_id();

        for (peer_id, port) in [
            (&room_peer, 4101),
            (&trusted_peer, 4102),
            (&unknown_peer, 4103),
            (&blocked_peer, 4104),
        ] {
            let address = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{peer_id}");
            assert!(directory.remember(&address, discovery::ANNOUNCEMENT_TTL_SECS));
        }
        let room_id = "!snapshot:example.org";
        assert!(directory.set_active_room_id(Some(room_id)));
        assert!(directory.mark_room_trusted(&room_peer.to_string()));
        assert!(directory.set_room_authorization(
            &room_peer.to_string(), room_id, "@room:example.org", unix_time(),
            unix_time().saturating_add(discovery::ANNOUNCEMENT_TTL_SECS), &["kad".to_owned()],
        ));
        assert!(directory.mark_explicit_bootstrap(&trusted_peer.to_string()));
        assert!(directory.remember_block(&blocked_peer.to_string()));

        let active_room = HashSet::from([room_peer, blocked_peer]);
        let live = vec![room_peer, trusted_peer, unknown_peer, blocked_peer];
        let matrix_snapshot = connected_peer_snapshot(
            live.clone(),
            true,
            &active_room,
            &directory,
        );
        assert_eq!(
            matrix_snapshot,
            HashSet::from([room_peer.to_string(), trusted_peer.to_string()]),
        );

        // Offline mode exposes only room-scoped signed leases or explicit
        // bootstrap trust. An arbitrary cached address is not membership proof.
        let offline_snapshot = connected_peer_snapshot(
            live,
            false,
            &active_room,
            &directory,
        );
        assert_eq!(
            offline_snapshot,
            HashSet::from([room_peer.to_string(), trusted_peer.to_string()]),
        );
        let _ = tokio::fs::remove_dir_all(directory_path).await;
    }

    #[test]
    fn peer_health_success_resets_prior_failures() {
        let mut health = PeerHealth { status: PeerHealthStatus::Degraded, last_rtt_ms: Some(99), consecutive_failures: 1 };
        record_ping_success(&mut health, Duration::from_millis(37));
        assert_eq!(health.status, PeerHealthStatus::Healthy);
        assert_eq!(health.last_rtt_ms, Some(37));
        assert_eq!(health.consecutive_failures, 0);
    }

    #[test]
    fn health_check_requires_multiple_reported_failures_before_reaching_close_threshold() {
        let mut failures = 0;
        assert!(!next_ping_failure_count(&mut failures));
        assert_eq!(failures, 1);
        assert!(next_ping_failure_count(&mut failures));
        assert_eq!(failures, MAX_REPORTED_PING_FAILURES);
        assert!(!next_ping_failure_count(&mut failures));
        assert_eq!(failures, MAX_REPORTED_PING_FAILURES + 1);
    }

    #[test]
    fn ping_failures_do_not_retire_current_room_peer_connections() {
        assert!(
            !should_close_peer_connection_after_ping_failures(true, true),
            "an authorized room route must survive ping-only failures"
        );
        assert!(
            should_close_peer_connection_after_ping_failures(true, false),
            "the existing ping close threshold still applies to non-room peers"
        );
        assert!(
            !should_close_peer_connection_after_ping_failures(false, false),
            "a peer below the close threshold must remain connected"
        );
    }

    #[test]
    fn unsupported_ping_does_not_downgrade_an_already_healthy_peer() {
        let mut health = PeerHealth::default();
        record_ping_unsupported(&mut health);
        assert_eq!(health.status, PeerHealthStatus::Unsupported);
        record_ping_success(&mut health, Duration::from_millis(19));
        record_ping_unsupported(&mut health);
        assert_eq!(health.status, PeerHealthStatus::Healthy);
    }

    #[tokio::test]
    async fn automatically_room_trusted_peers_do_not_bypass_current_room_membership() {
        let directory_path = std::env::temp_dir()
            .join(format!("thematrix-room-scoped-trust-{}", uuid::Uuid::new_v4()));
        let mut directory = PeerDirectory::load(&directory_path)
            .await.expect("load room-scoped trust directory");
        let peer_id = libp2p::identity::Keypair::generate_ed25519()
            .public().to_peer_id();
        let address = format!("/ip4/203.0.113.21/tcp/4001/p2p/{peer_id}");
        assert!(directory.replace_addresses(
            &peer_id.to_string(),
            std::slice::from_ref(&address),
            discovery::ANNOUNCEMENT_TTL_SECS,
        ));
        let room_id = "!lease:example.org";
        assert!(directory.mark_room_trusted(&peer_id.to_string()));
        assert!(directory.set_room_authorization(
            &peer_id.to_string(), room_id, "@peer:example.org", unix_time(),
            unix_time().saturating_add(discovery::ANNOUNCEMENT_TTL_SECS), &["kad".to_owned(), "file-transfer".to_owned()],
        ));
        assert!(directory.is_room_trusted(&peer_id.to_string()));
        assert!(!directory.is_trusted(&peer_id.to_string()));

        let no_active_room_peers = HashSet::new();
        assert!(!peer_is_allowed_in_active_overlay(
            &peer_id, true, &no_active_room_peers, &directory,
        ));

        assert!(directory.set_active_room_id(Some(room_id)));
        let active_room = HashSet::from([peer_id]);
        assert!(peer_is_allowed_in_active_overlay(
            &peer_id, true, &active_room, &directory,
        ));
        assert!(peer_is_allowed_in_active_overlay(
            &peer_id, false, &active_room, &directory,
        ), "offline mode uses the previously verified cached membership after the announcement lease expires");

        assert!(directory.withdraw(&peer_id.to_string()));
        assert!(!peer_is_allowed_in_active_overlay(
            &peer_id, true, &HashSet::new(), &directory,
        ));
        let _ = tokio::fs::remove_dir_all(directory_path).await;
    }

    #[tokio::test]
    async fn matrix_room_membership_is_the_provider_allow_list_unless_locally_trusted() {
        let directory_path = std::env::temp_dir()
            .join(format!("thematrix-room-allowlist-{}", uuid::Uuid::new_v4()));
        let mut directory = PeerDirectory::load(&directory_path).await.expect("load test directory");
        let peer_id = libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let address = format!("/ip4/203.0.113.20/tcp/4001/p2p/{peer_id}");
        assert!(directory.remember(&address, discovery::ANNOUNCEMENT_TTL_SECS));

        let active_room = HashSet::new();
        assert!(!peer_is_allowed_in_active_overlay(
            &peer_id, false, &active_room, &directory,
        ), "an unscoped cached address is not offline room authorization");
        assert!(!peer_is_allowed_in_active_overlay(
            &peer_id, true, &active_room, &directory,
        ));

        let room_id = "!allowlist:example.org";
        assert!(directory.mark_room_trusted(&peer_id.to_string()));
        assert!(directory.set_room_authorization(
            &peer_id.to_string(), room_id, "@peer:example.org", unix_time(),
            unix_time().saturating_add(discovery::ANNOUNCEMENT_TTL_SECS), &["kad".to_owned()],
        ));
        assert!(directory.set_active_room_id(Some(room_id)));
        let room_peers = HashSet::from([peer_id]);
        assert!(peer_is_allowed_in_active_overlay(
            &peer_id, true, &room_peers, &directory,
        ));
        assert!(peer_is_allowed_in_active_overlay(
            &peer_id, false, &room_peers, &directory,
        ));

        assert!(directory.set_trust(
            &peer_id.to_string(),
            crate::peer_manager::TrustLevel::Blocked,
        ));
        assert!(!peer_is_allowed_in_active_overlay(
            &peer_id, true, &room_peers, &directory,
        ));
        assert!(directory.set_trust(
            &peer_id.to_string(),
            crate::peer_manager::TrustLevel::Trusted,
        ));
        assert!(peer_is_allowed_in_active_overlay(
            &peer_id, true, &active_room, &directory,
        ));
        let _ = tokio::fs::remove_dir_all(directory_path).await;
    }

    #[test]
    fn blocked_live_room_announcement_is_remembered_without_admitting_a_route() {
        let peer_id = libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let announcement = discovery::VerifiedAnnouncement {
            matrix_user_id: "@peer:example.org".to_owned(),
            peer_id: peer_id.to_string(),
            kind: discovery::AnnouncementKind::Announce,
            addresses: vec![format!("/ip4/203.0.113.30/tcp/4001/p2p/{peer_id}")],
            capabilities: vec!["kad".to_owned()],
            issued_at: 1,
            expires_at: u64::MAX,
            relay_load: None,
            signed_announcement: String::new(),
        };
        let mut owners = HashMap::new();
        let mut announcements = HashMap::new();
        let active_room_peer_ids = HashSet::<libp2p::PeerId>::new();

        remember_active_room_announcement(
            peer_id,
            &announcement,
            &mut owners,
            &mut announcements,
        );

        assert_eq!(owners.get(&peer_id), Some(&announcement.matrix_user_id));
        assert_eq!(announcements.get(&peer_id), Some(&announcement));
        assert!(!active_room_peer_ids.contains(&peer_id));
    }

    #[test]
    fn startup_admission_uses_room_or_offline_cache_policy() {
        // Matrix mode starts with only operator-added bootstraps. Room members
        // are allow-listed after the fresh selected-room membership snapshot.
        assert!(should_admit_cached_peer_at_startup(true, false, true, false, false, false));
        assert!(!should_admit_cached_peer_at_startup(true, false, false, true, false, false));
        assert!(!should_admit_cached_peer_at_startup(true, false, false, false, false, false));
        assert!(!should_admit_cached_peer_at_startup(true, false, false, false, false, true));

        // Offline relay serving admits manual bootstraps and peers whose last
        // signed room authorization lease is still current. The worker applies
        // this lease check even when the relay member gate is disabled.
        assert!(should_admit_cached_peer_at_startup(false, true, true, false, false, false));
        assert!(should_admit_cached_peer_at_startup(false, true, false, true, false, false));
        assert!(!should_admit_cached_peer_at_startup(false, true, false, false, false, false));
        assert!(!should_admit_cached_peer_at_startup(false, true, false, true, false, true));
        assert!(!should_admit_cached_peer_at_startup(false, true, true, true, true, false));

        // Ordinary offline mode may use unexpired cached peers, but never blocks.
        assert!(should_admit_cached_peer_at_startup(false, false, false, false, false, false));
        assert!(should_admit_cached_peer_at_startup(false, false, false, true, false, false));
        assert!(!should_admit_cached_peer_at_startup(false, false, false, false, false, true));
    }

    #[test]
    fn file_request_budgets_bound_concurrent_streams_without_capping_seeders() {
        assert!(file_request_budget_available(0, 0));
        assert!(file_request_budget_available(MAX_WORKER_IN_FLIGHT_REQUESTS - 1, MAX_TRANSFER_IN_FLIGHT_REQUESTS - 1));
        assert!(!file_request_budget_available(MAX_WORKER_IN_FLIGHT_REQUESTS, 0));
        assert!(!file_request_budget_available(0, MAX_TRANSFER_IN_FLIGHT_REQUESTS));
    }

    #[tokio::test]
    async fn file_request_retirement_aborts_negotiated_stream_future() {
        let control = FileStreamControl::new(Instant::now());
        let registration = control.registration.lock().unwrap().take().unwrap();
        let request = PendingFileRequest {
            progress: Some(control.clone()),
            transfer_id: "retired".to_owned(),
            provider: libp2p::PeerId::random(),
            first_chunk: 0, chunk_count: 4, started_at: Instant::now(),
        };
        request.abort();
        assert!(control.abort.is_aborted());
        assert!(futures::future::Abortable::new(std::future::pending::<()>(), registration).await.is_err());
    }

    #[tokio::test]
    async fn response_bytes_refresh_an_old_requests_idle_deadline() {
        let old = Instant::now() - P2P_REQUEST_STALL_TIMEOUT;
        let control = FileStreamControl::new(old);
        let request = PendingFileRequest {
            progress: Some(control.clone()), transfer_id: "slow".into(),
            provider: libp2p::PeerId::random(), first_chunk: 0, chunk_count: 1, started_at: old,
        };
        assert!(file_request_is_stalled(&request, Instant::now(), P2P_REQUEST_STALL_TIMEOUT));
        let mut input = futures::io::Cursor::new(vec![42]);
        let mut reader = FileResponseReader { io: &mut input, progress: Some(&control.stage) };
        let mut byte = [0];
        futures::io::AsyncReadExt::read_exact(&mut reader, &mut byte).await.unwrap();
        let received = control.stage.lock().unwrap().1;
        assert!(!file_request_is_stalled(&request, received, P2P_REQUEST_STALL_TIMEOUT));
        assert!(file_request_is_stalled(&request, received + P2P_REQUEST_STALL_TIMEOUT, P2P_REQUEST_STALL_TIMEOUT));
    }

    #[test]
    fn file_request_negotiation_stall_has_early_watchdog() {
        let now = Instant::now();
        let progress = FileStreamControl::new(now - FILE_NEGOTIATION_STALL_TIMEOUT);
        let request = PendingFileRequest {
            progress: Some(progress.clone()),
            transfer_id: "stall".to_owned(),
            provider: libp2p::PeerId::random(),
            first_chunk: 0,
            chunk_count: 4,
            started_at: now - FILE_NEGOTIATION_STALL_TIMEOUT,
        };
        assert!(!file_request_is_stalled(&request, now, P2P_REQUEST_STALL_TIMEOUT));
        progress.stage.lock().unwrap().0 = InventoryStreamStage::Negotiating;
        assert!(file_request_is_stalled(&request, now, P2P_REQUEST_STALL_TIMEOUT));
        inventory_stream_advance(Some(&progress.stage), InventoryStreamStage::ReadingResponse);
        assert!(!file_request_is_stalled(&request, now, P2P_REQUEST_STALL_TIMEOUT));
        assert!(file_request_is_stalled(&request, now + P2P_REQUEST_STALL_TIMEOUT + Duration::from_secs(1), P2P_REQUEST_STALL_TIMEOUT));
    }

    #[test]
    fn adaptive_scheduler_can_use_more_than_four_distinct_seeders() {
        let providers = (0..9)
            .map(|_| libp2p::PeerId::random())
            .collect::<Vec<_>>();
        let active_by_provider = providers.iter()
            .take(8)
            .map(|peer| (*peer, INITIAL_PROVIDER_IN_FLIGHT_REQUESTS))
            .collect::<HashMap<_, _>>();

        // The ninth peer remains eligible even while eight other seeders are
        // already contributing to the same transfer.
        assert_eq!(
            next_available_provider_offset(
                &providers,
                0,
                &active_by_provider,
                &adaptive_provider_request_limits(&providers, &HashMap::new()),
            ),
            Some(8),
        );
    }

    #[test]
    fn adaptive_scheduler_gives_faster_seeders_a_larger_request_window() {
        let fast = libp2p::PeerId::random();
        let slow = libp2p::PeerId::random();
        let providers = vec![fast, slow];
        let mut throughput = HashMap::new();

        record_provider_throughput(
            &mut throughput,
            fast,
            8_000_000,
            Duration::from_secs(1),
        );
        record_provider_throughput(
            &mut throughput,
            slow,
            100_000,
            Duration::from_secs(1),
        );
        record_provider_throughput(
            &mut throughput,
            fast,
            4_000_000,
            Duration::from_secs(1),
        );

        let fast_rate = throughput.get(&fast).expect("fast provider sample");
        assert!((fast_rate.ewma_bytes_per_second - 6_600_000.0).abs() < 1.0);
        let limits = adaptive_provider_request_limits(&providers, &throughput);
        assert_eq!(limits.get(&fast), Some(&MAX_PROVIDER_IN_FLIGHT_REQUESTS));
        // A slow-looking first sample still gets the startup window and ramps
        // instead of being pinned to a single request by its RTT.
        assert_eq!(limits.get(&slow), Some(&(INITIAL_PROVIDER_IN_FLIGHT_REQUESTS + 1)));
        assert!(!limits.contains_key(&libp2p::PeerId::random()));
    }

    #[test]
    fn single_provider_request_window_ramps_past_rtt_limited_samples() {
        let provider = libp2p::PeerId::random();
        let providers = vec![provider];
        let mut throughput = HashMap::new();

        // A 96 KiB batch that takes 600 ms looks like only 160 KiB/s when
        // measured in isolation, even if the link is simply waiting on RTT.
        let one_batch = (transfer::CHUNK_SIZE * MAX_BATCH_CHUNKS as usize) as u64;
        let request_elapsed = Duration::from_millis(600);

        assert_eq!(
            adaptive_provider_request_limits(&providers, &throughput).get(&provider),
            Some(&INITIAL_PROVIDER_IN_FLIGHT_REQUESTS),
        );

        record_provider_throughput(
            &mut throughput,
            provider,
            one_batch,
            request_elapsed,
        );
        assert_eq!(
            adaptive_provider_request_limits(&providers, &throughput).get(&provider),
            Some(&(INITIAL_PROVIDER_IN_FLIGHT_REQUESTS + 1)),
        );

        for _ in 1..8 {
            record_provider_throughput(
                &mut throughput,
                provider,
                one_batch,
                request_elapsed,
            );
        }
        assert_eq!(
            adaptive_provider_request_limits(&providers, &throughput).get(&provider),
            Some(&MAX_PROVIDER_IN_FLIGHT_REQUESTS),
            "successive batches must grow the window only up to the safe ceiling",
        );

        for _ in 8..100 {
            record_provider_throughput(
                &mut throughput,
                provider,
                one_batch,
                request_elapsed,
            );
        }
        assert_eq!(
            adaptive_provider_request_limits(&providers, &throughput).get(&provider),
            Some(&MAX_PROVIDER_IN_FLIGHT_REQUESTS),
            "the additive ramp must remain bounded by the per-provider safety ceiling",
        );
    }

    type TestFileTransfer = request_response::Behaviour<FileTransferCodec>;

    #[tokio::test]
    async fn cancelled_assignment_does_not_reach_handler_before_recovery_request() {
        use libp2p::swarm::{ConnectionHandler, ToSwarm};
        use std::task::{Context, Poll};

        let mut behaviour = TestFileTransfer::new(
            [(StreamProtocol::new(FILE_TRANSFER_PROTOCOL_V3), request_response::ProtocolSupport::Full)],
            request_response::Config::default(),
        );
        let peer = libp2p::PeerId::random();
        let connection = ConnectionId::new_unchecked(3);
        let addr = "/memory/1".parse().unwrap();
        let mut handler = behaviour.handle_established_inbound_connection(connection, peer, &addr, &addr).unwrap();
        let mut send = || {
            let progress = FileStreamControl::new(Instant::now());
            let id = behaviour.send_request_on_connection(&peer, connection, FileRequest {
                progress: Some(progress.clone()), protocol_version: 3, sha256: "a".repeat(64),
                transfer_id: "dispatch".into(), capability_b64: String::new(), recipient_peer_id: String::new(),
                first_chunk: 0, chunk_count: 1,
            }).unwrap();
            (progress, id)
        };
        let (old, old_id) = send();
        let (probe, _) = send();
        old.abort.abort();
        assert_eq!(probe.stage.lock().unwrap().0, InventoryStreamStage::Assigned);
        let mut cx = Context::from_waker(futures::task::noop_waker_ref());
        assert!(matches!(behaviour.poll(&mut cx), Poll::Ready(ToSwarm::GenerateEvent(
            request_response::Event::OutboundFailure { request_id, .. })) if request_id == old_id));
        assert!(!behaviour.is_pending_outbound(&peer, &old_id));
        let Poll::Ready(ToSwarm::NotifyHandler { event, .. }) = behaviour.poll(&mut cx) else {
            panic!("expected live probe to be dispatched");
        };
        assert_eq!(probe.stage.lock().unwrap().0, InventoryStreamStage::Dispatched);
        handler.on_behaviour_event(event);
        assert_eq!(probe.stage.lock().unwrap().0, InventoryStreamStage::HandlerQueued);
    }

    #[tokio::test]
    async fn consecutive_batches_use_verified_connection_and_fall_back_if_absent() {
        let mut files = TestFileTransfer::new(
            [(StreamProtocol::new(FILE_TRANSFER_PROTOCOL_V3), request_response::ProtocolSupport::Full)],
            request_response::Config::default(),
        );
        let peer = libp2p::PeerId::random();
        let addr = "/memory/1".parse().unwrap();
        let verified = ConnectionId::new_unchecked(2);
        let other = ConnectionId::new_unchecked(3);
        let _first = files.handle_established_inbound_connection(verified, peer, &addr, &addr).unwrap();
        let _second = files.handle_established_inbound_connection(other, peer, &addr, &addr).unwrap();
        for batch in 0..16 {
            let progress = FileStreamControl::new(Instant::now());
            let request = FileRequest {
                progress: Some(progress.clone()), protocol_version: 3, sha256: "a".repeat(64),
                transfer_id: "batch-route".into(), capability_b64: String::new(), recipient_peer_id: String::new(),
                first_chunk: batch * 4, chunk_count: 4,
            };
            let preferred = if batch < 15 { verified } else { ConnectionId::new_unchecked(99) };
            dispatch_file_batch(&mut files, &peer, Some(preferred), request, vec![]);
            let assigned = progress.stage.lock().unwrap().2.unwrap();
            if batch < 15 { assert_eq!(assigned, verified); }
            else { assert!(assigned == verified || assigned == other); }
        }
    }

    #[tokio::test]
    async fn denied_connections_never_enter_request_response_pools() {
        let key = Keypair::generate_ed25519();
        let (_transport, relay_client) = relay::client::new(key.public().to_peer_id());
        let mut behaviour = worker_behaviour(
            &key, relay_client, relay::Config::default(), &[], HashSet::new(),
        );
        let peer = libp2p::PeerId::random();
        let addr = "/ip4/127.0.0.1/tcp/4001".parse().unwrap();
        assert!(behaviour.handle_established_inbound_connection(
            ConnectionId::new_unchecked(1), peer, &addr, &addr,
        ).is_err());
        assert!(behaviour.handle_established_outbound_connection(
            ConnectionId::new_unchecked(2), peer, &addr,
            libp2p::core::Endpoint::Dialer, libp2p::core::transport::PortUse::New,
        ).is_err());
        assert!(!behaviour.file_transfer.is_connected(&peer));
        assert!(!behaviour.seed_inventory.is_connected(&peer));
        assert!(!behaviour.inventory_push.is_connected(&peer));
        assert!(!behaviour.recipient_progress.is_connected(&peer));
        assert!(!behaviour.relay_directory.is_connected(&peer));
    }

    // Exercise the actual protobuf decoder over TCP. A local provider for
    // the same digest is reported first and must not mask a lost remote reply.
    async fn relay_dense_lookup(legacy_reader: bool, routes: usize) -> Result<bool> {
        fn node(legacy_reader: bool) -> Result<libp2p::Swarm<kad::Behaviour<MemoryStore>>> {
            Ok(SwarmBuilder::with_new_identity()
                .with_tokio()
                .with_tcp(tcp::Config::default(), noise::Config::new, yamux::Config::default)?
                .with_behaviour(move |key| {
                    let id = key.public().to_peer_id();
                    if legacy_reader {
                        kad::Behaviour::new(id, kademlia_memory_store(id))
                    } else {
                        kademlia_behaviour(id)
                    }
                })?
                .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(15)))
                .build())
        }

        use libp2p::swarm::SwarmEvent;
        let mut server = node(false)?;
        let mut client = node(legacy_reader)?;
        let server_id = *server.local_peer_id();
        let client_id = *client.local_peer_id();
        server.behaviour_mut().set_mode(Some(kad::Mode::Server));
        server.listen_on("/ip4/127.0.0.1/tcp/0".parse()?)?;
        let address = loop {
            if let SwarmEvent::NewListenAddr { address, .. } = server.select_next_some().await {
                break address;
            }
        };
        let key = provider_key(&"b".repeat(64), 3);
        client.behaviour_mut().store_mut().add_provider(
            kad::ProviderRecord::new(key.clone(), client_id, vec![]),
        )?;
        server.behaviour_mut().store_mut().add_provider(
            kad::ProviderRecord::new(key.clone(), server_id, vec![]),
        )?;
        // GET_PROVIDERS includes both closer peers and providers. Give
        // eight of the sixteen routing peers a provider record as well.
        for i in 0..16 {
            let peer = libp2p::PeerId::random();
            let mut addresses = Vec::new();
            for _ in 0..routes {
                let relay = libp2p::PeerId::random();
                let route: Multiaddr = format!(
                    "/ip4/127.0.0.1/tcp/0/p2p/{relay}/p2p-circuit/p2p/{peer}"
                ).parse()?;
                server.behaviour_mut().add_address(&peer, route.clone());
                addresses.push(route);
            }
            if i < 8 {
                server.behaviour_mut().store_mut().add_provider(
                    kad::ProviderRecord::new(key.clone(), peer, addresses),
                )?;
            }
        }
        client.behaviour_mut().add_address(&server_id, address);
        let query = client.behaviour_mut().get_providers(key);
        let mut saw_local = false;
        let mut served = false;
        loop {
            tokio::select! {
                event = server.select_next_some() => {
                    if let SwarmEvent::Behaviour(kad::Event::InboundRequest {
                        request: kad::InboundRequest::GetProvider { num_provider_peers, .. },
                    }) = event {
                        assert_eq!(num_provider_peers, 9);
                        served = true;
                    }
                }
                event = client.select_next_some() => {
                    let SwarmEvent::Behaviour(kad::Event::OutboundQueryProgressed {
                        id, result: kad::QueryResult::GetProviders(result), stats, ..
                    }) = event else { continue };
                    if id != query { continue; }
                    match result? {
                        kad::GetProvidersOk::FoundProviders { providers, .. } => {
                            saw_local |= providers.contains(&client_id);
                            if providers.contains(&server_id) {
                                assert!(saw_local && served);
                                return Ok(true);
                            }
                        }
                        kad::GetProvidersOk::FinishedWithNoAdditionalRecord { .. } => {
                            assert!(saw_local && served && stats.num_failures() > 0);
                            return Ok(false);
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn relay_dense_provider_replies_fit_bounded_kademlia_frames() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(30), async {
            assert!(!relay_dense_lookup(true, 11).await?);
            assert!(relay_dense_lookup(false, 11).await?);
            assert!(!relay_dense_lookup(false, 36).await?);
            Ok::<_, anyhow::Error>(())
        }).await?
    }

    async fn test_file_swarm() -> Result<(libp2p::Swarm<TestFileTransfer>, Multiaddr)> {
        let mut swarm = SwarmBuilder::with_new_identity()
            .with_tokio()
            .with_tcp(
                tcp::Config::default(),
                noise::Config::new,
                yamux::Config::default,
            )?
            .with_behaviour(|_| {
                TestFileTransfer::new(
                    [(
                        StreamProtocol::new(FILE_TRANSFER_PROTOCOL_V3),
                        request_response::ProtocolSupport::Full,
                    )],
                    request_response::Config::default(),
                )
            })?
            .build();
        swarm.listen_on("/ip4/127.0.0.1/tcp/0".parse()?)?;
        let address = loop {
            if let libp2p::swarm::SwarmEvent::NewListenAddr { address, .. } =
                swarm.select_next_some().await
            {
                break address;
            }
        };
        Ok((swarm, address))
    }


    #[tokio::test]
    async fn retired_file_stream_emits_failure_without_waiting_for_response() {
        let (mut receiver, _) = test_file_swarm().await.expect("receiver");
        let (mut provider, address) = test_file_swarm().await.expect("provider");
        let peer = *provider.local_peer_id();
        let control = FileStreamControl::new(Instant::now());
        let request_id = receiver.behaviour_mut().send_request_with_addresses(&peer, FileRequest {
            progress: Some(control.clone()),
            protocol_version: 3, sha256: "a".repeat(64), transfer_id: "abort-fixture".to_owned(),
            capability_b64: String::new(), recipient_peer_id: String::new(),
            first_chunk: 0, chunk_count: 1,
        }, vec![address]);
        let mut held_response = None;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    event = provider.select_next_some() => {
                        if let libp2p::swarm::SwarmEvent::Behaviour(request_response::Event::Message {
                            message: request_response::Message::Request { request, channel, .. }, ..
                        }) = event {
                            assert!(request.progress.is_none(), "local request control must not cross the wire");
                            held_response = Some(channel);
                            control.abort.abort();
                        }
                    }
                    event = receiver.select_next_some() => {
                        if let libp2p::swarm::SwarmEvent::Behaviour(request_response::Event::OutboundFailure {
                            request_id: failed_id, ..
                        }) = event {
                            assert_eq!(failed_id, request_id);
                            break;
                        }
                    }
                }
            }
        }).await.expect("aborted file request must not wait for the response deadline");
        assert!(held_response.is_some(), "provider must have received the negotiated request");
        assert!(control.abort.is_aborted());
    }

    #[tokio::test]
    async fn valid_chunks_from_rejected_batch_are_persisted_for_resume() {
        use base64::engine::general_purpose::STANDARD;

        let directory = std::env::temp_dir()
            .join(format!("thematrix-partial-batch-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create test directory");

        let plaintext = vec![0x6b_u8; transfer::CHUNK_SIZE + 5];
        let digest = hex::encode(sha2::Sha256::digest(&plaintext));
        let (key, nonce_prefix) = crate::crypto::generate_transfer_material().expect("generate key");
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let total_chunks = 2;
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: transfer_id.clone(),
            origin_room_id: None,
            filename: "partial-batch.bin".to_owned(),
            total_bytes: plaintext.len() as u64,
            encrypted_bytes: plaintext.len() as u64 + (2 * crate::crypto::GCM_TAG_LEN) as u64,
            total_chunks,
            sha256: digest.clone(),
            key_b64: STANDARD.encode(key.0),
            nonce_b64: STANDARD.encode(nonce_prefix),
            capability_b64: STANDARD.encode([0x41_u8; 32]),
        };

        let mut chunks = Vec::new();
        for (index, plaintext_chunk) in plaintext.chunks(transfer::CHUNK_SIZE).enumerate() {
            let aad = crate::crypto::aad_for_stream_chunk(
                &transfer_id,
                plaintext.len() as u64,
                total_chunks,
                &digest,
                index as u32,
                plaintext_chunk.len(),
            );
            let nonce = crate::crypto::nonce_for(nonce_prefix, index as u64);
            let mut ciphertext = crate::crypto::encrypt_chunk(
                &key,
                &nonce,
                &aad,
                plaintext_chunk,
            ).expect("encrypt test chunk");
            if index == 1 {
                ciphertext[0] ^= 0x80;
            }
            chunks.push(EncryptedChunk {
                index: index as u32,
                ciphertext_b64: STANDARD.encode(ciphertext),
            });
        }

        let resume_files = resume_store::prepare(&directory, &offer)
            .await.expect("prepare partial download");
        let provider = libp2p::PeerId::random();
        let pending = PendingFileRequest {
            progress: None,
            transfer_id: transfer_id.clone(),
            provider,
            first_chunk: 0,
            chunk_count: 2,
            started_at: Instant::now(),
        };
        let mut state = DownloadState {
            offer: offer.clone(),
            providers: vec![provider],
            provider_addresses: HashMap::new(),
            provider_throughput: HashMap::new(),
            provider_index: 0,
            next_chunk: 0,
            ciphertext: None,
            received_chunks: vec![false; total_chunks as usize],
            in_flight_chunks: HashSet::from([0, 1]),
            resume_files: Some(resume_files),
            manual: false,
            discovery_attempt: 0,
        };

        let result = accept_download_batch(&mut state, &pending, &chunks).await;
        assert!(result.is_err(), "tampered second chunk must reject the batch");
        assert_eq!(state.received_chunks, vec![true, false]);
        assert_eq!(state.next_chunk, 1);

        let resumed = resume_store::prepare(&directory, &offer)
            .await.expect("reload partially accepted batch");
        assert_eq!(resumed.received_chunks, vec![true, false]);
        let partial = tokio::fs::read(&resumed.partial_path).await
            .expect("read partial plaintext file");
        assert_eq!(&partial[..transfer::CHUNK_SIZE], &plaintext[..transfer::CHUNK_SIZE]);

        tokio::fs::remove_dir_all(&directory).await.expect("remove test directory");
    }

    #[tokio::test]
    async fn completed_download_is_persisted_and_served_as_a_new_provider() -> Result<()> {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-completed-seed-{}", uuid::Uuid::new_v4()));
        let downloads = directory.join("Downloads");
        tokio::fs::create_dir_all(&downloads).await?;
        let plaintext = (0..(transfer::CHUNK_SIZE + 37))
            .map(|index| (index % 241) as u8)
            .collect::<Vec<_>>();
        let digest = hex::encode(sha2::Sha256::digest(&plaintext));
        let (key, nonce_prefix) = crate::crypto::generate_transfer_material()?;
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let total_chunks = 2;
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: transfer_id.clone(),
            origin_room_id: None,
            filename: "republished.bin".to_owned(),
            total_bytes: plaintext.len() as u64,
            encrypted_bytes: plaintext.len() as u64
                + total_chunks as u64 * crate::crypto::GCM_TAG_LEN as u64,
            total_chunks,
            sha256: digest.clone(),
            key_b64: base64::engine::general_purpose::STANDARD.encode(key.0),
            nonce_b64: base64::engine::general_purpose::STANDARD.encode(nonce_prefix),
            capability_b64: base64::engine::general_purpose::STANDARD.encode([9_u8; 32]),
        };
        let downloaded_path = downloads.join(&offer.filename);
        tokio::fs::write(&downloaded_path, &plaintext).await?;

        let snapshot = transfer::create_downloaded_provider_snapshot(
            &directory,
            &offer,
            &downloaded_path,
        ).await?;
        let mut catalog = ProviderCatalog::load(&directory).await?;
        catalog.register(offer.clone(), &snapshot).await?;

        // Restore through the same durable catalog path used on application
        // startup, then serve chunks from the restored provider snapshot.
        let mut restored_catalog = ProviderCatalog::load(&directory).await?;
        let restored = restored_catalog.restore().await;
        assert_eq!(restored.len(), 1);
        let files = restored.into_iter()
            .map(|(offer, path)| {
                (offer.transfer_id.clone(), SharedFile { offer, path, download_path: None })
            })
            .collect::<HashMap<_, _>>();
        let response = serve_file_request(
            &files,
            libp2p::PeerId::random(),
            FileRequest {
                progress: None,
                protocol_version: 3,
                sha256: digest,
                transfer_id: transfer_id.clone(),
                capability_b64: offer.capability_b64.clone(),
                recipient_peer_id: String::new(),
                first_chunk: 0,
                chunk_count: total_chunks,
            },
        ).await;
        assert!(response.error.is_none(), "new provider rejected a valid request: {:?}", response.error);
        assert_eq!(response.chunks.len(), total_chunks as usize);

        let mut reconstructed = Vec::new();
        for chunk in response.chunks {
            let ciphertext = transfer::validate_offer_chunk(&offer, &chunk)?;
            reconstructed.extend(transfer::decrypt_p2p_chunk(&offer, chunk.index, &ciphertext)?);
        }
        assert_eq!(reconstructed, plaintext);
        tokio::fs::remove_dir_all(&directory).await?;
        Ok(())
    }

    #[tokio::test]
    async fn v4_provider_serves_only_to_the_enveloped_peer_with_its_capability() -> Result<()> {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-v4-provider-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await?;
        let plaintext = (0..(transfer::CHUNK_SIZE + 37))
            .map(|index| (index % 239) as u8)
            .collect::<Vec<_>>();
        let total_bytes = plaintext.len() as u64;
        let total_chunks = 2_u32;
        let encrypted_bytes = total_bytes
            + u64::from(total_chunks) * crate::crypto::GCM_TAG_LEN as u64;
        let digest = hex::encode(sha2::Sha256::digest(&plaintext));
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let (file_key, nonce_prefix) = crate::crypto::generate_transfer_material()?;
        let capability = [0x73_u8; 32];
        let recipient = pqc::PqcIdentity::generate()?;
        let recipient_peer_id = libp2p::PeerId::random();
        let recipient_peer_id_text = recipient_peer_id.to_string();
        let context = pqc::FileEnvelopeContext {
            transfer_id: &transfer_id,
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256: &digest,
            nonce_prefix,
            recipient_peer_id: &recipient_peer_id_text,
        };
        let envelope = pqc::create_recipient_envelope(
            &context,
            &recipient.public_bundle(),
            &file_key.0,
            &capability,
        )?;
        let offer = FileOffer {
            protocol_version: 4,
            transfer_id: transfer_id.clone(),
            origin_room_id: None,
            filename: "hybrid-provider.bin".to_owned(),
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256: digest.clone(),
            key_b64: pqc::encode_recipient_envelopes(&[envelope])?,
            nonce_b64: STANDARD.encode(nonce_prefix),
            capability_b64: String::new(),
        };
        transfer::validate_file_offer(&offer)?;

        let mut encrypted_snapshot = Vec::with_capacity(encrypted_bytes as usize);
        for (index, chunk) in plaintext.chunks(transfer::CHUNK_SIZE).enumerate() {
            let aad = crate::crypto::aad_for_stream_chunk(
                &transfer_id,
                total_bytes,
                total_chunks,
                &digest,
                index as u32,
                chunk.len(),
            );
            let nonce = crate::crypto::nonce_for(nonce_prefix, index as u64);
            encrypted_snapshot.extend(crate::crypto::encrypt_chunk(
                &file_key,
                &nonce,
                &aad,
                chunk,
            )?);
        }
        assert_eq!(encrypted_snapshot.len() as u64, encrypted_bytes);
        let snapshot_path = directory.join("hybrid-provider.enc");
        tokio::fs::write(&snapshot_path, &encrypted_snapshot).await?;
        let files = HashMap::from([(
            transfer_id.clone(),
            SharedFile {
                offer: offer.clone(),
                path: snapshot_path,
                download_path: None,
            },
        )]);

        let (recipient_file_key, recipient_capability) =
            recipient.unlock_offer(&offer, &recipient_peer_id_text)?;
        let local_offer = FileOffer {
            capability_b64: pqc::encode_local_secrets(
                &recipient_file_key,
                &recipient_capability,
            ),
            ..offer.clone()
        };
        let request_capability = pqc::capability_for_file_request(&local_offer)?;
        let request = FileRequest {
            progress: None,
            protocol_version: 4,
            sha256: digest,
            transfer_id: transfer_id.clone(),
            capability_b64: request_capability.clone(),
            recipient_peer_id: recipient_peer_id_text.clone(),
            first_chunk: 0,
            chunk_count: total_chunks,
        };

        let response = serve_file_request(&files, recipient_peer_id, request.clone()).await;
        assert!(response.error.is_none(), "valid v4 recipient was rejected: {:?}", response.error);
        assert_eq!(response.chunks.len(), total_chunks as usize);
        let mut reconstructed = Vec::new();
        for chunk in response.chunks {
            let ciphertext = transfer::validate_offer_chunk(&local_offer, &chunk)?;
            reconstructed.extend(transfer::decrypt_p2p_chunk(
                &local_offer,
                chunk.index,
                &ciphertext,
            )?);
        }
        assert_eq!(reconstructed, plaintext);

        let wrong_peer = libp2p::PeerId::random();
        let wrong_peer_response = serve_file_request(&files, wrong_peer, request.clone()).await;
        assert!(wrong_peer_response.error.is_some(), "another libp2p identity must not reuse the recipient's capability");

        let wrong_capability_request = FileRequest {
            capability_b64: STANDARD.encode([0x11_u8; 32]),
            ..request
        };
        let wrong_capability_response =
            serve_file_request(&files, recipient_peer_id, wrong_capability_request).await;
        assert!(wrong_capability_response.error.is_some(), "an invalid recipient capability must be rejected");

        tokio::fs::remove_dir_all(directory).await?;
        Ok(())
    }

    #[tokio::test]
    async fn three_node_tcp_test_downloads_authenticated_chunks_from_two_providers() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-three-node-{}", uuid::Uuid::new_v4()));
        let snapshot_b = directory.join("provider-b.enc");
        let snapshot_c = directory.join("provider-c.enc");
        tokio::fs::create_dir_all(&directory).await.expect("create test directory");

        let plaintext = vec![0x5a_u8; transfer::CHUNK_SIZE + 7];
        let digest = hex::encode(sha2::Sha256::digest(&plaintext));
        let (key, nonce_prefix) = crate::crypto::generate_transfer_material().expect("generate key");
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let total_chunks = 2;
        let encrypted_bytes = plaintext.len() as u64 + (2 * crate::crypto::GCM_TAG_LEN) as u64;
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: transfer_id.clone(),
            origin_room_id: None,
            filename: "three-node.bin".to_owned(),
            total_bytes: plaintext.len() as u64,
            encrypted_bytes,
            total_chunks,
            sha256: digest.clone(),
            key_b64: base64::engine::general_purpose::STANDARD.encode(key.0),
            nonce_b64: base64::engine::general_purpose::STANDARD.encode(nonce_prefix),
            capability_b64: base64::engine::general_purpose::STANDARD.encode([0x33_u8; 32]),
        };

        let mut encrypted_snapshot = Vec::new();
        for (index, chunk) in plaintext.chunks(transfer::CHUNK_SIZE).enumerate() {
            let aad = crate::crypto::aad_for_stream_chunk(
                &transfer_id,
                plaintext.len() as u64,
                total_chunks,
                &digest,
                index as u32,
                chunk.len(),
            );
            let nonce = crate::crypto::nonce_for(nonce_prefix, index as u64);
            encrypted_snapshot.extend(
                crate::crypto::encrypt_chunk(&key, &nonce, &aad, chunk)
                    .expect("encrypt provider chunk"),
            );
        }
        assert_eq!(encrypted_snapshot.len() as u64, offer.encrypted_bytes);
        tokio::fs::write(&snapshot_b, &encrypted_snapshot).await.expect("write provider B snapshot");
        tokio::fs::write(&snapshot_c, &encrypted_snapshot).await.expect("write provider C snapshot");

        let (mut receiver, _) = test_file_swarm().await.expect("start receiver TCP swarm");
        let (mut provider_b, address_b) = test_file_swarm().await.expect("start provider B TCP swarm");
        let (mut provider_c, address_c) = test_file_swarm().await.expect("start provider C TCP swarm");
        let peer_b = *provider_b.local_peer_id();
        let peer_c = *provider_c.local_peer_id();

        let files_b = HashMap::from([(
            transfer_id.clone(),
            SharedFile { offer: offer.clone(), path: snapshot_b, download_path: None },
        )]);
        let files_c = HashMap::from([(
            transfer_id.clone(),
            SharedFile { offer: offer.clone(), path: snapshot_c, download_path: None },
        )]);

        let control_b = FileStreamControl::new(Instant::now());
        let control_c = FileStreamControl::new(Instant::now());
        let request_b = FileRequest {
            progress: Some(control_b.clone()),
            protocol_version: 3,
            sha256: digest.clone(),
            transfer_id: transfer_id.clone(),
            capability_b64: offer.capability_b64.clone(),
            recipient_peer_id: String::new(),
            first_chunk: 0,
            chunk_count: 1,
        };
        let request_c = FileRequest {
            progress: Some(control_c.clone()),
            protocol_version: 3,
            sha256: digest,
            transfer_id,
            capability_b64: offer.capability_b64.clone(),
            recipient_peer_id: String::new(),
            first_chunk: 1,
            chunk_count: 1,
        };
        receiver.behaviour_mut().send_request_with_addresses(
            &peer_b, request_b, vec![address_b],
        );
        receiver.behaviour_mut().send_request_with_addresses(
            &peer_c, request_c, vec![address_c],
        );

        let mut returned_chunks = Vec::new();
        tokio::time::timeout(Duration::from_secs(15), async {
            while returned_chunks.len() < 2 {
                tokio::select! {
                    event = receiver.select_next_some() => {
                        if let libp2p::swarm::SwarmEvent::Behaviour(
                            request_response::Event::Message {
                                peer,
                                message: request_response::Message::Response { response, .. },
                                ..
                            }
                        ) = event {
                            assert!(response.error.is_none(), "provider returned an error: {:?}", response.error);
                            assert_eq!(response.sha256, offer.sha256);
                            returned_chunks.push((peer, response.chunks));
                        }
                    }
                    event = provider_b.select_next_some() => {
                        if let libp2p::swarm::SwarmEvent::Behaviour(
                            request_response::Event::Message {
                                peer,
                                message: request_response::Message::Request { request, channel, .. },
                                ..
                            }
                        ) = event {
                            let response = serve_file_request(&files_b, peer, request).await;
                            let _ = provider_b.behaviour_mut().send_response(channel, response);
                        }
                    }
                    event = provider_c.select_next_some() => {
                        if let libp2p::swarm::SwarmEvent::Behaviour(
                            request_response::Event::Message {
                                peer,
                                message: request_response::Message::Request { request, channel, .. },
                                ..
                            }
                        ) = event {
                            let response = serve_file_request(&files_c, peer, request).await;
                            let _ = provider_c.behaviour_mut().send_response(channel, response);
                        }
                    }
                }
            }
        }).await.expect("three-node TCP transfer timed out");

        for control in [&control_b, &control_c] {
            let stage = control.stage.lock().unwrap();
            assert_eq!(stage.0, InventoryStreamStage::ResponseDecoded);
            assert!(stage.2.is_some(), "production codec must record the assigned connection");
        }
        assert!(returned_chunks.iter().any(|(peer, _)| *peer == peer_b));
        assert!(returned_chunks.iter().any(|(peer, _)| *peer == peer_c));
        let mut chunks = returned_chunks.into_iter()
            .flat_map(|(_, chunks)| chunks)
            .collect::<Vec<_>>();
        chunks.sort_by_key(|chunk| chunk.index);
        assert_eq!(chunks.len(), 2);
        let mut reconstructed = Vec::new();
        for chunk in chunks {
            let ciphertext = transfer::validate_offer_chunk(&offer, &chunk)
                .expect("validate provider response chunk");
            reconstructed.extend(
                transfer::decrypt_p2p_chunk(&offer, chunk.index, &ciphertext)
                    .expect("authenticate provider response chunk"),
            );
        }
        assert_eq!(reconstructed, plaintext);
        tokio::fs::remove_dir_all(directory).await.expect("remove test directory");
    }

    #[tokio::test]
    async fn libp2p_identity_is_persistent_across_worker_restarts() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-peer-identity-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create temp directory");

        let first = load_or_create_identity(&directory)
            .await
            .expect("create persistent identity");
        let second = load_or_create_identity(&directory)
            .await
            .expect("reload persistent identity");
        assert_eq!(first.public().to_peer_id(), second.public().to_peer_id());

        tokio::fs::remove_dir_all(directory)
            .await
            .expect("remove temp directory");
    }

    #[tokio::test]
    async fn completed_transfer_journal_round_trips() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-transfer-journal-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create temp directory");
        let path = directory.join("completed-p2p-transfers.json");
        let mut expected = CompletedTransferJournal::default();
        expected.insert("transfer-a".to_owned());
        expected.insert("transfer-b".to_owned());

        save_completed_transfer_ids(&path, &expected)
            .await
            .expect("save completed transfer journal");
        let actual = load_completed_transfer_ids(&path)
            .await
            .expect("load completed transfer journal");
        assert_eq!(actual, expected);

        tokio::fs::remove_dir_all(directory)
            .await
            .expect("remove temp directory");
    }

    #[tokio::test]
    async fn missing_completed_transfer_journal_starts_empty() {
        let path = std::env::temp_dir()
            .join(format!("thematrix-missing-journal-{}.json", uuid::Uuid::new_v4()));
        let actual = load_completed_transfer_ids(&path)
            .await
            .expect("a missing journal is a normal first-run state");
        assert!(actual.ids.is_empty());
    }
    #[test]
    fn incremental_provider_results_are_distinct_and_exclude_the_local_peer() {
        let local_peer = libp2p::PeerId::random();
        let first_peer = libp2p::PeerId::random();
        let second_peer = libp2p::PeerId::random();
        let blocked_peer = libp2p::PeerId::random();
        let first_address = vec!["/ip4/127.0.0.1/tcp/4101".parse::<Multiaddr>().expect("valid first address")];
        let second_address = vec!["/ip4/127.0.0.1/tcp/4102".parse::<Multiaddr>().expect("valid second address")];
        let address_map = HashMap::from([
            (first_peer, first_address.clone()),
            (second_peer, second_address.clone()),
            (blocked_peer, vec!["/ip4/127.0.0.1/tcp/4103".parse::<Multiaddr>().expect("valid blocked address")]),
        ]);
        let blocked_peer_ids = HashSet::from([blocked_peer.to_string()]);
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: "provider-merge-test".to_owned(),
            origin_room_id: None,
            filename: "providers.bin".to_owned(),
            total_bytes: 1,
            encrypted_bytes: 17,
            total_chunks: 1,
            sha256: "0".repeat(64),
            key_b64: String::new(),
            nonce_b64: String::new(),
            capability_b64: String::new(),
        };
        let mut state = DownloadState {
            offer,
            providers: vec![first_peer],
            provider_addresses: HashMap::from([(first_peer, first_address)]),
            provider_throughput: HashMap::new(),
            provider_index: 0,
            next_chunk: 0,
            ciphertext: None,
            received_chunks: vec![false],
            in_flight_chunks: HashSet::new(),
            resume_files: None,
            manual: true,
            discovery_attempt: 0,
        };

        let incremental = HashSet::from([first_peer, second_peer, local_peer, blocked_peer]);
        assert!(merge_provider_results(
            &mut state,
            &incremental,
            &address_map,
            &local_peer,
            &blocked_peer_ids,
        ));
        assert_eq!(state.providers.len(), 2, "duplicate, local, and blocked IDs must not inflate the count");
        assert!(state.providers.contains(&first_peer));
        assert!(state.providers.contains(&second_peer));
        assert!(!state.providers.contains(&local_peer));
        assert!(!state.providers.contains(&blocked_peer));
        assert_eq!(state.provider_addresses.get(&second_peer), Some(&second_address));

        assert!(
            !merge_provider_results(
                &mut state,
                &incremental,
                &address_map,
                &local_peer,
                &blocked_peer_ids,
            ),
            "replaying an identical Kademlia result must not emit a second count increase"
        );
        assert_eq!(state.providers.len(), 2);
    }


    async fn start_offline_test_worker(
        listen_port: u16,
        data_dir: PathBuf,
        downloads_dir: PathBuf,
    ) -> Result<DhtHandle> {
        start_worker(listen_port, None, data_dir, downloads_dir, false, false, WorkerNetwork::LoopbackTest, None, None).await
    }

    #[tokio::test]
    async fn rejected_room_publication_rolls_back_seed_and_catalog() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let port = available_test_port();
        let worker = start_offline_test_worker(port, dir.path().into(), dir.path().join("Downloads")).await?;
        wait_for_test_listener(&worker, port).await?;
        let source = dir.path().join("shared-files").join("rejected.enc");
        tokio::fs::write(&source, [1; 21]).await?;
        let offer = seed_offer("publish-rejected", &"a".repeat(64));
        let result = transfer::publish_provider_snapshot(&worker, offer, &source, async {
            bail!("room rejected manifest")
        }).await;
        assert!(result.unwrap_err().to_string().contains("room rejected manifest"));
        assert!(worker.seeded_files().is_empty());
        assert!(!source.exists());
        worker.shutdown().await?;
        assert!(ProviderCatalog::load(dir.path()).await?.restore().await.is_empty());
        Ok(())
    }

    fn available_test_port() -> u16 {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
            .expect("reserve an ephemeral TCP port");
        listener.local_addr().expect("read ephemeral port").port()
    }

    async fn cache_expired_room_peer(
        data_dir: &Path,
        peer_id: &str,
        address: &str,
        room_id: &str,
    ) -> Result<()> {
        let mut directory = PeerDirectory::load(data_dir).await?;
        let now = unix_time();
        let issued_at = now.saturating_sub(1_800);
        let expires_at = now.saturating_sub(900);
        anyhow::ensure!(directory.remember(address, discovery::ANNOUNCEMENT_TTL_SECS));
        anyhow::ensure!(directory.mark_room_trusted(peer_id));
        anyhow::ensure!(directory.set_room_authorization(
            peer_id,
            room_id,
            "@cached-peer:example.org",
            issued_at,
            expires_at,
            &["kad".to_owned(), "file-transfer".to_owned()],
        ));
        anyhow::ensure!(directory.set_active_room_id(Some(room_id)));
        directory.save().await
    }

    async fn wait_for_test_listener(worker: &DhtHandle, port: u16) -> Result<()> {
        let errors = worker.subscribe_errors();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Some(error) = errors.borrow().clone() {
                    bail!("worker exited before listening on {port}: {error}");
                }
                if let Ok(stream) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
                    drop(stream);
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .with_context(|| format!("production DHT TCP listener on port {port} did not become ready"))?
    }

    async fn wait_for_test_peer(handle: &DhtHandle, peer_id: &str) -> Result<()> {
        let errors = handle.subscribe_errors();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(error) = errors.borrow().clone() {
                    bail!("production DHT worker stopped before connecting: {error}");
                }
                if handle.connected_peer_ids().contains(peer_id) {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("timed out waiting for production DHT peer connection")?
    }

    async fn wait_for_test_download(
        handle: &DhtHandle,
        offer: &FileOffer,
        updates: &mut broadcast::Receiver<transfer::TransferProgress>,
    ) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                match updates.recv().await {
                    Ok(update) if update.transfer_id == offer.transfer_id
                        && update.phase == transfer::TransferPhase::Complete => return,
                    Ok(update) if update.transfer_id == offer.transfer_id
                        && update.phase == transfer::TransferPhase::Failed =>
                    {
                        panic!("production P2P download failed: {update:?}");
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {
                        panic!("production transfer update stream closed");
                    }
                }
            }
        }).await.context("timed out waiting for production P2P download completion")?;
        tokio::time::timeout(Duration::from_secs(30), async {
            while !handle.seeded_files().iter().any(|file| file.transfer_id == offer.transfer_id) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }).await.context("verified download did not enter the automatic seed catalogue")?;
        Ok(())
    }

    #[tokio::test]
    async fn offline_cached_membership_keeps_peer_links_and_live_seed_inventory_after_lease_expiry() -> Result<()> {
        let root = std::env::temp_dir()
            .join(format!("thematrix-offline-room-inventory-{}", uuid::Uuid::new_v4()));
        let provider_data = root.join("provider-data");
        let receiver_data = root.join("receiver-data");
        let provider_downloads = root.join("provider-downloads");
        let receiver_downloads = root.join("receiver-downloads");
        for directory in [&provider_data, &receiver_data, &provider_downloads, &receiver_downloads] {
            tokio::fs::create_dir_all(directory).await?;
        }

        let provider_port = available_test_port();
        let mut receiver_port = available_test_port();
        while receiver_port == provider_port {
            receiver_port = available_test_port();
        }
        let provider_id = load_or_create_identity(&provider_data).await?.public().to_peer_id();
        let receiver_id = load_or_create_identity(&receiver_data).await?.public().to_peer_id();
        let provider_address = format!("/ip4/127.0.0.1/tcp/{provider_port}/p2p/{provider_id}");
        let receiver_address = format!("/ip4/127.0.0.1/tcp/{receiver_port}/p2p/{receiver_id}");
        let room_id = "!cached-offline-room:example.org";

        // Both peers have a previously verified identity for the same room, but
        // the signed 15-minute announcement has already expired. Offline mode
        // must keep this one cached room usable until Matrix can reconcile it.
        cache_expired_room_peer(
            &provider_data, &receiver_id.to_string(), &receiver_address, room_id,
        ).await?;
        cache_expired_room_peer(
            &receiver_data, &provider_id.to_string(), &provider_address, room_id,
        ).await?;

        let provider = start_offline_test_worker(
            provider_port, provider_data.clone(), provider_downloads,
        ).await?;
        let receiver = match start_offline_test_worker(
            receiver_port, receiver_data.clone(), receiver_downloads,
        ).await {
            Ok(handle) => handle,
            Err(error) => {
                let _ = provider.shutdown().await;
                return Err(error);
            }
        };

        let test_result: Result<()> = async {
            wait_for_test_listener(&provider, provider_port).await?;
            wait_for_test_listener(&receiver, receiver_port).await?;
            wait_for_test_peer(&provider, &receiver_id.to_string()).await?;
            wait_for_test_peer(&receiver, &provider_id.to_string()).await?;

            let provider_directory = PeerDirectory::load(&provider_data).await?;
            anyhow::ensure!(
                !provider_directory.is_room_authorized(&receiver_id.to_string(), room_id, unix_time()),
                "fixture must exercise an expired signed lease"
            );
            anyhow::ensure!(
                provider_directory.is_cached_room_member(&receiver_id.to_string(), room_id),
                "the previously verified selected-room member must remain authorized offline"
            );

            let plaintext = b"hello";
            let digest = hex::encode(sha2::Sha256::digest(plaintext));
            let mut offer = seed_offer("offline-live-room-seed", &digest);
            offer.origin_room_id = Some(room_id.to_owned());
            let source_path = provider_data.join("offline-seed-source.bin");
            tokio::fs::write(&source_path, plaintext).await?;
            let snapshot = transfer::create_downloaded_provider_snapshot(
                &provider_data, &offer, &source_path,
            ).await?;
            provider.advertise_file(offer.clone(), snapshot).await?;

            let receiver_errors = receiver.subscribe_errors();
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    let inventory = receiver.room_seed_inventory();
                    if inventory.iter().any(|entry| {
                        entry.offer.transfer_id == offer.transfer_id
                            && entry.provider_peer_ids.contains(&provider_id.to_string())
                    }) {
                        break Ok::<(), anyhow::Error>(());
                    }
                    if let Some(error) = receiver_errors.borrow().clone() {
                        break Err(anyhow::anyhow!("receiver DHT worker stopped: {error}"));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }).await.context("offline peer did not receive the live seed inventory")??;

            // Stay connected past the reconnect timer interval. The inventory
            // request must not be treated as a temporary probe that disconnects
            // the authorized peer immediately after returning its catalogue.
            let until = Instant::now() + Duration::from_secs(7);
            while Instant::now() < until {
                anyhow::ensure!(
                    provider.connected_peer_ids().contains(&receiver_id.to_string()),
                    "provider lost its authorized offline room connection after inventory probing"
                );
                anyhow::ensure!(
                    receiver.connected_peer_ids().contains(&provider_id.to_string()),
                    "receiver lost its authorized offline room connection after inventory probing"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Ok(())
        }.await;

        let provider_shutdown = provider.shutdown().await;
        let receiver_shutdown = receiver.shutdown().await;
        tokio::fs::remove_dir_all(&root).await?;
        test_result?;
        provider_shutdown?;
        receiver_shutdown?;
        Ok(())
    }

    #[tokio::test]
    async fn production_v3_download_resumes_from_disk_and_reseeds_after_worker_restart() -> Result<()> {
        let root = std::env::temp_dir()
            .join(format!("thematrix-production-p2p-{}", uuid::Uuid::new_v4()));
        let provider_data = root.join("provider-data");
        let receiver_data = root.join("receiver-data");
        let receiver_downloads = root.join("receiver-downloads");
        let third_data = root.join("third-data");
        let third_downloads = root.join("third-downloads");
        tokio::fs::create_dir_all(&provider_data).await?;
        tokio::fs::create_dir_all(&receiver_data).await?;
        tokio::fs::create_dir_all(&receiver_downloads).await?;
        tokio::fs::create_dir_all(&third_data).await?;
        tokio::fs::create_dir_all(&third_downloads).await?;

        let plaintext = (0..(transfer::CHUNK_SIZE * 7 + 913))
            .map(|index| ((index * 31 + 17) % 251) as u8)
            .collect::<Vec<_>>();
        let digest = hex::encode(sha2::Sha256::digest(&plaintext));
        let (key, nonce_prefix) = crate::crypto::generate_transfer_material()?;
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let total_chunks = plaintext.len().max(1).div_ceil(transfer::CHUNK_SIZE) as u32;
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: transfer_id.clone(),
            origin_room_id: None,
            filename: "production-resume.bin".to_owned(),
            total_bytes: plaintext.len() as u64,
            encrypted_bytes: plaintext.len() as u64
                + total_chunks as u64 * crate::crypto::GCM_TAG_LEN as u64,
            total_chunks,
            sha256: digest,
            key_b64: STANDARD.encode(key.0),
            nonce_b64: STANDARD.encode(nonce_prefix),
            capability_b64: STANDARD.encode([0x5A_u8; 32]),
        };
        transfer::validate_file_offer(&offer)?;

        let source_path = provider_data.join("source.bin");
        tokio::fs::write(&source_path, &plaintext).await?;
        let provider_snapshot = transfer::create_downloaded_provider_snapshot(
            &provider_data,
            &offer,
            &source_path,
        ).await?;

        // Simulate a prior process having durably authenticated and checkpointed
        // the first chunk. A fresh worker must reuse it and request only the rest.
        let mut resume = resume_store::prepare(&receiver_downloads, &offer).await?;
        resume_store::write_chunk(
            &resume.partial_path,
            0,
            &plaintext[..transfer::CHUNK_SIZE],
        ).await?;
        resume.received_chunks[0] = true;
        resume.unsaved_bytes = transfer::CHUNK_SIZE as u64;
        resume_store::save_progress(&offer, &mut resume).await?;

        let provider_port = available_test_port();
        let mut receiver_port = available_test_port();
        while receiver_port == provider_port {
            receiver_port = available_test_port();
        }
        let provider = start_offline_test_worker(
            provider_port,
            provider_data.clone(),
            root.join("provider-downloads"),
        ).await?;
        let receiver = start_offline_test_worker(
            receiver_port,
            receiver_data.clone(),
            receiver_downloads.clone(),
        ).await?;
        // start_worker returns the command handle before its spawned swarm has
        // finished binding. Wait for both TCP listeners before asking either
        // worker to dial, avoiding a startup-order race in this integration test.
        wait_for_test_listener(&provider, provider_port).await?;
        wait_for_test_listener(&receiver, receiver_port).await?;

        let provider_id = load_or_create_identity(&provider_data).await?.public().to_peer_id();
        let receiver_id = load_or_create_identity(&receiver_data).await?.public().to_peer_id();
        let provider_address = format!("/ip4/127.0.0.1/tcp/{provider_port}/p2p/{provider_id}");
        let receiver_address = format!("/ip4/127.0.0.1/tcp/{receiver_port}/p2p/{receiver_id}");

        provider.add_bootstrap_address(receiver_address.clone()).await?;
        receiver.add_bootstrap_address(provider_address.clone()).await?;
        wait_for_test_peer(&provider, &receiver_id.to_string()).await?;
        wait_for_test_peer(&receiver, &provider_id.to_string()).await?;

        provider.advertise_file(offer.clone(), provider_snapshot).await?;
        let mut first_updates = receiver.subscribe_transfer_updates();
        let mut recipient_progress = provider.subscribe_remote_recipient_progress();
        receiver.download_offer(offer.clone()).await?;
        wait_for_test_download(&receiver, &offer, &mut first_updates).await?;

        // Verify that the real production workers exchange recipient progress
        // over the dedicated libp2p protocol, including the terminal update.
        let reported_progress = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                recipient_progress.changed().await.context("recipient progress closed")?;
                if let Some(update) = recipient_progress.borrow_and_update().iter()
                    .find(|u| u.transfer_id == offer.transfer_id
                        && u.recipient_peer_id == receiver_id.to_string() && u.complete).cloned() {
                    break Ok::<_, anyhow::Error>(update);
                }
            }
        })
        .await
        .context("provider did not receive the recipient completion report")??;
        assert_eq!(reported_progress.filename, offer.filename);
        assert_eq!(reported_progress.completed_bytes, offer.total_bytes);
        assert_eq!(reported_progress.total_bytes, offer.total_bytes);

        let installed = receiver_downloads.join(&offer.filename);
        let installed_bytes = tokio::fs::read(&installed).await?;
        assert_eq!(installed_bytes, plaintext, "resumed production download must match the source");
        assert_eq!(hex::encode(sha2::Sha256::digest(&installed_bytes)), offer.sha256);

        // The receiver is now a real provider. Restarting its worker must restore
        // the encrypted provider catalogue and republish the same transfer.
        receiver.shutdown().await?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let receiver = start_offline_test_worker(
            receiver_port,
            receiver_data.clone(),
            receiver_downloads.clone(),
        ).await?;
        wait_for_test_listener(&receiver, receiver_port).await?;
        assert!(receiver.seeded_files().iter().any(|file| file.transfer_id == offer.transfer_id));

        let third_port = available_test_port();
        let third = start_offline_test_worker(
            third_port,
            third_data.clone(),
            third_downloads.clone(),
        ).await?;
        wait_for_test_listener(&third, third_port).await?;
        let third_id = load_or_create_identity(&third_data).await?.public().to_peer_id();
        let restarted_receiver_id = load_or_create_identity(&receiver_data).await?.public().to_peer_id();
        let restarted_receiver_address = format!(
            "/ip4/127.0.0.1/tcp/{receiver_port}/p2p/{restarted_receiver_id}"
        );
        let third_address = format!("/ip4/127.0.0.1/tcp/{third_port}/p2p/{third_id}");
        receiver.add_bootstrap_address(third_address).await?;
        third.add_bootstrap_address(restarted_receiver_address).await?;
        wait_for_test_peer(&receiver, &third_id.to_string()).await?;
        wait_for_test_peer(&third, &restarted_receiver_id.to_string()).await?;

        let mut third_updates = third.subscribe_transfer_updates();
        third.download_offer(offer.clone()).await?;
        wait_for_test_download(&third, &offer, &mut third_updates).await?;
        let third_installed = third_downloads.join(&offer.filename);
        assert_eq!(tokio::fs::read(&third_installed).await?, plaintext);

        third.shutdown().await?;
        receiver.shutdown().await?;
        provider.shutdown().await?;
        tokio::fs::remove_dir_all(&root).await?;
        Ok(())
    }

    #[test]
    fn live_seed_inventory_pages_are_bounded_and_cover_the_catalogue_once() {
        let (start, end, next) = seed_inventory_page_bounds(130, 0);
        assert_eq!((start, end, next), (0, 64, Some(64)));
        let (start, end, next) = seed_inventory_page_bounds(130, 64);
        assert_eq!((start, end, next), (64, 128, Some(128)));
        let (start, end, next) = seed_inventory_page_bounds(130, 128);
        assert_eq!((start, end, next), (128, 130, None));
        let (start, end, next) = seed_inventory_page_bounds(130, 999);
        assert_eq!((start, end, next), (130, 130, None));
    }

    #[tokio::test]
    async fn offline_cached_room_grants_outlive_signed_lease_but_local_blocks_still_win() {
        let directory_path = std::env::temp_dir()
            .join(format!("thematrix-expired-room-offer-{}", uuid::Uuid::new_v4()));
        let mut directory = PeerDirectory::load(&directory_path).await.expect("load peer directory");
        let peer_id = libp2p::PeerId::random();
        let peer_text = peer_id.to_string();
        let room_id = "!expired-room:example.org";
        let address = format!("/ip4/203.0.113.50/tcp/4101/p2p/{peer_id}");
        assert!(directory.remember(&address, discovery::ANNOUNCEMENT_TTL_SECS));
        assert!(directory.mark_explicit_bootstrap(&peer_text));
        assert!(directory.set_room_authorization(
            &peer_text, room_id, "@peer:example.org", unix_time(),
            unix_time().saturating_add(discovery::ANNOUNCEMENT_TTL_SECS), &["kad".to_owned()],
        ));
        assert!(directory.set_active_room_id(Some(room_id)));
        let room_peers = HashSet::from([peer_id]);
        assert!(peer_has_current_room_authorization(&peer_id, &room_peers, &directory, false));
        assert!(peer_is_allowed_in_active_overlay(&peer_id, false, &HashSet::new(), &directory),
            "explicit bootstrap remains a generic route");
        let expiry = directory.records().find(|record| record.peer_id == peer_text)
            .expect("bootstrap record").expires_at;
        assert!(!peer_has_current_room_authorization_at(
            &peer_id, &room_peers, &directory, expiry, false,
        ));
        assert!(peer_has_current_room_authorization_at(
            &peer_id, &room_peers, &directory, expiry, true,
        ));
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: "expired-room-transfer".to_owned(),
            origin_room_id: Some(room_id.to_owned()),
            filename: "expired.bin".to_owned(),
            total_bytes: 1,
            encrypted_bytes: 17,
            total_chunks: 1,
            sha256: "a".repeat(64),
            key_b64: String::new(),
            nonce_b64: String::new(),
            capability_b64: String::new(),
        };
        assert!(peer_is_allowed_for_offer(
            &peer_id, &offer, false, &room_peers, &directory,
        ), "offline mode intentionally keeps the cached membership usable after the signed lease");
        let mut historical_offer = offer.clone();
        historical_offer.origin_room_id = Some("!previous-room:example.org".to_owned());
        assert!(peer_is_allowed_to_request_file(
            &peer_id, &historical_offer, false, &room_peers, &directory,
        ), "a live seed is shared to the cached selected room even when it originated in a previous room");
        assert!(directory.remember_block(&peer_text));
        assert!(!peer_has_current_room_authorization(&peer_id, &room_peers, &directory, true),
            "a stale active set must not authorize a queued inventory probe after a block");
        assert!(!peer_is_allowed_to_request_file(
            &peer_id, &historical_offer, false, &room_peers, &directory,
        ), "local blocks reject file requests regardless of offline room membership");
        let _ = tokio::fs::remove_dir_all(directory_path).await;
    }

    #[test]
    fn prearmed_relay_reservations_and_circuits_follow_the_runtime_mode_gate() {
        let enabled = Arc::new(AtomicBool::new(false));
        let mut config = relay_server_config(true, enabled.clone());
        let peer = libp2p::PeerId::random();
        let address = "/ip4/127.0.0.1/tcp/4001".parse::<Multiaddr>().unwrap();
        let now = Instant::now();

        assert!(
            !config.reservation_rate_limiters.last_mut().unwrap()
                .try_next(peer, &address, now),
            "pre-armed relay capacity must reject reservation requests while the mode gate is off"
        );
        assert!(
            !config.circuit_src_rate_limiters.last_mut().unwrap()
                .try_next(peer, &address, now),
            "pre-armed relay capacity must reject circuit requests while the mode gate is off"
        );

        enabled.store(true, Ordering::Release);
        assert!(
            config.reservation_rate_limiters.last_mut().unwrap()
                .try_next(peer, &address, Instant::now()),
            "the same live behaviour should accept reservations after offline mode enables it"
        );
        assert!(
            config.circuit_src_rate_limiters.last_mut().unwrap()
                .try_next(peer, &address, Instant::now()),
            "the same live behaviour should accept circuits after offline mode enables it"
        );

        enabled.store(false, Ordering::Release);
        assert!(!config.reservation_rate_limiters.last_mut().unwrap()
            .try_next(peer, &address, Instant::now()));
        assert!(!config.circuit_src_rate_limiters.last_mut().unwrap()
            .try_next(peer, &address, Instant::now()));
    }

    #[test]
    fn identify_relay_capability_requires_the_circuit_relay_hop_protocol() {
        assert!(identify_protocols_support_relay(&[
            relay::HOP_PROTOCOL_NAME,
        ]));
        assert!(!identify_protocols_support_relay(&[
            StreamProtocol::new("/thematrix/file-transfer/3"),
        ]));
    }

    #[test]
    fn relay_reservation_requires_hop_and_signed_opt_in_or_explicit_bootstrap() {
        let hop = [relay::HOP_PROTOCOL_NAME];
        let file_transfer = [StreamProtocol::new("/thematrix/file-transfer/3")];

        assert!(
            !identified_peer_is_relay_candidate(&hop, false, false),
            "advertising HOP alone must not enroll an ordinary room peer as a relay"
        );
        assert!(
            !identified_peer_is_relay_candidate(&file_transfer, true, false),
            "a signed relay capability is insufficient without the live HOP protocol"
        );
        assert!(identified_peer_is_relay_candidate(&hop, true, false));
        assert!(
            identified_peer_is_relay_candidate(&hop, false, true),
            "operator-added bootstrap relays remain eligible without a room capability"
        );
    }

    #[test]
    fn live_inventory_does_not_wait_for_kademlia_provider_publication() {
        let offer = seed_offer("direct-inventory-before-kad", &"f".repeat(64));
        let provided_files = HashMap::from([(
            offer.transfer_id.clone(),
            SharedFile {
                offer: offer.clone(),
                path: PathBuf::from("unpublished.snapshot"),
                download_path: None,
            },
        )]);
        assert_eq!(live_seed_offers(&provided_files).len(), 1);
    }

    #[test]
    fn reciprocal_inventory_activity_extends_probe_disconnect_grace() {
        let peer = libp2p::PeerId::random();
        let other_peer = libp2p::PeerId::random();
        let started = Instant::now();
        let mut pending = HashMap::new();

        schedule_room_seed_inventory_probe_disconnect(&mut pending, peer, started);
        let initial_deadline = started + ROOM_INVENTORY_PROBE_DRAIN_GRACE;
        assert_eq!(pending.get(&peer), Some(&initial_deadline));

        let reciprocal_activity = started + Duration::from_millis(900);
        assert!(extend_room_seed_inventory_probe_disconnect(
            &mut pending,
            &peer,
            reciprocal_activity,
        ));
        let extended_deadline = reciprocal_activity + ROOM_INVENTORY_PROBE_DRAIN_GRACE;
        assert_eq!(pending.get(&peer), Some(&extended_deadline));
        assert!(
            !extend_room_seed_inventory_probe_disconnect(
                &mut pending,
                &other_peer,
                reciprocal_activity,
            ),
            "activity from an unrelated peer must not extend this probe's deadline"
        );
    }

    #[test]
    fn inventory_probe_connections_are_retained_within_the_bounded_working_set() {
        let limit = room_peer_connection_limit();
        assert!(
            should_keep_inventory_probe_connection(false, limit + 1),
            "offline mode must retain cached room peers after their inventory probe"
        );
        assert!(
            should_keep_inventory_probe_connection(true, 1),
            "Matrix-connected mode should keep a successful peer warm while below the idle connection cap"
        );
        assert!(
            should_keep_inventory_probe_connection(true, limit),
            "the configured maximum number of idle room-peer connections may remain warm"
        );
        assert!(
            !should_keep_inventory_probe_connection(true, limit + 1),
            "Matrix-connected mode must release inventory-only peers once the idle working set is over capacity"
        );
    }

}


#[cfg(test)]
mod large_swarm_scheduling_tests {
    use super::*;

    #[test]
    fn oldest_activity_order_prioritizes_unseen_and_stale_room_peers() {
        let peers = (0..5)
            .map(|_| libp2p::PeerId::random())
            .collect::<Vec<_>>();
        let now = Instant::now();
        let last_activity = HashMap::from([
            (peers[0], now),
            (peers[1], now - Duration::from_secs(5)),
            (peers[2], now - Duration::from_secs(30)),
        ]);

        let ordered = order_peers_by_oldest_activity(peers.iter().copied(), &last_activity);
        let mut unseen = vec![peers[3], peers[4]];
        unseen.sort();

        assert_eq!(&ordered[..2], unseen.as_slice());
        assert_eq!(ordered[2], peers[2]);
        assert_eq!(ordered[3], peers[1]);
        assert_eq!(ordered[4], peers[0]);
    }

    #[test]
    fn bounded_sync_batches_make_progress_without_reselecting_recent_peers() {
        let peers = (0..128)
            .map(|_| libp2p::PeerId::random())
            .collect::<Vec<_>>();
        let mut last_activity = HashMap::new();
        let mut selected = HashSet::new();

        for _ in 0..4 {
            let batch = order_peers_by_oldest_activity(peers.iter().copied(), &last_activity)
                .into_iter()
                .take(32)
                .collect::<Vec<_>>();
            assert_eq!(batch.len(), 32);
            for peer in batch {
                assert!(selected.insert(peer), "a recent peer was selected twice before every peer received a turn");
                last_activity.insert(peer, Instant::now());
            }
        }

        assert_eq!(selected.len(), peers.len());
    }

    #[test]
    fn ten_thousand_room_peers_all_receive_a_turn_in_bounded_batches() {
        let peers = (0..10_000)
            .map(|_| libp2p::PeerId::random())
            .collect::<Vec<_>>();
        let mut last_activity = HashMap::new();
        let mut selected = HashSet::with_capacity(peers.len());

        for _ in 0..40 {
            let batch = order_peers_by_oldest_activity(peers.iter().copied(), &last_activity)
                .into_iter()
                .take(250)
                .collect::<Vec<_>>();
            assert_eq!(batch.len(), 250);
            let refreshed_at = Instant::now();
            for peer in batch {
                assert!(
                    selected.insert(peer),
                    "a previously refreshed peer was selected again before all room peers were visited",
                );
                last_activity.insert(peer, refreshed_at);
            }
        }

        assert_eq!(selected.len(), peers.len());
    }
}


#[cfg(test)]
mod room_seed_inventory_handshake_tests {
    use super::*;

    #[test]
    fn each_peer_pair_has_exactly_one_initial_inventory_initiator() {
        let first = libp2p::PeerId::random();
        let second = libp2p::PeerId::random();

        assert_ne!(first, second);
        assert_ne!(
            should_initiate_room_seed_inventory(&first, &second),
            should_initiate_room_seed_inventory(&second, &first),
            "exactly one endpoint must open the first room-inventory stream"
        );
    }

    #[test]
    fn queued_targeted_inventory_refresh_overrides_deterministic_initiator_once() {
        let local = libp2p::PeerId::random();
        let remote = libp2p::PeerId::random();
        let (preferred, nonpreferred) =
            if should_initiate_room_seed_inventory(&local, &remote) {
                (local, remote)
            } else {
                (remote, local)
            };
        let mut explicit_refreshes = HashSet::from([preferred]);
        assert!(should_request_room_seed_inventory_after_connection(
            &nonpreferred, &preferred, &mut explicit_refreshes,
        ), "queued explicit refresh must override deterministic direction");
        assert!(!should_request_room_seed_inventory_after_connection(
            &nonpreferred, &preferred, &mut explicit_refreshes,
        ), "explicit override must be consumed exactly once");
        assert!(should_request_room_seed_inventory_after_connection(
            &preferred, &nonpreferred, &mut explicit_refreshes,
        ), "automatic refresh must retain deterministic direction");
    }

    #[test]
    fn the_non_initiating_endpoint_is_the_reciprocal_requester() {
        let first = libp2p::PeerId::random();
        let second = libp2p::PeerId::random();
        let (initiator, responder) = if should_initiate_room_seed_inventory(&first, &second) {
            (first, second)
        } else {
            (second, first)
        };

        assert!(should_initiate_room_seed_inventory(&initiator, &responder));
        assert!(!should_initiate_room_seed_inventory(&responder, &initiator));

        let final_page = SeedInventoryResponse {
            offers: Vec::new(),
            next_cursor: None,
            error: None,
        };
        assert!(should_start_reciprocal_room_seed_inventory(
            &responder,
            &initiator,
            &final_page,
        ));

        let next_page = SeedInventoryResponse {
            offers: Vec::new(),
            next_cursor: Some(64),
            error: None,
        };
        assert!(!should_start_reciprocal_room_seed_inventory(
            &responder,
            &initiator,
            &next_page,
        ), "do not start the reverse exchange before pagination completes");

        let denied = SeedInventoryResponse {
            offers: Vec::new(),
            next_cursor: None,
            error: Some("not authorized".to_owned()),
        };
        assert!(!should_start_reciprocal_room_seed_inventory(
            &responder,
            &initiator,
            &denied,
        ), "an authorization error must not trigger reciprocal traffic");
    }
}
