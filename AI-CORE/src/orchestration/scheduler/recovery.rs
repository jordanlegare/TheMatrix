//! Durable post intent and recovery. No transport runs from this module.
use super::*;

const MAX_REPLY_BYTES: usize = 8192;

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Ready,
    Ambiguous,
    Confirmed { event_id: String },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Delivery {
    pub(super) job: Job,
    reply: String,
    phase: Phase,
}

pub(in crate::orchestration) enum Evidence<'a> {
    Unknown,
    // Only a trusted reconciler may decide absence. A failed or partial history
    // read, timeout, or unknown transaction outcome must stay Unknown.
    AuthoritativelyAbsent,
    Confirmed(&'a str),
}

pub(super) fn validate_deliveries(deliveries: &BTreeMap<String, Delivery>) -> Result<()> {
    ensure!(
        deliveries.len() <= MAX_JOBS,
        "durable delivery bound exceeded"
    );
    let mut confirmed = BTreeSet::new();
    for (operation, delivery) in deliveries {
        ensure!(
            valid_id(operation) && valid_reply(&delivery.reply),
            "invalid durable delivery"
        );
        delivery.job.validate()?;
        if let Phase::Confirmed { event_id } = &delivery.phase {
            ensure!(
                valid_receipt(event_id) && confirmed.insert(event_id),
                "invalid or duplicate post receipt"
            );
        }
    }
    Ok(())
}

fn valid_reply(reply: &str) -> bool {
    !reply.trim().is_empty() && reply.len() <= MAX_REPLY_BYTES
}

fn valid_receipt(event: &str) -> bool {
    event.starts_with('$') && event.len() > 1 && valid_id(event)
}

impl Scheduler {
    pub(in crate::orchestration) fn stage_delivery(
        &mut self,
        lease: u64,
        operation: &str,
        reply: &str,
    ) -> Result<()> {
        self.writable()?;
        ensure!(!self.state.stopped, "orchestration session is stopped");
        ensure!(
            valid_id(operation) && valid_reply(reply),
            "invalid delivery operation or reply"
        );
        ensure!(
            self.state.deliveries.len() < MAX_JOBS,
            "durable delivery bound reached"
        );
        ensure!(
            !self.state.deliveries.contains_key(operation),
            "duplicate delivery operation"
        );
        let index = self
            .state
            .entries
            .iter()
            .position(|e| e.lease == Some(lease))
            .context("cannot stage delivery without the active turn lease")?;
        let mut next = self.state.clone();
        let job = next.entries.remove(index).job;
        next.deliveries.insert(
            operation.to_owned(),
            Delivery {
                job,
                reply: reply.to_owned(),
                phase: Phase::Ready,
            },
        );
        // Releasing a claim and saving its exact output are one durable change.
        self.commit(next)
    }

    pub(in crate::orchestration) fn begin_delivery(
        &mut self,
        operation: &str,
    ) -> Result<Option<String>> {
        self.writable()?;
        if self.state.stopped {
            return Ok(None);
        }
        let delivery = self
            .state
            .deliveries
            .get(operation)
            .context("unknown delivery operation")?;
        if !matches!(delivery.phase, Phase::Ready) {
            return Ok(None);
        }
        let reply = delivery.reply.clone();
        let mut next = self.state.clone();
        next.deliveries
            .get_mut(operation)
            .expect("existing delivery")
            .phase = Phase::Ambiguous;
        // Persist ambiguity before the caller can perform any external write.
        self.commit(next)?;
        Ok(Some(reply))
    }

    pub(in crate::orchestration) fn reconcile(
        &mut self,
        operation: &str,
        evidence: Evidence<'_>,
    ) -> Result<bool> {
        self.writable()?;
        let delivery = self
            .state
            .deliveries
            .get(operation)
            .context("unknown delivery operation")?;
        if matches!(evidence, Evidence::Unknown) {
            return Ok(false);
        }
        if let Phase::Confirmed { event_id } = &delivery.phase {
            return match evidence {
                Evidence::Confirmed(same) if event_id == same => Ok(false),
                _ => anyhow::bail!("reconciliation conflicts with a confirmed delivery"),
            };
        }
        ensure!(
            matches!(delivery.phase, Phase::Ambiguous),
            "cannot reconcile a delivery that did not start"
        );
        let phase = match evidence {
            Evidence::Unknown => unreachable!("handled above"),
            Evidence::AuthoritativelyAbsent => Phase::Ready,
            Evidence::Confirmed(event_id) => {
                ensure!(valid_receipt(event_id), "invalid post receipt");
                ensure!(
                    !self
                        .state
                        .deliveries
                        .values()
                        .any(|record| match &record.phase {
                            Phase::Confirmed { event_id: prior } => prior == event_id,
                            _ => false,
                        }),
                    "post receipt is already associated with another operation"
                );
                Phase::Confirmed {
                    event_id: event_id.to_owned(),
                }
            }
        };
        let mut next = self.state.clone();
        next.deliveries
            .get_mut(operation)
            .expect("existing delivery")
            .phase = phase;
        self.commit(next)?;
        Ok(true)
    }

    pub(in crate::orchestration) fn stop(&mut self) -> Result<Vec<u64>> {
        self.writable()?;
        if !self.state.stopped {
            let mut next = self.state.clone();
            next.stopped = true;
            self.commit(next)?;
        }
        // The runner must interrupt these active turns. Keeping the leases
        // here makes repeated Stop calls safe until cancellation is observed.
        Ok(self
            .state
            .entries
            .iter()
            .filter_map(|entry| entry.lease)
            .collect())
    }
}
