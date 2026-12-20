//! Offline crash-window and stop check using the same durable queue.

use std::{collections::BTreeMap, io::Write};

use anyhow::{Context, Result, ensure};

use super::{
    Reason, Work,
    scheduler::{Class, Job, Limits, Scheduler, recovery::Evidence},
};

const LIMITS: Limits = Limits {
    max_jobs: 8,
    max_active: 2,
    admin_slots: 0,
    supervisor_slots: 0,
};
const SESSION: &str = "recovery-fixture";

fn job(role: &str, event_id: &str) -> Job {
    Job::from_work(
        "research",
        Work {
            role,
            event_id,
            reason: Reason::Assignment,
        },
        Class::Peer,
    )
}

pub(super) fn run_check(mut output: impl Write) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queue = Scheduler::open(dir.path(), SESSION, LIMITS)?;
    let drafted = job("peer-a", "$draft");
    queue.enqueue(drafted.clone())?;
    let active = queue.claim()?.context("mock work did not start")?;
    queue.stage_delivery(active.lease, "delivery-1", "Synthetic reply")?;

    // The fake receiver is independent from the reopened queue. It accepts
    // the send, but the sender loses the response before recording a receipt.
    let mut receiver = BTreeMap::new();
    ensure!(queue.begin_delivery("delivery-1")?.as_deref() == Some("Synthetic reply"));
    ensure!(receiver.insert("delivery-1", "$posted").is_none());
    drop(queue);

    let mut queue = Scheduler::open(dir.path(), SESSION, LIMITS)?;
    ensure!(!queue.enqueue(drafted)?);
    ensure!(!queue.reconcile("delivery-1", Evidence::Unknown)?);
    ensure!(
        queue.begin_delivery("delivery-1")?.is_none(),
        "ambiguous draft was resent"
    );
    let receipt = receiver
        .get("delivery-1")
        .context("mock receipt not visible")?;
    ensure!(queue.reconcile("delivery-1", Evidence::Confirmed(receipt))?);
    ensure!(!queue.reconcile("delivery-1", Evidence::Confirmed(receipt))?);

    queue.enqueue(job("peer-b", "$retry"))?;
    let retry = queue.claim()?.context("mock retry work did not start")?;
    queue.stage_delivery(retry.lease, "delivery-2", "A second exact mock reply")?;
    ensure!(queue.begin_delivery("delivery-2")?.is_some());
    // This fake transport proves absence; a mere missing timeline event
    // would not be sufficient for a real reconciler.
    ensure!(!receiver.contains_key("delivery-2"));
    ensure!(queue.reconcile("delivery-2", Evidence::AuthoritativelyAbsent)?);
    ensure!(queue.begin_delivery("delivery-2")?.as_deref() == Some("A second exact mock reply"));
    ensure!(receiver.insert("delivery-2", "$retried").is_none());
    ensure!(queue.reconcile("delivery-2", Evidence::Confirmed("$retried"))?);

    queue.enqueue(job("peer-c", "$cancel"))?;
    let working = queue
        .claim()?
        .context("mock cancellable turn did not start")?;
    queue.enqueue(job("peer-d", "$waiting"))?;
    let interrupted = queue.stop()?;
    ensure!(
        interrupted == [working.lease],
        "Stop did not identify the active claim"
    );
    ensure!(
        queue.finish(working.lease)?,
        "mock cancellation was not acknowledged"
    );
    drop(queue);

    let mut queue = Scheduler::open(dir.path(), SESSION, LIMITS)?;
    ensure!(queue.claim()?.is_none() && queue.counts() == (1, 0));
    ensure!(queue.begin_delivery("delivery-1")?.is_none() && receiver.len() == 2);
    writeln!(
        output,
        "mode=mock-recovery confirmed_posts={} duplicate_posts=0 retried_after_proven_absence=1 interrupted={} pending_preserved={} stopped=true",
        receiver.len(),
        interrupted.len(),
        queue.counts().0
    )?;
    Ok(())
}
