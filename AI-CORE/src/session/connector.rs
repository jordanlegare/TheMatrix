//! A single operator selects a pair locally. MCP cannot supply credentials or arbitrary calls.
use super::*;
use crate::tools::{self, Call};
use std::io::{Read, Write};
use tokio::time::sleep;
mod protocol;
#[cfg(unix)]
mod supervisor;

fn profile_dir(name: &str) -> Result<PathBuf> {
    ensure!(
        (1..=48).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "expected a short local profile name"
    );
    let root = PathBuf::from(std::env::var_os("HOME").context("HOME required")?)
        .join(".thematrix-ai-core");
    ensure!(
        root.is_absolute() && !root.is_symlink(),
        "invalid profile root"
    );
    let dir = root.join(name);
    ensure!(!dir.is_symlink(), "profile symlink rejected");
    Ok(dir)
}

fn input_fields(mut input: impl Read) -> Result<String> {
    let mut data = String::new();
    input.by_ref().take(2_097_153).read_to_string(&mut data)?;
    ensure!(data.len() <= 2_097_152, "login input too long");
    Ok(data)
}
fn fields(input: impl Read) -> Result<Pair> {
    let data = input_fields(input)?;
    let f: Vec<_> = data.split_terminator('\0').collect();
    ensure!(
        f.len() >= 10 && f.iter().all(|s| !s.is_empty()),
        "expected a room member count and complete login credentials"
    );
    let count = f[1]
        .parse::<usize>()
        .context("invalid configured room member count")?;
    ensure!(
        (2..=MAX_ROOM_MEMBERS).contains(&count) && f.len() == 2 + count * 4,
        "configure between 2 and 256 room members"
    );
    let role = |i: usize| -> Result<Profile> {
        ensure!(
            f[i].len() <= 2048
                && f[i + 1].len() <= 512
                && f[i + 2].len() <= 512
                && f[i + 3].len() <= 4096,
            "account credentials exceed the configured field limits"
        );
        let url = f[i]
            .parse::<hyper::Uri>()
            .map_err(|_| anyhow::anyhow!("invalid homeserver"))?;
        ensure!(
            url.scheme_str() == Some("https")
                && url.host().is_some()
                && !f[i].contains('@')
                && url.query().is_none(),
            "use HTTPS homeserver URLs without credentials"
        );
        Ok(Profile {
            homeserver: f[i].into(),
            user_id: f[i + 1].into(),
            username: Some(f[i + 2].into()),
            password: Some(f[i + 3].into()),
            profile_key: random_key()?,
        })
    };
    let mut profiles = (0..count)
        .map(|index| role(2 + index * 4))
        .collect::<Result<Vec<_>>>()?;
    let peer = profiles.remove(1);
    let pair = Pair {
        room_id: f[0].into(),
        admin: profiles.remove(0),
        peer,
        additional_peers: profiles,
        supervisor: None,
    };
    pair.validate()?;
    Ok(pair)
}

#[cfg(unix)]
fn staging_dir(dir: &Path) -> Result<tempfile::TempDir> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let parent = dir.parent().context("missing profile root")?;
    if !parent.exists() {
        fs::DirBuilder::new().mode(0o700).create(parent)?;
    }
    ensure!(
        parent.metadata()?.permissions().mode() & 0o077 == 0
            && !parent
                .canonicalize()?
                .starts_with(std::env::current_dir()?.canonicalize()?),
        "keep profiles private and outside the checkout"
    );
    ensure!(
        !dir.exists(),
        "profile exists. Choose a new name for new credentials"
    );
    let staging = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    Ok(staging)
}

#[cfg(unix)]
fn save_pair(root: &Path, pair: &Pair) -> Result<()> {
    pair.validate()?;
    let mut config = tempfile::NamedTempFile::new_in(root)?;
    config.write_all(&serde_json::to_vec(pair)?)?;
    config.persist_noclobber(root.join("pair.json"))?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn replace_pair(path: &Path, pair: &Pair) -> Result<()> {
    pair.validate()?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && !meta.file_type().is_symlink(),
        "invalid pair profile"
    );
    let parent = path.parent().context("missing profile root")?;
    let mut config = tempfile::NamedTempFile::new_in(parent)?;
    config.write_all(&serde_json::to_vec(pair)?)?;
    config.as_file().sync_all()?;
    config
        .persist(path)
        .map_err(|e| anyhow::anyhow!("could not update private pair profile: {}", e.error))?;
    Ok(())
}

#[cfg(unix)]
async fn configure(dir: &Path) -> Result<()> {
    let pair = fields(std::io::stdin())?;
    let staging = staging_dir(dir)?;
    let root = staging.path();
    save_pair(root, &pair)?;
    let hosts = Roles::new(root, &pair)?;
    let result = timeout(Duration::from_secs(240), hosts.connect(&pair)).await;
    hosts.close().await?;
    result.context("login timeout")??;
    for (index, profile) in pair.additional_peers.iter().enumerate() {
        let ordinal = index + 3;
        let role = format!("peer_{ordinal:03}");
        let port = 4007 + 2 * index as u16;
        let host = Host::new(root, &role, profile.clone(), port, Access::Admin)?;
        let verify = async {
            host.login_room(&pair.room_id).await?;
            ensure!(
                membership(&host.tool(Call::Room {}).await?, &pair, &profile.user_id),
                "{role} is not joined and trusted with the exact configured room roster"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let close = host.api.shutdown().await;
        close?;
        verify.with_context(|| format!("{role} room verification failed"))?;
    }
    fs::rename(root, dir)?;
    println!("Accounts verified and sessions saved. Passwords were not stored.");
    Ok(())
}

struct Roles {
    admin: Host,
    peer: Host,
}
impl Host {
    pub(super) async fn local(&self) -> Result<()> {
        let engine = thematrix_ffi::Engine::new_loopback(
            self.api.root.join("data").display().to_string(),
            self.api.root.join("downloads").display().to_string(),
            self.api.port,
        )?;
        engine.unlock_identity(self.api.unlock_key()?).await?;
        *self.api.engine.lock().await = Some(engine);
        Ok(())
    }
    pub(super) async fn login_room(&self, room: &str) -> Result<()> {
        self.local().await?;
        let engine = self
            .api
            .engine
            .lock()
            .await
            .clone()
            .context("engine missing")?;
        self.select_room(&engine, room).await
    }
    pub(super) async fn tool(&self, call: Call) -> Result<Value> {
        let name = call.name();
        tools::run(&self.api, &self.api.owner, call)
            .await
            .map_err(|e| anyhow::anyhow!("{} {name}: {}", self.api.owner.name, e.1))
    }
    pub(super) async fn resume_local(&self) -> Result<()> {
        self.api
            .engine
            .lock()
            .await
            .as_ref()
            .context("engine missing")?
            .resume()
            .await?;
        Ok(())
    }
    async fn receive(&self, room: &str, sender: &str, msg: &str) -> Result<String> {
        for _ in 0..15 {
            let view = self.tool(Call::Timeline {}).await?;
            ensure!(view["room_id"] == room, "timeline changed");
            if let Some(id) = view["timeline"]
                .as_array()
                .and_then(|rows| {
                    rows.iter()
                        .find(|r| r["sender"] == sender && r["body"] == msg && r["file"] == false)
                })
                .and_then(|r| r["event_id"].as_str())
            {
                return Ok(id.to_owned());
            }
            sleep(Duration::from_secs(2)).await;
        }
        bail!("receiver could not verify the message")
    }
}
fn membership(view: &Value, pair: &Pair, user: &str) -> bool {
    pair.roster_matches(view, user)
}

fn exact_members(view: &Value, room: &str, user: &str, expected: &[&str]) -> bool {
    view["user_id"] == user
        && view["room_id"] == room
        && view["snapshot_available"] == true
        && view["members_total"] == expected.len()
        && view["members"].as_array().is_some_and(|rows| {
            rows.len() == expected.len()
                && expected.iter().all(|id| {
                    rows.iter().any(|r| {
                        r["membership"] == "joined" && r["trusted"] == true && r["user_id"] == *id
                    })
                })
        })
}
impl Roles {
    fn new(root: &Path, pair: &Pair) -> Result<Self> {
        Ok(Self {
            admin: Host::new(root, "admin", pair.admin.clone(), 4001, Access::Admin)?,
            peer: Host::new(root, "peer", pair.peer.clone(), 4003, Access::Write)?,
        })
    }
    async fn connect(&self, pair: &Pair) -> Result<()> {
        // Wait for both devices to sign in before either worker announces its identity.
        self.admin.login_room(&pair.room_id).await?;
        self.peer.login_room(&pair.room_id).await
    }
    async fn close(&self) -> Result<()> {
        let (a, b) = tokio::join!(self.admin.api.shutdown(), self.peer.api.shutdown());
        a?;
        b?;
        Ok(())
    }
    async fn members(&self, p: &Pair) -> Result<()> {
        for (host, id) in [
            (&self.admin, &p.admin.user_id),
            (&self.peer, &p.peer.user_id),
        ] {
            ensure!(
                membership(&host.tool(Call::Room {}).await?, p, id),
                "requires exactly the two configured joined and trusted accounts"
            );
        }
        Ok(())
    }
    async fn route(&self) -> Result<String> {
        let admin = self.admin.tool(Call::Snapshot {}).await?["peer_id"]
            .as_str()
            .context("missing source")?
            .to_owned();
        let peer = self.peer.tool(Call::Snapshot {}).await?["peer_id"]
            .as_str()
            .context("missing peer")?
            .to_owned();
        ensure!(admin != peer, "duplicate network identity");
        for i in 0..20 {
            if i % 5 == 0 {
                self.admin
                    .tool(Call::Bootstrap {
                        address: format!("/ip4/127.0.0.1/tcp/4004/p2p/{peer}"),
                    })
                    .await?;
            }
            let a = self
                .admin
                .tool(Call::PeerState {
                    peer_id: peer.clone(),
                })
                .await?;
            let b = self
                .peer
                .tool(Call::PeerState {
                    peer_id: admin.clone(),
                })
                .await?;
            if [&a, &b]
                .iter()
                .all(|v| v["connected"] == true && v["relayed"] == false && v["blocked"] == false)
            {
                return Ok(admin);
            }
            sleep(Duration::from_secs(2)).await;
        }
        bail!("direct peer route unavailable")
    }
    async fn transfer(
        &self,
        p: &Pair,
        filename: &str,
        digest: &str,
        provider: String,
    ) -> Result<String> {
        self.members(p).await?;
        let offer = self
            .admin
            .tool(Call::Share {
                room_id: p.room_id.clone(),
                filename: filename.into(),
                size: SIZE,
            })
            .await?;
        ensure!(
            offer["notice"]
                .as_str()
                .is_some_and(|s| s.ends_with(digest)),
            "offer digest missing"
        );
        let id = timeout(Duration::from_secs(90), async {
            loop {
                self.peer.tool(Call::Refresh {}).await?;
                let mut offset = 0;
                loop {
                    let page = self.peer.tool(Call::Catalogue { offset }).await?;
                    let rows = page.as_array().context("invalid catalogue")?;
                    if let Some(row) = rows
                        .iter()
                        .find(|r| r["filename"] == filename && r["size"] == SIZE)
                    {
                        let id = row["transfer_id"]
                            .as_str()
                            .context("missing transfer id")?
                            .to_owned();
                        let seed = self
                            .peer
                            .tool(Call::Seed {
                                transfer_id: id.clone(),
                            })
                            .await?;
                        if seed_matches(&seed, digest, &provider) {
                            return Ok::<String, anyhow::Error>(id);
                        }
                        break;
                    }
                    if rows.len() < 64 {
                        break;
                    }
                    offset += 64;
                }
                sleep(Duration::from_secs(3)).await;
            }
        })
        .await
        .context("matching offer unavailable")??;
        self.peer
            .tool(Call::Download {
                transfer_id: id.clone(),
                digest: digest.into(),
                provider,
            })
            .await?;
        for _ in 0..60 {
            let row = self
                .peer
                .tool(Call::Transfer {
                    transfer_id: id.clone(),
                })
                .await?;
            if row["phase"] == "Complete" {
                ensure!(
                    row["completed"] == SIZE && row["total"] == SIZE,
                    "incomplete byte count"
                );
                let verified = self
                    .peer
                    .tool(Call::Verified {
                        transfer_id: id.clone(),
                    })
                    .await?;
                verify(
                    &self.peer.api.root.join("downloads"),
                    filename,
                    digest,
                    &verified,
                )?;
                return Ok(id);
            }
            ensure!(
                row["phase"] != "Failed" && row["phase"] != "Cancelled",
                "download failed"
            );
            sleep(Duration::from_secs(1)).await;
        }
        bail!("download timeout")
    }
    async fn exchange(&self, p: &Pair, file: bool) -> Result<Value> {
        self.connect(p).await?;
        tokio::try_join!(self.admin.resume_local(), self.peer.resume_local())?;
        self.members(p).await?;
        let marker = &random_key()?[..16];
        let mut report = json!({"test":if file{"file"}else{"chat"},"run":marker});
        let filename = format!("ai-core-{marker}.bin");
        let mut request = format!("Hello from AI-CORE admin [{marker}]. Please confirm receipt.");
        let mut receipt = format!("Hello, admin. Peer received [{marker}].");
        let mut digest = String::new();
        let mut _source = None;
        let mut route = None;
        if file {
            route = Some(self.route().await?);
            let dir = self.admin.api.root.join("data/outgoing");
            ensure!(!dir.is_symlink(), "invalid staging directory");
            fs::create_dir_all(&dir)?;
            let mut bytes = vec![0; SIZE as usize];
            getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
            digest = hex::encode(Sha256::digest(&bytes));
            let mut staging = tempfile::NamedTempFile::new_in(&dir)?;
            staging.write_all(&bytes)?;
            staging.persist_noclobber(dir.join(&filename))?;
            _source = Some(tempfile::TempPath::try_from_path(dir.join(&filename))?);
            request =
                format!("Admin initiating P2P {filename}, {SIZE} bytes. Verify SHA-256 {digest}.");
            receipt = format!("Peer received {filename}, {SIZE} bytes. Verified SHA-256 {digest}.");
        }
        self.members(p).await?;
        self.admin
            .tool(Call::Send {
                body: request.clone(),
            })
            .await?;
        report["admin_event"] = json!(
            self.peer
                .receive(&p.room_id, &p.admin.user_id, &request)
                .await?
        );
        if let Some(provider) = route {
            let result = self.transfer(p, &filename, &digest, provider).await;

            report["transfer_id"] = json!(result?);
            report["sha256"] = json!(digest);
            report["bytes"] = json!(SIZE);
        }
        self.members(p).await?;
        self.peer
            .tool(Call::Send {
                body: receipt.clone(),
            })
            .await?;
        report["peer_event"] = json!(
            self.admin
                .receive(&p.room_id, &p.peer.user_id, &receipt)
                .await?
        );
        report["verified"] = json!(true);
        Ok(report)
    }
}

const SIZE: u64 = 1_000_000;
fn seed_matches(seed: &Value, digest: &str, provider: &str) -> bool {
    seed["sha256"] == digest
        && seed["size"] == SIZE
        && seed["providers"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == provider))
}
fn verify(dir: &Path, name: &str, digest: &str, receipt: &Value) -> Result<()> {
    ensure!(receipt["filename"] == name, "SDK verification failed");
    let path = dir.join(name);
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() == SIZE, "unexpected download");
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(SIZE + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() == SIZE as usize && hex::encode(Sha256::digest(bytes)) == digest,
        "peer hash mismatch"
    );
    Ok(())
}

async fn run(dir: &Path, mode: &str) -> Result<Value> {
    let (p, root) = Pair::read(&dir.join("pair.json"))?;
    ensure!(
        p.admin.password.is_none() && p.peer.password.is_none(),
        "connector requires saved sessions"
    );
    let roles = Roles::new(&root, &p)?;
    let result = timeout(Duration::from_secs(480), roles.exchange(&p, mode == "file")).await;
    roles.close().await?;
    result.context("test timed out, check room before repeating")?
}

pub async fn cli(args: Vec<String>) -> Result<()> {
    match args.as_slice() {
        [op] if op == "check" => {
            println!("{}", check().await?);
            Ok(())
        }
        #[cfg(unix)]
        [op, name] if op == "supervise-csv" => {
            supervisor::supervise_csv(&profile_dir(name)?).await
        }
        #[cfg(unix)]
        [op, name] if op == "supervise-create" => {
            supervisor::create_room(&profile_dir(name)?).await
        }
        [op, name] if op == "supervise-join" => {
            supervisor::join_created_room(&profile_dir(name)?).await
        }
        #[cfg(unix)]
        [op, name] if op == "add-supervisor" => {
            supervisor::add_to_existing(&profile_dir(name)?).await
        }
        #[cfg(unix)]
        [op, name] if op == "configure" => configure(&profile_dir(name)?).await,
        [op, name, mode] if matches!(mode.as_str(), "chat" | "file") => {
            let dir = profile_dir(name)?;
            Pair::read(&dir.join("pair.json"))?;
            match op.as_str() {
                "run" => {
                    println!("{}", run(&dir, mode).await?);
                    Ok(())
                }
                "serve" | "stdio" => protocol::serve(dir, mode.clone(), op == "stdio").await,
                _ => bail!("expected run, serve or stdio"),
            }
        }
        _ => bail!(
            "AI-CORE connector supervise-create|supervise-join NAME | configure NAME | run|serve|stdio NAME chat|file"
        ),
    }
}

async fn check() -> Result<Value> {
    let tmp = tempfile::tempdir()?;
    let p = Pair {
        room_id: String::new(),
        admin: Profile::isolated()?,
        peer: Profile::isolated()?,
        additional_peers: vec![],
        supervisor: None,
    };
    let roles = Roles::new(tmp.path(), &p)?;
    let result = async {
        roles.admin.local().await?;
        roles.peer.local().await?;
        tokio::try_join!(roles.admin.resume_local(), roles.peer.resume_local())?;
        let a = roles.admin.tool(Call::Snapshot {}).await?;
        let b = roles.peer.tool(Call::Snapshot {}).await?;
        ensure!(
            a["peer_id"].is_string() && b["peer_id"].is_string() && a["peer_id"] != b["peer_id"],
            "invalid SDK identities"
        );
        ensure!(
            roles.peer.tool(Call::Shutdown {}).await.is_err(),
            "peer permission failure"
        );
        Ok(json!({"offline":true,"workers":2,"distinct_peer_ids":true,"peer_shutdown_denied":true}))
    }
    .await;
    roles.close().await?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pair() -> Pair {
        let data = [
            "!room:example.org",
            "2",
            "https://example.org",
            "@one:example.org",
            "alice",
            "secret-one",
            "https://example.net",
            "@two:example.net",
            "bob",
            "secret-two",
        ]
        .join("\0");
        fields(data.as_bytes()).unwrap()
    }
    #[test]
    fn accounts() {
        assert!(profile_dir("../etc").is_err());
        assert!(valid_room(&format!("!{}", "a".repeat(43))));
        assert!(!valid_room("!bad"));
        let p = pair();
        assert_ne!(p.admin.profile_key, p.peer.profile_key);
        assert_ne!(p.admin.password, p.peer.password);
        let out = String::from_utf8(serde_json::to_vec(&p).unwrap()).unwrap();
        for text in ["secret-one", "secret-two", "alice", "bob"] {
            assert!(!out.contains(text));
        }
        let saved: Pair = serde_json::from_str(&out).unwrap();
        assert!(saved.admin.username.is_none() && saved.peer.password.is_none());
        saved.validate().unwrap();
    }
    #[test]
    fn require_exact_room() {
        let p = pair();
        let mut view = json!({"user_id":p.admin.user_id,"room_id":p.room_id,"snapshot_available":true,"members_total":2,"members":[{"membership":"joined","trusted":true,"user_id":p.admin.user_id},{"membership":"joined","trusted":true,"user_id":p.peer.user_id}]});
        assert!(membership(&view, &p, &p.admin.user_id));
        assert!(!membership(&view, &p, &p.peer.user_id));
        view["members_total"] = json!(3);
        assert!(!membership(&view, &p, &p.admin.user_id));
        view["members_total"] = json!(2);
        view["members"][1]["membership"] = json!("invited");
        assert!(!membership(&view, &p, &p.admin.user_id));
    }
    #[test]
    fn receipt_checks_real_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = vec![42; SIZE as usize];
        let digest = hex::encode(Sha256::digest(&bytes));
        let seed = json!({"providers":["alice"],"size":SIZE,"sha256":digest});
        assert!(seed_matches(&seed, &digest, "alice"));
        assert!(!seed_matches(&seed, &digest, "mallory"));
        let check = |receipt: Value| verify(tmp.path(), "test.bin", &digest, &receipt);
        let receipt = json!({"filename":"test.bin"});
        fs::write(tmp.path().join("test.bin"), bytes).unwrap();
        assert!(check(receipt.clone()).is_ok());
        assert!(check(json!({"filename":null})).is_err());
        fs::write(tmp.path().join("test.bin"), vec![0; SIZE as usize]).unwrap();
        assert!(check(receipt).is_err());
    }
}
