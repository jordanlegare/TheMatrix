use std::{
    io::{self, Write},
    path::Path,
    pin::Pin,
    process::Stdio,
    task::{Context as PollContext, Poll},
};

use tokio::{
    io::ReadBuf,
    process::{Child, ChildStdin, ChildStdout, Command},
};

use super::{fixture, *};
use crate::orchestration::scheduler::Scheduler;

const CHILD_EXIT: Duration = Duration::from_secs(3);
const CHILD_MODE: &str = "orchestration-codex-fixture-child";

struct PipeIo<R, W> {
    read: R,
    write: W,
}

impl<R: AsyncRead + Unpin, W: Unpin> AsyncRead for PipeIo<R, W> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut PollContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().read).poll_read(cx, buf)
    }
}

impl<R: Unpin, W: AsyncWrite + Unpin> AsyncWrite for PipeIo<R, W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut PollContext<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().write).poll_write(cx, bytes)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut PollContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().write).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut PollContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().write).poll_shutdown(cx)
    }
}

// The process transport takes a prepared command, so fake and future real
// app-servers can use the same ownership, piping, and shutdown behavior.
fn spawn_pipes(mut command: Command) -> Result<(Child, PipeIo<ChildStdout, ChildStdin>)> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("start app-server subprocess")?;
    let read = child.stdout.take().context("missing child stdout")?;
    let write = child.stdin.take().context("missing child stdin")?;
    Ok((child, PipeIo { read, write }))
}

async fn kill_and_reap(child: &mut Child) -> Result<()> {
    timeout(CHILD_EXIT, child.kill())
        .await
        .context("timed out reaping app-server subprocess")?
        .context("could not reap app-server subprocess")
}

async fn close_and_wait(child: &mut Child, deadline: Duration) -> Result<()> {
    match timeout(deadline, child.wait()).await {
        Ok(Ok(status)) => ensure!(
            status.success(),
            "app-server subprocess exited unsuccessfully"
        ),
        Ok(Err(error)) => {
            kill_and_reap(child).await?;
            return Err(error).context("could not wait for app-server subprocess");
        }
        Err(_) => {
            kill_and_reap(child).await?;
            bail!("app-server subprocess did not shut down in time");
        }
    }
    Ok(())
}

pub(super) async fn run_fixture_child(resumed: bool) -> Result<()> {
    for key in ["OPENAI_API_KEY", "AI_CORE_TOKEN", "CODEX_HOME"] {
        ensure!(
            std::env::var_os(key).is_none(),
            "mock app-server inherited forbidden environment"
        );
    }
    let fixture = fixture::ReplyFixture::load(Path::new(fixture::REPLY_FILE))?;
    fixture::fake_server(
        PipeIo {
            read: tokio::io::stdin(),
            write: tokio::io::stdout(),
        },
        resumed,
        fixture.example(resumed),
    )
    .await
}

async fn run_phase(
    executable: &Path,
    directory: &Path,
    resumed: bool,
    prompt: &str,
) -> Result<TurnResult> {
    let mut command = Command::new(executable);
    command
        .env_clear()
        .current_dir(directory)
        .arg(CHILD_MODE)
        .arg(if resumed { "resume" } else { "start" });
    let (mut child, pipes) = spawn_pipes(command)?;
    // The operation owns both pipes. Returning or timing out drops them before
    // waiting for the process, so the subprocess cannot keep our stdin open.
    let result = timeout(
        DEADLINE,
        fixture::operate(pipes, directory, resumed, prompt),
    )
    .await
    .context("app-server process exchange timed out")
    .and_then(|outcome| outcome);
    if result.is_err() {
        kill_and_reap(&mut child).await?;
        return result;
    }
    close_and_wait(&mut child, CHILD_EXIT).await?;
    result
}

pub(super) async fn run_mock_process_check(
    mut output: impl Write,
    path: Option<&Path>,
) -> Result<()> {
    let executable = std::env::current_exe().context("locate the AI-CORE executable")?;
    let directory = tempfile::tempdir()?;
    let fixture = path
        .map(fixture::ReplyFixture::load)
        .transpose()?
        .unwrap_or_default();
    serde_json::to_writer(
        std::fs::File::create(directory.path().join(fixture::REPLY_FILE))?,
        &fixture,
    )?;
    let first = run_phase(
        &executable,
        directory.path(),
        false,
        &fixture.example(false).prompt,
    )
    .await?;
    ensure!(
        first.status == Terminal::Completed
            && first.replies == [fixture.example(false).reply.as_str()],
        "first mock process turn did not complete"
    );
    let second = run_phase(
        &executable,
        directory.path(),
        true,
        &fixture.example(true).prompt,
    )
    .await?;
    ensure!(
        second.status == Terminal::Interrupted && second.replies.is_empty(),
        "second mock process turn did not interrupt"
    );
    let queue = Scheduler::open(directory.path(), fixture::SESSION, fixture::LIMITS)?;
    ensure!(
        queue.counts() == (0, 0),
        "mock processes did not release queue claims"
    );
    ensure!(
        queue.thread_for(fixture::ROLE) == Some("fixture-thread"),
        "mock role thread was not retained"
    );
    writeln!(
        output,
        "mode=mock-codex transport=stdio-subprocess child_processes=2 threads_started=1 threads_resumed=1 turns_started=2 completed=1 interrupted=1 active_claims=0"
    )?;
    if path.is_some() {
        writeln!(
            output,
            "{}",
            json!({"completed_mock_reply":first.replies[0], "interrupted_reply_returned":false})
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
