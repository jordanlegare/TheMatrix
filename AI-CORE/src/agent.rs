//! All transports share a fixed set of operator-issued identities.
use crate::{
    secret, setting,
    tools::{self, Access, Call, Failure},
};
use anyhow::{Result, ensure};
use hyper::StatusCode;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

/// Maximum number of additional local API agents configured for one AI-CORE process.
pub const MAX_CONFIGURED_AGENTS: usize = 256;

#[derive(Clone)]
pub struct Agent {
    pub name: String,
    pub bearer: String,
    pub access: Access,
    allow: Option<BTreeSet<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    name: String,
    token: String,
    access: Access,
    allow: BTreeSet<String>,
}

impl Agent {
    pub fn owner(bearer: String, access: Access) -> Self {
        Self {
            name: "operator".into(),
            bearer,
            access,
            allow: None,
        }
    }

    pub fn matches(&self, raw: &[u8]) -> bool {
        self.bearer.as_bytes().ct_eq(raw).into()
    }

    pub fn permits(&self, call: &Call) -> bool {
        call.access() <= self.access && self.allow.as_ref().is_none_or(|a| a.contains(call.name()))
    }

    pub fn configured(&self) -> Result<Vec<Self>> {
        let Some(config) = setting("AI_CORE_AGENTS")? else {
            return Ok(vec![]);
        };
        self.parse(&config, setting("AI_CORE_PROFILE_KEY")?.as_deref())
    }

    pub fn parse(&self, config: &str, key: Option<&str>) -> Result<Vec<Self>> {
        let entries: Vec<Config> =
            serde_json::from_str(config).map_err(|_| anyhow::anyhow!("Invalid AI_CORE_AGENTS"))?;
        ensure!(
            entries.len() <= MAX_CONFIGURED_AGENTS,
            "Too many agents (maximum 256)"
        );
        let mut agents = Vec::<Self>::new();
        for c in entries {
            secret("Agent token", &c.token)?;
            ensure!(
                !c.name.is_empty()
                    && c.name.len() <= 64
                    && c.name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
                "Invalid agent name"
            );
            let bearer = format!("Bearer {}", c.token);
            ensure!(
                !key.is_some_and(|k| k.eq_ignore_ascii_case(&c.token))
                    && std::iter::once(self)
                        .chain(&agents)
                        .all(|a| a.name != c.name && !a.bearer.eq_ignore_ascii_case(&bearer)),
                "Duplicate identity or secret"
            );
            ensure!(
                !c.allow.is_empty()
                    && c.access <= self.access
                    && c.allow.iter().all(|name| tools::all()
                        .iter()
                        .any(|t| t.name() == name && t.access() <= c.access)),
                "Invalid agent tool or access level"
            );
            agents.push(Self {
                name: c.name,
                bearer,
                access: c.access,
                allow: Some(c.allow),
            });
        }
        Ok(agents)
    }
}

#[derive(Default)]
pub struct Audit(Arc<std::sync::Mutex<()>>);

impl Audit {
    pub async fn record(
        &self,
        root: &Path,
        agent: &Agent,
        name: &str,
        outcome: &str,
    ) -> Result<(), Failure> {
        let row=json!({"time_ms":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
            "agent":agent.name,"tool":name,"outcome":outcome}).to_string();
        let path = root.join("agent-audit.jsonl");
        let lock = self.0.clone();
        let result = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            use std::{fs, io::Write};
            let _guard = lock
                .lock()
                .map_err(|_| std::io::Error::other("audit lock"))?;
            if path.is_symlink() {
                return Err(std::io::Error::other("audit symlink"));
            }
            if path.metadata().is_ok_and(|m| m.len() >= 4 * 1024 * 1024) {
                fs::rename(&path, path.with_extension("jsonl.1"))?;
            }
            let mut options = fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            writeln!(options.open(path)?, "{row}")
        })
        .await;
        match result {
            Ok(Ok(())) => Ok(()),
            _ => Err(Failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "audit unavailable",
            )),
        }
    }
}
