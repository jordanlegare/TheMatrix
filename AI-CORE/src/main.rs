//! One local HTTP listener and one SDK-owned engine. No desktop or binding generator.
mod agent;
mod catalog;
mod events;
mod jobs;
mod mcp;
mod orchestration;
mod session;
mod tools;
use agent::Agent;

use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{convert::Infallible, env, path::PathBuf, sync::Arc, time::Duration};

use thematrix_ffi::{Engine, matrix::MatrixAction};
use tokio::{net::TcpListener, task::JoinSet, time::timeout};

/// Leave headroom for each configured agent to hold a room stream and make
/// ordinary API calls over a separate keep-alive connection.
const MAX_API_CONNECTIONS: usize = 512;

struct Api {
    engine: tokio::sync::Mutex<Option<Arc<Engine>>>,
    root: PathBuf,
    port: u16,
    profile: Option<session::Profile>,
    owner: Agent,
    agents: Vec<Agent>,
    jobs: jobs::Jobs,
    audit: agent::Audit,
    subscribers: Arc<tokio::sync::Semaphore>,
    room_subscribers: Arc<tokio::sync::Semaphore>,
}

impl Api {
    fn unlock_key(&self) -> Result<Vec<u8>> {
        match &self.profile {
            Some(profile) => secret("role profile key", &profile.profile_key),
            None => profile_key(&self.owner.bearer),
        }
    }

    fn login(&self) -> Result<MatrixAction> {
        match &self.profile {
            Some(profile) => profile.login(),
            None => connect_action(),
        }
    }

    async fn create(&self) -> Result<Arc<Engine>, thematrix_ffi::EngineError> {
        let mut slot = self.engine.lock().await;
        if slot.is_some() {
            return Err(thematrix_ffi::EngineError::Busy);
        }
        let engine = Engine::new(
            self.root.join("data").display().to_string(),
            self.root.join("downloads").display().to_string(),
            self.port,
        )?;
        *slot = Some(engine.clone());
        Ok(engine)
    }

    async fn shutdown(&self) -> Result<(), thematrix_ffi::EngineError> {
        let mut slot = self.engine.lock().await;
        if let Some(engine) = slot.as_ref() {
            engine.shutdown().await?;
        }
        *slot = None;
        Ok(())
    }
}

fn setting(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(s) => {
            ensure!(!s.trim().is_empty(), "{name} cannot be blank");
            Ok(Some(s))
        }
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => anyhow::bail!("{name} must be UTF-8"),
    }
}

fn secret(name: &str, value: &str) -> Result<Vec<u8>> {
    ensure!(
        value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "{name} requires 32 random bytes encoded as hex"
    );
    Ok(hex::decode(value)?)
}

// Secrets come only from the operator environment, never from HTTP arguments.
fn profile_key(bearer: &str) -> Result<Vec<u8>> {
    let key = setting("AI_CORE_PROFILE_KEY")?.context("Set AI_CORE_PROFILE_KEY")?;
    ensure!(
        !key.eq_ignore_ascii_case(bearer.trim_start_matches("Bearer ")),
        "Use independent profile and API secrets"
    );
    secret("AI_CORE_PROFILE_KEY", &key)
}

fn connect_action() -> Result<MatrixAction> {
    let homeserver = setting("AI_CORE_HOMESERVER")?.context("Set AI_CORE_HOMESERVER")?;
    let username = setting("AI_CORE_USERNAME")?;
    let password = setting("AI_CORE_PASSWORD")?;
    ensure!(
        username.is_some() == password.is_some(),
        "Set both login variables or neither to restore"
    );
    Ok(MatrixAction::Connect {
        homeserver,
        restore: username.is_none(),
        username: username.unwrap_or_default(),
        password: password.unwrap_or_default(),
    })
}

async fn start(api: &Api) -> Result<()> {
    let engine = api.create().await?;
    let protected = setting("AI_CORE_PROFILE_KEY")?.is_some();
    if protected {
        engine
            .unlock_identity(profile_key(&api.owner.bearer)?)
            .await?;
    }
    if setting("AI_CORE_HOMESERVER")?.is_some() {
        ensure!(protected, "Set AI_CORE_PROFILE_KEY for Matrix");
        let room = setting("AI_CORE_ROOM_ID")?.context("Set AI_CORE_ROOM_ID")?;
        let session = engine.matrix_command(connect_action()?).await?;
        let hint = hex::encode(Sha256::digest(format!("{}\0{room}", session.user_id)));
        engine
            .matrix_command(MatrixAction::RestoreRoom { hint })
            .await?;
    } else {
        ensure!(
            setting("AI_CORE_ROOM_ID")?.is_none()
                && setting("AI_CORE_USERNAME")?.is_none()
                && setting("AI_CORE_PASSWORD")?.is_none(),
            "Missing AI_CORE_HOMESERVER"
        );
    }
    engine.resume().await?;
    Ok(())
}

type Reply = Response<http_body_util::combinators::BoxBody<Bytes, Infallible>>;
fn full(data: String) -> http_body_util::combinators::BoxBody<Bytes, Infallible> {
    Full::new(Bytes::from(data)).boxed()
}

fn respond(status: StatusCode, data: Value) -> Reply {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(full(data.to_string()))
        .expect("static headers")
}

fn error_data(status: StatusCode, message: &str) -> Value {
    let code = match status {
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::BAD_REQUEST => "invalid_request",
        StatusCode::CONFLICT => "state_conflict",
        StatusCode::TOO_MANY_REQUESTS => "busy",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
        StatusCode::PAYLOAD_TOO_LARGE => "size_limit",
        StatusCode::METHOD_NOT_ALLOWED => "unsupported_method",
        StatusCode::GATEWAY_TIMEOUT => "timeout",
        _ => "unavailable",
    };
    json!({"code":code,"error":message,"status":status.as_u16()})
}

fn error(status: StatusCode, message: &str) -> Reply {
    respond(status, error_data(status, message))
}

fn named_call(name: &str, mut args: Value) -> Result<tools::Call, ()> {
    let fields = args.as_object_mut().ok_or(())?;
    if fields.contains_key("tool") {
        return Err(());
    }
    fields.insert("tool".into(), json!(name));
    serde_json::from_value(args).map_err(|_| ())
}

async fn execute(api: &Api, agent: &Agent, call: tools::Call) -> Reply {
    match tools::run(api, agent, call).await {
        Ok(data) => respond(StatusCode::OK, data),
        Err(tools::Failure(status, msg)) => error(status, msg),
    }
}

async fn handle(api: &Arc<Api>, request: Request<Incoming>) -> Reply {
    let headers = request.headers();
    let path = request.uri().path().to_owned();
    if headers.contains_key(header::ORIGIN) {
        return error(
            if path == "/mcp" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::UNAUTHORIZED
            },
            "origin denied",
        );
    }
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let agent = auth.next().filter(|_| auth.next().is_none()).and_then(|h| {
        std::iter::once(&api.owner)
            .chain(&api.agents)
            .find(|a| a.matches(h.as_bytes()))
    });
    let Some(agent) = agent else {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    if path == "/mcp" {
        if request.method() != Method::POST {
            let mut reply = error(StatusCode::METHOD_NOT_ALLOWED, "use POST");
            reply
                .headers_mut()
                .insert(header::ALLOW, header::HeaderValue::from_static("POST"));
            return reply;
        }
        if headers
            .get("mcp-protocol-version")
            .is_some_and(|v| !mcp::VERSIONS.contains(&v.to_str().unwrap_or("")))
        {
            return error(StatusCode::BAD_REQUEST, "unsupported MCP version");
        }
    }
    match (request.method(), path.as_str()) {
        (&Method::GET, "/v1/tools") => respond(StatusCode::OK, catalog::discovery(agent)),
        (&Method::GET, "/openapi.json") => respond(StatusCode::OK, catalog::openapi(agent)),
        (&Method::GET, "/v1/capabilities") => respond(
            StatusCode::OK,
            json!({"agent":agent.name,"access":agent.access,"mcp":mcp::VERSIONS,
            "tools":catalog::visible(agent).map(|c|c.name()).collect::<Vec<_>>(),"jobs":true,
            "events":agent.permits(&tools::Call::Status{}),
            "room_events":agent.permits(&tools::Call::Timeline{}),
            "max_configured_agents":agent::MAX_CONFIGURED_AGENTS,
            "max_matrix_room_members":session::MAX_ROOM_MEMBERS,
            "max_room_event_subscribers":events::MAX_ROOM_EVENT_SUBSCRIBERS,
            "max_api_connections":MAX_API_CONNECTIONS,"max_body_bytes":327680}),
        ),
        (&Method::GET, "/v1/status") => execute(api, agent, tools::Call::Status {}).await,
        (&Method::GET, "/v1/room/events") => {
            events::room_subscribe(api.clone(), agent, request).await
        }
        (&Method::GET, "/v1/events" | "/v1/ws") => {
            events::subscribe(api.clone(), agent, request, path == "/v1/ws").await
        }
        (&Method::GET, "/v1/jobs") => api.jobs.list(agent).await,
        (&Method::GET | &Method::DELETE, p) if p.starts_with("/v1/jobs/") => {
            api.jobs
                .get(agent, &p[9..], request.method() == Method::DELETE)
                .await
        }
        (&Method::POST, p)
            if matches!(p, "/v1/call" | "/v1/jobs" | "/mcp") || p.starts_with("/v1/tools/") =>
        {
            if !headers
                .get(header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .is_some_and(|s| {
                    s.split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .eq_ignore_ascii_case("application/json")
                })
            {
                return error(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "expected application/json",
                );
            }
            let task = match headers
                .get("x-ai-core-task")
                .map(|v| v.to_str())
                .transpose()
            {
                Ok(v) => v.map(str::to_owned),
                Err(_) => return error(StatusCode::BAD_REQUEST, "invalid task key"),
            };
            let Ok(body) = Limited::new(request.into_body(), 320 * 1024)
                .collect()
                .await
            else {
                return error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "invalid body or over 320 KiB",
                );
            };
            let body = body.to_bytes();
            if p == "/mcp" {
                return match serde_json::from_slice(&body) {
                    Ok(msg) => mcp::dispatch(api, agent, msg).await,
                    Err(_) => mcp::parse_error(),
                };
            }
            let result = match p.strip_prefix("/v1/tools/") {
                Some(name) => serde_json::from_slice(&body)
                    .map_err(|_| ())
                    .and_then(|args| named_call(name, args)),
                None => serde_json::from_slice(&body).map_err(|_| ()),
            };
            match result {
                Ok(call) if p == "/v1/jobs" => {
                    jobs::submit(api.clone(), agent.clone(), call, task).await
                }
                Ok(call) => execute(api, agent, call).await,
                Err(()) => error(StatusCode::BAD_REQUEST, "invalid call, see GET /v1/tools"),
            }
        }
        _ => error(StatusCode::NOT_FOUND, "unknown route"),
    }
}

async fn serve(listener: TcpListener, api: Arc<Api>, stop: impl Future<Output = ()>) -> Result<()> {
    let mut clients = JoinSet::new();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _ = &mut stop => break,
            Some(_) = clients.join_next(), if !clients.is_empty() => {},
            socket = listener.accept(), if clients.len() < MAX_API_CONNECTIONS => {
                let (socket, _) = socket?;
                let api = api.clone();
                clients.spawn(async move {
                    let service = service_fn(|request| async {
                        Ok::<_, Infallible>(handle(&api, request).await)
                    });
                    // Keep authenticated local API connections reusable. The connection
                    // deadline and bounded client count cap idle resource use.
                    let conn = http1::Builder::new().keep_alive(true).max_buf_size(16384)
                        .serve_connection(TokioIo::new(socket), service).with_upgrades();
                    let _ = timeout(Duration::from_secs(5 * 60 * 60), conn).await;
                });
            }
        }
    }
    clients.shutdown().await;
    Ok(())
}

async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! { _ = term.recv()=>{}, _ = tokio::signal::ctrl_c()=>{} }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    if let Some(arg) = env::args_os().nth(1) {
        #[cfg(unix)]
        if arg == "start" {
            use std::os::unix::process::CommandExt;

            // Only delegate from the checkout's own target/<profile> binary.
            // Never search the caller's current directory for a launcher.
            let exe = env::current_exe()?;
            let console = exe
                .ancestors()
                .nth(2)
                .filter(|dir| dir.ends_with("target"))
                .and_then(|dir| dir.parent())
                .map(|root| root.join("scripts/ai-core"))
                .filter(|path| path.is_file())
                .context("Run scripts/ai-core start from your trusted TheMatrix checkout")?;
            let error = std::process::Command::new(console)
                .args(env::args_os().skip(1))
                .exec();
            return Err(error).context("Could not launch scripts/ai-core start");
        }
        if arg == "orchestration-scale-check" {
            let mut args = env::args_os().skip(2);
            let roster = match (args.next(), args.next(), args.next()) {
                (None, None, None) => None,
                (Some(flag), Some(path), None) if flag == "--roster" => Some(PathBuf::from(path)),
                _ => anyhow::bail!("Usage: AI-CORE orchestration-scale-check [--roster PATH]"),
            };
            return orchestration::run_scale_check(std::io::stdout().lock(), roster.as_deref());
        }
        if arg == "orchestration-adaptive-check" && env::args_os().len() == 2 {
            return orchestration::run_adaptive_check(std::io::stdout().lock());
        }
        if arg == "orchestration-recovery-check" && env::args_os().len() == 2 {
            return orchestration::run_recovery_check(std::io::stdout().lock());
        }
        if arg == "orchestration-ingest-check" && env::args_os().len() == 2 {
            return orchestration::run_ingest_check(std::io::stdout().lock());
        }
        if arg == "orchestration-codex-fixture-child" && env::args_os().len() == 3 {
            let mode = env::args_os().nth(2).unwrap_or_default();
            ensure!(
                mode == "start" || mode == "resume",
                "invalid fake app-server phase"
            );
            return orchestration::run_codex_fixture_child(mode == "resume").await;
        }
        if arg == "orchestration-codex-check" {
            let mut args = env::args_os().skip(2);
            let fixture = match (args.next(), args.next(), args.next()) {
                (None, None, None) => None,
                (Some(flag), Some(path), None) if flag == "--reply-fixture" => {
                    Some(PathBuf::from(path))
                }
                _ => {
                    anyhow::bail!("Usage: AI-CORE orchestration-codex-check [--reply-fixture PATH]")
                }
            };
            return orchestration::run_codex_check(std::io::stdout().lock(), fixture.as_deref())
                .await;
        }
        if arg == "orchestration-queue-check" && env::args_os().len() == 2 {
            return orchestration::run_queue_check(std::io::stdout().lock());
        }
        if arg == "orchestration-mock" && env::args_os().len() == 2 {
            orchestration::run_mock(std::io::stdout().lock())?;
            return Ok(());
        }
        if arg == "connector" {
            return session::connector::cli(env::args().skip(2).collect()).await;
        }
        if arg == "codex" {
            return session::launch(env::args().skip(2).collect()).await;
        }
        if arg == "agent" {
            return session::client(env::args().skip(2).collect()).await;
        }
        if arg == "workflow" {
            return session::workflow_status(env::args().skip(2).collect());
        }
        if arg == "mcp" && env::args_os().len() == 2 {
            let token = setting("AI_CORE_TOKEN")?.context("Set AI_CORE_TOKEN for stdio")?;
            secret("AI_CORE_TOKEN", &token)?;
            return mcp::bridge(|line| mcp::post(&token, 4001, line)).await;
        }
        ensure!(
            arg == "generate-secret" && env::args_os().len() == 2,
            "Usage: AI-CORE [start|generate-secret|mcp|codex|agent|workflow|orchestration-mock|orchestration-queue-check|orchestration-codex-check|orchestration-ingest-check|orchestration-recovery-check|orchestration-adaptive-check|orchestration-scale-check]"
        );
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
        println!("{}", hex::encode(bytes));
        return Ok(());
    }
    let token = setting("AI_CORE_TOKEN")?.context("Set AI_CORE_TOKEN before starting AI-CORE")?;
    secret("AI_CORE_TOKEN", &token)?;
    let access = match setting("AI_CORE_ACCESS")?.as_deref() {
        None | Some("read") => tools::Access::Read,
        Some("write") => tools::Access::Write,
        Some("admin") => tools::Access::Admin,
        _ => anyhow::bail!("AI_CORE_ACCESS expects read, write or admin"),
    };
    let manual = match setting("AI_CORE_MANUAL")?.as_deref() {
        None | Some("0") => false,
        Some("1") if access == tools::Access::Admin => true,
        _ => anyhow::bail!("Manual startup requires AI_CORE_MANUAL=1 and AI_CORE_ACCESS=admin"),
    };
    let port = setting("AI_CORE_P2P_PORT")?
        .unwrap_or_else(|| "4002".to_owned())
        .parse::<u16>()?;
    ensure!(
        port != 0 && port != 4001,
        "Choose a nonzero peer port distinct from API port 4001"
    );
    let root = PathBuf::from(
        setting("AI_CORE_HOME")?.context("Set AI_CORE_HOME to a private absolute directory")?,
    );
    let listener = TcpListener::bind("127.0.0.1:4001")
        .await
        .context("Cannot bind AI-CORE on 127.0.0.1:4001")?;
    ensure!(root.is_absolute(), "AI_CORE_HOME must be absolute");
    ensure!(!root.is_symlink(), "Profile must not be a symlink");
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(&root)?;
    let owner = Agent::owner(format!("Bearer {token}"), access);
    let agents = owner.configured()?;
    let api = Arc::new(Api {
        engine: Default::default(),
        root,
        port,
        profile: None,
        owner,
        agents,
        jobs: Default::default(),
        audit: Default::default(),
        subscribers: Arc::new(tokio::sync::Semaphore::new(6)),
        room_subscribers: Arc::new(tokio::sync::Semaphore::new(
            events::MAX_ROOM_EVENT_SUBSCRIBERS,
        )),
    });
    let result = async {
        if !manual {
            start(&api).await?;
        }
        eprintln!("AI-CORE ready at http://127.0.0.1:4001 (access={access:?}, manual={manual})");
        serve(listener, api.clone(), stop_signal()).await
    }
    .await;
    api.shutdown().await?;
    result
}

#[cfg(test)]
mod tests;
