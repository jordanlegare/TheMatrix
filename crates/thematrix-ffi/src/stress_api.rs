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
    let result = runtime.block_on(thematrix::drive_sdk(enqueue, suite.advance(step)));
    release_abandoned_actor();
    result.map_err(|error| {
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
    release_abandoned_actor();
    if let Some(mut session) = slot.take() {
        let result = session.runtime.block_on(session.suite.close());
        drop(session);
        CoreStress::record_runtime_drop();
        result.map_err(|error| {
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
    let result = runtime.block_on(thematrix::drive_sdk(enqueue, CoreStress::focused(case)));
    release_abandoned_actor();
    result.map_err(|error| {
        eprintln!("stress-core focused case {case}: {error:#}");
        StressError::Failed
    })
}

#[derive(uniffi::Record)]
pub struct Workload {
    pub peers: Vec<String>,
    pub relays: Vec<u32>,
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

// Separate from SESSION so the client can service SDK calls while the
// scenario thread awaits a reply. No foreign code runs with this lock held.
struct Pending {
    token: u64,
    network: std::sync::Arc<crate::network::Network>,
    command: Option<Instruction>,
    reply: tokio::sync::oneshot::Sender<bool>,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static READY: std::sync::Condvar = std::sync::Condvar::new();

// If the scenario times out, there may never be a next poll or reply.
// Drop the abandoned network handle without disturbing a live caller.
fn release_abandoned_actor() {
    if let Ok(mut slot) = PENDING.lock() {
        let abandoned = slot.take_if(|p| p.reply.is_closed());
        drop(slot);
        drop(abandoned);
    }
}

#[derive(uniffi::Record)]
pub struct Instruction {
    pub token: u64,
    pub index: u32,
    pub action: String,
    pub peer: String,
    pub transfer: String,
    pub digest: String,
    pub bytes: u64,
}

fn enqueue(request: thematrix::SdkRequest) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let Ok(mut slot) = PENDING.lock() else { return false };
    if slot.as_ref().is_some_and(|p| !p.reply.is_closed()) {
        return false;
    }
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    *slot = Some(Pending {
        token,
        network: crate::network::Network::wrap(request.network),
        command: Some(Instruction {
            token, index: request.index, action: request.action.into(),
            peer: request.peer, transfer: request.transfer,
            digest: request.digest, bytes: request.bytes,
        }),
        reply: request.reply,
    });
    READY.notify_one();
    true
}

#[uniffi::export]
pub fn stress_next() -> Result<Option<Instruction>, StressError> {
    let slot = PENDING.lock().map_err(|_| StressError::Busy)?;
    let (mut slot, _) = READY.wait_timeout_while(slot, std::time::Duration::from_millis(200),
        |p| p.is_none()).map_err(|_| StressError::Busy)?;
    if slot.as_ref().is_some_and(|p| p.reply.is_closed()) {
        slot.take();
    }
    Ok(slot.as_mut().and_then(|p| p.command.take()))
}

#[uniffi::export]
pub fn stress_actor(token: u64) -> Result<std::sync::Arc<crate::network::Network>, StressError> {
    let slot = PENDING.lock().map_err(|_| StressError::Busy)?;
    slot.as_ref().filter(|p| p.token == token && p.command.is_none() && !p.reply.is_closed())
        .map(|p| p.network.clone()).ok_or(StressError::Closed)
}

#[uniffi::export]
pub fn stress_reply(token: u64, response: Option<bool>) -> Result<(), StressError> {
    let mut slot = PENDING.lock().map_err(|_| StressError::Busy)?;
    let pending = slot.take_if(|p| p.token == token && p.command.is_none()).ok_or(StressError::Closed)?;
    drop(slot);
    if let Some(value) = response {
        pending.reply.send(value).map_err(|_| StressError::Closed)?;
    }
    Ok(())
}

#[uniffi::export]
pub async fn stress_manual(
    network: std::sync::Arc<crate::network::Network>, transfer: String, digest: String,
) -> Result<(), crate::network::NetworkError> {
    Ok(network.session.stress_manual(&transfer, &digest).await?)
}
