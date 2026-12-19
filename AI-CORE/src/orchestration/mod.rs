//! Offline orchestration routing and durable mock scheduling. No Matrix or Codex I/O.

mod adaptive;
mod codex_backend;
mod ingest;
mod recovery_probe;
mod scale;
mod scheduler;

pub(super) fn run_scale_check(
    output: impl std::io::Write,
    roster: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    scale::run_check(output, roster)
}

pub(super) fn run_adaptive_check(output: impl std::io::Write) -> anyhow::Result<()> {
    adaptive::run_check(output)
}

pub(super) fn run_recovery_check(output: impl std::io::Write) -> anyhow::Result<()> {
    recovery_probe::run_check(output)
}

pub(super) fn run_ingest_check(output: impl std::io::Write) -> anyhow::Result<()> {
    ingest::run_check(output)
}

pub(super) async fn run_codex_check(
    output: impl std::io::Write,
    fixture: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    codex_backend::run_mock_check(output, fixture).await
}

pub(super) async fn run_codex_fixture_child(resumed: bool) -> anyhow::Result<()> {
    codex_backend::run_fixture_child(resumed).await
}

use std::{
    collections::BTreeSet,
    io::{self, Write},
};

#[derive(Clone, Copy)]
enum Trigger<'a> {
    Mention { role: &'a str },
    Assignment { role: &'a str },
    Synthesis { role: &'a str },
    Unaddressed,
}

// Only typed, preclassified metadata comes into the dispatcher. A live adapter
// must establish session scope and trigger authority before dispatch (not M0).
#[derive(Clone, Copy)]
struct Event<'a> {
    id: &'a str,
    trigger: Trigger<'a>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    Mention,
    Assignment,
    Synthesis,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Mention => "mention",
            Self::Assignment => "assignment",
            Self::Synthesis => "synthesis",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Work<'a> {
    event_id: &'a str,
    role: &'a str,
    reason: Reason,
}

struct Dispatcher<'a> {
    roles: BTreeSet<&'a str>,
}

impl<'a> Dispatcher<'a> {
    fn new(roles: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            roles: roles.into_iter().collect(),
        }
    }

    fn configured_roles(&self) -> usize {
        self.roles.len()
    }

    fn route<'event>(&self, event: Event<'event>) -> Option<Work<'event>> {
        let (role, reason) = match event.trigger {
            Trigger::Mention { role } => (role, Reason::Mention),
            Trigger::Assignment { role } => (role, Reason::Assignment),
            Trigger::Synthesis { role } => (role, Reason::Synthesis),
            Trigger::Unaddressed => return None,
        };
        self.roles.contains(role).then_some(Work {
            event_id: event.id,
            role,
            reason,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Receipt<'a> {
    work: Work<'a>,
}

trait TurnBackend {
    fn run<'a>(&mut self, work: Work<'a>) -> Receipt<'a>;
}

struct MockBackend;

impl TurnBackend for MockBackend {
    fn run<'a>(&mut self, work: Work<'a>) -> Receipt<'a> {
        Receipt { work }
    }
}

pub(super) fn run_mock(mut output: impl Write) -> io::Result<()> {
    let dispatcher = Dispatcher::new(["admin", "peer", "supervisor", "idle-peer"]);
    let mut backend = MockBackend;
    let fixture = [
        Event {
            id: "mention-1",
            trigger: Trigger::Mention { role: "peer" },
        },
        Event {
            id: "assignment-1",
            trigger: Trigger::Assignment { role: "admin" },
        },
        Event {
            id: "synthesis-1",
            trigger: Trigger::Synthesis { role: "supervisor" },
        },
        Event {
            id: "plain-1",
            trigger: Trigger::Unaddressed,
        },
        Event {
            id: "mention-2",
            trigger: Trigger::Mention { role: "unknown" },
        },
    ];
    writeln!(
        output,
        "mode=mock configured_roles={}",
        dispatcher.configured_roles()
    )?;
    let mut completed = 0;
    for event in fixture {
        if let Some(work) = dispatcher.route(event) {
            let Receipt { work } = backend.run(work);
            writeln!(
                output,
                "event={} role={} trigger={} outcome=completed",
                work.event_id,
                work.role,
                work.reason.as_str()
            )?;
            completed += 1;
        }
    }
    writeln!(
        output,
        "completed_turns={completed} ignored_events={}",
        fixture.len() - completed
    )
}

pub(super) fn run_queue_check(mut output: impl Write) -> anyhow::Result<()> {
    use scheduler::{Class, Job, Limits, Scheduler};

    const ROLES: usize = 256;
    const MAX_ACTIVE: usize = 8;
    let limits = Limits {
        max_jobs: ROLES,
        max_active: MAX_ACTIVE,
        admin_slots: 1,
        supervisor_slots: 1,
    };
    let directory = tempfile::tempdir()?;
    let roles: Vec<_> = ["admin".to_owned(), "supervisor".to_owned()]
        .into_iter()
        .chain((0..ROLES - 2).map(|index| format!("peer-{index:03}")))
        .collect();
    let dispatcher = Dispatcher::new(roles.iter().map(String::as_str));
    let mut queue = Scheduler::open(directory.path(), "mock-session", limits)?;
    for (index, role) in roles.iter().enumerate() {
        let id = format!("work-{index:03}");
        let (trigger, class) = match role.as_str() {
            "admin" => (Trigger::Assignment { role }, Class::Admin),
            "supervisor" => (Trigger::Synthesis { role }, Class::Supervisor),
            _ => (Trigger::Mention { role }, Class::Peer),
        };
        let work = dispatcher
            .route(Event { id: &id, trigger })
            .ok_or_else(|| anyhow::anyhow!("mock event did not route to its configured role"))?;
        anyhow::ensure!(queue.enqueue(Job::from_work("mock-topic", work, class))?);
    }
    let queued = queue.counts().0;
    let mut initial_claims = 0;
    while queue.claim()?.is_some() {
        initial_claims += 1;
    }
    anyhow::ensure!(
        initial_claims == MAX_ACTIVE,
        "mock queue did not fill to its cap"
    );
    drop(queue);

    // Reopen while work is still claimed. No backend was executed.
    let mut queue = Scheduler::open(directory.path(), "mock-session", limits)?;
    let (recovered, active) = queue.counts();
    anyhow::ensure!(
        recovered == ROLES && active == 0,
        "mock queue did not restore all jobs"
    );

    let mut peak = 0;
    let mut backend = MockBackend;
    let mut completed = BTreeSet::new();
    while queue.counts().0 > 0 {
        let mut wave = Vec::new();
        while let Some(claim) = queue.claim()? {
            let active = queue.counts().1;
            anyhow::ensure!(active <= MAX_ACTIVE, "mock queue exceeded its cap");
            peak = peak.max(active);
            wave.push(claim);
        }
        anyhow::ensure!(!wave.is_empty(), "mock queue made no progress");
        for claim in wave {
            let Receipt { work } = backend.run(claim.job.work());
            anyhow::ensure!(
                completed.insert(work.event_id.to_owned()),
                "duplicate mock turn"
            );
            anyhow::ensure!(queue.finish(claim.lease)?, "mock claim was not running");
        }
    }
    anyhow::ensure!(completed.len() == ROLES && queue.counts() == (0, 0));
    writeln!(
        output,
        "mode=mock-scheduler configured_roles={} queued_roles={queued} max_active={MAX_ACTIVE} peak_active_claims={peak} recovered_jobs={recovered} completed_mock_turns={}",
        dispatcher.configured_roles(),
        completed.len()
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
