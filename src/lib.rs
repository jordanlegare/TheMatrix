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

pub use engine::{OfflineEngine, OfflineError, OfflineLifecycle, OfflineOptions, OfflineSnapshot};
pub use launch::run_application;
pub use paths::StoragePaths;

// The opt-in host SDK reads the version from the linked core, not the FFI package.
#[cfg(feature = "swarm-stress")]
pub use stress::run_sdk_stress;

#[cfg(feature = "swarm-stress")]
pub fn stress_core_build() -> (&'static str, Option<&'static str>) {
    (env!("CARGO_PKG_VERSION"), option_env!("THEMATRIX_STRESS_CORE_REVISION"))
}
