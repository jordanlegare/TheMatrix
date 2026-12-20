//! M2 protocol client and fake subprocess exercise. No live backend is started.

mod fixture;
mod process;

use std::{collections::VecDeque, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf, WriteHalf},
    time::timeout,
};

const MAX_FRAME: usize = 1024 * 1024;
const MAX_EARLY_COMPLETIONS: usize = 16;
const MAX_REPLY_BYTES: usize = 8192;
const MAX_BUFFERED_REPLIES: usize = 32;
const DEADLINE: Duration = Duration::from_secs(5);

struct Wire<T> {
    read: BufReader<ReadHalf<T>>,
    write: WriteHalf<T>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Wire<T> {
    fn new(stream: T) -> Self {
        let (read, write) = tokio::io::split(stream);
        Self {
            read: BufReader::new(read),
            write,
        }
    }

    async fn recv(&mut self) -> Result<Value> {
        let mut line = Vec::new();
        loop {
            let chunk = self.read.fill_buf().await?;
            ensure!(
                !chunk.is_empty(),
                "app-server closed before a full response"
            );
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let n = newline.unwrap_or(chunk.len());
            ensure!(
                line.len() + n <= MAX_FRAME,
                "app-server frame exceeds size limit"
            );
            line.extend_from_slice(&chunk[..n]);
            self.read.consume(n + usize::from(newline.is_some()));
            if newline.is_some() {
                let frame: Value =
                    serde_json::from_slice(&line).context("invalid app-server JSON")?;
                ensure!(frame.is_object(), "app-server frame is not an object");
                return Ok(frame);
            }
        }
    }

    async fn send(&mut self, frame: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(frame)?;
        ensure!(
            bytes.len() <= MAX_FRAME,
            "outgoing app-server frame exceeds size limit"
        );
        bytes.push(b'\n');
        self.write.write_all(&bytes).await?;
        self.write.flush().await?;
        Ok(())
    }
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Terminal {
    Completed,
    Interrupted,
    Failed,
}

#[derive(Deserialize)]
struct ReportedTurn {
    id: String,
    status: Terminal,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Completion {
    thread_id: String,
    turn: ReportedTurn,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentReply {
    thread_id: String,
    turn_id: String,
    item: TextItem,
}

#[derive(Deserialize)]
struct TextItem {
    id: String,
    text: String,
}

struct TurnResult {
    status: Terminal,
    replies: Vec<String>,
}

struct Turn {
    thread: String,
    id: String,
}

struct Client<T> {
    wire: Wire<T>,
    next: u64,
    initialized: bool,
    usable: bool,
    completed: VecDeque<Completion>,
    replies: Vec<AgentReply>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Client<T> {
    fn new(stream: T) -> Self {
        Self {
            wire: Wire::new(stream),
            next: 1,
            initialized: false,
            usable: true,
            completed: VecDeque::new(),
            replies: Vec::new(),
        }
    }

    async fn initialize(&mut self) -> Result<()> {
        ensure!(!self.initialized, "app-server already initialized");
        self.call(
            "initialize",
            json!({"clientInfo":{
                "name":"thematrix_ai_core", "title":"TheMatrix AI-CORE",
                "version":env!("CARGO_PKG_VERSION")
            }}),
        )
        .await?;
        match timeout(DEADLINE, self.wire.send(&json!({"method":"initialized"}))).await {
            Ok(Ok(())) => {
                self.initialized = true;
                Ok(())
            }
            _ => {
                self.usable = false;
                bail!("app-server initialization notification failed")
            }
        }
    }

    async fn thread(&mut self, existing: Option<&str>) -> Result<String> {
        ensure!(self.initialized, "app-server not initialized");
        let value = match existing {
            Some(id) => self.call("thread/resume", json!({
                "threadId":id, "excludeTurns":true, "approvalPolicy":"never", "sandbox":"read-only"
            })).await?,
            None => self.call("thread/start", json!({
                "ephemeral":false, "approvalPolicy":"never", "sandbox":"read-only"
            })).await?,
        };
        let id = field_id(&value, "/thread/id")?;
        ensure!(
            existing.is_none_or(|old| old == id),
            "app-server resumed a different thread"
        );
        Ok(id)
    }

    async fn start(&mut self, thread: &str, prompt: &str) -> Result<Turn> {
        ensure!(self.initialized, "app-server not initialized");
        let value = self
            .call(
                "turn/start",
                json!({
                    "threadId":thread, "input":[{"type":"text", "text":prompt, "text_elements":[]}]
                }),
            )
            .await?;
        Ok(Turn {
            thread: thread.to_owned(),
            id: field_id(&value, "/turn/id")?,
        })
    }

    async fn interrupt(&mut self, turn: &Turn) -> Result<()> {
        ensure!(self.initialized, "app-server not initialized");
        self.call(
            "turn/interrupt",
            json!({"threadId":turn.thread,"turnId":turn.id}),
        )
        .await?;
        Ok(())
    }

    async fn wait(&mut self, turn: &Turn) -> Result<TurnResult> {
        ensure!(self.usable, "app-server transport is no longer usable");
        let outcome = timeout(DEADLINE, async {
            loop {
                if let Some(index) = self
                    .completed
                    .iter()
                    .position(|event| event.thread_id == turn.thread && event.turn.id == turn.id)
                {
                    let status = self
                        .completed
                        .remove(index)
                        .expect("matched entry")
                        .turn
                        .status;
                    let mut replies = Vec::new();
                    self.replies.retain(|reply| {
                        let matches = reply.thread_id == turn.thread && reply.turn_id == turn.id;
                        if matches && status == Terminal::Completed {
                            replies.push(reply.item.text.clone());
                        }
                        !matches
                    });
                    return Ok(TurnResult { status, replies });
                }
                let frame = self.wire.recv().await?;
                ensure!(
                    frame.get("id").is_none(),
                    "unexpected app-server request or response"
                );
                self.record_notification(frame)?;
            }
        })
        .await;
        self.settle(outcome, "app-server completion timed out")
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        ensure!(self.usable, "app-server transport is no longer usable");
        let id = self.next;
        self.next = id
            .checked_add(1)
            .context("app-server request IDs exhausted")?;
        let outcome = timeout(DEADLINE, async {
            self.wire
                .send(&json!({"id":id, "method":method, "params":params}))
                .await?;
            loop {
                let frame = self.wire.recv().await?;
                if frame.get("id").is_none() {
                    self.record_notification(frame)?;
                    continue;
                }
                ensure!(
                    frame.get("method").is_none(),
                    "app-server requested unsupported client action"
                );
                ensure!(
                    frame["id"].as_u64() == Some(id),
                    "app-server returned a different request ID"
                );
                ensure!(
                    frame.get("error").is_none(),
                    "app-server rejected a lifecycle request"
                );
                return frame
                    .get("result")
                    .cloned()
                    .context("app-server response missing result");
            }
        })
        .await;
        self.settle(outcome, "app-server request timed out")
    }

    fn settle<V>(
        &mut self,
        result: Result<Result<V>, tokio::time::error::Elapsed>,
        timeout_message: &'static str,
    ) -> Result<V> {
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                self.usable = false;
                Err(error)
            }
            Err(_) => {
                self.usable = false;
                bail!(timeout_message)
            }
        }
    }

    fn record_notification(&mut self, frame: Value) -> Result<()> {
        if frame["method"] == "item/completed" && frame["params"]["item"]["type"] == "agentMessage"
        {
            let reply: AgentReply = serde_json::from_value(frame["params"].clone())
                .context("invalid app-server agent message")?;
            ensure!(
                valid_wire_id(&reply.thread_id)
                    && valid_wire_id(&reply.turn_id)
                    && valid_wire_id(&reply.item.id),
                "invalid app-server reply identifier"
            );
            ensure!(
                reply.item.text.len() <= MAX_REPLY_BYTES,
                "app-server reply exceeds size limit"
            );
            if let Some(existing) = self.replies.iter().find(|old| {
                old.thread_id == reply.thread_id
                    && old.turn_id == reply.turn_id
                    && old.item.id == reply.item.id
            }) {
                ensure!(
                    existing.item.text == reply.item.text,
                    "conflicting duplicate app-server reply"
                );
                return Ok(());
            }
            ensure!(
                self.replies.len() < MAX_BUFFERED_REPLIES,
                "too many buffered app-server replies"
            );
            self.replies.push(reply);
            return Ok(());
        }

        if frame["method"] == "turn/completed" {
            let event: Completion = serde_json::from_value(frame["params"].clone())
                .context("invalid turn completion notification")?;
            ensure!(
                self.completed.len() < MAX_EARLY_COMPLETIONS,
                "too many unconsumed turn completions"
            );
            self.completed.push_back(event);
        }
        Ok(())
    }
}

fn field_id(value: &Value, at: &str) -> Result<String> {
    let id = value
        .pointer(at)
        .and_then(Value::as_str)
        .context("app-server response missing ID")?;
    ensure!(valid_wire_id(id), "invalid app-server ID");
    Ok(id.to_owned())
}

fn valid_wire_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 255 && id.bytes().all(|byte| byte.is_ascii_graphic())
}

pub(in crate::orchestration) async fn run_mock_check(
    output: impl std::io::Write,
    fixture: Option<&std::path::Path>,
) -> Result<()> {
    process::run_mock_process_check(output, fixture).await
}

pub(in crate::orchestration) async fn run_fixture_child(resumed: bool) -> Result<()> {
    process::run_fixture_child(resumed).await
}

#[cfg(test)]
mod tests;
