//! Local setup only. Every room operation goes through the AI-CORE tool dispatcher.
use super::*;

const SUPERVISOR_NAME: &str = "supervisor007";
#[cfg(test)]
const VIEW_POLL_DELAY: Duration = Duration::from_millis(1);
#[cfg(not(test))]
const VIEW_POLL_DELAY: Duration = Duration::from_secs(2);

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct PendingSetup {
    creation_started: bool,
    room_id: Option<String>,
    total_members: usize,
    supervisor: Profile,
    participants: Vec<Profile>,
    invites_started: bool,
}

fn account(server: &str, login: &str, password: &str) -> Result<Profile> {
    ensure!(
        server.len() <= 2048 && login.len() <= 512 && password.len() <= 4096,
        "account credentials exceed the configured field limits"
    );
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

fn roster(input: impl Read, csv: bool) -> Result<PendingSetup> {
    let data = input_fields(input)?;
    let f: Vec<_> = data.split_terminator('\0').collect();
    ensure!(
        f.len() >= 4 && f.iter().all(|v| !v.is_empty()),
        "expected homeserver, total room members, and supervisor login"
    );
    let server = f[0].trim_end_matches('/');
    let total = f[1].parse::<usize>().context("invalid room member count")?;
    ensure!(
        (3..=MAX_ROOM_MEMBERS).contains(&total),
        "choose between 3 and 256 total room members, including supervisor007"
    );
    let supervisor = account(server, f[2], f[3])?;
    let participants = if csv {
        participant_accounts(&f[4..], total, &supervisor)?
    } else {
        ensure!(f.len() == 4, "unexpected creator fields");
        check_manual_creator(&supervisor)?;
        Vec::new()
    };
    Ok(PendingSetup {
        creation_started: false,
        room_id: None,
        total_members: total,
        supervisor,
        participants,
        invites_started: false,
    })
}

fn check_manual_creator(profile: &Profile) -> Result<()> {
    ensure!(
        profile.user_id.starts_with("@supervisor007:"),
        "use the @supervisor007 Matrix account to create the room"
    );
    Ok(())
}

fn participant_credentials(input: impl Read, setup: &PendingSetup) -> Result<Vec<Profile>> {
    let data = input_fields(input)?;
    let f: Vec<_> = data.split_terminator('\0').collect();
    ensure!(
        f.len() >= 3 && f.iter().all(|v| !v.is_empty()),
        "expected total room members and participant credentials"
    );
    let total = f[0].parse::<usize>().context("invalid room member count")?;
    ensure!(
        total == setup.total_members && (3..=MAX_ROOM_MEMBERS).contains(&total),
        "member count must match the count selected before room creation"
    );
    participant_accounts(&f[1..], total, &setup.supervisor)
}

fn participant_accounts(f: &[&str], total: usize, supervisor: &Profile) -> Result<Vec<Profile>> {
    ensure!(
        f.len() == (total - 1) * 2,
        "provide credentials for every account after supervisor007"
    );
    let server = &supervisor.homeserver;
    let profiles = f
        .chunks_exact(2)
        .map(|fields| account(server, fields[0], fields[1]))
        .collect::<Result<Vec<_>>>()?;
    let ids = std::iter::once(supervisor)
        .chain(profiles.iter())
        .map(|profile| profile.user_id.to_ascii_lowercase())
        .collect::<Vec<_>>();
    ensure!(
        ids.iter().collect::<BTreeSet<_>>().len() == ids.len(),
        "all room participants must use distinct Matrix accounts"
    );
    ensure!(
        ids.len() == total,
        "configured room member count does not match credentials"
    );
    Ok(profiles)
}

fn participant_role(index: usize) -> String {
    match index {
        0 => "admin".to_owned(),
        1 => "peer".to_owned(),
        _ => format!("peer_{:03}", index + 1),
    }
}

fn participant_api_port(index: usize) -> u16 {
    match index {
        0 => 4001,
        1 => 4003,
        _ => 4007 + 2 * (index - 2) as u16,
    }
}

fn invited_room(view: &Value, room: &str) -> Option<bool> {
    view["rooms"].as_array()?.iter().find_map(|entry| {
        (entry["room_id"] == room)
            .then(|| entry["invited"].as_bool())
            .flatten()
    })
}

trait SetupApi {
    async fn invoke(&self, call: Call) -> Result<Value>;
}
impl SetupApi for Host {
    async fn invoke(&self, call: Call) -> Result<Value> {
        self.tool(call).await
    }
}

// Setup resumes by reconciling live room state. Invite checks active membership
// before issuing a new invite; already joined participants restore the room.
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
    wait_view(owner, supervisor, |v| {
        exact_members(v, &room, supervisor, &[supervisor])
    })
    .await?;
    Ok(room)
}

// Do not restart an in-flight Matrix request when printing a heartbeat.
async fn timed_setup<T>(
    stage: &str,
    limit: Duration,
    work: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    eprintln!("[setup] {stage}");
    let start = tokio::time::Instant::now();
    let task = timeout(limit, work);
    tokio::pin!(task);
    loop {
        tokio::select! {
            result = &mut task => {
                let outcome = result.with_context(|| {
                    format!("{stage} timed out after {}s", limit.as_secs())
                })?;
                return outcome.with_context(|| stage.to_owned());
            }
            _ = sleep(Duration::from_secs(15)) => {
                eprintln!("[setup] {stage} ({}s elapsed)", start.elapsed().as_secs());
            }
        }
    }
}

async fn sign_in_participants<A: SetupApi>(
    participants: &[A],
    ids: &[String],
    limit: Duration,
) -> Result<()> {
    ensure!(
        ids.len() == participants.len() + 1 && (3..=MAX_ROOM_MEMBERS).contains(&ids.len()),
        "room setup supports 3 to 256 distinct accounts including the creator"
    );
    for (index, (participant, id)) in participants.iter().zip(&ids[1..]).enumerate() {
        let role = participant_role(index);
        let account = index + 2;
        let total = ids.len();
        let stage = format!("{role} (account {account}/{total}): Matrix login and sync");
        let view = timed_setup(&stage, limit, participant.invoke(Call::Connect {})).await?;
        ensure!(
            view["user_id"].as_str() == Some(id.as_str()) && view["room_id"].is_null(),
            "{role}: unexpected participant identity or selected room"
        );
        eprintln!("[setup] {role}: sign-in complete");
    }
    Ok(())
}

async fn invite_and_join<A: SetupApi>(
    creator: &A,
    participants: &[A],
    ids: &[String],
    room: &str,
    before_invites: impl FnOnce() -> Result<()>,
) -> Result<()> {
    before_invites()?;
    for (index, id) in ids[1..].iter().enumerate() {
        eprintln!("[setup] Inviting {}", participant_role(index));
        let view = creator
            .invoke(Call::Invite {
                user_id: id.clone(),
            })
            .await?;
        ensure!(
            view["room_id"] == room && view["user_id"].as_str() == Some(ids[0].as_str()),
            "invitation room changed"
        );
    }
    for (index, (participant, id)) in participants.iter().zip(&ids[1..]).enumerate() {
        eprintln!("[setup] Joining {}", participant_role(index));
        let mut view = participant.invoke(Call::Room {}).await?;
        if invited_room(&view, room).is_none() {
            wait_view(participant, id, |v| invited_room(v, room).is_some()).await?;
            view = participant.invoke(Call::Room {}).await?;
        }
        let joined = if invited_room(&view, room) == Some(false) {
            let hint = hex::encode(Sha256::digest(format!("{}\0{room}", id)));
            participant.invoke(Call::RestoreRoom { hint }).await?
        } else {
            participant
                .invoke(Call::JoinRoom {
                    room_id: room.to_owned(),
                })
                .await?
        };
        ensure!(
            joined["user_id"].as_str() == Some(id.as_str()) && joined["room_id"] == room,
            "join mismatch"
        );
    }
    let expected = ids.iter().map(String::as_str).collect::<Vec<_>>();
    let members = std::iter::once(creator).chain(participants).zip(ids);
    for (index, (api, id)) in members.enumerate() {
        eprintln!("[setup] Verifying membership for account {}", index + 1);
        wait_view(api, id, |v| exact_members(v, room, id, &expected))
            .await
            .context("all configured accounts must be joined and trusted")?;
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
        (3..=MAX_ROOM_MEMBERS).contains(&setup.total_members),
        "pending setup has an invalid room member count"
    );
    ensure!(
        setup.participants.is_empty() || setup.participants.len() + 1 == setup.total_members,
        "pending setup has an inconsistent participant count"
    );
    ensure!(
        setup.creation_started,
        "pending room creation was not started"
    );
    Ok(setup)
}

pub(super) async fn create_room(dir: &Path) -> Result<()> {
    let mut setup = roster(std::io::stdin(), false)?;
    create_pending(dir, &mut setup).await
}

pub(super) async fn supervise_csv(dir: &Path) -> Result<()> {
    let mut requested = roster(std::io::stdin(), true)?;
    let root = dir.with_extension("pending");
    if !root.exists() {
        create_pending(dir, &mut requested).await?;
    }
    let saved = load_pending(&root)?;
    ensure!(
        saved.supervisor.user_id == requested.supervisor.user_id
            && saved.supervisor.homeserver == requested.supervisor.homeserver
            && saved.total_members == requested.total_members,
        "CSV creator, homeserver and count must match the pending room"
    );
    join_pending(dir, saved, requested.participants).await
}

async fn create_pending(dir: &Path, setup: &mut PendingSetup) -> Result<()> {
    let root = pending_root(dir)?;
    let supervisor = setup.supervisor.clone();
    // Persist only the session key and identity. Profile serialization omits
    // login passwords; the encrypted SDK session is retained under this root.
    save_pending(&root, setup)?;
    let host = Host::new(
        &root,
        SUPERVISOR_NAME,
        supervisor.clone(),
        4005,
        Access::Admin,
    )?;
    eprintln!("[setup] Signing in supervisor and creating encrypted room");
    let result = timeout(Duration::from_secs(240), async {
        host.local().await?;
        let room = create_room_api(&host, &supervisor.user_id, || {
            setup.creation_started = true;
            save_pending(&root, setup)
        })
        .await?;
        setup.room_id = Some(room.clone());
        save_pending(&root, setup)?;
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
    if setup.participants.is_empty() {
        println!(
            "{}",
            json!({"room_id":room,"phase":"created","next":"enter admin and peer credentials"})
        );
    }
    Ok(())
}

pub(super) async fn join_created_room(dir: &Path) -> Result<()> {
    let root = dir.with_extension("pending");
    let setup = load_pending(&root)?;
    check_manual_creator(&setup.supervisor)?;
    let participants = participant_credentials(std::io::stdin(), &setup)?;
    join_pending(dir, setup, participants).await
}

async fn join_pending(
    dir: &Path,
    mut setup: PendingSetup,
    mut participants: Vec<Profile>,
) -> Result<()> {
    let root = dir.with_extension("pending");
    if !setup.participants.is_empty() {
        ensure!(
            participants.len() == setup.participants.len(),
            "participant count changed in pending setup; inspect it and use a fresh profile name"
        );
        for (index, (candidate, saved)) in
            participants.iter_mut().zip(&setup.participants).enumerate()
        {
            ensure!(
                candidate.user_id == saved.user_id,
                "participant {} Matrix ID changed in pending setup; inspect it and use a fresh profile name",
                index + 1
            );
            candidate.profile_key.clone_from(&saved.profile_key);
        }
    }
    setup.participants.clone_from(&participants);
    save_pending(&root, &setup)?;
    let room = setup.room_id.clone().context("missing pending room ID")?;
    let ids = std::iter::once(&setup.supervisor)
        .chain(participants.iter())
        .map(|profile| profile.user_id.clone())
        .collect::<Vec<_>>();
    let creator = Host::new(
        &root,
        SUPERVISOR_NAME,
        setup.supervisor.clone(),
        4005,
        Access::Admin,
    )?;
    let participant_hosts = participants
        .iter()
        .enumerate()
        .map(|(index, profile)| {
            Host::new(
                &root,
                &participant_role(index),
                profile.clone(),
                participant_api_port(index),
                Access::Admin,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let setup_timeout = Duration::from_secs(480.max(ids.len() as u64 * 15));
    let prepare = async {
        for (index, host) in participant_hosts.iter().enumerate() {
            eprintln!("[setup] Initializing {}", participant_role(index));
            host.local().await?;
        }
        eprintln!("[setup] Restoring supervisor room");
        creator.login_room(&room).await?;
        let creator_view = creator.tool(Call::Room {}).await?;
        ensure!(
            exact_members(&creator_view, &room, ids[0].as_str(), &[ids[0].as_str()],),
            "created room membership changed before participant setup"
        );
        creator.resume_local().await
    };
    let result = async {
        timed_setup("Preparing room", setup_timeout, prepare).await?;
        // A slow login must not consume the time reserved for later accounts or joins.
        sign_in_participants(&participant_hosts, &ids, Duration::from_secs(180)).await?;
        let join = invite_and_join(&creator, &participant_hosts, &ids, &room, || {
            let marker_path = root.join("invitations-started");
            match fs::symlink_metadata(&marker_path) {
                Ok(meta) => {
                    ensure!(
                        meta.is_file() && !meta.file_type().is_symlink(),
                        "invalid invitation progress marker"
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let mut marker = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&marker_path)?;
                    marker.write_all(room.as_bytes())?;
                    marker.sync_all()?;
                }
                Err(error) => return Err(error.into()),
            }
            setup.invites_started = true;
            save_pending(&root, &setup)
        });
        timed_setup("Joining and verifying room", setup_timeout, join).await
    }
    .await;
    if let Err(error) = &result {
        eprintln!("[setup] {error:#}. Closing engines and preserving pending setup.");
    }
    let mut close_error = None;
    for host in &participant_hosts {
        if let Err(error) = host.api.shutdown().await {
            close_error.get_or_insert(error);
        }
    }
    if let Err(error) = creator.api.shutdown().await {
        close_error.get_or_insert(error);
    }
    if let Some(error) = close_error {
        return Err(error.into());
    }
    result?;
    let pair = Pair {
        room_id: room,
        admin: participants.remove(0),
        peer: participants.remove(0),
        additional_peers: participants,
        supervisor: Some(setup.supervisor.clone()),
    };
    save_pair(&root, &pair)?;
    fs::remove_file(root.join("setup.json"))?;
    fs::remove_file(root.join("room-created"))?;
    fs::remove_file(root.join("invitations-started"))?;
    fs::rename(&root, dir)?;
    println!(
        "{}",
        json!({"room_id":pair.room_id,"joined":ids.len(),"supervisor_left":false,"profile_saved":true,"next":"start agents"})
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
        let pair_members = pair
            .participant_profiles()
            .into_iter()
            .map(|profile| profile.user_id.as_str())
            .collect::<Vec<_>>();
        ensure!(
            exact_members(&before, &pair.room_id, &pair.admin.user_id, &pair_members),
            "room must contain exactly the configured members before adding supervisor007"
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
        for (host, user) in [
            (&admin, pair.admin.user_id.as_str()),
            (&supervisor, profile.user_id.as_str()),
        ] {
            let view = host.tool(Call::Room {}).await?;
            ensure!(
                updated.roster_matches(&view, user),
                "all configured users must be joined and trusted in the same room"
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
    let joined = pair.room_profiles().len();
    println!(
        "{}",
        json!({"room_id":pair.room_id,"joined":joined,"supervisor":"supervisor007","profile_saved":true})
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
    fn csv_uses_ordered_accounts_and_keeps_manual_creator_rule() {
        let creator = "https://example.org\x003\0@peer001:example.org\0secret-one\0";
        assert!(roster(creator.as_bytes(), false).is_err());
        assert!(roster(creator.as_bytes(), true).is_err());
        let data = format!("{creator}@peer002:example.org\0two\0@peer003:example.org\0three");
        let setup = roster(data.as_bytes(), true).unwrap();
        assert_eq!(setup.supervisor.user_id, "@peer001:example.org");
        assert_eq!(setup.participants[0].user_id, "@peer002:example.org");
        assert_eq!(setup.participants[1].user_id, "@peer003:example.org");
        assert!(!serde_json::to_string(&setup).unwrap().contains("secret-"));
        let duplicate = data.replace("@peer003", "@peer001");
        assert!(roster(duplicate.as_bytes(), true).is_err());
    }

    #[test]
    fn distinct_accounts_and_three_saved_without_passwords() {
        let supervisor = account("https://example.org", "supervisor007", "pass-one").unwrap();
        let pending = PendingSetup {
            creation_started: true,
            room_id: None,
            total_members: 3,
            supervisor: supervisor.clone(),
            participants: Vec::new(),
            invites_started: false,
        };
        let participants = format!("3\0{}\0pass-two\0bob\0pass-three", IDS[1]);
        let mut profiles = participant_credentials(participants.as_bytes(), &pending).unwrap();
        assert_eq!(
            std::iter::once(supervisor.user_id.as_str())
                .chain(profiles.iter().map(|profile| profile.user_id.as_str()))
                .collect::<Vec<_>>(),
            IDS
        );
        assert!(account("http://example.org", "alice", "pass-two").is_err());
        assert!(
            participant_credentials(
                format!("3\0{}\0pass-two\0supervisor007\0pass-three", IDS[1]).as_bytes(),
                &pending
            )
            .is_err()
        );
        assert!(
            participant_credentials(
                format!("3\0{}\0\0bob\0pass-three", IDS[1]).as_bytes(),
                &pending
            )
            .is_err()
        );
        let tmp = tempfile::tempdir().unwrap();
        let pair = Pair {
            room_id: ROOM.into(),
            supervisor: Some(supervisor.clone()),
            admin: profiles.remove(0),
            peer: profiles.remove(0),
            additional_peers: profiles,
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
        let ids = IDS.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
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
        sign_in_participants(&agents[1..], &ids, Duration::from_secs(1)).await?;
        invite_and_join(&agents[0], &agents[1..], &ids, &room, || Ok(())).await?;
        Ok(room)
    }
    #[tokio::test]
    async fn stalled_sign_in_identifies_role_without_disclosing_matrix_id() {
        struct Login(bool);
        impl SetupApi for Login {
            async fn invoke(&self, call: Call) -> Result<Value> {
                assert!(matches!(call, Call::Connect {}));
                if self.0 {
                    std::future::pending().await
                } else {
                    Ok(json!({"user_id":IDS[1],"room_id":null}))
                }
            }
        }
        let ids = IDS.map(str::to_owned);
        let accounts = [Login(false), Login(true)];
        let result = sign_in_participants(&accounts, &ids, Duration::from_millis(20)).await;
        let message = result.unwrap_err().to_string();
        assert!(message.contains("peer (account 3/3): Matrix login and sync timed out"));
        assert!(!message.contains(IDS[2]));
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
