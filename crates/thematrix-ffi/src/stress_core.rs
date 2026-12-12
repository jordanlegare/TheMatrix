//! Native client of the generated UniFFI C ABI. No core or DHT imports.
//! UniFFI owns the layout, future handles and serialization of the records.
use std::{
    mem::ManuallyDrop,
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};

use thematrix_ffi::{self as sdk, EnginePhase, EngineSnapshot, EngineStatus, UniFfiTag};
use sdk::stress_api as api;
use uniffi::{Handle, Lift, RustBuffer, RustCallStatus, RustCallStatusCode, RustFuturePoll};

type Result<T> = std::result::Result<T, String>;

fn checked<T>(name: &str, call: impl FnOnce(&mut RustCallStatus) -> T) -> Result<T> {
    let mut status = RustCallStatus::default();
    let output = call(&mut status);
    if status.code != RustCallStatusCode::Success {
        let bytes = ManuallyDrop::into_inner(status.error_buf).destroy_into_vec();
        let variant = bytes.get(..4).and_then(|v| v.try_into().ok()).map(i32::from_be_bytes);
        return Err(format!("{name}: {:?}, error variant {variant:?}", status.code));
    }
    Ok(output)
}

fn decode<T: Lift<UniFfiTag, FfiType = RustBuffer>>(buf: RustBuffer) -> Result<T> {
    T::try_lift(buf).map_err(|error| format!("invalid UniFFI return: {error}"))
}

// The CLI polls one SDK call at a time. Never pass borrowed Rust pointers as
// callback data. A late wake from a cancelled operation has a different token.
static WAKE: Mutex<Option<(u64, mpsc::SyncSender<RustFuturePoll>)>> = Mutex::new(None);

extern "C" fn wake(token: u64, state: RustFuturePoll) {
    if let Ok(mut slot) = WAKE.lock()
        && slot.as_ref().is_some_and(|(id, _)| *id == token)
        && let Some((_, tx)) = slot.take()
    {
        let _ = tx.try_send(state);
    }
}

// Safety: call sites pair each generated method with its exact UniFFI
// return family (RustBuffer or void). Each future is freed exactly once.
unsafe fn complete<T>(
    handle: Handle,
    poll: unsafe extern "C" fn(Handle, uniffi::RustFutureContinuationCallback, u64),
    finish: unsafe extern "C" fn(Handle, &mut RustCallStatus) -> T,
    free: unsafe extern "C" fn(Handle),
) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(180);
    let result = (|| loop {
        let (tx, rx) = mpsc::sync_channel(1);
        let token = handle.as_raw();
        *WAKE.lock().map_err(|_| "callback lock poisoned")? = Some((token, tx));
        unsafe { poll(handle.clone(), wake, token) };
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining).map_err(|_| "SDK future timed out")? {
            RustFuturePoll::Ready => {
                return checked("SDK completion", |status| unsafe { finish(handle.clone(), status) });
            }
            RustFuturePoll::Wake => continue,
        }
    })();
    unsafe { free(handle) };
    result
}

struct Engine(Handle);

impl Engine {
    fn reference(&self) -> Result<Handle> {
        // Each method consumes an owned clone, leaving the original for Drop.
        checked("engine_clone", |s| unsafe {
            sdk::uniffi_thematrix_ffi_fn_clone_engine(self.0.clone(), s)
        })
    }

    fn status(&self) -> Result<EngineStatus> {
        let handle = self.reference()?;
        decode(checked("status", |s| sdk::uniffi_thematrix_ffi_fn_method_engine_status(handle, s))?)
    }

    fn record<T: Lift<UniFfiTag, FfiType = RustBuffer>>(&self, future: Handle) -> Result<T> {
        decode(unsafe {
            complete(
                future,
                sdk::ffi_thematrix_ffi_rust_future_poll_rust_buffer,
                sdk::ffi_thematrix_ffi_rust_future_complete_rust_buffer,
                sdk::ffi_thematrix_ffi_rust_future_free_rust_buffer,
            )
        }?)
    }

    fn command(&self, call: extern "C" fn(Handle) -> Handle) -> Result<()> {
        unsafe {
            complete(
                call(self.reference()?),
                sdk::ffi_thematrix_ffi_rust_future_poll_void,
                sdk::ffi_thematrix_ffi_rust_future_complete_void,
                sdk::ffi_thematrix_ffi_rust_future_free_void,
            )
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // The constructor transferred one reference to this owner.
        let _ = checked("engine_free", |s| unsafe {
            sdk::uniffi_thematrix_ffi_fn_free_engine(self.0.clone(), s)
        });
    }
}

fn checkpoint() -> Result<()> {
    let point: api::Checkpoint = decode(checked("checkpoint", |s| {
        api::uniffi_thematrix_ffi_fn_func_stress_checkpoint(s)
    })?)?;
    let engine = Engine(checked("engine_new", |s| {
        sdk::uniffi_thematrix_ffi_fn_constructor_engine_new(
            RustBuffer::from_vec(point.data.into_bytes()),
            RustBuffer::from_vec(point.downloads.into_bytes()),
            point.port,
            s,
        )
    })?);
    let result = (|| {
        let initial = engine.status()?;
        if initial.phase != EnginePhase::Suspended {
            return Err("expected suspended SDK engine".to_owned());
        }
        let snapshot: EngineSnapshot = engine.record(
            sdk::uniffi_thematrix_ffi_fn_method_engine_resume(engine.reference()?),
        )?;
        let running: EngineStatus = engine.record(
            sdk::uniffi_thematrix_ffi_fn_method_engine_wait_for_change(engine.reference()?, initial.revision),
        )?;
        if snapshot.peer_id != point.peer_id || snapshot.relay_server_enabled
            || running.phase != EnginePhase::Running || running.revision == initial.revision
        {
            return Err("SDK identity, role or lifecycle mismatch".to_owned());
        }
        engine.command(sdk::uniffi_thematrix_ffi_fn_method_engine_suspend)?;
        if engine.status()?.phase != EnginePhase::Suspended {
            return Err("SDK did not suspend".to_owned());
        }
        Ok(())
    })();
    engine.command(sdk::uniffi_thematrix_ffi_fn_method_engine_shutdown)?;
    if engine.status()?.phase != EnginePhase::Closed {
        return Err("SDK did not close".to_owned());
    }
    result
}

fn run(check: bool) -> Result<()> {
    let version = checked("engine_api_version", |s| sdk::uniffi_thematrix_ffi_fn_func_engine_api_version(s))?;
    if version != 2 {
        return Err(format!("expected SDK v2, loaded v{version}"));
    }
    let version: String = decode(checked("stress_open", |s| {
        api::uniffi_thematrix_ffi_fn_func_stress_open(i8::from(check), s)
    })?)?;
    println!("[stress-core] UniFFI API 2, Rust core v{version}");
    let result = (|| {
        if let Ok(tag) = std::env::var("THEMATRIX_STRESS_CORE_TAG")
            && tag != format!("v{version}")
        {
            return Err(format!("expected {tag}, linked Rust core v{version}"));
        }
        macro_rules! step {
            ($function:ident) => {{
                let name = stringify!($function);
                println!("[stress-core] {name}");
                checked(name, |status| api::$function(status))?;
            }};
        }
        if !check {
            step!(uniffi_thematrix_ffi_fn_func_stress_directory);
        }
        step!(uniffi_thematrix_ffi_fn_func_stress_start);
        step!(uniffi_thematrix_ffi_fn_func_stress_signed_room);
        step!(uniffi_thematrix_ffi_fn_func_stress_reservations);
        step!(uniffi_thematrix_ffi_fn_func_stress_seed);
        step!(uniffi_thematrix_ffi_fn_func_stress_inventory);
        step!(uniffi_thematrix_ffi_fn_func_stress_download);
        println!("[stress-core] SDK checkpoint, resume, status, suspend and shutdown");
        checkpoint()?;
        step!(uniffi_thematrix_ffi_fn_func_stress_restart);
        if !check {
            step!(uniffi_thematrix_ffi_fn_func_stress_membership);
            step!(uniffi_thematrix_ffi_fn_func_stress_circuit);
            step!(uniffi_thematrix_ffi_fn_func_stress_soak);
        }
        step!(uniffi_thematrix_ffi_fn_func_stress_finish);
        Ok(())
    })();
    let closed = checked("stress_close", |s| api::uniffi_thematrix_ffi_fn_func_stress_close(s));
    result.and(closed)
}

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [] => run(false),
        [flag] if flag == "--check" => run(true),
        _ => Err("usage: stress-core [--check]".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn focused(case: u8) -> Result<()> {
        checked("stress_focused", |s| api::uniffi_thematrix_ffi_fn_func_stress_focused(case, s))
    }

    #[test]
    #[ignore = "local swarm regression"]
    fn occupied_port_reports_worker_bind_failure_before_room_setup() -> Result<()> {
        focused(0)
    }

    #[test]
    fn quic_restart_preserves_identity_and_advertises_a_ready_new_listener() -> Result<()> {
        focused(1)
    }

    #[test]
    #[ignore = "local swarm regression"]
    fn inventory_push_recovers_suppressed_consumer_negotiation() -> Result<()> {
        focused(2)
    }

    #[test]
    #[ignore = "local swarm regression"]
    fn forced_relay_recovery_with_inventory_tcp_and_quic() -> Result<()> {
        focused(3)
    }

    #[test]
    #[ignore = "local swarm regression"]
    fn kademlia_repeated_and_unique_content_lifecycle() -> Result<()> {
        focused(4)
    }

    #[test]
    fn simulated_rooms_cover_partial_final_room_and_cross_room_edges() -> Result<()> {
        focused(5)
    }

    #[test]
    fn cancellation_checkpoint_requires_partial_verified_progress_and_in_flight_work() -> Result<()> {
        focused(6)
    }

    #[test]
    fn cancellation_checkpoint_selects_any_active_consumer_not_a_completed_first_client() -> Result<()> {
        focused(7)
    }

    #[test]
    fn restored_seed_inventory_targets_only_direct_sparse_room_neighbors() -> Result<()> {
        focused(8)
    }

    #[test]
    fn ffi_rejects_out_of_order_operations_and_releases_session() -> Result<()> {
        checked("close", |s| api::uniffi_thematrix_ffi_fn_func_stress_close(s))?;
        if checked("inventory", |s| api::uniffi_thematrix_ffi_fn_func_stress_inventory(s)).is_ok() {
            return Err("closed session accepted inventory".to_owned());
        }
        let version: String = decode(checked("open", |s| {
            api::uniffi_thematrix_ffi_fn_func_stress_open(1, s)
        })?)?;
        let wrong = checked("download", |s| api::uniffi_thematrix_ffi_fn_func_stress_download(s));
        checked("close", |s| api::uniffi_thematrix_ffi_fn_func_stress_close(s))?;
        assert!(!version.is_empty());
        assert!(wrong.is_err());
        Ok(())
    }
}
