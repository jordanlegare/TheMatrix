//! In-process offline service. The caller supplies a running Tokio runtime.

use std::{fmt, path::PathBuf};

use anyhow::{Context, Result};
use tokio::{sync::{broadcast, oneshot, watch}, task::JoinHandle};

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
    handle: std::sync::Arc<dht::DhtHandle>,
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
        let engine = Self { handle: std::sync::Arc::new(handle), stop, stopped };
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
    sdk_desktop: bool,
    loopback_listener: bool,
    mobile_relay_only: bool,
    identities: Option<crate::mobile_identity::Identities>,
    matrix_keys: Option<crate::mobile_matrix::MatrixSecrets>,
    matrix: Option<crate::matrix::MatrixController>,
    matrix_events: broadcast::Sender<MatrixNotification>,
    online_required: bool,
    requires_unlock: bool,
    #[cfg(feature = "stress-core")]
    stress_listener: Option<dht::StressListenerReservation>,
}

enum LifecycleState {
    Suspended,
    Running(Box<OfflineEngine>),
    Suspending(JoinHandle<Result<()>>),
}

#[derive(Debug, Clone)]
pub struct MatrixNotification {
    pub event_id: String,
    pub sender: String,
    pub body: String,
    pub file: bool,
    pub resync: bool,
}

impl OfflineLifecycle {
    pub fn subscribe_matrix_notifications(&self) -> Option<broadcast::Receiver<MatrixNotification>> {
        self.matrix.as_ref()?.active_room_id()?;
        Some(self.matrix_events.subscribe())
    }

    pub fn new(options: OfflineOptions) -> Self {
        let (matrix_events, _) = broadcast::channel(64);
        Self {
            options, state: LifecycleState::Suspended, mobile: false, sdk_desktop: false, loopback_listener: false, mobile_relay_only: false,
            identities: None,
            matrix_keys: None,
            matrix: None,
            matrix_events,
            online_required: false,
            requires_unlock: false,
            #[cfg(feature = "stress-core")]
            stress_listener: None,
        }
    }

    /// Use the production transports and signed relay client with relay serving off
    /// by default. Android also discovers routes, maps ports and can serve Kademlia.
    pub fn mobile(paths: StoragePaths, port: u16) -> Self {
        let (matrix_events, _) = broadcast::channel(64);
        Self {
            options: OfflineOptions::with_paths(paths, port, false),
            state: LifecycleState::Suspended,
            mobile: true,
            sdk_desktop: false,
            loopback_listener: false,
            mobile_relay_only: false,
            identities: None,
            matrix_keys: None,
            matrix: None,
            matrix_events,
            online_required: false,
            requires_unlock: false,
            #[cfg(feature = "stress-core")]
            stress_listener: None,
        }
    }

    /// Keep SDK test listeners on this machine. Room authorization still applies.
    pub fn local_pair(paths: StoragePaths, port: u16) -> Self {
        let mut lifecycle = Self::mobile(paths, port);
        lifecycle.loopback_listener = true;
        lifecycle.requires_unlock = true;
        lifecycle
    }

    /// Retain the protected SDK lifecycle but enable desktop NAT discovery and
    /// port mapping. No plaintext identity fallback is permitted.
    pub fn sdk_desktop(paths: StoragePaths, port: u16) -> Self {
        let mut lifecycle = Self::mobile(paths, port);
        lifecycle.sdk_desktop = true;
        lifecycle.requires_unlock = true;
        lifecycle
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
        anyhow::ensure!(self.mobile && matches!(self.state, LifecycleState::Suspended) && self.matrix.is_none(),
            "identity protection requires a suspended, disconnected mobile engine");
        let root = self.options.data_dir.clone();
        self.requires_unlock = true;
        self.identities = None;
        self.matrix_keys = None;
        let (pair, matrix_keys) = tokio::task::spawn_blocking(move || -> Result<_> {
            let matrix_keys = key.matrix_secrets()?;
            Ok((key.open(&root)?, matrix_keys))
        }).await??;
        self.identities = Some(pair);
        self.matrix_keys = Some(matrix_keys);
        Ok(())
    }

    /// Matrix commands share the engine runtime, profile lease and production controller.
    pub async fn matrix_action(&mut self, action: crate::MobileMatrixAction) -> Result<crate::MobileMatrixView> {
        use crate::MobileMatrixAction as A;
        use crate::mobile_matrix::{self, invite_notice};
        if let A::QuitRoom { room_id } = action {
            anyhow::ensure!(self.mobile && matches!(self.state, LifecycleState::Running(_))
                && self.matrix.as_ref().and_then(|m| m.active_room_id()).as_deref() == Some(room_id.as_str()),
                "quit requires the current running Matrix room");
            // As on desktop, give the swarm a chance to publish its signed
            // withdrawal before ending Matrix membership.
            let worker = self.stop_worker().await;
            let matrix = self.matrix.take().context("missing Matrix controller")?;
            self.online_required = false;
            let outcome = matrix.quit_selected_room().await;
            let paused = matrix.pause_for_offline().await;
            let mut notice = outcome?;
            if worker.is_err() || paused.is_err() {
                notice.push_str(" Network or store shutdown unconfirmed.");
            }
            return Ok(crate::MobileMatrixView { notice, ..Default::default() });
        }
        if let A::Connect { homeserver, username, password, restore } = action {
            anyhow::ensure!(self.mobile && matches!(self.state, LifecycleState::Suspended)
                && self.matrix.is_none(), "disconnect the existing engine before Matrix login");
            self.online_required = true;
            anyhow::ensure!(homeserver.len() <= 2048 && username.len() <= 1024 && password.len() <= 16 * 1024,
                "Matrix credentials exceed input limit");
            let keys = self.matrix_keys.as_ref().context("unlock the protected mobile profile first")?;
            let identities = self.identities.as_ref().context("unlock the protected mobile profile first")?;
            let paths = StoragePaths { data_dir: self.options.data_dir.clone(),
                downloads_dir: self.options.downloads_dir.clone().context("missing mobile downloads directory")? };
            let controller = crate::matrix::MatrixController::connect_mobile(
                &homeserver, &username, &password, paths, keys, identities, restore).await?;
            let mut room_updates = controller.subscribe_room_updates();
            let notifications = self.matrix_events.clone();
            tokio::spawn(async move {
                loop {
                    match room_updates.recv().await {
                        Ok(crate::matrix::RoomUpdate::Timeline(entry)) => {
                            let (body, file) = match entry.content {
                                crate::matrix::RoomTimelineContent::Chat { body } => (body, false),
                                crate::matrix::RoomTimelineContent::FileShared { filename, .. } => (filename, true),
                            };
                            let _ = notifications.send(MatrixNotification {
                                event_id: entry.event_id,
                                sender: entry.sender,
                                body,
                                file,
                                resync: false,
                            });
                        }
                        Ok(_) => continue,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            let _ = notifications.send(MatrixNotification {
                                event_id: String::new(), sender: String::new(),
                                body: String::new(), file: false, resync: true,
                            });
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            let view = mobile_matrix::view(&controller, "Matrix session ready; choose an encrypted room.".into(), false).await;
            self.matrix = Some(controller);
            return Ok(view);
        }
        if matches!(action, A::GoOffline | A::RelayOnly { .. } | A::RelayServer { .. } | A::Bootstrap { .. }) {
            let LifecycleState::Running(engine) = &self.state else {
                anyhow::bail!("no running network");
            };
            anyhow::ensure!(self.mobile, "mobile network required");
            let notice = match action {
                A::GoOffline => {
                    anyhow::ensure!(self.matrix.is_some(), "Matrix is already detached");
                    // Detach removes callbacks before awaiting SDK cleanup. An error
                    // must not leave an apparently online UI with a paused controller.
                    let detached = engine.handle.detach_matrix().await;
                    self.matrix = None;
                    self.online_required = false;
                    detached?;
                    "Offline P2P active with cached room membership."
                }
                A::Bootstrap { address } => {
                    anyhow::ensure!(address.len() <= 2048, "address too long");
                    engine.handle.add_bootstrap_address(address.trim().to_owned()).await?;
                    "Bootstrap address queued."
                }
                A::RelayServer { enabled } => {
                    engine.handle.set_mobile_relay_server(enabled).await?;
                    if enabled { "Relay server enabled for this session." }
                    else { "Relay server disabled. Existing circuits can finish." }
                }
                A::RelayOnly { enabled } => {
                    engine.handle.set_relay_only_mode(enabled).await?;
                    self.mobile_relay_only = enabled;
                    "Routing preference applied."
                }
                _ => anyhow::bail!("invalid network action"),
            };
            return Ok(match &self.matrix {
                Some(matrix) => mobile_matrix::view(matrix, notice.into(), true).await,
                None => crate::MobileMatrixView { notice: notice.into(), ..Default::default() },
            });
        }
        let matrix = self.matrix.as_ref().context("connect to Matrix first")?;
        let room_snapshot_requested = matches!(&action, A::Snapshot);
        let mut notice = String::new();
        let mut roster = None;
        match action {
            A::Connect { .. } => anyhow::bail!("Matrix connection action already handled"),
            A::CreateRoom | A::JoinRoom(_) | A::RestoreRoom(_) => {
                anyhow::ensure!(matches!(self.state, LifecycleState::Suspended) && matrix.active_room_id().is_none(),
                    "stop and restore the Matrix session to select another room");
                match action {
                    A::CreateRoom => { matrix.create_encrypted_room().await?; }
                    A::RestoreRoom(hint) => matrix.restore_joined_room(&hint).await?,
                    A::JoinRoom(id) => { matrix.join_encrypted_room(id.trim()).await?; }
                    _ => anyhow::bail!("invalid room action"),
                }
                notice = "Encrypted room selected.".into();
            }
            A::RefreshTimeline => {
                anyhow::ensure!(matches!(self.state, LifecycleState::Running(_)), "no active room");
                return Ok(crate::MobileMatrixView {
                    user_id: matrix.user_id(),
                    room_id: matrix.active_room_id(),
                    timeline: mobile_matrix::messages(matrix.recent_messages().await?),
                    snapshot_available: true,
                    ..Default::default()
                });
            }
            A::Snapshot => {},
            A::Share { room_id, filename, size } => {
                let LifecycleState::Running(engine) = &self.state else {
                    anyhow::bail!("start the authorized room first");
                };
                anyhow::ensure!(matrix.active_room_id().as_deref() == Some(room_id.as_str()),
                    "room changed since document selection");
                let path = mobile_matrix::staged_file(&self.options.data_dir, &filename, size)?;
                matrix.authorize_selected_room().await?;
                matrix.ensure_dht_room_snapshot(&engine.handle).await?;
                let digest = matrix.share_file_p2p(&path, &engine.handle).await?;
                notice = format!("Encrypted offer published · SHA-256 {digest}");
            }
            A::ExportRoster => {
                anyhow::ensure!(matches!(self.state, LifecycleState::Running(_)), "no active room");
                matrix.authorize_selected_room().await?;
                let (room, users) = matrix.export_room_participants().await?;
                let body = format!("# TheMatrix room participants v1\n# Source room: {room}\n{}\n", users.join("\n"));
                anyhow::ensure!(body.len() <= 256 * 1024, "roster exceeds export limit");
                roster = Some(body);
                notice = "Participant list ready.".into();
            }
            A::InviteRoster { contents } => {
                let LifecycleState::Running(engine) = &self.state else {
                    anyhow::bail!("no active room");
                };
                anyhow::ensure!(contents.len() <= 256 * 1024, "roster too large");
                let mut users = crate::matrix::parse_room_participant_list(&contents)?;
                let own = matrix.user_id();
                users.retain(|user| user != &own);
                anyhow::ensure!(!users.is_empty() && users.len() <= 64, "invite 1–64 accounts per batch");
                matrix.authorize_selected_room().await?;
                let result = matrix.invite_users(&users).await?;
                notice = format!("Invited {} · pending {} · joined {} · failed {}",
                    result.invited, result.already_invited, result.already_joined, result.failed.len());
                if engine.handle.announce_peer().await.is_err() {
                    notice.push_str(" Peer announcement refresh not confirmed.");
                }
            }
            A::Bootstrap { .. } | A::RelayOnly { .. } | A::RelayServer { .. } | A::QuitRoom { .. } | A::GoOffline => {
                anyhow::bail!("network action already handled");
            }
            A::Send(body) => {
                anyhow::ensure!(matches!(self.state, LifecycleState::Running(_)), "start the authorized room first");
                anyhow::ensure!(body.len() <= 16 * 1024, "chat message too large");
                matrix.send_chat_message(&body).await?;
                notice = "Message sent.".into();
            }
            A::Authorize(user) => {
                anyhow::ensure!(matches!(self.state, LifecycleState::Running(_)), "start the authorized room first");
                matrix.authorize_user(user.trim()).await?;
                notice = "Local sender authorization saved; room membership still required for P2P.".into();
            }
            A::Invite(user) => {
                anyhow::ensure!(matches!(self.state, LifecycleState::Running(_)), "start the authorized room first");
                notice = invite_notice(matrix.authorize_and_invite(user.trim()).await?);
                if let LifecycleState::Running(engine) = &self.state
                    && engine.handle.announce_peer().await.is_err()
                {
                    notice.push_str(" Signed peer announcement refresh not confirmed.");
                }
            }
            A::AutoDownload(enabled) => {
                anyhow::ensure!(matches!(self.state, LifecycleState::Running(_)), "start the authorized room first");
                matrix.set_auto_download(enabled).await?;
                notice = "Auto-download preference updated.".into();
            }
        }
        let mut view = mobile_matrix::view(
            matrix,
            notice,
            matches!(self.state, LifecycleState::Running(_)) || room_snapshot_requested,
        )
        .await;
        view.roster = roster;
        Ok(view)
    }

    /// Select routing before any listener or dial is started. For live changes
    /// use the serialized RelayOnly action on a running mobile worker.
    pub fn configure_relay_only(&mut self, enabled: bool) -> Result<()> {
        anyhow::ensure!(self.mobile && matches!(self.state, LifecycleState::Suspended),
            "relay policy requires a suspended mobile engine");
        self.mobile_relay_only = enabled;
        Ok(())
    }

    pub fn network(&self) -> Option<crate::NetworkSession> {
        match &self.state {
            LifecycleState::Running(engine) => Some(crate::NetworkSession(std::sync::Arc::downgrade(&engine.handle))),
            _ => None,
        }
    }

    /// Only the in-crate scenario driver may use the engine's existing worker.
    #[cfg(feature = "stress-core")]
    pub(crate) fn stress_handle(&self) -> Result<dht::DhtHandle> {
        match &self.state {
            LifecycleState::Running(engine) => Ok(engine.handle.as_ref().clone()),
            _ => anyhow::bail!("core worker is not running"),
        }
    }

    /// Completes on terminal worker failure. Suspended services have no worker.
    pub async fn worker_stopped(&self) {
        let worker = async {
            if let LifecycleState::Running(engine) = &self.state {
                engine.worker_stopped().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let matrix = async {
            if let Some(matrix) = &self.matrix { matrix.sync_stopped().await; }
            else { std::future::pending::<()>().await; }
        };
        tokio::select! { _ = worker => {}, _ = matrix => {} }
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
            if self.online_required && self.matrix.is_none() {
                return Err(OfflineError::Start(anyhow::anyhow!("restore Matrix before resuming online mode")));
            }
            if self.requires_unlock && self.identities.is_none() {
                return Err(OfflineError::Start(anyhow::anyhow!("identity unlock required")));
            }
            let downloads = options.downloads_dir.context("missing mobile downloads directory")
                .map_err(OfflineError::Start)?;
            if let Some(matrix) = &self.matrix {
                matrix.authorize_selected_room().await.map_err(OfflineError::Start)?;
            }
            let handle = if self.sdk_desktop {
                let protected = self.identities.clone().context("protected desktop identity required")
                    .map_err(OfflineError::Start)?;
                dht::start_sdk_desktop(self.matrix.clone(), protected, self.mobile_relay_only,
                    options.listen_port, options.data_dir, downloads).await
            } else {
                dht::start_mobile(self.matrix.clone(), self.identities.clone(), self.mobile_relay_only,
                    dht::MobileListener { port: options.listen_port, loopback: self.loopback_listener },
                    reservation, options.data_dir, downloads).await
            }.map_err(OfflineError::Start)?;
            let engine = OfflineEngine::from_worker(handle).await?;
            if let Some(matrix) = &self.matrix
                && let Err(error) = matrix.ensure_dht_room_snapshot(&engine.handle).await
            {
                let _ = engine.shutdown().await;
                return Err(OfflineError::Start(error));
            }
            return Ok(engine);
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

    async fn stop_worker(&mut self) -> Result<(), OfflineError> {
        if matches!(self.state, LifecycleState::Running(_)) {
            let state = std::mem::replace(&mut self.state, LifecycleState::Suspended);
            if let LifecycleState::Running(engine) = state {
                self.state = LifecycleState::Suspending(engine.begin_shutdown());
            }
        }
        self.finish_suspension().await
    }

    pub async fn suspend(&mut self) -> Result<(), OfflineError> {
        let worker = self.stop_worker().await;
        let matrix = if let Some(matrix) = self.matrix.take() {
            matrix.pause_for_offline().await.map_err(OfflineError::Shutdown)
        } else { Ok(()) };
        worker.and(matrix)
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
