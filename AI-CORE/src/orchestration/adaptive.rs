//! Bounded adaptive admission. Uses caller-provided monotonic timestamps.

use std::io::Write;

use anyhow::{Context, Result, ensure};

use super::{
    Reason, Work,
    scheduler::{Class, Job, Limits, Scheduler},
};

const GOOD_TO_GROW: u8 = 3;

#[derive(Clone, Copy)]
pub(super) enum Feedback {
    Success,
    RateLimited { retry_after_ms: u64 },
    ResourcePressure { cooldown_ms: u64 },
}

pub(super) struct Adaptive {
    ceiling: usize,
    floor: usize,
    limit: usize,
    good: u8,
    last_ms: u64,
    blocked_until_ms: u128,
}

impl Adaptive {
    pub(super) fn new(ceiling: usize, floor: usize) -> Result<Self> {
        ensure!(
            (1..=ceiling).contains(&floor),
            "invalid adaptive concurrency bounds"
        );
        Ok(Self {
            ceiling,
            floor,
            limit: ceiling,
            good: 0,
            last_ms: 0,
            blocked_until_ms: 0,
        })
    }

    pub(super) fn budget(&self, now_ms: u64) -> Option<usize> {
        (now_ms >= self.last_ms && u128::from(now_ms) >= self.blocked_until_ms)
            .then_some(self.limit)
    }

    pub(super) fn observe(&mut self, now_ms: u64, feedback: Feedback) -> Result<()> {
        ensure!(now_ms >= self.last_ms, "adaptive timestamp moved backwards");
        self.last_ms = now_ms;
        match feedback {
            Feedback::RateLimited { retry_after_ms } => self.slow_down(now_ms, retry_after_ms),
            Feedback::ResourcePressure { cooldown_ms } => self.slow_down(now_ms, cooldown_ms),
            Feedback::Success if self.budget(now_ms).is_some() => {
                self.good += 1;
                if self.good == GOOD_TO_GROW {
                    self.limit = self.limit.saturating_add(1).min(self.ceiling);
                    self.good = 0;
                }
            }
            Feedback::Success => {}
        }
        Ok(())
    }

    fn slow_down(&mut self, now_ms: u64, delay_ms: u64) {
        self.limit = (self.limit / 2).max(self.floor);
        self.good = 0;
        let deadline = u128::from(now_ms) + u128::from(delay_ms.max(1));
        self.blocked_until_ms = self.blocked_until_ms.max(deadline);
    }
}

pub(super) fn fixture_job(role: &str, class: Class) -> Job {
    // One unique event per configured synthetic role.
    Job::from_work(
        "adaptive",
        Work {
            role,
            event_id: role,
            reason: Reason::Assignment,
        },
        class,
    )
}

pub(super) fn run_check(mut output: impl Write) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queue = Scheduler::open(
        dir.path(),
        "adaptive",
        Limits {
            max_jobs: 16,
            max_active: 8,
            admin_slots: 1,
            supervisor_slots: 1,
        },
    )?;
    let mut policy = Adaptive::new(8, 3)?;
    for role in ["peer-a", "peer-b", "peer-c", "peer-d"] {
        queue.enqueue(fixture_job(role, Class::Peer))?;
    }
    let initial = policy.budget(0).context("initial budget")?;
    let running = queue.claim_up_to(initial)?.context("initial claim")?;
    queue.enqueue(fixture_job("admin", Class::Admin))?;
    queue.enqueue(fixture_job("supervisor", Class::Supervisor))?;
    policy.observe(1, Feedback::RateLimited { retry_after_ms: 30 })?;
    ensure!(
        policy.budget(30).is_none() && queue.counts().1 == 1,
        "rate limit did not pause admission or incorrectly evicted work"
    );
    queue.finish(running.lease)?;
    let reduced = policy.budget(31).context("retry-after not honored")?;
    ensure!(reduced == 4, "rate limit did not halve the cap");
    let mut claims = Vec::new();
    while let Some(claim) = queue.claim_up_to(reduced)? {
        claims.push(claim.lease);
        ensure!(claims.len() <= reduced, "adaptive cap exceeded");
    }
    ensure!(claims.len() == reduced, "reduced cap not exercised");
    for lease in claims {
        queue.finish(lease)?;
    }
    for now in 32..=43 {
        policy.observe(now, Feedback::Success)?;
    }
    let recovered = policy.budget(43).context("recovered budget")?;
    ensure!(recovered == 8);
    policy.observe(44, Feedback::ResourcePressure { cooldown_ms: 3 })?;
    ensure!(policy.budget(46).is_none());
    let pressure = policy.budget(47).context("pressure budget")?;
    ensure!(pressure == 4);
    writeln!(
        output,
        "mode=mock-adaptive initial_cap={initial} rate_limited_cap={reduced} recovered_cap={recovered} pressure_cap={pressure} control_floor=3"
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
