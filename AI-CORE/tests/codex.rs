//! Exercise the actual executable and both authenticated MCP roles across processes.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn binary() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_AI-CORE"));
    cmd.env_remove("AI_CORE_PAIR_CONFIG");
    cmd
}

struct Session(Child);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn paired_session_connects_two_clients_and_cleans_up() {
    assert!(
        !binary()
            .args(["codex", "--live", "--check"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !binary()
            .args(["codex", "--live", "--control-only"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut process = Session(
        binary()
            .args(["codex", "--control-only"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = process.0.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(BufReader::new(stdout).lines().next());
    });
    let line = rx
        .recv_timeout(Duration::from_secs(30))
        .unwrap()
        .unwrap()
        .unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    let dir = Path::new(ready["session"].as_str().unwrap());
    assert_eq!(ready["ready"]["admin"]["tools"], 50);
    assert_eq!(ready["ready"]["peer"]["tools"], 28);
    assert_eq!(ready["ready"]["peer"]["phase"], "Suspended");
    assert!(!line.contains("Bearer"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    let mut clients = vec![];
    for role in ["admin", "peer"] {
        let mut child = binary()
            .arg("agent")
            .arg(dir.join(role))
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for message in [
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
            json!({"method":"notifications/initialized"}),
            json!({"id":2,"method":"tools/list"}),
            json!({"id":3,"method":"tools/call","params":{"name":"status","arguments":{}}}),
        ] {
            let mut rpc = message;
            rpc["jsonrpc"] = json!("2.0");
            writeln!(input, "{rpc}").unwrap();
        }
        clients.push((role, child));
    }
    for (role, child) in clients {
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        let replies: Vec<Value> = result
            .stdout
            .split(|b| *b == b'\n')
            .filter(|b| !b.is_empty())
            .map(|b| serde_json::from_slice(b).unwrap())
            .collect();
        assert_eq!(replies.len(), 3);
        let tools = replies[1]["result"]["tools"].as_array().unwrap();
        assert_eq!(
            tools.iter().any(|t| t["name"] == "shutdown"),
            role == "admin"
        );
        assert_eq!(
            replies[2]["result"]["structuredContent"]["result"]["engine"]["phase"],
            "Suspended"
        );
    }
    let denied = binary()
        .arg("agent")
        .arg(dir.join("peer"))
        .args(["call", "shutdown"])
        .output()
        .unwrap();
    assert!(!denied.status.success());
    let report = binary()
        .arg("agent")
        .arg(dir.join("admin"))
        .arg("report")
        .output()
        .unwrap();
    assert!(report.status.success());
    std::fs::write(dir.join("stop"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(exit) = process.0.try_wait().unwrap() {
            assert!(exit.success());
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!dir.exists());
}

#[cfg(unix)]
#[test]
fn connector_exposes_only_the_selected_test() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".thematrix-ai-core/demo");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("pair.json");
    let account = |name: &str, key: &str| json!({"user_id":format!("@{name}:example.org"),"homeserver":"https://example.org","profile_key":key.repeat(64)});
    let config = json!({"room_id":format!("!{}","a".repeat(43)),"admin":account("one","1"),"peer":account("two","2")});
    std::fs::write(&path, config.to_string()).unwrap();
    for (file, mode) in [(&dir, 0o700), (&path, 0o600)] {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    let mut proc = binary()
        .env("HOME", home.path())
        .args(["connector", "stdio", "demo", "file"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = proc.stdin.take().unwrap();
    for (id, method, params) in [
        (1, "initialize", json!({"protocolVersion":"2025-06-18"})),
        (2, "tools/list", json!({})),
        (
            3,
            "tools/call",
            json!({"name":"start_sdk_test","arguments":{"room_id":"other"}}),
        ),
        (
            4,
            "tools/call",
            json!({"name":"sdk_test_status","arguments":{}}),
        ),
    ] {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
    }
    drop(input);
    let output = proc.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("example.org") && !text.contains("profile_key"));
    let replies: Vec<Value> = text
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 2);
    assert_eq!(replies[2]["error"]["code"], -32602);
    assert_eq!(
        replies[3]["result"]["structuredContent"],
        json!({"mode":"file","phase":"ready"})
    );
}
