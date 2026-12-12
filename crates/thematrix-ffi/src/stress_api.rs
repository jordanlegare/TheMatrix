//! Blocking, local-only test interface. Never compiled into production bindings.
use std::sync::Mutex;
use thematrix::{CoreStep, CoreStress};
use tokio::runtime::Runtime;

struct Session {
    suite: CoreStress,
    runtime: Runtime,
}

// Serialize the developer entry points. A concurrent caller fails immediately.
static SESSION: Mutex<Option<Session>> = Mutex::new(None);

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum StressError {
    #[error("a core stress operation is already running")]
    Busy,
    #[error("no core stress session")]
    Closed,
    #[error("core stress operation failed")]
    Failed,
}

#[uniffi::export]
pub fn stress_open(check: bool) -> Result<String, StressError> {
    let mut slot = SESSION.try_lock().map_err(|_| StressError::Busy)?;
    if slot.is_some() {
        return Err(StressError::Busy);
    }
    let suite = CoreStress::new(check).map_err(|error| {
        eprintln!("invalid stress settings: {error:#}");
        StressError::Failed
    })?;
    let runtime = Runtime::new().map_err(|_| StressError::Failed)?;
    *slot = Some(Session { suite, runtime });
    Ok(thematrix::CORE_VERSION.to_owned())
}

fn advance(step: CoreStep) -> Result<(), StressError> {
    let mut slot = SESSION.try_lock().map_err(|_| StressError::Busy)?;
    let Session { suite, runtime } = slot.as_mut().ok_or(StressError::Closed)?;
    runtime.block_on(suite.advance(step)).map_err(|error| {
        eprintln!("stress-core {step:?} failed: {error:#}");
        StressError::Failed
    })
}

macro_rules! operation {
    ($name:ident, $step:ident) => {
        #[uniffi::export]
        pub fn $name() -> Result<(), StressError> {
            advance(CoreStep::$step)
        }
    };
}

operation!(stress_directory, Directory);
operation!(stress_start, Start);
operation!(stress_signed_room, SignedRoom);
operation!(stress_reservations, Reservations);
operation!(stress_seed, Seed);
operation!(stress_inventory, Inventory);
operation!(stress_download, Download);
operation!(stress_restart, Restart);
operation!(stress_membership, Membership);
operation!(stress_circuit, Circuit);
operation!(stress_soak, Soak);
operation!(stress_finish, Finish);

#[uniffi::export]
pub fn stress_close() -> Result<(), StressError> {
    let mut slot = SESSION.try_lock().map_err(|_| StressError::Busy)?;
    if let Some(mut session) = slot.take() {
        session.runtime.block_on(session.suite.close()).map_err(|error| {
            eprintln!("stress-core cleanup failed: {error:#}");
            StressError::Failed
        })?;
    }
    Ok(())
}

#[derive(uniffi::Record)]
pub struct Checkpoint {
    pub data: String,
    pub downloads: String,
    pub port: u16,
    pub peer_id: String,
}

#[uniffi::export]
pub fn stress_checkpoint() -> Result<Checkpoint, StressError> {
    let mut slot = SESSION.try_lock().map_err(|_| StressError::Busy)?;
    let Session { suite, runtime } = slot.as_mut().ok_or(StressError::Closed)?;
    let (paths, port, peer_id) = runtime.block_on(suite.checkpoint()).map_err(|error| {
        eprintln!("stress-core checkpoint: {error:#}");
        StressError::Failed
    })?;
    Ok(Checkpoint {
        data: paths.data_dir.into_os_string().into_string().map_err(|_| StressError::Failed)?,
        downloads: paths.downloads_dir.into_os_string().into_string().map_err(|_| StressError::Failed)?,
        port,
        peer_id,
    })
}

pub(super) fn take_probe(
    paths: &thematrix::StoragePaths,
    port: u16,
) -> Result<Option<thematrix::OfflineLifecycle>, crate::EngineError> {
    let mut slot = SESSION.try_lock().map_err(|_| crate::EngineError::Busy)?;
    match slot.as_mut() {
        None => Ok(None),
        Some(session) => session.suite.take_probe(paths, port)
            .map(Some).ok_or(crate::EngineError::InvalidOptions),
    }
}

#[uniffi::export]
pub fn stress_focused(case: u8) -> Result<(), StressError> {
    let runtime = Runtime::new().map_err(|_| StressError::Failed)?;
    runtime.block_on(CoreStress::focused(case)).map_err(|error| {
        eprintln!("stress-core focused case {case}: {error:#}");
        StressError::Failed
    })
}

#[derive(uniffi::Record)]
pub struct Workload {
    pub peers: Vec<String>,
    pub relays: u32,
    pub consumers: u32,
    pub transfer_id: String,
    pub digest: String,
    pub bytes: u64,
}

#[uniffi::export]
pub fn stress_workload() -> Result<Workload, StressError> {
    let slot = SESSION.try_lock().map_err(|_| StressError::Busy)?;
    let plan = slot.as_ref().ok_or(StressError::Closed)?.suite.workload().ok_or(StressError::Failed)?;
    Ok(Workload {
        peers: plan.peers, relays: plan.relays, consumers: plan.consumers,
        transfer_id: plan.transfer_id, digest: plan.digest, bytes: plan.bytes,
    })
}

#[uniffi::export]
pub fn stress_network(index: u32) -> Result<std::sync::Arc<crate::network::Network>, StressError> {
    let slot = SESSION.try_lock().map_err(|_| StressError::Busy)?;
    let network = slot.as_ref().ok_or(StressError::Closed)?.suite.network(index).ok_or(StressError::Failed)?;
    Ok(crate::network::Network::wrap(network))
}
