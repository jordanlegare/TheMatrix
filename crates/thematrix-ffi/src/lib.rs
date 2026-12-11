//! Versioned offline lifecycle bindings. Each handle owns one runtime.

use std::{path::PathBuf, sync::Arc};

use thematrix::{OfflineLifecycle, OfflineOptions, StoragePaths};
use tokio::sync::{mpsc, oneshot};

uniffi::setup_scaffolding!();

#[uniffi::export]
pub fn engine_api_version() -> u32 {
    1
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum EngineError {
    #[error("absolute application storage paths and a nonzero port are required")]
    InvalidOptions,
    #[error("could not initialize the engine runtime")]
    RuntimeUnavailable,
    #[error("engine command queue is full")]
    Busy,
    #[error("engine has closed")]
    Closed,
    #[error("offline worker startup failed")]
    StartFailed,
    #[error("offline worker shutdown failed")]
    ShutdownFailed,
}

#[derive(uniffi::Record)]
pub struct EngineSnapshot {
    pub peer_id: String,
    pub relay_server_enabled: bool,
}

type Reply<T> = oneshot::Sender<Result<T, EngineError>>;

enum Command {
    Resume(Reply<EngineSnapshot>),
    Suspend(Reply<()>),
    Close(Reply<()>),
}

#[derive(uniffi::Object)]
pub struct Engine {
    commands: mpsc::Sender<Command>,
}

#[uniffi::export]
impl Engine {
    #[uniffi::constructor]
    pub fn new(
        data_dir: String,
        downloads_dir: String,
        port: u16,
    ) -> Result<Arc<Self>, EngineError> {
        let data_dir = PathBuf::from(data_dir);
        let downloads_dir = PathBuf::from(downloads_dir);
        if !data_dir.is_absolute() || !downloads_dir.is_absolute() || port == 0 {
            return Err(EngineError::InvalidOptions);
        }
        let options = OfflineOptions::with_paths(
            StoragePaths {
                data_dir,
                downloads_dir,
            },
            port,
            false,
        );
        let (commands, receiver) = mpsc::channel(8);
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("thematrix-engine".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .max_blocking_threads(4)
                    .enable_all()
                    .build()
                else {
                    return;
                };
                if ready.send(()).is_err() {
                    return;
                }
                let closing = runtime.block_on(serve(OfflineLifecycle::new(options), receiver));
                drop(runtime);
                if let Some((reply, result)) = closing {
                    let _ = reply.send(result);
                }
            })
            .map_err(|_| EngineError::RuntimeUnavailable)?;
        started
            .recv()
            .map_err(|_| EngineError::RuntimeUnavailable)?;
        Ok(Arc::new(Self { commands }))
    }

    pub async fn resume(&self) -> Result<EngineSnapshot, EngineError> {
        self.request(Command::Resume).await
    }

    pub async fn suspend(&self) -> Result<(), EngineError> {
        self.request(Command::Suspend).await
    }

    pub async fn shutdown(&self) -> Result<(), EngineError> {
        self.request(Command::Close).await
    }
}

impl Engine {
    async fn request<T>(
        &self,
        command: impl FnOnce(Reply<T>) -> Command,
    ) -> Result<T, EngineError> {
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
) -> Option<(Reply<()>, Result<(), EngineError>)> {
    while let Some(command) = receiver.recv().await {
        match command {
            Command::Resume(reply) => {
                let result = lifecycle
                    .resume()
                    .await
                    .map(|state| EngineSnapshot {
                        peer_id: state.peer_id,
                        relay_server_enabled: state.relay_server_enabled,
                    })
                    .map_err(|_| EngineError::StartFailed);
                let _ = reply.send(result);
            }
            Command::Suspend(reply) => {
                let _ = reply.send(
                    lifecycle
                        .suspend()
                        .await
                        .map_err(|_| EngineError::ShutdownFailed),
                );
            }
            Command::Close(reply) => {
                receiver.close();
                return Some((
                    reply,
                    lifecycle
                        .suspend()
                        .await
                        .map_err(|_| EngineError::ShutdownFailed),
                ));
            }
        }
    }
    // Last foreign reference was dropped without explicit close.
    let _ = lifecycle.suspend().await;
    None
}
