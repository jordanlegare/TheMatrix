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
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::{
    crypto::{
        TransferKey, aad_for, decrypt_chunk, decode_key, encrypt_chunk,
        generate_transfer_material, nonce_for, validate_size,
    },
    dht::DhtHandle,
};

pub const PACKET_PREFIX: &str = "THEMATRIX/1 ";
pub const CHUNK_SIZE: usize = 24 * 1024;
pub const MAX_FILE_SIZE: usize = 512 * 1024 * 1024;
const MAX_CHUNKS: usize = MAX_FILE_SIZE.div_ceil(CHUNK_SIZE);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileOffer {
    pub transfer_id: String,
    pub filename: String,
    pub total_bytes: u64,
    pub total_chunks: u32,
    pub sha256: String,
    pub key_b64: String,
    pub nonce_prefix_b64: String,
    pub capability_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedChunk {
    pub index: u32,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WirePacket {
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

struct IncomingTransfer {
    filename: String,
    total_bytes: u64,
    total_chunks: usize,
    expected_sha256: String,
    key: TransferKey,
    nonce_prefix: [u8; 4],
    chunks: Vec<Option<Vec<u8>>>,
}

#[derive(Clone)]
pub struct PacketReceiver {
    downloads_dir: PathBuf,
    transfers: Arc<Mutex<HashMap<String, IncomingTransfer>>>,
    auto_download: Arc<AtomicBool>,
}

impl PacketReceiver {
    pub fn new(downloads_dir: PathBuf, auto_download: bool) -> Self {
        Self {
            downloads_dir,
            transfers: Arc::new(Mutex::new(HashMap::new())),
            auto_download: Arc::new(AtomicBool::new(auto_download)),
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
        let Some(json) = body.strip_prefix(PACKET_PREFIX) else {
            return Ok(());
        };
        if body.len() > 64 * 1024 {
            bail!("TheMatrix packet exceeds the 64 KiB message limit");
        }
        let packet: WirePacket = serde_json::from_str(json).context("invalid TheMatrix packet JSON")?;
        match packet {
            WirePacket::Manifest {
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
                // P2P manifests are handled by the Kademlia/libp2p worker. Do not
                // create a Matrix chunk receiver for a transfer whose data plane
                // is a direct libp2p connection.
                if p2p {
                    return Ok(());
                }
                let total_chunks = total_chunks as usize;
                if total_chunks == 0 || total_chunks > MAX_CHUNKS {
                    bail!("invalid chunk count in transfer manifest");
                }
                if total_bytes > MAX_FILE_SIZE as u64 {
                    bail!("incoming transfer exceeds the local size limit");
                }
                let prefix_bytes = STANDARD.decode(nonce_prefix_b64)?;
                let nonce_prefix: [u8; 4] = prefix_bytes
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("nonce prefix must be exactly 4 bytes"))?;
                let incoming = IncomingTransfer {
                    filename,
                    total_bytes,
                    total_chunks,
                    expected_sha256: sha256,
                    key: decode_key(&key_b64)?,
                    nonce_prefix,
                    chunks: vec![None; total_chunks],
                };
                self.transfers.lock().await.insert(transfer_id, incoming);
            }
            WirePacket::Chunk {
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
                    let index_usize = index as usize;
                    if index_usize >= state.total_chunks {
                        bail!("chunk index is outside the manifest range");
                    }
                    if state.chunks[index_usize].is_none() {
                        let nonce_bytes = STANDARD.decode(nonce_b64)?;
                        let nonce: [u8; 12] = nonce_bytes
                            .try_into()
                            .map_err(|_| anyhow::anyhow!("chunk nonce must be exactly 12 bytes"))?;
                        if nonce != nonce_for(state.nonce_prefix, index as u64) {
                            bail!("chunk nonce does not match the transfer manifest sequence");
                        }
                        let ciphertext = STANDARD.decode(ciphertext_b64)?;
                        let aad = aad_for(&transfer_id, index as u64, state.total_chunks as u32);
                        let plaintext = decrypt_chunk(&state.key, &nonce, &aad, &ciphertext)?;
                        state.chunks[index_usize] = Some(plaintext);
                    }
                    if state.chunks.iter().all(Option::is_some) {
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
        Ok(())
    }

    async fn finish_transfer(&self, state: IncomingTransfer) -> Result<()> {
        let chunks = state
            .chunks
            .into_iter()
            .map(|chunk| chunk.context("missing chunk in completed transfer"))
            .collect::<Result<Vec<_>>>()?;
        save_verified_file(
            &self.downloads_dir,
            &state.filename,
            state.total_bytes,
            &state.expected_sha256,
            chunks,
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
            total_chunks,
            sha256,
            key_b64,
            nonce_prefix_b64,
            p2p: true,
            capability_b64: Some(capability_b64),
        } => FileOffer {
            transfer_id,
            filename,
            total_bytes,
            total_chunks,
            sha256,
            key_b64,
            nonce_prefix_b64,
            capability_b64,
        },
        _ => return None,
    };
    validate_file_offer(&offer).ok()?;
    Some(offer)
}

pub fn validate_file_offer(offer: &FileOffer) -> Result<()> {
    validate_size(usize::try_from(offer.total_bytes).context("file size does not fit this platform")?, MAX_FILE_SIZE)?;
    if offer.sha256.len() != 64 || !offer.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("file offer contains an invalid SHA-256 digest");
    }
    let expected_chunks = offer.total_bytes.max(1).div_ceil(CHUNK_SIZE as u64) as u32;
    if offer.total_chunks == 0 || offer.total_chunks as usize > MAX_CHUNKS
        || offer.total_chunks != expected_chunks
    {
        bail!("file offer contains an invalid chunk count");
    }
    let _ = decode_key(&offer.key_b64)?;
    let nonce_prefix = STANDARD.decode(&offer.nonce_prefix_b64)?;
    if nonce_prefix.len() != 4 {
        bail!("nonce prefix must be exactly 4 bytes");
    }
    let capability = STANDARD.decode(&offer.capability_b64)?;
    if capability.len() != 32 {
        bail!("P2P transfer capability must be exactly 32 bytes");
    }
    Ok(())
}

pub fn encrypt_offer_chunk(offer: &FileOffer, index: u32, plaintext: &[u8]) -> Result<EncryptedChunk> {
    validate_file_offer(offer)?;
    if index >= offer.total_chunks {
        bail!("requested chunk index is outside the file manifest");
    }
    let key = decode_key(&offer.key_b64)?;
    let prefix_bytes = STANDARD.decode(&offer.nonce_prefix_b64)?;
    let prefix: [u8; 4] = prefix_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("nonce prefix must be exactly 4 bytes"))?;
    let nonce = nonce_for(prefix, index as u64);
    let aad = aad_for(&offer.transfer_id, index as u64, offer.total_chunks);
    let ciphertext = encrypt_chunk(&key, &nonce, &aad, plaintext)?;
    Ok(EncryptedChunk {
        index,
        nonce_b64: STANDARD.encode(nonce),
        ciphertext_b64: STANDARD.encode(ciphertext),
    })
}

pub fn decrypt_offer_chunk(offer: &FileOffer, chunk: &EncryptedChunk) -> Result<Vec<u8>> {
    validate_file_offer(offer)?;
    if chunk.index >= offer.total_chunks {
        bail!("provider returned a chunk index outside the file manifest");
    }
    let key = decode_key(&offer.key_b64)?;
    let prefix_bytes = STANDARD.decode(&offer.nonce_prefix_b64)?;
    let prefix: [u8; 4] = prefix_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("nonce prefix must be exactly 4 bytes"))?;
    let nonce_bytes = STANDARD.decode(&chunk.nonce_b64)?;
    let nonce: [u8; 12] = nonce_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("provider returned an invalid chunk nonce"))?;
    if nonce != nonce_for(prefix, chunk.index as u64) {
        bail!("provider returned a chunk with an unexpected nonce");
    }
    let ciphertext = STANDARD.decode(&chunk.ciphertext_b64)?;
    let aad = aad_for(&offer.transfer_id, chunk.index as u64, offer.total_chunks);
    decrypt_chunk(&key, &nonce, &aad, &ciphertext)
}

pub async fn send_file_p2p(
    client: &Client,
    room_id: &matrix_sdk::ruma::RoomId,
    file_path: &Path,
    data_dir: &Path,
    dht: &DhtHandle,
) -> Result<String> {
    let bytes = tokio::fs::read(file_path)
        .await
        .with_context(|| format!("could not read {}", file_path.display()))?;
    validate_size(bytes.len(), MAX_FILE_SIZE)?;
    let room = client
        .get_room(room_id)
        .context("selected Matrix room is not available")?;
    room.enable_encryption().await.context("could not enable Matrix room encryption")?;

    let filename = file_path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("shared-file.bin")
        .to_owned();
    let digest = hex::encode(Sha256::digest(&bytes));
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let (key, nonce_prefix) = generate_transfer_material()?;
    let mut capability = [0_u8; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut capability)
        .context("secure random source failed while creating P2P transfer capability")?;

    let offer = FileOffer {
        transfer_id: transfer_id.clone(),
        filename,
        total_bytes: bytes.len() as u64,
        total_chunks: bytes.len().max(1).div_ceil(CHUNK_SIZE) as u32,
        sha256: digest.clone(),
        key_b64: STANDARD.encode(key.0),
        nonce_prefix_b64: STANDARD.encode(nonce_prefix),
        capability_b64: STANDARD.encode(capability),
    };
    validate_file_offer(&offer)?;

    // Keep an immutable snapshot so the provider serves exactly the bytes whose
    // digest was announced, even if the original file changes or is removed.
    let shared_dir = data_dir.join("shared-files");
    tokio::fs::create_dir_all(&shared_dir).await?;
    let cache_path = shared_dir.join(format!("{}-{}.bin", offer.sha256, offer.transfer_id));
    tokio::fs::write(&cache_path, &bytes).await?;
    set_private_file_permissions(&cache_path)?;

    dht.advertise_file(offer.clone(), cache_path.clone()).await?;

    let manifest = WirePacket::Manifest {
        transfer_id: offer.transfer_id.clone(),
        filename: offer.filename.clone(),
        total_bytes: offer.total_bytes,
        total_chunks: offer.total_chunks,
        sha256: offer.sha256.clone(),
        key_b64: offer.key_b64.clone(),
        nonce_prefix_b64: offer.nonce_prefix_b64.clone(),
        p2p: true,
        capability_b64: Some(offer.capability_b64.clone()),
    };
    send_packet(&room, &manifest).await?;
    info!(digest = %digest, "published P2P file manifest to the encrypted Matrix room");
    Ok(digest)
}

pub async fn save_verified_file(
    downloads_dir: &Path,
    filename: &str,
    total_bytes: u64,
    expected_sha256: &str,
    chunks: Vec<Vec<u8>>,
) -> Result<PathBuf> {
    let mut bytes = Vec::with_capacity(total_bytes as usize);
    for chunk in chunks {
        bytes.extend_from_slice(&chunk);
    }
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
    }
    tokio::fs::write(&output, bytes).await?;
    info!(path = %output.display(), "received and verified file transfer");
    Ok(output)
}

pub async fn send_file(client: &Client, room_id: &matrix_sdk::ruma::RoomId, file_path: &Path) -> Result<String> {
    let bytes = tokio::fs::read(file_path)
        .await
        .with_context(|| format!("could not read {}", file_path.display()))?;
    validate_size(bytes.len(), MAX_FILE_SIZE)?;
    let room = client
        .get_room(room_id)
        .context("selected Matrix room is not available in this client")?;
    room.enable_encryption().await.context("could not enable Matrix room encryption")?;

    let filename = file_path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("shared-file.bin")
        .to_owned();
    let digest = hex::encode(Sha256::digest(&bytes));
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let (key, nonce_prefix) = generate_transfer_material()?;
    let total_chunks = bytes.len().max(1).div_ceil(CHUNK_SIZE) as u32;

    let manifest = WirePacket::Manifest {
        transfer_id: transfer_id.clone(),
        filename,
        total_bytes: bytes.len() as u64,
        total_chunks,
        sha256: digest.clone(),
        key_b64: STANDARD.encode(key.0),
        nonce_prefix_b64: STANDARD.encode(nonce_prefix),
        p2p: false,
        capability_b64: None,
    };
    send_packet(&room, &manifest).await?;

    if bytes.is_empty() {
        let nonce = nonce_for(nonce_prefix, 0);
        let aad = aad_for(&transfer_id, 0, total_chunks);
        let ciphertext = encrypt_chunk(&key, &nonce, &aad, &[])?;
        send_packet(
            &room,
            &WirePacket::Chunk {
                transfer_id,
                index: 0,
                nonce_b64: STANDARD.encode(nonce),
                ciphertext_b64: STANDARD.encode(ciphertext),
            },
        )
        .await?;
        return Ok(digest);
    }

    for (index, plaintext) in bytes.chunks(CHUNK_SIZE).enumerate() {
        let nonce = nonce_for(nonce_prefix, index as u64);
        let aad = aad_for(&transfer_id, index as u64, total_chunks);
        let ciphertext = encrypt_chunk(&key, &nonce, &aad, plaintext)?;
        let packet = WirePacket::Chunk {
            transfer_id: transfer_id.clone(),
            index: index as u32,
            nonce_b64: STANDARD.encode(nonce),
            ciphertext_b64: STANDARD.encode(ciphertext),
        };
        send_packet(&room, &packet).await?;
    }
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
