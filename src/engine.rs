//! In-process offline service. The caller supplies a running Tokio runtime.

use std::{fmt, path::PathBuf};

use anyhow::{Context, Result};
use tokio::{sync::{oneshot, watch}, task::JoinHandle};

use crate::{config, dht, StoragePaths};

#[derive(Debug)]
pub enum OfflineError {
    Start(anyhow::Error),
    Shutdown(anyhow::Error),
}

impl fmt::Display for OfflineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start(cause) => write!(f, "start offline worker: {cause}"),
            Self::Shutdown(cause) => write!(f, "stop offline worker: {cause}"),
        }
    }
}

impl std::error::Error for OfflineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Start(cause) | Self::Shutdown(cause) => Some(cause.as_ref()),
        }
    }
}

#[derive(Clone)]
pub struct OfflineOptions {
    pub data_dir: PathBuf,
    /// None selects the existing desktop Downloads resolution.
    pub downloads_dir: Option<PathBuf>,
    pub listen_port: u16,
    pub relay_server_enabled: bool,
}

impl OfflineOptions {
    pub(crate) fn desktop() -> Self {
        Self::with_paths(
            StoragePaths::desktop(),
            dht::configured_listen_port(),
            config::current().relay.offline_server_enabled,
        )
    }

    pub fn with_paths(paths: StoragePaths, listen_port: u16, relay_server_enabled: bool) -> Self {
        Self {
            data_dir: paths.data_dir,
            downloads_dir: Some(paths.downloads_dir),
            listen_port,
            relay_server_enabled,
        }
    }

    pub(crate) async fn start_worker(self) -> Result<dht::DhtHandle> {
        match self.downloads_dir {
            Some(downloads) => dht::start_offline_with_downloads_dir(
                self.listen_port, self.data_dir, downloads, self.relay_server_enabled,
            ).await,
            None => dht::start_offline(self.listen_port, self.data_dir, self.relay_server_enabled).await,
        }
    }
}

/// Local startup is complete. This does not imply external reachability.
pub struct OfflineSnapshot {
    pub peer_id: String,
    pub active_room_id: Option<String>,
    pub relay_server_enabled: bool,
}

/// Owns an offline worker. Dropping the owner requests graceful shutdown on the
/// caller's runtime. Await shutdown before reusing the listener or data root.
pub struct OfflineEngine {
    handle: dht::DhtHandle,
    stop: oneshot::Sender<()>,
    stopped: JoinHandle<Result<()>>,
}

impl OfflineEngine {
    pub async fn start(options: OfflineOptions) -> Result<Self, OfflineError> {
        let handle = options.start_worker().await.map_err(OfflineError::Start)?;
        Self::from_worker(handle).await
    }

    async fn from_worker(handle: dht::DhtHandle) -> Result<Self, OfflineError> {
        let worker = handle.clone();
        let (stop, cancellation) = oneshot::channel();
        let stopped = tokio::spawn(async move {
            // Explicit shutdown and dropping the owner both release the worker.
            let _ = cancellation.await;
            worker.shutdown().await
        });
        // Install the drop guard before awaiting the worker so cancellation
        // cannot strand a live swarm with its own command sender.
        let engine = Self { handle, stop, stopped };
        engine.handle.wait_for_startup().await.map_err(OfflineError::Start)?;
        Ok(engine)
    }

    pub fn snapshot(&self) -> OfflineSnapshot {
        OfflineSnapshot {
            peer_id: self.handle.local_peer_id().to_owned(),
            active_room_id: self.handle.active_room_id(),
            relay_server_enabled: self.handle.is_relay_server_enabled(),
        }
    }

    /// Latest local bootstrap address. Slow consumers see the newest value.
    pub fn subscribe_bootstrap_address(&self) -> watch::Receiver<Option<String>> {
        self.handle.subscribe_bootstrap_address()
    }

    /// Report a terminal error even if no further commands are submitted.
    pub async fn worker_stopped(&self) {
        let mut errors = self.handle.subscribe_errors();
        let _ = errors.wait_for(Option::is_some).await;
    }

    /// Request shutdown and await the worker's post-cleanup acknowledgement.
    pub async fn shutdown(self) -> Result<(), OfflineError> {
        finish_shutdown(self.begin_shutdown()).await
    }

    fn begin_shutdown(self) -> JoinHandle<Result<()>> {
        drop(self.stop);
        self.stopped
    }
}

async fn finish_shutdown(
    stopped: impl std::future::Future<Output = Result<Result<()>, tokio::task::JoinError>>,
) -> Result<(), OfflineError> {
    stopped.await.context("join offline service shutdown")
        .and_then(|result| result)
        .map_err(OfflineError::Shutdown)
}

/// Serializes platform lifecycle signals on one caller-owned runtime.
/// A cancelled suspension can be awaited again before a new worker starts.
pub struct OfflineLifecycle {
    options: OfflineOptions,
    state: LifecycleState,
    mobile: bool,
    mobile_relay_only: bool,
    identities: Option<crate::mobile_identity::Identities>,
    requires_unlock: bool,
    #[cfg(feature = "stress-core")]
    stress_listener: Option<dht::StressListenerReservation>,
}

enum LifecycleState {
    Suspended,
    Running(Box<OfflineEngine>),
    Suspending(JoinHandle<Result<()>>),
}

impl OfflineLifecycle {
    pub fn new(options: OfflineOptions) -> Self {
        Self {
            options, state: LifecycleState::Suspended, mobile: false, mobile_relay_only: false,
            identities: None,
            requires_unlock: false,
            #[cfg(feature = "stress-core")]
            stress_listener: None,
        }
    }

    /// Use the production transports and signed relay client without serving
    /// relay reservations, promoting to a DHT server or mapping router ports.
    pub fn mobile(paths: StoragePaths, port: u16) -> Self {
        Self {
            options: OfflineOptions::with_paths(paths, port, false),
            state: LifecycleState::Suspended,
            mobile: true,
            mobile_relay_only: false,
            identities: None,
            requires_unlock: false,
            #[cfg(feature = "stress-core")]
            stress_listener: None,
        }
    }

    /// Bind the next resume to the harness's reserved loopback sockets.
    #[cfg(feature = "stress-core")]
    pub(crate) fn prepare_stress_listener(
        &mut self,
        port: u16,
        reservation: dht::StressListenerReservation,
    ) -> Result<()> {
        anyhow::ensure!(matches!(self.state, LifecycleState::Suspended), "worker still active");
        self.options.listen_port = port;
        self.stress_listener = Some(reservation);
        Ok(())
    }

    /// Only called with exclusive ownership of both SDK profile locks.
    pub async fn unlock_identity(&mut self, key: crate::IdentityKey) -> Result<()> {
        anyhow::ensure!(self.mobile && matches!(self.state, LifecycleState::Suspended),
            "identity protection requires a suspended mobile engine");
        let root = self.options.data_dir.clone();
        self.requires_unlock = true;
        self.identities = None;
        let pair = tokio::task::spawn_blocking(move || key.open(&root)).await??;
        self.identities = Some(pair);
        Ok(())
    }

    /// Select routing before any listener or dial is started. A live policy
    /// change requires a coordinated suspend and a new Network generation.
    pub fn configure_relay_only(&mut self, enabled: bool) -> Result<()> {
        anyhow::ensure!(self.mobile && matches!(self.state, LifecycleState::Suspended),
            "relay policy requires a suspended mobile engine");
        self.mobile_relay_only = enabled;
        Ok(())
    }

    pub fn network(&self) -> Option<crate::NetworkSession> {
        match &self.state {
            LifecycleState::Running(engine) => Some(crate::NetworkSession(engine.handle.clone())),
            _ => None,
        }
    }

    /// Only the in-crate scenario driver may use the engine's existing worker.
    #[cfg(feature = "stress-core")]
    pub(crate) fn stress_handle(&self) -> Result<dht::DhtHandle> {
        match &self.state {
            LifecycleState::Running(engine) => Ok(engine.handle.clone()),
            _ => anyhow::bail!("core worker is not running"),
        }
    }

    /// Completes on terminal worker failure. Suspended services have no worker.
    pub async fn worker_stopped(&self) {
        if let LifecycleState::Running(engine) = &self.state {
            engine.worker_stopped().await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    pub async fn resume(&mut self) -> Result<OfflineSnapshot, OfflineError> {
        if let LifecycleState::Running(engine) = &self.state {
            if engine.handle.worker_stopped() {
                self.state = LifecycleState::Suspended;
                return Err(OfflineError::Start(anyhow::anyhow!("offline worker exited")));
            }
            return Ok(engine.snapshot());
        }
        self.finish_suspension().await?;
        #[cfg(feature = "stress-core")]
        let reservation = self.stress_listener.take();
        #[cfg(not(feature = "stress-core"))]
        let reservation = None;
        let engine = self.start_engine(reservation).await?;
        let snapshot = engine.snapshot();
        self.state = LifecycleState::Running(Box::new(engine));
        Ok(snapshot)
    }

    async fn start_engine(
        &self,
        reservation: Option<dht::StressListenerReservation>,
    ) -> Result<OfflineEngine, OfflineError> {
        let options = self.options.clone();
        if self.mobile {
            if self.requires_unlock && self.identities.is_none() {
                return Err(OfflineError::Start(anyhow::anyhow!("identity unlock required")));
            }
            let downloads = options.downloads_dir.context("missing mobile downloads directory")
                .map_err(OfflineError::Start)?;
            let handle = dht::start_mobile(self.identities.clone(), self.mobile_relay_only, options.listen_port, reservation, options.data_dir, downloads)
                .await.map_err(OfflineError::Start)?;
            return OfflineEngine::from_worker(handle).await;
        }
        #[cfg(feature = "stress-core")]
        if let Some(reservation) = reservation {
            let downloads = options.downloads_dir.context("missing stress downloads directory")
                .map_err(OfflineError::Start)?;
            let handle = dht::start_stress_offline_with_downloads_dir(
                options.listen_port, options.data_dir, downloads,
                options.relay_server_enabled, Some(reservation),
            ).await.map_err(OfflineError::Start)?;
            return OfflineEngine::from_worker(handle).await;
        }
        OfflineEngine::start(options).await
    }

    pub async fn suspend(&mut self) -> Result<(), OfflineError> {
        if matches!(self.state, LifecycleState::Running(_)) {
            let state = std::mem::replace(&mut self.state, LifecycleState::Suspended);
            if let LifecycleState::Running(engine) = state {
                self.state = LifecycleState::Suspending(engine.begin_shutdown());
            }
        }
        self.finish_suspension().await
    }

    async fn finish_suspension(&mut self) -> Result<(), OfflineError> {
        if let LifecycleState::Suspending(task) = &mut self.state {
            let result = finish_shutdown(task).await;
            self.state = LifecycleState::Suspended;
            result?;
        }
        Ok(())
    }
}


/// Leave the room after the P2P worker has had an opportunity to withdraw.
/// Always attempt Matrix cleanup even when an earlier subsystem times out.
#[cfg(any(feature = "desktop", feature = "tui"))]
pub(crate) async fn shutdown_session(
    matrix: Option<crate::matrix::MatrixController>,
    dht: Option<dht::DhtHandle>,
    torrents: Option<crate::torrent::TorrentManager>,
) -> Result<(), String> {
    use std::time::Duration;

    let mut failures = Vec::new();
    if let Some(manager) = torrents
        && tokio::time::timeout(Duration::from_secs(5), manager.shutdown())
            .await
            .is_err()
    {
        failures.push("BitTorrent session shutdown timed out".to_owned());
    }
    if let Some(dht) = dht {
        match tokio::time::timeout(Duration::from_secs(8), dht.shutdown()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => failures.push(format!("Kademlia shutdown: {error:#}")),
            Err(_) => failures.push(
                "Kademlia shutdown timed out; continuing Matrix room cleanup".to_owned(),
            ),
        }
    }
    if let Some(matrix) = matrix
        && let Err(error) = matrix.leave_room_with_notice().await
    {
        failures.push(format!("Matrix room cleanup: {error:#}"));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}
