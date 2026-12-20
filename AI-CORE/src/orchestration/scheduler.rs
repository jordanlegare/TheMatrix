//! A bounded, single-writer queue for one orchestration session.
//! This owns only scheduler metadata; it never runs a backend or writes to Matrix.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{Reason, Work};

pub(super) mod recovery;

const VERSION: u16 = 1;
const STATE_FILE: &str = "queue-v1.json";
const MAX_JOBS: usize = 4096;
pub(super) const MAX_ACTIVE: usize = 256;
const MAX_STATE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ID_BYTES: usize = 255;

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) max_jobs: usize,
    pub(super) max_active: usize,
    pub(super) admin_slots: usize,
    pub(super) supervisor_slots: usize,
}

impl Limits {
    fn validate(self) -> Result<()> {
        ensure!(
            (1..=MAX_JOBS).contains(&self.max_jobs)
                && (1..=self.max_jobs).contains(&self.max_active),
            "invalid queue or concurrency limit"
        );
        ensure!(
            self.max_active <= MAX_ACTIVE,
            "active concurrency exceeds the 256-role limit"
        );
        ensure!(
            self.admin_slots.saturating_add(self.supervisor_slots) < self.max_active,
            "control reservations must leave at least one shared slot"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Class {
    Peer,
    Admin,
    Supervisor,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Job {
    topic: String,
    role: String,
    event_id: String,
    reason: Reason,
    class: Class,
}

impl Job {
    pub(super) fn from_work(topic: &str, work: Work<'_>, class: Class) -> Self {
        Self {
            topic: topic.to_owned(),
            role: work.role.to_owned(),
            event_id: work.event_id.to_owned(),
            reason: work.reason,
            class,
        }
    }

    pub(super) fn work(&self) -> Work<'_> {
        Work {
            event_id: &self.event_id,
            role: &self.role,
            reason: self.reason,
        }
    }

    fn key(&self) -> (&str, &str, &str) {
        (&self.topic, &self.role, &self.event_id)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            valid_id(&self.topic) && valid_id(&self.role) && valid_id(&self.event_id),
            "invalid orchestration job identifier"
        );
        Ok(())
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn valid_id(value: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    job: Job,
    lease: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u16,
    session: String,
    next_lease: u64,
    last_role: Option<String>,
    entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    threads: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    deliveries: BTreeMap<String, recovery::Delivery>,
    #[serde(default, skip_serializing_if = "is_false")]
    stopped: bool,
}

impl State {
    fn validate(&self, session: &str, limits: Limits) -> Result<()> {
        ensure!(
            self.version == VERSION,
            "unsupported orchestration queue version"
        );
        ensure!(
            self.session == session,
            "orchestration queue belongs to another session"
        );
        ensure!(
            self.entries.len() <= limits.max_jobs,
            "persisted queue exceeds the job limit"
        );
        ensure!(
            self.last_role.as_deref().is_none_or(valid_id) && self.next_lease != 0,
            "invalid orchestration queue cursor"
        );
        ensure!(
            self.threads.len() <= MAX_JOBS,
            "too many saved role threads"
        );
        let mut thread_ids = BTreeSet::new();
        for (role, thread) in &self.threads {
            ensure!(
                valid_id(role) && valid_id(thread) && thread_ids.insert(thread),
                "invalid saved role thread"
            );
        }
        recovery::validate_deliveries(&self.deliveries)?;
        let mut keys = BTreeSet::new();
        let mut roles = BTreeMap::new();
        let mut leases = BTreeSet::new();
        let mut running_roles = BTreeSet::new();
        for entry in &self.entries {
            entry.job.validate()?;
            ensure!(keys.insert(entry.job.key()), "duplicate persisted job");
            let role = entry.job.role.as_str();
            let class = entry.job.class;
            ensure!(
                roles
                    .insert(role, class)
                    .is_none_or(|previous| previous == class),
                "conflicting role classes in persisted queue"
            );
            if let Some(lease) = entry.lease {
                ensure!(
                    lease > 0
                        && lease < self.next_lease
                        && leases.insert(lease)
                        && running_roles.insert(role),
                    "invalid persisted turn lease"
                );
            }
        }
        for delivery in self.deliveries.values() {
            ensure!(
                keys.insert(delivery.job.key()),
                "job appears twice in persisted state"
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Claim {
    pub(super) lease: u64,
    pub(super) job: Job,
}

pub(super) struct Scheduler {
    directory: PathBuf,
    lock: File,
    limits: Limits,
    state: State,
    sync_failed: bool,
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        // On Unix, a concurrently spawned child can retain the same file
        // description briefly before exec closes it. Release the lock now
        // instead of waiting for the last descriptor to disappear.
        let _ = self.lock.unlock();
    }
}

impl Scheduler {
    // Call only with a private, already-created directory for this session.
    pub(super) fn open(directory: &Path, session: &str, limits: Limits) -> Result<Self> {
        limits.validate()?;
        ensure!(
            valid_id(session),
            "invalid orchestration session identifier"
        );
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("queue.lock"))
            .context("open orchestration queue lock")?;
        lock.try_lock()
            .context("the orchestration queue could not be locked")?;
        let path = directory.join(STATE_FILE);
        let state = match fs::symlink_metadata(&path) {
            Ok(meta) => {
                ensure!(meta.is_file(), "orchestration queue is not a regular file");
                let mut bytes = Vec::new();
                File::open(&path)?
                    .take(MAX_STATE_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                ensure!(
                    (bytes.len() as u64) <= MAX_STATE_BYTES,
                    "orchestration queue file exceeds size limit"
                );
                serde_json::from_slice::<State>(&bytes)
                    .context("read orchestration queue snapshot")?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => State {
                version: VERSION,
                session: session.to_owned(),
                next_lease: 1,
                last_role: None,
                entries: Vec::new(),
                threads: BTreeMap::new(),
                deliveries: BTreeMap::new(),
                stopped: false,
            },
            Err(e) => return Err(e).context("inspect orchestration queue snapshot"),
        };
        state.validate(session, limits)?;
        let mut scheduler = Self {
            directory: directory.to_owned(),
            lock,
            limits,
            state,
            sync_failed: false,
        };
        if scheduler
            .state
            .entries
            .iter()
            .any(|entry| entry.lease.is_some())
        {
            // M1 has no live side effects. A future live backend must reconcile them
            // before resubmitting interrupted turns (M4).
            let mut recovered = scheduler.state.clone();
            for entry in &mut recovered.entries {
                entry.lease = None;
            }
            scheduler.commit(recovered)?;
        }
        Ok(scheduler)
    }

    pub(super) fn thread_for(&self, role: &str) -> Option<&str> {
        self.state.threads.get(role).map(String::as_str)
    }

    pub(super) fn remember_thread(&mut self, role: &str, thread: &str) -> Result<()> {
        self.writable()?;
        ensure!(
            valid_id(role) && valid_id(thread),
            "invalid role or thread identifier"
        );
        if let Some(previous) = self.thread_for(role) {
            ensure!(
                previous == thread,
                "role thread cannot be replaced implicitly"
            );
            return Ok(());
        }
        ensure!(
            !self.state.threads.values().any(|saved| saved == thread),
            "thread already belongs to another role"
        );
        ensure!(
            self.state.threads.len() < MAX_JOBS,
            "too many saved role threads"
        );
        let mut next = self.state.clone();
        next.threads.insert(role.to_owned(), thread.to_owned());
        self.commit(next)
    }

    pub(super) fn counts(&self) -> (usize, usize) {
        let active = self
            .state
            .entries
            .iter()
            .filter(|e| e.lease.is_some())
            .count();
        (self.state.entries.len() - active, active)
    }

    pub(super) fn enqueue(&mut self, job: Job) -> Result<bool> {
        self.writable()?;
        ensure!(!self.state.stopped, "orchestration session is stopped");
        job.validate()?;
        for delivery in self.state.deliveries.values() {
            if delivery.job.key() == job.key() {
                ensure!(
                    delivery.job == job,
                    "conflicting work for a delivered job key"
                );
                return Ok(false);
            }
        }
        for entry in &self.state.entries {
            if entry.job.key() == job.key() {
                ensure!(entry.job == job, "conflicting work for an existing job key");
                return Ok(false);
            }
            ensure!(
                entry.job.role != job.role || entry.job.class == job.class,
                "role class conflict"
            );
        }
        ensure!(
            self.state.entries.len() < self.limits.max_jobs,
            "orchestration queue is full"
        );
        let mut next = self.state.clone();
        next.entries.push(Entry { job, lease: None });
        self.commit(next)?;
        Ok(true)
    }

    pub(super) fn claim(&mut self) -> Result<Option<Claim>> {
        self.claim_up_to(self.limits.max_active)
    }

    pub(super) fn claim_up_to(&mut self, limit: usize) -> Result<Option<Claim>> {
        self.writable()?;
        ensure!(
            limit <= self.limits.max_active
                && limit > self.limits.admin_slots + self.limits.supervisor_slots,
            "adaptive cap violates configured queue bounds"
        );
        if self.state.stopped {
            return Ok(None);
        }
        let mut active_roles = BTreeSet::new();
        let (mut admin, mut supervisor) = (0, 0);
        for entry in self.state.entries.iter().filter(|e| e.lease.is_some()) {
            active_roles.insert(entry.job.role.as_str());
            match entry.job.class {
                Class::Admin => admin += 1,
                Class::Supervisor => supervisor += 1,
                Class::Peer => {}
            }
        }
        let eligible = |job: &Job| {
            let reserved_for_other_roles = if job.class == Class::Admin {
                0
            } else {
                self.limits.admin_slots.saturating_sub(admin)
            } + if job.class == Class::Supervisor {
                0
            } else {
                self.limits.supervisor_slots.saturating_sub(supervisor)
            };
            !active_roles.contains(job.role.as_str())
                && active_roles.len() + reserved_for_other_roles < limit
        };
        let last = self.state.last_role.as_deref();
        let Some((index, _)) = self
            .state
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.lease.is_none() && eligible(&e.job))
            .min_by_key(|(_, e)| {
                (
                    last.is_some_and(|last| e.job.role.as_str() <= last),
                    e.job.role.as_str(),
                )
            })
        else {
            return Ok(None);
        };
        let mut next = self.state.clone();
        let lease = next.next_lease;
        next.next_lease = lease
            .checked_add(1)
            .context("orchestration turn lease space exhausted")?;
        let entry = &mut next.entries[index];
        entry.lease = Some(lease);
        next.last_role = Some(entry.job.role.clone());
        let job = entry.job.clone();
        self.commit(next)?;
        Ok(Some(Claim { lease, job }))
    }

    pub(super) fn finish(&mut self, lease: u64) -> Result<bool> {
        self.writable()?;
        let Some(index) = self
            .state
            .entries
            .iter()
            .position(|e| e.lease == Some(lease))
        else {
            return Ok(false);
        };
        let mut next = self.state.clone();
        next.entries.remove(index);
        self.commit(next)?;
        Ok(true)
    }

    fn writable(&self) -> Result<()> {
        ensure!(
            !self.sync_failed,
            "orchestration queue must be reopened after a sync failure"
        );
        Ok(())
    }

    fn commit(&mut self, next: State) -> Result<()> {
        let bytes = serde_json::to_vec(&next)?;
        ensure!(
            (bytes.len() as u64) <= MAX_STATE_BYTES,
            "orchestration snapshot exceeds size limit"
        );
        let mut temporary = tempfile::NamedTempFile::new_in(&self.directory)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(self.directory.join(STATE_FILE))
            .context("replace orchestration queue snapshot")?;
        self.state = next;
        #[cfg(unix)]
        if let Err(error) = File::open(&self.directory).and_then(|dir| dir.sync_all()) {
            // The rename might already be visible. Do not acknowledge or dispatch
            // more work from an engine whose durable state is uncertain.
            self.sync_failed = true;
            return Err(error).context("sync orchestration queue directory");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
