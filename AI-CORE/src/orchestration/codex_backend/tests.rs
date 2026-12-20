use super::*;
use tokio::io::duplex;

#[tokio::test]
async fn offline_fixture_starts_resumes_and_interrupts_without_an_account() -> Result<()> {
    let mut out = Vec::new();
    fixture::run_mock_check(&mut out).await?;
    assert_eq!(
        String::from_utf8(out)?,
        "mode=mock-codex threads_started=1 threads_resumed=1 turns_started=2 completed=1 interrupted=1 active_claims=0\n"
    );
    Ok(())
}

#[tokio::test]
async fn explicit_rpc_rejection_blocks_retry_on_the_same_transport() -> Result<()> {
    let (client, server) = duplex(4096);
    let mut client = Client::new(client);
    let fake = async {
        let mut wire = Wire::new(server);
        let request = wire.recv().await?;
        assert_eq!(request["method"], "initialize");
        wire.send(&json!({"id":request["id"],"error":{"code":-32000,"message":"fake failure"}}))
            .await
    };
    let (result, server) = tokio::join!(client.initialize(), fake);
    server?;
    assert!(result.is_err());
    assert!(client.initialize().await.is_err());
    Ok(())
}

#[tokio::test]
async fn oversized_or_unterminated_frames_are_rejected() -> Result<()> {
    for bytes in [vec![b' '; MAX_FRAME + 1], b"{} ".to_vec()] {
        let (client, mut server) = duplex(4096);
        let mut wire = Wire::new(client);
        let (result, _) = tokio::join!(wire.recv(), async move {
            let result = server.write_all(&bytes).await;
            drop(server);
            result
        });
        assert!(result.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn mismatched_terminal_notification_cannot_finish_a_running_turn() -> Result<()> {
    let (client, server) = duplex(4096);
    let fake = async {
        let mut wire = Wire::new(server);
        wire.send(
            &json!({"method":"turn/completed","params":{"threadId":"another-thread",
            "turn":{"id":"turn-1","status":"completed"}}}),
        )
        .await?;
        wire.send(
            &json!({"method":"turn/completed","params":{"threadId":"thread-1",
            "turn":{"id":"turn-1","status":"failed"}}}),
        )
        .await
    };
    let mut client = Client::new(client);
    let turn = Turn {
        thread: "thread-1".into(),
        id: "turn-1".into(),
    };
    let (result, server) = tokio::join!(client.wait(&turn), fake);
    server?;
    assert_eq!(result?.status, Terminal::Failed);
    Ok(())
}

#[tokio::test]
async fn app_server_requests_do_not_grant_approval_or_start_a_turn() -> Result<()> {
    let (host, fake) = duplex(4096);
    let mut client = Client::new(host);
    let server = async {
        let mut wire = Wire::new(fake);
        assert_eq!(wire.recv().await?["method"], "initialize");
        wire.send(&json!({
            "id":71, "method":"item/commandExecution/requestApproval", "params":{}
        }))
        .await
    };
    let (result, fake) = tokio::join!(client.initialize(), server);
    fake?;
    assert!(result.is_err());
    assert!(!client.initialized);
    assert!(!client.usable);
    Ok(())
}

#[tokio::test]
async fn only_the_completed_turn_returns_its_deduplicated_agent_text() -> Result<()> {
    let (host, fake) = duplex(4096);
    let mut client = Client::new(host);
    let server = async {
        let mut wire = Wire::new(fake);
        for (thread, turn, id, text) in [
            ("other", "turn-1", "item-1", "wrong thread"),
            ("thread", "past-turn", "item-1", "wrong turn"),
            ("thread", "turn-1", "item-1", "mock answer"),
            ("thread", "turn-1", "item-1", "mock answer"),
            ("thread", "turn-2", "item-2", "interrupted output"),
        ] {
            wire.send(
                &json!({"method":"item/completed","params":{"threadId":thread,"turnId":turn,
                "item":{"type":"agentMessage","id":id,"text":text}}}),
            )
            .await?;
        }
        for (turn, status) in [("turn-1", "completed"), ("turn-2", "interrupted")] {
            wire.send(
                &json!({"method":"turn/completed","params":{"threadId":"thread",
                "turn":{"id":turn,"status":status}}}),
            )
            .await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let collect = async {
        let completed = client
            .wait(&Turn {
                thread: "thread".into(),
                id: "turn-1".into(),
            })
            .await?;
        assert_eq!(completed.status, Terminal::Completed);
        assert_eq!(completed.replies, ["mock answer"]);
        let interrupted = client
            .wait(&Turn {
                thread: "thread".into(),
                id: "turn-2".into(),
            })
            .await?;
        assert_eq!(interrupted.status, Terminal::Interrupted);
        assert!(interrupted.replies.is_empty());
        Ok::<_, anyhow::Error>(())
    };
    let (client_result, server_result) = tokio::join!(collect, server);
    client_result?;
    server_result
}
