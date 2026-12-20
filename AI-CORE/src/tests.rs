use super::*;
use reqwest::Client;

#[test]
fn validate_secrets_and_reject_extra_fields() {
    assert!(secret("key", &"ab".repeat(32)).is_ok());
    for invalid in [String::new(), "ab".repeat(31), "zz".repeat(32)] {
        assert!(secret("key", &invalid).is_err());
    }
    for invalid in [
        json!({"tool":"status","token":"bad"}),
        json!({"tool":"connected_peers","offset":-1}),
        json!({"tool":"download","transfer_id":"a"}),
        json!({"tool":"matrix.connect","password":"bad"}),
        json!({"tool":"verified_download","transfer_id":"a","path":"bad"}),
    ] {
        assert!(serde_json::from_value::<tools::Call>(invalid).is_err());
    }
}

#[tokio::test]
async fn offline_http_uses_the_running_sdk() -> Result<()> {
    let root = tempfile::tempdir()?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let engine = Engine::new(
        root.path().join("data").display().to_string(),
        root.path().join("downloads").display().to_string(),
        port,
    )?;
    let identity = engine.resume().await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let token = "cd".repeat(32);
    let state = Api {
        engine: tokio::sync::Mutex::new(Some(engine.clone())),
        root: root.path().to_owned(),
        port,
        owner: Agent::owner(format!("Bearer {token}"), tools::Access::Read),
        agents: vec![],
        jobs: Default::default(),
        audit: Default::default(),
        profile: None,
        subscribers: Arc::new(tokio::sync::Semaphore::new(6)),
        room_subscribers: Arc::new(tokio::sync::Semaphore::new(
            events::MAX_ROOM_EVENT_SUBSCRIBERS,
        )),
    };
    let (stop, done) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(listener, Arc::new(state), async {
        let _ = done.await;
    }));
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()?;
    let status = || http.get(format!("{url}/status"));
    let call = || http.post(format!("{url}/call")).bearer_auth(&token);
    assert_eq!(status().send().await?.status(), 401);
    assert_eq!(status().bearer_auth("wrong").send().await?.status(), 401);
    assert_eq!(
        status()
            .bearer_auth(&token)
            .header("Origin", "https://example.org")
            .send()
            .await?
            .status(),
        401
    );
    let snapshot = status()
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(snapshot["network"]["peer_id"], identity.peer_id);
    assert_eq!(snapshot["engine"]["phase"], "Running");

    let capabilities = http
        .get(format!("{url}/tools"))
        .bearer_auth(&token)
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert!(
        !capabilities["examples"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["tool"] == "matrix.send")
    );
    for (input, expected) in [
        (json!({"tool":"catalogue","offset":0}), 200),
        (json!({"tool":"connected_peers","offset":0}), 200),
        (json!({"tool":"local_transfers","after":""}), 200),
        (
            json!({"tool":"verified_download","transfer_id":"absent"}),
            200,
        ),
        (json!({"tool":"seed","transfer_id":"absent"}), 409),
        (json!({"tool":"matrix.send","body":"private"}), 403),
        (json!({"tool":"shutdown"}), 403),
        (
            json!({"tool":"matrix.share","room_id":"x","filename":"x","size":1}),
            403,
        ),
        (json!({"tool":"cancel","transfer_id":"x"}), 403),
        (
            json!({"tool":"download","transfer_id":"x","digest":"y","provider":"z"}),
            403,
        ),
        (json!({"tool":"matrix.refresh_timeline"}), 409),
        (json!({"tool":"matrix.snapshot"}), 409),
        (json!({"tool":"admin","password":"private"}), 400),
        (json!({"tool":"matrix.send","body":"x".repeat(327681)}), 413),
    ] {
        let reply = call().json(&input).send().await?;
        assert_eq!(reply.status(), expected, "{}", input["tool"]);
        let body = reply.text().await?;
        assert!(!body.contains("private") && !body.contains(&token));
        if input["tool"] == "verified_download" {
            assert_eq!(
                serde_json::from_str::<Value>(&body)?,
                json!({"filename":null})
            );
        }
    }
    assert_eq!(call().body("{}").send().await?.status(), 415);
    stop.send(()).unwrap();
    server.await??;
    engine.shutdown().await?;
    Ok(())
}

fn fixture(root: &std::path::Path, port: u16) -> Api {
    Api {
        engine: Default::default(),
        root: root.to_owned(),
        port,
        owner: Agent::owner("Bearer test".into(), tools::Access::Admin),
        agents: vec![],
        jobs: Default::default(),
        audit: Default::default(),
        profile: None,
        subscribers: Arc::new(tokio::sync::Semaphore::new(6)),
        room_subscribers: Arc::new(tokio::sync::Semaphore::new(
            events::MAX_ROOM_EVENT_SUBSCRIBERS,
        )),
    }
}

#[test]
fn discovery_matches_production_uniffi_surface() {
    use std::collections::BTreeSet;
    let mut expected = BTreeSet::new();
    for src in [
        include_str!("../../crates/thematrix-ffi/src/lib.rs"),
        include_str!("../../crates/thematrix-ffi/src/network.rs"),
    ] {
        for line in src.lines().map(str::trim) {
            if let Some(method) = line
                .strip_prefix("pub fn ")
                .or_else(|| line.strip_prefix("pub async fn "))
            {
                expected.insert(method.split('(').next().unwrap().to_owned());
            }
        }
    }
    // Listener selection and the local room event stream are Rust-only adapters.
    assert!(expected.remove("new_loopback"));
    assert!(expected.remove("subscribe_matrix_notifications"));
    // MatrixAction variants are individual tools, not a second generic tool.
    assert!(expected.remove("matrix_command"));
    let actions = include_str!("../../crates/thematrix-ffi/src/matrix.rs")
        .split_once("pub enum MatrixAction {")
        .unwrap()
        .1
        .split_once("\n}")
        .unwrap()
        .0;
    for line in actions.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let name = line.split([' ', ',']).next().unwrap();
        let mut tool = String::from("matrix.");
        for (i, c) in name.chars().enumerate() {
            if i != 0 && c.is_uppercase() {
                tool.push('_');
            }
            tool.push(c.to_ascii_lowercase());
        }
        expected.insert(tool);
    }
    let api = fixture(std::path::Path::new("/unused"), 4002);
    let enabled = catalog::discovery(&api.owner);
    let mut actual = BTreeSet::new();
    for example in enabled["examples"].as_array().unwrap() {
        serde_json::from_value::<tools::Call>(example.clone()).unwrap();
        assert!(actual.insert(example["tool"].as_str().unwrap().to_owned()));
    }
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn lifecycle_events_and_fresh_worker_handles() -> Result<()> {
    let root = tempfile::tempdir()?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let api = fixture(root.path(), port);
    let invoke = |value: Value| execute(&api, &api.owner, serde_json::from_value(value).unwrap());
    assert_eq!(invoke(json!({"tool":"new"})).await.status(), 200);
    assert_eq!(invoke(json!({"tool":"new"})).await.status(), 429);
    assert_eq!(
        invoke(json!({"tool":"configure_relay_only","enabled":false}))
            .await
            .status(),
        200
    );
    let (event, resume) = tokio::join!(
        invoke(json!({"tool":"wait_for_change","revision":0})),
        invoke(json!({"tool":"resume"}))
    );
    assert_eq!(resume.status(), 200);
    let status: Value = serde_json::from_slice(&event.into_body().collect().await?.to_bytes())?;
    assert!(status["revision"].as_u64().unwrap() > 0);
    assert_eq!(invoke(json!({"tool":"snapshot"})).await.status(), 200);
    assert_eq!(invoke(json!({"tool":"suspend"})).await.status(), 200);
    // Suspension removes the worker; EngineError::NotRunning maps to 409.
    let suspended = invoke(json!({"tool":"snapshot"})).await;
    assert_eq!(suspended.status(), StatusCode::CONFLICT);
    let body: Value = serde_json::from_slice(&suspended.into_body().collect().await?.to_bytes())?;
    assert_eq!(
        body,
        json!({"code":"state_conflict", "error":"engine worker is not running", "status":409})
    );
    for (tool, code) in [
        ("resume", 200),
        ("network", 200),
        ("shutdown", 200),
        ("status", 409),
        ("new", 200),
        ("shutdown", 200),
    ] {
        assert_eq!(invoke(json!({"tool":tool})).await.status(), code, "{tool}");
    }
    Ok(())
}

#[tokio::test]
async fn manual_http_session_observes_shutdown_without_peer_network() -> Result<()> {
    let root = tempfile::tempdir()?;
    let api = Arc::new(fixture(root.path(), 4002));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1/call", listener.local_addr()?);
    let (stop, done) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(listener, api.clone(), async {
        let _ = done.await;
    }));
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()?;
    let call = |input: Value| http.post(&url).bearer_auth("test").json(&input).send();
    assert_eq!(http.post(&url).send().await?.status(), 401);
    assert_eq!(
        call(json!({"tool":"matrix.connect","password":"invalid"}))
            .await?
            .status(),
        400
    );
    assert_eq!(call(json!({"tool":"new"})).await?.status(), 200);
    let status = call(json!({"tool":"status"}))
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(status["engine"]["phase"], "Suspended");
    let engine = api.engine.lock().await.clone().unwrap();
    let wait = call(json!({"tool":"wait_for_change","revision":0}));
    let close = async {
        // The HTTP observer must acquire its handle before the slot is released.
        while Arc::strong_count(&engine) < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        call(json!({"tool":"shutdown"})).await
    };
    let (changed, closed) =
        timeout(Duration::from_secs(10), async { tokio::join!(wait, close) }).await?;
    assert!(
        changed?.json::<Value>().await?["revision"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(closed?.status(), 200);
    stop.send(()).unwrap();
    server.await??;
    Ok(())
}

#[test]
fn scoped_policy_fails_closed_and_discovery_matches_all_schemas() {
    let api = fixture(std::path::Path::new("/unused"), 4002);
    let owner = Agent::owner("Bearer test".into(), tools::Access::Read);
    let token = "af".repeat(32);
    let rule = json!({"name":"reader","token":token,"access":"read","allow":["status"]});
    for config in [
        json!([rule, rule]),
        json!([{"name":"a","token":token,"access":"admin","allow":["new"]}]),
        json!([{"name":"a","token":token,"access":"read","allow":["matrix.send"]}]),
        json!([{"name":"a","token":token,"access":"read","allow":["unknown"]}]),
        json!([{"name":"a","token":token,"access":"read","allow":[]}]),
    ] {
        assert!(owner.parse(&config.to_string(), None).is_err());
    }
    assert!(
        owner
            .parse(&json!([rule]).to_string(), Some(&token))
            .is_err()
    );
    let spec = catalog::openapi(&api.owner);
    let mut ids = std::collections::BTreeSet::new();
    for call in catalog::visible(&api.owner) {
        let descriptor = catalog::mcp_tool(&call);
        let operation = &spec["paths"][format!("/v1/tools/{}", call.name())]["post"];
        assert!(ids.insert(operation["operationId"].as_str().unwrap()));
        assert_eq!(
            operation["requestBody"]["content"]["application/json"]["schema"],
            descriptor["inputSchema"]
        );
        assert!(!call.description().is_empty());
        let mut args = json!(call);
        args.as_object_mut().unwrap().remove("tool");
        assert_eq!(named_call(call.name(), args).unwrap().name(), call.name());
    }
    assert_eq!(ids.len(), 50);
}

#[tokio::test]
async fn agent_contracts_and_job_isolation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut api = fixture(root.path(), 4002);
    let token = "ac".repeat(32);
    api.agents = api.owner.parse(
        &json!([{"name":"probe","token":token,"access":"read","allow":["engine_api_version"]}])
            .to_string(),
        None,
    )?;
    let api = Arc::new(api);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let (stop, done) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(listener, api.clone(), async {
        let _ = done.await;
    }));
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()?;
    let get = |path: &str| http.get(format!("{url}{path}")).bearer_auth(&token);
    let post = |path: &str| http.post(format!("{url}{path}")).bearer_auth(&token);
    let mcp = |method: &str, params: Value| {
        post("/mcp")
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","method":method,"params":params,"id":"a"}))
    };
    assert_eq!(get("/mcp").send().await?.status(), 405);
    assert_eq!(
        mcp("ping", json!({}))
            .header("Origin", "https://example.org")
            .send()
            .await?
            .status(),
        403
    );
    assert_eq!(
        mcp("ping", json!({}))
            .header("MCP-Protocol-Version", "invalid")
            .send()
            .await?
            .status(),
        400
    );
    let init=mcp("initialize",json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}})).send().await?.json::<Value>().await?;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let notification = post("/mcp")
        .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .send()
        .await?;
    assert_eq!(notification.status(), 202);
    assert!(notification.bytes().await?.is_empty());
    let list = mcp("tools/list", json!({}))
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 1);
    let reply = mcp("tools/call", json!({"name":"engine_api_version"}))
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(reply["result"]["structuredContent"]["result"], 2);
    for input in [
        json!({"name":"new"}),
        json!({"name":"engine_api_version","arguments":{"tool":"new"}}),
    ] {
        let reply = mcp("tools/call", input)
            .send()
            .await?
            .json::<Value>()
            .await?;
        assert_eq!(reply["error"]["code"], -32602);
    }
    let spec = get("/openapi.json").send().await?.json::<Value>().await?;
    assert_eq!(spec["openapi"], "3.1.1");
    assert!(spec["paths"]["/v1/tools/new"].is_null());
    assert_eq!(
        post("/v1/tools/engine_api_version")
            .json(&json!({}))
            .send()
            .await?
            .json::<Value>()
            .await?,
        2
    );
    for route in ["/v1/call", "/v1/jobs", "/v1/tools/new"] {
        let body = if route.ends_with("new") {
            json!({})
        } else {
            json!({"tool":"new"})
        };
        assert_eq!(post(route).json(&body).send().await?.status(), 403);
    }
    for path in ["/v1/events", "/v1/ws", "/v1/status"] {
        assert_eq!(get(path).send().await?.status(), 403);
    }
    let mut event = http
        .get(format!("{url}/v1/events"))
        .bearer_auth("test")
        .send()
        .await?;
    assert_eq!(event.headers()["content-type"], "text/event-stream");
    assert!(
        event
            .chunk()
            .await?
            .unwrap()
            .starts_with(b"event: snapshot")
    );
    let body = json!({"tool":"engine_api_version"});
    let job = post("/v1/jobs")
        .header("X-AI-Core-Task", "test")
        .json(&body)
        .send()
        .await?
        .json::<Value>()
        .await?;
    let path = format!("/v1/jobs/{}", job["id"].as_str().unwrap());
    assert_eq!(
        http.post(format!("{url}/v1/jobs"))
            .bearer_auth("test")
            .header("X-AI-Core-Task", "test")
            .json(&body)
            .send()
            .await?
            .status(),
        409
    );
    assert_eq!(
        http.get(format!("{url}{path}"))
            .bearer_auth("test")
            .send()
            .await?
            .status(),
        404
    );
    timeout(Duration::from_secs(5), async {
        loop {
            let row = get(&path)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            if row["state"] != "running" {
                assert_eq!(row["output"]["result"], 2);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert_eq!(
        http.delete(format!("{url}{path}"))
            .bearer_auth(&token)
            .send()
            .await?
            .status(),
        200
    );
    assert_eq!(get(&path).send().await?.status(), 404);
    let audit = std::fs::read_to_string(root.path().join("agent-audit.jsonl"))?;
    assert!(audit.contains("probe") && !audit.contains(&token));
    assert!(api.engine.lock().await.is_none());
    stop.send(()).unwrap();
    server.await??;
    Ok(())
}

#[tokio::test]
async fn websocket_requires_auth_and_sends_a_snapshot() -> Result<()> {
    use futures_util::StreamExt;
    use hyper_tungstenite::{WebSocketStream, tungstenite::protocol::Role};
    let root = tempfile::tempdir()?;
    let api = Arc::new(fixture(root.path(), 4002));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1/ws", listener.local_addr()?);
    let (stop, done) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(listener, api, async {
        let _ = done.await;
    }));
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let handshake = || {
        http.get(&url)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
    };
    assert_eq!(handshake().send().await?.status(), 401);
    let reply = handshake().bearer_auth("test").send().await?;
    assert_eq!(reply.status(), 101);
    let mut ws = WebSocketStream::from_raw_socket(reply.upgrade().await?, Role::Client, None).await;
    let message = timeout(Duration::from_secs(5), ws.next())
        .await?
        .context("no event")??;
    assert_eq!(
        serde_json::from_str::<Value>(message.to_text()?)?,
        json!({"engine":null})
    );
    ws.close(None).await?;
    stop.send(()).unwrap();
    server.await??;
    Ok(())
}
