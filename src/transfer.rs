use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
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
use tokio::sync::{broadcast, Mutex};
use tracing::{info, warn};

use crate::{
    crypto::{
        GCM_TAG_LEN, TransferKey, aad_for, aad_for_file, decrypt_chunk, decrypt_file_in_place,
        decode_key, encrypt_file_in_place, generate_file_nonce,
        generate_transfer_material, nonce_for, validate_size,
    },
    dht::DhtHandle,
};

pub const PACKET_PREFIX: &str = "THEMATRIX/2 ";
pub const LEGACY_PACKET_PREFIX: &str = "THEMATRIX/1 ";
pub const CHUNK_SIZE: usize = 24 * 1024;
pub const MATRIX_MAX_FILE_SIZE: usize = 512 * 1024 * 1024;
/// NIST SP 800-38D limits one AES-GCM invocation to 2^39 - 256 plaintext bits.
pub const MAX_P2P_FILE_SIZE: u64 = (1_u64 << 36) - 32;
const MAX_ENCRYPTED_FILE_SIZE: usize = MATRIX_MAX_FILE_SIZE + GCM_TAG_LEN;
const MAX_P2P_ENCRYPTED_FILE_SIZE: u64 = MAX_P2P_FILE_SIZE + GCM_TAG_LEN as u64;
const MAX_CHUNKS: usize = MAX_ENCRYPTED_FILE_SIZE.div_ceil(CHUNK_SIZE);
const LEGACY_MAX_CHUNKS: usize = MATRIX_MAX_FILE_SIZE.div_ceil(CHUNK_SIZE);
const MAX_P2P_CHUNKS: u64 = MAX_P2P_ENCRYPTED_FILE_SIZE.div_ceil(CHUNK_SIZE as u64);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileOffer {
    pub transfer_id: String,
    pub filename: String,
    /// Original plaintext size.
    pub total_bytes: u64,
    /// Whole-file AES-GCM ciphertext size, including its single 16-byte tag.
    pub encrypted_bytes: u64,
    pub total_chunks: u32,
    pub sha256: String,
    pub key_b64: String,
    pub nonce_b64: String,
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
    Transferring,
    Offered,
    Complete,
    Failed,
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub transfer_id: String,
    pub filename: String,
    pub direction: TransferDirection,
    pub phase: TransferPhase,
    pub completed_bytes: u64,
    pub total_bytes: u64,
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
}

struct IncomingTransfer {
    transfer_id: String,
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
    transfers: Arc<Mutex<HashMap<String, IncomingTransfer>>>,
    auto_download: Arc<AtomicBool>,
    transfer_updates: broadcast::Sender<TransferProgress>,
}

impl PacketReceiver {
    pub fn new(
        downloads_dir: PathBuf,
        auto_download: bool,
        transfer_updates: broadcast::Sender<TransferProgress>,
    ) -> Self {
        Self {
            downloads_dir,
            transfers: Arc::new(Mutex::new(HashMap::new())),
            auto_download: Arc::new(AtomicBool::new(auto_download)),
            transfer_updates,
        }
    }

    pub fn auto_download_enabled(&self) -> bool {
        self.auto_download.load(Ordering::Relaxed)
    }

    pub async fn set_auto_download(&self, enabled: bool) {
        self.auto_download.store(enabled, Ordering::Relaxed);
        if !enabled {
            // Discard partial manifests/chunks so re-enabling never resumes a
            // transfer that started while automatic downloads were disabled.
            self.transfers.lock().await.clear();
        }
    }

    pub fn register(
        &self,
        client: &Client,
        allowed_senders: Arc<std::sync::RwLock<HashMap<String, bool>>>,
        active_room: Arc<std::sync::RwLock<Option<matrix_sdk::ruma::OwnedRoomId>>>,
    ) {
        let receiver = self.clone();
        let own_user = client.user_id().map(ToString::to_string);

        client.add_event_handler(move |event: SyncRoomMessageEvent, room: matrix_sdk::room::Room| {
            let receiver = receiver.clone();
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
                    let body = original.content.body().to_owned();
                    if let Err(error) = receiver.accept_body(&body).await {
                        warn!(%sender, error = %error, "could not process incoming TheMatrix packet");
                    }
                }
            }
        });
    }

    async fn accept_body(&self, body: &str) -> Result<()> {
        if body.len() > 64 * 1024 {
            bail!("TheMatrix packet exceeds the 64 KiB message limit");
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
                        filename: incoming.filename.clone(),
                        direction: TransferDirection::Incoming,
                        phase: TransferPhase::Transferring,
                        completed_bytes: 0,
                        total_bytes: incoming.total_bytes,
                    };
                    self.transfers.lock().await.insert(transfer_id, incoming);
                    let _ = self.transfer_updates.send(update);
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
                        filename: incoming.filename.clone(),
                        direction: TransferDirection::Incoming,
                        phase: TransferPhase::Transferring,
                        completed_bytes: 0,
                        total_bytes: incoming.total_bytes,
                    };
                    self.transfers.lock().await.insert(transfer_id, incoming);
                    let _ = self.transfer_updates.send(update);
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

    async fn finish_transfer(&self, state: IncomingTransfer) -> Result<()> {
        let pending = TransferProgress {
            transfer_id: state.transfer_id.clone(),
            filename: state.filename.clone(),
            direction: TransferDirection::Incoming,
            phase: TransferPhase::Transferring,
            completed_bytes: state.total_bytes,
            total_bytes: state.total_bytes,
        };
        let result = self.finish_transfer_inner(state).await;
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
            IncomingCipher::LegacyChunked { .. } => {
                // Protocol-v1 chunks were already authenticated and decrypted
                // independently before they were stored above.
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

pub fn parse_p2p_offer(body: &str) -> Option<FileOffer> {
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
            p2p: true,
            capability_b64: Some(capability_b64),
        } => FileOffer {
            transfer_id,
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
    if total_bytes > MAX_P2P_FILE_SIZE {
        bail!("P2P transfer exceeds the maximum size supported by one AES-256-GCM invocation");
    }
    let expected_encrypted = total_bytes
        .checked_add(GCM_TAG_LEN as u64)
        .context("encrypted P2P file size overflow")?;
    if encrypted_bytes != expected_encrypted {
        bail!("encrypted P2P file length does not match the plaintext length and GCM tag");
    }
    let expected_chunks = encrypted_bytes.div_ceil(CHUNK_SIZE as u64);
    if total_chunks == 0
        || total_chunks as u64 > MAX_P2P_CHUNKS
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
    if size > MAX_P2P_FILE_SIZE {
        bail!("P2P transfer exceeds the maximum size supported by one AES-256-GCM invocation");
    }
    Ok(())
}

pub fn validate_file_offer(offer: &FileOffer) -> Result<()> {
    let _ = usize::try_from(offer.total_bytes)
        .context("P2P file size does not fit this platform")?;
    validate_p2p_manifest(offer.total_bytes, offer.encrypted_bytes, offer.total_chunks)?;
    if offer.sha256.len() != 64 || !offer.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("file offer contains an invalid SHA-256 digest");
    }
    let _ = decode_key(&offer.key_b64)?;
    let nonce = STANDARD.decode(&offer.nonce_b64)?;
    if nonce.len() != 12 {
        bail!("file nonce must be exactly 12 bytes");
    }
    let capability = STANDARD.decode(&offer.capability_b64)?;
    if capability.len() != 32 {
        bail!("P2P transfer capability must be exactly 32 bytes");
    }
    Ok(())
}

/// Build a transport chunk from bytes that have already passed through the
/// single whole-file AES-GCM operation.
pub fn encrypted_offer_chunk(
    offer: &FileOffer,
    index: u32,
    ciphertext_slice: &[u8],
) -> Result<EncryptedChunk> {
    if index >= offer.total_chunks {
        bail!("requested ciphertext chunk is outside the file manifest");
    }
    let expected = expected_chunk_len(offer.encrypted_bytes, index as usize)?;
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
    let expected = expected_chunk_len(offer.encrypted_bytes, chunk.index as usize)?;
    if ciphertext.len() != expected {
        bail!("provider returned a ciphertext chunk with an invalid length");
    }
    Ok(ciphertext)
}

pub async fn send_file_p2p(
    client: &Client,
    room_id: &matrix_sdk::ruma::RoomId,
    file_path: &Path,
    data_dir: &Path,
    dht: &DhtHandle,
    updates: &broadcast::Sender<TransferProgress>,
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
        transfer_id: transfer_id.clone(),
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
    tokio::fs::write(&cache_path, &bytes).await?;
    set_private_file_permissions(&cache_path)?;

    dht.advertise_file(offer.clone(), cache_path.clone()).await?;

    let manifest = WirePacket::Manifest {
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
    send_packet(&room, &manifest).await?;
    let _ = updates.send(TransferProgress {
        transfer_id: offer.transfer_id.clone(),
        filename: offer.filename.clone(),
        direction: TransferDirection::Outgoing,
        phase: TransferPhase::Offered,
        completed_bytes: 0,
        total_bytes,
    });
    info!(digest = %digest, encrypted_bytes, "published whole-file encrypted P2P manifest to the Matrix room");
    Ok(digest)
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
    let safe_name = Path::new(filename)
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .unwrap_or("received-file.bin");
    let mut output = downloads_dir.join(safe_name);
    if tokio::fs::try_exists(&output).await.unwrap_or(false) {
        let stem = Path::new(safe_name)
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or("received-file");
        let extension = Path::new(safe_name).extension().and_then(OsStr::to_str);
        let suffix = &digest[..12];
        let renamed = match extension {
            Some(ext) => format!("{stem}-{suffix}.{ext}"),
            None => format!("{stem}-{suffix}"),
        };
        output = downloads_dir.join(renamed);
        if tokio::fs::try_exists(&output).await.unwrap_or(false) {
            let unique = uuid::Uuid::new_v4().to_string();
            let renamed = match extension {
                Some(ext) => format!("{stem}-{suffix}-{unique}.{ext}"),
                None => format!("{stem}-{suffix}-{unique}"),
            };
            output = downloads_dir.join(renamed);
        }
    }

    // Write a unique temporary file and rename only after full authentication,
    // plaintext-length validation, and SHA-256 verification have succeeded.
    let temporary = downloads_dir.join(format!(".thematrix-{}.part", uuid::Uuid::new_v4()));
    tokio::fs::write(&temporary, &bytes).await?;
    if let Err(error) = tokio::fs::rename(&temporary, &output).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error).context("could not move verified transfer into the Downloads directory");
    }
    info!(path = %output.display(), "received, authenticated, and saved file transfer");
    Ok(output)
}

pub async fn send_file(
    client: &Client,
    room_id: &matrix_sdk::ruma::RoomId,
    file_path: &Path,
    updates: &broadcast::Sender<TransferProgress>,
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
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let _ = updates.send(TransferProgress {
        transfer_id: transfer_id.clone(),
        filename: filename.clone(),
        direction: TransferDirection::Outgoing,
        phase: TransferPhase::Preparing,
        completed_bytes: 0,
        total_bytes,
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
        });
    }
    let _ = updates.send(TransferProgress {
        transfer_id,
        filename,
        direction: TransferDirection::Outgoing,
        phase: TransferPhase::Complete,
        completed_bytes: total_bytes,
        total_bytes,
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
            transfer_id,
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
    fn p2p_offer_accepts_files_larger_than_the_matrix_limit() {
        let total_bytes = MATRIX_MAX_FILE_SIZE as u64 + 1;
        let encrypted_bytes = total_bytes + GCM_TAG_LEN as u64;
        let total_chunks = encrypted_bytes.div_ceil(CHUNK_SIZE as u64) as u32;
        let offer = FileOffer {
            transfer_id: "large-p2p-test".to_owned(),
            filename: "large-file.bin".to_owned(),
            total_bytes,
            encrypted_bytes,
            total_chunks,
            sha256: "a".repeat(64),
            key_b64: STANDARD.encode([0_u8; 32]),
            nonce_b64: STANDARD.encode([0_u8; 12]),
            capability_b64: STANDARD.encode([1_u8; 32]),
        };

        assert!(validate_file_offer(&offer).is_ok());
        assert!(validate_v2_manifest(total_bytes, encrypted_bytes, total_chunks).is_err());
    }

    #[test]
    fn p2p_manifest_rejects_sizes_beyond_the_aes_gcm_invocation_limit() {
        let total_bytes = MAX_P2P_FILE_SIZE + 1;
        let encrypted_bytes = total_bytes + GCM_TAG_LEN as u64;
        let total_chunks = encrypted_bytes.div_ceil(CHUNK_SIZE as u64) as u32;

        assert!(validate_p2p_manifest(total_bytes, encrypted_bytes, total_chunks).is_err());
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
}
