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
