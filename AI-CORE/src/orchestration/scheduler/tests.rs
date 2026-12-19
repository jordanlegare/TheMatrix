use super::*;

fn limits(max_active: usize) -> Limits {
    Limits {
        max_jobs: 256,
        max_active,
        admin_slots: 0,
        supervisor_slots: 0,
    }
}

fn job(role: &str, event: &str, class: Class) -> Job {
    Job::from_work(
        "topic",
        Work {
            role,
            event_id: event,
            reason: Reason::Mention,
        },
        class,
    )
}

#[test]
fn durability_recovers_pending_and_claimed_but_not_finished_jobs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut q = Scheduler::open(dir.path(), "session", limits(2))?;
    assert!(q.enqueue(job("peer-a", "e1", Class::Peer))?);
    assert!(q.enqueue(job("peer-b", "e2", Class::Peer))?);
    assert!(q.enqueue(job("peer-c", "e3", Class::Peer))?);
    let finished = q.claim()?.unwrap();
    assert!(q.finish(finished.lease)?);
    let interrupted = q.claim()?.unwrap();
    assert!(!q.enqueue(interrupted.job.clone())?);
    assert_eq!(q.counts(), (1, 1));
    drop(q);

    let mut q = Scheduler::open(dir.path(), "session", limits(2))?;
    assert_eq!(q.counts(), (2, 0));
    let mut seen = BTreeSet::new();
    for _ in 0..2 {
        let claimed = q.claim()?.unwrap();
        assert!(!q.finish(interrupted.lease)?);
        assert!(q.finish(claimed.lease)?);
        seen.insert(claimed.job.event_id);
    }
    assert_eq!(seen, BTreeSet::from(["e2".to_owned(), "e3".to_owned()]));
    assert_eq!(q.counts(), (0, 0));
    Ok(())
}

#[test]
fn role_round_robin_preserves_role_fifo_and_blocks_concurrent_role_turns() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut q = Scheduler::open(dir.path(), "session", limits(2))?;
    for (role, event) in [
        ("a", "a1"),
        ("a", "a2"),
        ("a", "a3"),
        ("b", "b1"),
        ("c", "c1"),
    ] {
        q.enqueue(job(role, event, Class::Peer))?;
    }
    let a = q.claim()?.unwrap();
    let b = q.claim()?.unwrap();
    assert_eq!(a.job.event_id, "a1");
    assert_eq!(b.job.event_id, "b1");
    assert!(q.claim()?.is_none());
    q.finish(b.lease)?;
    let c = q.claim()?.unwrap();
    assert_eq!(c.job.event_id, "c1");
    q.finish(c.lease)?;
    assert!(q.claim()?.is_none());
    q.finish(a.lease)?;
    let next = q.claim()?.unwrap();
    assert_eq!(next.job.event_id, "a2");
    Ok(())
}

#[test]
fn control_reservations_are_available_under_peer_pressure() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut q = Scheduler::open(
        dir.path(),
        "session",
        Limits {
            admin_slots: 1,
            supervisor_slots: 1,
            ..limits(3)
        },
    )?;
    q.enqueue(job("a-peer", "e1", Class::Peer))?;
    q.enqueue(job("b-peer", "e2", Class::Peer))?;
    assert!(q.claim()?.is_some());
    assert!(q.claim()?.is_none());
    q.enqueue(job("admin", "e3", Class::Admin))?;
    q.enqueue(job("supervisor", "e4", Class::Supervisor))?;
    assert_eq!(q.claim()?.unwrap().job.class, Class::Admin);
    assert_eq!(q.claim()?.unwrap().job.class, Class::Supervisor);
    assert_eq!(q.counts(), (1, 3));
    assert!(q.claim()?.is_none());
    Ok(())
}

#[test]
fn rejects_overflow_bad_ids_and_concurrent_open_without_dropping_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let bounded = Limits {
        max_jobs: 1,
        ..limits(1)
    };
    let mut q = Scheduler::open(dir.path(), "session", bounded)?;
    assert!(Scheduler::open(dir.path(), "session", bounded).is_err());
    assert!(q.enqueue(job("peer", "bad\nevent", Class::Peer)).is_err());
    let queued = job("peer", "e1", Class::Peer);
    assert!(q.enqueue(queued.clone())?);
    assert!(!q.enqueue(queued)?);
    assert!(q.enqueue(job("peer", "e2", Class::Peer)).is_err());
    assert_eq!(q.counts(), (1, 0));
    drop(q);
    assert!(Scheduler::open(dir.path(), "wrong-session", bounded).is_err());
    let mut q = Scheduler::open(dir.path(), "session", bounded)?;
    assert_eq!(q.claim()?.unwrap().job.event_id, "e1");
    Ok(())
}

#[test]
fn corrupt_state_is_not_silently_recreated() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let corrupt = b"{ broken";
    let state = dir.path().join("queue-v1.json");
    fs::write(&state, corrupt)?;
    assert!(Scheduler::open(dir.path(), "session", limits(1)).is_err());
    assert_eq!(fs::read(state)?, corrupt);
    Ok(())
}

#[test]
fn enqueue_does_not_acknowledge_a_failed_snapshot_replacement() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join(STATE_FILE);
    let mut q = Scheduler::open(dir.path(), "session", limits(1))?;
    fs::create_dir(&state)?;
    assert!(q.enqueue(job("peer", "event", Class::Peer)).is_err());
    assert_eq!(q.counts(), (0, 0));
    fs::remove_dir(&state)?;
    assert!(q.enqueue(job("peer", "event", Class::Peer))?);
    assert_eq!(q.counts(), (1, 0));
    Ok(())
}

#[test]
fn job_keys_include_topic_and_do_not_allow_class_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut q = Scheduler::open(dir.path(), "session", limits(1))?;
    let first = job("peer", "event", Class::Peer);
    assert!(q.enqueue(first.clone())?);
    assert!(!q.enqueue(first.clone())?);
    let mut conflicting = first.clone();
    conflicting.class = Class::Admin;
    assert!(q.enqueue(conflicting).is_err());
    let mut another_topic = first;
    another_topic.topic = "different-topic".to_owned();
    assert!(q.enqueue(another_topic)?);
    assert_eq!(q.counts(), (2, 0));
    Ok(())
}

#[test]
fn role_thread_ids_persist_and_cannot_be_shared_or_silently_replaced() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queue = Scheduler::open(dir.path(), "session", limits(1))?;
    queue.remember_thread("role-a", "thread-a")?;
    assert!(queue.remember_thread("role-b", "thread-a").is_err());
    assert!(queue.remember_thread("role-a", "thread-b").is_err());
    drop(queue);
    let queue = Scheduler::open(dir.path(), "session", limits(1))?;
    assert_eq!(queue.thread_for("role-a"), Some("thread-a"));
    assert_eq!(queue.thread_for("role-b"), None);
    Ok(())
}

#[test]
#[cfg(unix)]
fn dropping_queue_unlocks_before_an_inherited_descriptor_closes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let first = Scheduler::open(dir.path(), "session", limits(1))?;
    // A child between fork and exec can briefly retain this same open file
    // description, just as a cloned descriptor does here.
    let inherited = first.lock.try_clone()?;
    assert!(Scheduler::open(dir.path(), "session", limits(1)).is_err());
    drop(first);
    let second = Scheduler::open(dir.path(), "session", limits(1))?;
    drop(inherited);
    assert!(Scheduler::open(dir.path(), "session", limits(1)).is_err());
    drop(second);
    Ok(())
}

#[test]
fn recovery_replays_only_after_authoritative_absence_and_retains_receipts() -> Result<()> {
    use recovery::Evidence;
    let dir = tempfile::tempdir()?;
    let mut q = Scheduler::open(dir.path(), "session", limits(1))?;
    let job = job("peer", "$question", Class::Peer);
    q.enqueue(job.clone())?;
    let lease = q.claim()?.unwrap().lease;
    q.stage_delivery(lease, "op-1", "original exact reply")?;
    assert_eq!(q.counts(), (0, 0));
    drop(q);

    let mut q = Scheduler::open(dir.path(), "session", limits(1))?;
    assert!(!q.enqueue(job.clone())?);
    assert_eq!(
        q.begin_delivery("op-1")?.as_deref(),
        Some("original exact reply")
    );
    drop(q);

    let mut q = Scheduler::open(dir.path(), "session", limits(1))?;
    assert!(q.begin_delivery("op-1")?.is_none());
    assert!(!q.reconcile("op-1", Evidence::Unknown)?);
    assert!(q.begin_delivery("op-1")?.is_none());
    assert!(q.reconcile("op-1", Evidence::AuthoritativelyAbsent)?);
    assert_eq!(
        q.begin_delivery("op-1")?.as_deref(),
        Some("original exact reply")
    );
    assert!(q.reconcile("op-1", Evidence::Confirmed("$receipt"))?);
    drop(q);

    let mut q = Scheduler::open(dir.path(), "session", limits(1))?;
    assert!(!q.reconcile("op-1", Evidence::Confirmed("$receipt"))?);
    assert!(
        q.reconcile("op-1", Evidence::Confirmed("$conflict"))
            .is_err()
    );
    assert!(q.begin_delivery("op-1")?.is_none());
    assert!(!q.enqueue(job)?);
    Ok(())
}

#[test]
fn stop_persists_and_does_not_discard_ambiguous_delivery_or_pending_work() -> Result<()> {
    use recovery::Evidence;
    let dir = tempfile::tempdir()?;
    let mut q = Scheduler::open(dir.path(), "session", limits(2))?;
    q.enqueue(job("a", "$outbox", Class::Peer))?;
    let delivery = q.claim()?.unwrap();
    q.stage_delivery(delivery.lease, "op-active", "mock draft")?;
    assert!(q.begin_delivery("op-active")?.is_some());
    q.enqueue(job("b", "$running", Class::Peer))?;
    let running = q.claim()?.unwrap();
    q.enqueue(job("c", "$waiting", Class::Peer))?;
    assert_eq!(q.stop()?, [running.lease]);
    assert!(q.claim()?.is_none());
    assert!(
        q.stage_delivery(running.lease, "op-forbidden", "not staged")
            .is_err()
    );
    assert!(q.enqueue(job("d", "$rejected", Class::Peer)).is_err());
    drop(q);

    let mut q = Scheduler::open(dir.path(), "session", limits(2))?;
    assert_eq!(q.counts(), (2, 0));
    assert!(q.claim()?.is_none());
    assert!(q.reconcile("op-active", Evidence::Confirmed("$observed"))?);
    assert!(q.begin_delivery("op-active")?.is_none());
    Ok(())
}
