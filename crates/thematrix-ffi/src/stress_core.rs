//! Native client of the generated UniFFI C ABI. No core or DHT imports.
//! UniFFI owns the layout, future handles and serialization of the records.
use std::{
    io::{self, IsTerminal},
    mem::ManuallyDrop,
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};

use thematrix_ffi::{self as sdk, EnginePhase, EngineSnapshot, EngineStatus, UniFfiTag};
use sdk::{network as net, stress_api as api};
use uniffi::{Handle, Lift, RustBuffer, RustCallStatus, RustCallStatusCode, RustFuturePoll};

type Result<T> = std::result::Result<T, String>;

fn checked<T>(name: &str, call: impl FnOnce(&mut RustCallStatus) -> T) -> Result<T> {
    let mut status = RustCallStatus::default();
    let output = call(&mut status);
    if status.code != RustCallStatusCode::Success {
        let buffer = ManuallyDrop::into_inner(status.error_buf);
        if status.code == RustCallStatusCode::Error && name.starts_with("network.") {
            let error: net::NetworkError = decode(buffer)?;
            return Err(format!("{name}: SDK {error:?}"));
        }
        if status.code == RustCallStatusCode::Error && matches!(name, "unlock_identity" | "matrix_command") {
            let error: sdk::EngineError = decode(buffer)?;
            return Err(format!("{name}: SDK {error:?}"));
        }
        let bytes = buffer.destroy_into_vec();
        let variant = bytes.get(..4).and_then(|v| v.try_into().ok()).map(i32::from_be_bytes);
        if status.code == RustCallStatusCode::Error && let Some(id) = variant {
            return Err(format!("{name}: SDK error variant={id}"));
        }
        return Err(format!("{name}: UniFFI status={:?} invalid or unexpected response", status.code));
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
// return family (RustBuffer, u64 object handle or void). Each future is freed exactly once.
unsafe fn complete<T>(
    name: &str,
    handle: Handle,
    poll: unsafe extern "C" fn(Handle, uniffi::RustFutureContinuationCallback, u64),
    finish: unsafe extern "C" fn(Handle, &mut RustCallStatus) -> T,
    free: unsafe extern "C" fn(Handle),
) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(180);
    let result = (|| loop {
        let (tx, rx) = mpsc::sync_channel(1);
        static TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let token = TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *WAKE.lock().map_err(|_| "callback lock poisoned")? = Some((token, tx));
        unsafe { poll(handle.clone(), wake, token) };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!("{name}: UniFFI future timed out"));
        }
        match rx.recv_timeout(remaining).map_err(|_| format!("{name}: UniFFI future timed out"))? {
            RustFuturePoll::Ready => {
                return checked(name, |status| unsafe { finish(handle.clone(), status) });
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

    fn network(&self) -> Result<Network> {
        let future = sdk::uniffi_thematrix_ffi_fn_method_engine_network(self.reference()?);
        // UniFFI 0.33 lowers an async object result to the u64 future family.
        // Successful completion transfers one owned Network reference to Drop.
        unsafe {
            let raw = complete(
                "engine.network",
                future,
                sdk::ffi_thematrix_ffi_rust_future_poll_u64,
                sdk::ffi_thematrix_ffi_rust_future_complete_u64,
                sdk::ffi_thematrix_ffi_rust_future_free_u64,
            )?;
            Handle::from_raw(raw).map(Network).ok_or_else(|| "missing SDK network handle".into())
        }
    }

    fn record<T: Lift<UniFfiTag, FfiType = RustBuffer>>(&self, name: &str, future: Handle) -> Result<T> {
        decode(unsafe {
            complete(
                name,
                future,
                sdk::ffi_thematrix_ffi_rust_future_poll_rust_buffer,
                sdk::ffi_thematrix_ffi_rust_future_complete_rust_buffer,
                sdk::ffi_thematrix_ffi_rust_future_free_rust_buffer,
            )
        }?)
    }

    fn command(&self, name: &str, call: extern "C" fn(Handle) -> Handle) -> Result<()> {
        self.finish_command(name, call(self.reference()?))
    }

    fn finish_command(&self, name: &str, future: Handle) -> Result<()> {
        unsafe {
            complete(
                name,
                future,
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
        // The shared stress profile must remain readable by the unprotected
        // fixture on rejoin. Exercise invalid provisioning without migrating it.
        let invalid = sdk::uniffi_thematrix_ffi_fn_method_engine_unlock_identity(
            engine.reference()?, <Vec<u8> as uniffi::Lower<UniFfiTag>>::lower(Vec::new()),
        );
        match engine.finish_command("unlock_identity", invalid) {
            Err(error) if error == "unlock_identity: SDK InvalidOptions" => {}
            Err(error) => return Err(error),
            Ok(()) => return Err("accepted empty identity key".into()),
        }
        // Matrix requires a protected profile and authenticated session. This
        // exercises the new ABI without contacting a homeserver in swarm CI.
        let action = <sdk::matrix::MatrixAction as uniffi::Lower<UniFfiTag>>::lower(sdk::matrix::MatrixAction::Snapshot);
        let matrix: Result<sdk::matrix::MatrixView> = engine.record("matrix_command",
            sdk::uniffi_thematrix_ffi_fn_method_engine_matrix_command(engine.reference()?, action));
        match matrix {
            Err(error) if error == "matrix_command: SDK MatrixRejected" => {},
            Err(error) => return Err(error),
            Ok(_) => return Err("unauthenticated Matrix snapshot was accepted".into()),
        }
        engine.finish_command("configure_relay_only",
            sdk::uniffi_thematrix_ffi_fn_method_engine_configure_relay_only(engine.reference()?, 0))?;
        let snapshot: EngineSnapshot = engine.record("resume",
            sdk::uniffi_thematrix_ffi_fn_method_engine_resume(engine.reference()?),
        )?;
        let running: EngineStatus = engine.record("wait_for_change",
            sdk::uniffi_thematrix_ffi_fn_method_engine_wait_for_change(engine.reference()?, initial.revision),
        )?;
        if snapshot.peer_id != point.peer_id || snapshot.relay_server_enabled
            || running.phase != EnginePhase::Running || running.revision == initial.revision
        {
            return Err("SDK identity, role or lifecycle mismatch".to_owned());
        }
        let absent: Option<String> = engine.record("verified_download",
            sdk::uniffi_thematrix_ffi_fn_method_engine_verified_download(
                engine.reference()?, input("missing-download-receipt"),
            ),
        )?;
        if absent.is_some() {
            return Err("export exposed an unverified download".into());
        }
        let network = engine.network()?;
        network.verify_offline_discovery()?;
        let state = network.snapshot()?;
        if state.peer_id != snapshot.peer_id || state.relay_server != snapshot.relay_server_enabled {
            return Err("Engine.network returned a different identity or relay role".into());
        }
        engine.command("suspend", sdk::uniffi_thematrix_ffi_fn_method_engine_suspend)?;
        match network.snapshot() {
            Err(e) if e == "network.snapshot: SDK Stopped" => {}
            Err(e) => return Err(e),
            Ok(_) => return Err("Engine.network remained live after suspend".into()),
        }
        if engine.status()?.phase != EnginePhase::Suspended {
            return Err("SDK did not suspend".to_owned());
        }
        Ok(())
    })();
    engine.command("shutdown", sdk::uniffi_thematrix_ffi_fn_method_engine_shutdown)?;
    if engine.status()?.phase != EnginePhase::Closed {
        return Err("SDK did not close".to_owned());
    }
    result
}

fn input(value: &str) -> RustBuffer {
    RustBuffer::from_vec(value.as_bytes().to_vec())
}

fn network_command(name: &str, future: Handle) -> Result<()> {
    // All Network commands return Result<(), NetworkError>.
    unsafe {
        complete(
            name,
            future,
            sdk::ffi_thematrix_ffi_rust_future_poll_void,
            sdk::ffi_thematrix_ffi_rust_future_complete_void,
            sdk::ffi_thematrix_ffi_rust_future_free_void,
        )
    }
}

struct Network(Handle);

impl Network {
    fn open(index: u32) -> Result<Self> {
        checked("stress_network", |s| api::uniffi_thematrix_ffi_fn_func_stress_network(index, s)).map(Self)
    }

    fn reference(&self) -> Result<Handle> {
        checked("network_clone", |s| unsafe {
            net::uniffi_thematrix_ffi_fn_clone_network(self.0.clone(), s)
        })
    }

    // Stress room snapshots are injected locally. Even a connected worker
    // must have no confirmed homeserver publication in this offline harness.
    fn verify_offline_discovery(&self) -> Result<()> {
        let h = self.reference()?;
        let count: Option<u32> = decode(checked("network.last_discovery_route_count", |s| {
            net::uniffi_thematrix_ffi_fn_method_network_last_discovery_route_count(h, s)
        })?)?;
        if count.is_some() {
            return Err("offline worker reported a Matrix discovery publication".into());
        }
        let h = self.reference()?;
        let peers: Vec<String> = decode(checked("network.connected_peers", |s| {
            net::uniffi_thematrix_ffi_fn_method_network_connected_peers(h, 0, s)
        })?)?;
        if peers.len() > 64 || peers.windows(2).any(|p| p[0] >= p[1]) {
            return Err("connected peer page is oversized or unsorted".into());
        }
        let h = self.reference()?;
        let recipients: Vec<net::RemoteRecipient> = decode(checked("network.remote_recipients", |s| {
            net::uniffi_thematrix_ffi_fn_method_network_remote_recipients(h, 0, s)
        })?)?;
        if recipients.len() > 64 || recipients.iter().any(|row| row.completed_bytes > row.total_bytes) {
            return Err("invalid recipient progress page".into());
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<net::NetworkSnapshot> {
        let h = self.reference()?;
        decode(checked("network.snapshot", |s| net::uniffi_thematrix_ffi_fn_method_network_snapshot(h, s))?)
    }

    fn download(&self, plan: &api::Workload, digest: &str) -> Result<()> {
        network_command("network.download", net::uniffi_thematrix_ffi_fn_method_network_download(
            self.reference()?, input(&plan.transfer_id), input(digest), input(&plan.peers[0]),
        ))
    }

    fn progress(&self, id: &str) -> Result<Option<net::Progress>> {
        let h = self.reference()?;
        decode(checked("network.progress", |s| net::uniffi_thematrix_ffi_fn_method_network_progress(h, input(id), s))?)
    }

    fn policy(&self, provider: &str, blocked: bool) -> Result<()> {
        network_command("network.set_blocked", net::uniffi_thematrix_ffi_fn_method_network_set_blocked(
            self.reference()?, input(provider), i8::from(blocked),
        ))?;
        let deadline = Instant::now() + Duration::from_secs(if blocked { 30 } else { 60 });
        loop {
            let h = self.reference()?;
            let state: net::PeerState = decode(checked("network.peer_state", |s| {
                net::uniffi_thematrix_ffi_fn_method_network_peer_state(h, input(provider), s)
            })?)?;
            if state.blocked == blocked && state.connected != blocked {
                // The isolated probe profile only blocks this one provider.
                let h = self.reference()?;
                let peers: Vec<String> = decode(checked("network.blocked_peers", |s| {
                    net::uniffi_thematrix_ffi_fn_method_network_blocked_peers(h, 0, s)
                })?)?;
                if peers.iter().any(|id| id == provider) != blocked {
                    return Err("block list and peer state disagree".into());
                }
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("peer_state expected blocked={blocked}, got blocked={} connected={}",
                    state.blocked, state.connected));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        if let Err(error) = checked("network_free", |s| unsafe {
            net::uniffi_thematrix_ffi_fn_free_network(self.0.clone(), s)
        }) {
            eprintln!("{error}");
        }
    }
}

// Keep the status at a fixed column, even when peer indices and operation
// names vary. Pad the plain label before adding ANSI sequences.
#[derive(Clone, Copy)]
enum ReportStatus {
    Running,
    Pass,
    Failed,
}

fn status_field(status: ReportStatus, color: bool) -> String {
    let (label, ansi) = match status {
        ReportStatus::Running => ("RUN", ""),
        ReportStatus::Pass => ("PASS", "\x1b[32m"),
        ReportStatus::Failed => ("FAILED", "\x1b[31m"),
    };
    if color && !ansi.is_empty() {
        format!("{ansi}{label:<6}\x1b[0m")
    } else {
        format!("{label:<6}")
    }
}

fn color_enabled() -> bool {
    io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && std::env::var_os("TERM").is_none_or(|value| value != "dumb")
}

fn report_line(
    status: ReportStatus,
    label: &str,
    elapsed_ms: Option<u128>,
    error: Option<&str>,
    color: bool,
) -> String {
    let mut line = format!("[stress-core] {}  {label}", status_field(status, color));
    if let Some(ms) = elapsed_ms {
        line.push_str(&format!(" elapsed_ms={ms}"));
    }
    if let Some(error) = error {
        line.push_str(&format!(" error={error}"));
    }
    line
}

fn report_result<T>(label: &str, started: Instant, result: &Result<T>) {
    let status = if result.is_ok() { ReportStatus::Pass } else { ReportStatus::Failed };
    println!("{}", report_line(
        status, label, Some(started.elapsed().as_millis()),
        result.as_ref().err().map(String::as_str), color_enabled(),
    ));
}

fn stage<T>(name: &str, call: impl FnOnce() -> Result<T>) -> Result<T> {
    let label = format!("stage={name}");
    println!("{}", report_line(ReportStatus::Running, &label, None, None, color_enabled()));
    let started = Instant::now();
    let result = call();
    report_result(&label, started, &result);
    result
}

fn at<T>(index: u32, operation: &str, call: impl FnOnce() -> Result<T>) -> Result<T> {
    let started = Instant::now();
    let label = format!("peer={index} operation={operation}");
    let result = call().map_err(|e| format!("{label} {e}"));
    report_result(&label, started, &result);
    result
}

fn prepare() -> Result<api::Workload> {
    let plan: api::Workload = decode(checked("workload", |s| api::uniffi_thematrix_ffi_fn_func_stress_workload(s))?)?;
    if plan.consumers == 0 || plan.consumers as usize >= plan.peers.len() || plan.bytes == 0 {
        return Err("invalid workload returned by UniFFI".into());
    }
    for (idx, id) in plan.peers.iter().enumerate() {
        let index = idx as u32;
        at(index, "snapshot", || {
            let network = Network::open(index)?;
            network.verify_offline_discovery()?;
            let state = network.snapshot()?;
            if state.peer_id != *id || state.relay_server != plan.relays.contains(&index) || state.connections == 0 {
                return Err("SDK identity, role or connected count disagrees with live overlay".into());
            }
            Ok(())
        })?;
    }
    for index in 1..=plan.consumers {
        at(index, "refresh", || {
            let network = Network::open(index)?;
            network_command("network.refresh", net::uniffi_thematrix_ffi_fn_method_network_refresh(network.reference()?))
        })?;
    }
    Ok(plan)
}

fn queue(plan: &api::Workload) -> Result<()> {
    for index in 1..=plan.consumers {
        let network = at(index, "network", || Network::open(index))?;
        at(index, "transfer_ids", || {
            let count = network.snapshot()?.inventory_entries;
            for offset in (0..count).step_by(64) {
                let h = network.reference()?;
                let ids: Vec<String> = decode(checked("network.transfer_ids", |s| {
                    net::uniffi_thematrix_ffi_fn_method_network_transfer_ids(h, offset as u32, s)
                })?)?;
                if ids.len() > 64 {
                    return Err("oversized inventory page".into());
                }
                if ids.contains(&plan.transfer_id) {
                    return Ok(());
                }
            }
            Err("SDK omitted a confirmed inventory entry".into())
        })?;
        at(index, "catalogue", || {
            let count = network.snapshot()?.inventory_entries;
            for offset in (0..count).step_by(64) {
                let h = network.reference()?;
                let entries: Vec<net::CatalogueEntry> = decode(checked("network.catalogue", |s| {
                    net::uniffi_thematrix_ffi_fn_method_network_catalogue(h, offset as u32, s)
                })?)?;
                if entries.len() > 64 {
                    return Err("oversized catalogue page".into());
                }
                if let Some(entry) = entries.iter().find(|row| row.transfer_id == plan.transfer_id) {
                    if entry.filename.is_empty() || entry.size != plan.bytes {
                        return Err("catalogue metadata disagrees with source fixture".into());
                    }
                    return Ok(());
                }
            }
            Err("SDK catalogue omitted a confirmed inventory entry".into())
        })?;
        at(index, "seed", || {
            let h = network.reference()?;
            let seed: net::Seed = decode(checked("network.seed", |s| {
                net::uniffi_thematrix_ffi_fn_method_network_seed(h, input(&plan.transfer_id), s)
            })?)?;
            if seed.sha256 != plan.digest || seed.size != plan.bytes || !seed.providers.contains(&plan.peers[0]) {
                return Err("SDK inventory disagrees with source fixture".into());
            }
            Ok(())
        })?;
        at(index, "reject_digest", || {
            match network.download(plan, "invalid") {
                Err(e) if e == "network.download: SDK UnknownSeed" => Ok(()),
                Err(e) => Err(e),
                Ok(()) => Err("accepted mismatched digest".into()),
            }
        })?;
        at(index, "download", || network.download(plan, &plan.digest))?;
    }
    Ok(())
}

fn verify_local(network: &Network, id: &str, receipt: Option<u64>) -> Result<()> {
    let h = network.reference()?;
    let row: Option<net::LocalTransfer> = decode(checked("network.local_transfer", |s| {
        net::uniffi_thematrix_ffi_fn_method_network_local_transfer(h, input(id), s)
    })?)?;
    let row = row.ok_or("missing local SDK row")?;
    if let Some(bytes) = receipt {
        if row.phase != Some(net::LocalPhase::Complete) || row.completed != bytes || row.total != bytes {
            return Err("local transfer disagrees with completed download".into());
        }
    } else if !row.seeding {
        return Err("local transfer omitted source seeding state".into());
    }
    let mut after = String::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let h = network.reference()?;
        let page: Vec<net::LocalTransfer> = decode(checked("network.local_transfers", |s| {
            net::uniffi_thematrix_ffi_fn_method_network_local_transfers(h, input(&after), s)
        })?)?;
        if page.len() > 64 || page.windows(2).any(|w| w[0].transfer_id >= w[1].transfer_id)
            || page.first().is_some_and(|first| first.transfer_id <= after)
        {
            return Err("invalid local transfer page".into());
        }
        if page.iter().any(|item| item.transfer_id == id && item.phase == row.phase
            && item.completed == row.completed && item.total == row.total
            && (receipt.is_some() || item.seeding)) {
            return Ok(());
        }
        if page.len() < 64 { break; }
        after = page[63].transfer_id.clone();
    }
    Err("local transfer missing from SDK pages".into())
}

fn verify_progress(plan: &api::Workload) -> Result<()> {
    at(0, "local_seed", || verify_local(&Network::open(0)?, &plan.transfer_id, None))?;
    for index in 1..=plan.consumers {
        at(index, "progress", || {
            let network = Network::open(index)?;
            verify_local(&network, &plan.transfer_id, Some(plan.bytes))?;
            let p = network.progress(&plan.transfer_id)?.ok_or("missing SDK receipt")?;
            if !p.complete || p.failed || p.completed != plan.bytes || p.total != plan.bytes {
                return Err(format!("verified file disagrees with SDK receipt {}/{} complete={} failed={}",
                    p.completed, p.total, p.complete, p.failed));
            }
            Ok(())
        })?;
    }
    Ok(())
}

// The scenario runs on a separate thread. Only the client drives SDK
// commands, one at a time, including during the overnight soak.
fn service(call: &api::Instruction) -> Result<bool> {
    let actor = Network(checked("stress_actor", |s| {
        api::uniffi_thematrix_ffi_fn_func_stress_actor(call.token, s)
    })?);
    let id = || input(&call.transfer);
    let digest = || input(&call.digest);
    match call.action.as_str() {
        "sample" => {
            let snapshot = actor.snapshot()?;
            if snapshot.peer_id != call.peer {
                return Err(format!("sample {} identity mismatch", call.bytes));
            }
        }
        "inventory" => {
            let deadline = Instant::now() + Duration::from_secs(120);
            let mut refresh = Instant::now();
            loop {
                let h = actor.reference()?;
                let result = checked("network.seed", |s| {
                    net::uniffi_thematrix_ffi_fn_method_network_seed(h, id(), s)
                });
                match result {
                    Ok(buffer) => {
                        let seed: net::Seed = decode(buffer)?;
                        if seed.sha256 != call.digest || seed.size != call.bytes {
                            return Err("repeated seed metadata mismatch".into());
                        }
                        if seed.providers.contains(&call.peer) {
                            break;
                        }
                    }
                    Err(e) if e == "network.seed: SDK UnknownSeed" => {}
                    Err(e) => return Err(e),
                }
                if Instant::now() >= deadline {
                    return Err("SDK inventory missing expected provider after 120s".into());
                }
                if Instant::now() >= refresh {
                    network_command("network.refresh", net::uniffi_thematrix_ffi_fn_method_network_refresh(actor.reference()?))?;
                    refresh = Instant::now() + Duration::from_secs(3);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        "discover" => network_command("network.discover",
            net::uniffi_thematrix_ffi_fn_method_network_discover(actor.reference()?, id(), digest()))?,
        "providers" => {
            let h = actor.reference()?;
            let providers: Vec<String> = decode(checked("network.providers", |s| {
                net::uniffi_thematrix_ffi_fn_method_network_providers(h, id(), s)
            })?)?;
            if !providers.contains(&call.peer) {
                return Err("SDK provider list disagrees with Kademlia".into());
            }
        }
        "manual" => network_command("network.manual",
            api::uniffi_thematrix_ffi_fn_func_stress_manual(actor.reference()?, id(), digest()))?,
        "download" => network_command("network.download",
            net::uniffi_thematrix_ffi_fn_method_network_download(actor.reference()?, id(), digest(), input(&call.peer)))?,
        "cancel" | "stop_seeding" => {
            let stopping = call.action == "stop_seeding";
            let future = if stopping {
                let h = actor.reference()?;
                let active = checked("network.seeding", |s| {
                    net::uniffi_thematrix_ffi_fn_method_network_seeding(h, id(), s)
                })?;
                if active != 1 {
                    return Err("SDK did not report registered seed".into());
                }
                net::uniffi_thematrix_ffi_fn_method_network_stop_seeding(actor.reference()?, id())
            } else {
                net::uniffi_thematrix_ffi_fn_method_network_cancel(actor.reference()?, id())
            };
            // Both methods return UniFFI boolean (i8) futures.
            let value = unsafe {
                complete(
                    if stopping { "network.stop_seeding" } else { "network.cancel" },
                    future,
                    sdk::ffi_thematrix_ffi_rust_future_poll_i8,
                    sdk::ffi_thematrix_ffi_rust_future_complete_i8,
                    sdk::ffi_thematrix_ffi_rust_future_free_i8,
                )
            }?;
            return match value {
                1 => Ok(true),
                0 if !stopping => Ok(false), // completion can race cancellation
                _ => Err(format!("unexpected boolean result {value}")),
            };
        }
        "receipt" => {
            let p = actor.progress(&call.transfer)?.ok_or("no SDK receipt")?;
            if !p.complete || p.failed || p.completed != call.bytes || p.total != call.bytes {
                return Err("SDK receipt disagrees with verified payload".into());
            }
        }
        "relay" => {
            let h = actor.reference()?;
            let state: net::PeerState = decode(checked("network.peer_state", |s| {
                net::uniffi_thematrix_ffi_fn_method_network_peer_state(h, input(&call.peer), s)
            })?)?;
            if !state.connected || !state.relayed || state.blocked {
                return Err("SDK failed to observe the verified relay circuit".into());
            }
        }
        "block" | "unblock" => actor.policy(&call.peer, call.action == "block")?,
        other => return Err(format!("unknown SDK instruction {other}")),
    }
    Ok(true)
}

fn drive(scenario: impl FnOnce() -> Result<()> + Send) -> Result<()> {
    std::thread::scope(|scope| {
        let worker = scope.spawn(scenario);
        while !worker.is_finished() {
            let next: Option<api::Instruction> = decode(checked("stress_next", |s| {
                api::uniffi_thematrix_ffi_fn_func_stress_next(s)
            })?)?;
            let Some(call) = next else { continue };
            let result = if call.action == "sample" {
                // Successful samples are summarized by the core once per sweep;
                // report individual failures without flooding the overnight log.
                let started = Instant::now();
                let label = format!("peer={} sample={}", call.index, call.bytes);
                let result = service(&call).map_err(|e| format!("{label} {e}"));
                if result.is_err() {
                    report_result(&label, started, &result);
                }
                result
            } else {
                at(call.index, &call.action, || service(&call))
            };
            let reply = <Option<bool> as uniffi::Lower<UniFfiTag>>::lower(result.as_ref().ok().copied());
            checked("stress_reply", |s| api::uniffi_thematrix_ffi_fn_func_stress_reply(call.token, reply, s))?;
            result?;
        }
        worker.join().map_err(|_| "stress scenario thread panicked")?
    })
}

fn run(check: bool) -> Result<()> {
    let version = checked("engine_api_version", |s| sdk::uniffi_thematrix_ffi_fn_func_engine_api_version(s))?;
    if version != 2 {
        return Err(format!("expected SDK v2, loaded v{version}"));
    }
    let network_version = checked("network_api_version", |s| net::uniffi_thematrix_ffi_fn_func_network_api_version(s))?;
    if network_version != 1 {
        return Err(format!("expected network API v1, loaded v{network_version}"));
    }
    let version: String = decode(checked("stress_open", |s| {
        api::uniffi_thematrix_ffi_fn_func_stress_open(i8::from(check), s)
    })?)?;
    println!("[stress-core] UniFFI API 2, Network API 1, Rust core v{version}");
    let result = (|| {
        if let Ok(tag) = std::env::var("THEMATRIX_STRESS_CORE_TAG")
            && tag != format!("v{version}")
        {
            return Err(format!("expected {tag}, linked Rust core v{version}"));
        }
        macro_rules! step {
            ($function:ident) => {{
                let name = stringify!($function);
                let short_name = name.strip_prefix("uniffi_thematrix_ffi_fn_func_stress_").unwrap_or(name);
                stage(short_name, || checked(name, |status| api::$function(status)))?;
            }};
        }
        if !check {
            step!(uniffi_thematrix_ffi_fn_func_stress_directory);
        }
        step!(uniffi_thematrix_ffi_fn_func_stress_start);
        step!(uniffi_thematrix_ffi_fn_func_stress_signed_room);
        step!(uniffi_thematrix_ffi_fn_func_stress_reservations);
        step!(uniffi_thematrix_ffi_fn_func_stress_seed);
        let plan = stage("prepare_sdk", prepare)?;
        step!(uniffi_thematrix_ffi_fn_func_stress_inventory);
        stage("queue_sdk", || queue(&plan))?;
        step!(uniffi_thematrix_ffi_fn_func_stress_download);
        stage("verify_sdk_progress", || verify_progress(&plan))?;
        let middle = plan.peers.len() as u32 / 2;
        let checkpoint_index = if plan.relays.contains(&middle) { 1 } else { middle };
        let old = Network::open(checkpoint_index)?;
        println!("[stress-core] SDK checkpoint, resume, status, suspend and shutdown");
        at(checkpoint_index, "engine_checkpoint", checkpoint)?;
        at(checkpoint_index, "reject_stale_handle", || match old.snapshot() {
            Err(e) if e == "network.snapshot: SDK Stopped" => Ok(()),
            Err(e) => Err(e),
            Ok(_) => Err("suspended worker still available".into()),
        })?;
        drop(old);
        step!(uniffi_thematrix_ffi_fn_func_stress_restart);
        at(checkpoint_index, "rejoin", || {
            let state = Network::open(checkpoint_index)?.snapshot()?;
            if state.peer_id != plan.peers[checkpoint_index as usize] || state.connections == 0 {
                return Err("SDK failed to observe peer recovery".into());
            }
            Ok(())
        })?;
        at(1, "block", || Network::open(1)?.policy(&plan.peers[0], true))?;
        at(1, "unblock", || Network::open(1)?.policy(&plan.peers[0], false))?;
        if !check {
            drive(|| {
                step!(uniffi_thematrix_ffi_fn_func_stress_membership);
                step!(uniffi_thematrix_ffi_fn_func_stress_circuit);
                Ok(())
            })?;
        }
        drive(|| {
            step!(uniffi_thematrix_ffi_fn_func_stress_soak);
            Ok(())
        })?;
        step!(uniffi_thematrix_ffi_fn_func_stress_finish);
        Ok(())
    })();
    let closed = stage("close", || checked("stress_close", |s| api::uniffi_thematrix_ffi_fn_func_stress_close(s)));
    result.and(closed)
}

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [] => stage("full_soak", || run(false)),
        [flag] if flag == "--check" => stage("short_check", || run(true)),
        _ => Err("usage: stress-core [--check]".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reporting_keeps_status_and_detail_columns_aligned() {
        let pass = report_line(ReportStatus::Pass, "peer=1 operation=seed", Some(12), None, false);
        let fail = report_line(ReportStatus::Failed, "peer=255 operation=download", Some(42), Some("timeout"), false);
        let running = report_line(ReportStatus::Running, "stage=soak", None, None, false);
        assert_eq!(pass, "[stress-core] PASS    peer=1 operation=seed elapsed_ms=12");
        assert_eq!(fail, "[stress-core] FAILED  peer=255 operation=download elapsed_ms=42 error=timeout");
        assert_eq!(running, "[stress-core] RUN     stage=soak");
        assert_eq!(pass.find("peer="), fail.find("peer="));
        assert_eq!(pass.find("peer="), running.find("stage="));
    }

    #[test]
    fn reporting_colors_only_the_status_field_and_resets() {
        for (status, ansi) in [(ReportStatus::Pass, "\x1b[32m"), (ReportStatus::Failed, "\x1b[31m")] {
            let plain = report_line(status, "stage=soak", Some(1), None, false);
            let colored = report_line(status, "stage=soak", Some(1), None, true);
            assert!(!plain.contains('\x1b'));
            assert!(colored.starts_with(&format!("[stress-core] {ansi}")));
            assert!(colored.contains("\x1b[0m  stage=soak"));
            assert_eq!(colored.replace(ansi, "").replace("\x1b[0m", ""), plain);
        }
    }

    #[test]
    fn reporting_preserves_failed_operation_result() {
        let result = at(7, "download", || Err::<(), _>("timeout".to_owned()));
        assert_eq!(result.unwrap_err(), "peer=7 operation=download timeout");
        assert_eq!(stage("check", || Ok(42)), Ok(42));
        assert_eq!(stage("check", || Err::<(), _>("failed".into())), Err("failed".into()));
    }

    fn focused(case: u8) -> Result<()> {
        drive(|| checked("stress_focused", |s| api::uniffi_thematrix_ffi_fn_func_stress_focused(case, s)))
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
    fn mobile_consumer_and_checkpoint_for_every_supported_population() -> Result<()> {
        focused(9)
    }

    #[test]
    fn mobile_discovery_transitions_through_uniffi() -> Result<()> {
        focused(10)
    }

    #[test]
    fn rejects_unissued_soak_tokens() {
        assert!(checked("actor", |s| api::uniffi_thematrix_ffi_fn_func_stress_actor(0, s)).is_err());
        let reply = <Option<bool> as uniffi::Lower<UniFfiTag>>::lower(Some(true));
        assert!(checked("reply", |s| api::uniffi_thematrix_ffi_fn_func_stress_reply(0, reply, s)).is_err());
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
        let wrong = checked("network.download", |s| api::uniffi_thematrix_ffi_fn_func_stress_download(s));
        checked("close", |s| api::uniffi_thematrix_ffi_fn_func_stress_close(s))?;
        assert!(!version.is_empty());
        assert!(wrong.is_err());
        Ok(())
    }
}
