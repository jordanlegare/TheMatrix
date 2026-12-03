use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::transfer::FileOffer;

const RESUME_VERSION: u8 = 1;
const HASH_BUFFER_SIZE: usize = 64 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct ResumeRecord {
    version: u8,
    transfer_id: String,
    sha256: String,
    total_bytes: u64,
    total_chunks: u32,
    received_chunks: Vec<bool>,
}

pub struct ResumeFiles {
    pub partial_path: PathBuf,
    pub metadata_path: PathBuf,
    pub received_chunks: Vec<bool>,
}

fn safe_transfer_suffix(transfer_id: &str) -> String {
    hex::encode(Sha256::digest(transfer_id.as_bytes()))
}

pub async fn prepare(downloads_dir: &Path, offer: &FileOffer) -> Result<ResumeFiles> {
    tokio::fs::create_dir_all(downloads_dir).await
        .context("could not create download directory")?;
    let suffix = safe_transfer_suffix(&offer.transfer_id);
    let partial_path = downloads_dir.join(format!(".thematrix-{suffix}.part"));
    let metadata_path = downloads_dir.join(format!(".thematrix-{suffix}.resume.json"));
    let mut received_chunks = vec![false; offer.total_chunks as usize];

    if let Ok(bytes) = tokio::fs::read(&metadata_path).await {
        match serde_json::from_slice::<ResumeRecord>(&bytes) {
            Ok(record)
                if record.version == RESUME_VERSION
                    && record.transfer_id == offer.transfer_id
                    && record.sha256 == offer.sha256
                    && record.total_bytes == offer.total_bytes
                    && record.total_chunks == offer.total_chunks
                    && record.received_chunks.len() == offer.total_chunks as usize =>
            {
                if let Ok(metadata) = tokio::fs::metadata(&partial_path).await {
                    if metadata.len() == offer.total_bytes {
                        received_chunks = record.received_chunks;
                    }
                }
            }
            _ => {}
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
    Ok(ResumeFiles { partial_path, metadata_path, received_chunks })
}

pub async fn write_chunk(path: &Path, offset: u64, bytes: &[u8]) -> Result<()> {
    let mut file = tokio::fs::OpenOptions::new().write(true).open(path).await
        .with_context(|| format!("could not open partial transfer {}", path.display()))?;
    file.seek(std::io::SeekFrom::Start(offset)).await
        .context("could not seek partial transfer file")?;
    file.write_all(bytes).await
        .context("could not write authenticated transfer chunk")?;
    file.flush().await.context("could not flush authenticated transfer chunk")?;
    // Data must reach stable storage before its completion bit is committed.
    file.sync_data().await.context("could not sync authenticated transfer chunk")?;
    Ok(())
}

pub async fn save_progress(offer: &FileOffer, files: &ResumeFiles) -> Result<()> {
    let record = ResumeRecord {
        version: RESUME_VERSION,
        transfer_id: offer.transfer_id.clone(),
        sha256: offer.sha256.clone(),
        total_bytes: offer.total_bytes,
        total_chunks: offer.total_chunks,
        received_chunks: files.received_chunks.clone(),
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

    let safe_name = Path::new(&offer.filename)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .unwrap_or("received-file.bin");
    let mut destination = downloads_dir.join(safe_name);
    if tokio::fs::try_exists(&destination).await.unwrap_or(false) {
        let stem = Path::new(safe_name).file_stem().and_then(|s| s.to_str()).unwrap_or("received-file");
        let extension = Path::new(safe_name).extension().and_then(|s| s.to_str());
        let renamed = match extension {
            Some(ext) => format!("{stem}-{}.{}", &digest[..12], ext),
            None => format!("{stem}-{}", &digest[..12]),
        };
        destination = downloads_dir.join(renamed);
        if tokio::fs::try_exists(&destination).await.unwrap_or(false) {
            let unique = uuid::Uuid::new_v4();
            let renamed = match extension {
                Some(ext) => format!("{stem}-{}-{unique}.{}", &digest[..12], ext),
                None => format!("{stem}-{}-{unique}", &digest[..12]),
            };
            destination = downloads_dir.join(renamed);
        }
    }
    tokio::fs::rename(&files.partial_path, &destination).await
        .context("could not move verified streamed download into Downloads")?;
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
            filename: "resumed.txt".to_owned(),
            total_bytes: bytes.len() as u64,
            encrypted_bytes: bytes.len() as u64 + 16,
            total_chunks: 1,
            sha256: hex::encode(Sha256::digest(bytes)),
            key_b64: String::new(),
            nonce_b64: String::new(),
            capability_b64: String::new(),
        };

        let mut files = prepare(&dir, &offer).await.expect("create resume state");
        write_chunk(&files.partial_path, 0, bytes).await.expect("write chunk");
        files.received_chunks[0] = true;
        save_progress(&offer, &files).await.expect("persist bitmap");

        let mut resumed = prepare(&dir, &offer).await.expect("reopen resume state");
        assert_eq!(resumed.received_chunks, vec![true]);
        let saved = finalize(&dir, &offer, &mut resumed).await.expect("finalize verified file");
        assert_eq!(tokio::fs::read(&saved).await.expect("read result"), bytes);

        tokio::fs::remove_dir_all(&dir).await.expect("remove test directory");
    }

    #[tokio::test]
    async fn mismatched_resume_metadata_is_discarded() {
        let dir = std::env::temp_dir().join(format!("thematrix-resume-reset-{}", uuid::Uuid::new_v4()));
        let mut offer = FileOffer {
            protocol_version: 3,
            transfer_id: "resume-reset-test".to_owned(),
            filename: "reset.bin".to_owned(),
            total_bytes: 4,
            encrypted_bytes: 20,
            total_chunks: 1,
            sha256: "a".repeat(64),
            key_b64: String::new(),
            nonce_b64: String::new(),
            capability_b64: String::new(),
        };
        let files = prepare(&dir, &offer).await.expect("create first resume state");
        let changed = FileOffer { sha256: "b".repeat(64), ..offer.clone() };
        let _ = save_progress(&changed, &files).await;
        offer.sha256 = "c".repeat(64);
        let resumed = prepare(&dir, &offer).await.expect("reset mismatched state");
        assert_eq!(resumed.received_chunks, vec![false]);
        tokio::fs::remove_dir_all(&dir).await.expect("remove test directory");
    }
}
