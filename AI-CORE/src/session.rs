//! A bounded Codex session. Separate SDK runtimes and profiles, one MCP client per role.
pub mod connector;
mod room_stream;
mod workflow;
use crate::{
    Api,
    agent::Agent,
    mcp, secret, serve, setting, stop_signal,
    tools::{Access, Call},
};
use anyhow::{Context, Result, bail, ensure};
use hyper::body::Bytes;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use thematrix_ffi::matrix::MatrixAction;
use tokio::{net::TcpListener, task::JoinSet, time::timeout};

const SESSION_MAX_SECS: u64 = 5 * 60 * 60;
pub(crate) const MAX_ROOM_MEMBERS: usize = 256;
const MAX_PROFILE_FILE_BYTES: u64 = 1_048_576;
const FIRST_API_PORT: u16 = 4001;
const API_PORT_STRIDE: u16 = 2;

#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub profile_key: String,
    #[serde(default)]
    homeserver: String,
    #[serde(default)]
    user_id: String,
    #[serde(skip_serializing)]
    username: Option<String>,
    #[serde(skip_serializing)]
    password: Option<String>,
}

impl Profile {
    pub fn login(&self) -> Result<MatrixAction> {
        ensure!(
            !self.homeserver.is_empty() && !self.user_id.is_empty(),
            "live role required"
        );
        ensure!(
            self.username.is_some() == self.password.is_some(),
            "provide both login fields or neither"
        );
        Ok(MatrixAction::Connect {
            homeserver: self.homeserver.clone(),
            restore: self.username.is_none(),
            username: self.username.clone().unwrap_or_default(),
            password: self.password.clone().unwrap_or_default(),
        })
    }
    fn isolated() -> Result<Self> {
        Ok(Self {
            profile_key: random_key()?,
            homeserver: String::new(),
            user_id: String::new(),
            username: None,
            password: None,
        })
    }
}

#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    room_id: String,
    admin: Profile,
    peer: Profile,
    #[serde(default)]
    additional_peers: Vec<Profile>,
    #[serde(default)]
    supervisor: Option<Profile>,
}

impl Pair {
    fn room_profiles(&self) -> Vec<&Profile> {
        let mut profiles = vec![&self.admin, &self.peer];
        profiles.extend(&self.additional_peers);
        profiles.extend(self.supervisor.iter());
        profiles
    }

    fn participant_profiles(&self) -> Vec<&Profile> {
        let mut profiles = vec![&self.admin, &self.peer];
        profiles.extend(&self.additional_peers);
        profiles
    }

    fn role_profiles(&self, readonly: bool) -> Result<Vec<(String, Profile, u16, Access)>> {
        let mut roles = Vec::with_capacity(self.room_profiles().len());
        roles.push((
            "admin".to_owned(),
            self.admin.clone(),
            FIRST_API_PORT,
            if readonly {
                Access::Read
            } else {
                Access::Admin
            },
        ));
        roles.push((
            "peer".to_owned(),
            self.peer.clone(),
            FIRST_API_PORT + API_PORT_STRIDE,
            if readonly {
                Access::Read
            } else {
                Access::Write
            },
        ));
        for (index, profile) in self.additional_peers.iter().enumerate() {
            let ordinal = index + 3;
            let port = FIRST_API_PORT
                .checked_add(API_PORT_STRIDE * 3 + API_PORT_STRIDE * index as u16)
                .context("too many Matrix role ports")?;
            roles.push((
                format!("peer_{ordinal:03}"),
                profile.clone(),
                port,
                if readonly {
                    Access::Read
                } else {
                    Access::Write
                },
            ));
        }
        if let Some(profile) = &self.supervisor {
            let port = FIRST_API_PORT + API_PORT_STRIDE * 2;
            roles.push((
                "supervisor007".to_owned(),
                profile.clone(),
                port,
                if readonly {
                    Access::Read
                } else {
                    Access::Write
                },
            ));
        }
        ensure!(
            roles.len() <= MAX_ROOM_MEMBERS,
            "room member limit is 256 including supervisor, admin and peer"
        );
        Ok(roles)
    }
}

fn random_key() -> Result<String> {
    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
    Ok(hex::encode(key))
}

fn private_file(path: &Path) -> Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_PROFILE_FILE_BYTES,
        "expected a small regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "restrict the file to its owner (chmod 600)"
        );
    }
    Ok(fs::read(path)?)
}

fn valid_room(id: &str) -> bool {
    let Some(rest) = id.strip_prefix('!') else {
        return false;
    };
    !id.chars().any(|c| c.is_control() || c.is_whitespace())
        && id.len() <= 255
        && match rest.split_once(':') {
            Some((local, server)) => !local.is_empty() && !server.is_empty(),
            None => {
                rest.len() == 43
                    && rest
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            }
        }
}

impl Pair {
    fn validate(&self) -> Result<()> {
        ensure!(valid_room(&self.room_id), "expected exact room ID");
        let profiles = self.room_profiles();
        ensure!(
            profiles.len() <= MAX_ROOM_MEMBERS,
            "room member limit is 256 including supervisor, admin and peer"
        );
        let users = profiles
            .iter()
            .map(|profile| profile.user_id.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        let keys = profiles
            .iter()
            .map(|profile| profile.profile_key.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        ensure!(
            users.len() == profiles.len(),
            "use different Matrix accounts"
        );
        ensure!(keys.len() == profiles.len(), "use independent profile keys");
        for profile in profiles {
            secret("profile_key", &profile.profile_key)?;
            ensure!(
                profile.user_id.starts_with('@')
                    && profile.user_id.contains(':')
                    && profile.homeserver.starts_with("https://"),
                "expected full Matrix IDs and HTTPS homeservers"
            );
            profile.login()?;
        }
        Ok(())
    }

    fn roster_matches(&self, view: &Value, user: &str) -> bool {
        let expected = self
            .room_profiles()
            .into_iter()
            .map(|profile| profile.user_id.as_str())
            .collect::<Vec<_>>();
        view["user_id"] == user
            && view["room_id"] == self.room_id
            && view["snapshot_available"] == true
            && view["members_total"] == expected.len()
            && view["members"].as_array().is_some_and(|rows| {
                rows.len() == expected.len()
                    && expected.iter().all(|id| {
                        rows.iter().any(|row| {
                            row["user_id"] == *id
                                && row["membership"] == "joined"
                                && row["trusted"] == true
                        })
                    })
            })
    }

    fn load() -> Result<(Self, PathBuf)> {
        let path = PathBuf::from(
            setting("AI_CORE_PAIR_CONFIG")?
                .context("live mode requires AI_CORE_PAIR_CONFIG outside the checkout")?,
        );
        Self::read(&path)
    }
    fn read(path: &Path) -> Result<(Self, PathBuf)> {
        ensure!(path.is_absolute(), "use an absolute profile path");
        let data = private_file(path)?;
        let root = path
            .canonicalize()?
            .parent()
            .context("missing private profile directory")?
            .to_owned();
        ensure!(
            !root.starts_with(std::env::current_dir()?.canonicalize()?),
            "keep live credentials outside this checkout"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                root.metadata()?.permissions().mode() & 0o077 == 0,
                "restrict the profile directory to its owner (chmod 700)"
            );
        }
        let pair: Self = serde_json::from_slice(&data)
            .map_err(|_| anyhow::anyhow!("invalid AI_CORE_PAIR_CONFIG"))?;
        pair.validate()?;
        Ok((pair, root))
    }
}

#[derive(Clone)]
enum Handle {
    Http { port: u16, token: String },
    Queue(PathBuf),
}

// Different Codex commands may have different loopback namespaces. Only the
// supervisor holds the bearer secrets and makes authenticated HTTP requests.
async fn exchange(dir: &Path, line: Vec<u8>) -> Result<Bytes> {
    let job = tempfile::Builder::new().prefix("rpc-").tempdir_in(dir)?;
    let path = job.path();
    fs::write(path.join("input.tmp"), line)?;
    fs::rename(path.join("input.tmp"), path.join("request"))?;
    loop {
        if let Ok(bytes) = fs::read(path.join("reply")) {
            return Ok(bytes.into());
        }
        ensure!(
            path.exists() && !path.join("failed").exists(),
            "session closed or MCP request failed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn queue(
    dir: &Path,
    role: &str,
    handle: Handle,
    coordinator: Arc<workflow::Coordinator>,
) -> Result<()> {
    let mut pending = tokio::task::JoinSet::new();
    let mut room_streams = tokio::task::JoinSet::new();
    loop {
        while pending.try_join_next().is_some() {}
        while room_streams.try_join_next().is_some() {}
        for job in fs::read_dir(dir)? {
            if pending.len() >= 8 {
                break;
            }
            let Ok(job) = job else { continue };
            if !job.file_name().to_string_lossy().starts_with("rpc-")
                || !job.file_type().is_ok_and(|t| t.is_dir())
            {
                continue;
            }
            let path = job.path();
            let claimed = path.join("active");
            if fs::rename(path.join("request"), &claimed).is_err() {
                continue;
            }
            let meta = claimed.symlink_metadata()?;
            ensure!(
                meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= 327681,
                "invalid request"
            );
            let request = fs::read(&claimed)?;
            if workflow::is_request(&request) {
                let reply = match workflow::handle_request(&coordinator, role, &request).await {
                    Ok(reply) => reply,
                    Err(error) => serde_json::to_vec(&json!({"error":error.to_string()}))?,
                };
                fs::write(path.join("out.tmp"), reply)?;
                fs::rename(path.join("out.tmp"), path.join("reply"))?;
                continue;
            }
            if request == room_stream::REQUEST {
                if room_streams.len() >= 1 {
                    fs::write(
                        path.join("closed.json"),
                        br#"{"type":"stream_closed","reason":"role_stream_already_active"}"#,
                    )?;
                    continue;
                }
                let handle = handle.clone();
                let coordinator = coordinator.clone();
                let role = role.to_owned();
                room_streams.spawn(async move {
                    let _ = room_stream::forward(&path, &handle, &coordinator, &role).await;
                });
                continue;
            }
            let handle = handle.clone();
            pending.spawn(async move {
                let forward = async {
                    let reply = timeout(Duration::from_secs(62), handle.send(request)).await??;
                    fs::write(path.join("out.tmp"), reply)?;
                    fs::rename(path.join("out.tmp"), path.join("reply"))?;
                    Ok::<_, anyhow::Error>(())
                };
                if forward.await.is_err() {
                    let _ = fs::write(path.join("failed"), b"");
                }
            });
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Handle {
    async fn send(&self, line: Vec<u8>) -> Result<Bytes> {
        match self {
            Self::Http { port, token } => mcp::post(token, *port, line).await,
            Self::Queue(dir) => exchange(dir, line).await,
        }
    }
    async fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let line =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))?;
        let response = timeout(Duration::from_secs(65), self.send(line)).await??;
        let reply: Value = serde_json::from_slice(&response)?;
        ensure!(
            reply["id"] == 1 && reply["jsonrpc"] == "2.0",
            "invalid MCP reply"
        );
        if let Some(error) = reply.get("error") {
            bail!("MCP rejected request: {}", error["message"]);
        }
        reply.get("result").cloned().context("missing MCP result")
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        let result = self
            .rpc("tools/call", json!({"name":name,"arguments":args}))
            .await?;
        if result["isError"] != false {
            bail!("tool failed: {}", result["structuredContent"]["code"]);
        }
        result["structuredContent"]
            .get("result")
            .cloned()
            .context("missing SDK result")
    }

    async fn probe(&self, agent: &Agent) -> Result<Value> {
        let hello = self
            .rpc(
                "initialize",
                json!({
                    "protocolVersion":mcp::VERSION, "capabilities":{},
                    "clientInfo":{"name":"codex-session","version":"1"}
                }),
            )
            .await?;
        ensure!(
            hello["protocolVersion"] == mcp::VERSION,
            "MCP negotiation failed"
        );
        let initialized =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        let ack = timeout(Duration::from_secs(10), self.send(initialized)).await??;
        ensure!(ack.is_empty(), "unexpected MCP notification response");
        let list = self.rpc("tools/list", json!({})).await?;
        let names = list["tools"]
            .as_array()
            .context("invalid tool list")?
            .iter()
            .map(|t| {
                ensure!(
                    t["inputSchema"]["type"] == "object" && t["description"].is_string(),
                    "missing tool metadata"
                );
                t["name"].as_str().context("unnamed tool")
            })
            .collect::<Result<BTreeSet<_>>>()?;
        let expected = crate::catalog::visible(agent)
            .map(|c| c.name())
            .collect::<BTreeSet<_>>();
        ensure!(names == expected, "unexpected SDK coverage");
        let state = self.call("status", json!({})).await?;
        ensure!(
            state["engine_api"] == 2 && state["network_api"] == 1,
            "unsupported SDK contract"
        );
        Ok(
            json!({"tools":names.len(),"phase":state["engine"]["phase"],"engine_api":state["engine_api"],"network_api":state["network_api"]}),
        )
    }
}

struct Host {
    api: Arc<Api>,
    handle: Handle,
}

impl Host {
    fn new(root: &Path, role: &str, profile: Profile, port: u16, access: Access) -> Result<Self> {
        let root = root.join(role);
        ensure!(!root.is_symlink(), "profile must not be a symlink");
        fs::create_dir_all(&root)?;
        let mut profile = profile;
        let saved_session = root.join("data/mobile-matrix-session-v1.bin");
        match fs::symlink_metadata(&saved_session) {
            Ok(meta) => {
                ensure!(
                    meta.is_file() && !meta.file_type().is_symlink(),
                    "invalid saved Matrix session file"
                );
                // A previous setup attempt may have authenticated this role
                // before another participant failed. Restore that encrypted
                // session instead of attempting password login again.
                profile.username = None;
                profile.password = None;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let token = random_key()?;
        let mut owner = Agent::owner(format!("Bearer {token}"), access);
        let handle = Handle::Http { port, token };
        owner.name = role.into();
        let api = Arc::new(Api {
            engine: Default::default(),
            root,
            port: port + 1,
            profile: Some(profile),
            owner,
            agents: vec![],
            jobs: Default::default(),
            audit: Default::default(),
            subscribers: Arc::new(tokio::sync::Semaphore::new(6)),
            room_subscribers: Arc::new(tokio::sync::Semaphore::new(
                crate::events::MAX_ROOM_EVENT_SUBSCRIBERS,
            )),
        });
        Ok(Self { api, handle })
    }

    async fn select_room(&self, engine: &thematrix_ffi::Engine, room: &str) -> Result<()> {
        let session = engine.matrix_command(self.api.login()?).await?;
        ensure!(
            session.user_id == self.api.profile.as_ref().unwrap().user_id,
            "configured Matrix account mismatch"
        );
        let hint = hex::encode(Sha256::digest(format!("{}\0{room}", session.user_id)));
        let view = engine
            .matrix_command(MatrixAction::RestoreRoom { hint })
            .await?;
        ensure!(
            view.room_id.as_deref() == Some(room),
            "selected room mismatch"
        );
        Ok(())
    }

    async fn prepare(&self, room: Option<&str>, suspended: bool) -> Result<()> {
        let engine = self.api.create().await?;
        engine.unlock_identity(self.api.unlock_key()?).await?;
        if let Some(room) = room {
            self.select_room(&engine, room).await?;
        }
        if !suspended {
            engine.resume().await.context("peer worker startup")?;
        }
        Ok(())
    }
}

async fn stop_requested(path: &Path) {
    while !path.join("stop").exists() {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn wait_live_roster(hosts: &[(String, Host, u16)], pair: &Pair) -> Result<()> {
    let mut last_pending = "room".to_owned();
    let mut last_counts = json!({});
    for attempt in 0..20 {
        let mut pending = None;
        for (role, host, _) in hosts {
            let user = &host
                .api
                .profile
                .as_ref()
                .context("live role profile missing")?
                .user_id;
            let view = host
                .tool(Call::Room {})
                .await
                .with_context(|| format!("{role} room snapshot"))?;
            ensure!(
                view["user_id"] == user.as_str(),
                "{role} authenticated as an unexpected Matrix user"
            );
            ensure!(
                view["room_id"] == pair.room_id,
                "{role} selected an unexpected Matrix room"
            );
            if !pair.roster_matches(&view, user) {
                pending = Some(role.clone());
                let expected = pair.room_profiles();
                let rows = view["members"].as_array();
                let members = rows.map_or(&[][..], Vec::as_slice);
                let configured_seen = expected
                    .iter()
                    .filter(|profile| {
                        members.iter().any(|row| {
                            row["user_id"] == profile.user_id
                                && row["membership"] == "joined"
                                && row["trusted"] == true
                        })
                    })
                    .count();
                let joined_trusted = members
                    .iter()
                    .filter(|row| row["membership"] == "joined" && row["trusted"] == true)
                    .count();
                last_counts = json!({
                    "snapshot_available":view["snapshot_available"],
                    "members_total":view["members_total"],
                    "member_rows":members.len(),
                    "joined_trusted":joined_trusted,
                    "configured_members_seen":configured_seen,
                    "configured_members_expected":expected.len()
                });
            }
        }
        if let Some(role) = pending {
            last_pending = role;
            if attempt < 19 {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        } else {
            return Ok(());
        }
    }
    bail!(
        "{last_pending} did not observe the exact joined and trusted room roster after 40 seconds; snapshot counts: {last_counts}"
    )
}

pub async fn launch(args: Vec<String>) -> Result<()> {
    ensure!(
        args.iter().all(|s| matches!(
            s.as_str(),
            "--control-only" | "--live" | "--check" | "--full" | "--loopback"
        )),
        "usage: AI-CORE codex [--control-only | --live [--full]] [--loopback] [--check]"
    );
    let flag = |f| args.iter().any(|s| s == f);
    let live = flag("--live");
    let suspended = flag("--control-only");
    ensure!(
        !(suspended && live) && (!flag("--full") || live),
        "invalid session options"
    );
    let mut builder = tempfile::Builder::new();
    builder.prefix("thematrix-codex-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp = builder.tempdir()?;
    let dir = temp.path();
    let (pair, root) = if live {
        Pair::load()?
    } else {
        (
            Pair {
                admin: Profile::isolated()?,
                peer: Profile::isolated()?,
                additional_peers: vec![],
                supervisor: None,
                room_id: String::new(),
            },
            dir.join("profiles"),
        )
    };
    let readonly = live && !flag("--full");
    let hosts = pair
        .role_profiles(readonly)?
        .into_iter()
        .map(|(role, profile, port, access)| {
            Ok((
                role.clone(),
                Host::new(&root, &role, profile, port, access)?,
                port,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut listeners = Vec::with_capacity(hosts.len());
    let mut role_dirs = Vec::with_capacity(hosts.len());
    for (role, _, port) in &hosts {
        listeners.push(
            TcpListener::bind(("127.0.0.1", *port))
                .await
                .with_context(|| format!("{role} port {port} unavailable"))?,
        );
        let role_dir = dir.join(role);
        fs::create_dir(&role_dir)?;
        role_dirs.push(role_dir);
    }
    let workflow_roles = hosts
        .iter()
        .map(|(role, _, _)| role.clone())
        .collect::<Vec<_>>();
    let coordinator = workflow::Coordinator::create(dir, &workflow_roles)?;
    let room = live.then_some(pair.room_id.as_str());
    let run = async {
        if flag("--loopback") {
            for (_, host, _) in &hosts {
                if let Some(room) = room {
                    host.login_room(room).await?;
                } else {
                    host.local().await?;
                }
            }
            if !suspended && !live {
                for (_, host, _) in &hosts {
                    host.resume_local().await?;
                }
            }
        } else {
            for (role, host, _) in &hosts {
                host.prepare(room, suspended || live)
                    .await
                    .with_context(|| format!("{role} startup"))?;
            }
        }
        if live {
            wait_live_roster(&hosts, &pair).await?;
            if !suspended {
                for (role, host, _) in &hosts {
                    host.resume_local()
                        .await
                        .with_context(|| format!("{role} worker startup"))?;
                }
            }
        }
        let mut workers = JoinSet::new();
        let coordinator_flush = coordinator.clone();
        workers.spawn(async move { coordinator_flush.flush_loop().await });
        for (((_, host, _), listener), role_dir) in hosts.iter().zip(listeners).zip(&role_dirs) {
            let api = host.api.clone();
            workers.spawn(serve(listener, api, std::future::pending()));
            let role_dir = role_dir.clone();
            let handle = host.handle.clone();
            let role = role_dir
                .file_name()
                .and_then(|name| name.to_str())
                .context("invalid role directory")?
                .to_owned();
            let coordinator = coordinator.clone();
            workers.spawn(async move { queue(&role_dir, &role, handle, coordinator).await });
        }
        let ready = async {
            let phase = if suspended { "Suspended" } else { "Running" };
            let mut report = json!({"live":live,"control_only":suspended});
            for ((role, host, _), role_dir) in hosts.iter().zip(&role_dirs) {
                let client = Handle::Queue(role_dir.clone());
                let probe = client
                    .probe(&host.api.owner)
                    .await
                    .with_context(|| format!("{role} API readiness"))?;
                ensure!(
                    probe["phase"] == phase,
                    "{role} worker changed state during launch"
                );
                report[role.as_str()] = probe;
            }
            if flag("--check") {
                println!("{report}");
                return Ok(());
            }

            println!(
                "{}",
                json!({"ready":report,"session":dir,"binary":std::env::current_exe()?,"expires_seconds":SESSION_MAX_SECS})
            );
            tokio::select! {_=stop_requested(dir)=>{},_=tokio::time::sleep(Duration::from_secs(SESSION_MAX_SECS))=>{}}
            Ok(())
        };
        tokio::select! {
            result=ready=>result,
            Some(result)=workers.join_next()=>result.context("AI-CORE role worker failed")?,
        }
    };
    let result = tokio::select! {r=run=>r,_=stop_signal()=>Ok(())};
    for (_, host, _) in &hosts {
        host.api.shutdown().await?;
    }
    coordinator.flush().await?;
    result
}

pub async fn client(args: Vec<String>) -> Result<()> {
    use tokio::io::AsyncReadExt;
    ensure!(
        (2..=3).contains(&args.len()),
        "usage: AI-CORE agent HANDLE tools|mcp|call NAME|report|events|workflow [status]"
    );
    let path = Path::new(&args[0]);
    ensure!(
        path.is_dir() && !path.is_symlink(),
        "expected active role directory"
    );
    let handle = Handle::Queue(path.to_owned());
    let output = match args[1].as_str() {
        "mcp" => return mcp::bridge(|line| handle.send(line)).await,
        "events" => return room_stream::consume(path).await,
        "workflow" => return workflow::client(path, &args[2..]).await,
        "tools" => handle.rpc("tools/list", json!({})).await?,
        "call" => {
            let name = args.get(2).context("missing tool name")?;
            let mut body = Vec::new();
            tokio::io::stdin()
                .take(327681)
                .read_to_end(&mut body)
                .await?;
            ensure!(body.len() <= 327680, "arguments too large");
            let params = if body.is_empty() {
                json!({})
            } else {
                serde_json::from_slice(&body)?
            };
            handle.call(name, params).await?
        }
        "report" => {
            let status = handle.call("status", json!({})).await?;
            let mut report = json!({"status":status});
            if status["engine"]["phase"] == "Running" {
                report["transfers"] = handle.call("local_transfers", json!({"after":""})).await?;
                report["remote_reports"] = handle
                    .call("remote_recipients", json!({"offset":0}))
                    .await?;
                match handle.call("matrix.refresh_timeline", json!({})).await {
                    Ok(timeline) => report["timeline"] = timeline["timeline"].clone(),
                    Err(_) => report["timeline_unavailable"] = json!(true),
                }
            }
            report
        }
        _ => bail!("expected tools, mcp, call, report, events or workflow"),
    };
    println!("{output}");
    Ok(())
}

pub fn workflow_status(args: Vec<String>) -> Result<()> {
    workflow::session_status(&args)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_profiles_require_distinct_users_keys_and_complete_logins() {
        let mut pair = Pair {
            room_id: "!a:example.org".into(),
            admin: Profile::isolated().unwrap(),
            peer: Profile::isolated().unwrap(),
            additional_peers: vec![],
            supervisor: None,
        };
        for profile in [&mut pair.admin, &mut pair.peer] {
            profile.homeserver = "https://example.org".into();
            profile.user_id = "@admin:example.org".into();
        }
        assert!(pair.validate().is_err());
        pair.peer.user_id = "@peer:example.org".into();
        assert!(pair.validate().is_ok());
        pair.peer.username = Some("peer".into());
        assert!(pair.validate().is_err());
        pair.peer.password = Some("placeholder".into());
        assert!(pair.validate().is_ok());
        pair.peer.profile_key = pair.admin.profile_key.clone();
        assert!(pair.validate().is_err());
    }

    #[test]
    fn optional_supervisor_must_be_a_distinct_member_and_identity() {
        let mut pair = Pair {
            room_id: "!a:example.org".into(),
            admin: Profile::isolated().unwrap(),
            peer: Profile::isolated().unwrap(),
            additional_peers: vec![],
            supervisor: Some(Profile::isolated().unwrap()),
        };
        for (profile, user) in [
            (&mut pair.admin, "@admin:example.org"),
            (&mut pair.peer, "@peer:example.org"),
            (
                pair.supervisor.as_mut().unwrap(),
                "@supervisor007:example.org",
            ),
        ] {
            profile.homeserver = "https://example.org".into();
            profile.user_id = user.into();
        }
        assert!(pair.validate().is_ok());
        pair.supervisor.as_mut().unwrap().user_id = pair.admin.user_id.clone();
        assert!(pair.validate().is_err());
    }
}
