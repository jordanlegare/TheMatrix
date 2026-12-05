use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tracing::warn;

use crate::transfer::FileOffer;

const CATALOG_VERSION: u8 = 1;
const MAX_PROVIDER_CATALOG_ENTRIES: usize = 10_000;
const HASH_BUFFER_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProviderEntry {
    offer: FileOffer,
    cache_file: String,
    ciphertext_sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ProviderCatalogFile {
    version: u8,
    entries: Vec<ProviderEntry>,
}

/// Durable index of encrypted P2P snapshots. The file itself contains transfer
/// capabilities and encryption keys, so it is written with owner-only access.
pub struct ProviderCatalog {
    catalog_path: PathBuf,
    shared_dir: PathBuf,
    entries: HashMap<String, ProviderEntry>,
}

impl ProviderCatalog {
    pub async fn load(data_dir: &Path) -> Result<Self> {
        let shared_dir = data_dir.join("shared-files");
        tokio::fs::create_dir_all(&shared_dir).await
            .context("could not create encrypted provider snapshot directory")?;
        let catalog_path = data_dir.join("provider-catalog.json");
        let mut catalog = Self {
            catalog_path,
            shared_dir,
            entries: HashMap::new(),
        };

        match tokio::fs::read(&catalog.catalog_path).await {
            Ok(bytes) => match serde_json::from_slice::<ProviderCatalogFile>(&bytes) {
                Ok(saved) if saved.version == CATALOG_VERSION => {
                    for entry in saved.entries.into_iter().take(MAX_PROVIDER_CATALOG_ENTRIES) {
                        if valid_cache_filename(&entry.cache_file)
                            && entry.ciphertext_sha256.len() == 64
                            && entry.ciphertext_sha256.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            catalog.entries.insert(entry.offer.transfer_id.clone(), entry);
                        }
                    }
                }
                Ok(saved) => warn!(version = saved.version, "ignoring unsupported provider catalog version"),
                Err(error) => warn!(%error, "ignoring corrupt provider catalog; encrypted snapshots were left untouched"),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("could not read provider catalog"),
        }
        Ok(catalog)
    }

    /// Restore only entries whose immutable encrypted snapshot still matches
    /// both the manifest length and its recorded ciphertext digest.
    pub async fn restore(&mut self) -> Vec<(FileOffer, PathBuf)> {
        let mut restored = Vec::new();
        let mut invalid = Vec::new();
        for (transfer_id, entry) in &self.entries {
            let path = self.shared_dir.join(&entry.cache_file);
            let result = async {
                crate::transfer::validate_file_offer(&entry.offer)
                    .context("provider catalog contains an invalid transfer manifest")?;
                if transfer_id != &entry.offer.transfer_id {
                    bail!("provider catalog key does not match its transfer manifest");
                }
                let metadata = tokio::fs::metadata(&path).await
                    .context("snapshot is missing")?;
                if metadata.len() != entry.offer.encrypted_bytes {
                    bail!("snapshot length does not match its manifest");
                }
                let digest = hash_file(&path).await?;
                if digest != entry.ciphertext_sha256 {
                    bail!("snapshot ciphertext digest does not match provider catalog");
                }
                Ok::<(), anyhow::Error>(())
            }.await;
            match result {
                Ok(()) => restored.push((entry.offer.clone(), path)),
                Err(error) => {
                    warn!(%transfer_id, %error, "not restoring unavailable or modified P2P provider snapshot");
                    invalid.push(transfer_id.clone());
                }
            }
        }
        for transfer_id in invalid {
            self.entries.remove(&transfer_id);
        }
        if let Err(error) = self.save().await {
            warn!(%error, "could not persist provider catalog after pruning invalid snapshots");
        }
        restored
    }

    pub async fn register(&mut self, offer: FileOffer, snapshot: &Path) -> Result<()> {
        if !self.entries.contains_key(&offer.transfer_id)
            && self.entries.len() >= MAX_PROVIDER_CATALOG_ENTRIES
        {
            bail!(
                "provider catalog reached its {}-share limit; existing encrypted snapshots were left unchanged",
                MAX_PROVIDER_CATALOG_ENTRIES
            );
        }
        crate::transfer::validate_file_offer(&offer)
            .context("refusing to persist an invalid provider manifest")?;
        let parent = snapshot.parent().context("provider snapshot has no parent directory")?;
        if parent != self.shared_dir {
            bail!("provider snapshot must be stored in the TheMatrix shared-files directory");
        }
        let cache_file = snapshot.file_name()
            .and_then(|name| name.to_str())
            .filter(|name| valid_cache_filename(name))
            .context("provider snapshot filename is invalid")?
            .to_owned();
        let metadata = tokio::fs::metadata(snapshot).await
            .context("could not inspect encrypted provider snapshot")?;
        if metadata.len() != offer.encrypted_bytes {
            bail!("encrypted provider snapshot length does not match its manifest");
        }
        let ciphertext_sha256 = hash_file(snapshot).await?;
        let transfer_id = offer.transfer_id.clone();
        let previous = self.entries.insert(transfer_id.clone(), ProviderEntry {
            offer,
            cache_file,
            ciphertext_sha256,
        });
        if let Err(error) = self.save().await {
            // Keep the in-memory view aligned with the last durable catalog.
            if let Some(previous) = previous {
                self.entries.insert(transfer_id, previous);
            } else {
                self.entries.remove(&transfer_id);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Remove a provider entry from the durable catalogue without touching
    /// the downloaded plaintext file. The caller removes the returned encrypted
    /// serving snapshot after Kademlia has stopped advertising the content.
    pub async fn unregister(&mut self, transfer_id: &str) -> Result<Option<(FileOffer, PathBuf)>> {
        let Some(entry) = self.entries.remove(transfer_id) else {
            return Ok(None);
        };
        let snapshot = (entry.offer.clone(), self.shared_dir.join(&entry.cache_file));
        if let Err(error) = self.save().await {
            // A failed durable update must not leave the in-memory provider view
            // different from the catalogue that will be loaded after restart.
            self.entries.insert(transfer_id.to_owned(), entry);
            return Err(error);
        }
        Ok(Some(snapshot))
    }

    pub async fn save(&self) -> Result<()> {
        if let Some(parent) = self.catalog_path.parent() {
            tokio::fs::create_dir_all(parent).await
                .context("could not create provider catalog directory")?;
        }
        let mut entries = self.entries.values().cloned().collect::<Vec<_>>();
        entries.sort_by(|left, right| left.offer.transfer_id.cmp(&right.offer.transfer_id));
        let bytes = serde_json::to_vec_pretty(&ProviderCatalogFile {
            version: CATALOG_VERSION,
            entries,
        }).context("could not serialize provider catalog")?;
        let temporary = self.catalog_path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
        tokio::fs::write(&temporary, bytes).await
            .context("could not write provider catalog")?;
        restrict_file_permissions(&temporary).await?;
        #[cfg(windows)]
        if tokio::fs::try_exists(&self.catalog_path).await.unwrap_or(false) {
            if let Err(error) = tokio::fs::remove_file(&self.catalog_path).await {
                let _ = tokio::fs::remove_file(&temporary).await;
                return Err(error).context("could not replace provider catalog");
            }
        }
        if let Err(error) = tokio::fs::rename(&temporary, &self.catalog_path).await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("could not atomically install provider catalog");
        }
        Ok(())
    }
}

fn valid_cache_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name == Path::new(name).file_name().and_then(|s| s.to_str()).unwrap_or("")
        && !name.contains('/') && !name.contains('\\')
        && name.ends_with(".enc")
}

pub(crate) async fn hash_file(path: &Path) -> Result<String> {
    let mut file = tokio::fs::File::open(path).await
        .with_context(|| format!("could not open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; HASH_BUFFER_SIZE];
    loop {
        let count = file.read(&mut buffer).await
            .with_context(|| format!("could not read {}", path.display()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

async fn restrict_file_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("could not restrict permissions on {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::FileOffer;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sha2::Digest;

    fn offer(bytes: &[u8]) -> FileOffer {
        let digest = hex::encode(Sha256::digest(bytes));
        FileOffer {
            protocol_version: 2,
            transfer_id: "provider-test-transfer".to_owned(),
            origin_room_id: None,
            filename: "test.bin".to_owned(),
            total_bytes: bytes.len().saturating_sub(16) as u64,
            encrypted_bytes: bytes.len() as u64,
            total_chunks: 1,
            sha256: digest,
            key_b64: STANDARD.encode([0_u8; 32]),
            nonce_b64: STANDARD.encode([0_u8; 12]),
            capability_b64: STANDARD.encode([1_u8; 32]),
        }
    }

    #[tokio::test]
    async fn provider_catalog_restores_only_matching_snapshots() {
        let dir = std::env::temp_dir().join(format!("thematrix-provider-{}", uuid::Uuid::new_v4()));
        let shared = dir.join("shared-files");
        tokio::fs::create_dir_all(&shared).await.expect("create snapshot directory");
        let snapshot = shared.join("digest-transfer.enc");
        let bytes = b"encrypted snapshot";
        tokio::fs::write(&snapshot, bytes).await.expect("write snapshot");
        let mut catalog = ProviderCatalog::load(&dir).await.expect("load catalog");
        catalog.register(offer(bytes), &snapshot).await.expect("register snapshot");

        let mut restored = ProviderCatalog::load(&dir).await.expect("reload catalog");
        let files = restored.restore().await;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0.transfer_id, "provider-test-transfer");

        tokio::fs::write(&snapshot, b"modified").await.expect("tamper snapshot");
        let mut restored = ProviderCatalog::load(&dir).await.expect("reload catalog");
        assert!(restored.restore().await.is_empty());

        tokio::fs::remove_dir_all(dir).await.expect("remove test directory");
    }

    #[tokio::test]
    async fn provider_catalog_unregisters_a_seed_and_persists_the_removal() {
        let dir = std::env::temp_dir().join(format!("thematrix-provider-unregister-{}", uuid::Uuid::new_v4()));
        let shared = dir.join("shared-files");
        tokio::fs::create_dir_all(&shared).await.expect("create snapshot directory");
        let snapshot = shared.join("unregister-transfer.enc");
        let bytes = b"encrypted snapshot";
        tokio::fs::write(&snapshot, bytes).await.expect("write snapshot");
        let mut catalog = ProviderCatalog::load(&dir).await.expect("load catalog");
        catalog.register(offer(bytes), &snapshot).await.expect("register snapshot");

        let removed = catalog.unregister("provider-test-transfer").await
            .expect("unregister provider").expect("provider entry exists");
        assert_eq!(removed.1, snapshot);
        assert!(tokio::fs::try_exists(&snapshot).await.expect("snapshot remains until caller cleanup"));

        let mut restored = ProviderCatalog::load(&dir).await.expect("reload catalogue");
        assert!(restored.restore().await.is_empty());
        assert!(restored.entries.is_empty());

        tokio::fs::remove_file(snapshot).await.expect("remove encrypted snapshot");
        tokio::fs::remove_dir_all(dir).await.expect("remove test directory");
    }

    #[tokio::test]
    async fn provider_catalog_rejects_new_entries_at_capacity_without_evicting_existing_shares() {
        let dir = std::env::temp_dir().join(format!("thematrix-provider-cap-{}", uuid::Uuid::new_v4()));
        let shared = dir.join("shared-files");
        tokio::fs::create_dir_all(&shared).await.expect("create snapshot directory");
        let base_offer = offer(b"encrypted snapshot");
        let mut catalog = ProviderCatalog {
            catalog_path: dir.join("provider-catalog.json"),
            shared_dir: shared.clone(),
            entries: HashMap::new(),
        };
        for index in 0..MAX_PROVIDER_CATALOG_ENTRIES {
            let mut entry_offer = base_offer.clone();
            entry_offer.transfer_id = format!("existing-{index}");
            catalog.entries.insert(entry_offer.transfer_id.clone(), ProviderEntry {
                offer: entry_offer,
                cache_file: format!("existing-{index}.enc"),
                ciphertext_sha256: "0".repeat(64),
            });
        }

        let snapshot = shared.join("new-transfer.enc");
        let result = catalog.register(base_offer, &snapshot).await;
        assert!(result.is_err());
        assert_eq!(catalog.entries.len(), MAX_PROVIDER_CATALOG_ENTRIES);
        assert!(catalog.entries.contains_key("existing-0"));
        assert!(catalog.entries.contains_key("existing-9999"));
        assert!(!tokio::fs::try_exists(snapshot).await.expect("check snapshot"));

        tokio::fs::remove_dir_all(dir).await.expect("remove test directory");
    }

    #[tokio::test]
    async fn provider_catalog_rolls_back_memory_when_atomic_save_fails() {
        let dir = std::env::temp_dir().join(format!("thematrix-provider-rollback-{}", uuid::Uuid::new_v4()));
        let shared = dir.join("shared-files");
        tokio::fs::create_dir_all(&shared).await.expect("create snapshot directory");

        let bytes = b"encrypted snapshot";
        let snapshot = shared.join("rollback-transfer.enc");
        tokio::fs::write(&snapshot, bytes).await.expect("write snapshot");

        // A directory at the destination makes the final atomic rename fail on
        // both Unix and Windows, after the in-memory candidate has been inserted.
        let catalog_path = dir.join("provider-catalog.json");
        tokio::fs::create_dir_all(&catalog_path).await.expect("create blocking catalog directory");
        let mut catalog = ProviderCatalog {
            catalog_path,
            shared_dir: shared,
            entries: HashMap::new(),
        };

        let result = catalog.register(offer(bytes), &snapshot).await;
        assert!(result.is_err());
        assert!(catalog.entries.is_empty(), "failed persistence must roll back the in-memory entry");
        assert!(tokio::fs::try_exists(&snapshot).await.expect("inspect source snapshot"));

        tokio::fs::remove_dir_all(dir).await.expect("remove test directory");
    }

    #[tokio::test]
    async fn provider_catalog_prunes_missing_snapshots() {
        let dir = std::env::temp_dir().join(format!("thematrix-provider-missing-{}", uuid::Uuid::new_v4()));
        let shared = dir.join("shared-files");
        tokio::fs::create_dir_all(&shared).await.expect("create snapshot directory");
        let snapshot = shared.join("digest-transfer.enc");
        tokio::fs::write(&snapshot, b"encrypted snapshot").await.expect("write snapshot");
        let mut catalog = ProviderCatalog::load(&dir).await.expect("load catalog");
        catalog.register(offer(b"encrypted snapshot"), &snapshot).await.expect("register snapshot");
        tokio::fs::remove_file(&snapshot).await.expect("remove snapshot");

        let mut restored = ProviderCatalog::load(&dir).await.expect("reload catalog");
        assert!(restored.restore().await.is_empty());
        assert!(restored.entries.is_empty());

        tokio::fs::remove_dir_all(dir).await.expect("remove test directory");
    }
}
