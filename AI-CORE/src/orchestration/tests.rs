use super::*;

#[test]
fn only_explicit_work_routes_to_a_configured_role() {
    let dispatcher = Dispatcher::new(["admin", "peer", "supervisor"]);
    let inputs = [
        (
            "event-1",
            Trigger::Mention { role: "peer" },
            Some(("peer", Reason::Mention)),
        ),
        (
            "event-2",
            Trigger::Assignment { role: "admin" },
            Some(("admin", Reason::Assignment)),
        ),
        (
            "timer-1",
            Trigger::Synthesis { role: "supervisor" },
            Some(("supervisor", Reason::Synthesis)),
        ),
        ("event-3", Trigger::Unaddressed, None),
        ("event-4", Trigger::Mention { role: "Peer" }, None),
        (
            "event-5",
            Trigger::Assignment {
                role: "unconfigured",
            },
            None,
        ),
        (
            "timer-2",
            Trigger::Synthesis {
                role: "unconfigured",
            },
            None,
        ),
    ];
    for (id, trigger, expected_route) in inputs {
        let event = Event { id, trigger };
        let expected = expected_route.map(|(role, reason)| Work {
            event_id: id,
            role,
            reason,
        });
        assert_eq!(dispatcher.route(event), expected);
        assert_eq!(dispatcher.route(event), expected);
    }
}

#[test]
fn a_large_roster_does_not_fan_out_a_single_event() {
    let roles: Vec<_> = (0..256).map(|index| format!("role-{index}")).collect();
    let dispatcher = Dispatcher::new(roles.iter().map(String::as_str));
    assert_eq!(dispatcher.configured_roles(), 256);
    assert_eq!(
        dispatcher.route(Event {
            id: "event-1",
            trigger: Trigger::Mention { role: "role-255" }
        }),
        Some(Work {
            event_id: "event-1",
            role: "role-255",
            reason: Reason::Mention
        })
    );
    assert_eq!(
        dispatcher.route(Event {
            id: "event-2",
            trigger: Trigger::Unaddressed
        }),
        None
    );
}

#[test]
fn mock_completes_one_turn_without_a_live_backend() {
    let dispatcher = Dispatcher::new(["peer", "unused"]);
    let mut backend = MockBackend;
    let work = dispatcher
        .route(Event {
            id: "event-1",
            trigger: Trigger::Mention { role: "peer" },
        })
        .unwrap();
    assert_eq!(backend.run(work), Receipt { work });
}

#[test]
fn smoke_report_is_repeatable() {
    let expected = concat!(
        "mode=mock configured_roles=4\n",
        "event=mention-1 role=peer trigger=mention outcome=completed\n",
        "event=assignment-1 role=admin trigger=assignment outcome=completed\n",
        "event=synthesis-1 role=supervisor trigger=synthesis outcome=completed\n",
        "completed_turns=3 ignored_events=2\n",
    );
    for _ in 0..2 {
        let mut output = Vec::new();
        run_mock(&mut output).unwrap();
        assert_eq!(output, expected.as_bytes());
    }
}

#[test]
fn queue_check_peaks_at_256_and_drains_256_after_reopen() {
    let mut report = Vec::new();
    run_queue_check(&mut report).unwrap();
    assert_eq!(
        String::from_utf8(report).unwrap(),
        "mode=mock-scheduler configured_roles=256 queued_roles=256 max_active=256 peak_active_claims=256 recovered_jobs=256 completed_mock_turns=256\n"
    );
}
