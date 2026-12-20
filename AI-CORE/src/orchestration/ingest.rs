//! Single-reader archive and scheduler input for AI-CORE's normalized Matrix frames.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{BufRead, Read, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    Dispatcher, Event, Trigger,
    scheduler::{Class, Job, Limits, Scheduler},
};

const ARCHIVE: &str = "messages.jsonl";
const MOCK_ROOM: &str = "!research:fixture.invalid";
const MAX_FRAME: usize = 2 * 1024 * 1024;
const MAX_HISTORY: usize = 256;
const MAX_SEEN: usize = 4096;
const MAX_BODY: usize = 64 * 1024;
const CONTROL_PREFIX: &str = "THEMATRIX_DISCOVERY/1 ";

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Frame {
    StreamConnected,
    MatrixMessage {
        #[serde(flatten)]
        message: RoomMessage,
    },
    TimelineResync {
        snapshot: Snapshot,
    },
    StreamReconnecting {
        snapshot: Option<Snapshot>,
    },
    TimelineResyncFailed,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Snapshot {
    room_id: Option<String>,
    timeline: Vec<RoomMessage>,
}

#[derive(Deserialize)]
struct RoomMessage {
    event_id: String,
    sender: String,
    body: String,
    #[serde(default)]
    file: bool,
}

#[derive(Serialize)]
struct Record<'a> {
    role: &'a str,
    event_id: &'a str,
    body: &'a str,
}

#[derive(Clone, Copy)]
struct Intent<'a> {
    expected_sender: &'a str,
    trigger: Trigger<'a>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum State {
    ReadyForStream,
    Streaming,
    NeedsSnapshot,
    Stopped,
}

#[derive(Default)]
struct Counts {
    archived: usize,
    queued: usize,
    duplicates: usize,
    filtered: usize,
    recoveries: usize,
}

struct Ingest<'a> {
    room_id: &'a str,
    roster: BTreeMap<&'a str, &'a str>,
    intents: BTreeMap<&'a str, Intent<'a>>,
    dispatcher: Dispatcher<'a>,
    queue: Scheduler,
    archive: File,
    seen: BTreeSet<String>,
    cursor: Option<String>,
    state: State,
    counts: Counts,
}

fn valid_event_id(id: &str) -> bool {
    id.starts_with('$') && (2..=255).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic())
}

impl<'a> Ingest<'a> {
    fn new(
        directory: &Path,
        room_id: &'a str,
        roster: BTreeMap<&'a str, &'a str>,
        baseline: &[&str],
        intents: BTreeMap<&'a str, Intent<'a>>,
    ) -> Result<Self> {
        ensure!(
            room_id.starts_with('!')
                && (2..=255).contains(&room_id.len())
                && room_id.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid verified Matrix room ID"
        );
        ensure!(
            !roster.is_empty() && roster.len() <= MAX_HISTORY,
            "invalid verified room roster"
        );
        ensure!(
            baseline.len() <= MAX_HISTORY,
            "initial room timeline exceeds history bound"
        );
        ensure!(
            baseline.iter().all(|id| valid_event_id(id)),
            "invalid initial room event ID"
        );
        ensure!(
            intents.len() <= MAX_SEEN,
            "too many explicit routing decisions"
        );
        let dispatcher = Dispatcher::new(roster.values().copied());
        ensure!(
            dispatcher.configured_roles() == roster.len(),
            "duplicate configured room role"
        );

        let queue = Scheduler::open(
            directory,
            "mock-matrix-session",
            Limits {
                max_jobs: MAX_SEEN,
                max_active: 8,
                admin_slots: 1,
                supervisor_slots: 1,
            },
        )?;
        ensure!(queue.counts() == (0, 0), "ingestion requires a fresh queue");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let archive = options
            .open(directory.join(ARCHIVE))
            .context("create private room archive")?;
        #[cfg(unix)]
        File::open(directory)?
            .sync_all()
            .context("sync room archive directory")?;
        Ok(Self {
            room_id,
            roster,
            intents,
            dispatcher,
            queue,
            archive,
            seen: baseline.iter().map(|id| (*id).to_owned()).collect(),
            cursor: baseline.last().map(|id| (*id).to_owned()),
            state: State::ReadyForStream,
            counts: Counts::default(),
        })
    }

    fn read(&mut self, mut input: impl BufRead) -> Result<()> {
        let result = self.read_lines(&mut input);
        if result.is_err() {
            self.state = State::Stopped;
        }
        result
    }

    fn read_lines(&mut self, input: &mut impl BufRead) -> Result<()> {
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            let count = input
                .take((MAX_FRAME + 1) as u64)
                .read_until(b'\n', &mut bytes)?;
            if count == 0 {
                ensure!(
                    self.state == State::Streaming,
                    "room event input ended outside a ready stream"
                );
                return Ok(());
            }
            ensure!(
                count <= MAX_FRAME && bytes.last() == Some(&b'\n'),
                "room event frame is oversized or incomplete"
            );
            let frame = serde_json::from_slice(&bytes).context("invalid room event frame")?;
            self.accept(frame)?;
        }
    }

    fn accept(&mut self, frame: Frame) -> Result<()> {
        ensure!(
            self.state != State::Stopped,
            "room event ingestion is stopped"
        );
        let result = self.accept_inner(frame);
        if result.is_err() {
            self.state = State::Stopped;
        }
        result
    }

    fn accept_inner(&mut self, frame: Frame) -> Result<()> {
        match frame {
            Frame::StreamConnected => {
                ensure!(
                    self.state == State::ReadyForStream,
                    "connection without a ready timeline"
                );
                self.state = State::Streaming;
                Ok(())
            }
            Frame::MatrixMessage { message } => {
                ensure!(
                    self.state == State::Streaming,
                    "message received outside a ready stream"
                );
                self.message(message)
            }
            Frame::TimelineResync { snapshot }
            | Frame::StreamReconnecting {
                snapshot: Some(snapshot),
            } => self.reconcile(snapshot),
            Frame::TimelineResyncFailed | Frame::StreamReconnecting { snapshot: None } => {
                self.state = State::NeedsSnapshot;
                Ok(())
            }
            Frame::Other => Ok(()),
        }
    }

    fn reconcile(&mut self, snapshot: Snapshot) -> Result<()> {
        ensure!(
            matches!(self.state, State::Streaming | State::NeedsSnapshot),
            "unexpected room timeline snapshot"
        );
        ensure!(
            snapshot.timeline.len() <= MAX_HISTORY,
            "reconnect history exceeds bound"
        );
        ensure!(
            snapshot
                .timeline
                .iter()
                .all(|event| valid_event_id(&event.event_id)),
            "invalid reconnect event ID"
        );
        ensure!(
            snapshot.room_id.as_deref() == Some(self.room_id),
            "reconnect snapshot belongs to a different or missing room"
        );
        let mut snapshot_ids = BTreeSet::new();
        ensure!(
            snapshot
                .timeline
                .iter()
                .all(|event| snapshot_ids.insert(event.event_id.as_str())),
            "reconnect snapshot contains duplicate event IDs"
        );
        let anchor = self
            .cursor
            .as_deref()
            .context("no room event anchor for reconciliation")?;
        let offset = snapshot
            .timeline
            .iter()
            .position(|m| m.event_id == anchor)
            .context("reconnect history does not overlap the last room event")?;
        for message in snapshot.timeline.into_iter().skip(offset + 1) {
            self.message(message)?;
        }
        self.counts.recoveries += 1;
        self.state = State::ReadyForStream;
        Ok(())
    }

    fn message(&mut self, message: RoomMessage) -> Result<()> {
        ensure!(valid_event_id(&message.event_id), "invalid room event ID");
        if self.seen.contains(&message.event_id) {
            self.counts.duplicates = self.counts.duplicates.saturating_add(1);
            return Ok(());
        }
        ensure!(
            self.seen.len() < MAX_SEEN,
            "room event deduplication bound reached"
        );
        let role = self.roster.get(message.sender.as_str()).copied();
        if let Some(role) =
            role.filter(|_| !message.file && !message.body.starts_with(CONTROL_PREFIX))
        {
            ensure!(
                message.body.len() <= MAX_BODY,
                "room message exceeds archive body limit"
            );
            let record = Record {
                role,
                event_id: &message.event_id,
                body: &message.body,
            };
            serde_json::to_writer(&mut self.archive, &record).context("write room archive")?;
            self.archive.write_all(b"\n")?;
            self.archive
                .sync_data()
                .context("sync room archive before dispatch")?;
            self.counts.archived += 1;

            // Only trusted metadata can select a role; the body is never inspected
            // for instructions or mapped to tool permissions.
            let trigger = self
                .intents
                .get(message.event_id.as_str())
                .filter(|intent| intent.expected_sender == message.sender)
                .map_or(Trigger::Unaddressed, |intent| intent.trigger);
            if let Some(work) = self.dispatcher.route(Event {
                id: &message.event_id,
                trigger,
            }) {
                let class = match work.role {
                    "admin" => Class::Admin,
                    "supervisor" => Class::Supervisor,
                    _ => Class::Peer,
                };
                if self
                    .queue
                    .enqueue(Job::from_work("mock-research", work, class))?
                {
                    self.counts.queued += 1;
                }
            }
        } else {
            self.counts.filtered += 1;
        }
        self.cursor = Some(message.event_id.clone());
        self.seen.insert(message.event_id);
        Ok(())
    }
}

fn fixture_runner(directory: &Path) -> Result<Ingest<'static>> {
    let roster = BTreeMap::from([
        ("@admin:fixture.invalid", "admin"),
        ("@peer:fixture.invalid", "peer"),
    ]);
    let intents = BTreeMap::from([
        (
            "$asked",
            Intent {
                expected_sender: "@admin:fixture.invalid",
                trigger: Trigger::Assignment { role: "peer" },
            },
        ),
        (
            "$later",
            Intent {
                expected_sender: "@peer:fixture.invalid",
                trigger: Trigger::Mention { role: "admin" },
            },
        ),
    ]);
    Ingest::new(directory, MOCK_ROOM, roster, &["$baseline"], intents)
}

pub(super) fn run_check(mut output: impl Write) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut runner = fixture_runner(directory.path())?;
    let message = |id, sender, body, file| json!({"type":"matrix_message","event_id":id,"sender":sender,"body":body,"file":file});
    let asked = message(
        "$asked",
        "@admin:fixture.invalid",
        "An assigned question.",
        false,
    );
    let plain = message(
        "$plain",
        "@peer:fixture.invalid",
        "Ordinary discussion, not a launch instruction.",
        false,
    );
    let human = message(
        "$human",
        "@human:fixture.invalid",
        "Excluded from the agent-only archive.",
        false,
    );
    let later = message(
        "$later",
        "@peer:fixture.invalid",
        "A distinct follow-up.",
        false,
    );
    let files = message(
        "$file",
        "@peer:fixture.invalid",
        "Excluded file event.",
        true,
    );
    let frames = [
        json!({"type":"stream_connected"}),
        message(
            "$baseline",
            "@peer:fixture.invalid",
            "Existing history boundary.",
            false,
        ),
        asked,
        plain,
        human.clone(),
        json!({"type":"stream_reconnecting","snapshot":{"room_id":MOCK_ROOM,"timeline":[human,later.clone(),files]}}),
        json!({"type":"stream_connected"}),
        later,
    ];
    let mut bytes = Vec::new();
    for frame in frames {
        serde_json::to_writer(&mut bytes, &frame)?;
        bytes.push(b'\n');
    }
    // The only reader: one normalized stream feeds both sinks.
    runner.read(bytes.as_slice())?;
    let counts = runner.counts;
    ensure!(
        runner.queue.counts() == (counts.queued, 0),
        "mock queue did not retain all dispatch jobs"
    );
    let archive = std::fs::read_to_string(directory.path().join(ARCHIVE))?;
    ensure!(
        archive.lines().count() == counts.archived,
        "mock archive count mismatch"
    );
    writeln!(
        output,
        "mode=mock-matrix readers=1 archived={} queued={} duplicates={} filtered={} recoveries={}",
        counts.archived, counts.queued, counts.duplicates, counts.filtered, counts.recoveries
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
