//! Additive network interface v1. Methods operate on one worker generation.
use std::sync::Arc;
use thematrix::{NetworkFailure, NetworkSession};
use tokio::sync::Semaphore;

#[uniffi::export]
pub fn network_api_version() -> u32 {
    1
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum NetworkError {
    #[error("worker stopped, obtain a fresh network after resume")]
    Stopped,
    #[error("seed, digest or provider no longer matches the inventory")]
    UnknownSeed,
    #[error("worker rejected the request")]
    Rejected,
    #[error("too many concurrent network commands")]
    Busy,
}

impl From<NetworkFailure> for NetworkError {
    fn from(error: NetworkFailure) -> Self {
        match error {
            NetworkFailure::Stopped => Self::Stopped,
            NetworkFailure::UnknownSeed => Self::UnknownSeed,
            NetworkFailure::Rejected => Self::Rejected,
        }
    }
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct NetworkSnapshot {
    pub peer_id: String,
    pub relay_server: bool,
    pub connections: u64,
    pub inventory_entries: u64,
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct CatalogueEntry {
    pub transfer_id: String,
    pub filename: String,
    pub size: u64,
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct Seed {
    pub sha256: String,
    pub size: u64,
    pub providers: Vec<String>,
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct Progress {
    pub completed: u64,
    pub total: u64,
    pub complete: bool,
    pub failed: bool,
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct PeerState {
    pub connected: bool,
    pub blocked: bool,
    pub relayed: bool,
}

#[derive(Debug, PartialEq, Eq, uniffi::Enum, serde::Serialize)]
pub enum LocalPhase {
    Preparing, Discovering, DiscoveryFailed, Transferring, Available, Unavailable,
    FallbackPending, Offered, Complete, Failed, Cancelled,
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct LocalTransfer {
    pub transfer_id: String,
    pub phase: Option<LocalPhase>,
    pub completed: u64,
    pub total: u64,
    pub seeding: bool,
}

impl From<thematrix::LocalTransfer> for LocalTransfer {
    fn from(row: thematrix::LocalTransfer) -> Self {
        use thematrix::TransferPhase as Phase;
        Self {
            transfer_id: row.transfer_id,
            phase: row.phase.map(|phase| match phase {
                Phase::Preparing => LocalPhase::Preparing,
                Phase::Discovering => LocalPhase::Discovering,
                Phase::DiscoveryFailed => LocalPhase::DiscoveryFailed,
                Phase::Transferring => LocalPhase::Transferring,
                Phase::Available => LocalPhase::Available,
                Phase::Unavailable => LocalPhase::Unavailable,
                Phase::FallbackPending => LocalPhase::FallbackPending,
                Phase::Offered => LocalPhase::Offered,
                Phase::Complete => LocalPhase::Complete,
                Phase::Failed => LocalPhase::Failed,
                Phase::Cancelled => LocalPhase::Cancelled,
            }),
            completed: row.completed,
            total: row.total,
            seeding: row.seeding,
        }
    }
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct RemoteRecipient {
    pub transfer_id: String,
    pub filename: String,
    pub recipient_peer_id: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub complete: bool,
}

#[derive(uniffi::Object)]
pub struct Network {
    pub(crate) session: NetworkSession,
    commands: Semaphore,
}

impl Network {
    pub(crate) fn wrap(session: NetworkSession) -> Arc<Self> {
        Arc::new(Self { session, commands: Semaphore::new(8) })
    }
}

#[uniffi::export]
impl Network {
    pub fn remote_recipients(&self, offset: u32) -> Result<Vec<RemoteRecipient>, NetworkError> {
        Ok(self.session.remote_recipients(offset)?.into_iter().map(|row| RemoteRecipient {
            transfer_id: row.transfer_id, filename: row.filename, recipient_peer_id: row.recipient_peer_id,
            completed_bytes: row.completed_bytes, total_bytes: row.total_bytes, complete: row.complete,
        }).collect())
    }

    /// Sorted page of actual connected libp2p peers (up to 64).
    pub fn connected_peers(&self, offset: u32) -> Result<Vec<String>, NetworkError> {
        Ok(self.session.connected_peers(offset)?)
    }

    /// None until Matrix confirms a discovery send, zero for admission only,
    /// otherwise the number of routes in the last confirmed announcement.
    /// This is publication history, not a live reachability assessment.
    pub fn last_discovery_route_count(&self) -> Result<Option<u32>, NetworkError> {
        Ok(self.session.last_discovery_route_count()?)
    }

    pub fn snapshot(&self) -> Result<NetworkSnapshot, NetworkError> {
        let state = self.session.state()?;
        Ok(NetworkSnapshot {
            peer_id: state.peer_id,
            relay_server: state.relay_server,
            connections: state.connections,
            inventory_entries: state.inventory_entries,
        })
    }

    pub async fn refresh(&self) -> Result<(), NetworkError> {
        let _slot = self.commands.try_acquire().map_err(|_| NetworkError::Busy)?;
        Ok(self.session.refresh().await?)
    }

    pub fn catalogue(&self, offset: u32) -> Result<Vec<CatalogueEntry>, NetworkError> {
        Ok(self.session.catalogue(offset)?.into_iter().map(|(transfer_id, filename, size)| {
            CatalogueEntry { transfer_id, filename, size }
        }).collect())
    }

    pub fn transfer_ids(&self, offset: u32) -> Result<Vec<String>, NetworkError> {
        Ok(self.session.transfer_ids(offset)?)
    }

    pub fn seed(&self, transfer_id: String) -> Result<Seed, NetworkError> {
        let info = self.session.seed(&transfer_id)?;
        Ok(Seed { sha256: info.sha256, size: info.size, providers: info.providers })
    }

    pub async fn download(&self, transfer_id: String, digest: String, provider: String) -> Result<(), NetworkError> {
        let _slot = self.commands.try_acquire().map_err(|_| NetworkError::Busy)?;
        Ok(self.session.download(&transfer_id, &digest, provider).await?)
    }

    pub async fn discover(&self, transfer_id: String, digest: String) -> Result<(), NetworkError> {
        let _slot = self.commands.try_acquire().map_err(|_| NetworkError::Busy)?;
        Ok(self.session.discover(&transfer_id, &digest).await?)
    }

    pub fn providers(&self, transfer_id: String) -> Result<Vec<String>, NetworkError> {
        Ok(self.session.providers(&transfer_id)?)
    }

    pub fn seeding(&self, transfer_id: String) -> Result<bool, NetworkError> {
        Ok(self.session.seeding(&transfer_id)?)
    }

    pub async fn cancel(&self, transfer_id: String) -> Result<bool, NetworkError> {
        let _slot = self.commands.try_acquire().map_err(|_| NetworkError::Busy)?;
        Ok(self.session.cancel(transfer_id).await?)
    }

    pub async fn stop_seeding(&self, transfer_id: String) -> Result<bool, NetworkError> {
        let _slot = self.commands.try_acquire().map_err(|_| NetworkError::Busy)?;
        Ok(self.session.stop_seeding(transfer_id).await?)
    }

    pub fn local_transfers(&self, after: String) -> Result<Vec<LocalTransfer>, NetworkError> {
        Ok(self.session.local_transfers(&after)?.into_iter().map(Into::into).collect())
    }

    pub fn local_transfer(&self, transfer_id: String) -> Result<Option<LocalTransfer>, NetworkError> {
        Ok(self.session.local_transfer(&transfer_id)?.map(Into::into))
    }

    pub fn progress(&self, transfer_id: String) -> Result<Option<Progress>, NetworkError> {
        Ok(self.session.progress(&transfer_id)?.map(|p| Progress {
            completed: p.completed, total: p.total, complete: p.complete, failed: p.failed,
        }))
    }

    pub fn peer_state(&self, peer_id: String) -> Result<PeerState, NetworkError> {
        let (connected, blocked, relayed) = self.session.peer_state(&peer_id)?;
        Ok(PeerState { connected, blocked, relayed })
    }

    pub fn blocked_peers(&self, offset: u32) -> Result<Vec<String>, NetworkError> {
        Ok(self.session.blocked_peers(offset)?)
    }

    pub async fn set_blocked(&self, peer_id: String, blocked: bool) -> Result<(), NetworkError> {
        let _slot = self.commands.try_acquire().map_err(|_| NetworkError::Busy)?;
        Ok(self.session.set_blocked(peer_id, blocked).await?)
    }
}
