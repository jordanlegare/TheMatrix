//! Native, synchronous C ABI over the production UniFFI-exported Rust API.
//! The caller owns pointers and must not free them during a call.
use super::{Engine, EngineError, engine_api_version};
use super::network::{Network, NetworkError, network_api_version};
use super::matrix::MatrixAction;
use serde_json::Value;
use std::ffi::{CStr, CString, c_char};
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::Arc;

pub struct TmEngine(Arc<Engine>);
pub struct TmNetwork(Arc<Network>);

#[repr(C)]
pub struct TmResult {
    pub code: i32,
    pub json: *mut c_char,
}

#[repr(C)]
pub struct TmMatrixAction {
    pub kind: u32,
    pub homeserver: *const c_char,
    pub username: *const c_char,
    pub password: *const c_char,
    pub room_id: *const c_char,
    pub body: *const c_char,
    pub user_id: *const c_char,
    pub filename: *const c_char,
    pub contents: *const c_char,
    pub address: *const c_char,
    pub hint: *const c_char,
    pub flag: u8,
    pub size: u64,
}

struct Fault(i32);
impl From<EngineError> for Fault {
    fn from(e: EngineError) -> Self {
        Self(match e {
            EngineError::InvalidOptions => 100,
            EngineError::RuntimeUnavailable => 101,
            EngineError::Busy => 102,
            EngineError::Closed => 103,
            EngineError::StartFailed => 104,
            EngineError::ShutdownFailed => 105,
            EngineError::StorageUnavailable => 106,
            EngineError::NotRunning => 107,
            EngineError::MatrixRejected => 108,
            EngineError::MatrixSessionUnavailable => 109,
            EngineError::MatrixRestoreRequired => 110,
            EngineError::MatrixNoSession => 111,
            EngineError::MatrixClientFailed => 112,
            EngineError::MatrixLoginRejected => 113,
            EngineError::MatrixTransportFailed => 114,
            EngineError::MatrixSyncFailed => 115,
        })
    }
}
impl From<NetworkError> for Fault {
    fn from(e: NetworkError) -> Self {
        Self(match e {
            NetworkError::Stopped => 200,
            NetworkError::UnknownSeed => 201,
            NetworkError::Rejected => 202,
            NetworkError::Busy => 203,
        })
    }
}

fn failure(code: i32) -> TmResult {
    TmResult { code, json: ptr::null_mut() }
}
fn ffi(f: impl FnOnce() -> Result<Value, Fault>) -> TmResult {
    match catch_unwind(AssertUnwindSafe(|| {
        let value = f()?;
        CString::new(value.to_string()).map_err(|_| Fault(3))
    })) {
        Ok(Ok(json)) => TmResult { code: 0, json: json.into_raw() },
        Ok(Err(e)) => failure(e.0),
        Err(_) => failure(2),
    }
}
fn value<T: serde::Serialize>(v: T) -> Result<Value, Fault> {
    serde_json::to_value(v).map_err(|_| Fault(3))
}
fn block<T, E: Into<Fault>>(future: impl Future<Output = Result<T, E>>) -> Result<T, Fault> {
    // The engine owns its actual networking runtime. The caller's temporary
    // executor only drives the exported future; it never spawns a new engine.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all().build().map_err(|_| Fault(3))?;
    runtime.block_on(future).map_err(Into::into)
}
unsafe fn string(p: *const c_char) -> Result<String, Fault> {
    if p.is_null() { return Err(Fault(1)); }
    let s = unsafe { CStr::from_ptr(p) }.to_str().map_err(|_| Fault(1))?;
    if s.len() > 262144 { return Err(Fault(1)); }
    Ok(s.to_owned())
}
fn boolean(v: u8) -> Result<bool, Fault> {
    match v { 0 => Ok(false), 1 => Ok(true), _ => Err(Fault(1)) }
}
unsafe fn key_bytes(key: *const u8, length: usize) -> Result<Vec<u8>, Fault> {
    if key.is_null() || length != 32 { return Err(Fault(1)); }
    Ok(unsafe { std::slice::from_raw_parts(key, length) }.to_vec())
}
unsafe fn matrix_action(p: *const TmMatrixAction) -> Result<MatrixAction, Fault> {
    let a = unsafe { p.as_ref() }.ok_or(Fault(1))?;
    Ok(match a.kind {
        1 => MatrixAction::Connect { homeserver: unsafe { string(a.homeserver) }?, username: unsafe { string(a.username) }?, password: unsafe { string(a.password) }?, restore: boolean(a.flag)? },
        2 => MatrixAction::CreateRoom,
        3 => MatrixAction::JoinRoom { room_id: unsafe { string(a.room_id) }? },
        4 => MatrixAction::Snapshot,
        5 => MatrixAction::Send { body: unsafe { string(a.body) }? },
        6 => MatrixAction::Authorize { user_id: unsafe { string(a.user_id) }? },
        7 => MatrixAction::Invite { user_id: unsafe { string(a.user_id) }? },
        8 => MatrixAction::AutoDownload { enabled: boolean(a.flag)? },
        9 => MatrixAction::Share { room_id: unsafe { string(a.room_id) }?, filename: unsafe { string(a.filename) }?, size: a.size },
        10 => MatrixAction::ExportRoster,
        11 => MatrixAction::InviteRoster { contents: unsafe { string(a.contents) }? },
        12 => MatrixAction::Bootstrap { address: unsafe { string(a.address) }? },
        13 => MatrixAction::RelayOnly { enabled: boolean(a.flag)? },
        14 => MatrixAction::GoOffline,
        15 => MatrixAction::RefreshTimeline,
        16 => MatrixAction::RelayServer { enabled: boolean(a.flag)? },
        17 => MatrixAction::QuitRoom { room_id: unsafe { string(a.room_id) }? },
        18 => MatrixAction::RestoreRoom { hint: unsafe { string(a.hint) }? },
        _ => return Err(Fault(1)),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_c_sdk_version() -> u32 { 1 }
#[unsafe(no_mangle)]
pub extern "C" fn tm_engine_api_version() -> u32 { engine_api_version() }
#[unsafe(no_mangle)]
pub extern "C" fn tm_network_api_version() -> u32 { network_api_version() }

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_result_free(result: TmResult) {
    if !result.json.is_null() {
        drop(unsafe { CString::from_raw(result.json) });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_free(handle: *mut TmEngine) {
    if !handle.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(handle) })));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_free(handle: *mut TmNetwork) {
    if !handle.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(handle) })));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_new(data_dir: *const c_char, downloads_dir: *const c_char, port: u16, out: *mut *mut TmEngine) -> TmResult {
    ffi(|| unsafe {
        let out = out.as_mut().ok_or(Fault(1))?;
        if !out.is_null() { return Err(Fault(1)); }
        let engine = Engine::new(string(data_dir)?, string(downloads_dir)?, port)?;
        *out = Box::into_raw(Box::new(TmEngine(engine)));
        Ok(Value::Null)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_new_desktop(data_dir: *const c_char, downloads_dir: *const c_char, port: u16, out: *mut *mut TmEngine) -> TmResult {
    ffi(|| unsafe {
        let out = out.as_mut().ok_or(Fault(1))?;
        if !out.is_null() { return Err(Fault(1)); }
        let engine = Engine::new_profile(string(data_dir)?, string(downloads_dir)?, port, true)?;
        *out = Box::into_raw(Box::new(TmEngine(engine)));
        Ok(Value::Null)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_network(handle: *const TmEngine, out: *mut *mut TmNetwork) -> TmResult {
    ffi(|| unsafe {
        let out = out.as_mut().ok_or(Fault(1))?;
        if !out.is_null() { return Err(Fault(1)); }
        let h = handle.as_ref().ok_or(Fault(1))?;
        let network = block(h.0.network())?;
        *out = Box::into_raw(Box::new(TmNetwork(network)));
        Ok(Value::Null)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_unlock_identity(handle: *const TmEngine, key: *const u8, length: usize) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.unlock_identity(key_bytes(key, length)?))?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_configure_relay_only(handle: *const TmEngine, enabled: u8) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.configure_relay_only(boolean(enabled)?))?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_matrix_command(handle: *const TmEngine, action: *const TmMatrixAction) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.matrix_command(matrix_action(action)?))?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_verified_download(handle: *const TmEngine, transfer_id: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.verified_download(string(transfer_id)?))?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_resume(handle: *const TmEngine) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.resume())?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_suspend(handle: *const TmEngine) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.suspend())?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_shutdown(handle: *const TmEngine) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.shutdown())?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_status(handle: *const TmEngine) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.status())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_engine_wait_for_change(handle: *const TmEngine, revision: u64) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.wait_for_change(revision))?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_last_discovery_route_count(handle: *const TmNetwork) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.last_discovery_route_count()?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_snapshot(handle: *const TmNetwork) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.snapshot()?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_refresh(handle: *const TmNetwork) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.refresh())?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_catalogue(handle: *const TmNetwork, offset: u32) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.catalogue(offset)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_transfer_ids(handle: *const TmNetwork, offset: u32) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.transfer_ids(offset)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_seed(handle: *const TmNetwork, transfer_id: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.seed(string(transfer_id)?)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_download(handle: *const TmNetwork, transfer_id: *const c_char, digest: *const c_char, provider: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.download(string(transfer_id)?, string(digest)?, string(provider)?))?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_discover(handle: *const TmNetwork, transfer_id: *const c_char, digest: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.discover(string(transfer_id)?, string(digest)?))?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_providers(handle: *const TmNetwork, transfer_id: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.providers(string(transfer_id)?)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_seeding(handle: *const TmNetwork, transfer_id: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.seeding(string(transfer_id)?)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_cancel(handle: *const TmNetwork, transfer_id: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.cancel(string(transfer_id)?))?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_stop_seeding(handle: *const TmNetwork, transfer_id: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.stop_seeding(string(transfer_id)?))?)
    })
}

// Add the display name to native JSON without changing the mobile UniFFI record.
#[derive(serde::Serialize)]
struct NativeTransfer {
    filename: String,
    #[serde(flatten)]
    state: super::network::LocalTransfer,
}

impl From<thematrix::LocalTransfer> for NativeTransfer {
    fn from(mut row: thematrix::LocalTransfer) -> Self {
        Self {
            filename: std::mem::take(&mut row.filename),
            state: row.into(),
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_local_transfers(handle: *const TmNetwork, after: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        let rows = h.0.session.local_transfers(&string(after)?).map_err(NetworkError::from)?;
        value(rows.into_iter().map(NativeTransfer::from).collect::<Vec<_>>())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_local_transfer(handle: *const TmNetwork, transfer_id: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        let row = h.0.session.local_transfer(&string(transfer_id)?).map_err(NetworkError::from)?;
        value(row.map(NativeTransfer::from))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_progress(handle: *const TmNetwork, transfer_id: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.progress(string(transfer_id)?)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_peer_state(handle: *const TmNetwork, peer_id: *const c_char) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.peer_state(string(peer_id)?)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_blocked_peers(handle: *const TmNetwork, offset: u32) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.blocked_peers(offset)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_set_blocked(handle: *const TmNetwork, peer_id: *const c_char, blocked: u8) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(block(h.0.set_blocked(string(peer_id)?, boolean(blocked)?))?)
    })
}


#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_connected_peers(handle: *const TmNetwork, offset: u32) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.connected_peers(offset)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_network_remote_recipients(handle: *const TmNetwork, offset: u32) -> TmResult {
    ffi(|| unsafe {
        let h = handle.as_ref().ok_or(Fault(1))?;
        value(h.0.remote_recipients(offset)?)
    })
}
