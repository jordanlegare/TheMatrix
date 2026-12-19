use super::*;

#[test]
fn retry_after_blocks_claims_and_recovers_only_on_sustained_success() -> Result<()> {
    let mut policy = Adaptive::new(8, 3)?;
    assert_eq!(policy.budget(0), Some(8));
    policy.observe(10, Feedback::RateLimited { retry_after_ms: 20 })?;
    assert_eq!(policy.budget(29), None);
    assert_eq!(policy.budget(30), Some(4));
    policy.observe(15, Feedback::Success)?;
    policy.observe(30, Feedback::Success)?;
    policy.observe(31, Feedback::Success)?;
    assert_eq!(policy.budget(31), Some(4));
    policy.observe(32, Feedback::Success)?;
    assert_eq!(policy.budget(32), Some(5));
    for t in 33..90 {
        policy.observe(t, Feedback::Success)?;
    }
    assert_eq!(policy.budget(90), Some(8));
    assert!(policy.observe(20, Feedback::Success).is_err());
    Ok(())
}

#[test]
fn successive_limits_extend_cooldown_and_keep_a_control_floor() -> Result<()> {
    let mut policy = Adaptive::new(8, 3)?;
    policy.observe(
        1,
        Feedback::RateLimited {
            retry_after_ms: 100,
        },
    )?;
    policy.observe(2, Feedback::RateLimited { retry_after_ms: 20 })?;
    assert_eq!(policy.budget(100), None);
    assert_eq!(policy.budget(101), Some(3));
    policy.observe(103, Feedback::ResourcePressure { cooldown_ms: 4 })?;
    assert_eq!(policy.budget(106), None);
    assert_eq!(policy.budget(107), Some(3));
    Ok(())
}

#[test]
fn a_downshift_never_evicts_active_claims_or_starts_more() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queue = Scheduler::open(
        dir.path(),
        "adaptive",
        Limits {
            max_jobs: 8,
            max_active: 4,
            admin_slots: 0,
            supervisor_slots: 0,
        },
    )?;
    for role in ["a", "b", "c", "d"] {
        queue.enqueue(fixture_job(role, Class::Peer))?;
    }
    let a = queue.claim_up_to(4)?.unwrap();
    let b = queue.claim_up_to(4)?.unwrap();
    assert!(queue.claim_up_to(1)?.is_none());
    assert_eq!(queue.counts(), (2, 2));
    queue.finish(a.lease)?;
    assert!(queue.claim_up_to(1)?.is_none());
    queue.finish(b.lease)?;
    assert!(queue.claim_up_to(1)?.is_some());
    assert!(queue.claim_up_to(5).is_err());
    Ok(())
}
