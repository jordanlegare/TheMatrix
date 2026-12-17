//! Persistent room-event forwarding from each role's authenticated HTTP API to
//! its private session directory. Messages are bounded and never replayed
//! silently: overflow and reconnects require a timeline reconciliation.
use super::Handle;
use anyhow::{Context, Result, bail, ensure};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) const REQUEST: &[u8] = b"AI_CORE_ROOM_EVENTS/1\n";
const MAX_FRAME_BYTES: usize = 64 * 1024;
const MAX_PENDING_EVENTS: usize = 8;
const CLIENT_POLL: Duration = Duration::from_millis(40);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct SseFrame {
    event: String,
    data: String,
}

fn boundary(bytes: &[u8]) -> Option<(usize, usize)> {
    bytes
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|index| (index, 2))
        .or_else(|| {
            bytes
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .map(|index| (index, 4))
        })
}

fn parse_frame(bytes: &[u8]) -> SseFrame {
    let mut frame = SseFrame::default();
    let text = String::from_utf8_lossy(bytes);
    let mut data = Vec::new();
    for line in text
        .lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
    {
        if let Some(value) = line.strip_prefix("event:") {
            frame.event = value.trim_start().to_owned();
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    frame.data = data.join("\n");
    frame
}

fn event_path(dir: &Path, sequence: u64) -> PathBuf {
    dir.join(format!("event-{sequence:08}.json"))
}

fn write_json_atomic(path: &Path, value: &Value) -> Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, serde_json::to_vec(value)?)?;
    fs::rename(temporary, path)?;
    Ok(())
}

fn pending_count(dir: &Path) -> Result<usize> {
    Ok(fs::read_dir(dir)?
        .filter_map(std::result::Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("event-") && name.ends_with(".json"))
        })
        .count())
}

fn write_resync(dir: &Path, reason: &str) -> Result<()> {
    write_json_atomic(
        &dir.join("resync.json"),
        &json!({"type":"resync","reason":reason}),
    )
}

fn write_closed(dir: &Path, reason: &str) -> Result<()> {
    if dir.exists() {
        write_json_atomic(
            &dir.join("closed.json"),
            &json!({"type":"stream_closed","reason":reason}),
        )?;
    }
    Ok(())
}

fn client_is_alive(dir: &Path) -> bool {
    fs::metadata(dir.join("heartbeat"))
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|elapsed| elapsed <= HEARTBEAT_TIMEOUT)
}

async fn forward_inner(
    dir: &Path,
    role: &str,
    handle: &Handle,
    coordinator: &super::workflow::Coordinator,
) -> Result<()> {
    let Handle::Http { port, token } = handle else {
        bail!("room event stream requires the role's HTTP host")
    };
    let mut body = tokio::time::timeout(
        Duration::from_secs(10),
        crate::mcp::room_events(token, *port),
    )
    .await
    .context("room event stream connection timed out")??;
    coordinator.stream_connected(role).await?;
    write_json_atomic(&dir.join("ready.json"), &json!({"type":"stream_connected"}))?;
    let mut buffered = Vec::new();
    let mut sequence = 0_u64;
    loop {
        if !dir.exists() || !client_is_alive(dir) {
            return Ok(());
        }
        let next = tokio::select! {
            frame = body.frame() => frame,
            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                if !client_is_alive(dir) { return Ok(()); }
                continue
            },
        };
        let Some(frame) = next else {
            write_closed(dir, "server_closed_stream")?;
            return Ok(());
        };
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                write_closed(dir, &format!("stream_read_error: {error}"))?;
                return Ok(());
            }
        };
        let Some(chunk) = frame.data_ref() else {
            continue;
        };
        if buffered.len().saturating_add(chunk.len()) > MAX_FRAME_BYTES {
            write_resync(dir, "event_frame_exceeded_limit")?;
            return Ok(());
        }
        buffered.extend_from_slice(chunk);
        while let Some((end, delimiter_len)) = boundary(&buffered) {
            let bytes = buffered[..end].to_vec();
            buffered.drain(..end + delimiter_len);
            let sse = parse_frame(&bytes);
            match sse.event.as_str() {
                "matrix_message" => {
                    if pending_count(dir)? >= MAX_PENDING_EVENTS {
                        write_resync(dir, "role_consumer_lagged")?;
                        return Ok(());
                    }
                    let data: Value = serde_json::from_str(&sse.data)
                        .context("invalid matrix_message event payload")?;
                    ensure!(
                        data["event_id"].is_string()
                            && data["sender"].is_string()
                            && data["body"].is_string()
                            && data["file"].is_boolean(),
                        "incomplete matrix_message event payload"
                    );
                    let value = json!({
                        "type":"matrix_message",
                        "event_id":data["event_id"],
                        "sender":data["sender"],
                        "body":data["body"],
                        "file":data["file"],
                    });
                    let path = event_path(dir, sequence);
                    write_json_atomic(&path, &value)?;
                    coordinator
                        .observe_event(role, data["event_id"].as_str().unwrap_or_default())
                        .await?;
                    sequence = sequence.saturating_add(1);
                }
                "resync" => {
                    let detail: Value = serde_json::from_str(&sse.data).unwrap_or(Value::Null);
                    let reason = detail["reason"].as_str().unwrap_or("server_resync");
                    write_resync(dir, reason)?;
                    return Ok(());
                }
                _ => {}
            }
        }
    }
}

/// Pull events from the authenticated HTTP stream and spool a bounded queue
/// for the role-scoped CLI consumer.
pub(super) async fn forward(
    dir: &Path,
    handle: &Handle,
    coordinator: &super::workflow::Coordinator,
    role: &str,
) -> Result<()> {
    let result = forward_inner(dir, role, handle, coordinator).await;
    let _ = coordinator.stream_disconnected(role).await;
    if let Err(error) = result {
        write_closed(dir, &error.to_string())?;
        return Err(error);
    }
    Ok(())
}

fn print_json(value: &Value) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, value)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

fn jitter_ms() -> u64 {
    let mut bytes = [0_u8; 2];
    if getrandom::fill(&mut bytes).is_ok() {
        u64::from(u16::from_le_bytes(bytes)) % 251
    } else {
        0
    }
}

/// Persistently consume the role's SSE bridge, reconciling the timeline before
/// reconnecting so a stream gap is visible rather than silently skipped.
async fn consume_loop(role_dir: &Path) -> Result<()> {
    let handle = Handle::Queue(role_dir.to_owned());
    let mut backoff_ms = 250_u64;
    loop {
        if !role_dir.exists() {
            return Ok(());
        }
        let job = tempfile::Builder::new()
            .prefix("rpc-")
            .tempdir_in(role_dir)?;
        let request = job.path().join("request");
        fs::write(job.path().join("heartbeat"), b"alive")?;
        fs::write(request.with_extension("tmp"), REQUEST)?;
        fs::rename(request.with_extension("tmp"), &request)?;
        let mut sequence = 0_u64;
        let mut reported_ready = false;
        let mut last_heartbeat = std::time::Instant::now();
        loop {
            if !role_dir.exists() {
                return Ok(());
            }
            let path = job.path();
            if last_heartbeat.elapsed() >= HEARTBEAT_INTERVAL {
                fs::write(path.join("heartbeat"), b"alive")?;
                last_heartbeat = std::time::Instant::now();
            }
            if !reported_ready {
                if let Ok(ready) = fs::read(path.join("ready.json")) {
                    let ready: Value = serde_json::from_slice(&ready)?;
                    print_json(&ready)?;
                    reported_ready = true;
                }
            }
            if let Ok(reason) = fs::read(path.join("resync.json")) {
                let reason: Value = serde_json::from_slice(&reason).unwrap_or(Value::Null);
                let snapshot = handle.call("matrix.refresh_timeline", json!({})).await;
                let message = match snapshot {
                    Ok(snapshot) => {
                        if let Err(error) =
                            super::workflow::record_timeline_events(&handle, &snapshot).await
                        {
                            print_json(
                                &json!({"type":"workflow_reconciliation_failed","error":error.to_string()}),
                            )?;
                        }
                        json!({"type":"timeline_resync","reason":reason["reason"],"snapshot":snapshot})
                    }
                    Err(error) => {
                        json!({"type":"timeline_resync_failed","reason":reason["reason"],"error":error.to_string()})
                    }
                };
                print_json(&message)?;
                break;
            }
            let event = event_path(path, sequence);
            match fs::read(&event) {
                Ok(bytes) => {
                    let value: Value = serde_json::from_slice(&bytes)?;
                    fs::remove_file(&event)?;
                    print_json(&value)?;
                    sequence = sequence.saturating_add(1);
                    backoff_ms = 250;
                    continue;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            if let Ok(closed) = fs::read(path.join("closed.json")) {
                let closed: Value = serde_json::from_slice(&closed).unwrap_or(Value::Null);
                let snapshot = handle.call("matrix.refresh_timeline", json!({})).await;
                let message = match snapshot {
                    Ok(snapshot) => {
                        if let Err(error) =
                            super::workflow::record_timeline_events(&handle, &snapshot).await
                        {
                            print_json(
                                &json!({"type":"workflow_reconciliation_failed","error":error.to_string()}),
                            )?;
                        }
                        json!({"type":"stream_reconnecting","reason":closed["reason"],"snapshot":snapshot})
                    }
                    Err(error) => {
                        json!({"type":"stream_reconnecting","reason":closed["reason"],"snapshot_error":error.to_string()})
                    }
                };
                print_json(&message)?;
                break;
            }
            if path.join("failed").exists() {
                print_json(
                    &json!({"type":"stream_reconnecting","reason":"role_stream_bridge_failed"}),
                )?;
                break;
            }
            tokio::time::sleep(CLIENT_POLL).await;
        }
        drop(job);
        let delay = backoff_ms.saturating_add(jitter_ms());
        tokio::time::sleep(Duration::from_millis(delay)).await;
        backoff_ms = (backoff_ms.saturating_mul(2)).min(8_000);
    }
}

async fn stop_signal() {
    #[cfg(unix)]
    {
        let Ok(mut terminate) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub(super) async fn consume(role_dir: &Path) -> Result<()> {
    tokio::select! {
        result = consume_loop(role_dir) => result,
        _ = stop_signal() => Ok(()),
    }
}
