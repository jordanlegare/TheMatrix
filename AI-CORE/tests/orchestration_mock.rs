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
        "max_active=8",
        "peak_active_claims=8",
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
