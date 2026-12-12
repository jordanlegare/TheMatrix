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
    loopback_only: bool,
}

enum LifecycleState {
    Suspended,
    Running(Box<OfflineEngine>),
    Suspending(JoinHandle<Result<()>>),
}

impl OfflineLifecycle {
    pub fn new(options: OfflineOptions) -> Self {
        Self { options, state: LifecycleState::Suspended, mobile: false, loopback_only: false }
    }

    /// Use the production transports and signed relay client without serving
    /// relay reservations, promoting to a DHT server or mapping router ports.
    pub fn mobile(paths: StoragePaths, port: u16) -> Self {
        Self {
            options: OfflineOptions::with_paths(paths, port, false),
            state: LifecycleState::Suspended,
            mobile: true,
            loopback_only: false,
        }
    }

    /// Keep developer SDK probes off public interfaces without changing
    /// relay or Kademlia policy for the mobile role.
    #[cfg(feature = "swarm-stress")]
    pub fn mobile_stress(paths: StoragePaths, port: u16) -> Self {
        Self { loopback_only: true, ..Self::mobile(paths, port) }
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
        let engine = if self.mobile {
            let options = self.options.clone();
            let downloads = options.downloads_dir.context("missing mobile downloads directory")
                .map_err(OfflineError::Start)?;
            let handle = dht::start_mobile(options.listen_port, self.loopback_only, options.data_dir, downloads)
                .await.map_err(OfflineError::Start)?;
            OfflineEngine::from_worker(handle).await?
        } else {
            OfflineEngine::start(self.options.clone()).await?
        };
        let snapshot = engine.snapshot();
        self.state = LifecycleState::Running(Box::new(engine));
        Ok(snapshot)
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
