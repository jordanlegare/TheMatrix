#![allow(unreachable_code)]

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io,
    net::IpAddr,
    path::Path,
    pin::Pin,
    process::Stdio,
    time::Duration,
};

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use futures::{
    StreamExt,
    io::{
        AsyncRead as FuturesAsyncRead,
        AsyncReadExt as FuturesAsyncReadExt,
        AsyncWrite as FuturesAsyncWrite,
        AsyncWriteExt as FuturesAsyncWriteExt,
    },
};
use libp2p::{
    Multiaddr, StreamProtocol, SwarmBuilder, autonat, dcutr, identify, identity::Keypair, noise,
    relay, request_response, tcp, yamux, multiaddr::Protocol,
    swarm::{NetworkBehaviour, behaviour::toggle::Toggle},
    kad::{self, store::MemoryStore},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::mpsc,
    time::{timeout, timeout_at},
};

const EVENT_PREFIX: &str = "THEMATRIX_P2P_TEST_EVENT ";
const TEST_IDENTIFY_PUSH_INTERVAL: Duration = Duration::from_secs(4);
const FILE_TRANSFER_V3: &str = "/thematrix/file-transfer/3";
const PROBE_CHUNK_SIZE: usize = 24 * 1024;
const PROBE_MULTI_CHUNK_BYTES: usize = PROBE_CHUNK_SIZE * 2 + 137;
const PROBE_TRANSFER_KEY: [u8; 32] = [0x4B; 32];
const PROBE_NONCE_PREFIX: [u8; 4] = [0xA7; 4];
const PROBE_GCM_TAG_LEN: usize = 16;

fn probe_nonce(index: u32) -> [u8; 12] {
    let mut nonce = [0_u8; 12];
    nonce[..4].copy_from_slice(&PROBE_NONCE_PREFIX);
    nonce[4..].copy_from_slice(&(index as u64).to_be_bytes());
    nonce
}

fn probe_aad(
    transfer_id: &str,
    total_bytes: usize,
    total_chunks: u32,
    sha256: &str,
    index: u32,
    plaintext_len: usize,
) -> Vec<u8> {
    format!(
        "thematrix:file:v3:{transfer_id}:{total_bytes}:{total_chunks}:{sha256}:{index}:{plaintext_len}"
    ).into_bytes()
}

fn encrypt_probe_chunk(
    transfer_id: &str,
    total_bytes: usize,
    total_chunks: u32,
    sha256: &str,
    index: u32,
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(&PROBE_TRANSFER_KEY)
        .map_err(|_| anyhow::anyhow!("invalid test transfer key"))?;
    let nonce = probe_nonce(index);
    let aad = probe_aad(transfer_id, total_bytes, total_chunks, sha256, index, plaintext.len());
    cipher.encrypt(Nonce::from_slice(&nonce), Payload { msg: plaintext, aad: &aad })
        .map_err(|_| anyhow::anyhow!("could not encrypt process-test chunk"))
}

fn decrypt_probe_chunk(
    transfer_id: &str,
    total_bytes: usize,
    total_chunks: u32,
    sha256: &str,
    index: u32,
    ciphertext: &[u8],
    plaintext_len: usize,
) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(&PROBE_TRANSFER_KEY)
        .map_err(|_| anyhow::anyhow!("invalid test transfer key"))?;
    let nonce = probe_nonce(index);
    let aad = probe_aad(transfer_id, total_bytes, total_chunks, sha256, index, plaintext_len);
    cipher.decrypt(Nonce::from_slice(&nonce), Payload { msg: ciphertext, aad: &aad })
        .map_err(|_| anyhow::anyhow!("process-test chunk authentication failed"))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ProbeFileRequest {
    protocol_version: u8,
    sha256: String,
    transfer_id: String,
    capability_b64: String,
    first_chunk: u32,
    chunk_count: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ProbeChunk {
    index: u32,
    ciphertext_b64: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ProbeFileResponse {
    sha256: String,
    transfer_id: String,
    first_chunk: u32,
    chunks: Vec<ProbeChunk>,
    error: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct TestHttpCodec;

impl request_response::Codec for TestHttpCodec {
    type Protocol = StreamProtocol;
    type Request = String;
    type Response = String;

    fn read_request<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        _protocol: &'b Self::Protocol,
        io: &'c mut T,
    ) -> Pin<Box<dyn Future<Output = io::Result<Self::Request>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: FuturesAsyncRead + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let mut bytes = Vec::new();
            let mut limited = FuturesAsyncReadExt::take(io, 32 * 1024 + 1);
            FuturesAsyncReadExt::read_to_end(&mut limited, &mut bytes).await?;
            if bytes.len() > 32 * 1024 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "test HTTP request too large"));
            }
            String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        })
    }

    fn read_response<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        _protocol: &'b Self::Protocol,
        io: &'c mut T,
    ) -> Pin<Box<dyn Future<Output = io::Result<Self::Response>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: FuturesAsyncRead + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let mut bytes = Vec::new();
            let mut limited = FuturesAsyncReadExt::take(io, 32 * 1024 + 1);
            FuturesAsyncReadExt::read_to_end(&mut limited, &mut bytes).await?;
            if bytes.len() > 32 * 1024 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "test HTTP response too large"));
            }
            String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        })
    }

    fn write_request<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        _protocol: &'b Self::Protocol,
        io: &'c mut T,
        request: Self::Request,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: FuturesAsyncWrite + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            FuturesAsyncWriteExt::write_all(io, request.as_bytes()).await?;
            FuturesAsyncWriteExt::close(io).await
        })
    }

    fn write_response<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        _protocol: &'b Self::Protocol,
        io: &'c mut T,
        response: Self::Response,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: FuturesAsyncWrite + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            FuturesAsyncWriteExt::write_all(io, response.as_bytes()).await?;
            FuturesAsyncWriteExt::close(io).await
        })
    }
}

#[allow(unreachable_code)]
#[derive(NetworkBehaviour)]
struct ProcessBehaviour {
    autonat: autonat::Behaviour,
    dcutr: dcutr::Behaviour,
    identify: identify::Behaviour,
    file_transfer: request_response::json::Behaviour<ProbeFileRequest, ProbeFileResponse>,
    relay_directory: request_response::Behaviour<TestHttpCodec>,
    kademlia: kad::Behaviour<MemoryStore>,
    relay_client: relay::client::Behaviour,
    relay_server: relay::Behaviour,
    peer_admission: Toggle<libp2p::allow_block_list::Behaviour<libp2p::allow_block_list::AllowedPeers>>,
}

struct PeerProcess {
    child: Child,
    stdin: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    event_history: Vec<Value>,
    container_name: Option<String>,
}

impl PeerProcess {
    async fn spawn(role: &str, reserve_at: Option<&str>) -> Result<Self> {
        Self::spawn_with_provider_state(role, reserve_at, None, None, None).await
    }

    async fn spawn_with_provider_state(
        role: &str,
        reserve_at: Option<&str>,
        identity_path: Option<&str>,
        provider_key: Option<&str>,
        bind_ip: Option<&str>,
    ) -> Result<Self> {
        let executable = std::env::current_exe().context("locate integration-test executable")?;
        let mut command = Command::new(executable);
        command
            .args(["--exact", "peer_child_process", "--ignored", "--nocapture"])
            .env("THEMATRIX_P2P_TEST_ROLE", role)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(address) = reserve_at {
            command.env("THEMATRIX_P2P_TEST_RESERVE_AT", address);
        }
        if let Some(path) = identity_path {
            command.env("THEMATRIX_P2P_TEST_IDENTITY_PATH", path);
        }
        if let Some(key) = provider_key {
            command.env("THEMATRIX_P2P_TEST_PROVIDER_KEY", key);
        }
        if let Some(ip) = bind_ip {
            command.env("THEMATRIX_P2P_TEST_BIND_IP", ip);
        }

        let mut child = command.spawn().context("spawn independent libp2p peer process")?;
        let stdin = child.stdin.take().context("open child stdin")?;
        let stdout = child.stdout.take().context("open child stdout")?;
        Ok(Self {
            child,
            stdin,
            output: BufReader::new(stdout).lines(),
            event_history: Vec::new(),
            container_name: None,
        })
    }

    async fn spawn_ipv6(role: &str) -> Result<Self> {
        Self::spawn_with_provider_state(role, None, None, None, Some("::1")).await
    }

    async fn spawn_docker(
        role: &str,
        network: &str,
        container_ip: &str,
        default_gateway: Option<&str>,
        reserve_at: Option<&str>,
        advertise_ip: Option<&str>,
        static_routes: &[(&str, &str)],
    ) -> Result<Self> {
        let image = std::env::var("THEMATRIX_P2P_TEST_DOCKER_IMAGE")
            .context("Docker process-test image is not configured")?;
        let name = format!("thematrix-p2p-{}", uuid::Uuid::new_v4().simple());
        let mut command = Command::new("docker");
        command
            .arg("run")
            .arg("--rm")
            .arg("-i")
            .arg("--name")
            .arg(&name)
            .arg("--network")
            .arg(network)
            .arg("--ip")
            .arg(container_ip)
            .arg("--cap-add")
            .arg("NET_ADMIN")
            .arg("-e")
            .arg(format!("THEMATRIX_P2P_TEST_ROLE={role}"))
            .arg("-e")
            .arg("THEMATRIX_P2P_TEST_BIND_IP=0.0.0.0");
        if let Some(address) = reserve_at {
            command.arg("-e").arg(format!("THEMATRIX_P2P_TEST_RESERVE_AT={address}"));
        }
        if let Some(ip) = advertise_ip {
            command.arg("-e").arg(format!("THEMATRIX_P2P_TEST_ADVERTISE_IP={ip}"));
        }
        if let Some(gateway) = default_gateway {
            command.arg("-e").arg(format!("THEMATRIX_P2P_TEST_GATEWAY={gateway}"));
        }
        let mut route_setup = String::from("set -eu; ");
        if default_gateway.is_some() {
            route_setup.push_str(
                "ip route del default 2>/dev/null || true; ip route add default via $THEMATRIX_P2P_TEST_GATEWAY; ",
            );
        }
        for (destination, gateway) in static_routes {
            route_setup.push_str(&format!("ip route replace {destination} via {gateway}; "));
        }
        route_setup.push_str(
            "exec /usr/local/bin/p2p_process --exact peer_child_process --ignored --nocapture",
        );
        command
            .arg("--entrypoint")
            .arg("/bin/sh")
            .arg(&image)
            .arg("-c")
            .arg(route_setup)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = command.spawn().context("spawn libp2p peer in isolated Docker network")?;
        let stdin = child.stdin.take().context("open container stdin")?;
        let stdout = child.stdout.take().context("open container stdout")?;
        Ok(Self {
            child,
            stdin,
            output: BufReader::new(stdout).lines(),
            event_history: Vec::new(),
            container_name: Some(name),
        })
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let mut encoded = serde_json::to_vec(&message)?;
        encoded.push(b'\n');
        timeout(Duration::from_secs(5), async {
            self.stdin.write_all(&encoded).await.context("send command to peer process")?;
            self.stdin.flush().await.context("flush peer-process command")
        })
        .await
        .context("timed out writing command to peer process")?
    }

    async fn next_event(&mut self) -> Result<Value> {
        loop {
            let Some(line) = self.output.next_line().await.context("read child process output")? else {
                bail!("peer process exited before emitting the expected event");
            };
            let Some(payload) = line.strip_prefix(EVENT_PREFIX) else {
                continue;
            };
            let event: Value = serde_json::from_str(payload)
                .context("parse peer-process event")?;
            self.event_history.push(event.clone());
            return Ok(event);
        }
    }

    async fn terminate(&mut self) -> Result<()> {
        self.child.start_kill().context("terminate peer process")?;
        let _ = timeout(Duration::from_secs(10), self.child.wait())
            .await.context("peer process did not exit after termination")??;
        Ok(())
    }

    fn event_history(&self) -> &[Value] {
        &self.event_history
    }

    async fn drain_events(&mut self, idle: Duration) -> Result<()> {
        loop {
            match timeout(idle, self.next_event()).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => return Err(error),
                Err(_) => return Ok(()),
            }
        }
    }

    async fn assert_no_connection_close_for(
        &mut self,
        peer_id: &str,
        duration: Duration,
    ) -> Result<()> {
        let deadline = tokio::time::Instant::now() + duration;
        loop {
            match timeout_at(deadline, self.next_event()).await {
                Ok(Ok(event)) => {
                    if event["type"] == "connection_closed" && event["peer_id"] == peer_id {
                        bail!("peer {peer_id} closed during the {duration:?} idle-retention window: {event}");
                    }
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => return Ok(()),
            }
        }
    }

    async fn wait_for<F>(&mut self, limit: Duration, mut predicate: F) -> Result<Value>
    where
        F: FnMut(&Value) -> bool,
    {
        let deadline = tokio::time::Instant::now() + limit;
        let mut last_event = Value::Null;
        loop {
            match timeout_at(deadline, self.next_event()).await {
                Ok(Ok(event)) => {
                    if predicate(&event) {
                        return Ok(event);
                    }
                    last_event = event;
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => bail!(
                    "timed out after {limit:?} waiting for peer-process event; last event: {last_event}"
                ),
            }
        }
    }

    /// Match events already read while waiting for an earlier startup event.
    /// Reservations can be accepted before the peer emits its combined TCP/QUIC
    /// ready event, so waiting only on future events creates a timing-dependent
    /// false timeout.
    async fn wait_for_or_history<F>(&mut self, limit: Duration, mut predicate: F) -> Result<Value>
    where
        F: FnMut(&Value) -> bool,
    {
        if let Some(event) = self.event_history.iter().find(|event| predicate(event)).cloned() {
            return Ok(event);
        }
        self.wait_for(limit, predicate).await
    }
}

impl Drop for PeerProcess {
    fn drop(&mut self) {
        if let Some(name) = &self.container_name {
            let _ = std::process::Command::new("timeout")
                .args(["10s", "docker", "rm", "-f", name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.child.start_kill();
    }
}

const PRODUCTION_EVENT_PREFIX: &str = "THEMATRIX_PRODUCTION_P2P_EVENT ";

struct ProductionWorkerProcess {
    child: Child,
    stdin: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl ProductionWorkerProcess {
    async fn spawn(data_dir: &Path, downloads_dir: &Path) -> Result<Self> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
            .context("reserve a production-worker TCP port")?;
        let listen_port = listener.local_addr()?.port();
        drop(listener);

        let mut command = Command::new(env!("CARGO_BIN_EXE_thematrix"));
        command
            .arg("--p2p-runtime-test-worker")
            .env("THEMATRIX_PROCESS_TEST_DATA_DIR", data_dir)
            .env("THEMATRIX_PROCESS_TEST_DOWNLOADS_DIR", downloads_dir)
            .env("THEMATRIX_PROCESS_TEST_LISTEN_PORT", listen_port.to_string())
            .env("THEMATRIX_TEST_RESUME_CHECKPOINT_BYTES", "49152")
            .env("THEMATRIX_PROCESS_TEST_FORCE_KADEMLIA_SERVER", "1")
            .env("THEMATRIX_ENABLE_IPV6", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().context("spawn actual TheMatrix production worker process")?;
        let stdin = child.stdin.take().context("open production worker stdin")?;
        let stdout = child.stdout.take().context("open production worker stdout")?;
        Ok(Self {
            child,
            stdin,
            output: BufReader::new(stdout).lines(),
        })
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let mut encoded = serde_json::to_vec(&message)?;
        encoded.push(b'\n');
        timeout(Duration::from_secs(10), async {
            self.stdin.write_all(&encoded).await?;
            self.stdin.flush().await
        }).await.context("timed out sending command to production worker")??;
        Ok(())
    }

    async fn next_event(&mut self) -> Result<Value> {
        loop {
            let Some(line) = self.output.next_line().await.context("read production worker output")? else {
                bail!("production worker process exited before expected event");
            };
            let Some(payload) = line.strip_prefix(PRODUCTION_EVENT_PREFIX) else {
                continue;
            };
            return serde_json::from_str(payload).context("parse production worker event");
        }
    }

    async fn wait_for<F>(&mut self, limit: Duration, mut predicate: F) -> Result<Value>
    where
        F: FnMut(&Value) -> bool,
    {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            match timeout_at(deadline, self.next_event()).await {
                Ok(Ok(event)) if predicate(&event) => return Ok(event),
                Ok(Ok(_)) => {}
                Ok(Err(error)) => return Err(error),
                Err(_) => bail!("timed out waiting for production worker event"),
            }
        }
    }

    async fn terminate(&mut self) -> Result<()> {
        self.child.start_kill().context("kill production worker process")?;
        let _ = timeout(Duration::from_secs(10), self.child.wait())
            .await.context("production worker did not exit after kill")??;
        Ok(())
    }

    async fn shutdown(&mut self) -> Result<()> {
        self.send(json!({"command":"shutdown"})).await?;
        let status = timeout(Duration::from_secs(20), self.child.wait())
            .await.context("production worker did not exit after graceful shutdown")??;
        if !status.success() {
            bail!("production worker exited unsuccessfully during graceful shutdown: {status}");
        }
        Ok(())
    }
}

impl Drop for ProductionWorkerProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

fn emit(event: Value) {
    println!("{EVENT_PREFIX}{event}");
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
}

fn with_peer_component(address: &str, peer_id: libp2p::PeerId) -> String {
    let mut multiaddr = address.parse::<Multiaddr>()
        .expect("libp2p listen event must contain a valid multiaddress");
    if !matches!(multiaddr.iter().last(), Some(Protocol::P2p(_))) {
        multiaddr.push(Protocol::P2p(peer_id));
    }
    multiaddr.to_string()
}

/// This ignored test is the executable entry point for the child peers.
/// The parent tests launch this test binary multiple times, so each swarm has
/// an independent process, Tokio runtime, identity, sockets, and behaviour.
#[tokio::test]
#[ignore]
async fn peer_child_process() {
    if std::env::var_os("THEMATRIX_P2P_TEST_ROLE").is_none() {
        return;
    }

    if let Err(error) = run_peer_process().await {
        emit(json!({"type":"fatal","error":format!("{error:#}")}));
        panic!("peer process failed: {error:#}");
    }
}

async fn run_peer_process() -> Result<()> {
    let role = std::env::var("THEMATRIX_P2P_TEST_ROLE")?;
    let identity = if let Ok(path) = std::env::var("THEMATRIX_P2P_TEST_IDENTITY_PATH") {
        let bytes = tokio::fs::read(path).await.context("read persisted integration-test identity")?;
        Keypair::from_protobuf_encoding(&bytes).context("decode persisted integration-test identity")?
    } else {
        Keypair::generate_ed25519()
    };
    let peer_id = identity.public().to_peer_id();
    let persistent_provider_key = std::env::var("THEMATRIX_P2P_TEST_PROVIDER_KEY").ok();
    let relay_enabled = role == "relay" || role == "restricted-relay";
    let admission_enabled = role == "restricted-relay";
    let mut swarm = SwarmBuilder::with_existing_identity(identity.clone())
        .with_tokio()
        .with_tcp(tcp::Config::default(), noise::Config::new, yamux::Config::default)?
        .with_quic()
        .with_relay_client(noise::Config::new, yamux::Config::default)?
        .with_behaviour(|key, relay_client| {
            let id = key.public().to_peer_id();
            let relay_config = relay::Config {
                max_reservations: if relay_enabled { 8 } else { 0 },
                max_reservations_per_peer: if relay_enabled { 2 } else { 0 },
                max_circuits: if relay_enabled { 8 } else { 0 },
                max_circuits_per_peer: if relay_enabled { 2 } else { 0 },
                ..Default::default()
            };
            ProcessBehaviour {
                autonat: autonat::Behaviour::new(id, autonat::Config {
                    boot_delay: Duration::from_secs(2),
                    retry_interval: Duration::from_secs(3),
                    timeout: Duration::from_secs(5),
                    use_connected: false,
                    only_global_ips: false,
                    ..Default::default()
                }),
                dcutr: dcutr::Behaviour::new(id),
                identify: identify::Behaviour::new(identify::Config::new(
                    "/thematrix/integration-test/1.0.0".to_owned(),
                    key.public(),
                )),
                file_transfer: request_response::json::Behaviour::<
                    ProbeFileRequest,
                    ProbeFileResponse,
                >::new(
                    [(
                        StreamProtocol::new(FILE_TRANSFER_V3),
                        request_response::ProtocolSupport::Full,
                    )],
                    request_response::Config::default(),
                ),
                relay_directory: request_response::Behaviour::with_codec(
                    TestHttpCodec,
                    [(
                        StreamProtocol::new("/thematrix/relay-directory-http/1.0.0"),
                        request_response::ProtocolSupport::Full,
                    )],
                    request_response::Config::default()
                        .with_request_timeout(Duration::from_secs(20))
                        .with_max_concurrent_streams(8),
                ),
                kademlia: {
                    let mut behaviour = kad::Behaviour::new(id, MemoryStore::new(id));
                    behaviour.set_mode(Some(kad::Mode::Server));
                    behaviour
                },
                relay_client,
                relay_server: relay::Behaviour::new(id, relay_config),
                peer_admission: Toggle::from(admission_enabled.then_some(
                    libp2p::allow_block_list::Behaviour::<libp2p::allow_block_list::AllowedPeers>::default()
                )),
            }
        })?
        .with_swarm_config(|config| config.with_idle_connection_timeout(Duration::from_secs(10)))
        .build();

    if let Some(key) = persistent_provider_key.as_deref() {
        let query = swarm.behaviour_mut().kademlia
            .start_providing(kad::RecordKey::new(&key))
            .context("restore provider announcement in process-level Kademlia fixture")?;
        emit(json!({
            "type":"provider_announce_started",
            "key":key,
            "query_id":format!("{query:?}"),
            "peer_id":peer_id.to_string()
        }));
    }

    let bind_ip: IpAddr = std::env::var("THEMATRIX_P2P_TEST_BIND_IP")
        .unwrap_or_else(|_| "127.0.0.1".to_owned())
        .parse()
        .context("integration-test bind IP must be a valid IPv4 or IPv6 address")?;
    let (tcp_listener, quic_listener) = match bind_ip {
        IpAddr::V4(address) => (
            format!("/ip4/{address}/tcp/0"),
            format!("/ip4/{address}/udp/0/quic-v1"),
        ),
        IpAddr::V6(address) => (
            format!("/ip6/{address}/tcp/0"),
            format!("/ip6/{address}/udp/0/quic-v1"),
        ),
    };
    swarm.listen_on(tcp_listener.parse()?)?;
    swarm.listen_on(quic_listener.parse()?)?;

    let mut relay_directory_authorized_peers = HashSet::<libp2p::PeerId>::new();
    let mut relay_reservation_listeners = HashMap::<libp2p::core::transport::ListenerId, libp2p::PeerId>::new();
    if let Ok(relay_address) = std::env::var("THEMATRIX_P2P_TEST_RESERVE_AT") {
        let relay_multiaddr = relay_address.parse::<Multiaddr>()?;
        let relay_peer_id = relay_multiaddr.iter()
            .find_map(|protocol| match protocol { Protocol::P2p(peer) => Some(peer), _ => None })
            .context("relay reservation address must include its Peer ID")?;
        let listener_id = swarm.listen_on(relay_multiaddr.with(Protocol::P2pCircuit))
            .context("request Circuit Relay v2 reservation")?;
        relay_reservation_listeners.insert(listener_id, relay_peer_id);
    }

    let (command_tx, mut command_rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            match serde_json::from_str::<Value>(&line) {
                Ok(command) => {
                    if command_tx.send(command).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut tcp_address: Option<String> = None;
    let mut quic_address: Option<String> = None;
    let mut ready_emitted = false;
    let mut identify_push_enabled = false;
    let mut identify_push_timer = tokio::time::interval(TEST_IDENTIFY_PUSH_INTERVAL);
    identify_push_timer.tick().await;

    loop {
        tokio::select! {
            command = command_rx.recv() => {
                let Some(command) = command else { return Ok(()); };
                match command["command"].as_str().unwrap_or_default() {
                    "dial" => {
                        let address = command["address"].as_str()
                            .context("dial command has no multiaddress")?
                            .parse::<Multiaddr>()
                            .context("dial command contains an invalid multiaddress")?;
                        swarm.dial(address).context("dial peer from child process")?;
                    }
                    "reserve_relay" => {
                        let address = command["address"].as_str()
                            .context("relay reservation command has no address")?
                            .parse::<Multiaddr>()
                            .context("relay reservation command contains an invalid multiaddress")?;
                        let relay_peer_id = address.iter()
                            .find_map(|protocol| match protocol { Protocol::P2p(peer) => Some(peer), _ => None })
                            .context("relay reservation address must include its Peer ID")?;
                        let listener_id = swarm.listen_on(address.with(Protocol::P2pCircuit))
                            .context("request additional Circuit Relay v2 reservation")?;
                        relay_reservation_listeners.insert(listener_id, relay_peer_id);
                        emit(json!({"type":"reservation_requested","relay_peer_id":relay_peer_id.to_string()}));
                    }
                    "enable_identify_push" => {
                        identify_push_enabled = true;
                        emit(json!({"type":"identify_push_enabled"}));
                    }
                    "allow_peer" => {
                        let peer = command["peer_id"].as_str()
                            .context("allow_peer command has no Peer ID")?
                            .parse::<libp2p::PeerId>()
                            .context("allow_peer command contains an invalid Peer ID")?;
                        let admission = swarm.behaviour_mut().peer_admission.as_mut()
                            .context("allow_peer is supported only by restricted-relay child processes")?;
                        admission.allow_peer(peer);
                    }
                    "api_allow_peer" => {
                        let peer = command["peer_id"].as_str()
                            .context("api_allow_peer command has no Peer ID")?
                            .parse::<libp2p::PeerId>()
                            .context("api_allow_peer command contains an invalid Peer ID")?;
                        relay_directory_authorized_peers.insert(peer);
                        emit(json!({"type":"relay_directory_peer_authorized","peer_id":peer.to_string()}));
                    }
                    "relay_directory_get" => {
                        let remote = command["peer_id"].as_str()
                            .context("relay_directory_get command has no Peer ID")?
                            .parse::<libp2p::PeerId>()
                            .context("relay_directory_get command contains an invalid Peer ID")?;
                        let request = "GET /v1/relay-directory HTTP/1.1\r\nHost: thematrix-p2p\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".to_owned();
                        swarm.behaviour_mut().relay_directory.send_request(&remote, request);
                    }
                    "request" | "request_many" => {
                        let remote = command["peer_id"].as_str()
                            .context("request command has no Peer ID")?
                            .parse::<libp2p::PeerId>()
                            .context("request command contains an invalid Peer ID")?;
                        let multi_chunk = command["command"] == "request_many";
                        swarm.behaviour_mut().file_transfer.send_request(&remote, ProbeFileRequest {
                            protocol_version: 3,
                            sha256: "00".repeat(32),
                            transfer_id: if multi_chunk { "quic-multi-chunk-probe".to_owned() } else { "quic-protocol-probe".to_owned() },
                            capability_b64: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
                            first_chunk: 0,
                            chunk_count: if multi_chunk { 3 } else { 1 },
                        });
                    }
                    "add_autonat_server" => {
                        let address = command["address"].as_str()
                            .context("AutoNAT server command has no address")?
                            .parse::<Multiaddr>()
                            .context("AutoNAT server command has an invalid multiaddress")?;
                        let mut transport_address = address;
                        let server = match transport_address.pop() {
                            Some(Protocol::P2p(peer_id)) => peer_id,
                            _ => bail!("AutoNAT server address must end in /p2p/<peer-id>"),
                        };
                        swarm.behaviour_mut().autonat.add_server(server, Some(transport_address));
                    }
                    "find_provider" => {
                        let address = command["address"].as_str()
                            .context("provider lookup command has no address")?
                            .parse::<Multiaddr>()
                            .context("provider lookup contains an invalid multiaddress")?;
                        let mut transport = address.clone();
                        let remote = match transport.pop() {
                            Some(Protocol::P2p(peer_id)) => peer_id,
                            _ => bail!("provider lookup address must end in /p2p/<peer-id>"),
                        };
                        let key = command["key"].as_str()
                            .context("provider lookup command has no record key")?;
                        swarm.behaviour_mut().kademlia.add_address(&remote, transport);
                        swarm.dial(address).context("dial provider for Kademlia lookup")?;
                        let query = swarm.behaviour_mut().kademlia
                            .get_providers(kad::RecordKey::new(&key));
                        emit(json!({
                            "type":"provider_lookup_started",
                            "peer_id":remote.to_string(),
                            "key":key,
                            "query_id":format!("{query:?}")
                        }));
                    }
                    "report_autonat" => {
                        let status = swarm.behaviour().autonat.nat_status();
                        emit(json!({
                            "type":"autonat_status",
                            "new":format!("{status:?}")
                        }));
                    }
                    "stop" => return Ok(()),
                    other => bail!("unknown child-process command: {other}"),
                }
            }
            _ = identify_push_timer.tick(), if identify_push_enabled => {
                let connected = swarm.connected_peers().copied().collect::<Vec<_>>();
                if !connected.is_empty() {
                    swarm.behaviour_mut().identify.push(connected);
                    emit(json!({"type":"identify_push_sent"}));
                }
            }
            event = swarm.select_next_some() => {
                match event {
                    libp2p::swarm::SwarmEvent::NewListenAddr { address, .. } => {
                        let mut text = address.to_string();
                        if let Ok(advertise_ip) = std::env::var("THEMATRIX_P2P_TEST_ADVERTISE_IP") {
                            text = text.replace("/ip4/0.0.0.0", &format!("/ip4/{advertise_ip}"));
                        }
                        // Circuit Relay v2 reservations include the relay server's
                        // externally reachable addresses. Rewriting the address in
                        // our test event/ready message is not enough: the Swarm must
                        // also know that address or the relay rejects reservations
                        // with NoAddressesInReservation. For loopback process tests,
                        // the actual 127.0.0.1 listener address is reachable by all
                        // child processes and serves as the external address.
                        if relay_enabled && text.contains("/tcp/") {
                            let external_address = text.parse::<Multiaddr>()
                                .context("relay TCP listener address must be a valid multiaddress")?;
                            swarm.add_external_address(external_address);
                        }
                        if !text.contains("/p2p-circuit") {
                            if text.contains("/tcp/") {
                                tcp_address = Some(text);
                            } else if text.contains("/quic-v1") {
                                quic_address = Some(text);
                            }
                        }
                        if let (false, Some(tcp), Some(quic)) =
                            (ready_emitted, &tcp_address, &quic_address)
                        {
                            emit(json!({
                                "type":"ready",
                                "role":role,
                                "peer_id":peer_id.to_string(),
                                "pid":std::process::id(),
                                "admission_enabled":swarm.behaviour().peer_admission.is_enabled(),
                                "allowed_peer_count":swarm.behaviour().peer_admission.as_ref().map(|gate| gate.allowed_peers().len()).unwrap_or(0),
                                "tcp_address":with_peer_component(tcp, peer_id),
                                "quic_address":with_peer_component(quic, peer_id)
                            }));
                            ready_emitted = true;
                        }
                    }
                    libp2p::swarm::SwarmEvent::ConnectionEstablished {
                        peer_id: remote,
                        endpoint,
                        ..
                    } => {
                        emit(json!({
                            "type":"connection_established",
                            "peer_id":remote.to_string(),
                            "endpoint":format!("{endpoint:?}")
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                            result: kad::QueryResult::GetProviders(Ok(
                                kad::GetProvidersOk::FoundProviders { key, providers }
                            )),
                            ..
                        })
                    ) => {
                        emit(json!({
                            "type":"providers_found",
                            "key":String::from_utf8_lossy(key.as_ref()).to_string(),
                            "providers":providers.iter().map(ToString::to_string).collect::<Vec<_>>()
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                            result: kad::QueryResult::GetProviders(Ok(
                                kad::GetProvidersOk::FinishedWithNoAdditionalRecord { .. }
                            )),
                            ..
                        })
                    ) => {
                        emit(json!({"type":"provider_lookup_finished"}));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::Kademlia(kad::Event::OutboundQueryProgressed {
                            result: kad::QueryResult::StartProviding(Ok(_)),
                            ..
                        })
                    ) => {
                        emit(json!({"type":"provider_announcement_completed"}));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::Kademlia(event)
                    ) => {
                        emit(json!({"type":"kademlia_event","event":format!("{event:?}")}));
                    }
                    libp2p::swarm::SwarmEvent::OutgoingConnectionError {
                        peer_id,
                        error,
                        ..
                    } => {
                        emit(json!({
                            "type":"dial_failed",
                            "peer_id":peer_id.map(|id| id.to_string()),
                            "error":format!("{error:?}")
                        }));
                    }
                    libp2p::swarm::SwarmEvent::IncomingConnectionError {
                        send_back_addr,
                        error,
                        ..
                    } => {
                        emit(json!({
                            "type":"incoming_connection_failed",
                            "send_back_addr":send_back_addr.to_string(),
                            "error":format!("{error:?}")
                        }));
                    }
                    libp2p::swarm::SwarmEvent::ConnectionClosed {
                        peer_id: remote,
                        cause,
                        ..
                    } => {
                        emit(json!({
                            "type":"connection_closed",
                            "peer_id":remote.to_string(),
                            "cause":format!("{cause:?}")
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::RelayDirectory(request_response::Event::Message {
                            peer,
                            message,
                            ..
                        })
                    ) => {
                        match message {
                            request_response::Message::Request { request, channel, .. } => {
                                let authorized = relay_directory_authorized_peers.contains(&peer);
                                let (status, body) = if authorized {
                                    (200, json!({"peer_id":peer_id.to_string(),"authorized":true}).to_string())
                                } else {
                                    (403, json!({"error":"not authorized"}).to_string())
                                };
                                let reason = if status == 200 { "OK" } else { "Forbidden" };
                                let response = format!(
                                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = swarm.behaviour_mut().relay_directory.send_response(channel, response);
                                emit(json!({
                                    "type":"relay_directory_request",
                                    "peer_id":peer.to_string(),
                                    "authorized":authorized,
                                    "request":request
                                }));
                            }
                            request_response::Message::Response { response, .. } => {
                                emit(json!({
                                    "type":"relay_directory_response",
                                    "peer_id":peer.to_string(),
                                    "response":response
                                }));
                            }
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::RelayDirectory(request_response::Event::OutboundFailure { peer, error, .. })
                    ) => {
                        emit(json!({"type":"relay_directory_failure","peer_id":peer.to_string(),"error":format!("{error:?}")}));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::FileTransfer(request_response::Event::Message {
                            peer,
                            message: request_response::Message::Request { request, channel, .. },
                            ..
                        })
                    ) => {
                        let (sha256, chunks) = if request.transfer_id == "quic-multi-chunk-probe" {
                            let payload: Vec<u8> = (0..PROBE_MULTI_CHUNK_BYTES)
                                .map(|index| (index % 251) as u8)
                                .collect();
                            let digest = hex::encode(Sha256::digest(&payload));
                            let chunks = (request.first_chunk..request.first_chunk + request.chunk_count)
                                .filter_map(|index| {
                                    let start = index as usize * PROBE_CHUNK_SIZE;
                                    let end = (start + PROBE_CHUNK_SIZE).min(payload.len());
                                    payload.get(start..end).and_then(|bytes| {
                                        encrypt_probe_chunk(
                                            &request.transfer_id,
                                            payload.len(),
                                            3,
                                            &digest,
                                            index,
                                            bytes,
                                        ).ok().map(|ciphertext| ProbeChunk {
                                            index,
                                            ciphertext_b64: STANDARD.encode(ciphertext),
                                        })
                                    })
                                })
                                .collect::<Vec<_>>();
                            (digest, chunks)
                        } else {
                            (
                                request.sha256.clone(),
                                vec![ProbeChunk {
                                    index: request.first_chunk,
                                    ciphertext_b64: "cHJvYmUtY2lwaGVydGV4dA==".to_owned(),
                                }],
                            )
                        };
                        let response = ProbeFileResponse {
                            sha256,
                            transfer_id: request.transfer_id.clone(),
                            first_chunk: request.first_chunk,
                            chunks,
                            error: None,
                        };
                        let _ = swarm.behaviour_mut().file_transfer.send_response(channel, response);
                        emit(json!({
                            "type":"file_request_received",
                            "peer_id":peer.to_string(),
                            "transfer_id":request.transfer_id
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::FileTransfer(request_response::Event::Message {
                            peer,
                            message: request_response::Message::Response { response, .. },
                            ..
                        })
                    ) => {
                        emit(json!({
                            "type":"file_response_received",
                            "peer_id":peer.to_string(),
                            "transfer_id":response.transfer_id,
                            "error":response.error,
                            "chunk_count":response.chunks.len(),
                            "chunk_index":response.chunks.first().map(|chunk| chunk.index),
                            "ciphertext_b64":response.chunks.first().map(|chunk| chunk.ciphertext_b64.clone()),
                            "chunk_indices":response.chunks.iter().map(|chunk| chunk.index).collect::<Vec<_>>(),
                            "sha256":response.sha256,
                            "chunk_lengths":response.chunks.iter().map(|chunk| STANDARD.decode(&chunk.ciphertext_b64).map(|bytes| bytes.len()).unwrap_or_default()).collect::<Vec<_>>(),
                            "chunks":response.chunks
                        }));
                    }
                    libp2p::swarm::SwarmEvent::ExpiredListenAddr { listener_id, address } => {
                        if let Some(relay_peer_id) = relay_reservation_listeners.remove(&listener_id) {
                            emit(json!({"type":"reservation_lost","relay_peer_id":relay_peer_id.to_string(),"reason":"expired_listen_addr","address":address.to_string()}));
                        }
                    }
                    libp2p::swarm::SwarmEvent::ListenerClosed { listener_id, addresses, reason } => {
                        if let Some(relay_peer_id) = relay_reservation_listeners.remove(&listener_id) {
                            emit(json!({"type":"reservation_lost","relay_peer_id":relay_peer_id.to_string(),"reason":format!("{reason:?}"),"addresses":addresses.iter().map(ToString::to_string).collect::<Vec<_>>()}));
                        }
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::RelayClient(
                            relay::client::Event::ReservationReqAccepted { relay_peer_id, .. }
                        )
                    ) => {
                        emit(json!({
                            "type":"reservation_accepted",
                            "relay_peer_id":relay_peer_id.to_string()
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::RelayClient(event)
                    ) => {
                        // Preserve denials, reservation failures, and circuit
                        // lifecycle events in the process harness. Without this
                        // fallback, a missing ReservationReqAccepted is opaque.
                        emit(json!({
                            "type":"relay_client_event",
                            "event":format!("{event:?}")
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::RelayServer(event)
                    ) => {
                        emit(json!({
                            "type":"relay_server_event",
                            "event":format!("{event:?}")
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::Dcutr(event)
                    ) => {
                        emit(json!({
                            "type":"dcutr_result",
                            "peer_id":event.remote_peer_id.to_string(),
                            "success":event.result.is_ok(),
                            "result":format!("{:?}",event.result)
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::Identify(identify::Event::Received { peer_id: remote, info, .. })
                    ) => {
                        swarm.behaviour_mut().autonat.probe_address(info.observed_addr.clone());
                        // Identify emits this address as NewExternalAddrCandidate. Do not
                        // mark an unverified observation as confirmed: doing so makes Swarm
                        // suppress the candidate event that DCUtR consumes for hole punching.
                        emit(json!({
                            "type":"identify_received",
                            "peer_id":remote.to_string(),
                            "observed_address":info.observed_addr.to_string(),
                            "listen_addresses":info.listen_addrs.iter().map(ToString::to_string).collect::<Vec<_>>()
                        }));
                    }
                    libp2p::swarm::SwarmEvent::NewExternalAddrCandidate { address } => {
                        // The Swarm has already delivered this candidate to behaviours
                        // (including DCUtR). Confirm it only after that delivery so this
                        // address remains available as a hole-punch candidate.
                        swarm.add_external_address(address.clone());
                        emit(json!({
                            "type":"external_addr_candidate",
                            "address":address.to_string()
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::Autonat(autonat::Event::StatusChanged { old, new })
                    ) => {
                        emit(json!({
                            "type":"autonat_status",
                            "old":format!("{old:?}"),
                            "new":format!("{new:?}")
                        }));
                    }
                    libp2p::swarm::SwarmEvent::Behaviour(
                        ProcessBehaviourEvent::Autonat(event)
                    ) => {
                        emit(json!({
                            "type":"autonat_probe_event",
                            "event":format!("{event:?}")
                        }));
                    }
                    _ => {}
                }
            }
        }
    }
}

fn tcp_port_for_ip(address: &str, ip: &str) -> Option<u16> {
    let prefix = format!("/ip4/{ip}/tcp/");
    address
        .strip_prefix(&prefix)?
        .split('/')
        .next()?
        .parse()
        .ok()
}

fn candidate_tcp_ports(
    peer: &PeerProcess,
    router_wan_ip: &str,
    observed_address: &str,
    private_listener: &str,
) -> Vec<u16> {
    let mut ports = peer
        .event_history()
        .iter()
        .filter(|event| event["type"] == "external_addr_candidate")
        .filter_map(|event| event["address"].as_str())
        .filter_map(|address| tcp_port_for_ip(address, router_wan_ip))
        .collect::<Vec<_>>();
    if let Some(port) = tcp_port_for_ip(observed_address, router_wan_ip) {
        ports.push(port);
    }
    if let Some(port) = private_listener
        .strip_prefix("/ip4/")
        .and_then(|address| address.split('/').next())
        .and_then(|internal_ip| tcp_port_for_ip(private_listener, internal_ip))
    {
        ports.push(port);
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn docker_ok(args: &[String]) -> Result<String> {
    let output = std::process::Command::new("timeout")
        .arg("30s")
        .arg("docker")
        .args(args)
        .output()
        .context("run Docker network integration command")?;
    if !output.status.success() {
        bail!(
            "docker {:?} failed: {}{}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

struct DockerNatTopology {
    networks: [String; 3],
    routers: [String; 2],
    relay_ip: &'static str,
    checker_ip: &'static str,
    probe_ip: &'static str,
    router_a_wan: &'static str,
    router_a_lan: &'static str,
    router_b_wan: &'static str,
    router_b_lan: &'static str,
}

impl DockerNatTopology {
    fn create() -> Result<Self> {
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let topology = Self {
            networks: [
                format!("thematrix-wan-{suffix}"),
                format!("thematrix-lan-a-{suffix}"),
                format!("thematrix-lan-b-{suffix}"),
            ],
            routers: [
                format!("thematrix-router-a-{suffix}"),
                format!("thematrix-router-b-{suffix}"),
            ],
            relay_ip: "172.29.10.10",
            checker_ip: "172.29.10.11",
            probe_ip: "172.29.10.12",
            router_a_wan: "172.29.10.2",
            router_a_lan: "172.29.11.1",
            router_b_wan: "172.29.10.3",
            router_b_lan: "172.29.12.1",
        };
        topology.setup()?;
        Ok(topology)
    }

    fn open_tcp_mapping(
        &self,
        router: &str,
        router_wan_ip: &str,
        external_port: u16,
        peer_lan_ip: &str,
        peer_listen_port: u16,
    ) -> Result<()> {
        let port = external_port.to_string();
        let listen_port = peer_listen_port.to_string();
        let target = format!("{peer_lan_ip}:{peer_listen_port}");
        docker_ok(&[
            "exec".to_owned(),
            router.to_owned(),
            "iptables".to_owned(),
            "-t".to_owned(),
            "nat".to_owned(),
            "-I".to_owned(),
            "PREROUTING".to_owned(),
            "1".to_owned(),
            "-i".to_owned(),
            "eth0".to_owned(),
            "-d".to_owned(),
            router_wan_ip.to_owned(),
            "-p".to_owned(),
            "tcp".to_owned(),
            "--dport".to_owned(),
            port.clone(),
            "-j".to_owned(),
            "DNAT".to_owned(),
            "--to-destination".to_owned(),
            target,
        ])?;
        docker_ok(&[
            "exec".to_owned(),
            router.to_owned(),
            "iptables".to_owned(),
            "-I".to_owned(),
            "FORWARD".to_owned(),
            "1".to_owned(),
            "-i".to_owned(),
            "eth0".to_owned(),
            "-o".to_owned(),
            "eth1".to_owned(),
            "-p".to_owned(),
            "tcp".to_owned(),
            "-d".to_owned(),
            peer_lan_ip.to_owned(),
            "--dport".to_owned(),
            listen_port,
            "-m".to_owned(),
            "conntrack".to_owned(),
            "--ctstate".to_owned(),
            "NEW".to_owned(),
            "--ctorigdst".to_owned(),
            router_wan_ip.to_owned(),
            "--ctorigdstport".to_owned(),
            port.clone(),
            "-j".to_owned(),
            "ACCEPT".to_owned(),
        ])?;
        Ok(())
    }

    fn setup(&self) -> Result<()> {
        let network_config = [
            ("172.29.10.0/24", "172.29.10.254"),
            ("172.29.11.0/24", "172.29.11.254"),
            ("172.29.12.0/24", "172.29.12.254"),
        ];
        for (network, (subnet, gateway)) in self.networks.iter().zip(network_config) {
            docker_ok(&[
                "network".to_owned(),
                "create".to_owned(),
                "--driver".to_owned(),
                "bridge".to_owned(),
                "--subnet".to_owned(),
                subnet.to_owned(),
                "--gateway".to_owned(),
                gateway.to_owned(),
                network.clone(),
            ])?;
        }

        let router_image = std::env::var("THEMATRIX_NAT_ROUTER_IMAGE")
            .context("Docker NAT-router image is not configured")?;
        for (router, wan_ip, lan_network, lan_ip) in [
            (&self.routers[0], self.router_a_wan, &self.networks[1], self.router_a_lan),
            (&self.routers[1], self.router_b_wan, &self.networks[2], self.router_b_lan),
        ] {
            docker_ok(&[
                "run".to_owned(),
                "-d".to_owned(),
                "--name".to_owned(),
                router.clone(),
                "--network".to_owned(),
                self.networks[0].clone(),
                "--ip".to_owned(),
                wan_ip.to_owned(),
                "--cap-add".to_owned(),
                "NET_ADMIN".to_owned(),
                "--sysctl".to_owned(),
                "net.ipv4.ip_forward=1".to_owned(),
                router_image.clone(),
            ])?;
            docker_ok(&[
                "network".to_owned(), "connect".to_owned(),
                "--ip".to_owned(), lan_ip.to_owned(),
                lan_network.clone(), router.clone(),
            ])?;
        }

        for router in &self.routers {
            let mut ready = false;
            for _ in 0..100 {
                let status = std::process::Command::new("timeout")
                    .args(["5s", "docker", "exec", router, "test", "-f", "/tmp/thematrix-nat-ready"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .context("check NAT router initialization")?;
                if status.success() {
                    ready = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !ready {
                bail!("NAT router {router} did not initialize its forwarding rules");
            }
        }
        Ok(())
    }
}

impl Drop for DockerNatTopology {
    fn drop(&mut self) {
        for router in &self.routers {
            let _ = std::process::Command::new("timeout")
                .args(["10s", "docker", "rm", "-f", router])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        for network in &self.networks {
            let _ = std::process::Command::new("timeout")
                .args(["10s", "docker", "network", "rm", network])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn restrictive_nat_without_inbound_mappings_keeps_relay_connectivity() -> Result<()> {
    eprintln!("[p2p] restrictive-NAT relay-fallback scenario: starting");
    if std::env::var_os("THEMATRIX_P2P_TEST_DOCKER_IMAGE").is_none()
        || std::env::var_os("THEMATRIX_NAT_ROUTER_IMAGE").is_none()
    {
        eprintln!("skipping Docker NAT integration: CI container images are not configured");
        return Ok(());
    }

    let topology = DockerNatTopology::create()?;
    eprintln!("[p2p] restrictive-NAT router topology is ready");
    let mut relay_peer = PeerProcess::spawn_docker(
        "relay", &topology.networks[0], topology.relay_ip, None, None,
        Some(topology.relay_ip), &[],
    ).await?;
    let relay_ready = relay_peer.wait_for(Duration::from_secs(20), |event| event["type"] == "ready").await?;
    eprintln!("[p2p] restrictive-NAT relay process ready");
    let relay_address = relay_ready["tcp_address"].as_str().context("relay address missing")?.to_owned();

    let mut peer_a = PeerProcess::spawn_docker(
        "peer", &topology.networks[1], "172.29.11.10",
        Some(topology.router_a_lan), Some(&relay_address), None, &[],
    ).await?;
    let ready_a = peer_a.wait_for(Duration::from_secs(20), |event| event["type"] == "ready").await?;
    peer_a.wait_for_or_history(Duration::from_secs(45), |event| event["type"] == "reservation_accepted").await
        .with_context(|| format!(
            "restrictive-NAT peer A did not reserve the relay; peer_events={:?}; relay_events={:?}",
            peer_a.event_history(),
            relay_peer.event_history(),
        ))?;

    let mut peer_b = PeerProcess::spawn_docker(
        "peer", &topology.networks[2], "172.29.12.10",
        Some(topology.router_b_lan), Some(&relay_address), None, &[],
    ).await?;
    let ready_b = peer_b.wait_for(Duration::from_secs(20), |event| event["type"] == "ready").await?;
    peer_b.wait_for_or_history(Duration::from_secs(45), |event| event["type"] == "reservation_accepted").await
        .with_context(|| format!(
            "restrictive-NAT peer B did not reserve the relay; peer_events={:?}; relay_events={:?}",
            peer_b.event_history(),
            relay_peer.event_history(),
        ))?;
    eprintln!("[p2p] restrictive-NAT peers have relay reservations");

    let circuit_address = format!(
        "{}/p2p-circuit/p2p/{}",
        relay_address,
        ready_a["peer_id"].as_str().context("peer A Peer ID missing")?
    );
    peer_b.send(json!({"command":"dial","address":circuit_address})).await?;
    let relayed = peer_b.wait_for(Duration::from_secs(30), |event| {
        event["type"] == "connection_established"
            && event["peer_id"] == ready_a["peer_id"]
            && event["endpoint"].as_str().is_some_and(|endpoint| endpoint.contains("p2p-circuit"))
    }).await.context("restricted-NAT peers could not establish relay connectivity")?;
    assert!(relayed["endpoint"].as_str().unwrap_or_default().contains("p2p-circuit"));
    eprintln!("[p2p] restrictive-NAT relay circuit established");

    // No inbound DNAT mappings are installed on either router. This models a
    // restrictive endpoint-dependent filter: direct hole punching may be tried,
    // but the relayed path must remain usable when it cannot complete.
    let probe: std::result::Result<Result<(), anyhow::Error>, tokio::time::error::Elapsed> =
        timeout(Duration::from_secs(12), async {
        loop {
            tokio::select! {
                event = peer_a.next_event() => {
                    let event = event?;
                    if event["type"] == "connection_established"
                        && event["peer_id"] == ready_b["peer_id"]
                        && event["endpoint"].as_str().is_some_and(|endpoint| !endpoint.contains("p2p-circuit")) {
                        bail!("direct connection unexpectedly succeeded without an inbound NAT mapping: {event}");
                    }
                    if event["type"] == "dcutr_result" && event["peer_id"] == ready_b["peer_id"] && event["success"] == true {
                        bail!("DCUtR unexpectedly succeeded without an inbound NAT mapping: {event}");
                    }
                }
                event = peer_b.next_event() => {
                    let event = event?;
                    if event["type"] == "connection_established"
                        && event["peer_id"] == ready_a["peer_id"]
                        && event["endpoint"].as_str().is_some_and(|endpoint| !endpoint.contains("p2p-circuit")) {
                        bail!("direct connection unexpectedly succeeded without an inbound NAT mapping: {event}");
                    }
                    if event["type"] == "dcutr_result" && event["peer_id"] == ready_a["peer_id"] && event["success"] == true {
                        bail!("DCUtR unexpectedly succeeded without an inbound NAT mapping: {event}");
                    }
                }
            }
        }
    }).await;
    assert!(probe.is_err(), "expected the direct-upgrade observation window to expire while relay remains active");
    eprintln!("[p2p] restrictive-NAT direct-upgrade window expired; validating relay data path");

    peer_b.send(json!({"command":"request","peer_id":ready_a["peer_id"]})).await?;
    let response = peer_b.wait_for(Duration::from_secs(15), |event| {
        event["type"] == "file_response_received" && event["transfer_id"] == "quic-protocol-probe"
    }).await.context("relay fallback did not carry a file-transfer request after direct traversal failed")?;
    assert!(response["error"].is_null());
    assert_eq!(response["chunk_count"], 1);
    eprintln!("[p2p] restrictive-NAT relay request/response passed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nat_traversal_between_two_isolated_lans_upgrades_from_relay_to_direct() -> Result<()> {
    eprintln!("[p2p] dual-LAN cone-NAT/DCUtR scenario: starting");
    if std::env::var_os("THEMATRIX_P2P_TEST_DOCKER_IMAGE").is_none()
        || std::env::var_os("THEMATRIX_NAT_ROUTER_IMAGE").is_none()
    {
        eprintln!("skipping Docker NAT integration: CI container images are not configured");
        return Ok(());
    }

    let topology = DockerNatTopology::create()?;
    eprintln!("[p2p] dual-LAN router topology is ready");
    let mut relay_peer = PeerProcess::spawn_docker(
        "relay",
        &topology.networks[0],
        topology.relay_ip,
        None,
        None,
        Some(topology.relay_ip),
        &[],
    ).await?;
    let relay_ready = relay_peer.wait_for(Duration::from_secs(20), |event| event["type"] == "ready").await.context("relay process did not become ready")?;
    let relay_address = relay_ready["tcp_address"]
        .as_str().context("relay address missing")?.to_owned();
    eprintln!("[p2p] dual-LAN relay process ready");

    let mut nat_checker = PeerProcess::spawn_docker(
        "peer",
        &topology.networks[0],
        topology.checker_ip,
        None,
        None,
        Some(topology.checker_ip),
        &[],
    ).await?;
    let checker_ready = nat_checker.wait_for(Duration::from_secs(20), |event| event["type"] == "ready").await.context("AutoNAT checker process did not become ready")?;
    let checker_address = checker_ready["tcp_address"]
        .as_str().context("AutoNAT checker address missing")?.to_owned();

    let mut peer_a = PeerProcess::spawn_docker(
        "peer",
        &topology.networks[1],
        "172.29.11.10",
        Some(topology.router_a_lan),
        Some(&relay_address),
        None,
        &[],
    ).await?;
    let ready_a = peer_a.wait_for(Duration::from_secs(20), |event| event["type"] == "ready").await.context("private peer A did not become ready")?;
    let reservation_a = match peer_a.wait_for_or_history(Duration::from_secs(45), |event| event["type"] == "reservation_accepted").await {
        Ok(event) => event,
        Err(error) => bail!(
            "private peer A did not obtain a relay reservation: {error:#}; peer_events={:?}; relay_events={:?}; relay_ready={}",
            peer_a.event_history(),
            relay_peer.event_history(),
            relay_ready
        ),
    };
    assert_eq!(reservation_a["relay_peer_id"], relay_ready["peer_id"]);

    let mut peer_b = PeerProcess::spawn_docker(
        "peer",
        &topology.networks[2],
        "172.29.12.10",
        Some(topology.router_b_lan),
        Some(&relay_address),
        None,
        &[],
    ).await?;
    let ready_b = peer_b.wait_for(Duration::from_secs(20), |event| event["type"] == "ready").await.context("private peer B did not become ready")?;
    let reservation_b = peer_b.wait_for_or_history(Duration::from_secs(45), |event| event["type"] == "reservation_accepted").await.context("private peer B did not obtain a relay reservation")?;
    assert_eq!(reservation_b["relay_peer_id"], relay_ready["peer_id"]);
    eprintln!("[p2p] both isolated-LAN peers have relay reservations");

    // Establish outbound sessions from both private LANs to the WAN checker.
    // Its Identify view must contain their private listener addresses. Use a
    // second, unconnected WAN process for direct probes so an existing
    // Identify connection cannot short-circuit the dial as already connected.
    peer_a.send(json!({"command":"dial","address":checker_address})).await?;
    let observed_a = nat_checker.wait_for(Duration::from_secs(20), |event| {
        event["type"] == "identify_received" && event["peer_id"] == ready_a["peer_id"]
    }).await.context("WAN checker did not observe private peer A")?;
    let private_lan_address_a = observed_a["listen_addresses"].as_array()
        .and_then(|addresses| addresses.iter().filter_map(Value::as_str)
            .find(|address| address.starts_with("/ip4/172.29.11.10/tcp/")))
        .context("peer A did not advertise its private-LAN TCP listener")?;
    let unreachable_address_a = with_peer_component(
        private_lan_address_a,
        ready_a["peer_id"].as_str().context("peer A Peer ID missing")?
            .parse::<libp2p::PeerId>()?,
    );

    peer_b.send(json!({"command":"dial","address":checker_address})).await?;
    let observed_b = nat_checker.wait_for(Duration::from_secs(20), |event| {
        event["type"] == "identify_received" && event["peer_id"] == ready_b["peer_id"]
    }).await.context("WAN checker did not observe private peer B")?;
    let private_lan_address_b = observed_b["listen_addresses"].as_array()
        .and_then(|addresses| addresses.iter().filter_map(Value::as_str)
            .find(|address| address.starts_with("/ip4/172.29.12.10/tcp/")))
        .context("peer B did not advertise its private-LAN TCP listener")?;
    let unreachable_address_b = with_peer_component(
        private_lan_address_b,
        ready_b["peer_id"].as_str().context("peer B Peer ID missing")?
            .parse::<libp2p::PeerId>()?,
    );

    let mut wan_probe = PeerProcess::spawn_docker(
        "peer",
        &topology.networks[0],
        topology.probe_ip,
        None,
        None,
        None,
        &[
            ("172.29.11.0/24", topology.router_a_wan),
            ("172.29.12.0/24", topology.router_b_wan),
        ],
    ).await?;
    wan_probe.wait_for(Duration::from_secs(20), |event| event["type"] == "ready")
        .await.context("WAN direct-probe process did not become ready")?;

    wan_probe.send(json!({"command":"dial","address":unreachable_address_a})).await?;
    let direct_probe_a = wan_probe.wait_for(Duration::from_secs(10), |event| {
        (event["type"] == "dial_failed" || event["type"] == "connection_established")
            && event["peer_id"] == ready_a["peer_id"]
    }).await.context("WAN direct-probe process received no result for peer A")?;
    assert_eq!(
        direct_probe_a["type"],
        "dial_failed",
        "WAN peer unexpectedly reached peer A's private-LAN listener: {direct_probe_a}"
    );
    assert!(direct_probe_a["error"].is_string());

    wan_probe.send(json!({"command":"dial","address":unreachable_address_b})).await?;
    let direct_probe_b = wan_probe.wait_for(Duration::from_secs(10), |event| {
        (event["type"] == "dial_failed" || event["type"] == "connection_established")
            && event["peer_id"] == ready_b["peer_id"]
    }).await.context("WAN direct-probe process received no result for peer B")?;
    assert_eq!(
        direct_probe_b["type"],
        "dial_failed",
        "WAN peer unexpectedly reached peer B's private-LAN listener: {direct_probe_b}"
    );
    assert!(direct_probe_b["error"].is_string());

    // Drain Identify/candidate events emitted while the outbound checker
    // sessions were being established. Those observations give us the
    // external TCP ports opened by each cone-NAT mapping.
    peer_a.drain_events(Duration::from_millis(300)).await?;
    peer_b.drain_events(Duration::from_millis(300)).await?;

    let ports_a = candidate_tcp_ports(
        &peer_a,
        topology.router_a_wan,
        observed_a["observed_address"].as_str().context("peer A observed address missing")?,
        private_lan_address_a,
    );
    let ports_b = candidate_tcp_ports(
        &peer_b,
        topology.router_b_wan,
        observed_b["observed_address"].as_str().context("peer B observed address missing")?,
        private_lan_address_b,
    );
    let peer_a_listen_port = tcp_port_for_ip(private_lan_address_a, "172.29.11.10")
        .context("peer A private TCP listener port missing")?;
    let peer_b_listen_port = tcp_port_for_ip(private_lan_address_b, "172.29.12.10")
        .context("peer B private TCP listener port missing")?;

    for port in ports_a {
        topology.open_tcp_mapping(
            &topology.routers[0],
            topology.router_a_wan,
            port,
            "172.29.11.10",
            peer_a_listen_port,
        )?;
    }
    for port in ports_b {
        topology.open_tcp_mapping(
            &topology.routers[1],
            topology.router_b_wan,
            port,
            "172.29.12.10",
            peer_b_listen_port,
        )?;
    }

    let circuit_address = format!(
        "{}/p2p-circuit/p2p/{}",
        relay_address,
        ready_a["peer_id"].as_str().context("NAT peer A Peer ID missing")?
    );
    peer_b.send(json!({"command":"dial","address":circuit_address})).await?;
    let relayed = peer_b.wait_for(Duration::from_secs(30), |event| {
        event["type"] == "connection_established"
            && event["peer_id"] == ready_a["peer_id"]
            && event["endpoint"].as_str().is_some_and(|endpoint| endpoint.contains("p2p-circuit"))
    }).await.context("private peer B could not establish the relay circuit to peer A")?;
    assert!(relayed["endpoint"].as_str().unwrap_or_default().contains("p2p-circuit"));
    eprintln!("[p2p] dual-LAN relay circuit established; probing DCUtR");

    let mut peer_a_recent_events = Vec::<Value>::new();
    let mut peer_b_recent_events = Vec::<Value>::new();
    let mut peer_a_candidates = Vec::<Value>::new();
    let mut peer_b_candidates = Vec::<Value>::new();
    let mut peer_a_dial_failures = Vec::<Value>::new();
    let mut peer_b_dial_failures = Vec::<Value>::new();
    let mut peer_a_identify = Vec::<Value>::new();
    let mut peer_b_identify = Vec::<Value>::new();
    let mut dcutr_results = Vec::<Value>::new();
    let dcutr_attempt = timeout(Duration::from_secs(60), async {
        let mut dcutr_succeeded = false;
        let mut direct_connection = false;
        loop {
            tokio::select! {
                event = peer_a.next_event() => {
                    let event = event?;
                    if event["type"] == "dcutr_result" {
                        dcutr_results.push(json!({"peer":"a","event":event.clone()}));
                        if dcutr_results.len() > 12 {
                            dcutr_results.remove(0);
                        }
                    }
                    if event["type"] == "external_addr_candidate" {
                        peer_a_candidates.push(event.clone());
                    }
                    if event["type"] == "dial_failed" {
                        peer_a_dial_failures.push(event.clone());
                    }
                    if event["type"] == "identify_received" {
                        peer_a_identify.push(event.clone());
                    }
                    if event["type"] != "autonat_probe_event" {
                        if peer_a_recent_events.len() == 20 {
                            peer_a_recent_events.remove(0);
                        }
                        peer_a_recent_events.push(event.clone());
                    }
                    if event["type"] == "dcutr_result"
                        && event["peer_id"] == ready_b["peer_id"]
                        && event["success"] == true {
                        dcutr_succeeded = true;
                    }
                    if event["type"] == "connection_established"
                        && event["peer_id"] == ready_b["peer_id"]
                        && event["endpoint"].as_str().is_some_and(|endpoint| !endpoint.contains("p2p-circuit")) {
                        direct_connection = true;
                    }
                }
                event = peer_b.next_event() => {
                    let event = event?;
                    if event["type"] == "dcutr_result" {
                        dcutr_results.push(json!({"peer":"b","event":event.clone()}));
                        if dcutr_results.len() > 12 {
                            dcutr_results.remove(0);
                        }
                    }
                    if event["type"] == "external_addr_candidate" {
                        peer_b_candidates.push(event.clone());
                    }
                    if event["type"] == "dial_failed" {
                        peer_b_dial_failures.push(event.clone());
                    }
                    if event["type"] == "identify_received" {
                        peer_b_identify.push(event.clone());
                    }
                    if event["type"] != "autonat_probe_event" {
                        if peer_b_recent_events.len() == 20 {
                            peer_b_recent_events.remove(0);
                        }
                        peer_b_recent_events.push(event.clone());
                    }
                    if event["type"] == "dcutr_result"
                        && event["peer_id"] == ready_a["peer_id"]
                        && event["success"] == true {
                        dcutr_succeeded = true;
                    }
                    if event["type"] == "connection_established"
                        && event["peer_id"] == ready_a["peer_id"]
                        && event["endpoint"].as_str().is_some_and(|endpoint| !endpoint.contains("p2p-circuit")) {
                        direct_connection = true;
                    }
                }
            }
            if dcutr_succeeded && direct_connection {
                return Ok::<(), anyhow::Error>(());
            }
        }
    }).await;
    match dcutr_attempt {
        Ok(result) => { result?; eprintln!("[p2p] dual-LAN DCUtR upgraded relay connection to direct"); },
        Err(_) => bail!(
            "DCUtR did not upgrade the connection across isolated NATs within 60s; peer_a_recent_events={:?}; peer_b_recent_events={:?}; peer_a_candidates={:?}; peer_b_candidates={:?}; peer_a_dial_failures={:?}; peer_b_dial_failures={:?}; peer_a_identify={:?}; peer_b_identify={:?}; dcutr_results={:?}",
            peer_a_recent_events,
            peer_b_recent_events,
            peer_a_candidates,
            peer_b_candidates,
            peer_a_dial_failures,
            peer_b_dial_failures,
            peer_a_identify,
            peer_b_identify,
            dcutr_results
        ),
    }
    peer_b.send(json!({"command":"request","peer_id":ready_a["peer_id"]})).await?;
    let response = peer_b.wait_for(Duration::from_secs(20), |event| {
        event["type"] == "file_response_received"
            && event["transfer_id"] == "quic-protocol-probe"
    }).await?;
    assert!(response["error"].is_null());
    assert_eq!(response["chunk_count"], 1);
    assert_eq!(response["chunk_index"], 0);
    assert_eq!(response["ciphertext_b64"], "cHJvYmUtY2lwaGVydGV4dA==");
    eprintln!("[p2p] dual-LAN transfer over upgraded connection passed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_member_gate_rejects_unknown_peers_and_accepts_admitted_room_peers() -> Result<()> {
    eprintln!("[p2p] room-member relay admission scenario: starting");
    let mut relay = PeerProcess::spawn("restricted-relay", None).await?;
    let relay_ready = relay.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    assert_eq!(relay_ready["admission_enabled"], true, "restricted relay must have its admission behaviour enabled");
    assert_eq!(relay_ready["allowed_peer_count"], 0, "restricted relay must start with an empty allow-list");
    eprintln!(
        "[p2p] restricted relay admission enabled={}, pre-admitted peers={}",
        relay_ready["admission_enabled"], relay_ready["allowed_peer_count"]
    );

    let mut client = PeerProcess::spawn("peer", None).await?;
    let client_ready = client.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let relay_address = relay_ready["tcp_address"].as_str()
        .context("restricted relay TCP address missing")?.to_owned();

    client.send(json!({"command":"dial","address":relay_address})).await?;
    let denied: Value = timeout(Duration::from_secs(15), async {
        loop {
            tokio::select! {
                event = relay.next_event() => {
                    let event = event?;
                    if event["type"] == "incoming_connection_failed" {
                        return Ok::<Value, anyhow::Error>(event);
                    }
                    if event["type"] == "connection_established"
                        && event["peer_id"] == client_ready["peer_id"] {
                        bail!("restricted relay accepted an unadmitted peer: {event}");
                    }
                }
                event = client.next_event() => {
                    let event = event?;
                    if event["type"] == "dial_failed"
                        && event["peer_id"] == relay_ready["peer_id"] {
                        return Ok::<Value, anyhow::Error>(event);
                    }
                    // The dialer can observe its side completing Noise while
                    // the listener is still applying the inbound behaviour's
                    // ConnectionDenied result. Continue waiting for the listener
                    // rejection or resulting close.
                    if event["type"] == "connection_closed"
                        && event["peer_id"] == relay_ready["peer_id"] {
                        return Ok::<Value, anyhow::Error>(event);
                    }
                }
            }
        }
    }).await.context("restricted relay should reject a peer that has not been admitted")??;
    assert!(
        denied["error"].is_string()
            || denied["cause"].is_string()
            || denied["type"] == "connection_closed",
        "denied dial should report a connection rejection: {denied}"
    );
    eprintln!("[p2p] unadmitted peer was denied");

    relay.send(json!({
        "command":"allow_peer",
        "peer_id":client_ready["peer_id"]
    })).await?;
    client.send(json!({"command":"dial","address":relay_address})).await?;
    let established = client.wait_for(Duration::from_secs(15), |event| {
        event["type"] == "connection_established"
            && event["peer_id"] == relay_ready["peer_id"]
    }).await.context("restricted relay should accept a peer after operator/room admission")?;
    assert_eq!(established["peer_id"], relay_ready["peer_id"]);
    eprintln!("[p2p] admitted room peer connected to restricted relay");

    relay.send(json!({"command":"stop"})).await?;
    client.send(json!({"command":"stop"})).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn persistent_provider_is_reannounced_after_process_restart() -> Result<()> {
    eprintln!("[p2p] Kademlia provider restart scenario: starting");
    let data_dir = std::env::temp_dir().join(format!("thematrix-provider-restart-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&data_dir).await?;
    let identity_path = data_dir.join("provider-identity.key");
    let identity = Keypair::generate_ed25519();
    tokio::fs::write(&identity_path, identity.to_protobuf_encoding()?).await?;
    let identity_path = identity_path.to_string_lossy().into_owned();
    let provider_key = hex::encode(Sha256::digest(b"restored-provider-record-v3"));

    let mut provider = PeerProcess::spawn_with_provider_state(
        "peer",
        None,
        Some(&identity_path),
        Some(&provider_key),
        None,
    ).await?;
    let first_announce = provider.wait_for(Duration::from_secs(15), |event| event["type"] == "provider_announce_started").await?;
    let first_ready = provider.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    assert_eq!(first_announce["key"], provider_key);

    // Kill the provider process to model an unclean shutdown. The restart
    // must recover its persisted identity and provider record independently
    // of any graceful worker-shutdown path.
    provider.child.start_kill().context("terminate provider process before restart")?;
    let exit = timeout(Duration::from_secs(5), provider.child.wait())
        .await
        .context("provider child did not exit after termination")??;
    assert!(!exit.success(), "provider child should have been terminated before restart: {exit}");
    drop(provider);

    let mut restarted = PeerProcess::spawn_with_provider_state(
        "peer",
        None,
        Some(&identity_path),
        Some(&provider_key),
        None,
    ).await?;
    let reannounce = restarted.wait_for(Duration::from_secs(15), |event| event["type"] == "provider_announce_started").await?;
    let restarted_ready = restarted.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    assert_eq!(restarted_ready["peer_id"], first_ready["peer_id"], "persisted identity must retain its Peer ID");
    assert_eq!(reannounce["key"], provider_key);
    eprintln!("[p2p] provider restarted with the same Peer ID and reannounced");

    let mut consumer = PeerProcess::spawn("peer", None).await?;
    consumer.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    consumer.send(json!({
        "command":"find_provider",
        "address":restarted_ready["tcp_address"],
        "key":provider_key
    })).await?;
    let found = consumer.wait_for(Duration::from_secs(30), |event| {
        event["type"] == "providers_found"
            && event["key"] == provider_key
            && event["providers"].as_array().is_some_and(|providers| {
                providers.iter().any(|provider| provider == &restarted_ready["peer_id"])
            })
    }).await?;
    assert!(found["providers"].as_array().is_some_and(|providers| {
        providers.iter().any(|provider| provider == &restarted_ready["peer_id"])
    }));
    eprintln!("[p2p] fresh process rediscovered the restarted provider");

    restarted.send(json!({"command":"stop"})).await?;
    consumer.send(json!({"command":"stop"})).await?;
    let _ = tokio::fs::remove_dir_all(data_dir).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_processes_establish_a_direct_quic_connection() -> Result<()> {
    let mut listener = PeerProcess::spawn("peer", None).await?;
    let mut dialer = PeerProcess::spawn("peer", None).await?;
    let listener_ready = listener.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let dialer_ready = dialer.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;

    assert_ne!(listener_ready["pid"], dialer_ready["pid"], "peers must run as separate OS processes");
    let quic_address = listener_ready["quic_address"]
        .as_str().context("listener QUIC address missing")?.to_owned();
    dialer.send(json!({"command":"dial","address":quic_address})).await?;

    let connection = dialer.wait_for(Duration::from_secs(20), |event| {
        event["type"] == "connection_established"
            && event["peer_id"] == listener_ready["peer_id"]
            && event["endpoint"].as_str().is_some_and(|endpoint| endpoint.contains("quic-v1"))
    }).await?;

    assert!(connection["endpoint"].as_str().unwrap_or_default().contains("quic-v1"));

    dialer.send(json!({
        "command":"request",
        "peer_id":listener_ready["peer_id"]
    })).await?;
    let response = dialer.wait_for(Duration::from_secs(15), |event| {
        event["type"] == "file_response_received"
            && event["transfer_id"] == "quic-protocol-probe"
    }).await?;
    assert!(response["error"].is_null());
    assert_eq!(response["chunk_count"], 1);
    assert_eq!(response["chunk_index"], 0);
    assert_eq!(response["ciphertext_b64"], "cHJvYmUtY2lwaGVydGV4dA==");

    dialer.send(json!({
        "command":"request_many",
        "peer_id":listener_ready["peer_id"]
    })).await?;
    let multi = dialer.wait_for(Duration::from_secs(20), |event| {
        event["type"] == "file_response_received"
            && event["transfer_id"] == "quic-multi-chunk-probe"
    }).await?;
    let payload: Vec<u8> = (0..PROBE_MULTI_CHUNK_BYTES)
        .map(|index| (index % 251) as u8)
        .collect();
    assert!(multi["error"].is_null());
    assert_eq!(multi["chunk_count"], 3);
    assert_eq!(multi["chunk_indices"], json!([0, 1, 2]));
    assert_eq!(multi["chunk_lengths"], json!([
        PROBE_CHUNK_SIZE + PROBE_GCM_TAG_LEN,
        PROBE_CHUNK_SIZE + PROBE_GCM_TAG_LEN,
        PROBE_MULTI_CHUNK_BYTES - 2 * PROBE_CHUNK_SIZE + PROBE_GCM_TAG_LEN
    ]));
    let expected_digest = hex::encode(Sha256::digest(&payload));
    assert_eq!(multi["sha256"], expected_digest);
    let mut reconstructed = Vec::new();
    for chunk in multi["chunks"].as_array().context("encrypted QUIC chunk list missing")? {
        let index = chunk["index"].as_u64().context("chunk index missing")? as u32;
        let ciphertext = STANDARD.decode(
            chunk["ciphertext_b64"].as_str().context("chunk ciphertext missing")?
        )?;
        let start = index as usize * PROBE_CHUNK_SIZE;
        let plaintext_len = PROBE_CHUNK_SIZE.min(PROBE_MULTI_CHUNK_BYTES - start);
        let plaintext = decrypt_probe_chunk(
            "quic-multi-chunk-probe",
            PROBE_MULTI_CHUNK_BYTES,
            3,
            &expected_digest,
            index,
            &ciphertext,
            plaintext_len,
        )?;
        reconstructed.extend_from_slice(&plaintext);
    }
    assert_eq!(reconstructed, payload, "authenticated QUIC chunks must reconstruct the original plaintext");
    assert_eq!(hex::encode(Sha256::digest(&reconstructed)), expected_digest);

    let mut tampered = STANDARD.decode(
        multi["chunks"][0]["ciphertext_b64"].as_str().context("first ciphertext missing")?
    )?;
    tampered[0] ^= 0x01;
    assert!(
        decrypt_probe_chunk(
            "quic-multi-chunk-probe",
            PROBE_MULTI_CHUNK_BYTES,
            3,
            &expected_digest,
            0,
            &tampered,
            PROBE_CHUNK_SIZE,
        ).is_err(),
        "modified ciphertext must fail AES-256-GCM authentication"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identify_push_retains_peer_with_default_ten_second_idle_timeout() -> Result<()> {
    let mut listener = PeerProcess::spawn("peer", None).await?;
    let mut dialer = PeerProcess::spawn("peer", None).await?;
    let listener_ready = listener.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let dialer_ready = dialer.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let address = listener_ready["tcp_address"]
        .as_str().context("legacy peer TCP address missing")?.to_owned();

    dialer.send(json!({"command":"dial","address":address})).await?;
    dialer.wait_for(Duration::from_secs(15), |event| {
        event["type"] == "connection_established" && event["peer_id"] == listener_ready["peer_id"]
    }).await?;
    listener.wait_for(Duration::from_secs(15), |event| {
        event["type"] == "connection_established" && event["peer_id"] == dialer_ready["peer_id"]
    }).await?;

    dialer.send(json!({"command":"enable_identify_push"})).await?;
    dialer.wait_for(Duration::from_secs(5), |event| event["type"] == "identify_push_enabled").await?;
    dialer.wait_for(Duration::from_secs(8), |event| event["type"] == "identify_push_sent").await?;

    let dialer_id = dialer_ready["peer_id"].as_str().context("dialer Peer ID missing")?;
    let listener_id = listener_ready["peer_id"].as_str().context("listener Peer ID missing")?;
    let (listener_result, dialer_result) = tokio::join!(
        listener.assert_no_connection_close_for(dialer_id, Duration::from_secs(25)),
        dialer.assert_no_connection_close_for(listener_id, Duration::from_secs(25)),
    );
    listener_result?;
    dialer_result?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_processes_establish_direct_ipv6_quic() -> Result<()> {
    let mut listener = PeerProcess::spawn_ipv6("peer").await?;
    let mut dialer = PeerProcess::spawn_ipv6("peer").await?;
    let listener_ready = listener.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let dialer_ready = dialer.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    assert_ne!(listener_ready["pid"], dialer_ready["pid"]);

    let quic_address = listener_ready["quic_address"]
        .as_str().context("IPv6 listener QUIC address missing")?.to_owned();
    assert!(quic_address.starts_with("/ip6/::1/udp/"));
    dialer.send(json!({"command":"dial","address":quic_address})).await?;
    let connection = dialer.wait_for(Duration::from_secs(20), |event| {
        event["type"] == "connection_established"
            && event["peer_id"] == listener_ready["peer_id"]
            && event["endpoint"].as_str().is_some_and(|endpoint| endpoint.contains("quic-v1") && endpoint.contains("ip6"))
    }).await.context("independent processes could not establish IPv6 QUIC")?;
    assert!(connection["endpoint"].as_str().unwrap_or_default().contains("ip6"));
    Ok(())
}


#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn production_workers_restart_resume_and_reseed_across_processes() -> Result<()> {
    eprintln!("[p2p] production worker process restart/resume/reseed scenario: starting");
    let root = std::env::temp_dir()
        .join(format!("thematrix-production-process-{}", uuid::Uuid::new_v4()));
    let provider_data = root.join("provider-data");
    let provider_downloads = root.join("provider-downloads");
    let receiver_data = root.join("receiver-data");
    let receiver_downloads = root.join("receiver-downloads");
    let third_data = root.join("third-data");
    let third_downloads = root.join("third-downloads");
    let source_path = root.join("source.bin");
    for path in [&provider_data, &provider_downloads, &receiver_data, &receiver_downloads, &third_data, &third_downloads] {
        tokio::fs::create_dir_all(path).await?;
    }

    // The process-test feature lowers the durable checkpoint interval to 48 KiB.
    // The transfer itself still goes through the production v3 scheduler, disk
    // resume store, authenticated receive path, final verifier, and seed journal.
    let total_bytes: usize = 8 * 1024 * 1024 + 137;
    let total_chunks = total_bytes.div_ceil(PROBE_CHUNK_SIZE) as u32;
    let transfer_id = format!("process-restart-{}", uuid::Uuid::new_v4());
    let mut source = tokio::fs::File::create(&source_path).await?;
    let mut hasher = Sha256::new();
    for offset in (0..total_bytes).step_by(PROBE_CHUNK_SIZE) {
        let length = PROBE_CHUNK_SIZE.min(total_bytes - offset);
        let chunk = (0..length)
            .map(|index| ((offset + index) % 251) as u8)
            .collect::<Vec<_>>();
        hasher.update(&chunk);
        tokio::io::AsyncWriteExt::write_all(&mut source, &chunk).await?;
    }
    source.sync_all().await?;
    let digest = hex::encode(hasher.finalize());
    let offer = json!({
        "protocol_version": 3,
        "transfer_id": transfer_id,
        "origin_room_id": null,
        "filename": "production-restart-resume.bin",
        "total_bytes": total_bytes as u64,
        "encrypted_bytes": total_bytes as u64 + u64::from(total_chunks) * PROBE_GCM_TAG_LEN as u64,
        "total_chunks": total_chunks,
        "sha256": digest,
        "key_b64": STANDARD.encode(PROBE_TRANSFER_KEY),
        "nonce_b64": STANDARD.encode(PROBE_NONCE_PREFIX),
        "capability_b64": STANDARD.encode([0x39_u8; 32])
    });
    let transfer_id = offer["transfer_id"].as_str().context("transfer ID missing")?.to_owned();
    let resume_suffix = hex::encode(Sha256::digest(transfer_id.as_bytes()));
    let resume_metadata = receiver_downloads.join(format!(".thematrix-{resume_suffix}.resume.json"));

    let mut provider = ProductionWorkerProcess::spawn(&provider_data, &provider_downloads).await?;
    let provider_ready = provider.wait_for(Duration::from_secs(30), |event| event["type"] == "ready").await?;
    assert_ne!(provider_ready["peer_id"], Value::Null);
    provider.send(json!({
        "command":"seed",
        "offer":offer,
        "plaintext_path":source_path
    })).await?;
    provider.wait_for(Duration::from_secs(60), |event| {
        event["type"] == "seed_registered" && event["transfer_id"] == transfer_id
    }).await.context("production worker did not register its encrypted provider snapshot")?;

    let mut receiver = ProductionWorkerProcess::spawn(&receiver_data, &receiver_downloads).await?;
    let receiver_ready = receiver.wait_for(Duration::from_secs(30), |event| event["type"] == "ready").await?;
    receiver.send(json!({
        "command":"bootstrap",
        "address":provider_ready["tcp_address"]
    })).await?;
    receiver.wait_for(Duration::from_secs(15), |event| event["type"] == "bootstrap_added").await?;
    // The production allow-list is bilateral: each offline worker must
    // explicitly admit its bootstrap peer before the TCP connection is accepted.
    provider.send(json!({
        "command":"bootstrap",
        "address":receiver_ready["tcp_address"]
    })).await?;
    provider.wait_for(Duration::from_secs(15), |event| event["type"] == "bootstrap_added").await?;
    receiver.send(json!({"command":"download","offer":offer})).await?;
    receiver.wait_for(Duration::from_secs(15), |event| event["type"] == "download_requested").await?;

    timeout(Duration::from_secs(180), async {
        loop {
            if tokio::fs::try_exists(&resume_metadata).await.unwrap_or(false) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }).await.context("production receiver never committed a durable partial-download checkpoint")?;
    let checkpoint: Value = serde_json::from_slice(&tokio::fs::read(&resume_metadata).await?)?;
    assert_eq!(checkpoint["transfer_id"], transfer_id);
    assert!(checkpoint["received_chunks_bits_b64"].as_str().is_some(), "checkpoint must contain the compact durable chunk bitmap");
    eprintln!("[p2p] production receiver committed a durable resume checkpoint; terminating process");

    // Abruptly terminate both OS processes. The provider must reconstruct its
    // seed from the encrypted provider catalogue; the receiver must reload its
    // persisted bitmap and continue without discarding already authenticated chunks.
    receiver.terminate().await?;
    provider.terminate().await?;

    let mut restarted_provider = ProductionWorkerProcess::spawn(&provider_data, &provider_downloads).await?;
    let restarted_provider_ready = restarted_provider.wait_for(Duration::from_secs(30), |event| event["type"] == "ready").await?;
    assert_eq!(restarted_provider_ready["peer_id"], provider_ready["peer_id"], "provider identity must survive an unclean process restart");
    restarted_provider.wait_for(Duration::from_secs(30), |event| {
        event["type"] == "seeded" && event["transfer_id"] == transfer_id
    }).await.context("provider catalogue did not restore the production seed after process restart")?;

    let mut restarted_receiver = ProductionWorkerProcess::spawn(&receiver_data, &receiver_downloads).await?;
    let restarted_receiver_ready = restarted_receiver.wait_for(Duration::from_secs(30), |event| event["type"] == "ready").await?;
    restarted_receiver.send(json!({
        "command":"bootstrap",
        "address":restarted_provider_ready["tcp_address"]
    })).await?;
    restarted_receiver.wait_for(Duration::from_secs(15), |event| event["type"] == "bootstrap_added").await?;
    restarted_receiver.send(json!({"command":"download","offer":offer})).await?;

    let mut observed_resume = false;
    let _completion = timeout(Duration::from_secs(300), async {
        loop {
            let event = restarted_receiver.next_event().await?;
            if event["type"] == "transfer"
                && event["transfer_id"] == transfer_id
                && event["phase"] == "transferring"
                && event["completed_bytes"].as_u64().unwrap_or(0) > 0
            {
                observed_resume = true;
            }
            if event["type"] == "transfer"
                && event["transfer_id"] == transfer_id
                && event["phase"] == "complete"
            {
                return Ok::<Value, anyhow::Error>(event);
            }
        }
    }).await.context("restarted production receiver did not finish the resumed transfer")??;
    assert!(observed_resume, "restarted worker should report already durable bytes before fetching the remainder");
    let installed = receiver_downloads.join("production-restart-resume.bin");
    let installed_bytes = tokio::fs::read(&installed).await?;
    assert_eq!(hex::encode(Sha256::digest(&installed_bytes)), digest,
        "restarted receiver must install bytes matching the advertised SHA-256");
    assert_eq!(tokio::fs::read(&installed).await?, {
        let mut bytes = Vec::with_capacity(total_bytes);
        for offset in 0..total_bytes {
            bytes.push((offset % 251) as u8);
        }
        bytes
    });

    restarted_receiver.send(json!({"command":"snapshot"})).await?;
    restarted_receiver.wait_for(Duration::from_secs(30), |event| {
        event["type"] == "seeded" && event["transfer_id"] == transfer_id
    }).await.context("completed production download was not automatically registered as a seed")?;

    // A third independent application process must discover and download the
    // completed receiver's newly generated provider snapshot.
    let mut third = ProductionWorkerProcess::spawn(&third_data, &third_downloads).await?;
    let third_ready = third.wait_for(Duration::from_secs(30), |event| event["type"] == "ready").await?;
    third.send(json!({
        "command":"bootstrap",
        "address":restarted_receiver_ready["tcp_address"]
    })).await?;
    third.wait_for(Duration::from_secs(15), |event| event["type"] == "bootstrap_added").await?;
    restarted_receiver.send(json!({
        "command":"bootstrap",
        "address":third_ready["tcp_address"]
    })).await?;
    restarted_receiver.wait_for(Duration::from_secs(15), |event| event["type"] == "bootstrap_added").await?;
    third.send(json!({"command":"download","offer":offer})).await?;
    third.wait_for(Duration::from_secs(300), |event| {
        event["type"] == "transfer"
            && event["transfer_id"] == transfer_id
            && event["phase"] == "complete"
    }).await.context("third production process could not download from the receiver's automatic seed")?;
    let third_installed = third_downloads.join("production-restart-resume.bin");
    let third_bytes = tokio::fs::read(&third_installed).await?;
    assert_eq!(hex::encode(Sha256::digest(&third_bytes)), digest,
        "third process must install bytes matching the advertised SHA-256");
    assert_eq!(third_bytes, tokio::fs::read(&installed).await?);

    restarted_receiver.shutdown().await?;
    restarted_provider.shutdown().await?;
    third.shutdown().await?;
    tokio::fs::remove_dir_all(root).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn independent_processes_recover_via_alternate_relay_after_active_relay_loss() -> Result<()> {
    let mut relay_a = PeerProcess::spawn("relay", None).await?;
    let ready_a = relay_a.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let address_a = ready_a["tcp_address"].as_str().context("first relay address missing")?.to_owned();
    let relay_a_id = ready_a["peer_id"].as_str().context("first relay Peer ID missing")?.to_owned();

    let mut relay_b = PeerProcess::spawn("relay", None).await?;
    let ready_b = relay_b.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let address_b = ready_b["tcp_address"].as_str().context("second relay address missing")?.to_owned();
    let relay_b_id = ready_b["peer_id"].as_str().context("second relay Peer ID missing")?.to_owned();
    assert_ne!(relay_a_id, relay_b_id);

    let mut private_peer = PeerProcess::spawn("peer", None).await?;
    let private_ready = private_peer.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let private_id = private_ready["peer_id"].as_str().context("private peer Peer ID missing")?.to_owned();

    let mut remote_peer = PeerProcess::spawn("peer", None).await?;
    remote_peer.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;

    private_peer.send(json!({"command":"reserve_relay","address":address_a})).await?;
    if let Err(error) = private_peer.wait_for_or_history(Duration::from_secs(45), |event| {
        event["type"] == "reservation_accepted" && event["relay_peer_id"] == relay_a_id
    }).await {
        bail!(
            "private peer did not reserve the primary relay: {error:#}; private_peer_events={:?}; relay_a_events={:?}; relay_b_events={:?}",
            private_peer.event_history(),
            relay_a.event_history(),
            relay_b.event_history(),
        );
    }
    private_peer.send(json!({"command":"reserve_relay","address":address_b})).await?;
    private_peer.wait_for_or_history(Duration::from_secs(45), |event| event["type"] == "reservation_accepted" && event["relay_peer_id"] == relay_b_id)
        .await.context("private peer did not retain an alternate relay reservation")?;

    // Preserve /p2p/<relay-id>: Circuit Relay v2 requires the relay Peer ID before /p2p-circuit.
    let circuit_a = format!("{address_a}/p2p-circuit/p2p/{private_id}");
    remote_peer.send(json!({"command":"dial","address":circuit_a})).await?;
    remote_peer.wait_for(Duration::from_secs(20), |event| event["type"] == "connection_established"
        && event["peer_id"] == private_id
        && event["endpoint"].as_str().is_some_and(|endpoint| endpoint.contains("p2p-circuit")))
        .await.context("remote peer did not establish the primary relay circuit")?;

    // Abruptly terminate the active relay. The alternate reservation must
    // remain usable by independent processes without restarting the client.
    relay_a.terminate().await?;
    remote_peer.wait_for(Duration::from_secs(20), |event| event["type"] == "connection_closed" && event["peer_id"] == private_id)
        .await.context("remote peer did not observe the primary relay circuit closing")?;
    private_peer.wait_for(Duration::from_secs(20), |event| event["type"] == "reservation_lost" && event["relay_peer_id"] == relay_a_id)
        .await.context("private peer did not observe loss of the primary relay reservation")?;

    let circuit_b = format!("{address_b}/p2p-circuit/p2p/{private_id}");
    remote_peer.send(json!({"command":"dial","address":circuit_b})).await?;
    remote_peer.wait_for(Duration::from_secs(25), |event| event["type"] == "connection_established"
        && event["peer_id"] == private_id
        && event["endpoint"].as_str().is_some_and(|endpoint| endpoint.contains("p2p-circuit")))
        .await.context("remote peer could not reconnect through the alternate relay")?;

    remote_peer.send(json!({"command":"request","peer_id":private_id})).await?;
    let response = remote_peer.wait_for(Duration::from_secs(15), |event| event["type"] == "file_response_received" && event["transfer_id"] == "quic-protocol-probe")
        .await.context("alternate relay did not carry the file-transfer request/response")?;
    assert!(response["error"].is_null());
    assert_eq!(response["chunk_count"], 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn separate_processes_reserve_relay_and_transfer_files_over_a_circuit() -> Result<()> {
    let mut relay_peer = PeerProcess::spawn("relay", None).await?;
    let relay_ready = relay_peer.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let relay_address = relay_ready["tcp_address"].as_str().context("relay TCP address missing")?;

    let mut private_peer = PeerProcess::spawn("peer", Some(relay_address)).await?;
    let private_ready = private_peer.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let reservation = match private_peer.wait_for(Duration::from_secs(45), |event| {
        event["type"] == "reservation_accepted"
    }).await {
        Ok(event) => event,
        Err(error) => bail!(
            "private peer did not obtain its relay reservation: {error:#}; private_peer_events={:?}; relay_peer_events={:?}",
            private_peer.event_history(),
            relay_peer.event_history(),
        ),
    };
    assert_eq!(reservation["relay_peer_id"], relay_ready["peer_id"]);

    let mut remote_peer = PeerProcess::spawn("peer", None).await?;
    let remote_ready = remote_peer.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    assert_ne!(private_ready["pid"], remote_ready["pid"]);
    assert_ne!(private_ready["pid"], relay_ready["pid"]);
    assert_ne!(remote_ready["pid"], relay_ready["pid"]);

    let circuit_address = format!(
        "{}/p2p-circuit/p2p/{}",
        relay_address,
        private_ready["peer_id"].as_str().context("private Peer ID missing")?
    );
    remote_peer.send(json!({"command":"dial","address":circuit_address})).await?;

    let circuit_connection = match remote_peer.wait_for(Duration::from_secs(20), |event| {
        event["type"] == "connection_established"
            && event["peer_id"] == private_ready["peer_id"]
            && event["endpoint"].as_str().is_some_and(|endpoint| endpoint.contains("p2p-circuit"))
    }).await {
        Ok(event) => event,
        Err(error) => bail!(
            "remote peer did not establish the requested relay circuit to {} via {}: {error:#}; remote_events={:?}; private_peer_events={:?}; relay_events={:?}",
            private_ready["peer_id"],
            circuit_address,
            remote_peer.event_history(),
            private_peer.event_history(),
            relay_peer.event_history(),
        ),
    };
    assert!(circuit_connection["endpoint"].as_str().unwrap_or_default().contains("p2p-circuit"));

    // Validate the actual relayed data path. DCUtR success is exercised by
    // the isolated-LAN cone-NAT test above; this loopback topology has no
    // public AutoNAT server and must not infer DCUtR support from that fixture.
    remote_peer.send(json!({
        "command":"request",
        "peer_id":private_ready["peer_id"]
    })).await?;
    let response = remote_peer.wait_for(Duration::from_secs(15), |event| {
        event["type"] == "file_response_received"
            && event["transfer_id"] == "quic-protocol-probe"
    }).await.context("relay circuit did not carry a file request/response")?;
    assert!(response["error"].is_null());
    assert_eq!(response["chunk_count"], 1);
    assert_eq!(response["chunk_index"], 0);
    assert_eq!(response["ciphertext_b64"], "cHJvYmUtY2lwaGVydGV4dA==");

    Ok(())
}


#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_processes_exchange_authenticated_http_relay_directory_over_yamux() -> Result<()> {
    let mut directory_server = PeerProcess::spawn("peer", None).await?;
    let server_ready = directory_server.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    let server_address = server_ready["tcp_address"].as_str()
        .context("relay directory server TCP address missing")?.to_owned();

    let mut client = PeerProcess::spawn("peer", None).await?;
    let client_ready = client.wait_for(Duration::from_secs(15), |event| event["type"] == "ready").await?;
    client.send(json!({"command":"dial","address":server_address})).await?;
    client.wait_for(Duration::from_secs(15), |event| {
        event["type"] == "connection_established"
            && event["peer_id"] == server_ready["peer_id"]
    }).await.context("independent processes did not establish the TCP/Noise/Yamux connection")?;

    client.send(json!({
        "command":"relay_directory_get",
        "peer_id":server_ready["peer_id"]
    })).await?;
    let denied = client.wait_for(Duration::from_secs(15), |event| {
        event["type"] == "relay_directory_response"
            && event["response"].as_str().is_some_and(|raw| raw.starts_with("HTTP/1.1 403"))
    }).await.context("relay-directory API should reject an unapproved peer")?;
    assert!(denied["response"].as_str().unwrap_or_default().contains("not authorized"));

    directory_server.send(json!({
        "command":"api_allow_peer",
        "peer_id":client_ready["peer_id"]
    })).await?;
    directory_server.wait_for(Duration::from_secs(5), |event| {
        event["type"] == "relay_directory_peer_authorized"
            && event["peer_id"] == client_ready["peer_id"]
    }).await.context("server did not install the local authorization decision")?;
    client.send(json!({
        "command":"relay_directory_get",
        "peer_id":server_ready["peer_id"]
    })).await?;
    let accepted = client.wait_for(Duration::from_secs(15), |event| {
        event["type"] == "relay_directory_response"
            && event["response"].as_str().is_some_and(|raw| raw.starts_with("HTTP/1.1 200"))
    }).await.context("authorized peer should receive relay-directory HTTP response")?;
    assert!(accepted["response"].as_str().unwrap_or_default().contains(
        server_ready["peer_id"].as_str().context("server Peer ID missing")?
    ));

    client.send(json!({"command":"stop"})).await?;
    directory_server.send(json!({"command":"stop"})).await?;
    Ok(())
}
