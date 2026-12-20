use std::process::Command;

#[test]
fn orchestration_mock_is_explicit_and_needs_no_credentials() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_AI-CORE"))
            .env_clear()
            .args(args)
            .output()
            .expect("AI-CORE should launch")
    };
    let output = run(&["orchestration-mock"]);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(
        output.stdout,
        concat!(
            "mode=mock configured_roles=4\n",
            "event=mention-1 role=peer trigger=mention outcome=completed\n",
            "event=assignment-1 role=admin trigger=assignment outcome=completed\n",
            "event=synthesis-1 role=supervisor trigger=synthesis outcome=completed\n",
            "completed_turns=3 ignored_events=2\n",
        )
        .as_bytes(),
    );
    let extra = run(&["orchestration-mock", "unexpected"]);
    assert!(!extra.status.success());
    assert!(extra.stdout.is_empty());
}

#[test]
fn orchestration_queue_check_exercises_m1_without_credentials() {
    let output = Command::new(env!("CARGO_BIN_EXE_AI-CORE"))
        .env_clear()
        .arg("orchestration-queue-check")
        .output()
        .expect("AI-CORE should launch");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let report = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "queued_roles=256",
        "max_active=256",
        "peak_active_claims=256",
        "recovered_jobs=256",
        "completed_mock_turns=256",
    ] {
        assert!(
            report.split_whitespace().any(|field| field == expected),
            "{report}"
        );
    }
}

#[test]
fn orchestration_codex_check_is_fake_and_needs_no_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_AI-CORE"))
        .env_clear()
        .env("TMPDIR", tmp.path())
        .env("TEMP", tmp.path())
        .env("TMP", tmp.path())
        .env("OPENAI_API_KEY", "fake-must-not-reach-child")
        .env("AI_CORE_TOKEN", "fake-must-not-reach-child")
        .env("CODEX_HOME", "fake-must-not-reach-child")
        .arg("orchestration-codex-check")
        .output()
        .expect("AI-CORE should launch");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "mode=mock-codex transport=stdio-subprocess child_processes=2 threads_started=1 threads_resumed=1 turns_started=2 completed=1 interrupted=1 active_claims=0\n"
    );
}

#[test]
fn orchestration_dot_replies_round_trip_only_on_completed_turn() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/orchestration/dot-mock-replies.v1.json");
    let expected: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&fixture).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_AI-CORE"))
        .args(["orchestration-codex-check", "--reply-fixture"])
        .arg(&fixture)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let mut lines = text.lines();
    assert!(lines.next().unwrap().contains("active_claims=0"));
    let payload: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(
        payload["completed_mock_reply"],
        expected["completed"]["reply"]
    );
    assert_eq!(payload["interrupted_reply_returned"], false);
    assert!(!text.contains(expected["interrupted"]["reply"].as_str().unwrap()));
    assert!(lines.next().is_none());
}

#[test]
fn orchestration_rejects_invalid_mock_replies_before_launch() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = directory.path().join("bad.json");
    std::fs::write(&fixture, br#"{"schema_version":42,"completed":{"prompt":"p","reply":"r"},"interrupted":{"prompt":"p","reply":"r"}}"#).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_AI-CORE"))
        .args(["orchestration-codex-check", "--reply-fixture"])
        .arg(fixture)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unsupported mock reply fixture version")
    );
}

#[test]
fn orchestration_ingest_check_needs_no_matrix_account() {
    let private = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_AI-CORE"))
        .env_clear()
        .env("TMPDIR", private.path())
        .env("TMP", private.path())
        .env("TEMP", private.path())
        .arg("orchestration-ingest-check")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "mode=mock-matrix readers=1 archived=3 queued=2 duplicates=2 filtered=2 recoveries=1\n"
    );
}

#[test]
fn orchestration_recovery_check_reconciles_without_duplicate_posts() {
    let output = Command::new(env!("CARGO_BIN_EXE_AI-CORE"))
        .arg("orchestration-recovery-check")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "mode=mock-recovery confirmed_posts=2 duplicate_posts=0 retried_after_proven_absence=1 interrupted=1 pending_preserved=1 stopped=true\n"
    );
}

#[test]
fn orchestration_adaptive_check_pauses_then_recovers_without_exceeding_the_cap() {
    let output = Command::new(env!("CARGO_BIN_EXE_AI-CORE"))
        .arg("orchestration-adaptive-check")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "mode=mock-adaptive initial_cap=8 rate_limited_cap=4 recovered_cap=8 pressure_cap=4 control_floor=3\n"
    );
}

#[test]
fn orchestration_scale_check_runs_six_offline_stages_with_saved_roles() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let roster = root.join("fixtures/orchestration/research-roles.v1.json");
    let output = Command::new(env!("CARGO_BIN_EXE_AI-CORE"))
        .args(["orchestration-scale-check", "--roster"])
        .arg(roster)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).unwrap();
    let mut lines = report.lines();
    assert_eq!(
        lines.next().unwrap(),
        "mode=mock-scale roster=admin-led-research batches=3 stages=6"
    );
    let mut stages = Vec::new();
    for line in lines {
        let stage: serde_json::Value = serde_json::from_str(line).unwrap();
        stages.push(stage["configured_roles"].as_u64().unwrap());
        assert_eq!(stage["completed_mock_turns"], stage["assigned_roles"]);
        assert!(stage["peak_active_claims"].as_u64().unwrap() <= 8);
        assert_eq!(stage["live_reasoning_turns"], 0);
        assert_eq!(stage["live_matrix_accounts"], 0);
    }
    assert_eq!(stages, [4, 16, 32, 64, 128, 256]);
}
