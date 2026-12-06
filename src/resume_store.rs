use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::transfer::FileOffer;

const RESUME_VERSION: u8 = 2;
pub const RESUME_CHECKPOINT_BYTES: u64 = 128 * 1024 * 1024;
const HASH_BUFFER_SIZE: usize = 64 * 1024;

/// The production checkpoint interval is fixed at 128 MiB. The opt-in
/// process-test feature permits a smaller interval so restart recovery can be
/// exercised with modest fixtures; release builds do not contain this override.
pub fn checkpoint_threshold_bytes() -> u64 {
    #[cfg(feature = "process-test")]
    if let Ok(value) = std::env::var("THEMATRIX_TEST_RESUME_CHECKPOINT_BYTES")
        && let Ok(bytes) = value.parse::<u64>()
        && bytes > 0
    {
        return bytes;
    }
    RESUME_CHECKPOINT_BYTES
}

#[derive(Debug, Serialize, Deserialize)]
struct ResumeRecord {
    version: u8,
    transfer_id: String,
    sha256: String,
    total_bytes: u64,
    total_chunks: u32,
    /// Legacy version-1 JSON bitmap, accepted only while migrating old state.
    #[serde(default, skip_serializing)]
    received_chunks: Vec<bool>,
    /// Version-2 compact bitset. One bit represents one completed chunk.
    #[serde(default)]
    received_chunks_bits_b64: Option<String>,
}

pub struct ResumeFiles {
    pub partial_path: PathBuf,
    pub metadata_path: PathBuf,
    pub received_chunks: Vec<bool>,
    /// Authenticated bytes not yet covered by the last durable bitmap checkpoint.
    pub unsaved_bytes: u64,
}

fn safe_transfer_suffix(transfer_id: &str) -> String {
    hex::encode(Sha256::digest(transfer_id.as_bytes()))
}

fn encode_received_chunks(chunks: &[bool]) -> String {
    let mut packed = vec![0_u8; chunks.len().div_ceil(8)];
    for (index, received) in chunks.iter().enumerate() {
        if *received {
            packed[index / 8] |= 1 << (index % 8);
        }
    }
    STANDARD.encode(packed)
}

fn decode_received_chunks(encoded: &str, count: usize) -> Option<Vec<bool>> {
    let packed = STANDARD.decode(encoded).ok()?;
    if packed.len() != count.div_ceil(8) {
        return None;
    }
    if !count.is_multiple_of(8) {
        let valid_bits = (1_u16 << (count % 8)) - 1;
        if u16::from(*packed.last()?) & !valid_bits != 0 {
            return None;
        }
    }
    Some((0..count).map(|index| packed[index / 8] & (1 << (index % 8)) != 0).collect())
}

pub async fn prepare(downloads_dir: &Path, offer: &FileOffer) -> Result<ResumeFiles> {
    crate::transfer::validate_file_offer(offer)
        .context("cannot prepare resume state from an invalid transfer offer")?;
    tokio::fs::create_dir_all(downloads_dir).await
        .context("could not create download directory")?;
    let suffix = safe_transfer_suffix(&offer.transfer_id);
    let partial_path = downloads_dir.join(format!(".thematrix-{suffix}.part"));
    let metadata_path = downloads_dir.join(format!(".thematrix-{suffix}.resume.json"));
    let mut received_chunks = vec![false; offer.total_chunks as usize];

    if let Ok(bytes) = tokio::fs::read(&metadata_path).await
        && let Ok(record) = serde_json::from_slice::<ResumeRecord>(&bytes)
        && record.transfer_id == offer.transfer_id
        && record.sha256 == offer.sha256
        && record.total_bytes == offer.total_bytes
        && record.total_chunks == offer.total_chunks
    {
        let saved_chunks = match record.version {
            1 if record.received_chunks.len() == offer.total_chunks as usize => {
                Some(record.received_chunks)
            }
            2 => record.received_chunks_bits_b64.as_deref()
                .and_then(|encoded| decode_received_chunks(encoded, offer.total_chunks as usize)),
            _ => None,
        };
        if let Some(saved_chunks) = saved_chunks
            && let Ok(metadata) = tokio::fs::metadata(&partial_path).await
            && metadata.len() == offer.total_bytes
        {
            received_chunks = saved_chunks;
        }
    }

    if !tokio::fs::try_exists(&partial_path).await.unwrap_or(false)
        || tokio::fs::metadata(&partial_path).await.map(|m| m.len()).unwrap_or(u64::MAX) != offer.total_bytes
    {
        let file = tokio::fs::File::create(&partial_path).await
            .context("could not create resumable partial download")?;
        file.set_len(offer.total_bytes).await
            .context("could not size resumable partial download")?;
        received_chunks.fill(false);
        let _ = tokio::fs::remove_file(&metadata_path).await;
    } else if !tokio::fs::try_exists(&metadata_path).await.unwrap_or(false) {
        received_chunks.fill(false);
    }
    restrict_file_permissions(&partial_path)?;
    Ok(ResumeFiles { partial_path, metadata_path, received_chunks, unsaved_bytes: 0 })
}

pub async fn write_chunk(path: &Path, offset: u64, bytes: &[u8]) -> Result<()> {
    let mut file = tokio::fs::OpenOptions::new().write(true).open(path).await
        .with_context(|| format!("could not open partial transfer {}", path.display()))?;
    file.seek(std::io::SeekFrom::Start(offset)).await
        .context("could not seek partial transfer file")?;
    file.write_all(bytes).await
        .context("could not write authenticated transfer chunk")?;
    file.flush().await.context("could not flush authenticated transfer chunk")?;
    // Stable-storage synchronization is batched by save_progress so a large
    // transfer does not issue one fsync for every 24 KiB chunk.
    Ok(())
}

pub async fn save_progress(offer: &FileOffer, files: &mut ResumeFiles) -> Result<()> {
    // Commit data before committing the bitmap. A crash before this checkpoint
    // may cause recent chunks to be fetched again, but can never mark unsynced
    // bytes as durably received.
    let partial_file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&files.partial_path)
        .await
        .context("could not open partial download for checkpoint synchronization")?;
    partial_file.sync_data().await
        .context("could not sync authenticated partial download before checkpoint")?;

    let record = ResumeRecord {
        version: RESUME_VERSION,
        transfer_id: offer.transfer_id.clone(),
        sha256: offer.sha256.clone(),
        total_bytes: offer.total_bytes,
        total_chunks: offer.total_chunks,
        received_chunks: Vec::new(),
        received_chunks_bits_b64: Some(encode_received_chunks(&files.received_chunks)),
    };
    let bytes = serde_json::to_vec(&record).context("could not serialize resume state")?;
    let temporary = files.metadata_path.with_extension(format!("resume.{}.tmp", uuid::Uuid::new_v4()));
    tokio::fs::write(&temporary, bytes).await.context("could not write resume state")?;
    restrict_file_permissions(&temporary)?;
    let metadata_file = tokio::fs::OpenOptions::new().write(true).open(&temporary).await
        .context("could not open temporary resume state for syncing")?;
    metadata_file.sync_all().await.context("could not sync temporary resume state")?;
    #[cfg(windows)]
    if tokio::fs::try_exists(&files.metadata_path).await.unwrap_or(false) {
        tokio::fs::remove_file(&files.metadata_path).await
            .context("could not replace resume state")?;
    }
    if let Err(error) = tokio::fs::rename(&temporary, &files.metadata_path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error).context("could not atomically save resume state");
    }
    files.unsaved_bytes = 0;
    Ok(())
}

/// Verify the final plaintext digest from disk, then atomically move the
/// completed file into Downloads. No complete-file Vec is ever allocated.
pub async fn finalize(downloads_dir: &Path, offer: &FileOffer, files: &mut ResumeFiles) -> Result<PathBuf> {
    if files.received_chunks.iter().any(|received| !received) {
        bail!("cannot finalize a transfer with missing chunks");
    }
    let metadata = tokio::fs::metadata(&files.partial_path).await
        .context("could not inspect completed partial download")?;
    if metadata.len() != offer.total_bytes {
        bail!("completed partial download has an invalid length");
    }
    let digest = hash_file(&files.partial_path).await?;
    if digest != offer.sha256 {
        // Never keep a completion bitmap that points at corrupt or non-durable
        // bytes. Reset the partial file so a replay downloads every chunk again.
        let partial = tokio::fs::OpenOptions::new().write(true).open(&files.partial_path).await
            .context("could not reopen corrupt partial download")?;
        partial.set_len(0).await.context("could not reset corrupt partial download")?;
        partial.set_len(offer.total_bytes).await.context("could not resize reset partial download")?;
        partial.sync_all().await.context("could not sync reset partial download")?;
        files.received_chunks.fill(false);
        save_progress(offer, files).await?;
        bail!("completed transfer SHA-256 does not match its manifest; partial download was reset for retry");
    }

    let destination = crate::download_store::install_verified_file(
        &files.partial_path,
        downloads_dir,
        &offer.filename,
        &digest,
    ).await?;
    let _ = tokio::fs::remove_file(&files.metadata_path).await;
    Ok(destination)
}

async fn hash_file(path: &Path) -> Result<String> {
    let mut file = tokio::fs::File::open(path).await
        .with_context(|| format!("could not open {} for verification", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; HASH_BUFFER_SIZE];
    loop {
        let count = file.read(&mut buffer).await?;
        if count == 0 { break; }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn restrict_file_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("could not restrict permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn partial_chunks_survive_restart_and_finalize_from_disk() {
        let dir = std::env::temp_dir().join(format!("thematrix-resume-{}", uuid::Uuid::new_v4()));
        let bytes = b"authenticated data split into chunks";
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: "resume-integration-test".to_owned(),
            origin_room_id: None,
            filename: "resumed.txt".to_owned(),
            total_bytes: bytes.len() as u64,
            encrypted_bytes: bytes.len() as u64 + 16,
            total_chunks: 1,
            sha256: hex::encode(Sha256::digest(bytes)),
            key_b64: STANDARD.encode([0_u8; 32]),
            nonce_b64: STANDARD.encode([0_u8; 4]),
            capability_b64: STANDARD.encode([1_u8; 32]),
        };

        let mut files = prepare(&dir, &offer).await.expect("create resume state");
        write_chunk(&files.partial_path, 0, bytes).await.expect("write chunk");
        files.received_chunks[0] = true;
        files.unsaved_bytes = bytes.len() as u64;
        save_progress(&offer, &mut files).await.expect("persist bitmap");
        assert_eq!(files.unsaved_bytes, 0);

        let mut resumed = prepare(&dir, &offer).await.expect("reopen resume state");
        assert_eq!(resumed.received_chunks, vec![true]);
        let saved = finalize(&dir, &offer, &mut resumed).await.expect("finalize verified file");
        assert_eq!(tokio::fs::read(&saved).await.expect("read result"), bytes);

        tokio::fs::remove_dir_all(&dir).await.expect("remove test directory");
    }

    #[test]
    fn compact_resume_bitmap_round_trips_and_rejects_trailing_bits() {
        let bits = vec![true, false, true, true, false, false, true, false, true, true, false];
        let encoded = encode_received_chunks(&bits);
        assert_eq!(decode_received_chunks(&encoded, bits.len()), Some(bits));
        assert!(decode_received_chunks(&STANDARD.encode([0_u8, 0b0000_0010]), 9).is_none());
    }

    #[tokio::test]
    async fn version_one_resume_bitmap_is_migrated() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-resume-v1-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create resume directory");
        let offer = FileOffer {
            protocol_version: 3,
            transfer_id: "resume-v1-migration".to_owned(),
            origin_room_id: None,
            filename: "legacy-resume.bin".to_owned(),
            total_bytes: 4,
            encrypted_bytes: 20,
            total_chunks: 1,
            sha256: "a".repeat(64),
            key_b64: STANDARD.encode([0_u8; 32]),
            nonce_b64: STANDARD.encode([0_u8; 4]),
            capability_b64: STANDARD.encode([1_u8; 32]),
        };
        let suffix = safe_transfer_suffix(&offer.transfer_id);
        let partial_path = directory.join(format!(".thematrix-{suffix}.part"));
        let metadata_path = directory.join(format!(".thematrix-{suffix}.resume.json"));
        let partial = tokio::fs::File::create(&partial_path).await.expect("create partial file");
        partial.set_len(offer.total_bytes).await.expect("size partial file");
        let old_record = serde_json::json!({
            "version": 1,
            "transfer_id": offer.transfer_id.clone(),
            "sha256": offer.sha256.clone(),
            "total_bytes": offer.total_bytes,
            "total_chunks": offer.total_chunks,
            "received_chunks": [true]
        });
        tokio::fs::write(&metadata_path, serde_json::to_vec(&old_record).unwrap())
            .await.expect("write old resume record");

        let migrated = prepare(&directory, &offer).await.expect("migrate version-one state");
        assert_eq!(migrated.received_chunks, vec![true]);
        assert_eq!(migrated.unsaved_bytes, 0);
        tokio::fs::remove_dir_all(&directory).await.expect("remove resume directory");
    }

    #[tokio::test]
    async fn mismatched_resume_metadata_is_discarded() {
        let dir = std::env::temp_dir().join(format!("thematrix-resume-reset-{}", uuid::Uuid::new_v4()));
        let mut offer = FileOffer {
            protocol_version: 3,
            transfer_id: "resume-reset-test".to_owned(),
            origin_room_id: None,
            filename: "reset.bin".to_owned(),
            total_bytes: 4,
            encrypted_bytes: 20,
            total_chunks: 1,
            sha256: "a".repeat(64),
            key_b64: STANDARD.encode([0_u8; 32]),
            nonce_b64: STANDARD.encode([0_u8; 4]),
            capability_b64: STANDARD.encode([1_u8; 32]),
        };
        let files = prepare(&dir, &offer).await.expect("create first resume state");
        let changed = FileOffer { sha256: "b".repeat(64), ..offer.clone() };
        let mut files = files;
        let _ = save_progress(&changed, &mut files).await;
        offer.sha256 = "c".repeat(64);
        let resumed = prepare(&dir, &offer).await.expect("reset mismatched state");
        assert_eq!(resumed.received_chunks, vec![false]);
        tokio::fs::remove_dir_all(&dir).await.expect("remove test directory");
    }
}
