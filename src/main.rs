#![recursion_limit = "512"]

#[cfg(feature = "desktop")]
mod app;
mod config;
mod crypto;
mod download_store;
mod dht;
mod discovery;
mod matrix;
pub mod peer_manager;
mod pqc;
mod provider_store;
mod relay_directory;
mod resume_store;
mod transfer;
mod torrent;
#[cfg(feature = "tui")]
mod tui;
#[cfg(feature = "swarm-stress")]
mod stress;

use anyhow::Context;
use tracing_subscriber::EnvFilter;

#[cfg(feature = "process-test")]
const PROCESS_TEST_EVENT_PREFIX: &str = "THEMATRIX_PRODUCTION_P2P_EVENT ";

fn main() -> anyhow::Result<()> {
    #[cfg(feature = "process-test")]
    if std::env::args().any(|argument| argument == "--p2p-runtime-test-worker") {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("create production P2P test runtime");
        if let Err(error) = runtime.block_on(run_process_test_worker()) {
            eprintln!("{PROCESS_TEST_EVENT_PREFIX}{{\"type\":\"fatal\",\"error\":{}}}",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_else(|_| "\"unknown error\"".to_owned()));
            std::process::exit(1);
        }
        return Ok(());
    }

    let mut launch_tui = false;
    let mut launch_offline_service = false;
    #[cfg(feature = "swarm-stress")]
    let mut launch_swarm_stress = false;
    for argument in std::env::args().skip(1) {
        match argument.as_str() {
            "--tui" => launch_tui = true,
            "--offline-service" => launch_offline_service = true,
            "--swarm-stress" => {
                #[cfg(feature = "swarm-stress")]
                { launch_swarm_stress = true; }
                #[cfg(not(feature = "swarm-stress"))]
                anyhow::bail!("--swarm-stress is an opt-in developer workload; rebuild with --no-default-features --features swarm-stress");
            }
            "--help" | "-h" => {
                println!(
                    "TheMatrix {}\n\nUsage: thematrix [--tui | --offline-service | --swarm-stress]\n\n  (no switch)       Launch the Iced desktop application\n  --tui             Launch the Ratatui terminal chat interface\n  --offline-service Run the cached offline P2P swarm without a UI until Ctrl+C\n",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            unknown => anyhow::bail!("unknown argument {unknown:?}; use --help for usage"),
        }
    }
    if launch_tui && launch_offline_service {
        anyhow::bail!("--tui and --offline-service are mutually exclusive");
    }
    #[cfg(feature = "swarm-stress")]
    if launch_swarm_stress && (launch_tui || launch_offline_service) {
        anyhow::bail!("--swarm-stress cannot be combined with --tui or --offline-service");
    }

    // Load the documented executable-adjacent file before constructing any
    // application subsystem. From this point onward config.toml is authoritative;
    // production runtime settings are not read from environment variables.
    let runtime_config = config::AppConfig::load_or_create()
        .unwrap_or_else(|error| panic!("TheMatrix could not load config.toml: {error:#}"));
    config::install(runtime_config.clone())
        .unwrap_or_else(|error| panic!("TheMatrix configuration initialization failed: {error:#}"));

    // Matrix SDK logs some recoverable missing-resource responses at ERROR
    // before its helpers convert them into normal absence. Keep those two noisy
    // implementation details filtered by default; users can edit logging.filter.
    let log_filter = EnvFilter::try_new(&runtime_config.logging.filter)
        .expect("config.toml logging.filter was validated before startup");

    if launch_tui {
        // Keep tracing output out of the alternate-screen UI. Matrix and libp2p
        // logs go to a file so background sync/network activity cannot corrupt
        // the user's terminal chat display.
        let log_dir = dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("thematrix");
        std::fs::create_dir_all(&log_dir)
            .context("create TheMatrix log directory for terminal mode")?;
        let log_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join("thematrix-tui.log"))
            .context("open TheMatrix terminal log file")?;
        let _ = tracing_subscriber::fmt()
            .with_env_filter(log_filter)
            .with_writer(move || log_file.try_clone().expect("clone terminal log file handle"))
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(log_filter)
            .try_init();
    }

    #[cfg(feature = "swarm-stress")]
    if launch_swarm_stress {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("create Tokio runtime for local large-swarm stress")?;
        runtime.block_on(stress::run())?;
        return Ok(());
    }

    if launch_offline_service {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("create Tokio runtime for headless offline P2P service")?;
        runtime.block_on(run_offline_service())?;
        return Ok(());
    }

    if launch_tui {
        #[cfg(feature = "tui")]
        {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("create Tokio runtime for terminal interface")?;
            runtime.block_on(tui::run())?;
            return Ok(());
        }
        #[cfg(not(feature = "tui"))]
        anyhow::bail!("this build does not include the TUI; rebuild with --features tui");
    }

    #[cfg(feature = "desktop")]
    {
        iced::daemon(app::App::new, app::update, app::view)
            .subscription(app::subscription)
            .title(app::title)
            .theme(app::theme)
            .run()
            .map_err(anyhow::Error::from)?;
        Ok(())
    }
    #[cfg(not(feature = "desktop"))]
    {
        anyhow::bail!("this build has no desktop frontend; pass --tui or rebuild with --features desktop")
    }
}


/// Run only the production offline DHT worker. The persisted peer directory,
/// selected-room identity, provider snapshots, and automatic reseeding survive
/// process restarts; SIGINT performs a graceful worker shutdown.
async fn run_offline_service() -> anyhow::Result<()> {
    let data_dir = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("thematrix");
    let relay_enabled = config::current().relay.offline_server_enabled;
    let handle = dht::start_offline(
        config::current().network.listen_port,
        data_dir,
        relay_enabled,
    )
    .await
    .context("start cached offline P2P service")?;

    eprintln!(
        "TheMatrix offline P2P service running. Peer ID: {}. Cached room: {}. Relay server: {}. Press Ctrl+C to stop.",
        handle.local_peer_id(),
        handle.active_room_id().as_deref().unwrap_or("(no cached room)"),
        if relay_enabled { "enabled" } else { "disabled" },
    );
    tokio::signal::ctrl_c()
        .await
        .context("wait for Ctrl+C while offline P2P service is running")?;
    handle.shutdown()
        .await
        .context("gracefully stop offline P2P service")?;
    Ok(())
}

#[cfg(feature = "process-test")]
#[derive(serde::Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum ProcessTestCommand {
    Seed {
        offer: transfer::FileOffer,
        plaintext_path: String,
    },
    Bootstrap { address: String },
    Download { offer: transfer::FileOffer },
    Snapshot,
    NetworkSnapshot,
    Shutdown,
}

#[cfg(feature = "process-test")]
fn emit_process_test_event(event: serde_json::Value) {
    println!("{PROCESS_TEST_EVENT_PREFIX}{event}");
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
}

#[cfg(feature = "process-test")]
fn transfer_phase_name(phase: transfer::TransferPhase) -> &'static str {
    match phase {
        transfer::TransferPhase::Preparing => "preparing",
        transfer::TransferPhase::Discovering => "discovering",
        transfer::TransferPhase::DiscoveryFailed => "discovery_failed",
        transfer::TransferPhase::Transferring => "transferring",
        transfer::TransferPhase::Available => "available",
        transfer::TransferPhase::Unavailable => "unavailable",
        transfer::TransferPhase::FallbackPending => "fallback_pending",
        transfer::TransferPhase::Offered => "offered",
        transfer::TransferPhase::Complete => "complete",
        transfer::TransferPhase::Failed => "failed",
        transfer::TransferPhase::Cancelled => "cancelled",
    }
}

#[cfg(feature = "process-test")]
async fn run_process_test_worker() -> anyhow::Result<()> {
    use anyhow::{Context, bail};
    use tokio::io::{AsyncBufReadExt, BufReader};

    let data_dir = std::path::PathBuf::from(
        std::env::var("THEMATRIX_PROCESS_TEST_DATA_DIR")
            .context("THEMATRIX_PROCESS_TEST_DATA_DIR is required")?,
    );
    let downloads_dir = std::path::PathBuf::from(
        std::env::var("THEMATRIX_PROCESS_TEST_DOWNLOADS_DIR")
            .context("THEMATRIX_PROCESS_TEST_DOWNLOADS_DIR is required")?,
    );
    let listen_port = std::env::var("THEMATRIX_PROCESS_TEST_LISTEN_PORT")?
        .parse::<u16>().context("invalid process-test listen port")?;
    let handle = dht::start_offline_with_downloads_dir(
        listen_port,
        data_dir.clone(),
        downloads_dir,
        false,
    ).await.context("start the production offline DHT worker")?;
    let peer_id = handle.local_peer_id().to_owned();
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if let Ok(stream) = tokio::net::TcpStream::connect(("127.0.0.1", listen_port)).await {
                drop(stream);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }).await.context("production DHT TCP listener did not become ready")?;
    emit_process_test_event(serde_json::json!({
        "type": "ready",
        "peer_id": peer_id,
        "tcp_address": format!("/ip4/127.0.0.1/tcp/{listen_port}/p2p/{peer_id}")
    }));
    let mut emitted_seed_ids = std::collections::HashSet::new();
    for file in handle.seeded_files() {
        emitted_seed_ids.insert(file.transfer_id.clone());
        emit_process_test_event(serde_json::json!({
            "type": "seeded",
            "transfer_id": file.transfer_id,
            "filename": file.filename,
            "total_bytes": file.total_bytes
        }));
    }

    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut updates = handle.subscribe_transfer_updates();
    let mut errors = handle.subscribe_errors();
    let mut seed_refresh = tokio::time::interval(std::time::Duration::from_millis(200));
    loop {
        tokio::select! {
            _ = seed_refresh.tick() => {
                for file in handle.seeded_files() {
                    if emitted_seed_ids.insert(file.transfer_id.clone()) {
                        emit_process_test_event(serde_json::json!({
                            "type":"seeded",
                            "transfer_id":file.transfer_id,
                            "filename":file.filename,
                            "total_bytes":file.total_bytes
                        }));
                    }
                }
            }
            line = lines.next_line() => {
                let Some(line) = line? else { break; };
                if line.trim().is_empty() { continue; }
                let command: ProcessTestCommand = serde_json::from_str(&line)
                    .context("parse process-test command")?;
                match command {
                    ProcessTestCommand::Seed { offer, plaintext_path } => {
                        let snapshot = transfer::create_downloaded_provider_snapshot(
                            &data_dir,
                            &offer,
                            std::path::Path::new(&plaintext_path),
                        ).await.context("create production encrypted provider snapshot")?;
                        handle.advertise_file(offer.clone(), snapshot).await
                            .context("register production provider snapshot")?;
                        emit_process_test_event(serde_json::json!({
                            "type":"seed_registered",
                            "transfer_id":offer.transfer_id,
                            "filename":offer.filename
                        }));
                    }
                    ProcessTestCommand::Bootstrap { address } => {
                        handle.add_bootstrap_address(address.clone()).await
                            .context("add production DHT bootstrap address")?;
                        emit_process_test_event(serde_json::json!({
                            "type":"bootstrap_added",
                            "address":address
                        }));
                    }
                    ProcessTestCommand::Download { offer } => {
                        handle.download_offer(offer.clone()).await
                            .context("request production P2P download")?;
                        emit_process_test_event(serde_json::json!({
                            "type":"download_requested",
                            "transfer_id":offer.transfer_id
                        }));
                    }
                    ProcessTestCommand::NetworkSnapshot => {
                        let mut connected = handle.connected_peer_ids().into_iter().collect::<Vec<_>>();
                        connected.sort();
                        emit_process_test_event(serde_json::json!({
                            "type": "network_snapshot",
                            "local_peer_id": handle.local_peer_id(),
                            "connected_peer_count": connected.len(),
                            "connected_peer_ids": connected,
                            "seeded_file_count": handle.seeded_files().len(),
                            "room_seeded_file_count": handle.room_seed_inventory().len(),
                            "relay_directory_record_count": handle.relay_directory_records().len(),
                        }));
                    }
                    ProcessTestCommand::Snapshot => {
                        for file in handle.seeded_files() {
                            emit_process_test_event(serde_json::json!({
                                "type":"seeded",
                                "transfer_id":file.transfer_id,
                                "filename":file.filename,
                                "total_bytes":file.total_bytes
                            }));
                        }
                    }
                    ProcessTestCommand::Shutdown => {
                        handle.shutdown().await.context("stop production DHT worker")?;
                        return Ok(());
                    }
                }
            }
            update = updates.recv() => {
                match update {
                    Ok(progress) => emit_process_test_event(serde_json::json!({
                        "type":"transfer",
                        "transfer_id":progress.transfer_id,
                        "filename":progress.filename,
                        "phase":transfer_phase_name(progress.phase),
                        "completed_bytes":progress.completed_bytes,
                        "total_bytes":progress.total_bytes,
                        "sha256":progress.sha256
                    })),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        for (_, progress) in handle.transfer_status_snapshot() {
                            emit_process_test_event(serde_json::json!({
                                "type":"transfer",
                                "transfer_id":progress.transfer_id,
                                "filename":progress.filename,
                                "phase":transfer_phase_name(progress.phase),
                                "completed_bytes":progress.completed_bytes,
                                "total_bytes":progress.total_bytes,
                                "sha256":progress.sha256
                            }));
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        bail!("production transfer update stream closed unexpectedly");
                    }
                }
            }
            changed = errors.changed() => {
                if changed.is_ok()
                    && let Some(error) = errors.borrow().clone()
                {
                    bail!("production DHT worker stopped: {error}");
                }
            }
        }
    }
    let _ = handle.shutdown().await;
    Ok(())
}
