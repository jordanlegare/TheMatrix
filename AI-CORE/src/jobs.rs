//! Bounded asynchronous calls. Only the submitting agent can read the result.
use crate::{
    Api, Reply,
    agent::Agent,
    error, error_data, respond,
    tools::{self, Call, Failure},
};
use hyper::StatusCode;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

struct Job {
    id: String,
    owner: String,
    task: Option<String>,
    tool: &'static str,
    finished: Option<Instant>,
    result: Value,
}

impl Job {
    fn summary(&self) -> Value {
        json!({"id":self.id,"tool":self.tool,"state":if self.finished.is_none(){"running"}else if self.result.get("error").is_some(){"failed"}else{"completed"}})
    }
}

#[derive(Default)]
pub struct Jobs(Mutex<Vec<Job>>);

impl Jobs {
    async fn entries(&self) -> tokio::sync::MutexGuard<'_, Vec<Job>> {
        let mut entries = self.0.lock().await;
        entries.retain(|j| {
            j.finished
                .is_none_or(|t| t.elapsed() < Duration::from_secs(600))
        });
        entries
    }

    pub async fn list(&self, agent: &Agent) -> Reply {
        let rows: Vec<_> = self
            .entries()
            .await
            .iter()
            .filter(|j| j.owner == agent.name)
            .map(Job::summary)
            .collect();
        respond(StatusCode::OK, json!(rows))
    }

    pub async fn get(&self, agent: &Agent, id: &str, delete: bool) -> Reply {
        let mut entries = self.entries().await;
        let Some(i) = entries
            .iter()
            .position(|j| j.owner == agent.name && j.id == id)
        else {
            return error(StatusCode::NOT_FOUND, "unknown job");
        };
        if delete {
            if entries[i].finished.is_none() {
                return error(StatusCode::CONFLICT, "job running");
            }
            entries.swap_remove(i);
            return respond(StatusCode::OK, json!({"deleted":true}));
        }
        let mut row = entries[i].summary();
        row["output"] = entries[i].result.clone();
        respond(StatusCode::OK, row)
    }
}

pub async fn submit(api: Arc<Api>, agent: Agent, call: Call, task: Option<String>) -> Reply {
    if !agent.permits(&call) {
        return error(StatusCode::FORBIDDEN, "tool disabled");
    }
    if let Some(key) = &task
        && (key.is_empty()
            || key.len() > 64
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)))
    {
        return error(StatusCode::BAD_REQUEST, "invalid task key");
    }
    let mut bytes = [0; 16];
    if getrandom::fill(&mut bytes).is_err() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "randomness unavailable");
    }
    let id = hex::encode(bytes);
    let mut entries = api.jobs.entries().await;
    // Cooperating agents can reserve the same logical task without sharing results.
    // Check and insert under the same lock to prevent concurrent duplicate execution.
    if task.is_some()
        && entries
            .iter()
            .any(|j| j.tool == call.name() && j.task == task)
    {
        return error(StatusCode::CONFLICT, "task already claimed");
    }
    if entries.iter().filter(|j| j.finished.is_none()).count() >= 4 {
        return error(StatusCode::TOO_MANY_REQUESTS, "job slots busy");
    }
    if entries.len() >= 32 {
        let i = entries.iter().position(|j| j.finished.is_some()).unwrap();
        entries.remove(i);
    }
    let job = Job {
        id: id.clone(),
        owner: agent.name.clone(),
        task,
        tool: call.name(),
        finished: None,
        result: Value::Null,
    };
    let reply = respond(StatusCode::ACCEPTED, job.summary());
    entries.push(job);
    drop(entries);
    tokio::spawn(async move {
        let result =
            match tokio::time::timeout(Duration::from_secs(300), tools::run(&api, &agent, call))
                .await
            {
                Ok(Ok(value)) => json!({"result":value}),
                Ok(Err(Failure(code, msg))) => error_data(code, msg),
                Err(_) => error_data(
                    StatusCode::GATEWAY_TIMEOUT,
                    "unknown outcome, check state before retrying",
                ),
            };
        if let Some(job) = api.jobs.entries().await.iter_mut().find(|j| j.id == id) {
            job.finished = Some(Instant::now());
            job.result = if result.to_string().len() <= 1024 * 1024 {
                result
            } else {
                error_data(StatusCode::PAYLOAD_TOO_LARGE, "result too large to retain")
            };
        }
    });
    reply
}
