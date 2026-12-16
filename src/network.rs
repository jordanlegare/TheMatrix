//! A view of one running worker generation. No wire offers leave the core.
use crate::{dht::DhtHandle, transfer::TransferPhase};

use crate::transfer::{TransferDirection, TransferProgress};

pub struct LocalTransfer {
    pub filename: String,
    pub transfer_id: String,
    pub phase: Option<TransferPhase>,
    pub completed: u64,
    pub total: u64,
    pub seeding: bool,
}

impl LocalTransfer {
    fn from_state(id: &str, progress: Option<&TransferProgress>, seed_name: Option<&str>) -> Self {
        Self {
            transfer_id: id.to_owned(),
            phase: progress.map(|row| row.phase),
            completed: progress.map_or(0, |row| row.completed_bytes),
            total: progress.map_or(0, |row| row.total_bytes),
            seeding: seed_name.is_some(),
            filename: seed_name.filter(|name| !name.trim().is_empty())
                .or_else(|| progress.map(|row| row.filename.as_str()))
                .unwrap_or_default()
                .rsplit(['/', '\\']).next().unwrap_or_default().to_owned(),
        }
    }
}

// Merge only the smallest eligible IDs. Only copy display names for returned rows.
// Never expose local paths, room IDs or keys. A seed alone is not a download receipt.
pub(crate) fn local_page<'a>(
    after: &str,
    incoming: impl Iterator<Item = &'a TransferProgress>,
    seeds: impl Iterator<Item = (&'a str, &'a str)>,
) -> Vec<LocalTransfer> {
    let mut page = std::collections::BTreeMap::new();
    let downloads = incoming
        .filter(|row| row.direction == TransferDirection::Incoming)
        .map(|row| (row.transfer_id.as_str(), Some(row), None));
    for (id, progress, seed) in downloads.chain(seeds.map(|(id, name)| (id, None, Some(name)))) {
        if id <= after || id.len() > 512 {
            continue;
        }
        let entry = page.entry(id).or_insert((None, None));
        if progress.is_some() {
            entry.0 = progress;
        } else {
            entry.1 = seed;
        }
        if page.len() > 64 {
            page.pop_last();
        }
    }
    page.into_iter()
        .map(|(id, (progress, seed))| LocalTransfer::from_state(id, progress, seed))
        .collect()
}

fn sorted_peer_page(peers: impl IntoIterator<Item = String>, offset: u32) -> Vec<String> {
    let mut peers: Vec<_> = peers.into_iter().collect();
    peers.sort_unstable();
    peers.into_iter().skip(offset as usize).take(64).collect()
}

fn recipient_page(rows: &[crate::RemoteRecipientProgress], offset: u32) -> Vec<crate::RemoteRecipientProgress> {
    rows.iter().rev().skip(offset as usize).take(64).cloned().collect()
}

/// A foreign handle must not keep a suspended generation's snapshots alive.
/// Only an in-flight operation holds a strong reference to its original worker.
pub struct NetworkSession(pub(crate) std::sync::Weak<DhtHandle>);

pub struct NetworkState {
    pub peer_id: String,
    pub relay_server: bool,
    pub connections: u64,
    pub inventory_entries: u64,
}

pub struct SeedInfo {
    pub sha256: String,
    pub size: u64,
    pub providers: Vec<String>,
}

pub struct DownloadState {
    pub completed: u64,
    pub total: u64,
    pub complete: bool,
    pub failed: bool,
}

#[derive(Debug)]
pub enum NetworkFailure {
    Stopped,
    UnknownSeed,
    Rejected,
}

impl NetworkSession {
    fn running(&self) -> Result<std::sync::Arc<DhtHandle>, NetworkFailure> {
        self.0.upgrade().filter(|worker| !worker.worker_stopped()).ok_or(NetworkFailure::Stopped)
    }

    /// Last confirmed Matrix discovery send in this worker generation.
    pub fn last_discovery_route_count(&self) -> Result<Option<u32>, NetworkFailure> {
        Ok(self.running()?.last_discovery_route_count())
    }

    pub fn state(&self) -> Result<NetworkState, NetworkFailure> {
        let worker = self.running()?;
        let (connections, inventory_entries) = worker.network_counts();
        Ok(NetworkState {
            peer_id: worker.local_peer_id().to_owned(),
            relay_server: worker.is_relay_server_enabled(),
            connections: connections as u64,
            inventory_entries: inventory_entries as u64,
        })
    }

    pub async fn refresh(&self) -> Result<(), NetworkFailure> {
        self.running()?.refresh_room_seed_inventory().await.map_err(|_| NetworkFailure::Rejected)
    }

    fn lookup(&self, id: &str) -> Result<crate::dht::RoomSeededFile, NetworkFailure> {
        let worker = self.running()?;
        if id.is_empty() || id.len() > 512 {
            return Err(NetworkFailure::UnknownSeed);
        }
        worker.unique_seed(id).ok_or(NetworkFailure::UnknownSeed)
    }

    pub fn catalogue(&self, offset: u32) -> Result<Vec<(String, String, u64)>, NetworkFailure> {
        Ok(self.running()?.inventory_page(offset, |entry| {
            (entry.offer.transfer_id.clone(), entry.offer.filename.clone(), entry.offer.total_bytes)
        }))
    }

    /// Recheck a retained incoming receipt against the actual installed bytes.
    /// Never let callers choose a source path or use an unverified partial file.
    pub async fn verified_download(&self, id: &str) -> Result<Option<String>, NetworkFailure> {
        let worker = self.running()?;
        let Some(row) = worker.download_progress(id) else { return Ok(None) };
        if row.phase != TransferPhase::Complete || row.completed_bytes != row.total_bytes {
            return Ok(None);
        }
        let Some(digest) = row.sha256 else { return Ok(None) };
        let path = crate::download_store::find_verified_existing_file(
            worker.downloads_dir(), &row.filename, row.total_bytes, &digest,
        ).await.map_err(|_| NetworkFailure::Rejected)?;
        Ok(path.and_then(|p| p.file_name()?.to_str().map(str::to_owned)))
    }

    pub fn transfer_ids(&self, offset: u32) -> Result<Vec<String>, NetworkFailure> {
        Ok(self.running()?.inventory_page(offset, |entry| entry.offer.transfer_id.clone()))
    }

    pub fn seed(&self, id: &str) -> Result<SeedInfo, NetworkFailure> {
        let entry = self.lookup(id)?;
        Ok(SeedInfo {
            sha256: entry.offer.sha256,
            size: entry.offer.total_bytes,
            providers: entry.provider_peer_ids,
        })
    }

    pub async fn download(&self, id: &str, digest: &str, provider: String) -> Result<(), NetworkFailure> {
        let entry = self.lookup(id)?;
        if entry.offer.sha256 != digest || !entry.provider_peer_ids.contains(&provider) {
            return Err(NetworkFailure::UnknownSeed);
        }
        let room = self.running()?.active_room_id().ok_or(NetworkFailure::Rejected)?;
        if entry.offer.origin_room_id.as_ref().is_some_and(|origin| origin != &room) {
            return Err(NetworkFailure::Rejected);
        }
        // The worker rechecks current membership, trust and block policy.
        self.running()?.download_offer_from_room_peers(entry.offer, room, vec![provider])
            .await.map_err(|_| NetworkFailure::Rejected)
    }

    pub async fn discover(&self, id: &str, digest: &str) -> Result<(), NetworkFailure> {
        let seed = self.lookup(id)?;
        if seed.offer.sha256 != digest {
            return Err(NetworkFailure::UnknownSeed);
        }
        self.running()?.discover_providers(seed.offer).await.map_err(|_| NetworkFailure::Rejected)
    }

    pub fn providers(&self, id: &str) -> Result<Vec<String>, NetworkFailure> {
        Ok(self.running()?.providers_for(id))
    }

    pub fn seeding(&self, id: &str) -> Result<bool, NetworkFailure> {
        Ok(self.running()?.is_seeding(id))
    }

    pub fn local_transfers(&self, after: &str) -> Result<Vec<LocalTransfer>, NetworkFailure> {
        let worker = self.running()?;
        if after.len() > 512 {
            return Err(NetworkFailure::Rejected);
        }
        Ok(worker.local_transfer_page(after))
    }

    pub fn local_transfer(&self, id: &str) -> Result<Option<LocalTransfer>, NetworkFailure> {
        let worker = self.running()?;
        if id.is_empty() || id.len() > 512 {
            return Err(NetworkFailure::Rejected);
        }
        let progress = worker.download_progress(id);
        let seed = worker.seed_filename(id);
        Ok((progress.is_some() || seed.is_some())
            .then(|| LocalTransfer::from_state(id, progress.as_ref(), seed.as_deref())))
    }

    pub async fn cancel(&self, id: String) -> Result<bool, NetworkFailure> {
        self.running()?.cancel_download(id).await.map_err(|_| NetworkFailure::Rejected)
    }

    pub async fn stop_seeding(&self, id: String) -> Result<bool, NetworkFailure> {
        self.running()?.stop_seeding(id).await.map_err(|_| NetworkFailure::Rejected)
    }

    // The generic download fixture deliberately exercises a different path
    // from production room downloads. Never expose it in mobile builds.
    #[cfg(feature = "stress-core")]
    pub async fn stress_manual(&self, id: &str, digest: &str) -> Result<(), NetworkFailure> {
        let seed = self.lookup(id)?;
        if seed.offer.sha256 != digest {
            return Err(NetworkFailure::UnknownSeed);
        }
        self.running()?.download_offer(seed.offer).await.map_err(|_| NetworkFailure::Rejected)
    }

    pub fn progress(&self, id: &str) -> Result<Option<DownloadState>, NetworkFailure> {
        Ok(self.running()?.download_progress(id).map(|row| DownloadState {
            completed: row.completed_bytes,
            total: row.total_bytes,
            complete: row.phase == TransferPhase::Complete,
            failed: matches!(row.phase, TransferPhase::Failed | TransferPhase::Cancelled
                | TransferPhase::DiscoveryFailed | TransferPhase::Unavailable),
        }))
    }

    pub fn peer_state(&self, id: &str) -> Result<(bool, bool, bool), NetworkFailure> {
        let worker = self.running()?;
        Ok((worker.connected_peer_ids().contains(id), worker.blocked_peer_ids().contains(id),
            worker.peer_connection_details().get(id).is_some_and(|(relayed, _)| *relayed)))
    }

    /// Latest recipient-reported progress, bounded by the worker's existing 200-row cache.
    pub fn remote_recipients(&self, offset: u32) -> Result<Vec<crate::dht::RemoteRecipientProgress>, NetworkFailure> {
        let updates = self.running()?.subscribe_remote_recipient_progress();
        let page = recipient_page(&updates.borrow(), offset);
        Ok(page)
    }

    /// Snapshot page of actual connected libp2p peers, sorted by ID.
    pub fn connected_peers(&self, offset: u32) -> Result<Vec<String>, NetworkFailure> {
        Ok(sorted_peer_page(self.running()?.connected_peer_ids(), offset))
    }

    pub fn blocked_peers(&self, offset: u32) -> Result<Vec<String>, NetworkFailure> {
        Ok(sorted_peer_page(self.running()?.blocked_peer_ids(), offset))
    }

    pub async fn set_blocked(&self, id: String, blocked: bool) -> Result<(), NetworkFailure> {
        let worker = self.running()?;
        if id == worker.local_peer_id() || id.parse::<libp2p::PeerId>().is_err() {
            return Err(NetworkFailure::Rejected);
        }
        worker.set_peer_blocked(id, blocked).await.map_err(|_| NetworkFailure::Rejected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_pages_are_bounded_sorted_and_newest_first() {
        let peers: Vec<_> = (0..130).rev().map(|i| format!("{i:03}")).collect();
        let first = sorted_peer_page(peers.clone(), 0);
        let second = sorted_peer_page(peers.clone(), 64);
        assert_eq!(first.len(), 64);
        assert_eq!(first[0], "000");
        assert_eq!(second[0], "064");
        assert_eq!(sorted_peer_page(peers.clone(), 128), vec!["128", "129"]);
        assert!(sorted_peer_page(peers, u32::MAX).is_empty());
        let reports: Vec<_> = (0..200).map(|i| crate::RemoteRecipientProgress {
            transfer_id: i.to_string(), filename: "file".into(), recipient_peer_id: "peer".into(),
            completed_bytes: i, total_bytes: 200, complete: false,
        }).collect();
        let first = recipient_page(&reports, 0);
        assert_eq!(first.len(), 64);
        assert_eq!(first[0].transfer_id, "199");
        assert_eq!(recipient_page(&reports, 64)[0].transfer_id, "135");
        assert_eq!(recipient_page(&reports, 192).len(), 8);
        assert!(recipient_page(&reports, u32::MAX).is_empty());
    }

    #[test]
    fn local_transfer_pages_preserve_receipts_without_remote_offers() {
        let mut incoming = TransferProgress {
            transfer_id: "045".into(),
            origin_room_id: None,
            filename: "private".into(),
            direction: TransferDirection::Incoming,
            phase: TransferPhase::Transferring,
            completed_bytes: 7,
            total_bytes: 7,
            provider_count: None,
            sha256: None,
        };
        let mut outgoing = incoming.clone();
        outgoing.transfer_id = "000-outgoing".into();
        outgoing.direction = TransferDirection::Outgoing;
        outgoing.phase = TransferPhase::Complete;
        let seeds: Vec<_> = (0..70).rev().map(|i| format!("{i:03}")).collect();
        let first = local_page("", [&incoming, &outgoing].into_iter(), seeds.iter().map(|id| (id.as_str(), "notes.pdf")));
        assert_eq!(first.len(), 64);
        assert_eq!(first[1].transfer_id, "001");
        assert_eq!(first[1].phase, None);
        assert_eq!(first[1].filename, "notes.pdf");
        assert_eq!(first[45].filename, "notes.pdf");
        assert_eq!(first[45].phase, Some(TransferPhase::Transferring));
        assert!(first[45].seeding);
        let second = local_page(&first[63].transfer_id, [&incoming].into_iter(), seeds.iter().map(|id| (id.as_str(), "notes.pdf")));
        assert_eq!(second.len(), 6);
        assert_eq!(second[0].transfer_id, "064");
        incoming.phase = TransferPhase::Cancelled;
        let retained = local_page("", [&incoming].into_iter(), std::iter::empty());
        assert_eq!(retained[0].filename, "private");
        assert!(!retained[0].seeding);
        assert_eq!(retained[0].phase, Some(TransferPhase::Cancelled));
    }
}
