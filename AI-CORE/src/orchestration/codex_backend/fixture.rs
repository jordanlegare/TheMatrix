#[cfg(test)]
use std::io::Write;
use std::{fs::File, io::Read, path::Path};

use serde::Serialize;

use super::*;
use crate::orchestration::{
    Reason, Work,
    scheduler::{Class, Job, Limits, Scheduler},
};

pub(super) const LIMITS: Limits = Limits {
    max_jobs: 2,
    max_active: 1,
    admin_slots: 0,
    supervisor_slots: 0,
};
pub(super) const SESSION: &str = "mock-lifecycle-session";
pub(super) const ROLE: &str = "research-peer";

pub(super) const REPLY_FILE: &str = "mock-replies.json";
const MAX_FIXTURE: u64 = 128 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Example {
    pub(super) prompt: String,
    pub(super) reply: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReplyFixture {
    schema_version: u16,
    completed: Example,
    interrupted: Example,
}

impl Default for ReplyFixture {
    fn default() -> Self {
        Self {
            schema_version: 1,
            completed: Example {
                prompt: "Summarize this offline lifecycle fixture.".into(),
                reply: "The first mock turn completed.".into(),
            },
            interrupted: Example {
                prompt: "Answer this second offline lifecycle prompt.".into(),
                reply: "This interrupted mock reply must not be returned.".into(),
            },
        }
    }
}

impl ReplyFixture {
    pub(super) fn load(path: &Path) -> Result<Self> {
        ensure!(
            std::fs::symlink_metadata(path)?.is_file(),
            "reply fixture must be a regular file"
        );
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_FIXTURE + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            (bytes.len() as u64) <= MAX_FIXTURE,
            "reply fixture exceeds size limit"
        );
        let fixture: Self = serde_json::from_slice(&bytes).context("invalid mock reply fixture")?;
        ensure!(
            fixture.schema_version == 1,
            "unsupported mock reply fixture version"
        );
        for example in [&fixture.completed, &fixture.interrupted] {
            for text in [&example.prompt, &example.reply] {
                ensure!(
                    !text.trim().is_empty() && text.len() <= MAX_REPLY_BYTES,
                    "empty or oversized fixture text"
                );
            }
        }
        Ok(fixture)
    }

    pub(super) fn example(&self, resumed: bool) -> &Example {
        if resumed {
            &self.interrupted
        } else {
            &self.completed
        }
    }
}

#[cfg(test)]
pub(super) async fn run_mock_check(mut output: impl Write) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let fixture = ReplyFixture::default();
    let first = run_exchange(dir.path(), false, fixture.example(false)).await?;
    ensure!(
        first.status == Terminal::Completed
            && first.replies == [fixture.example(false).reply.as_str()],
        "first mock turn did not complete"
    );
    let second = run_exchange(dir.path(), true, fixture.example(true)).await?;
    ensure!(
        second.status == Terminal::Interrupted && second.replies.is_empty(),
        "second mock turn was not interrupted"
    );
    let saved = Scheduler::open(dir.path(), SESSION, LIMITS)?;
    ensure!(
        saved.counts() == (0, 0),
        "terminal events did not release queue claims"
    );
    ensure!(
        saved.thread_for(ROLE) == Some("fixture-thread"),
        "role thread was not retained"
    );
    writeln!(
        output,
        "mode=mock-codex threads_started=1 threads_resumed=1 turns_started=2 completed=1 interrupted=1 active_claims=0"
    )?;
    Ok(())
}

#[cfg(test)]
async fn run_exchange(directory: &Path, resumed: bool, example: &Example) -> Result<TurnResult> {
    let (host, fake) = tokio::io::duplex(8192);
    let result = timeout(DEADLINE, async {
        tokio::join!(
            operate(host, directory, resumed, &example.prompt),
            fake_server(fake, resumed, example)
        )
    })
    .await
    .context("mock app-server exchange timed out")?;
    let outcome = result.0?;
    result.1?;
    Ok(outcome)
}

pub(super) async fn operate<T: AsyncRead + AsyncWrite + Unpin>(
    stream: T,
    directory: &Path,
    resumed: bool,
    prompt: &str,
) -> Result<TurnResult> {
    let mut queue = Scheduler::open(directory, SESSION, LIMITS)?;
    let mut client = Client::new(stream);
    client.initialize().await?;
    let event = if resumed {
        "mock-event-2"
    } else {
        "mock-event-1"
    };
    ensure!(queue.enqueue(Job::from_work(
        "research",
        Work {
            event_id: event,
            role: ROLE,
            reason: Reason::Assignment
        },
        Class::Peer
    ))?);
    let claim = queue.claim()?.context("expected one scheduled mock turn")?;
    let work = claim.job.work();
    let thread = client.thread(queue.thread_for(work.role)).await?;
    queue.remember_thread(work.role, &thread)?;
    let turn = client.start(&thread, prompt).await?;
    if resumed {
        client.interrupt(&turn).await?;
    }
    let status = client.wait(&turn).await?;
    ensure!(queue.finish(claim.lease)?, "missing in-flight mock claim");
    Ok(status)
}

pub(super) async fn fake_server<T: AsyncRead + AsyncWrite + Unpin>(
    stream: T,
    resumed: bool,
    example: &Example,
) -> Result<()> {
    let mut wire = Wire::new(stream);
    let initialize = expect_request(&mut wire, "initialize").await?;
    ensure!(initialize["params"]["clientInfo"]["name"] == "thematrix_ai_core");
    respond(
        &mut wire,
        &initialize,
        json!({"userAgent":"offline-fixture"}),
    )
    .await?;
    ensure!(wire.recv().await? == json!({"method":"initialized"}));

    let request = expect_request(
        &mut wire,
        if resumed {
            "thread/resume"
        } else {
            "thread/start"
        },
    )
    .await?;
    ensure!(
        request["params"]["approvalPolicy"] == "never"
            && request["params"]["sandbox"] == "read-only"
    );
    if resumed {
        ensure!(
            request["params"]["threadId"] == "fixture-thread"
                && request["params"]["excludeTurns"] == true
        );
    } else {
        ensure!(request["params"]["ephemeral"] == false);
    }
    respond(
        &mut wire,
        &request,
        json!({"thread":{"id":"fixture-thread"}}),
    )
    .await?;

    let request = expect_request(&mut wire, "turn/start").await?;
    ensure!(
        request["params"]["threadId"] == "fixture-thread"
            && request["params"]["input"][0]["type"] == "text"
            && request["params"]["input"][0]["text"] == example.prompt
    );
    let turn_id = if resumed { "turn-2" } else { "turn-1" };
    // Reply text is data. Even the interrupted mock emits its partial output,
    // which the client must not make available as a completed reply.
    wire.send(&json!({
        "method":"item/completed","params":{"threadId":"fixture-thread","turnId":turn_id,
            "item":{"type":"agentMessage","id":"fixture-item","text":example.reply}}
    }))
    .await?;
    if !resumed {
        // Exercise a terminal notification interleaved before the RPC reply.
        completed(&mut wire, "turn-1", "completed").await?;
    }
    respond(
        &mut wire,
        &request,
        json!({"turn":{"id":turn_id,"status":"inProgress"}}),
    )
    .await?;
    if resumed {
        let interrupt = expect_request(&mut wire, "turn/interrupt").await?;
        ensure!(interrupt["params"] == json!({"threadId":"fixture-thread","turnId":"turn-2"}));
        completed(&mut wire, "turn-1", "completed").await?;
        respond(&mut wire, &interrupt, json!({})).await?;
        completed(&mut wire, "turn-2", "interrupted").await?;
    }
    Ok(())
}

async fn expect_request<T: AsyncRead + AsyncWrite + Unpin>(
    wire: &mut Wire<T>,
    method: &str,
) -> Result<Value> {
    let message = wire.recv().await?;
    ensure!(
        message["method"] == method && message["id"].is_u64(),
        "fake app-server received an unexpected request"
    );
    Ok(message)
}

async fn respond<T: AsyncRead + AsyncWrite + Unpin>(
    wire: &mut Wire<T>,
    request: &Value,
    result: Value,
) -> Result<()> {
    wire.send(&json!({"id":request["id"],"result":result}))
        .await
}

async fn completed<T: AsyncRead + AsyncWrite + Unpin>(
    wire: &mut Wire<T>,
    id: &str,
    status: &str,
) -> Result<()> {
    wire.send(&json!({"method":"turn/completed","params":{"threadId":"fixture-thread","turn":{"id":id,"status":status}}})).await
}
