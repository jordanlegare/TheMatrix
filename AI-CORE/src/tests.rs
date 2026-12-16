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
        bearer: format!("Bearer {token}"),
        access: tools::Access::Read,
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
        bearer: "Bearer test".into(),
        access: tools::Access::Admin,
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
    let enabled = tools::examples(&api);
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
    let invoke = |value: Value| tools::execute(&api, serde_json::from_value(value).unwrap());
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
    for (tool, code) in [
        ("snapshot", 200),
        ("suspend", 200),
        ("snapshot", 503),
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
