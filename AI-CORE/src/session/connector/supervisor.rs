//! Local setup only. Every room operation goes through the AI-CORE tool dispatcher.
use super::*;

const NAMES: [&str; 3] = ["supervisor007", "admin", "peer"];
#[cfg(test)]
const VIEW_POLL_DELAY: Duration = Duration::from_millis(1);
#[cfg(not(test))]
const VIEW_POLL_DELAY: Duration = Duration::from_secs(2);

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct PendingSetup {
    creation_started: bool,
    room_id: Option<String>,
    supervisor: Profile,
    admin: Option<Profile>,
    peer: Option<Profile>,
    invites_started: bool,
}

fn account(server: &str, login: &str, password: &str) -> Result<Profile> {
    let uri = server
        .parse::<hyper::Uri>()
        .map_err(|_| anyhow::anyhow!("invalid homeserver"))?;
    ensure!(
        uri.scheme_str() == Some("https") && uri.host().is_some() && uri.query().is_none(),
        "use an HTTPS homeserver URL"
    );
    let (local, host) = if let Some(id) = login.strip_prefix('@') {
        id.split_once(':').context("expected full Matrix ID")?
    } else {
        (login, uri.host().unwrap())
    };
    ensure!(
        !local.is_empty()
            && !host.is_empty()
            && !local.contains(['@', ':'])
            && !host.contains('@')
            && !login.chars().any(|c| c.is_whitespace() || c.is_control()),
        "invalid login"
    );
    Ok(Profile {
        homeserver: server.into(),
        user_id: format!("@{local}:{host}"),
        username: Some(local.into()),
        password: Some(password.into()),
        profile_key: random_key()?,
    })
}

fn creator_credentials(input: impl Read) -> Result<Profile> {
    let data = input_fields(input)?;
    let f: Vec<_> = data.split_terminator('\0').collect();
    ensure!(
        f.len() == 3 && f.iter().all(|v| !v.is_empty()),
        "expected the homeserver and supervisor007 login"
    );
    let server = f[0].trim_end_matches('/');
    let profile = account(server, f[1], f[2])?;
    ensure!(
        profile
            .user_id
            .split_once(':')
            .is_some_and(|(local, _)| local == "@supervisor007"),
        "use the @supervisor007 Matrix account to create the room"
    );
    Ok(profile)
}

fn participant_credentials(input: impl Read, setup: &PendingSetup) -> Result<[Profile; 2]> {
    let data = input_fields(input)?;
    let f: Vec<_> = data.split_terminator('\0').collect();
    ensure!(
        f.len() == 4 && f.iter().all(|v| !v.is_empty()),
        "expected admin and peer login credentials"
    );
    let server = &setup.supervisor.homeserver;
    let profiles = [account(server, f[0], f[1])?, account(server, f[2], f[3])?];
    let ids = [
        setup.supervisor.user_id.to_ascii_lowercase(),
        profiles[0].user_id.to_ascii_lowercase(),
        profiles[1].user_id.to_ascii_lowercase(),
    ];
    ensure!(
        ids.iter().collect::<BTreeSet<_>>().len() == 3,
        "supervisor, admin and peer must be distinct accounts"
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
        sleep(VIEW_POLL_DELAY).await;
    }
    bail!("expected invitation or membership did not appear")
}

async fn create_room_api<A: SetupApi>(
    owner: &A,
    supervisor: &str,
    before_create: impl FnOnce() -> Result<()>,
) -> Result<String> {
    let view = owner.invoke(Call::Connect {}).await?;
    ensure!(
        view["user_id"] == supervisor && view["room_id"].is_null(),
        "unexpected supervisor identity or selected room"
    );
    before_create()?;
    let created = owner.invoke(Call::CreateRoom {}).await?;
    let room = created["room_id"]
        .as_str()
        .filter(|id| valid_room(id))
        .context("no valid encrypted room ID returned by AI-CORE")?
        .to_owned();
    ensure!(created["user_id"] == supervisor, "unexpected room creator");
    owner.invoke(Call::Resume {}).await?;
    wait_view(owner, supervisor, |v| {
        exact_members(v, &room, supervisor, &[supervisor])
    })
    .await?;
    Ok(room)
}

async fn invite_and_join<A: SetupApi>(
    agents: &[A; 3],
    ids: [&str; 3],
    room: &str,
    before_invites: impl FnOnce() -> Result<()>,
) -> Result<()> {
    // Both participants authenticate only after the creator has created the room.
    for i in 1..3 {
        let view = agents[i]
            .invoke(Call::Connect {})
            .await
            .with_context(|| format!("{} sign-in", NAMES[i]))?;
        ensure!(
            view["user_id"] == ids[i] && view["room_id"].is_null(),
            "unexpected {} identity or selected room",
            NAMES[i]
        );
    }
    before_invites()?;
    for id in &ids[1..] {
        let view = agents[0]
            .invoke(Call::Invite {
                user_id: (*id).to_owned(),
            })
            .await?;
        ensure!(
            view["room_id"] == room && view["user_id"] == ids[0],
            "invitation room changed"
        );
    }
    for i in 1..3 {
        wait_view(&agents[i], ids[i], |v| {
            v["rooms"].as_array().is_some_and(|rooms| {
                rooms
                    .iter()
                    .any(|r| r["room_id"] == room && r["invited"] == true)
            })
        })
        .await?;
        let joined = agents[i]
            .invoke(Call::JoinRoom {
                room_id: room.to_owned(),
            })
            .await?;
        ensure!(
            joined["user_id"] == ids[i] && joined["room_id"] == room,
            "join mismatch"
        );
        agents[i].invoke(Call::Resume {}).await?;
    }
    for (api, id) in agents.iter().zip(ids) {
        wait_view(api, id, |v| exact_members(v, room, id, &ids))
            .await
            .context("all three accounts must be joined and trusted")?;
    }
    Ok(())
}

#[cfg(unix)]
fn pending_root(dir: &Path) -> Result<PathBuf> {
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
    ensure!(!dir.exists(), "profile exists. Choose a new name");
    let pending = dir.with_extension("pending");
    ensure!(
        fs::symlink_metadata(&pending).is_err(),
        "a pending setup already exists. Inspect it before retrying"
    );
    fs::DirBuilder::new().mode(0o700).create(&pending)?;
    Ok(pending)
}

#[cfg(unix)]
fn save_pending(root: &Path, setup: &PendingSetup) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    file.write_all(&serde_json::to_vec(setup)?)?;
    file.as_file().sync_all()?;
    file.persist(root.join("setup.json"))
        .map_err(|e| anyhow::anyhow!("could not save private setup state: {}", e.error))?;
    Ok(())
}

fn load_pending(root: &Path) -> Result<PendingSetup> {
    let data = super::private_file(&root.join("setup.json"))?;
    let setup: PendingSetup = serde_json::from_slice(&data)
        .map_err(|_| anyhow::anyhow!("invalid pending AI-CORE setup"))?;
    ensure!(
        setup.room_id.as_deref().is_some_and(valid_room),
        "no confirmed room ID in pending setup; inspect Matrix before retrying"
    );
    ensure!(
        setup.creation_started,
        "pending room creation was not started"
    );
    ensure!(
        !root.join("invitations-started").exists() && !setup.invites_started,
        "room invitations may already have been sent. Inspect membership before retrying"
    );
    ensure!(
        setup
            .supervisor
            .user_id
            .split_once(':')
            .is_some_and(|(local, _)| local == "@supervisor007"),
        "pending room creator is not supervisor007"
    );
    Ok(setup)
}

pub(super) async fn create_room(dir: &Path) -> Result<()> {
    let supervisor = creator_credentials(std::io::stdin())?;
    let root = pending_root(dir)?;
    let mut setup = PendingSetup {
        creation_started: false,
        room_id: None,
        supervisor: supervisor.clone(),
        admin: None,
        peer: None,
        invites_started: false,
    };
    // Persist only the session key and identity. Profile serialization omits
    // login passwords; the encrypted SDK session is retained under this root.
    save_pending(&root, &setup)?;
    let host = Host::new(&root, NAMES[0], supervisor.clone(), 4005, Access::Admin)?;
    let result = timeout(Duration::from_secs(240), async {
        host.local().await?;
        let room = create_room_api(&host, &supervisor.user_id, || {
            setup.creation_started = true;
            save_pending(&root, &setup)
        })
        .await?;
        setup.room_id = Some(room.clone());
        save_pending(&root, &setup)?;
        let mut marker = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(root.join("room-created"))?;
        marker.write_all(room.as_bytes())?;
        marker.sync_all()?;
        eprintln!("Encrypted room created through AI-CORE: {room}");
        Ok::<_, anyhow::Error>(room)
    })
    .await;
    let close = host.api.shutdown().await;
    close?;
    let room = result.context(
        "room creation timed out; inspect the pending setup and Matrix before retrying",
    )??;
    println!(
        "{}",
        json!({"room_id":room,"phase":"created","next":"enter admin and peer credentials"})
    );
    Ok(())
}

pub(super) async fn join_created_room(dir: &Path) -> Result<()> {
    let root = dir.with_extension("pending");
    let mut setup = load_pending(&root)?;
    let [mut admin_profile, mut peer_profile] = participant_credentials(std::io::stdin(), &setup)?;
    for (candidate, saved, role) in [
        (&mut admin_profile, &setup.admin, "admin"),
        (&mut peer_profile, &setup.peer, "peer"),
    ] {
        if let Some(saved) = saved {
            ensure!(
                candidate.user_id == saved.user_id,
                "{role} Matrix ID changed in pending setup; inspect it and use a fresh profile name"
            );
            candidate.profile_key.clone_from(&saved.profile_key);
        }
    }
    setup.admin = Some(admin_profile.clone());
    setup.peer = Some(peer_profile.clone());
    save_pending(&root, &setup)?;
    let room = setup.room_id.clone().context("missing pending room ID")?;
    let profiles = [
        setup.supervisor.clone(),
        admin_profile.clone(),
        peer_profile.clone(),
    ];
    let ids = profiles.each_ref().map(|profile| profile.user_id.as_str());
    let hosts = [
        Host::new(&root, NAMES[0], profiles[0].clone(), 4005, Access::Admin)?,
        Host::new(&root, NAMES[1], profiles[1].clone(), 4001, Access::Admin)?,
        Host::new(&root, NAMES[2], profiles[2].clone(), 4003, Access::Admin)?,
    ];
    let result = timeout(Duration::from_secs(480), async {
        for host in &hosts[1..] {
            host.local().await?;
        }
        hosts[0].login_room(&room).await?;
        hosts[0].resume_local().await?;
        let creator_view = hosts[0].tool(Call::Room {}).await?;
        ensure!(
            exact_members(&creator_view, &room, ids[0], &[ids[0]]),
            "created room membership changed before participant setup"
        );
        invite_and_join(&hosts, ids, &room, || {
            setup.invites_started = true;
            let mut marker = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(root.join("invitations-started"))?;
            marker.write_all(room.as_bytes())?;
            marker.sync_all()?;
            save_pending(&root, &setup)
        })
        .await?;
        Ok::<_, anyhow::Error>(())
    })
    .await;
    let (a, b, c) = tokio::join!(
        hosts[0].api.shutdown(),
        hosts[1].api.shutdown(),
        hosts[2].api.shutdown()
    );
    a?;
    b?;
    c?;
    result.context("joining timed out; inspect the room before retrying")??;
    let pair = Pair {
        room_id: room,
        supervisor: Some(profiles[0].clone()),
        admin: admin_profile,
        peer: peer_profile,
    };
    save_pair(&root, &pair)?;
    fs::remove_file(root.join("setup.json"))?;
    fs::remove_file(root.join("room-created"))?;
    fs::remove_file(root.join("invitations-started"))?;
    fs::rename(&root, dir)?;
    println!(
        "{}",
        json!({"room_id":pair.room_id,"joined":3,"supervisor_left":false,"profile_saved":true,"next":"start agents"})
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

    #[test]
    fn distinct_accounts_and_three_saved_without_passwords() {
        let supervisor = account("https://example.org", "supervisor007", "pass-one").unwrap();
        let pending = PendingSetup {
            creation_started: true,
            room_id: None,
            supervisor: supervisor.clone(),
            admin: None,
            peer: None,
            invites_started: false,
        };
        let participants = format!("{}\0pass-two\0bob\0pass-three", IDS[1]);
        let [admin, peer] = participant_credentials(participants.as_bytes(), &pending).unwrap();
        assert_eq!(
            [&supervisor.user_id, &admin.user_id, &peer.user_id].map(String::as_str),
            IDS
        );
        assert!(account("http://example.org", "alice", "pass-two").is_err());
        assert!(
            participant_credentials(
                format!("{}\0pass-two\0supervisor007\0pass-three", IDS[1]).as_bytes(),
                &pending
            )
            .is_err()
        );
        assert!(
            participant_credentials(
                format!("{}\0\0bob\0pass-three", IDS[1]).as_bytes(),
                &pending
            )
            .is_err()
        );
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
                    if role == 0 {
                        assert_eq!(s.created, 0);
                    } else {
                        assert_eq!(s.created, 1);
                    }
                    s.connected += 1;
                    return Ok(
                        json!({"user_id":if role==2&&s.wrong_login{"@other:example.org"}else{id},"room_id":null}),
                    );
                }
                Call::CreateRoom {} => {
                    assert_eq!((role, s.connected, s.created), (0, 1, 0));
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
        let room = timeout(
            Duration::from_millis(150),
            create_room_api(&agents[0], IDS[0], || {
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(pending)?;
                Ok(())
            }),
        )
        .await??;
        fs::write(pending, &room)?;
        invite_and_join(&agents, IDS, &room, || Ok(())).await?;
        Ok(room)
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
            assert_eq!(s.created, 1);
            if case == 1 {
                assert_eq!(s.joined, [IDS[0]]);
            }
        }
    }
}
