//! One local HTTP listener and one SDK-owned engine. No desktop or binding generator.
mod tools;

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
use subtle::ConstantTimeEq;
use thematrix_ffi::{Engine, matrix::MatrixAction};
use tokio::{net::TcpListener, task::JoinSet, time::timeout};

struct Api {
    engine: tokio::sync::Mutex<Option<Arc<Engine>>>,
    root: PathBuf,
    port: u16,
    bearer: String,
    access: tools::Access,
}

impl Api {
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
        engine.unlock_identity(profile_key(&api.bearer)?).await?;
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

type Reply = Response<Full<Bytes>>;

fn respond(status: StatusCode, data: Value) -> Reply {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(data.to_string())))
        .expect("static response headers")
}

fn error(status: StatusCode, message: &str) -> Reply {
    respond(status, json!({"error":message}))
}

async fn handle(api: &Api, request: Request<Incoming>) -> Reply {
    let headers = request.headers();
    if headers.contains_key(header::ORIGIN)
        || headers.get_all(header::AUTHORIZATION).iter().count() != 1
        || !headers
            .get(header::AUTHORIZATION)
            .is_some_and(|v| bool::from(v.as_bytes().ct_eq(api.bearer.as_bytes())))
    {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    match (request.method(), request.uri().path()) {
        (&Method::GET, "/v1/tools") => respond(StatusCode::OK, tools::examples(api)),
        (&Method::GET, "/v1/status") => tools::execute(api, tools::Call::Status {}).await,
        (&Method::POST, "/v1/call") => {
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
            let Ok(body) = Limited::new(request.into_body(), 320 * 1024)
                .collect()
                .await
            else {
                return error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "invalid body or over 320 KiB",
                );
            };
            match serde_json::from_slice(&body.to_bytes()) {
                Ok(call) => tools::execute(api, call).await,
                Err(_) => error(StatusCode::BAD_REQUEST, "invalid call, see GET /v1/tools"),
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
            socket = listener.accept(), if clients.len() < 16 => {
                let (socket, _) = socket?;
                let api = api.clone();
                clients.spawn(async move {
                    let service = service_fn(|request| async {
                        Ok::<_, Infallible>(handle(&api, request).await)
                    });
                    // One request per connection. Bound idle headers, bodies and stalled readers.
                    let conn = http1::Builder::new().keep_alive(false).max_buf_size(16384)
                        .serve_connection(TokioIo::new(socket), service);
                    let _ = timeout(Duration::from_secs(60), conn).await;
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
        ensure!(
            arg == "generate-secret" && env::args_os().len() == 2,
            "Usage: AI-CORE [generate-secret]"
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
    let api = Arc::new(Api {
        engine: Default::default(),
        root,
        port,
        bearer: format!("Bearer {token}"),
        access,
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
