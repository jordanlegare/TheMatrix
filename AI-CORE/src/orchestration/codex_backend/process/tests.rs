use super::*;

#[tokio::test]
#[cfg(unix)]
async fn slow_child_is_killed_and_reaped() -> Result<()> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "exec sleep 30"]);
    let (mut child, pipes) = spawn_pipes(command)?;
    drop(pipes);
    let result = close_and_wait(&mut child, Duration::from_millis(40)).await;
    assert!(result.is_err());
    assert!(child.try_wait()?.is_some());
    Ok(())
}

#[tokio::test]
#[cfg(unix)]
async fn nonzero_exit_is_not_reported_as_a_successful_exchange() -> Result<()> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "exit 7"]);
    let (mut child, pipes) = spawn_pipes(command)?;
    drop(pipes);
    assert!(
        close_and_wait(&mut child, Duration::from_secs(3))
            .await
            .is_err()
    );
    assert_eq!(child.try_wait()?.and_then(|status| status.code()), Some(7));
    Ok(())
}
