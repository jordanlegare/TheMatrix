//! Local setup only. Every room operation goes through the AI-CORE tool dispatcher.
use super::*;

const NAMES: [&str; 3] = ["supervisor007", "admin", "peer"];

fn credentials(input: impl Read) -> Result<[Profile; 3]> {
    let data = input_fields(input)?;
    let f: Vec<_> = data.split_terminator('\0').collect();
    ensure!(
        f.len() == 7 && f.iter().all(|v| !v.is_empty()),
        "expected a homeserver and three username/password pairs"
    );
    let server = f[0].trim_end_matches('/');
    let domain = server
        .strip_prefix("https://")
        .context("expected HTTPS homeserver")?;
    ensure!(
        !domain.is_empty()
            && domain
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-:".contains(&c))
            && server
                .parse::<hyper::Uri>()
                .ok()
                .and_then(|u| u.host().map(str::to_owned))
                .is_some(),
        "invalid homeserver"
    );
    let account = |i: usize| -> Result<Profile> {
        let (local, host) = if let Some(id) = f[i].strip_prefix('@') {
            id.split_once(':').context("expected full Matrix ID")?
        } else {
            (f[i], domain)
        };
        ensure!(
            !local.is_empty()
                && !host.is_empty()
                && !local.contains(['@', ':'])
                && !host.contains('@')
                && !f[i].chars().any(|c| c.is_whitespace() || c.is_control()),
            "invalid login"
        );
        Ok(Profile {
            homeserver: server.into(),
            user_id: format!("@{local}:{host}"),
            username: Some(local.into()),
            password: Some(f[i + 1].into()),
            profile_key: random_key()?,
        })
    };
    let profiles = [account(1)?, account(3)?, account(5)?];
    ensure!(
        profiles[0]
            .user_id
            .split_once(':')
            .is_some_and(|(local, _)| local == "@supervisor007"),
        "use the @supervisor007 Matrix account for the persistent supervisor role"
    );
    ensure!(
        profiles
            .iter()
            .map(|p| p.user_id.to_ascii_lowercase())
            .collect::<BTreeSet<_>>()
            .len()
            == 3,
        "supervisor, admin and peer must be distinct"
    );
    Ok(profiles)
}

trait SetupApi {
    async fn invoke(&self, call: Call) -> Result<Value>;
}
impl SetupApi for Host {
    async fn invoke(&self, call: Call) -> Result<Value> {
        self.tool(call).await
    }
}

// Only poll reads. Never repeat creation, invitation, join or departure on uncertainty.
async fn wait_view(api: &impl SetupApi, user: &str, ready: impl Fn(&Value) -> bool) -> Result<()> {
    for _ in 0..20 {
        let view = api.invoke(Call::Room {}).await?;
        ensure!(view["user_id"] == user, "account changed during setup");
        if ready(&view) {
            return Ok(());
        }
        sleep(Duration::from_secs(2)).await;
    }
    bail!("expected invitation or membership did not appear")
}

async fn provision<A: SetupApi>(agents: &[A; 3], ids: [&str; 3], pending: &Path) -> Result<String> {
    let [owner, admin, peer] = agents;
    // Authenticate every user first. A bad password must not create a room.
    for (i, api) in agents.iter().enumerate() {
        let view = api
            .invoke(Call::Connect {})
            .await
            .with_context(|| format!("{} sign-in", NAMES[i]))?;
        ensure!(
            view["user_id"] == ids[i] && view["room_id"].is_null(),
            "unexpected {} identity or room",
            NAMES[i]
        );
    }
    let mut record = fs::File::create_new(pending)
        .context("existing setup attempt, inspect the room before creating another")?;
    let created = owner.invoke(Call::CreateRoom {}).await?;
    let room = created["room_id"]
        .as_str()
        .filter(|id| valid_room(id))
        .context("no valid created room ID")?
        .to_owned();
    writeln!(record, "{room}")?;
    record.sync_all()?;
    eprintln!("Created encrypted room {room}");
    ensure!(created["user_id"] == ids[0], "unexpected room creator");
    owner.invoke(Call::Resume {}).await?;
    wait_view(owner, ids[0], |v| {
        exact_members(v, &room, ids[0], &ids[..1])
    })
    .await
    .context("creator roster")?;
    for id in &ids[1..] {
        let view = owner
            .invoke(Call::Invite {
                user_id: id.to_string(),
            })
            .await?;
        ensure!(
            view["room_id"] == room && view["user_id"] == ids[0],
            "invitation room changed"
        );
    }
    for (i, api) in [(1, admin), (2, peer)] {
        wait_view(api, ids[i], |v| {
            v["rooms"].as_array().is_some_and(|rooms| {
                rooms
                    .iter()
                    .any(|r| r["room_id"] == room && r["invited"] == true)
            })
        })
        .await
        .with_context(|| format!("{} invitation", NAMES[i]))?;
        let joined = api
            .invoke(Call::JoinRoom {
                room_id: room.clone(),
            })
            .await?;
        ensure!(
            joined["user_id"] == ids[i] && joined["room_id"] == room,
            "join mismatch"
        );
        api.invoke(Call::Resume {}).await?;
    }
    for (api, id) in agents.iter().zip(ids) {
        wait_view(api, id, |v| exact_members(v, &room, id, &ids))
            .await
            .context("all three accounts must be joined and trusted")?;
    }
    Ok(room)
}

pub(super) async fn setup(dir: &Path) -> Result<()> {
    let profiles = credentials(std::io::stdin())?;
    let staging = staging_dir(dir)?;
    let root = staging.path();
    let pending = dir.with_extension("pending");
    ensure!(
        !pending.exists(),
        "an earlier setup may have created a room. Inspect the private .pending file before retrying"
    );
    // Setup has no external clients or listeners for MCP. Preserve all three
    // account sessions so each can participate in later live discussions.
    let agents = [
        Host::new(root, NAMES[0], profiles[0].clone(), 4005, Access::Admin)?,
        Host::new(root, NAMES[1], profiles[1].clone(), 4001, Access::Admin)?,
        Host::new(root, NAMES[2], profiles[2].clone(), 4003, Access::Admin)?,
    ];
    let result = timeout(Duration::from_secs(480), async {
        for api in &agents {
            api.local().await?;
        }
        provision(
            &agents,
            profiles.each_ref().map(|p| p.user_id.as_str()),
            &pending,
        )
        .await
    })
    .await;
    let (a, b, c) = tokio::join!(
        agents[0].api.shutdown(),
        agents[1].api.shutdown(),
        agents[2].api.shutdown()
    );
    a?;
    b?;
    c?;
    let room_id = result.context("supervision timed out. Inspect the room before retrying")??;
    let [supervisor, admin, peer] = profiles;
    let pair = Pair {
        room_id,
        supervisor: Some(supervisor),
        admin,
        peer,
    };
    save_pair(root, &pair)?;
    fs::rename(root, dir)?;
    fs::remove_file(pending)?;
    println!(
        "{}",
        json!({"room_id":pair.room_id,"joined":3,"supervisor_left":false,"profile_saved":true})
    );
    Ok(())
}

fn supervisor_profile(input: impl Read, pair: &Pair) -> Result<Profile> {
    let data = input_fields(input)?;
    let fields: Vec<_> = data.split_terminator('\0').collect();
    ensure!(
        fields.len() == 4 && fields.iter().all(|value| !value.is_empty()),
        "expected supervisor homeserver, Matrix ID, username and password"
    );
    let homeserver = fields[0].trim_end_matches('/');
    let uri = homeserver
        .parse::<hyper::Uri>()
        .map_err(|_| anyhow::anyhow!("invalid homeserver"))?;
    ensure!(
        uri.scheme_str() == Some("https")
            && uri.host().is_some()
            && uri.query().is_none()
            && uri.authority().is_some(),
        "use an HTTPS homeserver URL"
    );
    let user_id = if fields[1].starts_with('@') {
        fields[1].to_owned()
    } else {
        format!("@{}:{}", fields[1], uri.host().unwrap())
    };
    ensure!(
        user_id
            .strip_prefix('@')
            .and_then(|value| value.split_once(':'))
            .is_some_and(|(local, server)| {
                local == "supervisor007"
                    && !server.is_empty()
                    && !server.contains('@')
                    && !user_id.chars().any(|c| c.is_whitespace() || c.is_control())
            }),
        "use the @supervisor007 Matrix account"
    );
    let profile = Profile {
        profile_key: random_key()?,
        homeserver: homeserver.into(),
        user_id,
        username: Some(fields[2].into()),
        password: Some(fields[3].into()),
    };
    let mut candidate = pair.clone();
    candidate.supervisor = Some(profile.clone());
    candidate.validate()?;
    Ok(profile)
}

async fn wait_for_invitation(host: &Host, room: &str, user: &str) -> Result<()> {
    for _ in 0..20 {
        let view = host.tool(Call::Room {}).await?;
        ensure!(view["user_id"] == user, "supervisor account changed");
        if view["rooms"].as_array().is_some_and(|rooms| {
            rooms
                .iter()
                .any(|row| row["room_id"] == room && row["invited"] == true)
        }) {
            return Ok(());
        }
        sleep(Duration::from_secs(2)).await;
    }
    bail!("supervisor invitation did not appear")
}

pub(super) async fn add_to_existing(dir: &Path) -> Result<()> {
    let pair_path = dir.join("pair.json");
    let (mut pair, root) = Pair::read(&pair_path)?;
    ensure!(
        pair.supervisor.is_none(),
        "supervisor007 is already configured"
    );
    let profile = supervisor_profile(std::io::stdin(), &pair)?;
    let mut updated = pair.clone();
    updated.supervisor = Some(profile.clone());
    updated.validate()?;
    let destination = root.join("supervisor007");
    ensure!(
        !destination.exists(),
        "supervisor007 profile directory already exists"
    );

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(fs::Permissions::from_mode(0o700));
    let staging = builder.tempdir_in(&root)?;
    let admin = Host::new(&root, "admin", pair.admin.clone(), 4001, Access::Admin)?;
    let supervisor = Host::new(
        staging.path(),
        "supervisor007",
        profile.clone(),
        4005,
        Access::Admin,
    )?;

    let setup = timeout(Duration::from_secs(240), async {
        admin.login_room(&pair.room_id).await?;
        let before = admin.tool(Call::Room {}).await?;
        let pair_members = [pair.admin.user_id.as_str(), pair.peer.user_id.as_str()];
        ensure!(
            exact_members(&before, &pair.room_id, &pair.admin.user_id, &pair_members),
            "room must contain exactly the existing admin and peer before adding supervisor007"
        );

        supervisor.local().await?;
        let engine = supervisor
            .api
            .engine
            .lock()
            .await
            .clone()
            .context("supervisor engine missing")?;
        let login = engine.matrix_command(profile.login()?).await?;
        ensure!(
            login.user_id == profile.user_id && login.room_id.is_none(),
            "unexpected supervisor identity or selected room"
        );
        admin
            .tool(Call::Invite {
                user_id: profile.user_id.clone(),
            })
            .await?;
        wait_for_invitation(&supervisor, &pair.room_id, &profile.user_id).await?;
        let joined = supervisor
            .tool(Call::JoinRoom {
                room_id: pair.room_id.clone(),
            })
            .await?;
        ensure!(
            joined["user_id"] == profile.user_id && joined["room_id"] == pair.room_id,
            "supervisor join did not select the intended room"
        );
        supervisor.resume_local().await?;

        for (host, user) in [
            (&admin, pair.admin.user_id.as_str()),
            (&supervisor, profile.user_id.as_str()),
        ] {
            let view = host.tool(Call::Room {}).await?;
            ensure!(
                exact_members(
                    &view,
                    &pair.room_id,
                    user,
                    &[
                        pair.admin.user_id.as_str(),
                        pair.peer.user_id.as_str(),
                        profile.user_id.as_str(),
                    ],
                ),
                "all three users must be joined and trusted in the same room"
            );
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    let (admin_close, supervisor_close) =
        tokio::join!(admin.api.shutdown(), supervisor.api.shutdown());
    admin_close?;
    supervisor_close?;
    setup.context("adding supervisor007 timed out; inspect room membership before retrying")??;

    fs::rename(staging.path().join("supervisor007"), &destination)?;
    pair.supervisor = Some(profile);
    super::replace_pair(&pair_path, &pair)?;
    println!(
        "{}",
        json!({"room_id":pair.room_id,"joined":3,"supervisor":"supervisor007","profile_saved":true})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    const IDS: [&str; 3] = [
        "@supervisor007:example.org",
        "@alice:example.org",
        "@bob:example.org",
    ];
    const ROOM: &str = "!new:example.org";

    fn logins() -> String {
        [
            "https://example.org",
            "supervisor007",
            "pass-one",
            IDS[1],
            "pass-two",
            "bob",
            "pass-three",
        ]
        .join("\0")
    }
    #[test]
    fn distinct_accounts_and_three_saved_without_passwords() {
        let data = logins();
        let profiles = credentials(data.as_bytes()).unwrap();
        assert_eq!(profiles.each_ref().map(|p| p.user_id.as_str()), IDS);
        assert!(credentials(data.replace("\0bob\0", "\0supervisor007\0").as_bytes()).is_err());
        assert!(credentials(data.replace("https:", "http:").as_bytes()).is_err());
        assert!(credentials(data.replace("pass-two", "").as_bytes()).is_err());
        let [supervisor, admin, peer] = profiles;
        let tmp = tempfile::tempdir().unwrap();
        let pair = Pair {
            room_id: ROOM.into(),
            supervisor: Some(supervisor.clone()),
            admin,
            peer,
        };
        save_pair(tmp.path(), &pair).unwrap();
        let saved = fs::read_to_string(tmp.path().join("pair.json")).unwrap();
        assert!(saved.contains(&supervisor.user_id));
        assert!(saved.contains(&supervisor.profile_key));
        assert!(!saved.contains("pass-"));
        let restored: Pair = serde_json::from_str(&saved).unwrap();
        assert_eq!(restored.room_id, ROOM);
        assert_eq!(restored.admin.user_id, IDS[1]);
        assert_eq!(restored.peer.user_id, IDS[2]);
        assert_eq!(restored.supervisor.unwrap().user_id, IDS[0]);
        assert!(save_pair(tmp.path(), &pair).is_err());
    }

    #[derive(Default)]
    struct State {
        connected: usize,
        created: usize,
        invited: Vec<String>,
        joined: Vec<String>,
        final_reads: usize,
        wrong_login: bool,
        wrong_invite: bool,
        extra_member: bool,
    }
    struct Fake<'a>(usize, &'a RefCell<State>);
    impl SetupApi for Fake<'_> {
        async fn invoke(&self, call: Call) -> Result<Value> {
            let mut s = self.1.borrow_mut();
            let role = self.0;
            let id = IDS[role];
            match call {
                Call::Connect {} => {
                    assert_eq!(s.created, 0);
                    s.connected += 1;
                    return Ok(
                        json!({"user_id":if role==2&&s.wrong_login{"@other:example.org"}else{id}}),
                    );
                }
                Call::CreateRoom {} => {
                    assert_eq!((role, s.connected, s.created), (0, 3, 0));
                    s.created += 1;
                    s.joined.push(id.into());
                }
                Call::Invite { user_id } => {
                    assert_eq!(role, 0);
                    assert_eq!(s.created, 1);
                    s.invited.push(user_id);
                }
                Call::Room {} if !s.joined.iter().any(|u| u == id) => {
                    assert_eq!(s.invited, IDS[1..]);
                    let room = if s.wrong_invite {
                        "!different:example.org"
                    } else {
                        ROOM
                    };
                    return Ok(json!({"user_id":id,"rooms":[{"room_id":room,"invited":true}]}));
                }
                Call::Room {} => {
                    if s.joined.len() == 3 {
                        s.final_reads += 1;
                    }
                    let mut rows: Vec<Value> = s
                        .joined
                        .iter()
                        .map(|u| json!({"user_id":u,"membership":"joined","trusted":true}))
                        .collect();
                    if s.extra_member && rows.len() == 3 {
                        rows.push(json!({"user_id":"@other:example.org","membership":"joined","trusted":true}));
                    }
                    return Ok(
                        json!({"room_id":ROOM,"user_id":id,"members_total":rows.len(),"members":rows,"snapshot_available":true}),
                    );
                }
                Call::JoinRoom { room_id } => {
                    assert_eq!(room_id, ROOM);
                    assert!(role > 0);
                    s.joined.push(id.into());
                }
                Call::Resume {} => assert!(s.joined.iter().any(|u| u == id)),
                other => panic!("unexpected API call {}", other.name()),
            }
            Ok(json!({"room_id":ROOM,"user_id":id}))
        }
    }
    async fn simulate(state: &RefCell<State>, pending: &Path) -> Result<String> {
        let agents = [0, 1, 2].map(|role| Fake(role, state));
        timeout(Duration::from_millis(150), provision(&agents, IDS, pending)).await?
    }
    #[tokio::test]
    async fn all_three_accounts_remain_joined_and_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let pending = dir.path().join("lab.pending");
        let s = RefCell::new(State::default());
        assert_eq!(simulate(&s, &pending).await.unwrap(), ROOM);
        assert_eq!(fs::read_to_string(&pending).unwrap().trim(), ROOM);
        assert_eq!(s.borrow().joined, IDS);
        assert_eq!(s.borrow().final_reads, 3);
        assert!(
            simulate(&RefCell::new(State::default()), &pending)
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn reject_wrong_identity_wrong_invite_and_extra_user() {
        for case in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let s = RefCell::new(State {
                wrong_login: case == 0,
                wrong_invite: case == 1,
                extra_member: case == 2,
                ..State::default()
            });
            assert!(simulate(&s, &dir.path().join("lab.pending")).await.is_err());
            let s = s.borrow();
            assert_eq!(s.created, usize::from(case != 0));
            if case == 1 {
                assert_eq!(s.joined, [IDS[0]]);
            }
        }
    }
}
