use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

static APP_CONFIG: OnceLock<AppConfig> = OnceLock::new();
static RELAY_ONLY_MODE: AtomicBool = AtomicBool::new(false);

/// Complete, immutable runtime configuration loaded before the UI starts.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub logging: LoggingConfig,
    pub network: NetworkConfig,
    pub relay: RelayConfig,
    pub matrix: MatrixConfig,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MatrixConfig {
    /// Automatically join invitations addressed to this account.
    pub auto_join_invites: bool,
}


#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoggingConfig {
    /// Tracing filter syntax. Examples: "info", "debug", or
    /// "info,matrix_sdk=debug,thematrix=trace".
    pub filter: String,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            filter: "info,matrix_sdk::http_client=off,matrix_sdk::latest_events::room_latest_events=off".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkConfig {
    /// TCP and UDP listener port. Both transports use the same port.
    pub listen_port: u16,
    /// Enable best-effort IPv6 TCP and QUIC listeners in addition to required IPv4 listeners.
    pub enable_ipv6: bool,
    /// Maximum number of idle room-peer connections retained in the working set (1..=4096).
    pub max_idle_room_peer_connections: usize,
    /// Maximum number of active or starting P2P downloads (1..=4096).
    pub max_active_p2p_downloads: usize,
    /// Maximum number of P2P downloads waiting in the local queue (1..=1,000,000).
    pub max_queued_p2p_downloads: usize,
    /// Concurrent live-room inventory probes (1..=256).
    pub max_concurrent_room_inventory_probes: usize,
    /// Maximum local Kademlia provider keys retained in MemoryStore (1..=100000).
    pub max_kademlia_provided_keys: usize,
    /// Maximum peers considered for reconnect attempts on each retry tick (1..=1024).
    pub max_reconnect_peers_per_tick: usize,
    /// Maximum in-flight relay-directory page requests per worker (1..=256).
    pub max_pending_relay_directory_requests: usize,
    /// Minimum seconds between complete room seed-inventory sweeps (5..=3600).
    pub seed_inventory_refresh_interval_secs: u64,
    /// Minimum seconds between relay-directory synchronization sweeps (15..=3600).
    pub relay_directory_sync_interval_secs: u64,
    /// Seconds to coalesce non-critical peer-cache changes before writing the snapshot (1..=60).
    pub peer_directory_save_interval_secs: u64,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            listen_port: 4001,
            enable_ipv6: true,
            max_idle_room_peer_connections: 32,
            max_active_p2p_downloads: 4,
            max_queued_p2p_downloads: 256,
            max_concurrent_room_inventory_probes: 16,
            max_kademlia_provided_keys: 16_384,
            max_reconnect_peers_per_tick: 32,
            max_pending_relay_directory_requests: 32,
            seed_inventory_refresh_interval_secs: 15,
            relay_directory_sync_interval_secs: 60,
            peer_directory_save_interval_secs: 2,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RelayConfig {
    /// Enable this installation's Circuit Relay v2 server for Matrix-connected P2P.
    /// Relay-client behavior remains enabled for ordinary clients when this is false.
    pub server_enabled: bool,
    /// Restrict outbound room-peer routing to signed Circuit Relay v2 routes.
    /// Direct connections remain preferred when false; relay-server transports
    /// remain direct because clients must reach a relay to reserve and use circuits.
    pub only_mode: bool,
    /// Pre-arm Circuit Relay v2 capacity so a running Matrix P2P worker can
    /// switch offline without rebuilding its Swarm or dropping peer connections.
    /// Runtime admission remains disabled during Matrix sessions unless
    /// server_enabled is true, and becomes active after the offline transition.
    /// Offline membership uses the last verified selected-room cache beyond the
    /// signed lease expiry; local blocks still take precedence.
    pub offline_server_enabled: bool,
    /// Require cached selected-room trust or explicit local bootstrap trust when
    /// restoring the offline relay's initial allow-list. This is not an open-relay
    /// switch: core overlay authorization and local block decisions remain enforced
    /// in both modes. Matrix-attached nodes always reconcile their current room.
    pub require_room_members: bool,
    /// Maximum simultaneous reservations on this relay. Zero disables reservations.
    pub max_reservations: usize,
    /// Maximum active reservations held by one remote Peer ID. Must be at least 1
    /// when max_reservations is nonzero; set max_reservations = 0 to disable all.
    pub max_reservations_per_peer: usize,
    /// Maximum simultaneous relay circuits. Zero disables circuits.
    pub max_circuits: usize,
    /// Maximum circuits sourced by one remote Peer ID. Zero disables circuits.
    pub max_circuits_per_peer: usize,
    /// Maximum lifetime of a circuit in seconds (minimum 1).
    pub max_circuit_seconds: u64,
    /// Maximum bytes relayed per circuit. Zero means unlimited bytes per circuit.
    pub max_circuit_bytes: u64,
    /// Maximum new reservations per remote Peer ID in each 60-second window (minimum 1).
    pub reservations_per_minute: u32,
    /// Maximum upstream Circuit Relay v2 reservations maintained by this client.
    /// Zero disables relay-client reservations; maximum 16.
    pub max_client_reservations: usize,
    /// Maximum accepted upstream relays included in this peer's signed Matrix
    /// discovery announcement. These are ordered primary-first; maximum 16.
    pub max_announced_relays: usize,
    /// Maximum new circuits sourced per remote Peer ID in each 60-second window (minimum 1).
    pub circuits_per_minute: u32,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            server_enabled: false,
            only_mode: false,
            offline_server_enabled: true,
            require_room_members: true,
            max_reservations: 128,
            max_reservations_per_peer: 1,
            max_circuits: 32,
            max_circuits_per_peer: 4,
            max_circuit_seconds: 3600,
            max_circuit_bytes: 64 * 1024 * 1024 * 1024,
            reservations_per_minute: 30,
            max_client_reservations: 4,
            max_announced_relays: 3,
            circuits_per_minute: 30,
        }
    }
}

/// Keep this human-maintained template in sync with the defaults above. Unlike a
/// serializer-generated file, it preserves the operational documentation comments.
const DEFAULT_CONFIG_TOML: &str = r#"# TheMatrix runtime configuration
#
# This file is generated beside the TheMatrix executable the first time it runs.
# It is the authoritative source for runtime settings; environment variables such
# as THEMATRIX_LISTEN_PORT and RUST_LOG are no longer read by the desktop app.
#
# Edit startup values in this file and restart TheMatrix for changes to take effect.
# relay.only_mode can also be changed live from the Iced Network panel; that
# control persists the selected value back into this file immediately.
# Values omitted from an older config file use the defaults documented below.
# Unknown keys, invalid TOML, invalid values, and invalid logging filters are
# reported at startup; the program does not silently overwrite a broken config.
#
# The config is read from: <directory containing the TheMatrix executable>/config.toml
# Ensure that directory is writable on first launch so this file can be created.

[logging]
# Tracing filter. Common choices: "error", "warn", "info", "debug", "trace".
# You can also target individual crates/modules, for example:
# "info,thematrix=debug,matrix_sdk=warn,libp2p=debug"
# The default hides two noisy Matrix SDK diagnostic targets while keeping
# application-level errors and other informational messages visible.
filter = "info,matrix_sdk::http_client=off,matrix_sdk::latest_events::room_latest_events=off"

[network]
# TCP and UDP listener port. IPv4 TCP and QUIC bind to this port; IPv6 uses
# the same port when enable_ipv6 is true. Valid range: 1..=65535.
listen_port = 4001

# Add best-effort IPv6 TCP and QUIC listeners. IPv4 listeners remain required.
# IPv6 bind failures are non-fatal. Set false to disable IPv6 listeners.
enable_ipv6 = true

# Maximum idle room-peer connections retained in the bounded connection working
# set. Other authorized peers can still be dialed on demand for a transfer.
# Higher values use more sockets and memory. Valid range: 1..=4096.
max_idle_room_peer_connections = 32

# Maximum active or starting P2P downloads. Increasing this raises concurrent
# network, CPU, disk-I/O, and memory demand. Valid range: 1..=4096.
max_active_p2p_downloads = 4

# Maximum P2P downloads waiting for an active slot. This is a per-client queue,
# not a room-wide limit. Valid range: 1..=1000000.
max_queued_p2p_downloads = 256

# Concurrent live seed-inventory probes. More probes shorten large-room
# refresh time but use more connections and request-response streams.
# Valid range: 1..=256.
max_concurrent_room_inventory_probes = 16

# Maximum locally published Kademlia content keys held in memory. The encrypted
# provider catalogue remains durable on disk; this is an explicit in-memory cap.
# Valid range: 1..=100000.
max_kademlia_provided_keys = 16384

# Maximum room peers considered for reconnect attempts on each 5-second retry tick.
# Higher values accelerate recovery in large rooms but can create dial bursts.
# Valid range: 1..=1024.
max_reconnect_peers_per_tick = 32

# Maximum in-flight relay-directory page requests per client.
# Higher values speed up relay metadata synchronization but use more streams.
# Valid range: 1..=256.
max_pending_relay_directory_requests = 32

# Minimum seconds between complete room seed-inventory refresh sweeps.
# Lower values make newly seeded files appear sooner, at additional network cost.
# Valid range: 5..=3600.
seed_inventory_refresh_interval_secs = 15

# Minimum seconds between relay-directory synchronization sweeps.
# Valid range: 15..=3600.
relay_directory_sync_interval_secs = 60

# Coalesce non-critical peer-cache updates for this many seconds before persisting
# the full snapshot. Room changes and trust/block decisions are still saved immediately.
# Valid range: 1..=60.
peer_directory_save_interval_secs = 2

[relay]
# Enable this device as a Circuit Relay v2 server for Matrix-connected P2P sessions.
# Disabled by default; offline startup has its own default-on setting below.
# Relay-client behavior remains available while this is false, so this device
# can still reserve and use another peer's relay.
server_enabled = false

# Force room-peer connections through signed Circuit Relay v2 routes only.
# false (default) keeps direct TCP/QUIC first and tries known relay circuits if
# a direct dial fails. true restricts room-peer routes to circuits; this device
# still uses direct transport to connect to upstream relay servers for reservations.
# The Iced Network panel can change this live and saves the value here.
only_mode = false

# Pre-arm bounded Circuit Relay v2 capacity for a Matrix -> offline transition.
# Defaults to true so an already running P2P worker can become an offline relay
# without rebuilding the Swarm or dropping established direct/relay connections.
# This does NOT enable relay serving during an attached Matrix session by itself;
# server_enabled controls whether it serves in Matrix mode. After switching offline,
# the runtime admission gate enables this pre-armed relay behaviour.
# Offline authorization reuses the last verified selected-room membership even
# after its signed lease expires. Local blocks always override the offline cache.
# Matrix departures/withdrawals are reconciled the next time Matrix reconnects.
offline_server_enabled = true

# Require cached selected-room trust or explicit local bootstrap trust when
# restoring the offline relay's initial admission set. This is not an open-relay
# switch: overlay authorization and local block decisions remain enforced in
# both modes. Matrix-attached nodes always reconcile their current room.
require_room_members = true

# Maximum simultaneous reservations on this relay node. Zero disables relay
# reservations; default 128 (the libp2p relay behaviour default).
max_reservations = 128

# Maximum active reservations held by one remote Peer ID; default 1.
# Must be at least 1 when max_reservations is nonzero. Set max_reservations = 0
# to disable all reservation serving.
max_reservations_per_peer = 1

# Maximum simultaneous relay circuits on this node. Zero disables circuits;
# default 32, aligned with the default idle room-peer working-set size.
max_circuits = 32

# Maximum simultaneous circuits sourced by one remote Peer ID. Zero disables
# circuits for that peer; default 4.
max_circuits_per_peer = 4

# Maximum circuit lifetime in seconds. Minimum 1; default 3600 (one hour).
max_circuit_seconds = 3600

# Maximum bytes forwarded over each individual circuit. Zero means unlimited
# bytes for each circuit; it is not a global bandwidth or aggregate-byte limit.
# Default 68719476736 bytes (64 GiB) per circuit.
max_circuit_bytes = 68719476736

# Additional per-remote-Peer-ID reservation rate guard in a rolling 60-second
# window. libp2p also applies its built-in peer and IP rate limits; this default
# does not impose a tighter cap than the library's built-in 30-per-2-minute peer
# limiter. Minimum 1; default 30 reservations per minute.
reservations_per_minute = 30

# Maximum upstream Circuit Relay v2 reservations maintained by this client.
# Each reservation is held through a different authorized room peer. Higher
# values improve failover and route diversity but consume remote relay capacity.
# Valid range: 0..=16; default 4. Zero disables upstream relay reservations.
max_client_reservations = 4

# Maximum accepted upstream relays published in this peer's signed Matrix
# discovery announcement. Routes are ordered best-first and include the primary
# plus standbys. Valid range: 0..=16 and no greater than max_client_reservations.
# Default 3. Zero keeps reservations local and does not advertise relay routes.
max_announced_relays = 3

# Additional per-remote-Peer-ID circuit sourcing rate guard in a rolling
# 60-second window. libp2p also applies its built-in peer and IP rate limits.
# Minimum 1; default 30 circuit requests per minute.
circuits_per_minute = 30

[matrix]
# Automatically accept Matrix invitations addressed to this account.
# false leaves invitations pending for deliberate room selection (default).
# true restores the prior automatic-join behavior.
auto_join_invites = false
"#;

impl AppConfig {
    /// Load config.toml beside the executable, creating a documented default file
    /// on first boot. An existing file is never replaced automatically.
    pub fn load_or_create() -> Result<Self> {
        let path = config_path()?;
        if !path.exists() {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    if let Err(error) = file
                        .write_all(DEFAULT_CONFIG_TOML.as_bytes())
                        .and_then(|()| file.sync_all())
                    {
                        let _ = fs::remove_file(&path);
                        return Err(error).with_context(|| {
                            format!("could not write first-run configuration at {}", path.display())
                        });
                    }
                    info_config_created(&path);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("could not create first-run configuration at {}", path.display())
                    });
                }
            }
        }

        let source = fs::read_to_string(&path)
            .with_context(|| format!("could not read configuration at {}", path.display()))?;
        let config: Self = toml::from_str(&source)
            .with_context(|| format!("configuration at {} is not valid TOML", path.display()))?;
        config.validate()
            .with_context(|| format!("configuration at {} contains invalid values", path.display()))?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        if !(1..=256).contains(&self.network.max_concurrent_room_inventory_probes) {
            bail!("network.max_concurrent_room_inventory_probes must be between 1 and 256");
        }
        if !(1..=100_000).contains(&self.network.max_kademlia_provided_keys) {
            bail!("network.max_kademlia_provided_keys must be between 1 and 100000");
        }
        if !(1..=1024).contains(&self.network.max_reconnect_peers_per_tick) {
            bail!("network.max_reconnect_peers_per_tick must be between 1 and 1024");
        }
        if !(1..=256).contains(&self.network.max_pending_relay_directory_requests) {
            bail!("network.max_pending_relay_directory_requests must be between 1 and 256");
        }
        if !(5..=3600).contains(&self.network.seed_inventory_refresh_interval_secs) {
            bail!("network.seed_inventory_refresh_interval_secs must be between 5 and 3600");
        }
        if !(15..=3600).contains(&self.network.relay_directory_sync_interval_secs) {
            bail!("network.relay_directory_sync_interval_secs must be between 15 and 3600");
        }
        if !(1..=60).contains(&self.network.peer_directory_save_interval_secs) {
            bail!("network.peer_directory_save_interval_secs must be between 1 and 60");
        }
        if self.network.listen_port == 0 {
            bail!("network.listen_port must be between 1 and 65535");
        }
        if !(1..=4096).contains(&self.network.max_idle_room_peer_connections) {
            bail!("network.max_idle_room_peer_connections must be between 1 and 4096");
        }
        if !(1..=4096).contains(&self.network.max_active_p2p_downloads) {
            bail!("network.max_active_p2p_downloads must be between 1 and 4096");
        }
        if !(1..=1_000_000).contains(&self.network.max_queued_p2p_downloads) {
            bail!("network.max_queued_p2p_downloads must be between 1 and 1000000");
        }
        if self.relay.max_reservations > 0 && self.relay.max_reservations_per_peer == 0 {
            bail!("relay.max_reservations_per_peer must be at least 1 when relay.max_reservations is nonzero; set relay.max_reservations = 0 to disable reservations");
        }
        if self.relay.max_circuit_seconds == 0 {
            bail!("relay.max_circuit_seconds must be at least 1");
        }
        if self.relay.reservations_per_minute == 0 {
            bail!("relay.reservations_per_minute must be at least 1");
        }
        if self.relay.circuits_per_minute == 0 {
            bail!("relay.circuits_per_minute must be at least 1");
        }
        if self.relay.max_client_reservations > 16 {
            bail!("relay.max_client_reservations must be between 0 and 16");
        }
        if self.relay.max_announced_relays > 16 {
            bail!("relay.max_announced_relays must be between 0 and 16");
        }
        if self.relay.max_announced_relays > self.relay.max_client_reservations {
            bail!("relay.max_announced_relays cannot exceed relay.max_client_reservations");
        }
        if self.logging.filter.trim().is_empty() {
            bail!("logging.filter must not be empty");
        }
        tracing_subscriber::EnvFilter::try_new(&self.logging.filter)
            .context("logging.filter is not a valid tracing EnvFilter")?;
        Ok(())
    }
}

fn info_config_created(path: &std::path::Path) {
    eprintln!("TheMatrix created its first-run configuration at {}", path.display());
}

/// Resolve the configuration next to the actual executable, not the current
/// working directory, so desktop shortcuts and terminal launches behave equally.
pub fn config_path() -> Result<PathBuf> {
    let executable = std::env::current_exe().context("could not resolve TheMatrix executable path")?;
    let directory = executable.parent()
        .context("TheMatrix executable path has no parent directory")?;
    Ok(directory.join("config.toml"))
}

/// Install the startup-loaded configuration. This is intentionally write-once:
/// all runtime subsystems observe the same immutable configuration snapshot.
pub fn install(config: AppConfig) -> Result<()> {
    let relay_only_mode = config.relay.only_mode;
    APP_CONFIG.set(config)
        .map_err(|_| anyhow::anyhow!("TheMatrix runtime configuration was already initialized"))?;
    RELAY_ONLY_MODE.store(relay_only_mode, Ordering::Release);
    Ok(())
}

/// Current live relay-only routing policy. The Iced Network panel can change
/// this atomic switch without restarting the libp2p worker.
pub fn relay_only_mode_enabled() -> bool {
    RELAY_ONLY_MODE.load(Ordering::Acquire)
}

/// Persist the live relay-only selection beside the executable and then publish
/// it to the networking worker. A failed write leaves the previous policy active.
pub fn set_relay_only_mode(enabled: bool) -> Result<()> {
    let path = config_path()?;
    let source = fs::read_to_string(&path)
        .with_context(|| format!("could not read configuration at {}", path.display()))?;
    let updated = upsert_relay_only_mode(&source, enabled);
    let mut file = OpenOptions::new().write(true).truncate(true).open(&path)
        .with_context(|| format!("could not open configuration at {} for updating", path.display()))?;
    file.write_all(updated.as_bytes())
        .and_then(|()| file.sync_all())
        .with_context(|| format!("could not persist relay.only_mode in {}", path.display()))?;
    RELAY_ONLY_MODE.store(enabled, Ordering::Release);
    Ok(())
}

fn upsert_relay_only_mode(source: &str, enabled: bool) -> String {
    let mut lines = source.lines().map(str::to_owned).collect::<Vec<_>>();
    let value = format!("only_mode = {enabled}");
    if let Some(section_start) = lines.iter().position(|line| line.trim() == "[relay]") {
        let section_end = lines.iter().enumerate().skip(section_start + 1)
            .find_map(|(index, line)| {
                let trimmed = line.trim();
                (trimmed.starts_with('[') && trimmed.ends_with(']')).then_some(index)
            })
            .unwrap_or(lines.len());
        if let Some(existing) = (section_start + 1..section_end).find(|index| {
            lines[*index].trim_start().strip_prefix("only_mode")
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        }) {
            lines[existing] = value;
        } else {
            lines.insert(section_start + 1, value);
        }
    } else {
        if !lines.is_empty() && !lines.last().is_some_and(|line| line.is_empty()) {
            lines.push(String::new());
        }
        lines.push("[relay]".to_owned());
        lines.push(value);
    }
    let mut updated = lines.join("\n");
    if source.ends_with('\n') {
        updated.push('\n');
    }
    updated
}

/// Get the process configuration. Unit tests and the process-test worker use
/// documented defaults unless their test harness explicitly exercises loading.
pub fn current() -> &'static AppConfig {
    APP_CONFIG.get_or_init(AppConfig::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_default_template_parses_and_matches_registered_defaults() {
        let config: AppConfig = toml::from_str(DEFAULT_CONFIG_TOML)
            .expect("the generated config template must be valid TOML");
        assert_eq!(config.network.listen_port, 4001);
        assert!(config.network.enable_ipv6);
        assert_eq!(config.network.max_idle_room_peer_connections, 32);
        assert_eq!(config.network.max_active_p2p_downloads, 4);
        assert_eq!(config.network.max_queued_p2p_downloads, 256);
        assert_eq!(config.network.max_concurrent_room_inventory_probes, 16);
        assert_eq!(config.network.max_kademlia_provided_keys, 16_384);
        assert_eq!(config.network.max_reconnect_peers_per_tick, 32);
        assert_eq!(config.network.max_pending_relay_directory_requests, 32);
        assert_eq!(config.network.seed_inventory_refresh_interval_secs, 15);
        assert_eq!(config.network.relay_directory_sync_interval_secs, 60);
        assert_eq!(config.network.peer_directory_save_interval_secs, 2);
        assert!(!config.matrix.auto_join_invites);
        assert!(!config.relay.server_enabled);
        assert!(!config.relay.only_mode);
        assert!(config.relay.offline_server_enabled);
        assert_eq!(config.relay.max_reservations, 128);
        assert_eq!(config.relay.max_circuits, 32);
        assert_eq!(config.relay.max_circuits_per_peer, 4);
        assert_eq!(config.relay.reservations_per_minute, 30);
        assert_eq!(config.relay.circuits_per_minute, 30);
        assert_eq!(config.relay.max_circuit_bytes, 64 * 1024 * 1024 * 1024);
        assert_eq!(config.relay.max_client_reservations, 4);
        assert_eq!(config.relay.max_announced_relays, 3);
        config.validate().expect("default config is valid");
    }

    #[test]
    fn omitted_fields_in_existing_config_use_registered_defaults() {
        let config: AppConfig = toml::from_str("[network]\nlisten_port = 4500\n")
            .expect("partial config should inherit defaults");
        assert_eq!(config.network.listen_port, 4500);
        assert_eq!(config.network.max_idle_room_peer_connections, 32);
        assert_eq!(config.network.max_reconnect_peers_per_tick, 32);
        assert_eq!(config.network.max_pending_relay_directory_requests, 32);
        assert_eq!(config.relay.max_circuits, 32);
        assert!(!config.relay.only_mode);
        assert!(config.relay.offline_server_enabled);
        assert_eq!(config.relay.max_client_reservations, 4);
        assert_eq!(config.relay.max_announced_relays, 3);
    }

    #[test]
    fn relay_only_config_update_preserves_other_settings_and_inserts_missing_key() {
        let original = "[logging]\nfilter = \"debug\"\n\n[relay]\nserver_enabled = false\n[network]\nlisten_port = 4001\n";
        let enabled = upsert_relay_only_mode(original, true);
        assert!(enabled.contains("[relay]\nonly_mode = true\nserver_enabled = false"));
        assert!(enabled.contains("[network]\nlisten_port = 4001"));
        let disabled = upsert_relay_only_mode(&enabled, false);
        assert_eq!(disabled.matches("only_mode = false").count(), 1);
        assert!(!disabled.contains("only_mode = true"));
        assert!(disabled.contains("filter = \"debug\""));
    }

    #[test]
    fn relay_only_config_update_appends_missing_relay_section() {
        let updated = upsert_relay_only_mode("[network]\nlisten_port = 4001\n", true);
        assert!(updated.ends_with("[relay]\nonly_mode = true\n"));
    }

    #[test]
    fn invalid_runtime_limits_are_rejected() {
        let mut config = AppConfig::default();
        config.network.max_active_p2p_downloads = 0;
        assert!(config.validate().is_err());

        let mut invalid_reconnect_batch = AppConfig::default();
        invalid_reconnect_batch.network.max_reconnect_peers_per_tick = 0;
        assert!(invalid_reconnect_batch.validate().is_err());

        let mut invalid_inventory_interval = AppConfig::default();
        invalid_inventory_interval.network.seed_inventory_refresh_interval_secs = 2;
        assert!(invalid_inventory_interval.validate().is_err());

        let mut invalid_directory_batch = AppConfig::default();
        invalid_directory_batch.network.max_pending_relay_directory_requests = 0;
        assert!(invalid_directory_batch.validate().is_err());

        let mut invalid_cache_flush_interval = AppConfig::default();
        invalid_cache_flush_interval.network.peer_directory_save_interval_secs = 0;
        assert!(invalid_cache_flush_interval.validate().is_err());

        let mut invalid_topology = AppConfig::default();
        invalid_topology.relay.max_announced_relays = 5;
        assert!(invalid_topology.validate().is_err());

        let mut disabled_peer_reservations = AppConfig::default();
        disabled_peer_reservations.relay.max_reservations_per_peer = 0;
        assert!(disabled_peer_reservations.validate().is_err());

        let mut disabled_reservations = AppConfig::default();
        disabled_reservations.relay.max_reservations = 0;
        assert!(disabled_reservations.validate().is_ok());

        let mut disabled_client = AppConfig::default();
        disabled_client.relay.max_client_reservations = 0;
        disabled_client.relay.max_announced_relays = 0;
        assert!(disabled_client.validate().is_ok());
    }
}
