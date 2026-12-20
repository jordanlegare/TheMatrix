//! M6 synthetic role ladder. Roster descriptions are data, never commands.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Write},
    path::Path,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{
    Dispatcher, Event, MockBackend, Trigger, TurnBackend,
    adaptive::{Adaptive, Feedback},
    scheduler::{Class, Job, Limits, MAX_ACTIVE, Scheduler},
};

const DEFAULT_ROSTER: &str = include_str!("../../fixtures/orchestration/research-roles.v1.json");
const STAGES: [usize; 6] = [4, 16, 32, 64, 128, 256];
// Exercise multiple waves and cooldown even on a 256-slot scheduler.
const FIXTURE_CAP: usize = 8;
const _: () = assert!(FIXTURE_CAP <= MAX_ACTIVE);
const RESERVED: usize = 2;
const MAX_ROSTER_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Roster {
    schema_version: u16,
    roster_id: String,
    status: String,
    user_intent: String,
    topic_scope: String,
    coordinator: Coordinator,
    peer_batches: Vec<Batch>,
    engagement: Engagement,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Coordinator {
    id: String,
    role_class: RoleClass,
    responsibilities: Vec<String>,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum RoleClass {
    Coordinator,
    Peer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    id: String,
    purpose: String,
    roles: Vec<Specialty>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Specialty {
    id: String,
    role_class: RoleClass,
    research_axis: String,
    assign_when: String,
    return_to_admin: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Engagement {
    lead: String,
    assignment: String,
    peer_follow_up: String,
    activation: String,
    boundary: String,
}

struct Role {
    id: String,
    class: Class,
    batch: Option<String>,
    axis: Option<String>,
    assigned: bool,
}

fn label(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn description(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 4096
}

impl Roster {
    fn parse(input: &[u8]) -> Result<Self> {
        ensure!(
            (input.len() as u64) <= MAX_ROSTER_BYTES,
            "research roster exceeds size bound"
        );
        let roster: Self = serde_json::from_slice(input).context("invalid research roster JSON")?;
        ensure!(
            roster.schema_version == 1 && label(&roster.roster_id),
            "unsupported research roster"
        );
        ensure!(
            description(&roster.status)
                && description(&roster.user_intent)
                && description(&roster.topic_scope),
            "research roster must define its intent and scope"
        );
        ensure!(
            label(&roster.coordinator.id)
                && roster.coordinator.id != "supervisor"
                && roster.coordinator.role_class == RoleClass::Coordinator
                && (1..=16).contains(&roster.coordinator.responsibilities.len())
                && roster
                    .coordinator
                    .responsibilities
                    .iter()
                    .all(|text| description(text)),
            "invalid coordinator classification"
        );
        ensure!(
            roster.engagement.lead == roster.coordinator.id
                && [
                    &roster.engagement.assignment,
                    &roster.engagement.peer_follow_up,
                    &roster.engagement.activation,
                    &roster.engagement.boundary
                ]
                .into_iter()
                .all(|text| description(text)),
            "invalid research engagement contract"
        );
        ensure!(
            (1..=16).contains(&roster.peer_batches.len()),
            "invalid peer batch count"
        );
        let mut batch_ids = BTreeSet::new();
        let mut role_ids = BTreeSet::from([roster.coordinator.id.as_str(), "supervisor"]);
        let mut axes = BTreeSet::new();
        for batch in &roster.peer_batches {
            ensure!(
                label(&batch.id)
                    && batch_ids.insert(batch.id.as_str())
                    && description(&batch.purpose)
                    && (1..=16).contains(&batch.roles.len()),
                "invalid or duplicate research batch"
            );
            for role in &batch.roles {
                ensure!(
                    label(&role.id)
                        && role_ids.insert(role.id.as_str())
                        && role.role_class == RoleClass::Peer,
                    "invalid or duplicate peer classification"
                );
                ensure!(
                    description(&role.research_axis)
                        && axes.insert(role.research_axis.as_str())
                        && description(&role.assign_when)
                        && description(&role.return_to_admin),
                    "missing or duplicate research axis"
                );
            }
        }
        Ok(roster)
    }

    fn expand(&self, configured: usize) -> Result<Vec<Role>> {
        ensure!(
            STAGES.contains(&configured),
            "unsupported synthetic scale stage"
        );
        let mut roles = vec![
            Role {
                id: self.coordinator.id.clone(),
                class: Class::Admin,
                batch: None,
                axis: None,
                assigned: true,
            },
            Role {
                id: "supervisor".into(),
                class: Class::Supervisor,
                batch: None,
                axis: None,
                assigned: true,
            },
        ];
        let mut ids = BTreeSet::from([self.coordinator.id.clone(), "supervisor".to_owned()]);
        for index in 0..configured - 2 {
            let batch = &self.peer_batches[index % self.peer_batches.len()];
            let specialty = &batch.roles[(index / self.peer_batches.len()) % batch.roles.len()];
            let id = format!("{}-{index:03}", specialty.id);
            ensure!(
                ids.insert(id.clone()),
                "generated peer identity conflicts with another role"
            );
            roles.push(Role {
                id,
                class: Class::Peer,
                batch: Some(batch.id.clone()),
                axis: Some(specialty.research_axis.clone()),
                assigned: (index + 2) % 4 != 3,
            });
        }
        Ok(roles)
    }
}

#[derive(Serialize)]
struct Report {
    configured_roles: usize,
    assigned_roles: usize,
    idle_roles: usize,
    peer_batches: BTreeMap<String, usize>,
    configured_research_axes: usize,
    assigned_research_axes: usize,
    peak_active_claims: usize,
    completed_mock_turns: usize,
    rate_limit_signals: usize,
    p95_mock_queue_wait_ms: u128,
    elapsed_mock_ms: u128,
    live_reasoning_turns: usize,
    live_matrix_accounts: usize,
}

fn run_stage(roster: &Roster, configured_roles: usize, ceiling: usize) -> Result<Report> {
    let start = Instant::now();
    let roles = roster.expand(configured_roles)?;
    let dispatcher = Dispatcher::new(roles.iter().map(|role| role.id.as_str()));
    let dir = tempfile::tempdir()?;
    let mut queue = Scheduler::open(
        dir.path(),
        "scale-fixture",
        Limits {
            max_jobs: configured_roles.max(ceiling),
            max_active: ceiling,
            admin_slots: 1,
            supervisor_slots: 1,
        },
    )?;
    let mut starts = BTreeMap::new();
    let mut peer_batches = BTreeMap::new();
    let mut axes = BTreeSet::new();
    let mut assigned_axes = BTreeSet::new();
    for role in &roles {
        if let Some(batch) = &role.batch {
            *peer_batches.entry(batch.clone()).or_default() += 1;
        }
        if let Some(axis) = &role.axis {
            axes.insert(axis);
        }
        if role.assigned {
            if let Some(axis) = &role.axis {
                assigned_axes.insert(axis);
            }
            let work = dispatcher
                .route(Event {
                    id: &role.id,
                    trigger: Trigger::Assignment { role: &role.id },
                })
                .context("synthetic assignment did not route")?;
            let queued_at = Instant::now();
            ensure!(queue.enqueue(Job::from_work("scale-research", work, role.class))?);
            starts.insert(role.id.clone(), queued_at);
        }
    }
    let assigned_roles = starts.len();
    let mut peak = 0;
    let mut completed = BTreeSet::new();
    let mut waits = Vec::new();
    let mut backend = MockBackend;
    let mut policy = Adaptive::new(ceiling, RESERVED + 1)?;
    let mut now = 0;
    let mut rate_limit_signals = 0;
    while queue.counts().0 > 0 {
        let cap = policy
            .budget(now)
            .context("synthetic stage waited past its cooldown incorrectly")?;
        let mut wave = Vec::new();
        while let Some(claim) = queue.claim_up_to(cap)? {
            let queued_at = starts
                .remove(claim.job.work().role)
                .context("duplicate or unassigned claim")?;
            waits.push(queued_at.elapsed().as_millis());
            wave.push(claim);
            ensure!(
                wave.len() <= cap,
                "synthetic stage exceeded its adaptive claims cap"
            );
        }
        ensure!(!wave.is_empty(), "synthetic stage made no progress");
        peak = peak.max(wave.len());
        for claim in wave {
            let receipt = backend.run(claim.job.work());
            ensure!(
                completed.insert(receipt.work.role.to_owned()),
                "synthetic role completed twice"
            );
            ensure!(queue.finish(claim.lease)?);
            policy.observe(now, Feedback::Success)?;
            now += 1;
        }
        if configured_roles >= 16 && rate_limit_signals == 0 && queue.counts().0 > 0 {
            policy.observe(now, Feedback::RateLimited { retry_after_ms: 5 })?;
            ensure!(
                policy.budget(now + 4).is_none(),
                "mock backend cooldown was bypassed"
            );
            now += 5;
            rate_limit_signals += 1;
        }
    }
    ensure!(
        starts.is_empty() && queue.counts() == (0, 0) && completed.len() == assigned_roles,
        "synthetic stage lost scheduled work"
    );
    waits.sort_unstable();
    let p95 = waits
        .get((waits.len() * 95).div_ceil(100).saturating_sub(1))
        .copied()
        .unwrap_or_default();
    Ok(Report {
        configured_roles,
        assigned_roles,
        idle_roles: configured_roles - assigned_roles,
        peer_batches,
        configured_research_axes: axes.len(),
        assigned_research_axes: assigned_axes.len(),
        peak_active_claims: peak,
        completed_mock_turns: completed.len(),
        rate_limit_signals,
        p95_mock_queue_wait_ms: p95,
        elapsed_mock_ms: start.elapsed().as_millis(),
        live_reasoning_turns: 0,
        live_matrix_accounts: 0,
    })
}

pub(super) fn run_check(mut output: impl Write, path: Option<&Path>) -> Result<()> {
    let roster = match path {
        Some(path) => {
            ensure!(
                std::fs::symlink_metadata(path)?.is_file(),
                "research roster must be a regular file"
            );
            let mut data = Vec::new();
            File::open(path)?
                .take(MAX_ROSTER_BYTES + 1)
                .read_to_end(&mut data)?;
            Roster::parse(&data)?
        }
        None => Roster::parse(DEFAULT_ROSTER.as_bytes())?,
    };
    writeln!(
        output,
        "mode=mock-scale roster={} batches={} stages={}",
        roster.roster_id,
        roster.peer_batches.len(),
        STAGES.len()
    )?;
    for configured in STAGES {
        serde_json::to_writer(&mut output, &run_stage(&roster, configured, FIXTURE_CAP)?)?;
        output.write_all(b"\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
