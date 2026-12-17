//! Versioned offline lifecycle bindings. Each handle owns one runtime.

#[cfg(target_os = "android")]
mod android_tls;
mod storage;
mod c_sdk;
pub mod network;
pub mod matrix;
use network::Network;
use matrix::{MatrixAction, MatrixView};

use std::sync::Arc;

use thematrix::OfflineLifecycle;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};

uniffi::setup_scaffolding!();

// Production engines stay tightly bounded. AI-CORE loopback roles have a
// separate, explicit 256-engine ceiling for multi-account Matrix sessions.
static RUNTIMES: Semaphore = Semaphore::const_new(4);
static LOCAL_RUNTIMES: Semaphore = Semaphore::const_new(256);

#[uniffi::export]
pub fn engine_api_version() -> u32 {
    2
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum EngineError {
    #[error("absolute application storage paths and a nonzero port are required")]
    InvalidOptions,
    #[error("could not initialize the engine runtime")]
    RuntimeUnavailable,
    #[error("engine resources are busy")]
    Busy,
    #[error("engine has closed")]
    Closed,
    #[error("offline worker startup failed")]
    StartFailed,
    #[error("offline worker shutdown failed")]
    ShutdownFailed,
    #[error("application storage is unavailable")]
    StorageUnavailable,
    #[error("resume the engine first")]
    NotRunning,
    #[error("Matrix action failed; check credentials, encrypted room membership, connectivity or profile recovery")]
    MatrixRejected,
    #[error("protected Matrix session could not be read or saved")]
    MatrixSessionUnavailable,
    #[error("restore the saved session explicitly")]
    MatrixRestoreRequired,
    #[error("no saved Matrix session")]
    MatrixNoSession,
    #[error("could not initialize the Matrix client or encrypted store")]
    MatrixClientFailed,
    #[error("homeserver rejected the login request")]
    MatrixLoginRejected,
    #[error("Matrix HTTPS connection failed")]
    MatrixTransportFailed,
    #[error("Matrix token validation or initial sync failed")]
    MatrixSyncFailed,
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct EngineSnapshot {
    pub peer_id: String,
    pub relay_server_enabled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, uniffi::Enum, serde::Serialize)]
pub enum EnginePhase {
    Suspended,
    Starting,
    Running,
    Suspending,
    Failed,
    Closing,
    Closed,
    ShutdownFailed,
}

#[derive(Clone, Copy, uniffi::Record, serde::Serialize)]
pub struct EngineStatus {
    pub revision: u64,
    pub phase: EnginePhase,
}

fn publish(status: &watch::Sender<EngineStatus>, phase: EnginePhase) {
    status.send_if_modified(|state| {
        if state.phase == phase {
            return false;
        }
        state.revision = state.revision.wrapping_add(1);
        state.phase = phase;
        true
    });
}

type Reply<T> = oneshot::Sender<Result<T, EngineError>>;

enum Command {
    UnlockIdentity(thematrix::IdentityKey, Reply<()>),
    ConfigureRelayOnly(bool, Reply<()>),
    Network(Reply<Arc<Network>>),
    VerifiedDownload(String, Reply<Option<String>>),
    Matrix(thematrix::MobileMatrixAction, Reply<MatrixView>),
    SubscribeMatrixNotifications(Reply<tokio::sync::broadcast::Receiver<thematrix::MatrixNotification>>),
    Resume(Reply<EngineSnapshot>),
    Suspend(Reply<()>),
}

#[derive(uniffi::Object)]
pub struct Engine {
    commands: mpsc::Sender<Command>,
    closing: watch::Sender<bool>,
    status: watch::Receiver<EngineStatus>,
    observers: Semaphore,
}

impl Engine {
    pub(crate) fn new_profile(data_dir: String, downloads_dir: String, port: u16, desktop: bool)
        -> Result<Arc<Self>, EngineError> {
        Self::open_profile(data_dir, downloads_dir, port, desktop, false)
    }

    /// Rust-only local SDK test host. This does not change the foreign ABI.
    pub fn new_loopback(data_dir: String, downloads_dir: String, port: u16)
        -> Result<Arc<Self>, EngineError> {
        Self::open_profile(data_dir, downloads_dir, port, false, true)
    }

    fn open_profile(data_dir: String, downloads_dir: String, port: u16, desktop: bool, local: bool)
        -> Result<Arc<Self>, EngineError> {
        if port == 0 {
            return Err(EngineError::InvalidOptions);
        }
        let slot = if local { &LOCAL_RUNTIMES } else { &RUNTIMES }
            .try_acquire()
            .map_err(|_| EngineError::Busy)?;
        let (paths, locks) = storage::acquire(data_dir.into(), downloads_dir.into())?;
        let lifecycle = if local {
            OfflineLifecycle::local_pair(paths, port)
        } else if desktop {
            OfflineLifecycle::sdk_desktop(paths, port)
        } else {
            #[cfg(feature = "stress-core")]
            { stress_api::take_probe(&paths, port)?
                .unwrap_or_else(|| OfflineLifecycle::mobile(paths, port)) }
            #[cfg(not(feature = "stress-core"))]
            { OfflineLifecycle::mobile(paths, port) }
        };
        let (closing, close) = watch::channel(false);
        let (updates, status) = watch::channel(EngineStatus {
            revision: 0,
            phase: EnginePhase::Suspended,
        });
        let (commands, receiver) = mpsc::channel(8);
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("thematrix-engine".into())
            .spawn(move || {
                let mut runtime_builder = tokio::runtime::Builder::new_multi_thread();
                runtime_builder
                    .worker_threads(if local { 1 } else { 2 })
                    .max_blocking_threads(if local { 1 } else { 4 })
                    .enable_all();
                let Ok(runtime) = runtime_builder.build() else {
                    return;
                };
                if ready.send(()).is_err() {
                    return;
                }
                let clean = runtime.block_on(serve(
                    lifecycle,
                    receiver,
                    close,
                    &updates,
                ));
                drop(runtime);
                drop(locks);
                drop(slot);
                publish(&updates, if clean {
                    EnginePhase::Closed
                } else {
                    EnginePhase::ShutdownFailed
                });
            })
            .map_err(|_| EngineError::RuntimeUnavailable)?;
        started
            .recv()
            .map_err(|_| EngineError::RuntimeUnavailable)?;
        Ok(Arc::new(Self {
            commands,
            closing,
            status,
            observers: Semaphore::new(8),
        }))
    }

}

impl Engine {
    /// Rust-only subscription for trusted local API adapters. Notifications are bounded
    /// and carry only decrypted messages from the selected, authorized room.
    pub async fn subscribe_matrix_notifications(
        &self,
    ) -> Result<tokio::sync::broadcast::Receiver<thematrix::MatrixNotification>, EngineError> {
        self.request(Command::SubscribeMatrixNotifications).await
    }
}

#[uniffi::export]
impl Engine {
    #[uniffi::constructor]
    pub fn new(
        data_dir: String,
        downloads_dir: String,
        port: u16,
    ) -> Result<Arc<Self>, EngineError> {
        Self::new_profile(data_dir, downloads_dir, port, false)
    }

    /// Platform storage adapter only. Never return the profile key to the UI.
    pub async fn unlock_identity(&self, profile_key: Vec<u8>) -> Result<(), EngineError> {
        let key = thematrix::IdentityKey::new(profile_key).map_err(|_| EngineError::InvalidOptions)?;
        self.request(|reply| Command::UnlockIdentity(key, reply)).await
    }

    pub async fn configure_relay_only(&self, enabled: bool) -> Result<(), EngineError> {
        self.request(|reply| Command::ConfigureRelayOnly(enabled, reply)).await
    }

    /// Matrix sign-in, room selection, chat and authorization use the owned runtime.
    pub async fn matrix_command(&self, action: MatrixAction) -> Result<MatrixView, EngineError> {
        #[cfg(target_os = "android")]
        if matches!(action, MatrixAction::Connect { .. }) && !android_tls::ready() {
            return Err(EngineError::RuntimeUnavailable);
        }
        let action = action.into();
        self.request(|reply| Command::Matrix(action, reply)).await
    }

    pub async fn verified_download(&self, transfer_id: String) -> Result<Option<String>, EngineError> {
        if transfer_id.is_empty() || transfer_id.len() > 512 {
            return Err(EngineError::InvalidOptions);
        }
        self.request(|reply| Command::VerifiedDownload(transfer_id, reply)).await
    }

    pub async fn network(&self) -> Result<Arc<Network>, EngineError> {
        self.request(Command::Network).await
    }

    pub async fn resume(&self) -> Result<EngineSnapshot, EngineError> {
        self.request(Command::Resume).await
    }

    pub async fn suspend(&self) -> Result<(), EngineError> {
        self.request(Command::Suspend).await
    }

    pub async fn shutdown(&self) -> Result<(), EngineError> {
        // A full command queue must never prevent shutdown. All callers
        // observe the same terminal result, including after cancellation.
        self.closing.send_replace(true);
        let mut status = self.status.clone();
        let result = status
            .wait_for(|s| matches!(s.phase, EnginePhase::Closed | EnginePhase::ShutdownFailed))
            .await
            .map_err(|_| EngineError::ShutdownFailed)?
            .phase;
        match result {
            EnginePhase::Closed => Ok(()),
            _ => Err(EngineError::ShutdownFailed),
        }
    }

    pub fn status(&self) -> EngineStatus {
        *self.status.borrow()
    }

    /// Latest-value subscription. A revision gap means intermediate states
    /// coalesced. Cancelling the foreign future releases its observer permit.
    pub async fn wait_for_change(&self, revision: u64) -> Result<EngineStatus, EngineError> {
        let _permit = self.observers.try_acquire().map_err(|_| EngineError::Busy)?;
        let mut status = self.status.clone();
        let next = *status
            .wait_for(|s| {
                s.revision != revision
                    || matches!(s.phase, EnginePhase::Closed | EnginePhase::ShutdownFailed)
            })
            .await
            .map_err(|_| EngineError::Closed)?;
        Ok(next)
    }
}

impl Engine {
    async fn request<T>(
        &self,
        command: impl FnOnce(Reply<T>) -> Command,
    ) -> Result<T, EngineError> {
        if *self.closing.borrow() {
            return Err(EngineError::Closed);
        }
        let (reply, received) = oneshot::channel();
        self.commands
            .try_send(command(reply))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => EngineError::Busy,
                mpsc::error::TrySendError::Closed(_) => EngineError::Closed,
            })?;
        received.await.map_err(|_| EngineError::Closed)?
    }
}

async fn serve(
    mut lifecycle: OfflineLifecycle,
    mut receiver: mpsc::Receiver<Command>,
    mut close: watch::Receiver<bool>,
    updates: &watch::Sender<EngineStatus>,
) -> bool {
    loop {
        let command = tokio::select! {
            biased;
            _ = close.changed() => break,
            _ = lifecycle.worker_stopped() => {
                let _ = lifecycle.suspend().await;
                publish(updates, EnginePhase::Failed);
                continue;
            }
            command = receiver.recv() => command,
        };
        match command {
            Some(Command::UnlockIdentity(key, reply)) => {
                if !reply.is_closed() {
                    let result = if lifecycle.network().is_some() {
                        Err(EngineError::Busy)
                    } else {
                        lifecycle.unlock_identity(key).await.map_err(|_| EngineError::StorageUnavailable)
                    };
                    let _ = reply.send(result);
                }
            }
            Some(Command::ConfigureRelayOnly(enabled, reply)) => {
                if !reply.is_closed() {
                    let _ = reply.send(lifecycle.configure_relay_only(enabled).map_err(|_| EngineError::Busy));
                }
            }
            Some(Command::Matrix(action, reply)) => {
                if !reply.is_closed() {
                    let quitting = matches!(action, thematrix::MobileMatrixAction::QuitRoom { .. })
                        && lifecycle.network().is_some();
                    let result = lifecycle.matrix_action(action).await.map(MatrixView::from)
                        .map_err(|error| {
                            use thematrix::MobileLoginFailure as Failure;
                            match error.downcast_ref::<Failure>() {
                                Some(Failure::Session) => EngineError::MatrixSessionUnavailable,
                                Some(Failure::RestoreRequired) => EngineError::MatrixRestoreRequired,
                                Some(Failure::NoSession) => EngineError::MatrixNoSession,
                                Some(Failure::Client) => EngineError::MatrixClientFailed,
                                Some(Failure::Server) => EngineError::MatrixLoginRejected,
                                Some(Failure::Transport) => EngineError::MatrixTransportFailed,
                                Some(Failure::Sync) => EngineError::MatrixSyncFailed,
                                None => EngineError::MatrixRejected,
                            }
                        });
                    if quitting && lifecycle.network().is_none() {
                        publish(updates, EnginePhase::Suspended);
                    }
                    let _ = reply.send(result);
                }
            }
            Some(Command::SubscribeMatrixNotifications(reply)) => {
                let result = lifecycle
                    .subscribe_matrix_notifications()
                    .ok_or(EngineError::NotRunning);
                let _ = reply.send(result);
            }
            Some(Command::VerifiedDownload(id, reply)) => {
                if !reply.is_closed() {
                    let result = match lifecycle.network() {
                        Some(network) => network.verified_download(&id).await.map_err(|_| EngineError::StorageUnavailable),
                        None => Err(EngineError::NotRunning),
                    };
                    let _ = reply.send(result);
                }
            }
            Some(Command::Network(reply)) => {
                let _ = reply.send(lifecycle.network().map(Network::wrap).ok_or(EngineError::NotRunning));
            }
            Some(Command::Resume(reply)) => {
                if reply.is_closed() {
                    continue;
                }
                if updates.borrow().phase != EnginePhase::Running {
                    publish(updates, EnginePhase::Starting);
                }
                let result = lifecycle
                    .resume()
                    .await
                    .map(|state| EngineSnapshot {
                        peer_id: state.peer_id,
                        relay_server_enabled: state.relay_server_enabled,
                    })
                    .map_err(|_| EngineError::StartFailed);
                publish(updates, if result.is_ok() {
                    EnginePhase::Running
                } else {
                    EnginePhase::Failed
                });
                let _ = reply.send(result);
            }
            Some(Command::Suspend(reply)) => {
                if updates.borrow().phase == EnginePhase::Running {
                    publish(updates, EnginePhase::Suspending);
                }
                let result = lifecycle.suspend().await.map_err(|_| EngineError::ShutdownFailed);
                publish(updates, if result.is_ok() {
                    EnginePhase::Suspended
                } else {
                    EnginePhase::Failed
                });
                let _ = reply.send(result);
            }
            None => break,
        }
    }
    receiver.close();
    drop(receiver);
    publish(updates, EnginePhase::Closing);
    lifecycle.suspend().await.is_ok()
}

#[cfg(feature = "stress-core")]
pub mod stress_api;
