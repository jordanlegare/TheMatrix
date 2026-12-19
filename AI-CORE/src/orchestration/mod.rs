//! M0: explicit offline routing and a mock turn backend. No Matrix or Codex I/O.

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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

#[cfg(test)]
mod tests;
