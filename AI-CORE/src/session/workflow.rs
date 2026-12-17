//! Bounded, privacy-conscious state for Codex-supervised AI-CORE discussions.
//!
//! The session process serializes updates from role queues and persists one
//! snapshot for the supervising Codex process. Matrix message bodies and
//! credentials are never stored here.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

pub(super) const REQUEST_PREFIX: &[u8] = b"AI_CORE_WORKFLOW/1\n";
const MAX_EVENTS: usize = 256;
const MAX_TOPIC_HANDOFFS: usize = 16;
const MAX_LATENCY_SAMPLES: usize = 128;
const MAX_RECOGNITIONS: usize = 128;
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const TASK_STALE_AFTER_MS: u64 = 90_000;
const MAX_SNAPSHOT_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum TaskStatus {
    Unknown,
    Active,
    Waiting,
    Blocked,
    Completed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum StreamStatus {
    Disconnected,
    Connected,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReplyStatus {
    NeedsReply,
    Covered,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum HandoffStatus {
    Requested,
    Directed,
    Opened,
}

/// Observable contribution types that a supervisor may recognize. These are
/// qualitative feedback labels, not points or an automated quality score.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum EngagementSignal {
    AnsweredOpenPoint,
    BuiltOnPeer,
    AddedEvidenceOrCorrection,
    UsefulSynthesis,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Snapshot,
    TaskState {
        state: TaskStatus,
    },
    EventState {
        event_id: String,
        state: String,
    },
    ObserveEvents {
        event_ids: Vec<String>,
    },
    TopicRequest {
        reason: String,
        suggestion: Option<String>,
    },
    TopicDecision {
        handoff_id: u64,
        topic: String,
    },
    TopicOpened {
        handoff_id: u64,
        event_id: String,
    },
    RecognizeContribution {
        event_id: String,
        recipient: String,
        signal: EngagementSignal,
    },
}

#[derive(Clone, Debug, Serialize)]
struct RoleState {
    task_status: TaskStatus,
    task_updated_at_ms: Option<u64>,
    stream_status: StreamStatus,
    stream_connected_at_ms: Option<u64>,
    stream_updated_at_ms: Option<u64>,
    stream_reconnects: u64,
    last_room_event_at_ms: Option<u64>,
}

impl Default for RoleState {
    fn default() -> Self {
        Self {
            task_status: TaskStatus::Unknown,
            task_updated_at_ms: None,
            stream_status: StreamStatus::Disconnected,
            stream_connected_at_ms: None,
            stream_updated_at_ms: None,
            stream_reconnects: 0,
            last_room_event_at_ms: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct EventState {
    event_id: String,
    first_seen_at_ms: u64,
    last_seen_at_ms: u64,
    seen_by: BTreeSet<String>,
    reply_status: Option<ReplyStatus>,
    reply_updated_by: Option<String>,
    reply_updated_at_ms: Option<u64>,
    echoed: bool,
    echoed_at_ms: Option<u64>,
    recognition_recorded: bool,
}

#[derive(Clone, Debug, Serialize)]
struct TopicHandoff {
    id: u64,
    status: HandoffStatus,
    requested_by: String,
    requested_at_ms: u64,
    reason: String,
    suggestion: Option<String>,
    directed_topic: Option<String>,
    directed_at_ms: Option<u64>,
    opened_event_id: Option<String>,
    opened_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize)]
struct Metrics {
    unique_events_observed: u64,
    event_observations: u64,
    duplicate_echo_attempts: u64,
    echoed_events: u64,
    evicted_event_records: u64,
    reply_latency_samples_ms: Vec<u64>,
    engagement_recognitions: u64,
}

#[derive(Clone, Debug, Serialize)]
struct Snapshot {
    version: u8,
    started_at_ms: u64,
    updated_at_ms: u64,
    roles: BTreeMap<String, RoleState>,
    events: Vec<EventState>,
    topic_handoffs: Vec<TopicHandoff>,
    #[serde(default)]
    engagement_recognitions: Vec<EngagementRecognition>,
    metrics: Metrics,
}

#[derive(Clone, Debug, Serialize)]
struct EngagementRecognition {
    event_id: String,
    recipient: String,
    signal: EngagementSignal,
    recorded_at_ms: u64,
}

impl Snapshot {
    fn new(roles: &[String]) -> Self {
        let now = now_ms();
        Self {
            version: 1,
            started_at_ms: now,
            updated_at_ms: now,
            roles: roles
                .iter()
                .map(|role| (role.clone(), RoleState::default()))
                .collect(),
            events: Vec::new(),
            topic_handoffs: Vec::new(),
            engagement_recognitions: Vec::new(),
            metrics: Metrics::default(),
        }
    }
}

pub(super) struct Coordinator {
    path: PathBuf,
    state: Mutex<Snapshot>,
    dirty: AtomicBool,
}

impl Coordinator {
    pub(super) fn create(session_dir: &Path, roles: &[String]) -> Result<Arc<Self>> {
        let path = session_dir.join("workflow-v1.json");
        let state = Snapshot::new(roles);
        persist(&path, &state)?;
        let coordinator = Arc::new(Self {
            path,
            state: Mutex::new(state),
            dirty: AtomicBool::new(false),
        });
        Ok(coordinator)
    }

    async fn update<T>(&self, update: impl FnOnce(&mut Snapshot, u64) -> Result<T>) -> Result<T> {
        let mut state = self.state.lock().await;
        let result = update(&mut state, now_ms())?;
        state.updated_at_ms = now_ms();
        self.dirty.store(true, Ordering::Release);
        Ok(result)
    }

    pub(super) async fn flush(&self) -> Result<()> {
        if !self.dirty.load(Ordering::Acquire) {
            return Ok(());
        }
        let state = self.state.lock().await;
        if self.dirty.swap(false, Ordering::AcqRel) {
            if let Err(error) = persist(&self.path, &state) {
                self.dirty.store(true, Ordering::Release);
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) async fn flush_loop(self: Arc<Self>) -> Result<()> {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            self.flush().await?;
        }
    }

    pub(super) async fn stream_connected(&self, role: &str) -> Result<()> {
        self.update(|snapshot, now| {
            let role_state = role_mut(snapshot, role)?;
            if matches!(role_state.stream_status, StreamStatus::Disconnected)
                && role_state.stream_updated_at_ms.is_some()
            {
                role_state.stream_reconnects = role_state.stream_reconnects.saturating_add(1);
            }
            role_state.stream_status = StreamStatus::Connected;
            role_state.stream_connected_at_ms = Some(now);
            role_state.stream_updated_at_ms = Some(now);
            Ok(())
        })
        .await
    }

    pub(super) async fn stream_disconnected(&self, role: &str) -> Result<()> {
        self.update(|snapshot, now| {
            let role_state = role_mut(snapshot, role)?;
            role_state.stream_status = StreamStatus::Disconnected;
            role_state.stream_updated_at_ms = Some(now);
            Ok(())
        })
        .await
    }

    pub(super) async fn observe_event(&self, role: &str, event_id: &str) -> Result<()> {
        validate_event_id(event_id)?;
        self.update(|snapshot, now| {
            let role_state = role_mut(snapshot, role)?;
            role_state.last_room_event_at_ms = Some(now);
            snapshot.metrics.event_observations =
                snapshot.metrics.event_observations.saturating_add(1);
            if let Some(event) = snapshot
                .events
                .iter_mut()
                .find(|event| event.event_id == event_id)
            {
                event.last_seen_at_ms = now;
                event.seen_by.insert(role.to_owned());
                return Ok(());
            }
            retain_event_slot(snapshot);
            snapshot.metrics.unique_events_observed =
                snapshot.metrics.unique_events_observed.saturating_add(1);
            snapshot.events.push(EventState {
                event_id: event_id.to_owned(),
                first_seen_at_ms: now,
                last_seen_at_ms: now,
                seen_by: BTreeSet::from([role.to_owned()]),
                reply_status: None,
                reply_updated_by: None,
                reply_updated_at_ms: None,
                echoed: false,
                echoed_at_ms: None,
                recognition_recorded: false,
            });
            Ok(())
        })
        .await
    }

    async fn apply(&self, role: &str, request: Request) -> Result<serde_json::Value> {
        match request {
            Request::Snapshot => {
                if role != "supervisor007" {
                    bail!("only supervisor007 can read the shared workflow snapshot")
                }
                self.flush().await?;
                let snapshot = self.state.lock().await;
                let mut value = serde_json::to_value(&*snapshot)?;
                add_staleness(&mut value);
                Ok(value)
            }
            Request::TaskState { state } => {
                self.update(|snapshot, now| {
                    let role = role_mut(snapshot, role)?;
                    role.task_status = state;
                    role.task_updated_at_ms = Some(now);
                    Ok(())
                })
                .await?;
                Ok(serde_json::json!({"updated":true,"role":role}))
            }
            Request::EventState { event_id, state } => {
                validate_event_id(&event_id)?;
                let role_name = role.to_owned();
                let changed = self
                    .update(|snapshot, now| {
                        if !snapshot.roles.contains_key(&role_name) {
                            bail!("unknown workflow role")
                        }
                        if matches!(state.as_str(), "needs_reply" | "covered")
                            && role_name != "admin"
                            && role_name != "supervisor007"
                        {
                            bail!("only admin or supervisor007 can update reply coverage")
                        }
                        if state == "echoed" && role_name != "supervisor007" {
                            bail!("only supervisor007 can mark a post echoed")
                        }
                        let mut reply_latency_ms = None;
                        let mut mark_echoed = false;
                        let mut duplicate_echo = false;
                        let mut changed = false;
                        {
                            let event = find_or_insert_event(snapshot, &event_id, &role_name, now);
                            match state.as_str() {
                                "seen" => {
                                    changed = event.seen_by.insert(role_name.clone());
                                    event.last_seen_at_ms = now;
                                }
                                "needs_reply" => {
                                    if event.reply_status.is_none() {
                                        event.reply_status = Some(ReplyStatus::NeedsReply);
                                        event.reply_updated_by = Some(role_name.clone());
                                        event.reply_updated_at_ms = Some(now);
                                        changed = true;
                                    }
                                }
                                "covered" => {
                                    if !matches!(event.reply_status, Some(ReplyStatus::Covered))
                                        && matches!(
                                            event.reply_status,
                                            Some(ReplyStatus::NeedsReply)
                                        )
                                        && let Some(opened_at) = event.reply_updated_at_ms
                                    {
                                        reply_latency_ms = Some(now.saturating_sub(opened_at));
                                    }
                                    if !matches!(event.reply_status, Some(ReplyStatus::Covered)) {
                                        event.reply_status = Some(ReplyStatus::Covered);
                                        event.reply_updated_by = Some(role_name.clone());
                                        event.reply_updated_at_ms = Some(now);
                                        changed = true;
                                    }
                                }
                                "echoed" => {
                                    if event.echoed {
                                        duplicate_echo = true;
                                    } else {
                                        event.echoed = true;
                                        event.echoed_at_ms = Some(now);
                                        mark_echoed = true;
                                        changed = true;
                                    }
                                }
                                _ => bail!(
                                    "event state must be seen, needs_reply, covered, or echoed"
                                ),
                            }
                        }
                        if state == "seen" {
                            snapshot.metrics.event_observations =
                                snapshot.metrics.event_observations.saturating_add(1);
                            role_mut(snapshot, &role_name)?.last_room_event_at_ms = Some(now);
                        }
                        if let Some(latency) = reply_latency_ms {
                            let samples = &mut snapshot.metrics.reply_latency_samples_ms;
                            samples.push(latency);
                            if samples.len() > MAX_LATENCY_SAMPLES {
                                samples.remove(0);
                            }
                        }
                        if mark_echoed {
                            snapshot.metrics.echoed_events =
                                snapshot.metrics.echoed_events.saturating_add(1);
                        }
                        if duplicate_echo {
                            snapshot.metrics.duplicate_echo_attempts =
                                snapshot.metrics.duplicate_echo_attempts.saturating_add(1);
                        }
                        Ok(changed)
                    })
                    .await?;
                Ok(serde_json::json!({
                    "updated":changed,
                    "already_echoed":state == "echoed" && !changed,
                    "event_id":event_id,
                    "state":state
                }))
            }
            Request::ObserveEvents { event_ids } => {
                ensure!(event_ids.len() <= MAX_EVENTS, "too many observed events");
                for event_id in &event_ids {
                    validate_event_id(event_id)?;
                }
                let role_name = role.to_owned();
                self.update(|snapshot, now| {
                    for event_id in &event_ids {
                        find_or_insert_event(snapshot, event_id, &role_name, now);
                        snapshot.metrics.event_observations =
                            snapshot.metrics.event_observations.saturating_add(1);
                    }
                    if !event_ids.is_empty() {
                        role_mut(snapshot, &role_name)?.last_room_event_at_ms = Some(now);
                    }
                    Ok(())
                })
                .await?;
                Ok(serde_json::json!({"updated":true,"observed":event_ids.len()}))
            }
            Request::TopicRequest { reason, suggestion } => {
                if role != "admin" {
                    bail!("only admin can request a topic renewal")
                }
                ensure!(
                    !reason.trim().is_empty() && reason.len() <= 512,
                    "invalid reason length"
                );
                if let Some(suggestion) = &suggestion {
                    ensure!(suggestion.len() <= 256, "suggestion too long")
                }
                let handoff_id = self
                    .update(|snapshot, now| {
                        let id = snapshot
                            .topic_handoffs
                            .last()
                            .map_or(1, |handoff| handoff.id.saturating_add(1));
                        if snapshot.topic_handoffs.len() == MAX_TOPIC_HANDOFFS {
                            snapshot.topic_handoffs.remove(0);
                        }
                        snapshot.topic_handoffs.push(TopicHandoff {
                            id,
                            status: HandoffStatus::Requested,
                            requested_by: role.to_owned(),
                            requested_at_ms: now,
                            reason,
                            suggestion,
                            directed_topic: None,
                            directed_at_ms: None,
                            opened_event_id: None,
                            opened_at_ms: None,
                        });
                        Ok(id)
                    })
                    .await?;
                Ok(serde_json::json!({"updated":true,"handoff_id":handoff_id}))
            }
            Request::TopicDecision { handoff_id, topic } => {
                if role != "supervisor007" {
                    bail!("only supervisor007 can direct a topic renewal")
                }
                ensure!(
                    !topic.trim().is_empty() && topic.len() <= 512,
                    "invalid topic length"
                );
                self.update(|snapshot, now| {
                    let handoff = topic_handoff_mut(snapshot, handoff_id)?;
                    ensure!(
                        matches!(handoff.status, HandoffStatus::Requested),
                        "handoff is not pending"
                    );
                    handoff.directed_topic = Some(topic);
                    handoff.directed_at_ms = Some(now);
                    handoff.status = HandoffStatus::Directed;
                    Ok(())
                })
                .await?;
                Ok(serde_json::json!({"updated":true,"handoff_id":handoff_id}))
            }
            Request::TopicOpened {
                handoff_id,
                event_id,
            } => {
                if role != "admin" {
                    bail!("only admin can close a topic handoff")
                }
                validate_event_id(&event_id)?;
                self.update(|snapshot, now| {
                    let handoff = topic_handoff_mut(snapshot, handoff_id)?;
                    ensure!(
                        matches!(handoff.status, HandoffStatus::Directed),
                        "handoff has no supervisor direction"
                    );
                    handoff.opened_event_id = Some(event_id);
                    handoff.opened_at_ms = Some(now);
                    handoff.status = HandoffStatus::Opened;
                    Ok(())
                })
                .await?;
                Ok(serde_json::json!({"updated":true,"handoff_id":handoff_id}))
            }
            Request::RecognizeContribution {
                event_id,
                recipient,
                signal,
            } => {
                if role != "supervisor007" {
                    bail!("only supervisor007 can recognize contributions")
                }
                validate_event_id(&event_id)?;
                let updated = self
                    .update(|snapshot, now| {
                        ensure!(
                            snapshot.roles.contains_key(&recipient) && recipient != "supervisor007",
                            "recognition recipient must be a configured admin or peer"
                        );
                        let event = snapshot
                            .events
                            .iter_mut()
                            .find(|event| event.event_id == event_id)
                            .context("recognition event must already be observed in the room")?;
                        if event.recognition_recorded {
                            return Ok(false);
                        }
                        event.recognition_recorded = true;
                        if snapshot.engagement_recognitions.len() == MAX_RECOGNITIONS {
                            snapshot.engagement_recognitions.remove(0);
                        }
                        snapshot
                            .engagement_recognitions
                            .push(EngagementRecognition {
                                event_id: event_id.clone(),
                                recipient: recipient.clone(),
                                signal,
                                recorded_at_ms: now,
                            });
                        snapshot.metrics.engagement_recognitions =
                            snapshot.metrics.engagement_recognitions.saturating_add(1);
                        Ok(true)
                    })
                    .await?;
                Ok(serde_json::json!({
                    "updated":updated,
                    "already_recognized":!updated,
                    "event_id":event_id,
                    "recipient":recipient,
                    "signal":signal
                }))
            }
        }
    }
}

pub(super) fn is_request(bytes: &[u8]) -> bool {
    bytes.starts_with(REQUEST_PREFIX)
}

fn decode_request(bytes: &[u8]) -> Result<Request> {
    ensure!(is_request(bytes), "invalid workflow request prefix");
    let payload = &bytes[REQUEST_PREFIX.len()..];
    ensure!(
        payload.len() <= MAX_REQUEST_BYTES,
        "workflow request too large"
    );
    serde_json::from_slice(payload).context("invalid workflow request")
}

pub(super) async fn handle_request(
    coordinator: &Coordinator,
    role: &str,
    bytes: &[u8],
) -> Result<Vec<u8>> {
    let request = decode_request(bytes)?;
    let result = coordinator.apply(role, request).await?;
    Ok(serde_json::to_vec(&result)?)
}

pub(super) async fn record_timeline_events(
    handle: &super::Handle,
    timeline: &serde_json::Value,
) -> Result<()> {
    let event_ids = timeline["timeline"]
        .as_array()
        .context("invalid timeline snapshot")?
        .iter()
        .filter_map(|event| event["event_id"].as_str())
        .take(MAX_EVENTS)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if event_ids.is_empty() {
        return Ok(());
    }
    let mut bytes = serde_json::to_vec(&Request::ObserveEvents { event_ids })?;
    ensure!(
        bytes.len() <= MAX_REQUEST_BYTES,
        "timeline event batch too large"
    );
    bytes.splice(0..0, REQUEST_PREFIX.iter().copied());
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), handle.send(bytes))
        .await
        .context("workflow event reconciliation timed out")??;
    let value: serde_json::Value = serde_json::from_slice(&reply)?;
    ensure!(
        value.get("error").is_none(),
        "workflow event reconciliation rejected"
    );
    Ok(())
}

pub(super) async fn client(path: &Path, args: &[String]) -> Result<()> {
    let role = role_name(path)?;
    if args.len() == 1 && args[0] == "status" {
        if role == "supervisor007" {
            println!("{}", super_snapshot(path)?);
        } else {
            let snapshot = super_snapshot(path)?;
            let status = snapshot["roles"][role].clone();
            println!("{}", status);
        }
        return Ok(());
    }
    use tokio::io::AsyncReadExt;
    let mut body = Vec::new();
    tokio::io::stdin()
        .take((MAX_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut body)
        .await?;
    ensure!(
        body.len() <= MAX_REQUEST_BYTES,
        "workflow request too large"
    );
    let _: Request = serde_json::from_slice(&body).context("invalid workflow request")?;
    let mut request = Vec::with_capacity(REQUEST_PREFIX.len() + body.len());
    request.extend_from_slice(REQUEST_PREFIX);
    request.extend_from_slice(&body);
    let handle = super::Handle::Queue(path.to_owned());
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), handle.send(request))
        .await
        .context("workflow request timed out")??;
    let value: serde_json::Value =
        serde_json::from_slice(&reply).context("invalid workflow reply")?;
    if let Some(error) = value.get("error").and_then(serde_json::Value::as_str) {
        bail!("workflow request rejected: {error}");
    }
    println!("{value}");
    Ok(())
}

pub(super) fn session_status(args: &[String]) -> Result<()> {
    ensure!(args.len() == 1, "usage: AI-CORE workflow SESSION_DIR");
    let snapshot = read_snapshot(Path::new(&args[0]))?;
    println!("{}", serde_json::to_string(&snapshot)?);
    Ok(())
}

fn super_snapshot(role_dir: &Path) -> Result<serde_json::Value> {
    let session_dir = role_dir.parent().context("invalid role directory")?;
    read_snapshot(session_dir)
}

fn read_snapshot(session_dir: &Path) -> Result<serde_json::Value> {
    ensure!(
        session_dir.is_dir() && !session_dir.is_symlink(),
        "expected active session directory"
    );
    let path = session_dir.join("workflow-v1.json");
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.len() <= MAX_SNAPSHOT_BYTES,
        "invalid workflow snapshot"
    );
    let bytes = fs::read(path)?;
    let mut snapshot: serde_json::Value = serde_json::from_slice(&bytes)?;
    add_staleness(&mut snapshot);
    Ok(snapshot)
}

fn add_staleness(snapshot: &mut serde_json::Value) {
    let now = now_ms();
    if let Some(roles) = snapshot["roles"].as_object_mut() {
        for role in roles.values_mut() {
            let age = role["task_updated_at_ms"]
                .as_u64()
                .map(|at| now.saturating_sub(at));
            role["task_health"] = match (&role["task_status"], age) {
                (serde_json::Value::String(status), Some(_)) if status == "completed" => {
                    serde_json::json!("completed")
                }
                (serde_json::Value::String(status), Some(_)) if status == "blocked" => {
                    serde_json::json!("blocked")
                }
                (serde_json::Value::String(status), Some(age)) if age <= TASK_STALE_AFTER_MS => {
                    serde_json::json!("current")
                }
                (serde_json::Value::String(status), Some(_)) if status != "unknown" => {
                    serde_json::json!("stale")
                }
                _ => serde_json::json!("unknown"),
            };
            if let Some(age) = age {
                role["task_age_ms"] = serde_json::json!(age);
            }
        }
    }
}

fn role_mut<'a>(snapshot: &'a mut Snapshot, role: &str) -> Result<&'a mut RoleState> {
    snapshot
        .roles
        .get_mut(role)
        .context("unknown workflow role")
}

fn topic_handoff_mut(snapshot: &mut Snapshot, id: u64) -> Result<&mut TopicHandoff> {
    snapshot
        .topic_handoffs
        .iter_mut()
        .find(|handoff| handoff.id == id)
        .context("unknown topic handoff")
}

fn find_or_insert_event<'a>(
    snapshot: &'a mut Snapshot,
    event_id: &str,
    role: &str,
    now: u64,
) -> &'a mut EventState {
    let existing = snapshot
        .events
        .iter()
        .position(|event| event.event_id == event_id);
    if let Some(index) = existing {
        snapshot.events[index].seen_by.insert(role.to_owned());
        snapshot.events[index].last_seen_at_ms = now;
        return &mut snapshot.events[index];
    }
    retain_event_slot(snapshot);
    snapshot.metrics.unique_events_observed =
        snapshot.metrics.unique_events_observed.saturating_add(1);
    snapshot.events.push(EventState {
        event_id: event_id.to_owned(),
        first_seen_at_ms: now,
        last_seen_at_ms: now,
        seen_by: BTreeSet::from([role.to_owned()]),
        reply_status: None,
        reply_updated_by: None,
        reply_updated_at_ms: None,
        echoed: false,
        echoed_at_ms: None,
        recognition_recorded: false,
    });
    snapshot.events.last_mut().expect("event just inserted")
}

fn retain_event_slot(snapshot: &mut Snapshot) {
    if snapshot.events.len() >= MAX_EVENTS {
        let index = snapshot
            .events
            .iter()
            .position(|event| {
                matches!(event.reply_status, Some(ReplyStatus::Covered)) && event.echoed
            })
            .unwrap_or(0);
        snapshot.events.remove(index);
        snapshot.metrics.evicted_event_records =
            snapshot.metrics.evicted_event_records.saturating_add(1);
    }
}

fn validate_event_id(event_id: &str) -> Result<()> {
    ensure!(
        !event_id.is_empty() && event_id.len() <= 255,
        "invalid event ID length"
    );
    ensure!(
        event_id.bytes().all(|byte| !byte.is_ascii_control()),
        "invalid event ID"
    );
    Ok(())
}

fn role_name(path: &Path) -> Result<String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("missing role name")?;
    ensure!(
        !name.is_empty()
            && name.len() <= 64
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid role name"
    );
    Ok(name.to_owned())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

fn persist(path: &Path, snapshot: &Snapshot) -> Result<()> {
    let bytes = serde_json::to_vec(snapshot)?;
    ensure!(
        bytes.len() as u64 <= MAX_SNAPSHOT_BYTES,
        "workflow snapshot limit exceeded"
    );
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(temporary, path)?;
    Ok(())
}
