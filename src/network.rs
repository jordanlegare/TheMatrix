//! A view of one running worker generation. No wire offers leave the core.
use crate::{dht::DhtHandle, transfer::TransferPhase};

pub struct NetworkSession(pub(crate) DhtHandle);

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
    fn running(&self) -> Result<&DhtHandle, NetworkFailure> {
        if self.0.worker_stopped() {
            return Err(NetworkFailure::Stopped);
        }
        Ok(&self.0)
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
        let mut candidates = worker.room_seed_inventory().into_iter()
            .filter(|entry| entry.offer.transfer_id == id);
        let entry = candidates.next().ok_or(NetworkFailure::UnknownSeed)?;
        if candidates.next().is_some() {
            return Err(NetworkFailure::UnknownSeed);
        }
        Ok(entry)
    }

    pub fn transfer_ids(&self, offset: u32) -> Result<Vec<String>, NetworkFailure> {
        Ok(self.running()?.room_seed_inventory().into_iter()
            .skip(offset as usize).take(64).map(|entry| entry.offer.transfer_id).collect())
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
        let room = self.0.active_room_id().ok_or(NetworkFailure::Rejected)?;
        if entry.offer.origin_room_id.as_ref().is_some_and(|origin| origin != &room) {
            return Err(NetworkFailure::Rejected);
        }
        // The worker rechecks current membership, trust and block policy.
        self.0.download_offer_from_room_peers(entry.offer, room, vec![provider])
            .await.map_err(|_| NetworkFailure::Rejected)
    }

    pub async fn discover(&self, id: &str, digest: &str) -> Result<(), NetworkFailure> {
        let seed = self.lookup(id)?;
        if seed.offer.sha256 != digest {
            return Err(NetworkFailure::UnknownSeed);
        }
        self.0.discover_providers(seed.offer).await.map_err(|_| NetworkFailure::Rejected)
    }

    pub fn providers(&self, id: &str) -> Result<Vec<String>, NetworkFailure> {
        Ok(self.running()?.provider_peers().remove(id).unwrap_or_default())
    }

    pub fn seeding(&self, id: &str) -> Result<bool, NetworkFailure> {
        Ok(self.running()?.seeded_files().iter().any(|seed| seed.transfer_id == id))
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
        self.0.download_offer(seed.offer).await.map_err(|_| NetworkFailure::Rejected)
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

    pub fn blocked_peers(&self, offset: u32) -> Result<Vec<String>, NetworkFailure> {
        let mut peers: Vec<_> = self.running()?.blocked_peer_ids().into_iter().collect();
        peers.sort_unstable();
        Ok(peers.into_iter().skip(offset as usize).take(64).collect())
    }

    pub async fn set_blocked(&self, id: String, blocked: bool) -> Result<(), NetworkFailure> {
        let worker = self.running()?;
        if id == worker.local_peer_id() || id.parse::<libp2p::PeerId>().is_err() {
            return Err(NetworkFailure::Rejected);
        }
        worker.set_peer_blocked(id, blocked).await.map_err(|_| NetworkFailure::Rejected)
    }
}
