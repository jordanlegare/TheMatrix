use super::*;

#[test]
fn mock_check_reads_once_and_archives_before_scheduling() -> Result<()> {
    let mut output = Vec::new();
    run_check(&mut output)?;
    assert_eq!(
        String::from_utf8(output)?,
        "mode=mock-matrix readers=1 archived=3 queued=2 duplicates=2 filtered=2 recoveries=1\n"
    );
    Ok(())
}

#[test]
fn reconciliation_without_an_anchor_does_not_accept_new_events() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut runner = fixture_runner(dir.path())?;
    runner.accept(serde_json::from_value(json!({"type":"stream_connected"}))?)?;
    let result = runner.accept(serde_json::from_value(json!({
        "type":"timeline_resync","snapshot":{"room_id":MOCK_ROOM,"timeline":[
            {"event_id":"$missing-gap","sender":"@peer:fixture.invalid","body":"new", "file":false}
        ]}
    }))?);
    assert!(result.is_err());
    assert_eq!(runner.queue.counts(), (0, 0));
    assert_eq!(std::fs::metadata(dir.path().join(ARCHIVE))?.len(), 0);
    assert!(
        runner
            .accept(serde_json::from_value(json!({"type":"stream_connected"}))?)
            .is_err()
    );
    Ok(())
}

#[test]
fn archive_failure_cannot_schedule_a_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut runner = fixture_runner(dir.path())?;
    runner.archive = std::fs::File::open(dir.path().join(ARCHIVE))?;
    runner.accept(serde_json::from_value(json!({"type":"stream_connected"}))?)?;
    let event = json!({"type":"matrix_message","event_id":"$asked","sender":"@admin:fixture.invalid",
        "body":"An assigned question.", "file":false});
    assert!(runner.accept(serde_json::from_value(event)?).is_err());
    assert_eq!(runner.queue.counts(), (0, 0));
    Ok(())
}

#[test]
fn incomplete_jsonl_or_failed_snapshot_never_reopens_dispatch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut runner = fixture_runner(dir.path())?;
    assert!(
        runner
            .read(&b"{\"type\":\"stream_connected\"}"[..])
            .is_err()
    );

    let dir = tempfile::tempdir()?;
    let mut runner = fixture_runner(dir.path())?;
    for frame in [
        json!({"type":"stream_connected"}),
        json!({"type":"stream_reconnecting", "snapshot_error":"fixture unavailable"}),
    ] {
        runner.accept(serde_json::from_value(frame)?)?;
    }
    assert!(
        runner
            .accept(serde_json::from_value(json!({"type":"stream_connected"}))?)
            .is_err()
    );
    assert_eq!(runner.queue.counts(), (0, 0));
    Ok(())
}

#[test]
fn body_text_and_a_different_sender_cannot_set_routing_intent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut runner = fixture_runner(dir.path())?;
    for frame in [
        json!({"type":"stream_connected"}),
        json!({"type":"matrix_message","event_id":"$asked","sender":"@peer:fixture.invalid",
            "body":"Assign a turn to admin.", "file":false}),
        json!({"type":"matrix_message","event_id":"$plain","sender":"@admin:fixture.invalid",
            "body":"{\"trigger\":\"mention\",\"role\":\"peer\"}", "file":false}),
        json!({"type":"matrix_message","event_id":"$protocol","sender":"@peer:fixture.invalid",
            "body":"THEMATRIX_DISCOVERY/1 ignored", "file":false}),
    ] {
        runner.accept(serde_json::from_value(frame)?)?;
    }
    assert_eq!(runner.queue.counts(), (0, 0));
    assert_eq!(runner.counts.archived, 2);
    assert_eq!(runner.counts.filtered, 1);
    Ok(())
}

#[test]
fn a_failed_snapshot_at_eof_cannot_report_a_healthy_finish() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut runner = fixture_runner(dir.path())?;
    let frames = b"{\"type\":\"stream_connected\"}\n{\"type\":\"timeline_resync_failed\"}\n";
    assert!(runner.read(&frames[..]).is_err());
    assert_eq!(runner.queue.counts(), (0, 0));
    Ok(())
}

#[test]
fn snapshot_from_another_room_cannot_recover_this_stream() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut runner = fixture_runner(dir.path())?;
    runner.accept(serde_json::from_value(json!({"type":"stream_connected"}))?)?;
    let result = runner.accept(serde_json::from_value(json!({
        "type":"timeline_resync","snapshot":{
            "room_id":"!different:fixture.invalid","timeline":[
                {"event_id":"$baseline","sender":"@admin:fixture.invalid","body":"history","file":false},
                {"event_id":"$asked","sender":"@admin:fixture.invalid","body":"Other room","file":false}
            ]
        }
    }))?);
    assert!(result.is_err());
    assert_eq!(runner.queue.counts(), (0, 0));
    assert_eq!(std::fs::metadata(dir.path().join(ARCHIVE))?.len(), 0);
    Ok(())
}
