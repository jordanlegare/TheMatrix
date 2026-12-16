//! One scoped run per server process. No account data or arbitrary Matrix input over MCP.
use super::*;
use http_body_util::{BodyExt, Limited};
use hyper::{
    Method, Request, StatusCode, body::Incoming, header, server::conn::http1, service::service_fn,
};
use hyper_util::rt::TokioIo;
use std::io::IsTerminal;
use tokio::sync::Mutex;

struct Server {
    dir: PathBuf,
    mode: String,
    stdio: bool,
    state: Mutex<Value>,
}
impl Server {
    async fn start(self: &Arc<Self>) {
        let mut state = self.state.lock().await;
        if state["phase"] != "ready" {
            return;
        }
        *state = json!({"phase":if self.stdio{"running"}else{"awaiting_terminal_approval"}});
        let server = self.clone();
        tokio::spawn(async move {
            if !server.stdio {
                eprintln!(
                    "ChatGPT requested the {} test. Type RUN here to allow this one exchange.",
                    server.mode
                );
                let (tx, rx) = tokio::sync::oneshot::channel();
                std::thread::spawn(move || {
                    let mut line = String::new();
                    let _ = tx.send(
                        std::io::stdin().read_line(&mut line).is_ok() && line.trim() == "RUN",
                    );
                });
                let approved = matches!(timeout(Duration::from_secs(120), rx).await, Ok(Ok(true)));
                if !approved {
                    *server.state.lock().await = json!({"phase":"declined"});
                    return;
                }
                *server.state.lock().await = json!({"phase":"running"});
            }
            let result = run(&server.dir, &server.mode).await;
            *server.state.lock().await = match result {
                Ok(report) => json!({"phase":"complete","report":report}),
                Err(e) => {
                    eprintln!("Local SDK test failed: {e}");
                    json!({"phase":"failed","message":"Inspect the local terminal and room before retrying. A write may have completed."})
                }
            };
        });
    }
    fn tools(&self) -> Value {
        let action = if self.mode == "file" {
            "Post an initiation, share one random 1 MB file via P2P and post a verified receipt"
        } else {
            "Exchange one greeting and acknowledgement"
        };
        let tool = |name: &str, description: &str, read: bool| {
            json!({
            "name":name,"description":description,
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":read,"destructiveHint":false,"openWorldHint":!read,"idempotentHint":true}
            })
        };
        json!({"tools":[tool("start_sdk_test",&format!("{action} in the locally selected encrypted room. Only on explicit request. Run once then poll sdk_test_status."),false),
 tool("sdk_test_status","Check the armed mode and current run. Only complete with verified=true confirms both receipts.",true)]})
    }
    async fn dispatch(self: &Arc<Self>, msg: Value) -> Option<Value> {
        let id = &msg["id"];
        let err = |code: i32, message: &str| {
            Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
        };
        if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
            return err(-32600, "Invalid request");
        }
        msg.get("id")?;
        if !id.is_string() && !id.is_i64() && !id.is_u64() {
            return err(-32600, "Invalid id");
        }
        let p = &msg["params"];
        let result = match msg["method"].as_str()? {
            "initialize" => {
                let v = p["protocolVersion"].as_str().unwrap_or_default();
                json!({"protocolVersion":if mcp::VERSIONS.contains(&v){v}else{mcp::VERSION},
 "serverInfo":{"name":"TheMatrix SDK tests","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{"listChanged":false}},
 "instructions":"Check sdk_test_status first. Never request credentials. Start once on explicit request. Poll every 10 seconds and report only verified results."})
            }
            "ping" => json!({}),
            "tools/list" => self.tools(),
            "tools/call" => {
                if p.get("arguments")
                    .is_some_and(|a| !a.as_object().is_some_and(|m| m.is_empty()))
                {
                    return err(-32602, "This tool accepts no arguments");
                }
                match p["name"].as_str() {
                    Some("start_sdk_test") => self.start().await,
                    Some("sdk_test_status") => {}
                    _ => return err(-32602, "Unknown tool"),
                }
                let mut report = self.state.lock().await.clone();
                report["mode"] = json!(self.mode);
                json!({"isError":false,"structuredContent":report,"content":[{"type":"text","text":report.to_string()}]})
            }
            _ => return err(-32601, "Unknown method"),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
    async fn handle(self: &Arc<Self>, req: Request<Incoming>) -> crate::Reply {
        let bad = |code| crate::respond(code, json!({"error":"Rejected MCP request"}));
        if req.uri().path() != "/mcp" {
            return bad(StatusCode::NOT_FOUND);
        }
        if req.method() != Method::POST {
            return bad(StatusCode::METHOD_NOT_ALLOWED);
        }
        if req.headers().contains_key(header::ORIGIN) {
            return bad(StatusCode::FORBIDDEN);
        }
        if !req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(';').next() == Some("application/json"))
        {
            return bad(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let Ok(body) = Limited::new(req.into_body(), 65536).collect().await else {
            return bad(StatusCode::PAYLOAD_TOO_LARGE);
        };
        let Ok(msg) = serde_json::from_slice(&body.to_bytes()) else {
            return mcp::parse_error();
        };
        match self.dispatch(msg).await {
            Some(v) => crate::respond(StatusCode::OK, v),
            None => hyper::Response::builder()
                .status(StatusCode::ACCEPTED)
                .body(crate::full(String::new()))
                .unwrap(),
        }
    }
}

pub(super) async fn serve(dir: PathBuf, mode: String, stdio: bool) -> Result<()> {
    let server = Arc::new(Server {
        dir,
        mode,
        stdio,
        state: Mutex::new(json!({"phase":"ready"})),
    });
    if stdio {
        return mcp::bridge(|line| {
            let s = server.clone();
            async move {
                let msg = serde_json::from_slice(&line)?;
                Ok(match s.dispatch(msg).await {
                    Some(v) => Bytes::from(serde_json::to_vec(&v)?),
                    None => Bytes::new(),
                })
            }
        })
        .await;
    }
    ensure!(
        std::io::stdin().is_terminal(),
        "serve requires an interactive private terminal"
    );
    let listener = TcpListener::bind(("127.0.0.1", 4010)).await?;
    eprintln!(
        "Private SDK test endpoint http://127.0.0.1:4010/mcp · mode {} · single user only",
        server.mode
    );
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
        _=stop_signal()=>return Ok(()),
        Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},
        sock=listener.accept(),if tasks.len()<8=>{
        let s=server.clone();
        let io=TokioIo::new(sock?.0);
        tasks.spawn(async move{
        let svc=service_fn(|r|async{Ok::<_,std::convert::Infallible>(s.handle(r).await)});
        let _=timeout(Duration::from_secs(15),http1::Builder::new().keep_alive(false).max_buf_size(16384).serve_connection(io,svc)).await;
        });
        }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn bounded_mcp() {
        let server = Arc::new(Server {
            dir: PathBuf::new(),
            mode: "file".into(),
            stdio: true,
            state: Mutex::new(json!({"phase":"ready"})),
        });
        let mut req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"start_sdk_test","arguments":{"password":"never"}}});
        assert!(server.dispatch(req.clone()).await.unwrap()["error"].is_object());
        req["params"]["arguments"] = json!({});
        req.as_object_mut().unwrap().remove("id");
        assert!(server.dispatch(req.clone()).await.is_none());
        assert_eq!(server.state.lock().await["phase"], "ready");
        req["id"] = json!(2);
        req["params"]["name"] = json!("sdk_test_status");
        let status = server.dispatch(req.clone()).await.unwrap();
        assert_eq!(status["result"]["structuredContent"]["phase"], "ready");
        *server.state.lock().await = json!({"phase":"complete"});
        req["params"]["name"] = json!("start_sdk_test");
        assert_eq!(
            server.dispatch(req).await.unwrap()["result"]["structuredContent"]["phase"],
            "complete"
        );
        assert_eq!(server.tools()["tools"].as_array().unwrap().len(), 2);
    }
}
