#![recursion_limit = "512"]

#[cfg(feature = "desktop")]
mod app;
mod atomic_file;
mod matrix_fragments;
mod config;
mod crypto;
mod download_store;
mod dht;
mod discovery;
mod matrix;
mod peer_manager;
mod paths;
mod pqc;
mod provider_store;
mod relay_directory;
mod resume_store;
mod transfer;
#[cfg(any(feature = "desktop", feature = "tui"))]
mod torrent;
#[cfg(feature = "tui")]
mod tui;
#[cfg(feature = "swarm-stress")]
mod stress;

mod launch;
mod engine;

pub use engine::{MatrixNotification, OfflineEngine, OfflineError, OfflineLifecycle, OfflineOptions, OfflineSnapshot};
pub use launch::run_application;
pub use paths::StoragePaths;

#[cfg(feature = "stress-core")]
pub use stress::core::{CoreStress, Step as CoreStep, Workload, SdkRequest, drive_sdk};

#[cfg(feature = "stress-core")]
pub const CORE_VERSION: &str = env!("CARGO_PKG_VERSION");

mod network;
pub use network::LocalTransfer;
pub use dht::RemoteRecipientProgress;
pub use transfer::TransferPhase;
pub use network::{DownloadState, NetworkFailure, NetworkSession, NetworkState, SeedInfo};

mod mobile_identity;
pub use mobile_identity::IdentityKey;

mod mobile_matrix;
pub use mobile_matrix::{MobileLoginFailure, MobileMatrixAction, MobileMatrixView, MobileMatrixRoom, MobileMatrixMember, MobileMatrixMessage};
