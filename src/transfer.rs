use std::{
    collections::{HashMap, VecDeque},
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use matrix_sdk::{
    Client,
    ruma::events::room::message::{RoomMessageEventContent, SyncRoomMessageEvent},
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt}, sync::{broadcast, Mutex}};
use tracing::{info, warn};

use crate::{
    crypto::{
        GCM_TAG_LEN, TransferKey, aad_for, aad_for_file, aad_for_stream_chunk, decrypt_chunk, decrypt_file_in_place, encrypt_chunk,
        decode_key, encrypt_file_in_place, generate_file_nonce,
        generate_transfer_material, nonce_for, validate_size,
    },
    dht::DhtHandle,
    pqc::{self, PqcPublicBundle},
};

pub const PACKET_PREFIX: &str = "THEMATRIX/2 ";
pub const V3_PACKET_PREFIX: &str = "THEMATRIX/3 ";
pub const V4_PACKET_PREFIX: &str = "THEMATRIX/4 ";
pub const LEGACY_PACKET_PREFIX: &str = "THEMATRIX/1 ";
pub const CHUNK_SIZE: usize = 24 * 1024;
/// Bound resume bitmap and per-transfer metadata memory to a few MiB.
pub const MAX_P2P_V3_CHUNKS: u32 = 4_194_304;
pub const MATRIX_MAX_FILE_SIZE: usize = 512 * 1024 * 1024;
/// Legacy P2P v2 uses one whole-file buffer and therefore has a conservative
/// receive limit. New P2P v3 is streamed to disk and has a separate chunk cap.
pub const MAX_P2P_V2_FILE_SIZE: u64 = MATRIX_MAX_FILE_SIZE as u64;
pub const MAX_P2P_V2_BUFFER_BYTES: u64 = MAX_P2P_V2_FILE_SIZE + GCM_TAG_LEN as u64;
const MAX_ENCRYPTED_FILE_SIZE: usize = MATRIX_MAX_FILE_SIZE + GCM_TAG_LEN;
const MAX_CHUNKS: usize = MAX_ENCRYPTED_FILE_SIZE.div_ceil(CHUNK_SIZE);
const LEGACY_MAX_CHUNKS: usize = MATRIX_MAX_FILE_SIZE.div_ceil(CHUNK_SIZE);
const MAX_P2P_V2_CHUNKS: u64 = MAX_P2P_V2_BUFFER_BYTES.div_ceil(CHUNK_SIZE as u64);
const MAX_ACTIVE_MATRIX_TRANSFERS: usize = 8;
const MAX_MATRIX_RECEIVE_BUFFER_BYTES: u64 = MATRIX_MAX_FILE_SIZE as u64 + GCM_TAG_LEN as u64;

/// Removes an incomplete provider snapshot unless it is explicitly committed.
struct TemporarySnapshotCleanup {
    path: PathBuf,
    armed: bool,
}

impl TemporarySnapshotCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TemporarySnapshotCleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub(crate) async fn publish_provider_snapshot(
    dht: &DhtHandle,
    offer: FileOffer,
    snapshot: &Path,
    publish: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    let transfer_id = offer.transfer_id.clone();
    if let Err(error) = dht.advertise_file(offer, snapshot.to_path_buf()).await {
        // The worker normally removes failed registrations itself. This also
        // covers a worker that stopped before it received the command.
        if let Err(cleanup_error) = tokio::fs::remove_file(snapshot).await
            && cleanup_error.kind() != std::io::ErrorKind::NotFound
        {
            warn!(%cleanup_error, path = %snapshot.display(), "could not remove unregistered provider snapshot");
        }
        return Err(error).context("could not register encrypted P2P provider snapshot");
    }
    if let Err(error) = publish.await {
        dht.stop_seeding(transfer_id).await
            .with_context(|| format!("publication failed ({error:#}); provider rollback failed"))?;
        return Err(error);
    }
    Ok(())
}

/// Re-encrypt a fully verified download using its original P2P manifest so this
/// peer can serve the exact same authenticated chunks as the original provider.
/// The v3 path is streamed; legacy v2 is bounded by its existing 512 MiB limit.
pub async fn create_downloaded_provider_snapshot(
    data_dir: &Path,
    offer: &FileOffer,
    plaintext_path: &Path,
) -> Result<PathBuf> {
    validate_file_offer(offer)?;
    let metadata = tokio::fs::metadata(plaintext_path).await
        .with_context(|| format!("could not inspect completed download {}", plaintext_path.display()))?;
    if !metadata.is_file() || metadata.len() != offer.total_bytes {
        bail!("completed download length does not match its P2P manifest");
    }

    let shared_dir = data_dir.join("shared-files");
    tokio::fs::create_dir_all(&shared_dir).await
        .context("could not create encrypted provider snapshot directory")?;
    // Never interpolate a remote transfer ID into a filesystem path.
    let safe_id = hex::encode(Sha256::digest(offer.transfer_id.as_bytes()));
    let unique_id = uuid::Uuid::new_v4();
    let snapshot = shared_dir.join(format!("download-{safe_id}-{unique_id}.enc"));
    let temporary = shared_dir.join(format!(".download-{safe_id}-{unique_id}.tmp"));
    let mut output = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .await
        .context("could not create temporary encrypted provider snapshot")?;
    let mut cleanup = TemporarySnapshotCleanup::new(temporary.clone());

    match offer.protocol_version {
        2 => {
            // v2 authenticates the complete file as one AES-GCM operation. Its
            // manifest validation already enforces the bounded legacy buffer.
            let mut plaintext = tokio::fs::read(plaintext_path).await
                .context("could not read completed v2 download for seeding")?;
            if plaintext.len() as u64 != offer.total_bytes
                || hex::encode(Sha256::digest(&plaintext)) != offer.sha256
            {
                bail!("completed v2 download failed its manifest length or SHA-256 check");
            }
            let key = decode_key(&offer.key_b64)?;
            let nonce_bytes = STANDARD.decode(&offer.nonce_b64)?;
            let nonce: [u8; 12] = nonce_bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("P2P v2 file nonce must be exactly 12 bytes"))?;
            let aad = aad_for_file(
                &offer.transfer_id,
                offer.total_bytes,
                offer.encrypted_bytes,
                offer.total_chunks,
                &offer.sha256,
            );
            encrypt_file_in_place(&key, &nonce, &aad, &mut plaintext)?;
            if plaintext.len() as u64 != offer.encrypted_bytes {
                bail!("re-encrypted v2 snapshot length does not match its manifest");
            }
            output.write_all(&plaintext).await
                .context("could not write encrypted v2 provider snapshot")?;
        }
        3 | 4 => {
            // v3/v4 chunks are independently authenticated, so they can be
            // reconstructed one at a time without allocating the whole file.
            let mut source = tokio::fs::File::open(plaintext_path).await
                .context("could not open completed streaming download for seeding")?;
            let key = if offer.protocol_version == 4 {
                pqc::file_key_from_offer(offer)?
            } else {
                decode_key(&offer.key_b64)?
            };
            let prefix_bytes = STANDARD.decode(&offer.nonce_b64)?;
            let nonce_prefix: [u8; 4] = prefix_bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("P2P v3 nonce prefix must be exactly four bytes"))?;
            let mut hasher = Sha256::new();
            let mut buffer = vec![0_u8; CHUNK_SIZE];
            let mut plaintext_total = 0_u64;
            let mut encrypted_total = 0_u64;

            for index in 0..offer.total_chunks {
                let offset = (index as u64)
                    .checked_mul(CHUNK_SIZE as u64)
                    .context("provider plaintext offset overflow")?;
                let expected_len = offer.total_bytes.saturating_sub(offset)
                    .min(CHUNK_SIZE as u64) as usize;
                let mut filled = 0_usize;
                while filled < expected_len {
                    let count = source.read(&mut buffer[filled..expected_len]).await
                        .context("could not read completed v3 download chunk for seeding")?;
                    if count == 0 {
                        bail!("completed v3 download was truncated while preparing its provider snapshot");
                    }
                    filled += count;
                }

                let plaintext = &buffer[..filled];
                hasher.update(plaintext);
                plaintext_total = plaintext_total.checked_add(filled as u64)
                    .context("provider plaintext length overflow")?;
                let nonce = nonce_for(nonce_prefix, index as u64);
                let aad = aad_for_stream_chunk(
                    &offer.transfer_id,
                    offer.total_bytes,
                    offer.total_chunks,
                    &offer.sha256,
                    index,
                    filled,
                );
                let ciphertext = encrypt_chunk(&key, &nonce, &aad, plaintext)?;
                output.write_all(&ciphertext).await
                    .context("could not write encrypted v3 provider chunk")?;
                encrypted_total = encrypted_total.checked_add(ciphertext.len() as u64)
                    .context("provider ciphertext length overflow")?;
            }

            let extra = source.read(&mut buffer[..1]).await
                .context("could not verify completed v3 download length")?;
            if extra != 0
                || plaintext_total != offer.total_bytes
                || encrypted_total != offer.encrypted_bytes
                || hex::encode(hasher.finalize()) != offer.sha256
            {
                bail!("completed v3 download failed its manifest length or SHA-256 check");
            }
        }
        version => bail!("unsupported P2P transfer protocol version {version}"),
    }

    output.flush().await.context("could not flush encrypted provider snapshot")?;
    output.sync_all().await.context("could not sync encrypted provider snapshot")?;
    drop(output);
    set_private_file_permissions(&temporary)?;
    tokio::fs::rename(&temporary, &snapshot).await
        .context("could not atomically install encrypted provider snapshot")?;
    cleanup.disarm();
    Ok(snapshot)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOffer {
    #[serde(default = "default_file_offer_version")]
    pub protocol_version: u8,
    pub transfer_id: String,
    /// Local Matrix room that supplied this offer; not part of the wire manifest.
    #[serde(default)]
    pub origin_room_id: Option<String>,
    pub filename: String,
    /// Original plaintext size.
    pub total_bytes: u64,
    /// Whole-file AES-GCM ciphertext size, including its single 16-byte tag.
    pub encrypted_bytes: u64,
    pub total_chunks: u32,
    pub sha256: String,
    /// Version 2/3: Base64 file AES key. Version 4: Base64-encoded public
    /// recipient-envelope list; it never contains the v4 plaintext file key.
    pub key_b64: String,
    /// Version 2: 12-byte file nonce. Versions 3/4: 4-byte chunk nonce prefix.
    pub nonce_b64: String,
    /// Versions 2/3: public transfer capability in the room manifest.
    /// Version 4 public offer: empty. A recipient fills this in memory with
    /// Base64([file AES key || recipient capability]) only after envelope unwrap.
    pub capability_b64: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Incoming,
    Outgoing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferPhase {
    Preparing,
    Discovering,
    DiscoveryFailed,
    Transferring,
    Available,
    Unavailable,
    FallbackPending,
    Offered,
    Complete,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub transfer_id: String,
    /// Originating Matrix room for incoming message transfers.
    pub origin_room_id: Option<String>,
    pub filename: String,
    pub direction: TransferDirection,
    pub phase: TransferPhase,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    /// Number of remote Kademlia providers advertising this transfer, when known.
    pub provider_count: Option<usize>,
    /// SHA-256 digest authenticated by the receiver, when available.
    pub sha256: Option<String>,
}

// Keep enough terminal Matrix receive receipts for the bounded fallback outbox
// so a lagging DHT bridge can still recover completion acknowledgements.
const MAX_TRANSFER_STATUS_SNAPSHOT: usize = 1_024;

/// Broadcasts low-latency transfer progress while retaining a bounded latest
/// state per transfer so consumers can recover after broadcast lag.
#[derive(Clone)]
pub struct TransferUpdateHub {
    sender: broadcast::Sender<TransferProgress>,
    latest: Arc<std::sync::Mutex<VecDeque<(std::time::Instant, TransferProgress)>>>,
}

impl TransferUpdateHub {
    pub fn new(channel_capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(channel_capacity);
        Self {
            sender,
            latest: Arc::new(std::sync::Mutex::new(VecDeque::new())),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TransferProgress> {
        self.sender.subscribe()
    }

    pub fn send(
        &self,
        update: TransferProgress,
    ) -> Result<usize, broadcast::error::SendError<()>> {
        if let Ok(mut latest) = self.latest.lock() {
            let now = std::time::Instant::now();
            if let Some((updated_at, current)) = latest.iter_mut()
                .find(|(_, current)| current.transfer_id == update.transfer_id && current.direction == update.direction)
            {
                *updated_at = now;
                *current = update.clone();
            } else {
                if latest.len() >= MAX_TRANSFER_STATUS_SNAPSHOT {
                    let terminal = latest.iter().position(|(_, progress)| {
                        matches!(
                            progress.phase,
                            TransferPhase::Complete
                                | TransferPhase::Failed
                                | TransferPhase::Unavailable
                                | TransferPhase::DiscoveryFailed
                                | TransferPhase::Offered
                        )
                    });
                    if let Some(index) = terminal {
                        latest.remove(index);
                    } else {
                        latest.pop_front();
                    }
                }
                latest.push_back((now, update.clone()));
            }
        }
        self.sender
            .send(update)
            .map_err(|_| broadcast::error::SendError(()))
    }

    /// Return the current number of retained transfer rows without cloning them.
    #[cfg(feature = "swarm-stress")]
    pub fn retained_len(&self) -> usize {
        self.latest.lock().map(|latest| latest.len()).unwrap_or_default()
    }

    pub(crate) fn incoming_for(&self, id: &str) -> Option<TransferProgress> {
        self.latest.lock().ok()?.iter()
            .find(|(_, row)| row.transfer_id == id && row.direction == TransferDirection::Incoming)
            .map(|(_, row)| row.clone())
    }

    /// Return the latest retained status for one transfer without cloning the
    /// complete bounded snapshot.
    #[cfg(feature = "swarm-stress")]
    pub fn latest_for(&self, transfer_id: &str) -> Option<TransferProgress> {
        self.latest.lock().ok().and_then(|latest| {
            latest.iter()
                .filter(|(_, progress)| progress.transfer_id == transfer_id)
                .max_by_key(|(updated_at, _)| *updated_at)
                .map(|(_, progress)| progress.clone())
        })
    }

    /// Return the current bounded state ordered from oldest to newest update.
    pub fn snapshot(&self) -> Vec<(std::time::Instant, TransferProgress)> {
        let mut snapshot = self.latest.lock()
            .map(|latest| latest.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        snapshot.sort_by_key(|(updated_at, _)| *updated_at);
        snapshot
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedChunk {
    pub index: u32,
    /// A raw slice of the already-encrypted file, base64 encoded for JSON.
    /// The file nonce and single GCM tag are carried only by the manifest.
    pub ciphertext_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WirePacket {
    Manifest {
        #[serde(default = "default_file_offer_version")]
        protocol_version: u8,
        transfer_id: String,
        filename: String,
        total_bytes: u64,
        encrypted_bytes: u64,
        total_chunks: u32,
        sha256: String,
        key_b64: String,
        nonce_b64: String,
        #[serde(default)]
        p2p: bool,
        #[serde(default)]
        capability_b64: Option<String>,
    },
    ManifestV3 {
        transfer_id: String,
        filename: String,
        total_bytes: u64,
        encrypted_bytes: u64,
        total_chunks: u32,
        chunk_size: u32,
        sha256: String,
        key_b64: String,
        nonce_prefix_b64: String,
        p2p: bool,
        capability_b64: String,
    },
    /// Protocol v4 omits the shared AES key and global capability. It carries
    /// a separate X25519 + ML-KEM-768 encrypted envelope for each room peer.
    ManifestV4 {
        transfer_id: String,
        filename: String,
        total_bytes: u64,
        encrypted_bytes: u64,
        total_chunks: u32,
        chunk_size: u32,
        sha256: String,
        nonce_prefix_b64: String,
        recipient_envelopes: Vec<pqc::RecipientKeyEnvelope>,
    },
    /// Matrix recovery carries the original public v4 envelope list and original
    /// encrypted P2P chunks unchanged. Only recipients named in the manifest can
    /// unwrap the file key; this does not downgrade to a shared room key.
    MatrixFallbackV4Manifest { offer: FileOffer },
    MatrixFallbackV4Chunk {
        transfer_id: String,
        index: u32,
        ciphertext_b64: String,
    },
    MatrixFallbackV4ChunkBatch {
        transfer_id: String,
        first_index: u32,
        ciphertext_chunks_b64: Vec<String>,
    },
    Chunk {
        transfer_id: String,
        index: u32,
        ciphertext_b64: String,
    },
}

/// Protocol-v1 packets remain receive-only for existing Matrix room messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LegacyWirePacket {
    Manifest {
        transfer_id: String,
        filename: String,
        total_bytes: u64,
        total_chunks: u32,
        sha256: String,
        key_b64: String,
        nonce_prefix_b64: String,
        #[serde(default)]
        p2p: bool,
        #[serde(default)]
        capability_b64: Option<String>,
    },
    Chunk {
        transfer_id: String,
        index: u32,
        nonce_b64: String,
        ciphertext_b64: String,
    },
}

#[derive(Clone, Copy)]
enum IncomingCipher {
    WholeFile { nonce: [u8; 12] },
    LegacyChunked { nonce_prefix: [u8; 4] },
    P2pV4Chunked { nonce_prefix: [u8; 4] },
}

struct IncomingTransfer {
    transfer_id: String,
    origin_room_id: Option<String>,
    filename: String,
    total_bytes: u64,
    encrypted_bytes: u64,
    total_chunks: usize,
    expected_sha256: String,
    key: TransferKey,
    cipher: IncomingCipher,
    buffer_len: usize,
    buffer: Option<Vec<u8>>,
    received_chunks: Vec<bool>,
    received_count: usize,
    received_bytes: u64,
}

#[derive(Clone)]
pub struct PacketReceiver {
    downloads_dir: PathBuf,
    pqc_identity: Option<Arc<pqc::PqcIdentity>>,
    local_peer_id: Option<String>,
    transfers: Arc<Mutex<HashMap<String, IncomingTransfer>>>,
    reserved_bytes: Arc<AtomicU64>,
    auto_download: Arc<AtomicBool>,
    transfer_updates: TransferUpdateHub,
}

impl PacketReceiver {
    pub fn new(
        downloads_dir: PathBuf,
        auto_download: bool,
        transfer_updates: TransferUpdateHub,
    ) -> Self {
        Self {
            downloads_dir,
            pqc_identity: None,
            local_peer_id: None,
            transfers: Arc::new(Mutex::new(HashMap::new())),
            reserved_bytes: Arc::new(AtomicU64::new(0)),
            auto_download: Arc::new(AtomicBool::new(auto_download)),
            transfer_updates,
        }
    }

    /// Install this device's existing P2P identity for recipient-scoped v4
    /// Matrix recovery. The fallback manifest never carries a shared file key.
    pub fn with_pqc_identity(
        mut self,
        identity: Arc<pqc::PqcIdentity>,
        local_peer_id: String,
    ) -> Self {
        self.pqc_identity = Some(identity);
        self.local_peer_id = Some(local_peer_id);
        self
    }

    pub fn auto_download_enabled(&self) -> bool {
        self.auto_download.load(Ordering::Relaxed)
    }

    pub async fn set_auto_download(&self, enabled: bool) {
        self.auto_download.store(enabled, Ordering::Relaxed);
        if !enabled {
            // Release the reserved memory budget along with any active manifests,
            // and publish terminal progress so the UI cannot leave stale rows in
            // the "downloading" state after the user disables automatic downloads.
            let mut transfers = self.transfers.lock().await;
            let released = transfers.values()
                .map(|state| state.buffer_len as u64)
                .fold(0_u64, u64::saturating_add);
            let abandoned = transfers.values().map(|state| TransferProgress {
                transfer_id: state.transfer_id.clone(),
                origin_room_id: state.origin_room_id.clone(),
                filename: state.filename.clone(),
                direction: TransferDirection::Incoming,
                phase: TransferPhase::Failed,
                completed_bytes: state.received_bytes.min(state.total_bytes),
                total_bytes: state.total_bytes,
                provider_count: None,
                sha256: None,
            }).collect::<Vec<_>>();
            transfers.clear();
            let _ = self.reserved_bytes.try_update(
                Ordering::Relaxed,
                Ordering::Relaxed,
                |current| Some(current.saturating_sub(released)),
            );
            drop(transfers);
            for update in abandoned {
                let _ = self.transfer_updates.send(update);
            }
        }
    }

    async fn register_incoming_transfer(&self, incoming: IncomingTransfer) -> Result<bool> {
        let mut transfers = self.transfers.lock().await;
        // Recheck while holding the map lock: disabling auto-download races
        // with Matrix sync callbacks that began before the setting changed.
        if !self.auto_download_enabled() {
            return Ok(false);
        }
        if transfers.contains_key(&incoming.transfer_id) {
            return Ok(false);
        }
        if crate::download_store::find_verified_existing_file(
            &self.downloads_dir,
            &incoming.filename,
            incoming.total_bytes,
            &incoming.expected_sha256,
        ).await?.is_some() {
            // Matrix may replay a fallback request after a sender restart. If
            // this exact verified content is already installed, acknowledge
            // completion without writing another collision-suffixed copy.
            let _ = self.transfer_updates.send(TransferProgress {
                transfer_id: incoming.transfer_id.clone(),
                origin_room_id: incoming.origin_room_id.clone(),
                filename: incoming.filename.clone(),
                direction: TransferDirection::Incoming,
                phase: TransferPhase::Complete,
                completed_bytes: incoming.total_bytes,
                total_bytes: incoming.total_bytes,
                provider_count: None,
                sha256: Some(incoming.expected_sha256.clone()),
            });
            return Ok(false);
        }
        if transfers.len() >= MAX_ACTIVE_MATRIX_TRANSFERS {
            bail!("too many concurrent Matrix file transfers are already active");
        }

        let reserve = incoming.buffer_len as u64;
        let currently_reserved = self.reserved_bytes.load(Ordering::Relaxed);
        if reserve > MAX_MATRIX_RECEIVE_BUFFER_BYTES.saturating_sub(currently_reserved) {
            bail!("concurrent Matrix transfers exceed the local receive-memory budget");
        }
        self.reserved_bytes.fetch_add(reserve, Ordering::Relaxed);
        transfers.insert(incoming.transfer_id.clone(), incoming);
        Ok(true)
    }

    pub fn register(
        &self,
        client: &Client,
        allowed_senders: Arc<std::sync::RwLock<HashMap<String, bool>>>,
        active_room: Arc<std::sync::RwLock<Option<matrix_sdk::ruma::OwnedRoomId>>>,
    ) {
        let fragments = Arc::new(Mutex::new(crate::matrix_fragments::Assembler::default()));
        let receiver = self.clone();
        let own_user = client.user_id().map(ToString::to_string);

        client.add_event_handler(move |event: SyncRoomMessageEvent, room: matrix_sdk::room::Room| {
            let receiver = receiver.clone();
            let fragments = fragments.clone();
            let allowed_senders = allowed_senders.clone();
            let active_room = active_room.clone();
            let own_user = own_user.clone();
            async move {
                let selected_room = active_room.read().ok().and_then(|id| id.clone());
                if selected_room.as_deref() != Some(room.room_id()) {
                    return;
                }
                if !receiver.auto_download.load(Ordering::Relaxed) {
                    return;
                }
                if let SyncRoomMessageEvent::Original(original) = event {
                    let sender = original.sender.to_string();
                    if own_user.as_deref() == Some(sender.as_str()) {
                        return;
                    }
                    let is_allowed = allowed_senders
                        .read()
                        .map(|users| users.get(&sender).copied().unwrap_or(false))
                        .unwrap_or(false);
                    if !is_allowed {
                        return;
                    }
                    let Ok(Some(body)) = fragments.lock().await.accept(room.room_id().as_str(), &sender, original.content.body()) else { return; };
                    if let Err(error) = receiver.accept_body_from_room(
                        &body,
                        Some(room.room_id().to_string()),
                    ).await {
                        warn!(%sender, error = %error, "could not process incoming TheMatrix packet");
                    }
                }
            }
        });
    }

    #[cfg(test)]
    async fn accept_body(&self, body: &str) -> Result<()> {
        self.accept_body_from_room(body, None).await
    }

    async fn accept_body_from_room(
        &self,
        body: &str,
        origin_room_id: Option<String>,
    ) -> Result<()> {
        if !self.auto_download_enabled() {
            return Ok(());
        }
        if body.len() > 1024 * 1024 {
            bail!("TheMatrix packet exceeds the 1 MiB message limit");
        }

        if let Some(json) = body.strip_prefix(V4_PACKET_PREFIX) {
            let packet: WirePacket = serde_json::from_str(json)
                .context("invalid TheMatrix v4 packet JSON")?;
            match packet {
                WirePacket::MatrixFallbackV4Manifest { mut offer } => {
                    if offer.protocol_version != 4 || offer.total_bytes > MATRIX_MAX_FILE_SIZE as u64 {
                        bail!("invalid or oversized P2P v4 Matrix recovery manifest");
                    }
                    validate_file_offer(&offer)?;
                    let identity = self.pqc_identity.as_ref()
                        .context("recipient-scoped v4 recovery requires the local hybrid PQC identity")?;
                    let peer_id = self.local_peer_id.as_deref()
                        .context("recipient-scoped v4 recovery requires the local Peer ID")?;
                    pqc::unwrap_offer_for_device(&mut offer, identity, peer_id)
                        .context("this device is not an authorized recipient of the P2P v4 recovery manifest")?;
                    let key = pqc::file_key_from_offer(&offer)?;
                    let prefix_bytes = STANDARD.decode(&offer.nonce_b64)?;
                    let nonce_prefix: [u8; 4] = prefix_bytes.try_into()
                        .map_err(|_| anyhow::anyhow!("P2P v4 recovery nonce prefix must be four bytes"))?;
                    let chunks = usize::try_from(offer.total_chunks)
                        .context("P2P v4 recovery chunk count does not fit this platform")?;
                    if chunks == 0 || chunks > MAX_CHUNKS {
                        bail!("P2P v4 recovery chunk count exceeds the receiver limit");
                    }
                    let incoming = IncomingTransfer {
                        transfer_id: offer.transfer_id.clone(),
                        origin_room_id: origin_room_id.clone(),
                        filename: offer.filename.clone(),
                        total_bytes: offer.total_bytes,
                        encrypted_bytes: offer.encrypted_bytes,
                        total_chunks: chunks,
                        expected_sha256: offer.sha256.clone(),
                        key,
                        cipher: IncomingCipher::P2pV4Chunked { nonce_prefix },
                        buffer_len: usize::try_from(offer.total_bytes)
                            .context("P2P v4 recovery file size does not fit this platform")?,
                        buffer: None,
                        received_chunks: vec![false; chunks],
                        received_count: 0,
                        received_bytes: 0,
                    };
                    let update = TransferProgress {
                        transfer_id: offer.transfer_id.clone(),
                        origin_room_id: origin_room_id.clone(),
                        filename: offer.filename.clone(),
                        direction: TransferDirection::Incoming,
                        phase: TransferPhase::Transferring,
                        completed_bytes: 0,
                        total_bytes: offer.total_bytes,
                        provider_count: None,
                        sha256: None,
                    };
                    if self.register_incoming_transfer(incoming).await? {
                        let _ = self.transfer_updates.send(update);
                    }
                }
                WirePacket::MatrixFallbackV4Chunk { transfer_id, index, ciphertext_b64 } => {
                    let chunks = vec![(index, STANDARD.decode(ciphertext_b64)?)];
                    self.accept_v4_recovery_chunk_batch(transfer_id, chunks).await?;
                }
                WirePacket::MatrixFallbackV4ChunkBatch { transfer_id, first_index, ciphertext_chunks_b64 } => {
                    if ciphertext_chunks_b64.is_empty() || ciphertext_chunks_b64.len() > 16 {
                        bail!("P2P v4 Matrix recovery batch must contain between 1 and 16 chunks");
                    }
                    let chunks = ciphertext_chunks_b64.into_iter().enumerate()
                        .map(|(offset, encoded)| {
                            let index = first_index.checked_add(offset as u32)
                                .context("P2P v4 recovery batch chunk index overflow")?;
                            Ok((index, STANDARD.decode(encoded)?))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    self.accept_v4_recovery_chunk_batch(transfer_id, chunks).await?;
                }
                _ => return Ok(()),
            }
            return Ok(());
        }

        if let Some(json) = body.strip_prefix(PACKET_PREFIX) {
            let packet: WirePacket = serde_json::from_str(json)
                .context("invalid TheMatrix v2 packet JSON")?;
            match packet {
                WirePacket::Manifest {
                    transfer_id,
                    filename,
                    total_bytes,
                    encrypted_bytes,
                    total_chunks,
                    sha256,
                    key_b64,
                    nonce_b64,
                    p2p,
                    ..
                } => {
                    if p2p {
                        // P2P manifests are handled by the Kademlia/libp2p worker.
                        return Ok(());
                    }
                    validate_v2_manifest(total_bytes, encrypted_bytes, total_chunks)?;
                    let nonce_bytes = STANDARD.decode(nonce_b64)?;
                    let nonce: [u8; 12] = nonce_bytes
                        .try_into()
                        .map_err(|_| anyhow::anyhow!("file nonce must be exactly 12 bytes"))?;
                    let buffer_len = usize::try_from(encrypted_bytes)
                        .context("encrypted file size does not fit this platform")?;
                    let incoming = IncomingTransfer {
                        transfer_id: transfer_id.clone(),
                        origin_room_id: origin_room_id.clone(),
                        filename,
                        total_bytes,
                        encrypted_bytes,
                        total_chunks: total_chunks as usize,
                        expected_sha256: sha256,
                        key: decode_key(&key_b64)?,
                        cipher: IncomingCipher::WholeFile { nonce },
                        buffer_len,
                        buffer: None,
                        received_chunks: vec![false; total_chunks as usize],
                        received_count: 0,
                        received_bytes: 0,
                    };
                    let update = TransferProgress {
                        transfer_id: transfer_id.clone(),
                        origin_room_id: incoming.origin_room_id.clone(),
                        filename: incoming.filename.clone(),
                        direction: TransferDirection::Incoming,
                        phase: TransferPhase::Transferring,
                        completed_bytes: 0,
                        total_bytes: incoming.total_bytes,
                        provider_count: None,
                        sha256: None,
                    };
                    if self.register_incoming_transfer(incoming).await? {
                        let _ = self.transfer_updates.send(update);
                    }
                }
                WirePacket::ManifestV3 { .. } | WirePacket::ManifestV4 { .. } => {
                    // P2P v3/v4 manifests are dispatched by the DHT worker, not
                    // by the Matrix-message transfer receiver.
                    return Ok(());
                }
                WirePacket::MatrixFallbackV4Manifest { .. }
                | WirePacket::MatrixFallbackV4Chunk { .. }
                | WirePacket::MatrixFallbackV4ChunkBatch { .. } => {
                    // Recipient-scoped v4 recovery packets are accepted only
                    // under the v4 packet prefix, never the legacy v2 prefix.
                    return Ok(());
                }
                WirePacket::Chunk {
                    transfer_id,
                    index,
                    ciphertext_b64,
                } => {
                    let chunk = STANDARD.decode(ciphertext_b64)?;
                    let complete = {
                        let mut transfers = self.transfers.lock().await;
                        let Some(state) = transfers.get_mut(&transfer_id) else {
                            return Ok(());
                        };
                        let index = index as usize;
                        if index >= state.total_chunks {
                            bail!("chunk index is outside the manifest range");
                        }
                        if !matches!(state.cipher, IncomingCipher::WholeFile { .. }) {
                            bail!("protocol-v2 chunk cannot be applied to a legacy transfer");
                        }
                        let expected_len = expected_chunk_len(state.encrypted_bytes, index)?;
                        let was_received = state.received_chunks[index];
                        let chunk_len = chunk.len() as u64;
                        let complete = store_transport_chunk(state, index, chunk, expected_len)?;
                        if !was_received {
                            state.received_bytes = state.received_bytes.saturating_add(chunk_len);
                        }
                        let _ = self.transfer_updates.send(TransferProgress {
                            transfer_id: state.transfer_id.clone(),
                            filename: state.filename.clone(),
                            direction: TransferDirection::Incoming,
                            phase: TransferPhase::Transferring,
                            completed_bytes: state.received_bytes,
                            total_bytes: state.total_bytes,
                            provider_count: None,
                            origin_room_id: state.origin_room_id.clone(),
                            sha256: None,
                        });
                        if complete {
                            transfers.remove(&transfer_id)
                        } else {
                            None
                        }
                    };
                    if let Some(state) = complete {
                        self.finish_transfer(state).await?;
                    }
                }
            }
            return Ok(());
        }

        if let Some(json) = body.strip_prefix(LEGACY_PACKET_PREFIX) {
            let packet: LegacyWirePacket = serde_json::from_str(json)
                .context("invalid legacy TheMatrix packet JSON")?;
            match packet {
                LegacyWirePacket::Manifest {
                    transfer_id,
                    filename,
                    total_bytes,
                    total_chunks,
                    sha256,
                    key_b64,
                    nonce_prefix_b64,
                    p2p,
                    ..
                } => {
                    if p2p {
                        // Legacy P2P used a separate wire protocol and per-chunk
                        // encryption. New clients do not mix those packets with v2.
                        return Ok(());
                    }
                    let total_chunks = total_chunks as usize;
                    let expected_chunks = (total_bytes as usize).max(1).div_ceil(CHUNK_SIZE);
                    if total_chunks == 0 || total_chunks > LEGACY_MAX_CHUNKS
                        || total_chunks != expected_chunks
                    {
                        bail!("invalid legacy chunk count in transfer manifest");
                    }
                    if total_bytes > MATRIX_MAX_FILE_SIZE as u64 {
                        bail!("incoming transfer exceeds the local size limit");
                    }
                    let prefix_bytes = STANDARD.decode(nonce_prefix_b64)?;
                    let nonce_prefix: [u8; 4] = prefix_bytes
                        .try_into()
                        .map_err(|_| anyhow::anyhow!("legacy nonce prefix must be exactly 4 bytes"))?;
                    let buffer_len = usize::try_from(total_bytes)
                        .context("legacy file size does not fit this platform")?;
                    let incoming = IncomingTransfer {
                        transfer_id: transfer_id.clone(),
                        origin_room_id: origin_room_id.clone(),
                        filename,
                        total_bytes,
                        encrypted_bytes: total_bytes,
                        total_chunks,
                        expected_sha256: sha256,
                        key: decode_key(&key_b64)?,
                        cipher: IncomingCipher::LegacyChunked { nonce_prefix },
                        buffer_len,
                        buffer: None,
                        received_chunks: vec![false; total_chunks],
                        received_count: 0,
                        received_bytes: 0,
                    };
                    let update = TransferProgress {
                        transfer_id: transfer_id.clone(),
                        origin_room_id: incoming.origin_room_id.clone(),
                        filename: incoming.filename.clone(),
                        direction: TransferDirection::Incoming,
                        phase: TransferPhase::Transferring,
                        completed_bytes: 0,
                        total_bytes: incoming.total_bytes,
                        provider_count: None,
                        sha256: None,
                    };
                    if self.register_incoming_transfer(incoming).await? {
                        let _ = self.transfer_updates.send(update);
                    }
                }
                LegacyWirePacket::Chunk {
                    transfer_id,
                    index,
                    nonce_b64,
                    ciphertext_b64,
                } => {
                    let complete = {
                        let mut transfers = self.transfers.lock().await;
                        let Some(state) = transfers.get_mut(&transfer_id) else {
                            return Ok(());
                        };
                        let IncomingCipher::LegacyChunked { nonce_prefix } = state.cipher else {
                            bail!("legacy chunk cannot be applied to a protocol-v2 transfer");
                        };
                        let index_usize = index as usize;
                        if index_usize >= state.total_chunks {
                            bail!("legacy chunk index is outside the manifest range");
                        }
                        if state.received_chunks[index_usize] {
                            None
                        } else {
                            let nonce_bytes = STANDARD.decode(nonce_b64)?;
                            let nonce: [u8; 12] = nonce_bytes
                                .try_into()
                                .map_err(|_| anyhow::anyhow!("legacy chunk nonce must be exactly 12 bytes"))?;
                            if nonce != nonce_for(nonce_prefix, index as u64) {
                                bail!("legacy chunk nonce does not match the transfer manifest sequence");
                            }
                            let ciphertext = STANDARD.decode(ciphertext_b64)?;
                            let aad = aad_for(&transfer_id, index as u64, state.total_chunks as u32);
                            let plaintext = decrypt_chunk(&state.key, &nonce, &aad, &ciphertext)?;
                            let expected_len = expected_chunk_len(state.total_bytes, index_usize)?;
                            let was_received = state.received_chunks[index_usize];
                            let chunk_len = plaintext.len() as u64;
                            let complete = store_transport_chunk(
                                state,
                                index_usize,
                                plaintext,
                                expected_len,
                            )?;
                            if !was_received {
                                state.received_bytes = state.received_bytes.saturating_add(chunk_len);
                            }
                            let _ = self.transfer_updates.send(TransferProgress {
                                transfer_id: state.transfer_id.clone(),
                                filename: state.filename.clone(),
                                direction: TransferDirection::Incoming,
                                phase: TransferPhase::Transferring,
                                completed_bytes: state.received_bytes,
                                total_bytes: state.total_bytes,
                                provider_count: None,
                                origin_room_id: state.origin_room_id.clone(),
                                sha256: None,
                            });
                            if complete {
                                transfers.remove(&transfer_id)
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(state) = complete {
                        self.finish_transfer(state).await?;
                    }
                }
            }
            return Ok(());
        }

        Ok(())
    }

    async fn accept_v4_recovery_chunk_batch(
        &self,
        transfer_id: String,
        chunks: Vec<(u32, Vec<u8>)>,
    ) -> Result<()> {
        let complete = {
            let mut transfers = self.transfers.lock().await;
            let Some(state) = transfers.get_mut(&transfer_id) else { return Ok(()); };
            for (index, ciphertext) in chunks {
                accept_v4_matrix_recovery_chunk(state, index, &ciphertext)?;
            }
            let _ = self.transfer_updates.send(TransferProgress {
                transfer_id: state.transfer_id.clone(),
                filename: state.filename.clone(),
                direction: TransferDirection::Incoming,
                phase: TransferPhase::Transferring,
                completed_bytes: state.received_bytes,
                total_bytes: state.total_bytes,
                provider_count: None,
                origin_room_id: state.origin_room_id.clone(),
                sha256: None,
            });
            if state.received_count == state.total_chunks {
                transfers.remove(&transfer_id)
            } else {
                None
            }
        };
        if let Some(state) = complete {
            self.finish_transfer(state).await?;
        }
        Ok(())
    }

    async fn finish_transfer(&self, state: IncomingTransfer) -> Result<()> {
        let reserved_bytes = state.buffer_len as u64;
        let pending = TransferProgress {
            transfer_id: state.transfer_id.clone(),
            origin_room_id: state.origin_room_id.clone(),
            filename: state.filename.clone(),
            direction: TransferDirection::Incoming,
            phase: TransferPhase::Transferring,
            completed_bytes: state.total_bytes,
            total_bytes: state.total_bytes,
            provider_count: None,
            sha256: Some(state.expected_sha256.clone()),
        };
        let result = self.finish_transfer_inner(state).await;
        let _ = self.reserved_bytes.try_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |current| Some(current.saturating_sub(reserved_bytes)),
        );
        let mut completed = pending;
        completed.phase = if result.is_ok() {
            TransferPhase::Complete
        } else {
            TransferPhase::Failed
        };
        let _ = self.transfer_updates.send(completed);
        result
    }

    async fn finish_transfer_inner(&self, mut state: IncomingTransfer) -> Result<()> {
        if state.received_count != state.total_chunks {
            bail!("transfer was marked complete before all chunks arrived");
        }
        let mut bytes = state
            .buffer
            .take()
            .context("completed transfer has no ciphertext buffer")?;

        match state.cipher {
            IncomingCipher::WholeFile { nonce } => {
                if bytes.len() as u64 != state.encrypted_bytes {
                    bail!("reassembled ciphertext length does not match the manifest");
                }
                let aad = aad_for_file(
                    &state.transfer_id,
                    state.total_bytes,
                    state.encrypted_bytes,
                    state.total_chunks as u32,
                    &state.expected_sha256,
                );
                decrypt_file_in_place(&state.key, &nonce, &aad, &mut bytes)?;
            }
            IncomingCipher::LegacyChunked { .. } | IncomingCipher::P2pV4Chunked { .. } => {
                // Legacy and v4 recovery chunks were authenticated and decrypted
                // independently before being stored in the receive buffer.
            }
        }

        if bytes.len() as u64 != state.total_bytes {
            bail!("received file length does not match the manifest");
        }
        save_verified_bytes(
            &self.downloads_dir,
            &state.filename,
            state.total_bytes,
            &state.expected_sha256,
            bytes,
        )
        .await?;
        Ok(())
    }
}

fn default_file_offer_version() -> u8 { 2 }

pub fn parse_p2p_offer(body: &str) -> Option<FileOffer> {
    if body.len() > 1024 * 1024 {
        return None;
    }
    if let Some(json) = body.strip_prefix(V4_PACKET_PREFIX) {
        let packet = serde_json::from_str::<WirePacket>(json).ok()?;
        let offer = match packet {
            WirePacket::ManifestV4 {
                transfer_id,
                filename,
                total_bytes,
                encrypted_bytes,
                total_chunks,
                chunk_size,
                sha256,
                nonce_prefix_b64,
                recipient_envelopes,
            } if chunk_size as usize == CHUNK_SIZE => FileOffer {
                protocol_version: 4,
                transfer_id,
                origin_room_id: None,
                filename,
                total_bytes,
                encrypted_bytes,
                total_chunks,
                sha256,
                key_b64: pqc::encode_recipient_envelopes(&recipient_envelopes).ok()?,
                nonce_b64: nonce_prefix_b64,
                capability_b64: String::new(),
            },
            _ => return None,
        };
        validate_file_offer(&offer).ok()?;
        return Some(offer);
    }

    if let Some(json) = body.strip_prefix(V3_PACKET_PREFIX) {
        let packet = serde_json::from_str::<WirePacket>(json).ok()?;
        let offer = match packet {
            WirePacket::ManifestV3 {
                transfer_id, filename, total_bytes, encrypted_bytes, total_chunks,
                chunk_size, sha256, key_b64, nonce_prefix_b64, p2p: true,
                capability_b64,
            } if chunk_size as usize == CHUNK_SIZE => FileOffer {
                protocol_version: 3,
                transfer_id, origin_room_id: None, filename, total_bytes, encrypted_bytes, total_chunks,
                sha256, key_b64, nonce_b64: nonce_prefix_b64, capability_b64,
            },
            _ => return None,
        };
        validate_file_offer(&offer).ok()?;
        return Some(offer);
    }

    let json = body.strip_prefix(PACKET_PREFIX)?;
    let packet = serde_json::from_str::<WirePacket>(json).ok()?;
    let offer = match packet {
        WirePacket::Manifest {
            transfer_id,
            filename,
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256,
            key_b64,
            nonce_b64,
            protocol_version,
            p2p: true,
            capability_b64: Some(capability_b64),
        } => FileOffer {
            protocol_version,
            transfer_id,
            origin_room_id: None,
            filename,
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256,
            key_b64,
            nonce_b64,
            capability_b64,
        },
        _ => return None,
    };
    validate_file_offer(&offer).ok()?;
    Some(offer)
}

pub fn file_manifest(body: &str) -> Option<(String, u64)> {
    if body.len() > 1024 * 1024 {
        return None;
    }
    if let Some(json) = body.strip_prefix(V4_PACKET_PREFIX)
        && let WirePacket::ManifestV4 { filename, total_bytes, .. } =
            serde_json::from_str::<WirePacket>(json).ok()?
    {
        return Some((filename, total_bytes));
    }
    if let Some(json) = body.strip_prefix(V3_PACKET_PREFIX)
        && let WirePacket::ManifestV3 { filename, total_bytes, .. } =
            serde_json::from_str::<WirePacket>(json).ok()?
    {
        return Some((filename, total_bytes));
    }
    if let Some(json) = body.strip_prefix(PACKET_PREFIX)
        && let WirePacket::Manifest { filename, total_bytes, .. } =
            serde_json::from_str::<WirePacket>(json).ok()?
    {
        return Some((filename, total_bytes));
    }
    if let Some(json) = body.strip_prefix(LEGACY_PACKET_PREFIX)
        && let LegacyWirePacket::Manifest { filename, total_bytes, .. } =
            serde_json::from_str::<LegacyWirePacket>(json).ok()?
    {
        return Some((filename, total_bytes));
    }
    None
}

fn accept_v4_matrix_recovery_chunk(
    state: &mut IncomingTransfer,
    index: u32,
    ciphertext: &[u8],
) -> Result<bool> {
    let IncomingCipher::P2pV4Chunked { nonce_prefix } = state.cipher else {
        bail!("P2P v4 recovery chunk has no matching recipient-scoped manifest");
    };
    let index_usize = index as usize;
    if index_usize >= state.total_chunks {
        bail!("P2P v4 recovery chunk index is outside the manifest");
    }
    if state.received_chunks[index_usize] {
        return Ok(state.received_count == state.total_chunks);
    }
    let offset = (index as u64).checked_mul(CHUNK_SIZE as u64)
        .context("P2P v4 recovery plaintext offset overflow")?;
    let plain_len = state.total_bytes.saturating_sub(offset)
        .min(CHUNK_SIZE as u64) as usize;
    if ciphertext.len() != plain_len + GCM_TAG_LEN {
        bail!("P2P v4 recovery ciphertext chunk has an invalid length");
    }
    let nonce = nonce_for(nonce_prefix, index as u64);
    let aad = aad_for_stream_chunk(
        &state.transfer_id, state.total_bytes, state.total_chunks as u32,
        &state.expected_sha256, index, plain_len,
    );
    let plaintext = decrypt_chunk(&state.key, &nonce, &aad, ciphertext)?;
    let complete = store_transport_chunk(state, index_usize, plaintext, plain_len)?;
    state.received_bytes = state.received_bytes.saturating_add(plain_len as u64);
    Ok(complete)
}

fn store_transport_chunk(
    state: &mut IncomingTransfer,
    index: usize,
    chunk: Vec<u8>,
    expected_len: usize,
) -> Result<bool> {
    if index >= state.total_chunks {
        bail!("chunk index is outside the transfer manifest");
    }
    if chunk.len() != expected_len {
        bail!("transport chunk length does not match the manifest");
    }
    if state.received_chunks[index] {
        return Ok(state.received_count == state.total_chunks);
    }

    if state.buffer.is_none() {
        // Allocate the ciphertext exactly once, lazily on the first valid
        // chunk. Later chunks copy into their final offsets rather than being
        // retained as separate Vecs and flattened into another 512 MiB buffer.
        state.buffer = Some(vec![0_u8; state.buffer_len]);
    }
    let offset = index
        .checked_mul(CHUNK_SIZE)
        .context("transport chunk offset overflow")?;
    let end = offset
        .checked_add(chunk.len())
        .context("transport chunk end offset overflow")?;
    let buffer = state
        .buffer
        .as_mut()
        .context("ciphertext receive buffer was not allocated")?;
    let destination = buffer
        .get_mut(offset..end)
        .context("transport chunk exceeds the manifest ciphertext length")?;
    destination.copy_from_slice(&chunk);

    state.received_chunks[index] = true;
    state.received_count += 1;
    Ok(state.received_count == state.total_chunks)
}

fn validate_v2_manifest(total_bytes: u64, encrypted_bytes: u64, total_chunks: u32) -> Result<()> {
    if total_bytes > MATRIX_MAX_FILE_SIZE as u64 {
        bail!("incoming Matrix transfer exceeds the local size limit");
    }
    let expected_encrypted = total_bytes
        .checked_add(GCM_TAG_LEN as u64)
        .context("encrypted file size overflow")?;
    if encrypted_bytes != expected_encrypted {
        bail!("encrypted file length does not match the plaintext length and GCM tag");
    }
    let expected_chunks = encrypted_bytes.div_ceil(CHUNK_SIZE as u64);
    if total_chunks == 0
        || total_chunks as usize > MAX_CHUNKS
        || total_chunks as u64 != expected_chunks
    {
        bail!("invalid ciphertext chunk count in transfer manifest");
    }
    Ok(())
}

fn validate_p2p_manifest(total_bytes: u64, encrypted_bytes: u64, total_chunks: u32) -> Result<()> {
    if total_bytes > MAX_P2P_V2_FILE_SIZE {
        bail!("legacy P2P v2 exceeds its safe whole-file memory-buffer limit");
    }
    let expected_encrypted = total_bytes
        .checked_add(GCM_TAG_LEN as u64)
        .context("encrypted P2P file size overflow")?;
    if encrypted_bytes != expected_encrypted {
        bail!("encrypted P2P file length does not match the plaintext length and GCM tag");
    }
    let expected_chunks = encrypted_bytes.div_ceil(CHUNK_SIZE as u64);
    if total_chunks == 0
        || total_chunks as u64 > MAX_P2P_V2_CHUNKS
        || total_chunks as u64 != expected_chunks
    {
        bail!("invalid P2P ciphertext chunk count in transfer manifest");
    }
    Ok(())
}

fn expected_chunk_len(encrypted_bytes: u64, index: usize) -> Result<usize> {
    let offset = (index as u64)
        .checked_mul(CHUNK_SIZE as u64)
        .context("ciphertext chunk offset overflow")?;
    let remaining = encrypted_bytes
        .checked_sub(offset)
        .context("ciphertext chunk index is outside the manifest range")?;
    Ok(remaining.min(CHUNK_SIZE as u64) as usize)
}

fn validate_p2p_size(size: u64) -> Result<()> {
    if size > MAX_P2P_V2_FILE_SIZE {
        bail!("legacy P2P v2 exceeds its safe whole-file memory-buffer limit");
    }
    Ok(())
}

pub fn validate_file_offer(offer: &FileOffer) -> Result<()> {
    let _ = usize::try_from(offer.total_bytes)
        .context("P2P file size does not fit this platform")?;
    match offer.protocol_version {
        2 => validate_p2p_manifest(offer.total_bytes, offer.encrypted_bytes, offer.total_chunks)?,
        3 | 4 => validate_p2p_manifest_v3(offer.total_bytes, offer.encrypted_bytes, offer.total_chunks)?,
        version => bail!("unsupported P2P transfer protocol version {version}"),
    }
    if offer.sha256.len() != 64 || !offer.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("file offer contains an invalid SHA-256 digest");
    }
    if offer.protocol_version == 4 {
        pqc::decode_recipient_envelopes(&offer.key_b64)?;
        let local_secrets = STANDARD.decode(&offer.capability_b64)?;
        if !local_secrets.is_empty() && local_secrets.len() != 64 {
            bail!("locally unwrapped P2P v4 secrets must contain exactly 64 bytes");
        }
    } else {
        let _ = decode_key(&offer.key_b64)?;
        let capability = STANDARD.decode(&offer.capability_b64)?;
        if capability.len() != 32 {
            bail!("P2P transfer capability must be exactly 32 bytes");
        }
    }
    let nonce = STANDARD.decode(&offer.nonce_b64)?;
    let expected_nonce_len = if offer.protocol_version == 2 { 12 } else { 4 };
    if nonce.len() != expected_nonce_len {
        bail!("P2P nonce material has an invalid length for its protocol version");
    }
    Ok(())
}

fn validate_p2p_manifest_v3(total_bytes: u64, encrypted_bytes: u64, total_chunks: u32) -> Result<()> {
    let expected_chunks = total_bytes.max(1).div_ceil(CHUNK_SIZE as u64);
    let expected_encrypted = total_bytes
        .checked_add(expected_chunks.checked_mul(GCM_TAG_LEN as u64)
            .context("encrypted P2P size overflow")?)
        .context("encrypted P2P size overflow")?;
    if total_chunks == 0
        || total_chunks > MAX_P2P_V3_CHUNKS
        || total_chunks as u64 != expected_chunks
        || encrypted_bytes != expected_encrypted
    {
        bail!("invalid streaming P2P manifest lengths");
    }
    Ok(())
}

pub fn p2p_chunk_bounds(offer: &FileOffer, index: u32) -> Result<(u64, usize, usize)> {
    if index >= offer.total_chunks {
        bail!("P2P chunk index is outside the manifest");
    }
    if offer.protocol_version == 2 {
        let offset = (index as u64).checked_mul(CHUNK_SIZE as u64)
            .context("ciphertext offset overflow")?;
        let encrypted_len = expected_chunk_len(offer.encrypted_bytes, index as usize)?;
        return Ok((offset, encrypted_len, encrypted_len));
    }
    if !matches!(offer.protocol_version, 3 | 4) {
        bail!("unsupported P2P transfer protocol version {}", offer.protocol_version);
    }
    let plain_offset = (index as u64).checked_mul(CHUNK_SIZE as u64)
        .context("plaintext offset overflow")?;
    let plain_len = offer.total_bytes.saturating_sub(plain_offset)
        .min(CHUNK_SIZE as u64) as usize;
    let offset = (index as u64).checked_mul((CHUNK_SIZE + GCM_TAG_LEN) as u64)
        .context("encrypted chunk offset overflow")?;
    Ok((offset, plain_len + GCM_TAG_LEN, plain_len))
}

pub fn decrypt_p2p_chunk(offer: &FileOffer, index: u32, ciphertext: &[u8]) -> Result<Vec<u8>> {
    if !matches!(offer.protocol_version, 3 | 4) {
        bail!("per-chunk decryption is only valid for P2P protocol v3 or v4");
    }
    let (_, expected_encrypted, plaintext_len) = p2p_chunk_bounds(offer, index)?;
    if ciphertext.len() != expected_encrypted {
        bail!("encrypted P2P chunk length does not match its manifest");
    }
    let prefix_bytes = STANDARD.decode(&offer.nonce_b64)?;
    let prefix: [u8; 4] = prefix_bytes.try_into()
        .map_err(|_| anyhow::anyhow!("P2P nonce prefix must be exactly four bytes"))?;
    let key = if offer.protocol_version == 4 {
        pqc::file_key_from_offer(offer)?
    } else {
        decode_key(&offer.key_b64)?
    };
    let nonce = nonce_for(prefix, index as u64);
    let aad = aad_for_stream_chunk(
        &offer.transfer_id, offer.total_bytes, offer.total_chunks, &offer.sha256,
        index, plaintext_len,
    );
    decrypt_chunk(&key, &nonce, &aad, ciphertext)
}

/// Build a transport chunk from bytes that have already passed through the
/// single whole-file AES-GCM operation, or from one independently authenticated v3 chunk.
pub fn encrypted_offer_chunk(
    offer: &FileOffer,
    index: u32,
    ciphertext_slice: &[u8],
) -> Result<EncryptedChunk> {
    if index >= offer.total_chunks {
        bail!("requested ciphertext chunk is outside the file manifest");
    }
    let (_, expected, _) = p2p_chunk_bounds(offer, index)?;
    if ciphertext_slice.len() != expected {
        bail!("provider read an incomplete ciphertext slice");
    }
    Ok(EncryptedChunk {
        index,
        ciphertext_b64: STANDARD.encode(ciphertext_slice),
    })
}

/// Validate a P2P response chunk and return its ciphertext bytes without
/// decrypting it. Authentication is performed once after the complete file
/// ciphertext has been reassembled.
pub fn validate_offer_chunk(offer: &FileOffer, chunk: &EncryptedChunk) -> Result<Vec<u8>> {
    if chunk.index >= offer.total_chunks {
        bail!("provider returned a chunk index outside the file manifest");
    }
    let ciphertext = STANDARD.decode(&chunk.ciphertext_b64)?;
    let (_, expected, _) = p2p_chunk_bounds(offer, chunk.index)?;
    if ciphertext.len() != expected {
        bail!("provider returned a ciphertext chunk with an invalid length");
    }
    Ok(ciphertext)
}

#[allow(dead_code)]
pub async fn send_file_p2p_v2(
    client: &Client,
    room_id: &matrix_sdk::ruma::RoomId,
    file_path: &Path,
    data_dir: &Path,
    dht: &DhtHandle,
    updates: &TransferUpdateHub,
) -> Result<String> {
    // Reject unsupported sizes before reading the file into memory. Check again
    // after reading in case the source changes between metadata and read.
    let source_size = tokio::fs::metadata(file_path)
        .await
        .with_context(|| format!("could not inspect {}", file_path.display()))?
        .len();
    validate_p2p_size(source_size)?;
    let _ = usize::try_from(source_size)
        .context("P2P file size does not fit this platform")?;
    let mut bytes = tokio::fs::read(file_path)
        .await
        .with_context(|| format!("could not read {}", file_path.display()))?;
    validate_p2p_size(bytes.len() as u64)?;
    let room = client
        .get_room(room_id)
        .context("selected Matrix room is not available")?;
    room.enable_encryption().await.context("could not enable Matrix room encryption")?;

    let filename = file_path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("shared-file.bin")
        .to_owned();
    let total_bytes = bytes.len() as u64;
    let digest = hex::encode(Sha256::digest(&bytes));
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let _ = updates.send(TransferProgress {
        transfer_id: transfer_id.clone(),
        filename: filename.clone(),
        direction: TransferDirection::Outgoing,
        phase: TransferPhase::Preparing,
        completed_bytes: 0,
        total_bytes,
        provider_count: None,
        origin_room_id: None,
        sha256: None,
    });
    let (key, _) = generate_transfer_material()?;
    let nonce = generate_file_nonce()?;
    let encrypted_bytes = total_bytes + GCM_TAG_LEN as u64;
    let total_chunks = u32::try_from(encrypted_bytes.div_ceil(CHUNK_SIZE as u64))
        .context("file requires more transport chunks than the protocol can represent")?;
    let aad = aad_for_file(
        &transfer_id,
        total_bytes,
        encrypted_bytes,
        total_chunks,
        &digest,
    );
    encrypt_file_in_place(&key, &nonce, &aad, &mut bytes)?;
    if bytes.len() as u64 != encrypted_bytes {
        bail!("AES-256-GCM produced an unexpected ciphertext length");
    }

    let mut capability = [0_u8; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut capability)
        .context("secure random source failed while creating P2P transfer capability")?;

    let offer = FileOffer {
        protocol_version: 2,
        transfer_id: transfer_id.clone(),
        origin_room_id: None,
        filename,
        total_bytes,
        encrypted_bytes,
        total_chunks,
        sha256: digest.clone(),
        key_b64: STANDARD.encode(key.0),
        nonce_b64: STANDARD.encode(nonce),
        capability_b64: STANDARD.encode(capability),
    };
    validate_file_offer(&offer)?;

    // Cache the exact ciphertext stream whose plaintext digest was announced.
    // Providers only read/slice this immutable ciphertext; they never encrypt
    // 24 KiB pieces independently.
    let shared_dir = data_dir.join("shared-files");
    tokio::fs::create_dir_all(&shared_dir).await?;
    let cache_path = shared_dir.join(format!("{}-{}.enc", offer.sha256, offer.transfer_id));
    let temporary_path = shared_dir.join(format!(".{}-{}.tmp", offer.sha256, offer.transfer_id));
    let mut output = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary_path)
        .await
        .context("could not create temporary encrypted P2P snapshot")?;
    let mut cleanup = TemporarySnapshotCleanup::new(temporary_path.clone());
    output.write_all(&bytes).await.context("could not write encrypted P2P snapshot")?;
    output.flush().await.context("could not flush encrypted P2P snapshot")?;
    output.sync_all().await.context("could not sync encrypted P2P snapshot")?;
    drop(output);
    set_private_file_permissions(&temporary_path)?;
    tokio::fs::rename(&temporary_path, &cache_path).await
        .context("could not atomically install encrypted P2P snapshot")?;
    cleanup.disarm();


    let manifest = WirePacket::Manifest {
        protocol_version: 2,
        transfer_id: offer.transfer_id.clone(),
        filename: offer.filename.clone(),
        total_bytes: offer.total_bytes,
        encrypted_bytes: offer.encrypted_bytes,
        total_chunks: offer.total_chunks,
        sha256: offer.sha256.clone(),
        key_b64: offer.key_b64.clone(),
        nonce_b64: offer.nonce_b64.clone(),
        p2p: true,
        capability_b64: Some(offer.capability_b64.clone()),
    };
    publish_provider_snapshot(dht, offer.clone(), &cache_path, send_packet(&room, &manifest)).await?;
    let _ = updates.send(TransferProgress {
        transfer_id: offer.transfer_id.clone(),
        filename: offer.filename.clone(),
        direction: TransferDirection::Outgoing,
        phase: TransferPhase::Offered,
        completed_bytes: 0,
        total_bytes,
        provider_count: None,
        origin_room_id: None,
        sha256: None,
    });
    info!(digest = %digest, encrypted_bytes, "published whole-file encrypted P2P manifest to the Matrix room");
    Ok(digest)
}

/// New P2P sends use independently authenticated 24 KiB chunks. Source
/// hashing, encryption, and provider snapshot creation are streaming: memory
/// use is bounded by a small number of chunks rather than file size.
pub async fn send_file_p2p(
    client: &Client,
    room_id: &matrix_sdk::ruma::RoomId,
    file_path: &Path,
    data_dir: &Path,
    dht: &DhtHandle,
    recipients: &[(String, PqcPublicBundle)],
    updates: &TransferUpdateHub,
) -> Result<String> {
    let metadata = tokio::fs::metadata(file_path).await
        .with_context(|| format!("could not inspect {}", file_path.display()))?;
    let total_bytes = metadata.len();
    let total_chunks_u64 = total_bytes.max(1).div_ceil(CHUNK_SIZE as u64);
    let total_chunks = u32::try_from(total_chunks_u64)
        .context("file requires more chunks than the P2P protocol can represent")?;
    if total_chunks > MAX_P2P_V3_CHUNKS {
        bail!("P2P v3 transfer exceeds the configured {}-chunk safety limit (~96 GiB)", MAX_P2P_V3_CHUNKS);
    }
    let encrypted_bytes = total_bytes
        .checked_add(total_chunks_u64.checked_mul(GCM_TAG_LEN as u64)
            .context("encrypted file size overflow")?)
        .context("encrypted file size overflow")?;
    let room = client.get_room(room_id).context("selected Matrix room is not available")?;
    room.enable_encryption().await.context("could not enable Matrix room encryption")?;
    let filename = file_path.file_name().and_then(OsStr::to_str)
        .unwrap_or("shared-file.bin").to_owned();
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let _ = updates.send(TransferProgress {
        transfer_id: transfer_id.clone(), filename: filename.clone(),
        direction: TransferDirection::Outgoing, phase: TransferPhase::Preparing,
        completed_bytes: 0, total_bytes,
        provider_count: None,
        origin_room_id: None,
        sha256: None,
    });

    // First pass computes the final plaintext digest without retaining the file.
    let mut source = tokio::fs::File::open(file_path).await
        .with_context(|| format!("could not open {}", file_path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; CHUNK_SIZE];
    let mut hashed_bytes = 0_u64;
    loop {
        let count = source.read(&mut buffer).await
            .with_context(|| format!("could not hash {}", file_path.display()))?;
        if count == 0 { break; }
        hashed_bytes = hashed_bytes.checked_add(count as u64)
            .context("source file length overflow")?;
        hasher.update(&buffer[..count]);
    }
    if hashed_bytes != total_bytes {
        bail!("source file changed while it was being hashed");
    }
    let digest = hex::encode(hasher.finalize());

    if recipients.is_empty() || recipients.len() > pqc::MAX_RECIPIENT_ENVELOPES {
        bail!(
            "PQC file sharing requires between 1 and {} currently authorized recipient devices",
            pqc::MAX_RECIPIENT_ENVELOPES,
        );
    }
    let (key, nonce_prefix) = generate_transfer_material()?;
    let mut capability = [0_u8; 32];
    rand::rngs::OsRng.try_fill_bytes(&mut capability)
        .context("secure random source failed while creating recipient P2P capability")?;

    let mut recipient_envelopes = Vec::with_capacity(recipients.len());
    for (peer_id, public_bundle) in recipients {
        let context = pqc::FileEnvelopeContext {
            transfer_id: &transfer_id,
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256: &digest,
            nonce_prefix,
            recipient_peer_id: peer_id,
        };
        recipient_envelopes.push(pqc::create_recipient_envelope(
            &context,
            public_bundle,
            &key.0,
            &capability,
        )?);
    }
    let envelope_list_b64 = pqc::encode_recipient_envelopes(&recipient_envelopes)?;
    let offer = FileOffer {
        protocol_version: 4,
        transfer_id: transfer_id.clone(),
        origin_room_id: None,
        filename: filename.clone(),
        total_bytes,
        encrypted_bytes,
        total_chunks,
        sha256: digest.clone(),
        // v4 stores the public recipient-envelope list here. The AES file key
        // and recipient capability are never put in the room-visible offer.
        key_b64: envelope_list_b64,
        nonce_b64: STANDARD.encode(nonce_prefix),
        capability_b64: String::new(),
    };
    validate_file_offer(&offer)?;

    let shared_dir = data_dir.join("shared-files");
    tokio::fs::create_dir_all(&shared_dir).await?;
    let cache_path = shared_dir.join(format!("{}-{}.enc", offer.sha256, offer.transfer_id));
    let temporary_path = shared_dir.join(format!(".{}-{}.tmp", offer.sha256, offer.transfer_id));
    let mut input = tokio::fs::File::open(file_path).await
        .with_context(|| format!("could not reopen {}", file_path.display()))?;
    let mut output = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary_path)
        .await
        .context("could not create temporary encrypted P2P snapshot")?;
    let mut cleanup = TemporarySnapshotCleanup::new(temporary_path.clone());
    let mut encrypt_hasher = Sha256::new();
    let mut encrypted_total = 0_u64;
    let mut plaintext_total = 0_u64;

    for index in 0..total_chunks {
        let mut filled = 0_usize;
        while filled < CHUNK_SIZE {
            let count = input.read(&mut buffer[filled..]).await
                .with_context(|| format!("could not read {}", file_path.display()))?;
            if count == 0 { break; }
            filled += count;
        }
        if filled == 0 && !(total_bytes == 0 && index == 0) {
            bail!("source file was truncated while it was being encrypted");
        }
        let plaintext = &buffer[..filled];
        encrypt_hasher.update(plaintext);
        plaintext_total = plaintext_total.checked_add(filled as u64)
            .context("source file length overflow")?;
        let nonce = nonce_for(nonce_prefix, index as u64);
        let aad = aad_for_stream_chunk(
            &offer.transfer_id, total_bytes, total_chunks, &digest, index, filled,
        );
        let ciphertext = encrypt_chunk(&key, &nonce, &aad, plaintext)?;
        output.write_all(&ciphertext).await
            .context("could not write encrypted P2P snapshot chunk")?;
        encrypted_total = encrypted_total.checked_add(ciphertext.len() as u64)
            .context("encrypted file length overflow")?;
        let _ = updates.send(TransferProgress {
            transfer_id: transfer_id.clone(), filename: filename.clone(),
            direction: TransferDirection::Outgoing, phase: TransferPhase::Preparing,
            completed_bytes: plaintext_total, total_bytes,
            provider_count: None,
            origin_room_id: None,
            sha256: None,
        });
    }
    let extra = input.read(&mut buffer[..1]).await
        .context("could not verify source file length after encryption")?;
    if extra != 0 || plaintext_total != total_bytes || encrypted_total != encrypted_bytes
        || hex::encode(encrypt_hasher.finalize()) != digest
    {
        bail!("source file changed while the encrypted P2P snapshot was being created");
    }
    output.flush().await.context("could not flush encrypted P2P snapshot")?;
    output.sync_all().await.context("could not sync encrypted P2P snapshot")?;
    drop(output);
    set_private_file_permissions(&temporary_path)?;
    tokio::fs::rename(&temporary_path, &cache_path).await
        .context("could not atomically install encrypted P2P snapshot")?;
    cleanup.disarm();

    let manifest = WirePacket::ManifestV4 {
        transfer_id: offer.transfer_id.clone(),
        filename: offer.filename.clone(),
        total_bytes: offer.total_bytes,
        encrypted_bytes: offer.encrypted_bytes,
        total_chunks: offer.total_chunks,
        chunk_size: CHUNK_SIZE as u32,
        sha256: offer.sha256.clone(),
        nonce_prefix_b64: offer.nonce_b64.clone(),
        recipient_envelopes,
    };
    publish_provider_snapshot(dht, offer.clone(), &cache_path, send_packet_v4(&room, &manifest)).await?;
    let _ = updates.send(TransferProgress {
        transfer_id: offer.transfer_id.clone(), filename: offer.filename.clone(),
        direction: TransferDirection::Outgoing, phase: TransferPhase::Offered,
        completed_bytes: total_bytes, total_bytes,
        provider_count: None,
        origin_room_id: None,
        sha256: None,
    });
    info!(digest = %digest, total_bytes, encrypted_bytes, recipients = recipients.len(), "published hybrid-PQC P2P v4 manifest");
    Ok(digest)
}

/// Reconstruct an immutable P2P v2/v3 encrypted snapshot as a verified
/// plaintext temporary file for Matrix fallback. Matrix currently has a 512 MiB
/// cap, so larger P2P offers must stay on the P2P data plane.
pub async fn materialize_p2p_snapshot(
    data_dir: &Path,
    offer: &FileOffer,
    snapshot: &Path,
) -> Result<PathBuf> {
    validate_file_offer(offer)?;
    if offer.protocol_version == 4 {
        bail!("P2P v4 uses recipient-specific hybrid PQC envelopes and cannot be downgraded to the shared-key Matrix fallback");
    }
    if offer.total_bytes > MATRIX_MAX_FILE_SIZE as u64 {
        bail!("Matrix fallback supports files up to 512 MiB; this P2P offer is larger");
    }
    let metadata = tokio::fs::metadata(snapshot).await
        .context("could not inspect encrypted P2P snapshot for Matrix fallback")?;
    if metadata.len() != offer.encrypted_bytes {
        bail!("encrypted P2P snapshot length does not match its manifest");
    }

    let fallback_dir = data_dir.join("fallback-tmp")
        .join(uuid::Uuid::new_v4().to_string());
    tokio::fs::create_dir_all(&fallback_dir).await
        .context("could not create temporary Matrix fallback directory")?;
    let safe_name = Path::new(&offer.filename)
        .file_name().and_then(OsStr::to_str)
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .unwrap_or("fallback.bin");
    let plaintext_path = fallback_dir.join(safe_name);

    let result: Result<()> = async {
        let mut output = tokio::fs::File::create(&plaintext_path).await
            .context("could not create temporary Matrix fallback plaintext")?;
        let mut hasher = Sha256::new();
        let mut written = 0_u64;

        if offer.protocol_version == 3 {
            let mut input = tokio::fs::File::open(snapshot).await
                .context("could not open encrypted P2P v3 snapshot")?;
            for index in 0..offer.total_chunks {
                let (_, encrypted_len, plaintext_len) = p2p_chunk_bounds(offer, index)?;
                let mut ciphertext = vec![0_u8; encrypted_len];
                input.read_exact(&mut ciphertext).await
                    .context("encrypted P2P v3 snapshot is truncated")?;
                let plaintext = decrypt_p2p_chunk(offer, index, &ciphertext)?;
                if plaintext.len() != plaintext_len {
                    bail!("decrypted P2P v3 chunk length does not match its manifest");
                }
                output.write_all(&plaintext).await
                    .context("could not write temporary Matrix fallback chunk")?;
                hasher.update(&plaintext);
                written = written.checked_add(plaintext.len() as u64)
                    .context("Matrix fallback plaintext length overflow")?;
            }
            let mut extra = [0_u8; 1];
            if input.read(&mut extra).await? != 0 {
                bail!("encrypted P2P v3 snapshot contains trailing data");
            }
        } else {
            let mut ciphertext = tokio::fs::read(snapshot).await
                .context("could not read encrypted P2P v2 snapshot")?;
            if ciphertext.len() as u64 != offer.encrypted_bytes {
                bail!("encrypted P2P v2 snapshot length does not match its manifest");
            }
            let key = decode_key(&offer.key_b64)?;
            let nonce_bytes = STANDARD.decode(&offer.nonce_b64)?;
            let nonce: [u8; 12] = nonce_bytes.try_into()
                .map_err(|_| anyhow::anyhow!("P2P v2 file nonce must be 12 bytes"))?;
            let aad = aad_for_file(
                &offer.transfer_id, offer.total_bytes, offer.encrypted_bytes,
                offer.total_chunks, &offer.sha256,
            );
            decrypt_file_in_place(&key, &nonce, &aad, &mut ciphertext)?;
            if ciphertext.len() as u64 != offer.total_bytes {
                bail!("decrypted P2P v2 snapshot length does not match its manifest");
            }
            hasher.update(&ciphertext);
            written = ciphertext.len() as u64;
            output.write_all(&ciphertext).await
                .context("could not write temporary Matrix fallback plaintext")?;
        }

        output.flush().await.context("could not flush temporary Matrix fallback plaintext")?;
        output.sync_all().await.context("could not sync temporary Matrix fallback plaintext")?;
        if written != offer.total_bytes || hex::encode(hasher.finalize()) != offer.sha256 {
            bail!("P2P snapshot failed plaintext length or SHA-256 verification");
        }
        set_private_file_permissions(&plaintext_path)?;
        Ok(())
    }.await;

    if let Err(error) = result {
        let _ = tokio::fs::remove_dir_all(&fallback_dir).await;
        return Err(error);
    }
    Ok(plaintext_path)
}

pub async fn remove_materialized_fallback(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = tokio::fs::remove_dir_all(parent).await;
    }
}

pub async fn save_verified_offer(
    downloads_dir: &Path,
    offer: &FileOffer,
    mut encrypted: Vec<u8>,
) -> Result<PathBuf> {
    validate_file_offer(offer)?;
    if encrypted.len() as u64 != offer.encrypted_bytes {
        bail!("reassembled P2P ciphertext length does not match the manifest");
    }

    let key = decode_key(&offer.key_b64)?;
    let nonce_bytes = STANDARD.decode(&offer.nonce_b64)?;
    let nonce: [u8; 12] = nonce_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("file nonce must be exactly 12 bytes"))?;
    let aad = aad_for_file(
        &offer.transfer_id,
        offer.total_bytes,
        offer.encrypted_bytes,
        offer.total_chunks,
        &offer.sha256,
    );
    decrypt_file_in_place(&key, &nonce, &aad, &mut encrypted)?;
    if encrypted.len() as u64 != offer.total_bytes {
        bail!("decrypted P2P file length does not match the manifest");
    }
    save_verified_bytes(
        downloads_dir,
        &offer.filename,
        offer.total_bytes,
        &offer.sha256,
        encrypted,
    )
    .await
}

async fn save_verified_bytes(
    downloads_dir: &Path,
    filename: &str,
    total_bytes: u64,
    expected_sha256: &str,
    bytes: Vec<u8>,
) -> Result<PathBuf> {
    if bytes.len() as u64 != total_bytes {
        bail!("received file length does not match the manifest");
    }
    let digest = hex::encode(Sha256::digest(&bytes));
    if digest != expected_sha256 {
        bail!("file SHA-256 does not match the manifest");
    }

    tokio::fs::create_dir_all(downloads_dir).await?;
    // The unique temporary file is installed only after full authentication,
    // plaintext-length validation, and SHA-256 verification. The installer
    // reserves the final name without replacing concurrent downloads.
    let temporary = downloads_dir.join(format!(".thematrix-{}.part", uuid::Uuid::new_v4()));
    tokio::fs::write(&temporary, &bytes).await?;
    set_private_file_permissions(&temporary)?;
    let temporary_file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&temporary)
        .await
        .context("could not open verified temporary download for synchronization")?;
    temporary_file.sync_all().await
        .context("could not sync verified temporary download before installation")?;
    let output = crate::download_store::install_verified_file(
        &temporary,
        downloads_dir,
        filename,
        &digest,
    ).await?;
    info!(path = %output.display(), "received, authenticated, and saved file transfer");
    Ok(output)
}

pub async fn send_file(
    client: &Client,
    room_id: &matrix_sdk::ruma::RoomId,
    file_path: &Path,
    updates: &TransferUpdateHub,
) -> Result<String> {
    send_file_with_transfer_id(
        client,
        room_id,
        file_path,
        uuid::Uuid::new_v4().to_string(),
        updates,
    ).await
}

pub async fn send_file_with_transfer_id(
    client: &Client,
    room_id: &matrix_sdk::ruma::RoomId,
    file_path: &Path,
    transfer_id: String,
    updates: &TransferUpdateHub,
) -> Result<String> {
    let mut bytes = tokio::fs::read(file_path)
        .await
        .with_context(|| format!("could not read {}", file_path.display()))?;
    validate_size(bytes.len(), MATRIX_MAX_FILE_SIZE)?;
    let room = client
        .get_room(room_id)
        .context("selected Matrix room is not available in this client")?;
    room.enable_encryption().await.context("could not enable Matrix room encryption")?;

    let filename = file_path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("shared-file.bin")
        .to_owned();
    let total_bytes = bytes.len() as u64;
    let digest = hex::encode(Sha256::digest(&bytes));
    let _ = updates.send(TransferProgress {
        transfer_id: transfer_id.clone(),
        filename: filename.clone(),
        direction: TransferDirection::Outgoing,
        phase: TransferPhase::Preparing,
        completed_bytes: 0,
        total_bytes,
        provider_count: None,
        origin_room_id: None,
        sha256: None,
    });
    let (key, _) = generate_transfer_material()?;
    let nonce = generate_file_nonce()?;
    let encrypted_bytes = total_bytes + GCM_TAG_LEN as u64;
    let total_chunks = u32::try_from(encrypted_bytes.div_ceil(CHUNK_SIZE as u64))
        .context("file requires more transport chunks than the protocol can represent")?;
    let aad = aad_for_file(
        &transfer_id,
        total_bytes,
        encrypted_bytes,
        total_chunks,
        &digest,
    );
    encrypt_file_in_place(&key, &nonce, &aad, &mut bytes)?;
    if bytes.len() as u64 != encrypted_bytes {
        bail!("AES-256-GCM produced an unexpected ciphertext length");
    }

    let manifest = WirePacket::Manifest {
        protocol_version: 2,
        transfer_id: transfer_id.clone(),
        filename: filename.clone(),
        total_bytes,
        encrypted_bytes,
        total_chunks,
        sha256: digest.clone(),
        key_b64: STANDARD.encode(key.0),
        nonce_b64: STANDARD.encode(nonce),
        p2p: false,
        capability_b64: None,
    };
    send_packet(&room, &manifest).await?;

    // The complete file was encrypted above. These are only transport slices.
    for (index, ciphertext_slice) in bytes.chunks(CHUNK_SIZE).enumerate() {
        let packet = WirePacket::Chunk {
            transfer_id: transfer_id.clone(),
            index: index as u32,
            ciphertext_b64: STANDARD.encode(ciphertext_slice),
        };
        send_packet(&room, &packet).await?;
        let completed_bytes = (((index + 1) * CHUNK_SIZE).min(total_bytes as usize)) as u64;
        let _ = updates.send(TransferProgress {
            transfer_id: transfer_id.clone(),
            filename: filename.clone(),
            direction: TransferDirection::Outgoing,
            phase: TransferPhase::Transferring,
            completed_bytes,
            total_bytes,
            provider_count: None,
            origin_room_id: None,
            sha256: None,
        });
    }
    let _ = updates.send(TransferProgress {
        transfer_id,
        filename,
        direction: TransferDirection::Outgoing,
        phase: TransferPhase::Complete,
        completed_bytes: total_bytes,
        total_bytes,
        provider_count: None,
        origin_room_id: None,
        sha256: None,
    });
    Ok(digest)
}



async fn send_packet(room: &matrix_sdk::room::Room, packet: &WirePacket) -> Result<()> {
    let json = serde_json::to_string(packet)?;
    let body = format!("{PACKET_PREFIX}{json}");
    room.send(RoomMessageEventContent::text_plain(body))
        .await
        .context("could not send encrypted Matrix packet")?;
    Ok(())
}


/// Send an existing recipient-encrypted v4 snapshot through the encrypted
/// Matrix room as a recovery transport. The ciphertext and recipient envelopes
/// remain unchanged, so only the original recipients can decrypt it.
pub async fn send_p2p_v4_matrix_fallback(
    room: &matrix_sdk::room::Room,
    offer: &FileOffer,
    encrypted_snapshot: &Path,
    updates: &TransferUpdateHub,
) -> Result<()> {
    let mut completed_bytes = 0;
    let result: Result<()> = async {
        if offer.protocol_version != 4 || offer.total_bytes > MATRIX_MAX_FILE_SIZE as u64 {
            bail!("recipient-scoped Matrix recovery requires a P2P v4 file no larger than 512 MiB");
        }
        validate_file_offer(offer)?;
        let metadata = tokio::fs::metadata(encrypted_snapshot).await
            .context("inspect encrypted v4 snapshot for Matrix recovery")?;
        if metadata.len() != offer.encrypted_bytes {
            bail!("encrypted v4 snapshot length does not match its manifest");
        }
        send_packet_v4(room, &WirePacket::MatrixFallbackV4Manifest { offer: offer.clone() }).await?;
        let mut input = tokio::fs::File::open(encrypted_snapshot).await
            .context("open encrypted v4 snapshot for Matrix recovery")?;
        const MATRIX_V4_RECOVERY_CHUNK_BATCH: u32 = 1;
        let mut first_index = 0_u32;
        while first_index < offer.total_chunks {
            let end_index = first_index.saturating_add(MATRIX_V4_RECOVERY_CHUNK_BATCH).min(offer.total_chunks);
            let mut ciphertext_chunks_b64 = Vec::with_capacity((end_index - first_index) as usize);
            for index in first_index..end_index {
                let (offset, encrypted_len, _) = p2p_chunk_bounds(offer, index)?;
                input.seek(std::io::SeekFrom::Start(offset)).await
                    .context("seek encrypted v4 recovery chunk")?;
                let mut ciphertext = vec![0_u8; encrypted_len];
                input.read_exact(&mut ciphertext).await
                    .context("read encrypted v4 recovery chunk")?;
                ciphertext_chunks_b64.push(STANDARD.encode(ciphertext));
            }
            send_packet_v4(room, &WirePacket::MatrixFallbackV4ChunkBatch {
                transfer_id: offer.transfer_id.clone(),
                first_index,
                ciphertext_chunks_b64,
            }).await.with_context(|| format!("send encrypted v4 Matrix recovery chunk batch beginning at {first_index}"))?;
            completed_bytes = (end_index as u64 * CHUNK_SIZE as u64).min(offer.total_bytes);
            let _ = updates.send(TransferProgress {
                transfer_id: offer.transfer_id.clone(),
                origin_room_id: offer.origin_room_id.clone(),
                filename: offer.filename.clone(),
                direction: TransferDirection::Outgoing,
                phase: TransferPhase::Transferring,
                completed_bytes,
                total_bytes: offer.total_bytes,
                provider_count: None,
                sha256: None,
            });
            first_index = end_index;
        }
        Ok(())
    }.await;
    let _ = updates.send(TransferProgress {
        transfer_id: offer.transfer_id.clone(), origin_room_id: offer.origin_room_id.clone(),
        filename: offer.filename.clone(), direction: TransferDirection::Outgoing,
        phase: if result.is_ok() { TransferPhase::Complete } else { TransferPhase::Failed },
        completed_bytes, total_bytes: offer.total_bytes, provider_count: None, sha256: None,
    });
    result
}

async fn send_packet_v4(room: &matrix_sdk::room::Room, packet: &WirePacket) -> Result<()> {
    let json = serde_json::to_string(packet)?;
    let body = format!("{V4_PACKET_PREFIX}{json}");
    for frame in crate::matrix_fragments::frames(body)? {
        room.send(RoomMessageEventContent::text_plain(frame)).await
            .context("could not publish encrypted Matrix v4 packet")?;
    }
    Ok(())
}

fn set_private_file_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{encrypt_file_in_place, generate_file_nonce};
    use sha2::Digest;

    fn matrix_manifest_body(transfer_id: &str, total_bytes: u64) -> String {
        let encrypted_bytes = total_bytes + GCM_TAG_LEN as u64;
        let total_chunks = encrypted_bytes.div_ceil(CHUNK_SIZE as u64) as u32;
        let packet = WirePacket::Manifest {
            protocol_version: 2,
            transfer_id: transfer_id.to_owned(),
            filename: format!("{transfer_id}.bin"),
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256: "0".repeat(64),
            key_b64: STANDARD.encode([0_u8; 32]),
            nonce_b64: STANDARD.encode([0_u8; 12]),
            p2p: false,
            capability_b64: None,
        };
        format!("{PACKET_PREFIX}{}", serde_json::to_string(&packet).expect("serialize Matrix manifest"))
    }

    fn legacy_matrix_manifest_body(transfer_id: &str, total_bytes: u64) -> String {
        let total_chunks = (total_bytes as usize).max(1).div_ceil(CHUNK_SIZE) as u32;
        let packet = LegacyWirePacket::Manifest {
            transfer_id: transfer_id.to_owned(),
            filename: format!("{transfer_id}.bin"),
            total_bytes,
            total_chunks,
            sha256: "0".repeat(64),
            key_b64: STANDARD.encode([0_u8; 32]),
            nonce_prefix_b64: STANDARD.encode([0_u8; 4]),
            p2p: false,
            capability_b64: None,
        };
        format!(
            "{LEGACY_PACKET_PREFIX}{}",
            serde_json::to_string(&packet).expect("serialize legacy Matrix manifest")
        )
    }

    #[tokio::test]
    async fn matrix_receiver_bounds_active_transfers_and_releases_reservations() {
        let updates = TransferUpdateHub::new(16);
        let receiver = PacketReceiver::new(
            std::env::temp_dir().join(format!("thematrix-matrix-budget-{}", uuid::Uuid::new_v4())),
            true,
            updates,
        );

        for index in 0..MAX_ACTIVE_MATRIX_TRANSFERS {
            receiver.accept_body(&matrix_manifest_body(&format!("budget-{index}"), 0))
                .await.expect("register bounded transfer");
        }
        assert_eq!(receiver.transfers.lock().await.len(), MAX_ACTIVE_MATRIX_TRANSFERS);
        assert!(receiver.accept_body(&matrix_manifest_body("one-too-many", 0)).await.is_err());

        receiver.set_auto_download(false).await;
        assert!(receiver.transfers.lock().await.is_empty());
        assert_eq!(receiver.reserved_bytes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn legacy_matrix_manifests_obey_the_active_transfer_limit() {
        let receiver = PacketReceiver::new(
            std::env::temp_dir().join(format!("thematrix-legacy-active-{}", uuid::Uuid::new_v4())),
            true,
            TransferUpdateHub::new(16),
        );

        for index in 0..MAX_ACTIVE_MATRIX_TRANSFERS {
            receiver.accept_body(&legacy_matrix_manifest_body(&format!("legacy-{index}"), 0))
                .await.expect("register legacy transfer within active limit");
        }
        assert_eq!(receiver.transfers.lock().await.len(), MAX_ACTIVE_MATRIX_TRANSFERS);
        assert!(receiver.accept_body(&legacy_matrix_manifest_body("legacy-over-limit", 0)).await.is_err());

        receiver.set_auto_download(false).await;
        assert!(receiver.transfers.lock().await.is_empty());
        assert_eq!(receiver.reserved_bytes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn legacy_matrix_manifests_obey_the_aggregate_memory_budget() {
        let receiver = PacketReceiver::new(
            std::env::temp_dir().join(format!("thematrix-legacy-memory-{}", uuid::Uuid::new_v4())),
            true,
            TransferUpdateHub::new(16),
        );
        // These manifests reserve logical receive capacity but do not allocate
        // their full-file buffers until authenticated chunks arrive.
        let large_size = 300_u64 * 1024 * 1024;
        receiver.accept_body(&legacy_matrix_manifest_body("legacy-large-a", large_size))
            .await.expect("first legacy transfer fits the shared budget");
        assert!(receiver.accept_body(&legacy_matrix_manifest_body("legacy-large-b", large_size)).await.is_err());
        assert_eq!(receiver.transfers.lock().await.len(), 1);
        assert_eq!(receiver.reserved_bytes.load(Ordering::Relaxed), large_size);

        receiver.set_auto_download(false).await;
        assert_eq!(receiver.reserved_bytes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn duplicate_legacy_matrix_manifests_do_not_replace_reserved_receive_state() {
        let receiver = PacketReceiver::new(
            std::env::temp_dir().join(format!("thematrix-legacy-duplicate-{}", uuid::Uuid::new_v4())),
            true,
            TransferUpdateHub::new(16),
        );
        receiver.accept_body(&legacy_matrix_manifest_body("legacy-duplicate", 17))
            .await.expect("register original legacy transfer");
        receiver.accept_body(&legacy_matrix_manifest_body("legacy-duplicate", 29))
            .await.expect("ignore duplicate legacy transfer ID");

        let transfers = receiver.transfers.lock().await;
        assert_eq!(transfers.len(), 1);
        assert_eq!(transfers["legacy-duplicate"].total_bytes, 17);
        assert_eq!(receiver.reserved_bytes.load(Ordering::Relaxed), 17);
    }

    #[tokio::test]
    async fn disabling_matrix_auto_download_marks_partial_transfers_failed() {
        let updates = TransferUpdateHub::new(16);
        let mut updates_rx = updates.subscribe();
        let receiver = PacketReceiver::new(
            std::env::temp_dir().join(format!("thematrix-matrix-disable-{}", uuid::Uuid::new_v4())),
            true,
            updates,
        );
        receiver.accept_body_from_room(
            &matrix_manifest_body("disable-test", 12),
            Some("!origin-room:example.org".to_owned()),
        ).await.expect("register transfer");
        let started = updates_rx.recv().await.expect("receive initial transfer update");
        assert_eq!(started.phase, TransferPhase::Transferring);
        assert_eq!(started.origin_room_id.as_deref(), Some("!origin-room:example.org"));

        receiver.set_auto_download(false).await;
        let stopped = updates_rx.recv().await.expect("receive terminal transfer update");
        assert_eq!(stopped.transfer_id, "disable-test");
        assert_eq!(stopped.phase, TransferPhase::Failed);
        assert_eq!(stopped.origin_room_id.as_deref(), Some("!origin-room:example.org"));
        assert_eq!(stopped.completed_bytes, 0);
        assert!(receiver.transfers.lock().await.is_empty());
        assert_eq!(receiver.reserved_bytes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn matrix_receiver_enforces_aggregate_buffer_budget_before_allocating() {
        let updates = TransferUpdateHub::new(16);
        let receiver = PacketReceiver::new(
            std::env::temp_dir().join(format!("thematrix-matrix-memory-{}", uuid::Uuid::new_v4())),
            true,
            updates,
        );
        let large_size = 300_u64 * 1024 * 1024;
        receiver.accept_body(&matrix_manifest_body("large-a", large_size))
            .await.expect("first large transfer fits memory budget");
        assert!(receiver.accept_body(&matrix_manifest_body("large-b", large_size)).await.is_err());
        assert_eq!(
            receiver.reserved_bytes.load(Ordering::Relaxed),
            large_size + GCM_TAG_LEN as u64,
        );
        assert_eq!(receiver.transfers.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn duplicate_matrix_receive_reuses_an_existing_verified_download() {
        let downloads = std::env::temp_dir()
            .join(format!("thematrix-matrix-replay-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&downloads).await.expect("create Downloads");
        let payload = b"verified Matrix fallback payload";
        let digest = hex::encode(Sha256::digest(payload));
        let temporary = downloads.join("existing.part");
        tokio::fs::write(&temporary, payload).await.expect("write temporary payload");
        crate::download_store::install_verified_file(
            &temporary,
            &downloads,
            "replayed.bin",
            &digest,
        ).await.expect("install first verified receive");

        let updates = TransferUpdateHub::new(8);
        let mut receiver_updates = updates.subscribe();
        let receiver = PacketReceiver::new(downloads.clone(), true, updates);
        let total_bytes = payload.len() as u64;
        let incoming = IncomingTransfer {
            transfer_id: uuid::Uuid::new_v4().to_string(),
            origin_room_id: None,
            filename: "replayed.bin".to_owned(),
            total_bytes,
            encrypted_bytes: total_bytes + GCM_TAG_LEN as u64,
            total_chunks: 1,
            expected_sha256: digest.clone(),
            key: decode_key(&STANDARD.encode([0_u8; 32])).expect("decode test key"),
            cipher: IncomingCipher::WholeFile { nonce: [0_u8; 12] },
            buffer_len: payload.len() + GCM_TAG_LEN,
            buffer: None,
            received_chunks: vec![false],
            received_count: 0,
            received_bytes: 0,
        };

        assert!(!receiver.register_incoming_transfer(incoming).await
            .expect("recognize already-installed verified receive"));
        let completed = receiver_updates.recv().await.expect("receive synthetic completion");
        assert_eq!(completed.phase, TransferPhase::Complete);
        assert_eq!(completed.completed_bytes, total_bytes);
        assert_eq!(completed.sha256.as_deref(), Some(digest.as_str()));
        assert!(receiver.transfers.lock().await.is_empty());
        assert_eq!(receiver.reserved_bytes.load(Ordering::Relaxed), 0);

        tokio::fs::remove_dir_all(downloads).await.expect("remove test Downloads");
    }

    #[tokio::test]
    async fn duplicate_matrix_manifest_does_not_reset_the_existing_transfer() {
        let updates = TransferUpdateHub::new(16);
        let receiver = PacketReceiver::new(
            std::env::temp_dir().join(format!("thematrix-matrix-duplicate-{}", uuid::Uuid::new_v4())),
            true,
            updates,
        );
        receiver.accept_body(&matrix_manifest_body("duplicate-id", 1))
            .await.expect("register first manifest");
        receiver.accept_body(&matrix_manifest_body("duplicate-id", 2))
            .await.expect("ignore duplicate manifest");
        let transfers = receiver.transfers.lock().await;
        assert_eq!(transfers.len(), 1);
        assert_eq!(transfers["duplicate-id"].total_bytes, 1);
        assert_eq!(
            receiver.reserved_bytes.load(Ordering::Relaxed),
            1 + GCM_TAG_LEN as u64,
        );
    }

    #[tokio::test]
    async fn materialize_v3_provider_snapshot_verifies_before_matrix_fallback() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-fallback-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create test directory");
        let plaintext = b"verified fallback payload";
        let digest = hex::encode(Sha256::digest(plaintext));
        let (key, prefix) = generate_transfer_material().expect("generate key and nonce prefix");
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let total_chunks = 1;
        let aad = aad_for_stream_chunk(
            &transfer_id, plaintext.len() as u64, total_chunks, &digest, 0, plaintext.len(),
        );
        let ciphertext = encrypt_chunk(
            &key, &nonce_for(prefix, 0), &aad, plaintext,
        ).expect("encrypt P2P chunk");
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id,
            origin_room_id: None,
            filename: "fallback-payload.bin".to_owned(),
            total_bytes: plaintext.len() as u64,
            encrypted_bytes: ciphertext.len() as u64,
            total_chunks,
            sha256: digest,
            key_b64: STANDARD.encode(key.0),
            nonce_b64: STANDARD.encode(prefix),
            capability_b64: STANDARD.encode([7_u8; 32]),
        };
        let snapshot = directory.join("snapshot.enc");
        tokio::fs::write(&snapshot, ciphertext).await.expect("write encrypted snapshot");

        let materialized = materialize_p2p_snapshot(&directory, &offer, &snapshot)
            .await.expect("verify and materialize fallback");
        assert_eq!(
            tokio::fs::read(&materialized).await.expect("read materialized fallback"),
            plaintext,
        );
        remove_materialized_fallback(&materialized).await;
        tokio::fs::remove_dir_all(&directory).await.expect("remove test directory");
    }

    #[test]
    fn v3_offer_manifest_round_trips_and_uses_authenticated_chunk_offsets() {
        let total_bytes = (CHUNK_SIZE + 3) as u64;
        let total_chunks = 2;
        let encrypted_bytes = total_bytes + (2 * GCM_TAG_LEN) as u64;
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: "v3-manifest-roundtrip".to_owned(),
            origin_room_id: None,
            filename: "two-chunks.bin".to_owned(),
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256: "a".repeat(64),
            key_b64: STANDARD.encode([4_u8; 32]),
            nonce_b64: STANDARD.encode([5_u8; 4]),
            capability_b64: STANDARD.encode([6_u8; 32]),
        };
        let packet = WirePacket::ManifestV3 {
            transfer_id: offer.transfer_id.clone(),
            filename: offer.filename.clone(),
            total_bytes: offer.total_bytes,
            encrypted_bytes: offer.encrypted_bytes,
            total_chunks: offer.total_chunks,
            chunk_size: CHUNK_SIZE as u32,
            sha256: offer.sha256.clone(),
            key_b64: offer.key_b64.clone(),
            nonce_prefix_b64: offer.nonce_b64.clone(),
            p2p: true,
            capability_b64: offer.capability_b64.clone(),
        };
        let body = format!("{V3_PACKET_PREFIX}{}", serde_json::to_string(&packet).expect("serialize v3 offer"));
        let parsed = parse_p2p_offer(&body).expect("parse v3 offer");
        assert_eq!(parsed.protocol_version, 3);
        assert_eq!(parsed.transfer_id, offer.transfer_id);
        assert_eq!(parsed.total_bytes, total_bytes);

        assert_eq!(
            p2p_chunk_bounds(&parsed, 0).expect("first chunk bounds"),
            (0, CHUNK_SIZE + GCM_TAG_LEN, CHUNK_SIZE),
        );
        assert_eq!(
            p2p_chunk_bounds(&parsed, 1).expect("last chunk bounds"),
            ((CHUNK_SIZE + GCM_TAG_LEN) as u64, 3 + GCM_TAG_LEN, 3),
        );
    }

    #[test]
    fn streaming_v3_manifest_rejects_excessive_chunk_count_before_resume_allocation() {
        let total_chunks = MAX_P2P_V3_CHUNKS + 1;
        let total_bytes = (total_chunks as u64 - 1) * CHUNK_SIZE as u64 + 1;
        let encrypted_bytes = total_bytes + total_chunks as u64 * GCM_TAG_LEN as u64;
        assert!(validate_p2p_manifest_v3(total_bytes, encrypted_bytes, total_chunks).is_err());
    }

    #[test]
    fn v4_manifest_parser_keeps_file_secrets_out_of_the_room_offer() {
        let recipient = pqc::PqcIdentity::generate().expect("generate recipient PQC identity");
        let recipient_peer_id = libp2p::PeerId::random().to_string();
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let total_bytes = (CHUNK_SIZE + 37) as u64;
        let total_chunks = 2;
        let encrypted_bytes = total_bytes + total_chunks as u64 * GCM_TAG_LEN as u64;
        let sha256 = "c".repeat(64);
        let nonce_prefix = [0x71_u8; 4];
        let file_key = [0x38_u8; 32];
        let capability = [0x93_u8; 32];
        let context = pqc::FileEnvelopeContext {
            transfer_id: &transfer_id,
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256: &sha256,
            nonce_prefix,
            recipient_peer_id: &recipient_peer_id,
        };
        let envelope = pqc::create_recipient_envelope(
            &context,
            &recipient.public_bundle(),
            &file_key,
            &capability,
        ).expect("create hybrid recipient envelope");
        let packet = WirePacket::ManifestV4 {
            transfer_id: transfer_id.clone(),
            filename: "hybrid-pqc.bin".to_owned(),
            total_bytes,
            encrypted_bytes,
            total_chunks,
            chunk_size: CHUNK_SIZE as u32,
            sha256,
            nonce_prefix_b64: STANDARD.encode(nonce_prefix),
            recipient_envelopes: vec![envelope],
        };
        let body = format!(
            "{V4_PACKET_PREFIX}{}",
            serde_json::to_string(&packet).expect("serialize v4 manifest"),
        );
        assert!(!body.contains(&STANDARD.encode(file_key)));
        assert!(!body.contains(&STANDARD.encode(capability)));

        let parsed = parse_p2p_offer(&body).expect("parse v4 manifest");
        assert_eq!(parsed.protocol_version, 4);
        assert_eq!(parsed.transfer_id, transfer_id);
        assert!(parsed.capability_b64.is_empty());
        assert_eq!(pqc::decode_recipient_envelopes(&parsed.key_b64).unwrap().len(), 1);
        assert_eq!(file_manifest(&body), Some(("hybrid-pqc.bin".to_owned(), total_bytes)));
        assert_eq!(
            p2p_chunk_bounds(&parsed, 0).expect("first v4 chunk bounds"),
            (0, CHUNK_SIZE + GCM_TAG_LEN, CHUNK_SIZE),
        );
        assert_eq!(
            p2p_chunk_bounds(&parsed, 1).expect("last v4 chunk bounds"),
            ((CHUNK_SIZE + GCM_TAG_LEN) as u64, 37 + GCM_TAG_LEN, 37),
        );
    }

    #[test]
    fn maximum_recipient_manifest_round_trips_across_bounded_room_events() {
        let mut envelopes = Vec::with_capacity(pqc::MAX_RECIPIENT_ENVELOPES);
        for _ in 0..pqc::MAX_RECIPIENT_ENVELOPES {
            envelopes.push(pqc::RecipientKeyEnvelope {
                recipient_peer_id: libp2p::PeerId::random().to_string(),
                ephemeral_x25519_public_b64: STANDARD.encode([1_u8; 32]),
                ml_kem_ciphertext_b64: STANDARD.encode(vec![2_u8; 1_088]),
                wrap_nonce_b64: STANDARD.encode([3_u8; 12]),
                wrapped_secrets_b64: STANDARD.encode([4_u8; 80]),
                capability_commitment_b64: STANDARD.encode([5_u8; 32]),
            });
        }
        let encoded = pqc::encode_recipient_envelopes(&envelopes)
            .expect("encode maximum-sized recipient envelope list");
        assert!(encoded.len() <= pqc::MAX_ENCODED_RECIPIENT_ENVELOPES_LEN);

        let packet = WirePacket::ManifestV4 {
            transfer_id: "maximum-recipient-manifest".to_owned(),
            filename: "payload.bin".to_owned(),
            total_bytes: CHUNK_SIZE as u64,
            encrypted_bytes: CHUNK_SIZE as u64 + GCM_TAG_LEN as u64,
            total_chunks: 1,
            chunk_size: CHUNK_SIZE as u32,
            sha256: "d".repeat(64),
            nonce_prefix_b64: STANDARD.encode([6_u8; 4]),
            recipient_envelopes: envelopes,
        };
        let body = format!(
            "{V4_PACKET_PREFIX}{}",
            serde_json::to_string(&packet).expect("serialize maximum-sized v4 manifest"),
        );
        let frames = crate::matrix_fragments::frames(body.clone()).unwrap();
        assert!(frames.len() > 1);
        let mut assembler = crate::matrix_fragments::Assembler::default();
        let mut rebuilt = None;
        for frame in frames.iter().rev() {
            assert!(frame.len() < 34 * 1024);
            rebuilt = assembler.accept("room", "sender", frame).unwrap();
        }
        assert_eq!(rebuilt.as_deref(), Some(body.as_str()));
        let offer = parse_p2p_offer(&rebuilt.unwrap()).unwrap();
        assert_eq!(pqc::decode_recipient_envelopes(&offer.key_b64).unwrap().len(), pqc::MAX_RECIPIENT_ENVELOPES);
    }

    #[tokio::test]
    async fn transfer_update_snapshot_recovers_states_after_broadcast_lag() {
        let hub = TransferUpdateHub::new(2);
        let mut receiver = hub.subscribe();
        for id in ["one", "two", "three"] {
            let _ = hub.send(TransferProgress {
                transfer_id: id.to_owned(),
                filename: format!("{id}.bin"),
                direction: TransferDirection::Incoming,
                phase: TransferPhase::Transferring,
                completed_bytes: 24,
                total_bytes: 48,
                provider_count: Some(1),
                origin_room_id: None,
                sha256: None,
            });
        }

        assert!(matches!(
            receiver.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(1))
        ));
        let mut snapshot = hub.snapshot();
        assert_eq!(snapshot.len(), 3);

        let _ = hub.send(TransferProgress {
            transfer_id: "three".to_owned(),
            filename: "three.bin".to_owned(),
            direction: TransferDirection::Incoming,
            phase: TransferPhase::Complete,
            completed_bytes: 48,
            total_bytes: 48,
            provider_count: Some(1),
            origin_room_id: None,
            sha256: None,
        });
        snapshot = hub.snapshot();
        assert_eq!(snapshot.len(), 3);
        assert_eq!(snapshot.last().expect("latest status").1.transfer_id, "three");
        assert_eq!(snapshot.last().expect("latest status").1.phase, TransferPhase::Complete);
    }

    #[test]
    fn transfer_update_snapshot_evicts_terminal_states_before_active_states() {
        let hub = TransferUpdateHub::new(4);
        for index in 0..MAX_TRANSFER_STATUS_SNAPSHOT {
            let _ = hub.send(TransferProgress {
                transfer_id: format!("transfer-{index}"),
                filename: format!("{index}.bin"),
                direction: TransferDirection::Incoming,
                phase: if index == 0 {
                    TransferPhase::Complete
                } else {
                    TransferPhase::Transferring
                },
                completed_bytes: 1,
                total_bytes: 2,
                provider_count: None,
                origin_room_id: None,
                sha256: None,
            });
        }
        let _ = hub.send(TransferProgress {
            transfer_id: "new-transfer".to_owned(),
            filename: "new.bin".to_owned(),
            direction: TransferDirection::Incoming,
            phase: TransferPhase::Preparing,
            completed_bytes: 0,
            total_bytes: 1,
            provider_count: None,
            origin_room_id: None,
            sha256: None,
        });
        let snapshot = hub.snapshot();
        assert_eq!(snapshot.len(), MAX_TRANSFER_STATUS_SNAPSHOT);
        assert!(!snapshot.iter().any(|(_, item)| item.transfer_id == "transfer-0"));
        assert!(snapshot.iter().any(|(_, item)| item.transfer_id == "transfer-1"));
        assert!(snapshot.iter().any(|(_, item)| item.transfer_id == "new-transfer"));
    }

    #[test]
    fn streaming_v3_chunks_are_independently_authenticated() {
        let (key, prefix) = generate_transfer_material().expect("generate key and nonce prefix");
        let plaintext = b"a streaming chunk";
        let digest = hex::encode(Sha256::digest(plaintext));
        let transfer_id = "streaming-v3-test".to_owned();
        let total_chunks = 1;
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: transfer_id.clone(),
            origin_room_id: None,
            filename: "stream.bin".to_owned(),
            total_bytes: plaintext.len() as u64,
            encrypted_bytes: plaintext.len() as u64 + GCM_TAG_LEN as u64,
            total_chunks,
            sha256: digest.clone(),
            key_b64: STANDARD.encode(key.0),
            nonce_b64: STANDARD.encode(prefix),
            capability_b64: STANDARD.encode([9_u8; 32]),
        };
        validate_file_offer(&offer).expect("valid v3 offer");
        let nonce = nonce_for(prefix, 0);
        let aad = aad_for_stream_chunk(
            &transfer_id, offer.total_bytes, total_chunks, &digest, 0, plaintext.len(),
        );
        let ciphertext = encrypt_chunk(&key, &nonce, &aad, plaintext).expect("encrypt chunk");
        let chunk = EncryptedChunk { index: 0, ciphertext_b64: STANDARD.encode(&ciphertext) };
        let decoded = validate_offer_chunk(&offer, &chunk).expect("validate transport chunk");
        assert_eq!(decrypt_p2p_chunk(&offer, 0, &decoded).expect("authenticate chunk"), plaintext);

        let mut tampered = decoded;
        tampered[0] ^= 0x40;
        assert!(decrypt_p2p_chunk(&offer, 0, &tampered).is_err());
        assert_eq!(p2p_chunk_bounds(&offer, 0).expect("chunk bounds"), (0, plaintext.len() + GCM_TAG_LEN, plaintext.len()));
    }

    #[test]
    fn streaming_v3_empty_file_uses_one_authenticated_chunk() {
        let (key, prefix) = generate_transfer_material().expect("generate key and prefix");
        let transfer_id = "empty-streaming-v3".to_owned();
        let digest = hex::encode(Sha256::digest([]));
        let aad = aad_for_stream_chunk(&transfer_id, 0, 1, &digest, 0, 0);
        let nonce = nonce_for(prefix, 0);
        let ciphertext = encrypt_chunk(&key, &nonce, &aad, b"").expect("encrypt empty chunk");
        assert_eq!(ciphertext.len(), GCM_TAG_LEN);
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id,
            origin_room_id: None,
            filename: "empty.bin".to_owned(),
            total_bytes: 0,
            encrypted_bytes: GCM_TAG_LEN as u64,
            total_chunks: 1,
            sha256: digest,
            key_b64: STANDARD.encode(key.0),
            nonce_b64: STANDARD.encode(prefix),
            capability_b64: STANDARD.encode([8_u8; 32]),
        };
        assert_eq!(decrypt_p2p_chunk(&offer, 0, &ciphertext).expect("authenticate empty chunk"), b"");
    }

    #[tokio::test]
    async fn whole_file_ciphertext_chunks_reassemble_and_save_original_bytes() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-transfer-test-{}", uuid::Uuid::new_v4()));
        let original = (0..(CHUNK_SIZE * 2 + 113))
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let digest = hex::encode(Sha256::digest(&original));
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let (key, _) = generate_transfer_material().expect("generate key");
        let nonce = generate_file_nonce().expect("generate nonce");
        let encrypted_bytes = original.len() + GCM_TAG_LEN;
        let total_chunks = encrypted_bytes.div_ceil(CHUNK_SIZE);
        let aad = aad_for_file(
            &transfer_id,
            original.len() as u64,
            encrypted_bytes as u64,
            total_chunks as u32,
            &digest,
        );
        let mut ciphertext = original.clone();
        encrypt_file_in_place(&key, &nonce, &aad, &mut ciphertext)
            .expect("encrypt complete file");

        // Simulate out-of-order 24 KiB transport slices copied into one
        // contiguous ciphertext receive buffer, exactly as Matrix reception does.
        let mut receive = IncomingTransfer {
            transfer_id: transfer_id.clone(),
            origin_room_id: None,
            filename: "round-trip.bin".to_owned(),
            total_bytes: original.len() as u64,
            encrypted_bytes: encrypted_bytes as u64,
            total_chunks,
            expected_sha256: digest.clone(),
            key: key.clone(),
            cipher: IncomingCipher::WholeFile { nonce },
            buffer_len: ciphertext.len(),
            buffer: None,
            received_chunks: vec![false; total_chunks],
            received_count: 0,
            received_bytes: 0,
        };
        for (index, chunk) in ciphertext.chunks(CHUNK_SIZE).enumerate().rev() {
            let expected_len = expected_chunk_len(encrypted_bytes as u64, index)
                .expect("valid transport chunk index");
            let complete = store_transport_chunk(
                &mut receive,
                index,
                chunk.to_vec(),
                expected_len,
            )
            .expect("store ciphertext slice");
            assert_eq!(complete, index == 0);
        }
        assert_eq!(receive.received_count, total_chunks);
        let reassembled = receive.buffer.take().expect("single contiguous buffer");
        let offer = FileOffer {
            protocol_version: 2,
            transfer_id,
            origin_room_id: None,
            filename: "round-trip.bin".to_owned(),
            total_bytes: original.len() as u64,
            encrypted_bytes: encrypted_bytes as u64,
            total_chunks: total_chunks as u32,
            sha256: digest,
            key_b64: STANDARD.encode(key.0),
            nonce_b64: STANDARD.encode(nonce),
            capability_b64: STANDARD.encode([7_u8; 32]),
        };

        let saved = save_verified_offer(&directory, &offer, reassembled)
            .await
            .expect("reassemble, authenticate, and save");
        let received = tokio::fs::read(&saved).await.expect("read saved file");
        assert_eq!(received, original);

        tokio::fs::remove_dir_all(directory)
            .await
            .expect("remove test directory");
    }

    #[test]
    fn legacy_p2p_v2_is_capped_at_its_whole_file_buffer_limit() {
        let total_bytes = MAX_P2P_V2_FILE_SIZE;
        let encrypted_bytes = MAX_P2P_V2_BUFFER_BYTES;
        let total_chunks = encrypted_bytes.div_ceil(CHUNK_SIZE as u64) as u32;
        let offer = FileOffer {
            protocol_version: 2,
            transfer_id: "bounded-v2-test".to_owned(),
            origin_room_id: None,
            filename: "bounded-file.bin".to_owned(),
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256: "a".repeat(64),
            key_b64: STANDARD.encode([0_u8; 32]),
            nonce_b64: STANDARD.encode([0_u8; 12]),
            capability_b64: STANDARD.encode([1_u8; 32]),
        };

        assert!(validate_file_offer(&offer).is_ok());
        let oversized = FileOffer {
            total_bytes: total_bytes + 1,
            encrypted_bytes: encrypted_bytes + 1,
            total_chunks: (encrypted_bytes + 1).div_ceil(CHUNK_SIZE as u64) as u32,
            ..offer
        };
        assert!(validate_file_offer(&oversized).is_err());
    }

    #[test]
    fn v2_manifest_chunk_count_includes_the_single_gcm_tag() {
        assert!(validate_v2_manifest(0, GCM_TAG_LEN as u64, 1).is_ok());
        assert!(validate_v2_manifest(
            (CHUNK_SIZE - GCM_TAG_LEN) as u64,
            CHUNK_SIZE as u64,
            1
        ).is_ok());
        assert!(validate_v2_manifest(
            CHUNK_SIZE as u64,
            (CHUNK_SIZE + GCM_TAG_LEN) as u64,
            2
        ).is_ok());
        assert!(validate_v2_manifest(0, 0, 1).is_err());
    }


    #[tokio::test]
    async fn v4_matrix_recovery_keeps_recipient_scope_and_authenticates_original_chunks() {
        let downloads = std::env::temp_dir()
            .join(format!("thematrix-v4-matrix-recovery-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&downloads).await.expect("create test Downloads");
        let identity = Arc::new(pqc::PqcIdentity::generate().expect("generate PQC identity"));
        let recipient_peer_id = libp2p::PeerId::random().to_string();
        let other_peer_id = libp2p::PeerId::random().to_string();
        let plaintext = (0..(CHUNK_SIZE + 37))
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let digest = hex::encode(Sha256::digest(&plaintext));
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let (file_key, nonce_prefix) = generate_transfer_material().expect("generate v4 file key");
        let total_bytes = plaintext.len() as u64;
        let total_chunks = total_bytes.max(1).div_ceil(CHUNK_SIZE as u64) as u32;
        let encrypted_bytes = total_bytes + u64::from(total_chunks) * GCM_TAG_LEN as u64;
        let capability = [0x6d_u8; 32];
        let mut offer = FileOffer {
            protocol_version: 4,
            transfer_id: transfer_id.clone(),
            origin_room_id: None,
            filename: "v4-matrix-recovery.bin".to_owned(),
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256: digest.clone(),
            key_b64: String::new(),
            nonce_b64: STANDARD.encode(nonce_prefix),
            capability_b64: String::new(),
        };
        let context = pqc::FileEnvelopeContext::from_offer(&offer, &recipient_peer_id)
            .expect("create recipient-bound envelope context");
        let envelope = pqc::create_recipient_envelope(
            &context,
            &identity.public_bundle(),
            &file_key.0,
            &capability,
        ).expect("create recipient-specific hybrid PQC envelope");
        offer.key_b64 = pqc::encode_recipient_envelopes(&[envelope])
            .expect("encode recipient-specific envelope");
        validate_file_offer(&offer).expect("validate public v4 offer");

        let manifest_body = format!(
            "{V4_PACKET_PREFIX}{}",
            serde_json::to_string(&WirePacket::MatrixFallbackV4Manifest { offer: offer.clone() })
                .expect("serialize recipient-scoped recovery manifest"),
        );
        let receiver = PacketReceiver::new(
            downloads.clone(),
            true,
            TransferUpdateHub::new(16),
        ).with_pqc_identity(identity.clone(), recipient_peer_id.clone());
        receiver.accept_body(&manifest_body).await
            .expect("recipient unwraps its v4 recovery manifest");

        let mut ciphertext_chunks_b64 = Vec::new();
        for index in 0..total_chunks {
            let offset = index as usize * CHUNK_SIZE;
            let end = (offset + CHUNK_SIZE).min(plaintext.len());
            let chunk = &plaintext[offset..end];
            let aad = aad_for_stream_chunk(
                &transfer_id, total_bytes, total_chunks, &digest, index, chunk.len(),
            );
            let ciphertext = encrypt_chunk(
                &file_key,
                &nonce_for(nonce_prefix, index as u64),
                &aad,
                chunk,
            ).expect("encrypt original v4 P2P chunk");
            ciphertext_chunks_b64.push(STANDARD.encode(ciphertext));
        }
        let batch_body = format!(
            "{V4_PACKET_PREFIX}{}",
            serde_json::to_string(&WirePacket::MatrixFallbackV4ChunkBatch {
                transfer_id: transfer_id.clone(),
                first_index: 0,
                ciphertext_chunks_b64,
            }).expect("serialize encrypted recovery chunk batch"),
        );
        receiver.accept_body(&batch_body).await.expect("authenticate and store recovery chunk batch");
        let installed = crate::download_store::find_verified_existing_file(
            &downloads,
            &offer.filename,
            offer.total_bytes,
            &offer.sha256,
        ).await.expect("look for verified v4 recovery").expect("v4 recovery installed");
        assert_eq!(tokio::fs::read(installed).await.expect("read recovered file"), plaintext);
        receiver.set_auto_download(false).await;

        let rejected_downloads = downloads.join("other-device");
        tokio::fs::create_dir_all(&rejected_downloads).await.expect("create rejected-device Downloads");
        let rejected = PacketReceiver::new(
            rejected_downloads.clone(),
            true,
            TransferUpdateHub::new(8),
        ).with_pqc_identity(identity, other_peer_id);
        assert!(rejected.accept_body(&manifest_body).await.is_err(),
            "a device without a recipient envelope must not start Matrix recovery");
        rejected.set_auto_download(false).await;
        tokio::fs::remove_dir_all(downloads).await.expect("remove v4 recovery test directory");
    }

    #[tokio::test]
    async fn completed_v2_and_v3_downloads_can_be_republished_as_provider_snapshots() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-download-seed-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create test directory");
        let plaintext = (0..(CHUNK_SIZE + 37))
            .map(|index| (index % 239) as u8)
            .collect::<Vec<_>>();
        let digest = hex::encode(Sha256::digest(&plaintext));
        let (key, nonce_prefix) = generate_transfer_material().expect("generate transfer key");
        let file_nonce = generate_file_nonce().expect("generate file nonce");

        for protocol_version in [2_u8, 3_u8] {
            let transfer_id = format!("download-seed-v{protocol_version}");
            let total_chunks = if protocol_version == 2 {
                ((plaintext.len() + GCM_TAG_LEN).div_ceil(CHUNK_SIZE)) as u32
            } else {
                plaintext.len().max(1).div_ceil(CHUNK_SIZE) as u32
            };
            let encrypted_bytes = if protocol_version == 2 {
                plaintext.len() as u64 + GCM_TAG_LEN as u64
            } else {
                plaintext.len() as u64 + total_chunks as u64 * GCM_TAG_LEN as u64
            };
            let offer = FileOffer {
                protocol_version,
                transfer_id: transfer_id.clone(),
                origin_room_id: None,
                filename: format!("{transfer_id}.bin"),
                total_bytes: plaintext.len() as u64,
                encrypted_bytes,
                total_chunks,
                sha256: digest.clone(),
                key_b64: STANDARD.encode(key.0),
                nonce_b64: if protocol_version == 2 {
                    STANDARD.encode(file_nonce)
                } else {
                    STANDARD.encode(nonce_prefix)
                },
                capability_b64: STANDARD.encode([5_u8; 32]),
            };
            let downloaded = directory.join(format!("{transfer_id}.download"));
            tokio::fs::write(&downloaded, &plaintext).await.expect("write completed download");

            let snapshot = create_downloaded_provider_snapshot(&directory, &offer, &downloaded)
                .await.expect("create encrypted provider snapshot");
            let snapshot_bytes = tokio::fs::read(&snapshot).await.expect("read encrypted snapshot");
            assert_eq!(snapshot_bytes.len() as u64, offer.encrypted_bytes);

            let materialized = materialize_p2p_snapshot(&directory, &offer, &snapshot)
                .await.expect("authenticate and materialize republished snapshot");
            assert_eq!(
                tokio::fs::read(&materialized).await.expect("read materialized file"),
                plaintext,
                "republished protocol v{protocol_version} snapshot must preserve the original content"
            );
            remove_materialized_fallback(&materialized).await;
        }

        tokio::fs::remove_dir_all(directory).await.expect("remove test directory");
    }

    #[tokio::test]
    async fn completed_download_with_wrong_digest_is_not_republished() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-download-seed-invalid-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create test directory");
        let plaintext = b"verified content";
        let (key, nonce_prefix) = generate_transfer_material().expect("generate transfer key");
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: "invalid-download-seed".to_owned(),
            origin_room_id: None,
            filename: "invalid.bin".to_owned(),
            total_bytes: plaintext.len() as u64,
            encrypted_bytes: plaintext.len() as u64 + GCM_TAG_LEN as u64,
            total_chunks: 1,
            sha256: hex::encode(Sha256::digest(plaintext)),
            key_b64: STANDARD.encode(key.0),
            nonce_b64: STANDARD.encode(nonce_prefix),
            capability_b64: STANDARD.encode([6_u8; 32]),
        };
        let downloaded = directory.join("tampered.download");
        tokio::fs::write(&downloaded, b"tampered content").await.expect("write tampered download");

        assert!(create_downloaded_provider_snapshot(&directory, &offer, &downloaded).await.is_err());
        let shared_dir = directory.join("shared-files");
        let mut entries = tokio::fs::read_dir(shared_dir).await.expect("read provider directory");
        assert!(entries.next_entry().await.expect("read provider entry").is_none());

        tokio::fs::remove_dir_all(directory).await.expect("remove test directory");
    }
}
