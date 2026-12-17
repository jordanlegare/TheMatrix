mod quit;

use std::{
    collections::{HashMap, HashSet},
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, RwLock, atomic::{AtomicBool, AtomicU64, Ordering}},
};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use matrix_sdk::{
    Client, LoopCtrl, RoomMemberships,
    authentication::matrix::MatrixSession,
    config::SyncSettings,
    room::MessagesOptions,
    ruma::{
        OwnedRoomId, RoomId, UserId,
        api::client::room::create_room::v3::Request as CreateRoomRequest,
        events::{
            presence::PresenceEvent,
            room::{
                member::{MembershipState, StrippedRoomMemberEvent, SyncRoomMemberEvent},
                message::{RoomMessageEventContent, SyncRoomMessageEvent},
            },
        },
    },
    store::RoomLoadSettings,
};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use tracing::{error, info, warn};

use crate::{
    dht::{self, DhtHandle},
    discovery,
    pqc::{PqcIdentity, PqcPublicBundle},
    transfer::{self, PacketReceiver},
};

const DHT_ANNOUNCEMENT_PREFIX: &str = "THEMATRIX_DHT_BOOTSTRAP/1 ";
const DHT_RELAY_ANNOUNCEMENT_PREFIX: &str = "THEMATRIX_DHT_RELAY/1 ";
const DHT_CANDIDATE_ANNOUNCEMENT_PREFIX: &str = "THEMATRIX_DHT_CANDIDATE/1 ";
const P2P_FALLBACK_REQUEST_PREFIX: &str = "THEMATRIX_P2P_FALLBACK/1 REQUEST ";
const P2P_FALLBACK_COMPLETE_PREFIX: &str = "THEMATRIX_P2P_FALLBACK/1 COMPLETE ";
const ROOM_HISTORY_REPLAY_PAGE_SIZE: u32 = 100;
// Keep the UI's recent-offer inventory bounded while continuing to scan older
// pages for every currently joined member's latest signed peer state.
const MAX_REPLAYED_ROOM_OFFERS: usize = 2_500;
const MAX_REPLAYED_FALLBACK_EVENTS: usize = 1_000;

#[derive(Debug, Clone)]
pub enum RoomTimelineContent {
    Chat { body: String },
    FileShared {
        filename: String,
        total_bytes: u64,
    },
}

#[derive(Debug, Clone)]
pub struct RoomTimelineEntry {
    pub event_id: String,
    pub sender: String,
    pub content: RoomTimelineContent,
}

#[derive(Debug, Clone)]
pub struct RoomFileOffer {
    pub sender: String,
    pub offer: transfer::FileOffer,
}

#[derive(Debug, Clone)]
pub struct RoomPeerInfo {
    pub user_id: String,
    pub peer_id: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteStatus {
    Invited,
    AlreadyInvited,
    AlreadyJoined,
}

#[derive(Debug, Clone, Default)]
pub struct InviteBatchResult {
    pub invited: usize,
    pub already_invited: usize,
    pub already_joined: usize,
    pub failed: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemberPresence {
    Online,
    Unavailable,
    Offline,
    #[default]
    Unknown,
}

impl MemberPresence {
    pub fn from_matrix_state(state: &str) -> Self {
        match state {
            "online" | "active" => Self::Online,
            "unavailable" | "idle" | "busy" => Self::Unavailable,
            "offline" => Self::Offline,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RoomMemberInfo {
    pub user_id: String,
    pub display_name: String,
    pub membership: String,
    pub trusted: bool,
    pub presence: MemberPresence,
}

#[derive(Debug, Clone, Default)]
pub struct RoomSnapshot {
    pub members: Vec<RoomMemberInfo>,
    pub timeline: Vec<RoomTimelineEntry>,
    pub offers: Vec<RoomFileOffer>,
}

#[derive(Debug, Clone)]
pub enum RoomUpdate {
    Timeline(RoomTimelineEntry),
    PeerOffer { sender: String, offer: transfer::FileOffer },
    PeerSnapshot(Vec<RoomPeerInfo>),
    Members(Vec<RoomMemberInfo>),
    MemberPresence { user_id: String, presence: MemberPresence },
    PeerAnnouncement { user_id: String, peer_id: String, online: bool, capabilities: Vec<String> },
    InvitationJoined { room_id: String, selected: bool },
    InvitationJoinFailed { room_id: String, error: String },
}

#[derive(Clone, Default)]
struct RoomPeerTracker {
    room_id: Option<String>,
    joined_users: HashSet<String>,
    peer_ids_by_user: HashMap<String, HashSet<String>>,
    /// Recipient keys are accepted only from the same signed, room-authorized
    /// announcements that establish this peer's libp2p identity.
    pqc_public_keys_by_peer: HashMap<String, PqcPublicBundle>,
    // Retain signed ordering tombstones as well as active routes. Matrix sync
    // callbacks can be scheduled out of timeline order.
    latest_announcement_revision_by_user: HashMap<String, HashMap<String, u64>>,
}

#[derive(Clone)]
struct DhtAnnouncementTargets {
    peers: mpsc::Sender<discovery::RoomPeerUpdate>,
    offers: mpsc::Sender<RoomFileOffer>,
    fallback_requests: mpsc::Sender<(String, String, String)>,
    fallback_completions: mpsc::Sender<(String, String, String)>,
}

// Revalidate every cached record through the same membership, signature, expiry,
// and manifest checks as a freshly downloaded Matrix event.
#[derive(serde::Serialize, serde::Deserialize)]
struct ReplayCheckpoint {
    room_id: String,
    users: Vec<String>,
    head: String,
    messages: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct MatrixController {
    client: Client,
    sync_shutdown: watch::Sender<bool>,
    sync_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    sync_finished: watch::Receiver<bool>,
    room_keys_shutdown: watch::Sender<bool>,
    room_keys_stopped: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
    room_id: Arc<RwLock<Option<OwnedRoomId>>>,
    authorized_users: Arc<RwLock<HashMap<String, bool>>>,
    member_presence: Arc<RwLock<HashMap<String, MemberPresence>>>,
    room_peer_tracker: Arc<RwLock<RoomPeerTracker>>,
    dht_announcement_targets: Arc<RwLock<Option<DhtAnnouncementTargets>>>,
    dht_subscription_generation: Arc<AtomicU64>,
    dht_announcement_handler_registered: Arc<AtomicBool>,
    dht_snapshot_room_id: Arc<RwLock<Option<String>>>,
    tracker_update_lock: Arc<Mutex<()>>,
    replay_lock: Arc<Mutex<()>>,
    room_updates: broadcast::Sender<RoomUpdate>,
    transfer_updates: transfer::TransferUpdateHub,
    packet_receiver: PacketReceiver,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
}

impl fmt::Debug for MatrixController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MatrixController")
            .field("user_id", &self.client.user_id().map(ToString::to_string))
            .finish_non_exhaustive()
    }
}

async fn read_saved_session(path: &Path) -> Result<Option<MatrixSession>> {
    match tokio::fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .context("saved Matrix session is invalid; preserve it for recovery")
            .map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("could not read saved Matrix session"),
    }
}

struct MobileConnect<'a> {
    keys: &'a crate::mobile_matrix::MatrixSecrets,
    identities: &'a crate::mobile_identity::Identities,
    restore: bool,
}

fn matches_room_hint(user: &str, room: &RoomId, hint: &str) -> bool {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(format!("{user}\0{room}"));
    hex::encode(digest) == hint
}

impl MatrixController {
    pub async fn connect(
        homeserver: &str,
        username: &str,
        password: &str,
        paths: crate::StoragePaths,
    ) -> Result<Self> {
        Self::connect_impl(homeserver, username, password, paths, None).await
    }

    pub(crate) async fn connect_mobile(
        homeserver: &str, username: &str, password: &str, paths: crate::StoragePaths,
        keys: &crate::mobile_matrix::MatrixSecrets,
        identities: &crate::mobile_identity::Identities, restore: bool,
    ) -> Result<Self> {
        Self::connect_impl(homeserver, username, password, paths,
            Some(MobileConnect { keys, identities, restore })).await
    }

    async fn connect_impl(
        homeserver: &str, username: &str, password: &str, paths: crate::StoragePaths,
        mobile: Option<MobileConnect<'_>>,
    ) -> Result<Self> {
        let crate::StoragePaths { data_dir, downloads_dir } = paths;
        let homeserver = if mobile.is_some() {
            crate::mobile_matrix::mobile_homeserver(homeserver)?
        } else {
            url::Url::parse(homeserver).context("invalid Matrix homeserver URL")?
        };
        tokio::fs::create_dir_all(&data_dir).await?;
        set_private_directory_permissions(&data_dir)?;
        use crate::MobileLoginFailure as LoginFailure;
        let saved_mobile = if let Some(mobile) = &mobile {
            let saved = mobile.keys.read(&data_dir, homeserver.as_str()).context(LoginFailure::Session)?;
            if !mobile.restore && saved.is_some() {
                anyhow::bail!(LoginFailure::RestoreRequired);
            }
            if mobile.restore && saved.is_none() {
                anyhow::bail!(LoginFailure::NoSession);
            }
            anyhow::ensure!(mobile.restore || (!username.trim().is_empty() && !password.is_empty()),
                "Matrix credentials required");
            saved
        } else { None };
        let store_path = data_dir.join(if mobile.is_some() { "matrix-mobile-store" } else { "matrix-store" });
        let passphrase = mobile.as_ref().map(|m| m.keys.store_passphrase.as_str());
        let mut builder = Client::builder()
            .homeserver_url(homeserver.clone())
            .sqlite_store(&store_path, passphrase)
            // Inviting a user must not require this device to share historical
            // room keys. New room messages remain end-to-end encrypted.
            .with_enable_share_history_on_invite(false);
        if mobile.is_some() {
            builder = builder.request_config(matrix_sdk::config::RequestConfig::default()
                .timeout(std::time::Duration::from_secs(30)).retry_limit(2));
        }
        let built = builder.build().await;
        let client = if mobile.is_some() {
            built.context(LoginFailure::Client)?
        } else {
            built.context("could not create Matrix client")?
        };

        let session_path = data_dir.join("matrix-session.json");
        let saved_session = if mobile.is_some() { saved_mobile } else { read_saved_session(&session_path).await? };
        if let Some(session) = saved_session {
            client
                .matrix_auth()
                .restore_session(session, RoomLoadSettings::default())
                .await
                .context("could not restore the saved Matrix session")?;
        } else {
            let login = client
                .matrix_auth()
                .login_username(username, password)
                .initial_device_display_name(if mobile.is_some() { "TheMatrix mobile" } else { "TheMatrix desktop" })
                .send()
                .await;
            if let Err(error) = login {
                if mobile.is_some() {
                    let stage = if error.as_ruma_api_error().is_some() {
                        LoginFailure::Server
                    } else if matches!(error, matrix_sdk::Error::Http(_)) {
                        LoginFailure::Transport
                    } else {
                        LoginFailure::Client
                    };
                    return Err(anyhow::Error::new(error).context(stage));
                }
                return Err(anyhow::Error::new(error).context("Matrix login failed"));
            }
            let session: MatrixSession = client
                .matrix_auth()
                .session()
                .context("Matrix SDK did not return a session after login")?;
            if let Some(mobile) = &mobile {
                mobile.keys.save(&data_dir, homeserver.to_string(), session).await.context(LoginFailure::Session)?;
            } else {
                let serialized = serde_json::to_vec_pretty(&session)?;
                tokio::task::spawn_blocking(move || {
                    crate::atomic_file::create_private(&session_path, &serialized)
                }).await.context("join Matrix session persistence")?
                    .context("install new Matrix session without replacing existing credentials")?;
            }
        }

        // Restoring a MatrixSession is a local SDK operation, not proof that
        // its token is still valid. Check the account and perform initial sync
        // before mobile exposes rooms or authorizes a network worker.
        if mobile.is_some() {
            let who = client.whoami().await.context(LoginFailure::Sync)?;
            anyhow::ensure!(client.user_id().is_some_and(|id| id.as_str() == who.user_id.as_str()),
                "Matrix session account mismatch");
            client.sync_once(SyncSettings::default().timeout(std::time::Duration::ZERO))
                .await.context(LoginFailure::Sync)?;
        }

        let authorized_path = data_dir.join("authorized-users.json");
        let authorized = match tokio::fs::read(&authorized_path).await {
            Ok(bytes) => serde_json::from_slice::<Vec<String>>(&bytes)
                .unwrap_or_default()
                .into_iter()
                .map(|user| (user, true))
                .collect(),
            Err(_) => HashMap::new(),
        };
        let authorized_users = Arc::new(RwLock::new(authorized));
        let member_presence = Arc::new(RwLock::new(HashMap::<String, MemberPresence>::new()));
        let room_peer_tracker = Arc::new(RwLock::new(RoomPeerTracker::default()));
        let dht_announcement_targets = Arc::new(RwLock::new(None));
        let dht_subscription_generation = Arc::new(AtomicU64::new(0));
        let dht_announcement_handler_registered = Arc::new(AtomicBool::new(false));
        let dht_snapshot_room_id = Arc::new(RwLock::new(None));
        let tracker_update_lock = Arc::new(Mutex::new(()));
        let room_id = Arc::new(RwLock::new(None));
        let (room_updates, _) = broadcast::channel(256);
        let transfer_updates = transfer::TransferUpdateHub::new(256);

        let auto_download_path = data_dir.join("auto-download.json");
        let auto_download_enabled = tokio::fs::read_to_string(&auto_download_path)
            .await
            .map(|value| value.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let (pqc_identity, local_peer_id) = if let Some(mobile) = &mobile {
            (mobile.identities.1.clone(), mobile.identities.0.public().to_peer_id().to_string())
        } else {
            (Arc::new(PqcIdentity::load_or_create(&data_dir).await?), crate::dht::local_peer_id(&data_dir).await?)
        };
        let packet_receiver = PacketReceiver::new(
            downloads_dir.clone(),
            auto_download_enabled,
            transfer_updates.clone(),
        ).with_pqc_identity(pqc_identity, local_peer_id);
        packet_receiver.register(
            &client,
            authorized_users.clone(),
            room_id.clone(),
        );

        // The message handler drives both the room conversation and the file-share feed.
        // Chunk packets are deliberately hidden; only a manifest creates a file entry.
        let timeline_room = room_id.clone();
        let timeline_updates = room_updates.clone();
        client.add_event_handler(
            move |event: SyncRoomMessageEvent, room: matrix_sdk::room::Room| {
                let active_room = timeline_room.clone();
                let updates = timeline_updates.clone();
                async move {
                    let selected_room = active_room.read().ok().and_then(|id| id.clone());
                    if selected_room.as_deref() != Some(room.room_id()) {
                        return;
                    }

                    if let SyncRoomMessageEvent::Original(original) = event
                        && let Some(entry) = timeline_entry(
                            original.event_id.to_string(),
                            original.sender.to_string(),
                            original.content.body(),
                        )
                    {
                        let _ = updates.send(RoomUpdate::Timeline(entry));
                    }
                }
            },
        );

        // Membership events arrive through the normal Matrix sync loop. Joined members
        // are automatically placed on this installation's sender allow-list; invites
        // are displayed but are not trusted until the user actually joins.
        let membership_room = room_id.clone();
        let membership_updates = room_updates.clone();
        let membership_authorized = authorized_users.clone();
        let membership_presence = member_presence.clone();
        let membership_data_dir = data_dir.clone();
        let membership_tracker = room_peer_tracker.clone();
        let membership_dht_targets = dht_announcement_targets.clone();
        let membership_update_lock = tracker_update_lock.clone();
        client.add_event_handler(
            move |event: SyncRoomMemberEvent, room: matrix_sdk::room::Room| {
                // Apply the state transition for this exact member. Re-fetching
                // the entire active-member list for every member event can expose
                // a transient/incomplete roster while a sync batch is being
                // applied, which must not revoke unrelated peers.
                let membership_user_id = event.state_key().to_string();
                let membership_is_joined = event.membership() == &MembershipState::Join;
                let active_room = membership_room.clone();
                let updates = membership_updates.clone();
                let allowed = membership_authorized.clone();
                let presences = membership_presence.clone();
                let directory = membership_data_dir.clone();
                let tracker = membership_tracker.clone();
                let dht_targets = membership_dht_targets.clone();
                let update_lock = membership_update_lock.clone();
                async move {
                    let _guard = update_lock.lock().await;
                    let selected_room = active_room.read().ok().and_then(|id| id.clone());
                    if selected_room.as_deref() != Some(room.room_id()) {
                        return;
                    }

                    let room_id = room.room_id().to_owned();
                    let withdrawals = reconcile_room_peer_membership_event(
                        &tracker,
                        room_id.as_str(),
                        &membership_user_id,
                        membership_is_joined,
                    );
                    if !withdrawals.is_empty() {
                        let withdrawn_peer_ids: Vec<&str> = withdrawals
                            .iter()
                            .map(|announcement| announcement.peer_id.as_str())
                            .collect();
                        info!(
                            %room_id,
                            affected_user = %membership_user_id,
                            membership = if membership_is_joined { "join" } else { "not_joined" },
                            ?withdrawn_peer_ids,
                            "Matrix membership event withdrew peer routes"
                        );
                    }
                    publish_membership_withdrawals(
                        &dht_targets,
                        room_id.as_str(),
                        withdrawals.clone(),
                    ).await;
                    publish_room_peer_withdrawals(&updates, &withdrawals);
                    publish_room_inventory_refresh(&dht_targets, room_id.as_str()).await;

                    match collect_room_members(&room, &allowed, &presences, &directory).await {
                        Ok(members) => {
                            let _ = updates.send(RoomUpdate::Members(members));
                        }
                        Err(error) => warn!(%error, %room_id, "could not refresh Matrix room members"),
                    }
                }
            },
        );

        // Presence is global rather than a membership state. Keep it separate from
        // room membership, and label unavailable data as unknown rather than offline.
        let presence_updates = room_updates.clone();
        let presence_cache = member_presence.clone();
        let presence_tracker = room_peer_tracker.clone();
        client.add_event_handler(move |event: PresenceEvent| {
            let updates = presence_updates.clone();
            let cache = presence_cache.clone();
            let tracker = presence_tracker.clone();
            async move {
                let user_id = event.sender.to_string();
                // Presence is a global Matrix stream. Cache only users in the
                // selected room; unrelated users must not accumulate forever.
                let is_current_room_member = tracker.read()
                    .map(|state| state.joined_users.contains(&user_id))
                    .unwrap_or(false);
                if !is_current_room_member {
                    return;
                }
                let presence = MemberPresence::from_matrix_state(event.content.presence.as_str());
                if let Ok(mut stored) = cache.write() {
                    stored.insert(user_id.clone(), presence);
                }
                let _ = updates.send(RoomUpdate::MemberPresence { user_id, presence });
            }
        });

        // Invited rooms deliver stripped membership events, not SyncRoomMemberEvent.
        // Register this before starting sync so pending invitations are handled on the
        // first sync as well as invitations that arrive while the app is running.
        let invite_active_room = room_id.clone();
        let invite_updates = room_updates.clone();
        // Mobile room selection is explicit; never race user selection with auto-join.
        let auto_join_invites = mobile.is_none() && crate::config::current().matrix.auto_join_invites;
        let joining_invites = Arc::new(RwLock::new(HashSet::<String>::new()));
        let invite_joining_invites = joining_invites.clone();
        client.add_event_handler(
            move |event: StrippedRoomMemberEvent, client: Client, room: matrix_sdk::room::Room| {
                let active_room = invite_active_room.clone();
                let updates = invite_updates.clone();
                let joining_invites = invite_joining_invites.clone();
                let auto_join = auto_join_invites;
                async move {
                    let Some(own_user_id) = client.user_id() else {
                        return;
                    };
                    if event.state_key != own_user_id
                        || event.content.membership != MembershipState::Invite
                    {
                        return;
                    }
                    if !auto_join {
                        info!(room_id = %room.room_id(), "Matrix invitation left pending because matrix.auto_join_invites is disabled");
                        return;
                    }

                    let room_id = room.room_id().to_owned();
                    let room_key = room_id.to_string();
                    let should_join = joining_invites
                        .write()
                        .map(|mut pending| pending.insert(room_key.clone()))
                        .unwrap_or(false);
                    if !should_join {
                        return;
                    }
                    tokio::spawn(async move {
                        let mut retry_delay = std::time::Duration::from_secs(2);
                        const MAX_JOIN_ATTEMPTS: u8 = 8;
                        let mut joined = false;
                        for attempt in 1..=MAX_JOIN_ATTEMPTS {
                            match room.join().await {
                                Ok(()) => {
                                    // Wait until the server echoes the join with the room's
                                    // full state so the chat snapshot sees an initialized room.
                                    room.sync_up().await;
                                    // The app presents one active room at a time. Switch
                                    // to the newly accepted room so the invite is immediately
                                    // usable in the chat window; previous room memberships stay joined.
                                    let selected = match active_room.write() {
                                        Ok(mut current) => {
                                            *current = Some(room_id.clone());
                                            true
                                        }
                                        Err(_) => false,
                                    };
                                    let _ = updates.send(RoomUpdate::InvitationJoined {
                                        room_id: room_id.to_string(),
                                        selected,
                                    });
                                    info!(%room_id, "automatically accepted Matrix room invitation");
                                    joined = true;
                                    break;
                                }
                                Err(error) if attempt == MAX_JOIN_ATTEMPTS => {
                                    error!(%error, %room_id, "could not auto-join Matrix invitation after retries");
                                    let _ = updates.send(RoomUpdate::InvitationJoinFailed {
                                        room_id: room_id.to_string(),
                                        error: format!("{error:#}"),
                                    });
                                }
                                Err(error) => {
                                    warn!(%error, %room_id, attempt, "Matrix invite join failed; retrying");
                                    tokio::time::sleep(retry_delay).await;
                                    retry_delay = std::time::Duration::from_secs(
                                        (retry_delay.as_secs() * 2).min(60),
                                    );
                                }
                            }
                        }
                        if let Ok(mut pending) = joining_invites.write() {
                            pending.remove(&room_key);
                        }
                        if !joined {
                            warn!(%room_id, "Matrix invitation remains pending after automatic-join retries");
                        }
                    });
                }
            },
        );

        // Subscribe before starting sync so no room-key notification is lost.
        // The SDK can decrypt a timeline event after the original sync callback
        // has already run; it updates the event cache, but does not replay normal
        // SyncRoomMessageEvent handlers for that recovered event.
        let mut room_keys_stream = client.encryption().room_keys_received_stream().await;
        let (room_keys_shutdown, room_keys_shutdown_rx) = watch::channel(false);
        let (room_keys_stopped_tx, room_keys_stopped_rx) = oneshot::channel();
        let room_keys_stopped = Arc::new(Mutex::new(Some(room_keys_stopped_rx)));

        // Use the SDK's callback-based sync loop so shutdown can stop only after
        // the current response has been fully processed. Aborting `Client::sync`
        // mid-response can interrupt crypto-store writes while the room is being left.
        let (sync_shutdown, sync_shutdown_rx) = watch::channel(false);
        let sync_client = client.clone();
        let (sync_finished_tx, sync_finished) = watch::channel(false);
        let sync_task = tokio::spawn(async move {
            let result = sync_client
                .sync_with_callback(SyncSettings::default(), move |_| {
                    let should_stop = *sync_shutdown_rx.borrow();
                    async move {
                        if should_stop {
                            LoopCtrl::Break
                        } else {
                            LoopCtrl::Continue
                        }
                    }
                })
                .await;
            match result {
                Ok(()) => info!("Matrix sync loop stopped cleanly"),
                Err(sync_error) => error!(error = %sync_error, "Matrix sync loop stopped"),
            }
            sync_finished_tx.send_replace(true);
        });
        let sync_task = Arc::new(Mutex::new(Some(sync_task)));

        info!(user = ?client.user_id(), "Matrix session is connected");
        let controller = Self {
            client,
            sync_shutdown,
            sync_task,
            sync_finished,
            room_keys_shutdown,
            room_keys_stopped,
            room_id,
            authorized_users,
            member_presence,
            room_updates,
            transfer_updates,
            packet_receiver,
            room_peer_tracker,
            dht_announcement_targets,
            dht_subscription_generation,
            dht_announcement_handler_registered,
            dht_snapshot_room_id,
            tracker_update_lock,
            replay_lock: Arc::new(Mutex::new(())),
            data_dir,
            downloads_dir,
        };

        if let Some(mut room_keys) = room_keys_stream.take() {
            let key_controller = controller.clone();
            tokio::spawn(async move {
                let mut shutdown = room_keys_shutdown_rx;
                loop {
                    let update = tokio::select! {
                        biased;
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() {
                                break;
                            }
                            continue;
                        }
                        update = room_keys.next() => update,
                    };
                    let Some(update) = update else {
                        break;
                    };

                    let selected_room = key_controller.active_room_id();
                    let (should_replay, received_key_count) = match update {
                        Ok(keys) => {
                            let matching = keys.iter().filter(|key| {
                                selected_room.as_deref() == Some(key.room_id.as_str())
                            }).count();
                            (matching > 0, matching)
                        }
                        Err(error) => {
                            warn!(%error, "Matrix room-key notification stream lagged; reconciling current room history");
                            (true, 0)
                        }
                    };
                    if !should_replay {
                        continue;
                    }
                    let Some(room_id) = selected_room else {
                        continue;
                    };

                    // Let the SDK persist the received key and finish its own
                    // event-cache redecryption before fetching room history again.
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    if key_controller.active_room_id().as_deref() != Some(room_id.as_str()) {
                        continue;
                    }
                    let targets_available = key_controller.dht_announcement_targets
                        .read()
                        .map(|targets| targets.is_some())
                        .unwrap_or(false);
                    if !targets_available {
                        // DHT startup performs its own authoritative room replay
                        // after installing the bridge.
                        continue;
                    }

                    info!(
                        %room_id,
                        received_key_count,
                        "Matrix room key arrived; replaying peer announcements to recover delayed decryption"
                    );
                    if let Err(error) = key_controller.replay_dht_announcements().await {
                        warn!(%error, %room_id, "could not replay Matrix peer announcements after receiving a room key");
                    }
                }
                let _ = room_keys_stopped_tx.send(());
            });
        } else {
            let _ = room_keys_stopped_tx.send(());
            warn!("Matrix room-key notifications are unavailable; delayed peer-announcement recovery is disabled");
        }

        Ok(controller)
    }

    pub(crate) fn known_rooms(&self) -> Vec<(String, bool)> {
        self.client.joined_rooms().into_iter().map(|r| (r.room_id().to_string(), false))
            .chain(self.client.invited_rooms().into_iter().map(|r| (r.room_id().to_string(), true)))
            .collect()
    }

    pub(crate) async fn sync_stopped(&self) {
        let mut finished = self.sync_finished.clone();
        let _ = finished.wait_for(|value| *value).await;
    }

    pub(crate) async fn authorize_selected_room(&self) -> Result<()> {
        let id = self.current_room_id()?;
        let room = self.client.get_room(&id).context("selected room is unavailable")?;
        anyhow::ensure!(room.state() == matrix_sdk::RoomState::Joined,
            "current Matrix membership is not joined");
        anyhow::ensure!(room.latest_encryption_state().await?.is_encrypted(),
            "room encryption is not confirmed");
        self.ensure_all_members_authorized(&id).await
    }

    pub fn user_id(&self) -> String {
        self.client
            .user_id()
            .map(ToString::to_string)
            .unwrap_or_else(|| "unknown Matrix user".to_owned())
    }

    pub fn subscribe_room_updates(&self) -> broadcast::Receiver<RoomUpdate> {
        self.room_updates.subscribe()
    }

    pub fn subscribe_transfer_updates(
        &self,
    ) -> broadcast::Receiver<transfer::TransferProgress> {
        self.transfer_updates.subscribe()
    }

    pub fn transfer_status_snapshot(&self) -> Vec<(std::time::Instant, transfer::TransferProgress)> {
        self.transfer_updates.snapshot()
    }

    pub fn active_room_id(&self) -> Option<String> {
        self.room_id
            .read()
            .ok()
            .and_then(|room_id| room_id.as_ref().map(ToString::to_string))
    }

    pub fn auto_download_enabled(&self) -> bool {
        self.packet_receiver.auto_download_enabled()
    }

    pub async fn set_auto_download(&self, enabled: bool) -> Result<()> {
        let path = self.data_dir.join("auto-download.json");
        tokio::fs::write(&path, if enabled { "true" } else { "false" }).await?;
        set_private_file_permissions(&path)?;
        self.packet_receiver.set_auto_download(enabled).await;
        Ok(())
    }

    pub async fn create_encrypted_room(&self) -> Result<String> {
        let room = self
            .client
            .create_room(CreateRoomRequest::new())
            .await
            .context("could not create a private Matrix room")?;
        room.enable_encryption()
            .await
            .context("room was created but encryption could not be enabled")?;
        let room_id = room.room_id().to_owned();
        *self.room_id.write().map_err(|_| anyhow::anyhow!("room state lock poisoned"))? =
            Some(room_id.clone());
        Ok(room_id.to_string())
    }

    // Authentication can resume an existing membership, never accept an
    // invitation or send a join based on a pre-shutdown room snapshot.
    pub(crate) async fn restore_joined_room(&self, hint: &str) -> Result<()> {
        use matrix_sdk::ruma::api::client::membership::joined_members;
        anyhow::ensure!(hint.len() == 64, "invalid saved room hint");
        let user = self.client.user_id().context("missing Matrix user")?;
        let room = self.client.joined_rooms().into_iter()
            .find(|room| matches_room_hint(user.as_str(), room.room_id(), hint))
            .context("saved room is no longer joined")?;
        let id = room.room_id().to_owned();
        let live = self.client.send(joined_members::v3::Request::new(id.clone())).await?;
        anyhow::ensure!(live.joined.contains_key(user) && room.latest_encryption_state().await?.is_encrypted()
            && room.state() == matrix_sdk::RoomState::Joined, "saved room membership or encryption changed");
        *self.room_id.write().map_err(|_| anyhow::anyhow!("room state lock poisoned"))? = Some(id);
        Ok(())
    }

    pub async fn join_encrypted_room(&self, room_id: &str) -> Result<()> {
        let parsed = matrix_sdk::ruma::RoomOrAliasId::parse(room_id.trim())
            .context("invalid Matrix room ID or alias")?;
        let room = self.client.join_room_by_id_or_alias(&parsed, &[]).await
            .context("could not join the Matrix room")?;
        room.enable_encryption()
            .await
            .context("could not enable end-to-end encryption for this room")?;
        *self.room_id.write().map_err(|_| anyhow::anyhow!("room state lock poisoned"))? =
            Some(room.room_id().to_owned());
        Ok(())
    }

    pub async fn room_snapshot(&self) -> Result<RoomSnapshot> {
        let (members, offers) = self.replay_dht_announcements().await?;
        let timeline = self.recent_messages().await?;
        Ok(RoomSnapshot { members, timeline, offers })
    }

    /// Read current joined Matrix members without replaying historical P2P
    /// announcements. Roster checks remain available when an old event cannot
    /// be replayed or decrypted.
    pub(crate) async fn room_members_snapshot(&self) -> Result<Vec<RoomMemberInfo>> {
        use matrix_sdk::ruma::api::client::membership::joined_members;

        let room_id = self.current_room_id()?;
        let response = self.client.send(joined_members::v3::Request::new(room_id.clone()))
            .await.context("could not fetch joined Matrix room members")?;
        let current_users: HashSet<String> = response.joined.keys().map(ToString::to_string).collect();
        let (authorized, serialized) = {
            let mut users = self.authorized_users.write()
                .map_err(|_| anyhow::anyhow!("authorized-user lock poisoned"))?;
            let mut changed = false;
            for user in &current_users {
                if users.get(user).copied() != Some(true) {
                    users.insert(user.clone(), true);
                    changed = true;
                }
            }
            let serialized = if changed {
                let mut ids: Vec<String> = users.iter()
                    .filter(|(_, approved)| **approved)
                    .map(|(id, _)| id.clone())
                    .collect();
                ids.sort();
                Some(serde_json::to_vec_pretty(&ids)?)
            } else { None };
            (users.clone(), serialized)
        };
        if let Some(serialized) = serialized {
            let path = self.data_dir.join("authorized-users.json");
            tokio::fs::write(&path, serialized).await?;
            set_private_file_permissions(&path)?;
        }
        if let Ok(mut presence) = self.member_presence.write() {
            presence.retain(|user_id, _| current_users.contains(user_id));
        }
        let presence = self.member_presence.read()
            .map_err(|_| anyhow::anyhow!("member-presence lock poisoned"))?;
        let mut members = response.joined.into_iter().map(|(user_id, member)| {
            let id = user_id.to_string();
            RoomMemberInfo {
                user_id: id.clone(),
                display_name: member.display_name.unwrap_or_default(),
                membership: "joined".into(),
                trusted: authorized.get(&id).copied().unwrap_or(false),
                presence: presence.get(&id).copied().unwrap_or_default(),
            }
        }).collect::<Vec<_>>();
        members.sort_by(|a, b| a.user_id.cmp(&b.user_id));
        Ok(members)
    }

    // A foreground chat refresh must not replay membership, file offers or
    // fallback requests. Full reconciliation remains an explicit snapshot.
    pub(crate) async fn recent_messages(&self) -> Result<Vec<RoomTimelineEntry>> {
        let room_id = self.current_room_id()?;
        let room = self.client.get_room(&room_id).context("selected room is not available")?;

        // Matrix returns a backwards-paginated chunk newest-first. Reverse it for
        // normal top-to-bottom conversation order in the desktop window.
        let mut options = MessagesOptions::backward();
        options.limit = 50u32.into();
        let mut messages = room
            .messages(options)
            .await
            .context("could not load recent Matrix room history")?;
        messages.chunk.reverse();

        let mut timeline = Vec::new();
        for event in messages.chunk {
            let Ok(SyncRoomMessageEvent::Original(original)) =
                event.raw().deserialize_as_unchecked::<SyncRoomMessageEvent>()
            else {
                continue;
            };
            if let Some(entry) = timeline_entry(
                original.event_id.to_string(),
                original.sender.to_string(),
                original.content.body(),
            ) {
                timeline.push(entry);
            }
        }

        Ok(timeline)
    }

    /// Return every active Matrix room account (joined and pending-invite) in the
    /// selected room. Matrix user IDs are stable across rooms; display names and
    /// libp2p peer IDs are deliberately not part of the portable roster.
    pub async fn export_room_participants(&self) -> Result<(String, Vec<String>)> {
        let room_id = self.current_room_id()?;
        let room = self.client.get_room(&room_id)
            .context("selected room is not available")?;
        let members = self.refresh_room_members(&room).await?;
        let mut user_ids = members.into_iter()
            .map(|member| member.user_id)
            .collect::<Vec<_>>();
        user_ids.sort();
        user_ids.dedup();
        Ok((room_id.to_string(), user_ids))
    }

    pub async fn send_chat_message(&self, body: &str) -> Result<()> {
        let body = body.trim();
        if body.is_empty() {
            bail!("message cannot be empty");
        }
        let room_id = self.current_room_id()?;
        let room = self.client.get_room(&room_id).context("selected room is not available")?;
        room.enable_encryption().await.context("could not enable room encryption")?;
        room.send(RoomMessageEventContent::text_plain(body.to_owned()))
            .await
            .context("could not send Matrix room message")?;
        Ok(())
    }

    pub async fn authorize_user(&self, user_id: &str) -> Result<()> {
        let parsed = UserId::parse(user_id).context("invalid Matrix user ID")?;
        let user = parsed.to_string();
        let serialized = {
            let mut users = self.authorized_users.write()
                .map_err(|_| anyhow::anyhow!("authorized-user lock poisoned"))?;
            users.insert(user, true);
            serde_json::to_vec_pretty(&users.keys().collect::<Vec<_>>())?
        };
        let path = self.data_dir.join("authorized-users.json");
        tokio::fs::write(&path, serialized).await?;
        set_private_file_permissions(&path)?;
        Ok(())
    }

    pub async fn authorize_and_invite(&self, user_id: &str) -> Result<InviteStatus> {
        let parsed = UserId::parse(user_id).context("invalid Matrix user ID")?;
        let normalized_user_id = parsed.to_string();
        if self.client.user_id() == Some(parsed.as_ref()) {
            bail!("cannot invite the currently signed-in Matrix account");
        }

        let room_id = self.current_room_id()?;
        let room = self.client.get_room(&room_id).context("selected room is not available")?;
        let active_members = room
            .members(RoomMemberships::ACTIVE)
            .await
            .context("could not check current room membership before inviting")?;

        // Do not issue a second invite when the target is already in the room or
        // has a pending invitation. This also gives the UI an accurate outcome.
        let status = match active_members.iter().find(|member| member.user_id() == &*parsed) {
            Some(member) if member.membership() == &MembershipState::Join => {
                InviteStatus::AlreadyJoined
            }
            Some(member) if member.membership() == &MembershipState::Invite => {
                InviteStatus::AlreadyInvited
            }
            _ => {
                room.invite_user_by_id(&parsed)
                    .await
                    .with_context(|| format!("could not invite {normalized_user_id} to Matrix room {room_id}"))?;
                InviteStatus::Invited
            }
        };

        let state_description = match status {
            InviteStatus::Invited => "the invitation was sent",
            InviteStatus::AlreadyInvited => "the account already has a pending invitation",
            InviteStatus::AlreadyJoined => "the account is already a joined room member",
        };
        self.authorize_user(&normalized_user_id)
            .await
            .with_context(|| format!("{state_description}, but local sender authorization could not be saved"))?;

        Ok(status)
    }

    /// Restore a portable participant roster into the selected room. Failures are
    /// collected per account so one stale or unreachable user does not abort the
    /// remaining invitations.
    pub async fn invite_users(&self, user_ids: &[String]) -> Result<InviteBatchResult> {
        self.current_room_id()?;
        let mut summary = InviteBatchResult::default();
        for user_id in user_ids {
            match self.authorize_and_invite(user_id).await {
                Ok(InviteStatus::Invited) => summary.invited += 1,
                Ok(InviteStatus::AlreadyInvited) => summary.already_invited += 1,
                Ok(InviteStatus::AlreadyJoined) => summary.already_joined += 1,
                Err(error) => summary.failed.push((user_id.clone(), format!("{error:#}"))),
            }
        }
        Ok(summary)
    }

    fn pqc_recipients_for_room(
        &self,
        room_id: &RoomId,
        local_peer_id: &str,
    ) -> Result<Vec<(String, PqcPublicBundle)>> {
        let tracker = self.room_peer_tracker.read()
            .map_err(|_| anyhow::anyhow!("room peer tracker lock poisoned"))?;
        if tracker.room_id.as_deref() != Some(room_id.as_str()) {
            bail!("PQC recipient discovery is not synchronized with the selected Matrix room");
        }
        let own_user_id = self.client.user_id().map(ToString::to_string);
        select_pqc_recipients(
            &tracker.joined_users,
            own_user_id.as_deref(),
            &tracker.peer_ids_by_user,
            &tracker.pqc_public_keys_by_peer,
            local_peer_id,
        )
    }

    pub async fn share_file(&self, file_path: &Path, dht: Option<&DhtHandle>) -> Result<String> {
        let room_id = self.current_room_id()?;
        self.ensure_all_members_authorized(&room_id).await?;
        if let Some(dht) = dht.filter(|handle| handle.is_connected_to_network()) {
            self.ensure_dht_room_snapshot(dht).await?;
            let recipients = self.pqc_recipients_for_room(&room_id, dht.local_peer_id())?;
            transfer::send_file_p2p(
                &self.client,
                &room_id,
                file_path,
                &self.data_dir,
                dht,
                &recipients,
                &self.transfer_updates,
            ).await
        } else {
            transfer::send_file(&self.client, &room_id, file_path, &self.transfer_updates).await
        }
    }

    /// Share a completed torrent payload through the room-authorized, hybrid-PQC
    /// P2P protocol. This path never falls back to Matrix media upload.
    pub async fn share_file_p2p(&self, file_path: &Path, dht: &DhtHandle) -> Result<String> {
        let room_id = self.current_room_id()?;
        self.ensure_all_members_authorized(&room_id).await?;
        let recipients = self.pqc_recipients_for_room(&room_id, dht.local_peer_id())?;
        transfer::send_file_p2p(
            &self.client,
            &room_id,
            file_path,
            &self.data_dir,
            dht,
            &recipients,
            &self.transfer_updates,
        ).await
    }

    pub(crate) fn downloads_dir(&self) -> PathBuf {
        self.downloads_dir.clone()
    }

    pub(crate) fn data_dir(&self) -> PathBuf {
        self.data_dir.clone()
    }

    /// Wait until this exact P2P worker has applied the current Matrix room's
    /// authoritative peer snapshot. Registering the Matrix bridge schedules an
    /// asynchronous history replay; without this barrier, the worker handle can
    /// be returned while its active room is still unset.
    pub(crate) async fn ensure_dht_room_snapshot(&self, dht: &DhtHandle) -> Result<()> {
        let room_id = self.current_room_id()?;
        let bridge_attached = self.dht_announcement_targets
            .read()
            .map_err(|_| anyhow::anyhow!("DHT announcement target lock poisoned"))?
            .is_some();
        if !bridge_attached {
            anyhow::bail!("the Matrix room authorization bridge is not attached to the P2P worker");
        }
        let snapshot_applied = self.dht_snapshot_room_id
            .read()
            .map_err(|_| anyhow::anyhow!("DHT applied-room lock poisoned"))?
            .as_deref() == Some(room_id.as_str());
        if !snapshot_applied || dht.active_room_id().as_deref() != Some(room_id.as_str()) {
            // Checking only active_room_id is insufficient after offline-to-online
            // attachment: that worker may expose the cached room ID before Matrix
            // has reconciled current membership. Require the Matrix-side snapshot
            // acknowledgement as well as the DHT worker's room selection.
            self.replay_dht_announcements().await
                .context("apply the selected Matrix room authorization to the P2P worker")?;
        }
        let snapshot_applied = self.dht_snapshot_room_id
            .read()
            .map_err(|_| anyhow::anyhow!("DHT applied-room lock poisoned"))?
            .as_deref() == Some(room_id.as_str());
        if !snapshot_applied || dht.active_room_id().as_deref() != Some(room_id.as_str()) {
            anyhow::bail!(
                "the P2P worker did not acknowledge the current Matrix room snapshot for {room_id}"
            );
        }
        Ok(())
    }

    pub async fn start_dht(
        &self,
        listen_port: u16,
        relay_server_enabled: bool,
    ) -> Result<DhtHandle> {
        let room_id = self.current_room_id()?;
        self.ensure_all_members_authorized(&room_id).await?;
        let handle = dht::start(listen_port, self.clone(), relay_server_enabled).await?;
        if let Err(error) = self.ensure_dht_room_snapshot(&handle).await {
            if let Err(shutdown_error) = handle.shutdown().await {
                warn!(%shutdown_error, "could not stop P2P worker after initial room authorization failed");
            }
            return Err(error).context("initialize the P2P worker with the selected Matrix room");
        }
        Ok(handle)
    }

    /// Attach an authenticated room session to a previously offline P2P worker.
    pub async fn attach_dht(&self, handle: &DhtHandle) -> Result<()> {
        let room_id = self.current_room_id()?;
        self.ensure_all_members_authorized(&room_id).await?;
        handle.attach_matrix(self.clone()).await?;
        if let Err(error) = self.ensure_dht_room_snapshot(handle).await {
            if let Err(detach_error) = handle.detach_matrix().await {
                warn!(%detach_error, "could not restore offline P2P mode after room authorization failed");
            }
            return Err(error).context("attach the selected Matrix room to the P2P worker");
        }
        Ok(())
    }

    pub async fn send_dht_announcement(&self, message: &str) -> Result<()> {
        let room_id = self.current_room_id()?;
        self.send_dht_announcement_in_room(&room_id, message).await
    }

    async fn send_dht_announcement_in_room(
        &self,
        room_id: &OwnedRoomId,
        message: &str,
    ) -> Result<()> {
        // This is an internal control-plane send from the DHT worker. Do not
        // refresh room membership here: membership reconciliation can wait for
        // an acknowledgement from that same worker, creating a worker/lock
        // cycle that stalls chat sends and prevents shutdown from leaving the room.
        let room = self.client.get_room(room_id).context("target Matrix room is not available")?;
        room.enable_encryption().await?;
        room.send(RoomMessageEventContent::text_plain(message.to_owned()))
            .await
            .context("could not publish the DHT control message to its originating encrypted Matrix room")?;
        Ok(())
    }

    pub async fn request_matrix_fallback(
        &self,
        transfer_id: &str,
        origin_room_id: &str,
    ) -> Result<()> {
        if uuid::Uuid::parse_str(transfer_id).is_err() {
            bail!("invalid transfer ID in Matrix fallback request");
        }
        let room_id = origin_room_id.parse::<OwnedRoomId>()
            .context("Matrix fallback request has no valid origin room ID")?;
        let body = format!("{P2P_FALLBACK_REQUEST_PREFIX}{transfer_id}");
        self.send_dht_announcement_in_room(&room_id, &body).await
    }

    pub async fn acknowledge_matrix_fallback(
        &self,
        transfer_id: &str,
        origin_room_id: &str,
    ) -> Result<()> {
        if uuid::Uuid::parse_str(transfer_id).is_err() {
            bail!("invalid transfer ID in Matrix fallback completion acknowledgement");
        }
        let room_id = origin_room_id.parse::<OwnedRoomId>()
            .context("Matrix fallback acknowledgement has no valid origin room ID")?;
        let body = format!("{P2P_FALLBACK_COMPLETE_PREFIX}{transfer_id}");
        self.send_dht_announcement_in_room(&room_id, &body).await
    }

    pub async fn send_p2p_matrix_fallback(
        &self,
        offer: &transfer::FileOffer,
        encrypted_snapshot: &Path,
        origin_room_id: &str,
    ) -> Result<()> {
        if offer.total_bytes > transfer::MATRIX_MAX_FILE_SIZE as u64 {
            bail!("Matrix fallback is limited to 512 MiB; this P2P transfer is too large");
        }
        let room_id = origin_room_id.parse::<OwnedRoomId>()
            .context("Matrix fallback send has no valid origin room ID")?;
        self.ensure_room_members_authorized_without_switching_tracker(&room_id).await?;
        let room = self.client.get_room(&room_id).context("originating fallback room is not available")?;
        if offer.protocol_version == 4 {
            return transfer::send_p2p_v4_matrix_fallback(
                &room,
                offer,
                encrypted_snapshot,
                &self.transfer_updates,
            ).await;
        }
        let plaintext = transfer::materialize_p2p_snapshot(
            &self.data_dir,
            offer,
            encrypted_snapshot,
        ).await?;
        let result = transfer::send_file_with_transfer_id(
            &self.client,
            &room_id,
            &plaintext,
            offer.transfer_id.clone(),
            &self.transfer_updates,
        ).await;
        transfer::remove_materialized_fallback(&plaintext).await;
        result.map(|_| ())
    }

    async fn stop_sync_loop(&self) -> Result<()> {
        // `Client::sync` never returns normally. The callback-based loop
        // observes this flag after the current sync response has been completely
        // processed, avoiding cancellation in the middle of a crypto-store write.
        self.sync_shutdown.send_replace(true);
        let task = self.sync_task.lock().await.take();
        if let Some(task) = task {
            tokio::time::timeout(std::time::Duration::from_secs(65), task)
                .await
                .context("timed out waiting for the Matrix sync loop to stop")?
                .context("Matrix sync loop task panicked")?;
        }
        Ok(())
    }

    async fn stop_room_key_worker(&self) -> Result<()> {
        self.room_keys_shutdown.send_replace(true);
        let stopped = self.room_keys_stopped.lock().await.take();
        if let Some(stopped) = stopped {
            tokio::time::timeout(std::time::Duration::from_secs(15), stopped)
                .await
                .context("timed out waiting for the Matrix room-key worker to stop")?
                .context("Matrix room-key worker stopped without acknowledging shutdown")?;
        }
        Ok(())
    }

    /// Stop Matrix synchronization without leaving the encrypted room. Offline P2P
    /// keeps the room's previously verified peer directory; membership is reconciled
    /// the next time this account reconnects to Matrix.
    pub async fn pause_for_offline(&self) -> Result<()> {
        self.clear_dht_announcement_targets();
        let mut errors = Vec::new();
        if let Err(error) = self.stop_sync_loop().await {
            errors.push(format!("Matrix sync shutdown: {error:#}"));
        }
        if let Err(error) = self.stop_room_key_worker().await {
            errors.push(format!("Matrix room-key worker shutdown: {error:#}"));
        }
        match tokio::time::timeout(std::time::Duration::from_secs(8), self.client.pause()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => errors.push(format!("Matrix store pause: {error}")),
            Err(_) => errors.push("timed out pausing the Matrix client stores".to_owned()),
        }
        if errors.is_empty() {
            info!("Matrix stores paused");
            Ok(())
        } else {
            Err(anyhow::anyhow!(errors.join("; ")))
        }
    }

    pub async fn leave_room_with_notice(&self) -> Result<()> {
        let room_id = self.room_id
            .read()
            .map_err(|_| anyhow::anyhow!("room state lock poisoned"))?
            .clone();

        let (room, room_lookup_error) = match room_id.as_ref() {
            Some(room_id) => match self.client.get_room(room_id) {
                Some(room) => (Some(room), None),
                None => (
                    None,
                    Some(anyhow::anyhow!(
                        "selected Matrix room is not available during shutdown"
                    )),
                ),
            },
            None => (None, None),
        };

        // Stop syncing at a response boundary before the leave request mutates
        // membership and crypto state in the same SQLite store.
        let sync_stop_error = self.stop_sync_loop().await.err();
        let room_key_stop_error = self.stop_room_key_worker().await.err();

        let send_error = if let Some(room) = room.as_ref() {
            let notice = format!(
                "{} is shutting down and leaving this Matrix room.",
                self.user_id()
            );

            // Always attempt membership leave even if sending the courtesy notice fails.
            // A courtesy message must never prevent the actual membership leave.
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                room.enable_encryption()
                    .await
                    .context("could not enable room encryption for the shutdown notice")?;
                room.send(RoomMessageEventContent::text_plain(notice))
                    .await
                    .context("could not send the Matrix room shutdown notice")?;
                Ok::<(), anyhow::Error>(())
            })
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out sending the Matrix room shutdown notice")))
            .err()
        } else {
            None
        };

        let leave_error = if let Some(room) = room {
            match tokio::time::timeout(
                std::time::Duration::from_secs(8),
                room.leave(),
            ).await {
                Ok(result) => result.context("could not leave the selected Matrix room").err(),
                Err(_) => Some(anyhow::anyhow!("timed out leaving the selected Matrix room")),
            }
        } else {
            None
        };

        if let Ok(mut active_room) = self.room_id.write() {
            *active_room = None;
        }

        // Wait for outstanding SDK store operations and release SQLite resources
        // before the application runtime tears down background tasks.
        let pause_error = match tokio::time::timeout(
            std::time::Duration::from_secs(8),
            self.client.pause(),
        ).await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(anyhow::anyhow!(
                "could not pause the Matrix client stores: {error}"
            )),
            Err(_) => Some(anyhow::anyhow!(
                "timed out pausing the Matrix client stores"
            )),
        };

        let errors = [
            sync_stop_error.map(|error| format!("Matrix sync shutdown: {error:#}")),
            room_key_stop_error.map(|error| format!("Matrix room-key worker shutdown: {error:#}")),
            room_lookup_error.map(|error| format!("room lookup: {error:#}")),
            send_error.map(|error| format!("shutdown notice: {error:#}")),
            leave_error.map(|error| format!("room leave: {error:#}")),
            pause_error.map(|error| format!("Matrix store shutdown: {error:#}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();

        if errors.is_empty() {
            Ok(())
        } else {
            Err(anyhow::anyhow!(errors.join("; ")))
        }
    }

    /// Invalidate callbacks and queued bridge targets after the DHT worker stops.
    /// Matrix sync is independent and must not continue publishing to a stale worker.
    pub(crate) fn clear_dht_announcement_targets(&self) {
        if let Ok(mut targets) = self.dht_announcement_targets.write() {
            *targets = None;
        }
        // Clear the target before advancing the generation so a callback that
        // races shutdown cannot observe a new generation with an old sender.
        self.dht_subscription_generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut applied_room) = self.dht_snapshot_room_id.write() {
            *applied_room = None;
        }
    }

    pub fn subscribe_dht_announcements(
        &self,
        peers: mpsc::Sender<discovery::RoomPeerUpdate>,
        offers: mpsc::Sender<RoomFileOffer>,
        fallback_requests: mpsc::Sender<(String, String, String)>,
        fallback_completions: mpsc::Sender<(String, String, String)>,
    ) {
        let targets = DhtAnnouncementTargets {
            peers,
            offers,
            fallback_requests,
            fallback_completions,
        };
        if let Ok(mut stored) = self.dht_announcement_targets.write() {
            *stored = None;
        }
        // Invalidate any callback that already cloned the old targets before
        // publishing the replacement worker's channels.
        self.dht_subscription_generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut stored) = self.dht_announcement_targets.write() {
            *stored = Some(targets);
        }
        if let Ok(mut applied_room) = self.dht_snapshot_room_id.write() {
            // A newly attached or restarted worker has not installed a room
            // snapshot yet, even if the Matrix-side cache already has one.
            *applied_room = None;
        }

        // Matrix SDK event handlers live for the lifetime of the Client and do
        // not have a removal handle. Register one dispatcher per Matrix session;
        // it reads the current DHT targets instead of capturing a worker's
        // channel senders forever on every offline/online reattachment.
        if self.dht_announcement_handler_registered
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let allowed_users = self.authorized_users.clone();
            let active_room = self.room_id.clone();
            let tracker = self.room_peer_tracker.clone();
            let fragments = Arc::new(Mutex::new(crate::matrix_fragments::Assembler::default()));
            let update_lock = self.tracker_update_lock.clone();
            let self_user_id = self.client.user_id().map(ToString::to_string);
            let packet_receiver = self.packet_receiver.clone();
            let room_updates = self.room_updates.clone();
            let dht_announcement_targets = self.dht_announcement_targets.clone();
            let dht_subscription_generation = self.dht_subscription_generation.clone();
            self.client.add_event_handler(move |event: SyncRoomMessageEvent, room: matrix_sdk::room::Room| {
                let allowed_users = allowed_users.clone();
                let active_room = active_room.clone();
                let tracker = tracker.clone();
                let fragments = fragments.clone();
                let update_lock = update_lock.clone();
                let packet_receiver = packet_receiver.clone();
                let room_updates = room_updates.clone();
                let self_user_id = self_user_id.clone();
                let dht_announcement_targets = dht_announcement_targets.clone();
                let dht_subscription_generation = dht_subscription_generation.clone();
                async move {
                    // Serialize live events with history replay and membership changes.
                    // A live message received during replay is applied after the snapshot,
                    // so it cannot be overwritten by an older replay result.
                    let _guard = update_lock.lock().await;
                    let generation = dht_subscription_generation.load(Ordering::Acquire);
                    let targets = dht_announcement_targets
                        .read()
                        .ok()
                        .and_then(|stored| stored.clone());
                    let Some(targets) = targets else {
                        return;
                    };
                    let selected_room = active_room.read().ok().and_then(|id| id.clone());
                    if selected_room.as_deref() != Some(room.room_id()) {
                        return;
                    }
                    if let SyncRoomMessageEvent::Original(original) = event {
                        let user_id = original.sender.to_string();
                        let approved = allowed_users
                            .read()
                            .map(|users| users.get(&user_id).copied().unwrap_or(false))
                            .unwrap_or(false);
                        let joined = tracker.read().map(|state| {
                            state.room_id.as_deref() == Some(room.room_id().as_str())
                                && state.joined_users.contains(&user_id)
                        }).unwrap_or(false);
                        // The local allow-list is an additional local policy, not a
                        // substitute for current membership in the selected room.
                        if !approved || !joined {
                            return;
                        }

                        let Ok(Some(body)) = fragments.lock().await.accept(room.room_id().as_str(), &user_id, original.content.body()) else { return; };
                        let body = body.as_str();
                        if let Some(mut announcement) =
                            discovery::verify_announcement_details(body, &user_id)
                        {
                            let peer_id = announcement.peer_id.clone();
                            let online = announcement.kind == discovery::AnnouncementKind::Announce
                                && announcement.lease_is_active();
                            if announcement.kind == discovery::AnnouncementKind::Announce && !online {
                                // Preserve the signed timestamp: a delayed expired record
                                // must not masquerade as a fresh membership revocation.
                                announcement = announcement.expired_announcement_withdrawal();
                            }
                            let capabilities = negotiated_peer_capabilities(&announcement);
                            if !record_room_peer_announcement(
                                &tracker,
                                room.room_id().as_ref(),
                                &announcement,
                            ) {
                                tracing::debug!(
                                    %peer_id,
                                    sender = %user_id,
                                    issued_at = announcement.issued_at,
                                    "ignored stale or no-longer-authorized Matrix peer announcement"
                                );
                                return;
                            }
                            // A worker may be detached while this callback waits on
                            // the serialized room-update lock or a bounded channel.
                            if dht_subscription_generation.load(Ordering::Acquire) != generation {
                                return;
                            }
                            let (completed, applied) = oneshot::channel();
                            if targets.peers.send(discovery::RoomPeerUpdate::Event {
                                room_id: room.room_id().to_string(),
                                announcement,
                                completed,
                            }).await.is_ok()
                                && applied.await.is_err()
                                && dht_subscription_generation.load(Ordering::Acquire) == generation
                            {
                                warn!("DHT worker stopped before applying a live Matrix peer update");
                            }
                            if dht_subscription_generation.load(Ordering::Acquire) == generation {
                                let _ = room_updates.send(RoomUpdate::PeerAnnouncement {
                                    user_id: user_id.clone(),
                                    peer_id,
                                    online,
                                    capabilities,
                                });
                            }
                        } else if self_user_id.as_deref() != Some(user_id.as_str())
                            && let Some(transfer_id) = parse_p2p_fallback_request(body)
                        {
                            if dht_subscription_generation.load(Ordering::Acquire) == generation {
                                let _ = targets.fallback_requests.send((
                                    transfer_id,
                                    user_id,
                                    room.room_id().to_string(),
                                )).await;
                            }
                        } else if self_user_id.as_deref() != Some(user_id.as_str())
                            && let Some(transfer_id) = parse_p2p_fallback_completion(body)
                        {
                            if dht_subscription_generation.load(Ordering::Acquire) == generation {
                                let _ = targets.fallback_completions.send((
                                    transfer_id,
                                    user_id,
                                    room.room_id().to_string(),
                                )).await;
                            }
                        } else if self_user_id.as_deref() != Some(user_id.as_str())
                            && let Some(mut offer) = transfer::parse_p2p_offer(body)
                        {
                            offer.origin_room_id = Some(room.room_id().to_string());
                            let _ = room_updates.send(RoomUpdate::PeerOffer {
                                sender: user_id.clone(),
                                offer: offer.clone(),
                            });
                            if packet_receiver.auto_download_enabled()
                                && dht_subscription_generation.load(Ordering::Acquire) == generation
                            {
                                let _ = targets.offers.send(RoomFileOffer { sender: user_id, offer }).await;
                            }
                        }
                    }
                }
            });
        }

        // The bridge can be attached after room selection (offline-to-online
        // transition), so immediately reconcile the selected room's current set.
        let controller = self.clone();
        tokio::spawn(async move {
            if let Err(error) = controller.replay_dht_announcements().await {
                warn!(%error, "could not initialize the Matrix room peer tracker");
            }
        });
    }

    fn history_path(&self, user: &str, room_id: &RoomId) -> PathBuf {
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(format!("{user}:{room_id}"));
        self.data_dir.join(format!("room-history-{}.json", hex::encode(digest)))
    }

    async fn replay_dht_announcements(&self) -> Result<(Vec<RoomMemberInfo>, Vec<RoomFileOffer>)> {
        let _replay = self.replay_lock.lock().await;
        let mut catch_up = false;
        loop {
            if let Some(snapshot) = self.replay_current_history(catch_up).await? { return Ok(snapshot); }
            catch_up = true;
        }
    }

    async fn replay_current_history(&self, catch_up: bool) -> Result<Option<(Vec<RoomMemberInfo>, Vec<RoomFileOffer>)>> {
        let generation = self.dht_subscription_generation.load(Ordering::Acquire);
        let mut guard = Some(self.tracker_update_lock.lock().await);
        let room_id = self.current_room_id()?;
        let room = self.client.get_room(&room_id)
            .context("selected Matrix room is not available for peer tracker replay")?;
        let targets = self.dht_announcement_targets
            .read()
            .map_err(|_| anyhow::anyhow!("DHT announcement target lock poisoned"))?
            .clone();

        if let Some(targets) = targets.as_ref() {
            let applied_room = self.dht_snapshot_room_id
                .read()
                .map_err(|_| anyhow::anyhow!("DHT applied-room lock poisoned"))?
                .clone();
            if applied_room.as_deref() != Some(room_id.as_str()) {
                // Stop using the previous room before reading the replacement
                // history. This is acknowledged by the DHT worker, so any
                // provider search racing the room switch is queued, not started
                // against the old room's peers.
                let (completed, applied) = oneshot::channel();
                targets.peers.send(discovery::RoomPeerUpdate::BeginSnapshot {
                    room_id: room_id.to_string(),
                    completed,
                }).await.context("DHT worker stopped before beginning the room transition")?;
                applied.await.context("DHT worker stopped while clearing the previous room peer set")?;
            }
        }

        // Refreshing membership also withdraws peers owned by users who left or
        // were removed since the last sync. It seeds the current joined-user set
        // before any historical message can be considered authoritative.
        let members = self.refresh_room_members_locked(&room).await?;
        let joined_users = self.room_peer_tracker
            .read()
            .map_err(|_| anyhow::anyhow!("room peer tracker lock poisoned"))?
            .joined_users.clone();
        let allowed_users = self.authorized_users
            .read()
            .map_err(|_| anyhow::anyhow!("authorized-user lock poisoned"))?
            .clone();
        let own_user = self.client.user_id().map(ToString::to_string);

        if !catch_up { drop(guard.take()); }
        let mut users: Vec<_> = joined_users.iter()
            .filter(|u| allowed_users.get(*u) == Some(&true)).cloned().collect();
        users.sort();
        let path = self.history_path(own_user.as_deref().unwrap_or_default(), &room_id);
        let mut checkpoint = match tokio::fs::read(&path).await {
            Ok(bytes) => serde_json::from_slice::<ReplayCheckpoint>(&bytes).ok()
                .filter(|c| c.room_id == room_id.as_str() && c.users == users),
            Err(_) => None,
        };
        if checkpoint.is_none() { drop(guard.take()); }
        let previous_head = checkpoint.as_ref().map(|c| c.head.clone());
        let mut head = None;
        let mut cacheable = true;
        let mut retained = Vec::new();
        let mut fragments = crate::matrix_fragments::Assembler::default();
        let mut cursor: Option<String> = None;
        let mut seen_peers = HashSet::new();
        let mut seen_transfers = HashSet::new();
        let mut announcements = Vec::new();
        let mut peer_ids_by_user: HashMap<String, HashSet<String>> = HashMap::new();
        let mut latest_announcement_revision_by_user: HashMap<String, HashMap<String, u64>> =
            HashMap::new();
        let mut verified_peer_state_count = 0usize;
        let mut skipped_peer_sender_count = 0usize;
        let mut replayed_offers = Vec::new();
        let mut replayed_fallback_requests = Vec::new();
        let mut replayed_fallback_completions = Vec::new();

        loop {
            let mut options = MessagesOptions::backward();
            options.limit = ROOM_HISTORY_REPLAY_PAGE_SIZE.into();
            options.from = cursor.clone();
            let page = room.messages(options).await
                .context("could not replay Matrix room history for peer announcements and P2P offers")?;
            if head.is_none() {
                head = page.chunk.first().and_then(|event| event.event_id()).map(ToString::to_string);
            }
            if page.chunk.is_empty() { break; }
            let mut messages = Vec::new();
            let mut reached_checkpoint = false;
            for event in page.chunk {
                let event_type = event.raw().get_field::<String>("type").ok().flatten();
                if event_type.as_deref() == Some("m.room.redaction") {
                    // A cached offer or announcement may have been redacted.
                    checkpoint = None;
                    drop(guard.take());
                }
                if checkpoint.as_ref().is_some_and(|c| event.event_id().is_some_and(|id| id.as_str() == c.head)) {
                    messages.extend(checkpoint.take().unwrap().messages);
                    reached_checkpoint = true;
                    break;
                }
                if let Ok(SyncRoomMessageEvent::Original(original)) = event.raw().deserialize_as_unchecked::<SyncRoomMessageEvent>() {
                    messages.push((original.sender.to_string(), original.content.body().to_owned()));
                } else if event_type.as_deref() == Some("m.room.encrypted") {
                    // A later key import must be able to recover this event.
                    cacheable = false;
                }
            }
            for (user_id, raw_body) in messages {
                if !joined_users.contains(&user_id)
                    || !allowed_users.get(&user_id).copied().unwrap_or(false)
                {
                    skipped_peer_sender_count += 1;
                    continue;
                }
                let Ok(Some(body)) = fragments.accept(room_id.as_str(), &user_id, &raw_body) else { continue; };
                let body = body.as_str();
                if let Some(announcement) =
                    discovery::verify_announcement_details(body, &user_id)
                {
                    verified_peer_state_count += 1;
                    // Expired signed states cannot be admitted, and every older
                    // announcement for the same Peer ID has an earlier expiry.
                    // Dropping expired tombstones keeps replay memory proportional
                    // to the current room peer set rather than years of history.
                    if !announcement.lease_is_active() {
                        continue;
                    }
                    let revision = discovery::announcement_revision(&announcement);
                    let previous = latest_announcement_revision_by_user.get(&user_id)
                        .and_then(|peers| peers.get(&announcement.peer_id)).copied();
                    if previous.is_some_and(|r| revision < r ||
                        (revision == r && announcement.kind == discovery::AnnouncementKind::Announce)) {
                        continue;
                    }
                    seen_peers.insert(announcement.peer_id.clone());
                    if previous.is_some() {
                        announcements.retain(|a: &discovery::VerifiedAnnouncement| a.peer_id != announcement.peer_id);
                        if let Some(peers) = peer_ids_by_user.get_mut(&user_id) { peers.remove(&announcement.peer_id); }
                    }
                    retained.push((user_id.clone(), body.to_owned()));
                    // History is read newest-first. Keep the first signed state
                    // (including withdrawals and expired announces) as a tombstone
                    // so late live callbacks cannot resurrect older state.
                    latest_announcement_revision_by_user
                        .entry(user_id.clone())
                        .or_default()
                        .insert(announcement.peer_id.clone(), discovery::announcement_revision(&announcement));
                    let online = announcement.kind == discovery::AnnouncementKind::Announce;
                    if online {
                        peer_ids_by_user.entry(user_id.clone())
                            .or_default().insert(announcement.peer_id.clone());
                        announcements.push(announcement.clone());
                    }
                } else if own_user.as_deref() != Some(user_id.as_str())
                    && replayed_fallback_requests.len() < MAX_REPLAYED_FALLBACK_EVENTS
                    && let Some(transfer_id) = parse_p2p_fallback_request(body)
                {
                    retained.push((user_id.clone(), body.to_owned()));
                    replayed_fallback_requests.push((transfer_id, user_id, room_id.to_string()));
                } else if own_user.as_deref() != Some(user_id.as_str())
                    && replayed_fallback_completions.len() < MAX_REPLAYED_FALLBACK_EVENTS
                    && let Some(transfer_id) = parse_p2p_fallback_completion(body)
                {
                    retained.push((user_id.clone(), body.to_owned()));
                    replayed_fallback_completions.push((transfer_id, user_id, room_id.to_string()));
                } else if own_user.as_deref() != Some(user_id.as_str())
                    && replayed_offers.len() < MAX_REPLAYED_ROOM_OFFERS
                    && let Some(mut offer) = transfer::parse_p2p_offer(body)
                    && seen_transfers.insert(offer.transfer_id.clone())
                {
                    retained.push((user_id.clone(), body.to_owned()));
                    offer.origin_room_id = Some(room_id.to_string());
                    replayed_offers.push(RoomFileOffer {
                        sender: user_id,
                        offer,
                    });
                }
            }

            if reached_checkpoint { break; }
            // An old watermark or a gap must never turn a short locked catch-up
            // into a deep history scan.
            drop(guard.take());
            let Some(next_cursor) = page.end else {
                break;
            };
            if cursor.as_ref() == Some(&next_cursor) {
                bail!("Matrix history pagination did not advance");
            }
            cursor = Some(next_cursor);
        }

        if cacheable && head != previous_head && !fragments.incomplete() && let Some(head) = head.clone() {
            let saved = ReplayCheckpoint { room_id: room_id.to_string(), head, users, messages: retained };
            if let Err(error) = crate::atomic_file::replace_private(path, serde_json::to_vec(&saved)?).await {
                warn!(%error, "could not checkpoint Matrix room replay");
            }
        }

        // A callback may have arrived while reading old pages. Commit only a
        // snapshot which still describes the current head, authority and bridge.
        let held_during_catch_up = guard.is_some();
        let _guard = match guard {
            Some(guard) => guard,
            None => self.tracker_update_lock.lock().await,
        };
        if self.current_room_id()? != room_id || self.dht_subscription_generation.load(Ordering::Acquire) != generation
            || self.room_peer_tracker.read().map_err(|_| anyhow::anyhow!("tracker lock poisoned"))?.joined_users != joined_users
            || *self.authorized_users.read().map_err(|_| anyhow::anyhow!("authorization lock poisoned"))? != allowed_users {
            return Ok(None);
        }
        if !held_during_catch_up {
            let mut newest = MessagesOptions::backward();
            newest.limit = 1u32.into();
            let latest = room.messages(newest).await?;
            if latest.chunk.first().and_then(|e| e.event_id()).map(ToString::to_string) != head {
                return Ok(None);
            }
        }

        info!(
            %room_id, joined_users = joined_users.len(),
            verified_peer_states = verified_peer_state_count, unique_peers = seen_peers.len(),
            active_peers = announcements.len(), skipped_unapproved = skipped_peer_sender_count,
            "replayed Matrix room history"
        );

        // The pages were read newest-first. Keep the inventory in chronological
        // order so later live offers can evict the oldest entries from its front.
        replayed_offers.reverse();

        let peer_snapshot = announcements.iter().map(|announcement| RoomPeerInfo {
            user_id: announcement.matrix_user_id.clone(),
            peer_id: announcement.peer_id.clone(),
            capabilities: negotiated_peer_capabilities(announcement),
        }).collect::<Vec<_>>();

        // This is a replacement, not an additive replay. A selected-room change
        // must remove peers left over from the previous room before dialing the
        // new room's current members.
        {
            let mut tracker = self.room_peer_tracker.write()
                .map_err(|_| anyhow::anyhow!("room peer tracker lock poisoned"))?;
            tracker.room_id = Some(room_id.to_string());
            tracker.joined_users = joined_users;
            tracker.peer_ids_by_user = peer_ids_by_user;
            tracker.pqc_public_keys_by_peer = announcements.iter()
                .filter_map(|announcement| {
                    PqcPublicBundle::from_announcement_capabilities(&announcement.capabilities)
                        .map(|bundle| (announcement.peer_id.clone(), bundle))
                })
                .collect();
            tracker.latest_announcement_revision_by_user =
                latest_announcement_revision_by_user;
        }
        if let Some(targets) = targets.as_ref() {
            let (completed, applied) = oneshot::channel();
            targets.peers.send(discovery::RoomPeerUpdate::Snapshot {
                room_id: room_id.to_string(),
                announcements,
                completed,
            }).await.context("DHT worker stopped before accepting the room peer snapshot")?;
            applied.await.context("DHT worker stopped while applying the room peer snapshot")?;
            *self.dht_snapshot_room_id.write()
                .map_err(|_| anyhow::anyhow!("DHT applied-room lock poisoned"))? =
                Some(room_id.to_string());

            // A completion acknowledgement supersedes a stale request in this
            // same history window; do not re-send a fallback already received.
            replayed_fallback_requests.retain(|(transfer_id, sender, request_room)| {
                !replayed_fallback_completions.iter().any(|(completed_id, completed_sender, completed_room)| {
                    completed_id == transfer_id && completed_sender == sender && completed_room == request_room
                })
            });
            for (transfer_id, sender, request_room) in replayed_fallback_requests {
                if targets.fallback_requests.send((transfer_id, sender, request_room)).await.is_err() {
                    break;
                }
            }
            for (transfer_id, sender, request_room) in replayed_fallback_completions {
                if targets.fallback_completions.send((transfer_id, sender, request_room)).await.is_err() {
                    break;
                }
            }
            if self.packet_receiver.auto_download_enabled() {
                for item in replayed_offers.iter().rev() {
                    if targets.offers.send(item.clone()).await.is_err() {
                        break;
                    }
                }
            }
        }

        // Replace the UI's peer list in one event. Replaying hundreds of signed
        // announcements individually can overflow the 256-event broadcast ring.
        let _ = self.room_updates.send(RoomUpdate::PeerSnapshot(peer_snapshot));
        Ok(Some((members, replayed_offers)))
    }

    async fn refresh_room_members(
        &self,
        room: &matrix_sdk::room::Room,
    ) -> Result<Vec<RoomMemberInfo>> {
        let _guard = self.tracker_update_lock.lock().await;
        self.refresh_room_members_locked(room).await
    }

    // Caller must hold tracker_update_lock. Replay, invitation, and member-sync
    // paths all use this same serialized membership reconciliation.
    async fn refresh_room_members_locked(
        &self,
        room: &matrix_sdk::room::Room,
    ) -> Result<Vec<RoomMemberInfo>> {
        let members = collect_room_members(
            room,
            &self.authorized_users,
            &self.member_presence,
            &self.data_dir,
        ).await?;
        let withdrawals = reconcile_room_peer_members(
            &self.room_peer_tracker,
            room.room_id().as_str(),
            &members,
        );
        publish_membership_withdrawals(
            &self.dht_announcement_targets,
            room.room_id().as_ref(),
            withdrawals.clone(),
        ).await;
        publish_room_peer_withdrawals(&self.room_updates, &withdrawals);
        let _ = self.room_updates.send(RoomUpdate::Members(members.clone()));
        Ok(members)
    }

    /// Validate a fallback's originating room without replacing the peer
    /// tracker for whichever room is currently selected in the UI.
    async fn ensure_room_members_authorized_without_switching_tracker(
        &self,
        room_id: &RoomId,
    ) -> Result<()> {
        let room = self.client.get_room(room_id)
            .context("originating fallback room is not available")?;
        let members = collect_room_members(
            &room,
            &self.authorized_users,
            &self.member_presence,
            &self.data_dir,
        ).await?;
        let own_user = self.client.user_id().map(ToString::to_string);
        validate_room_members_authorized(&members, own_user.as_deref())
    }

    async fn ensure_all_members_authorized(&self, room_id: &RoomId) -> Result<()> {
        let room = self.client.get_room(room_id).context("selected room is not available")?;
        let members = self.refresh_room_members(&room).await?;
        let own_user = self.client.user_id().map(ToString::to_string);
        validate_room_members_authorized(&members, own_user.as_deref())
    }

    fn current_room_id(&self) -> Result<OwnedRoomId> {
        self.room_id
            .read()
            .map_err(|_| anyhow::anyhow!("room state lock poisoned"))?
            .clone()
            .context("create or join an encrypted Matrix room first")
    }
}

fn select_pqc_recipients(
    joined_users: &HashSet<String>,
    own_user_id: Option<&str>,
    peer_ids_by_user: &HashMap<String, HashSet<String>>,
    pqc_public_keys_by_peer: &HashMap<String, PqcPublicBundle>,
    local_peer_id: &str,
) -> Result<Vec<(String, PqcPublicBundle)>> {
    let mut recipients = Vec::new();
    for user_id in joined_users {
        // A local Matrix session may not yet have echoed its own announcement.
        // Skip only that missing self-entry; when secondary local devices have
        // announced, they remain valid recipients just like any other device.
        let Some(peer_ids) = peer_ids_by_user.get(user_id).filter(|peers| !peers.is_empty()) else {
            if own_user_id == Some(user_id.as_str()) {
                continue;
            }
            bail!(
                "Matrix room member {user_id} has not announced an active TheMatrix peer; PQC file sharing is blocked rather than exposing a room-wide key"
            );
        };
        for peer_id in peer_ids {
            if peer_id == local_peer_id {
                continue;
            }
            let public_bundle = pqc_public_keys_by_peer.get(peer_id)
                .with_context(|| format!(
                    "room peer {peer_id} has not published a signed ML-KEM-768/X25519 key bundle; ask that peer to update TheMatrix before sharing"
                ))?;
            recipients.push((peer_id.clone(), public_bundle.clone()));
        }
    }
    recipients.sort_by(|left, right| left.0.cmp(&right.0));
    recipients.dedup_by(|left, right| left.0 == right.0);
    if recipients.is_empty() {
        bail!("no other joined Matrix room peers with signed hybrid PQC keys are available to receive this file");
    }
    if recipients.len() > crate::pqc::MAX_RECIPIENT_ENVELOPES {
        bail!(
            "this room currently has {} recipient devices; hybrid PQC manifests support at most {} devices per file in this protocol version",
            recipients.len(),
            crate::pqc::MAX_RECIPIENT_ENVELOPES,
        );
    }
    Ok(recipients)
}

fn validate_room_members_authorized(
    members: &[RoomMemberInfo],
    own_user: Option<&str>,
) -> Result<()> {
    let own_user = own_user.context("Matrix client has no authenticated user ID")?;
    if !members.iter().any(|member| {
        member.user_id == own_user && member.membership == "joined"
    }) {
        bail!("this device is no longer joined to the Matrix room");
    }
    for member in members {
        if member.membership == "joined"
            && member.user_id != own_user
            && !member.trusted
        {
            bail!(
                "room contains unapproved member {}; the local allow-list could not authorize this joined user",
                member.user_id
            );
        }
    }
    Ok(())
}

fn negotiated_peer_capabilities(announcement: &discovery::VerifiedAnnouncement) -> Vec<String> {
    announcement.capabilities.iter()
        .filter(|capability| discovery::SUPPORTED_CAPABILITIES.contains(&capability.as_str()))
        .cloned()
        .collect()
}

fn reconcile_room_peer_members(
    tracker: &Arc<RwLock<RoomPeerTracker>>,
    room_id: &str,
    members: &[RoomMemberInfo],
) -> Vec<discovery::VerifiedAnnouncement> {
    let joined_users: HashSet<String> = members.iter()
        .filter(|member| member.membership == "joined")
        .map(|member| member.user_id.clone())
        .collect();
    let Ok(mut tracker) = tracker.write() else {
        return Vec::new();
    };
    let mut withdrawn = Vec::new();

    if tracker.room_id.as_deref() != Some(room_id) {
        tracker.latest_announcement_revision_by_user.clear();
        tracker.pqc_public_keys_by_peer.clear();
        for (user_id, peer_ids) in tracker.peer_ids_by_user.drain() {
            withdrawn.extend(peer_ids.into_iter().map(|peer_id| {
                discovery::VerifiedAnnouncement::membership_withdrawal(
                    user_id.clone(),
                    peer_id,
                )
            }));
        }
    } else {
        let departed_users: Vec<String> = tracker.peer_ids_by_user.keys()
            .filter(|user_id| !joined_users.contains(*user_id))
            .cloned()
            .collect();
        for user_id in departed_users {
            tracker.latest_announcement_revision_by_user.remove(&user_id);
            if let Some(peer_ids) = tracker.peer_ids_by_user.remove(&user_id) {
                for peer_id in &peer_ids {
                    tracker.pqc_public_keys_by_peer.remove(peer_id);
                }
                withdrawn.extend(peer_ids.into_iter().map(|peer_id| {
                    discovery::VerifiedAnnouncement::membership_withdrawal(
                        user_id.clone(),
                        peer_id,
                    )
                }));
            }
        }
    }

    tracker.room_id = Some(room_id.to_owned());
    tracker.joined_users = joined_users;
    withdrawn
}

fn reconcile_room_peer_membership_event(
    tracker: &Arc<RwLock<RoomPeerTracker>>,
    room_id: &str,
    user_id: &str,
    joined: bool,
) -> Vec<discovery::VerifiedAnnouncement> {
    let Ok(mut tracker) = tracker.write() else {
        return Vec::new();
    };
    // A delayed event from a room that is no longer selected must not affect
    // the peer set for the current room. The next full snapshot initializes it.
    if tracker.room_id.as_deref() != Some(room_id) {
        return Vec::new();
    }
    if joined {
        tracker.joined_users.insert(user_id.to_owned());
        return Vec::new();
    }

    tracker.joined_users.remove(user_id);
    tracker.latest_announcement_revision_by_user.remove(user_id);
    let departed_peer_ids = tracker.peer_ids_by_user.remove(user_id).unwrap_or_default();
    for peer_id in &departed_peer_ids {
        tracker.pqc_public_keys_by_peer.remove(peer_id);
    }
    departed_peer_ids.into_iter()
        .map(|peer_id| {
            discovery::VerifiedAnnouncement::membership_withdrawal(
                user_id.to_owned(),
                peer_id,
            )
        })
        .collect()
}

fn record_room_peer_announcement(
    tracker: &Arc<RwLock<RoomPeerTracker>>,
    room_id: &str,
    announcement: &discovery::VerifiedAnnouncement,
) -> bool {
    let Ok(mut tracker) = tracker.write() else {
        return false;
    };
    if tracker.room_id.as_deref() != Some(room_id)
        || !tracker.joined_users.contains(&announcement.matrix_user_id)
    {
        return false;
    }

    let synthetic_membership_withdrawal =
        announcement.kind == discovery::AnnouncementKind::Withdraw
            && announcement.issued_at == 0
            && announcement.expires_at == 0;
    let revision = discovery::announcement_revision(announcement);
    let latest_issued_at = tracker.latest_announcement_revision_by_user
        .get(&announcement.matrix_user_id)
        .and_then(|peers| peers.get(&announcement.peer_id))
        .copied();
    if !synthetic_membership_withdrawal
        && latest_issued_at.is_some_and(|latest| revision < latest || (revision == latest && announcement.kind == discovery::AnnouncementKind::Announce))
    {
        return false;
    }

    match announcement.kind {
        discovery::AnnouncementKind::Announce => {
            tracker.latest_announcement_revision_by_user
                .entry(announcement.matrix_user_id.clone())
                .or_default()
                .insert(announcement.peer_id.clone(), revision);
            tracker.peer_ids_by_user
                .entry(announcement.matrix_user_id.clone())
                .or_default()
                .insert(announcement.peer_id.clone());
            if let Some(bundle) = PqcPublicBundle::from_announcement_capabilities(&announcement.capabilities) {
                tracker.pqc_public_keys_by_peer.insert(announcement.peer_id.clone(), bundle);
            } else {
                tracker.pqc_public_keys_by_peer.remove(&announcement.peer_id);
            }
        }
        discovery::AnnouncementKind::Withdraw => {
            tracker.pqc_public_keys_by_peer.remove(&announcement.peer_id);
            if synthetic_membership_withdrawal {
                if let Some(peers) = tracker.latest_announcement_revision_by_user
                    .get_mut(&announcement.matrix_user_id)
                {
                    peers.remove(&announcement.peer_id);
                    if peers.is_empty() {
                        tracker.latest_announcement_revision_by_user
                            .remove(&announcement.matrix_user_id);
                    }
                }
            } else {
                // A signed withdrawal or expired announcement is an ordering
                // tombstone, even though it no longer supplies a route.
                tracker.latest_announcement_revision_by_user
                    .entry(announcement.matrix_user_id.clone())
                    .or_default()
                    .insert(announcement.peer_id.clone(), revision);
            }
            if let Some(peer_ids) = tracker.peer_ids_by_user.get_mut(&announcement.matrix_user_id) {
                peer_ids.remove(&announcement.peer_id);
                if peer_ids.is_empty() {
                    tracker.peer_ids_by_user.remove(&announcement.matrix_user_id);
                }
            }
        }
    }
    true
}

fn publish_room_peer_withdrawals(
    updates: &broadcast::Sender<RoomUpdate>,
    withdrawals: &[discovery::VerifiedAnnouncement],
) {
    for announcement in withdrawals {
        let _ = updates.send(RoomUpdate::PeerAnnouncement {
            user_id: announcement.matrix_user_id.clone(),
            peer_id: announcement.peer_id.clone(),
            online: false,
            capabilities: Vec::new(),
        });
    }
}

async fn publish_room_inventory_refresh(
    targets: &Arc<RwLock<Option<DhtAnnouncementTargets>>>,
    room_id: &str,
) {
    let sender = targets.read().ok().and_then(|targets| {
        targets.as_ref().map(|targets| targets.peers.clone())
    });
    let Some(sender) = sender else {
        return;
    };
    let (completed, applied) = oneshot::channel();
    if sender.send(discovery::RoomPeerUpdate::RefreshInventory {
        room_id: room_id.to_owned(),
        completed,
    }).await.is_ok() {
        let _ = applied.await;
    }
}

async fn publish_membership_withdrawals(
    targets: &Arc<RwLock<Option<DhtAnnouncementTargets>>>,
    room_id: &str,
    withdrawals: Vec<discovery::VerifiedAnnouncement>,
) {
    if withdrawals.is_empty() {
        return;
    }
    let sender = targets.read().ok().and_then(|targets| {
        targets.as_ref().map(|targets| targets.peers.clone())
    });
    let Some(sender) = sender else {
        return;
    };
    for announcement in withdrawals {
        let (completed, applied) = oneshot::channel();
        if sender.send(discovery::RoomPeerUpdate::Event {
            room_id: room_id.to_owned(),
            announcement,
            completed,
        }).await.is_err() {
            break;
        }
        if applied.await.is_err() {
            break;
        }
    }
}

fn parse_p2p_fallback_completion(body: &str) -> Option<String> {
    let transfer_id = body.strip_prefix(P2P_FALLBACK_COMPLETE_PREFIX)?.trim();
    uuid::Uuid::parse_str(transfer_id).ok().map(|id| id.to_string())
}

fn parse_p2p_fallback_request(body: &str) -> Option<String> {
    let transfer_id = body.strip_prefix(P2P_FALLBACK_REQUEST_PREFIX)?.trim();
    uuid::Uuid::parse_str(transfer_id).ok().map(|id| id.to_string())
}

fn timeline_entry(event_id: String, sender: String, body: &str) -> Option<RoomTimelineEntry> {
    if let Some((filename, total_bytes)) = transfer::file_manifest(body) {
        // Matrix-only file shares remain visible; trusted P2P offers are
        // separately populated by the authorized room tracker.
        return Some(RoomTimelineEntry {
            event_id,
            sender,
            content: RoomTimelineContent::FileShared {
                filename,
                total_bytes,
            },
        });
    }
    if body.starts_with(crate::matrix_fragments::PREFIX) || body.starts_with(transfer::PACKET_PREFIX)
        || body.starts_with(transfer::V3_PACKET_PREFIX)
        || body.starts_with(transfer::V4_PACKET_PREFIX)
        || body.starts_with(transfer::LEGACY_PACKET_PREFIX)
    {
        // Chunks are implementation traffic, not human-readable chat entries.
        return None;
    }

    if body.starts_with(discovery::ANNOUNCEMENT_PREFIX)
        || body.starts_with(DHT_ANNOUNCEMENT_PREFIX)
        || body.starts_with(DHT_RELAY_ANNOUNCEMENT_PREFIX)
        || body.starts_with(DHT_CANDIDATE_ANNOUNCEMENT_PREFIX)
        || body.starts_with(P2P_FALLBACK_REQUEST_PREFIX)
        || body.starts_with(P2P_FALLBACK_COMPLETE_PREFIX)
        || body.trim().is_empty()
    {
        return None;
    }

    Some(RoomTimelineEntry {
        event_id,
        sender,
        content: RoomTimelineContent::Chat { body: body.to_owned() },
    })
}

async fn collect_room_members(
    room: &matrix_sdk::room::Room,
    authorized_users: &Arc<RwLock<HashMap<String, bool>>>,
    member_presence: &Arc<RwLock<HashMap<String, MemberPresence>>>,
    data_dir: &Path,
) -> Result<Vec<RoomMemberInfo>> {
    let room_members = room
        .members(RoomMemberships::ACTIVE)
        .await
        .context("could not fetch active Matrix room members")?;

    // Presence events are global, but this cache is used only to render the
    // selected room. Drop entries for users who are no longer in that room.
    let current_room_users = room_members
        .iter()
        .map(|member| member.user_id().to_string())
        .collect::<HashSet<_>>();
    if let Ok(mut presences) = member_presence.write() {
        presences.retain(|user_id, _| current_room_users.contains(user_id));
    }

    // A successful join is the recipient's explicit act of accepting room access.
    // Invitees remain untrusted until they join.
    let (authorized, serialized) = {
        let mut users = authorized_users
            .write()
            .map_err(|_| anyhow::anyhow!("authorized-user lock poisoned"))?;
        let mut changed = false;
        for member in &room_members {
            if member.membership() == &MembershipState::Join {
                let id = member.user_id().to_string();
                if users.get(&id).copied() != Some(true) {
                    users.insert(id, true);
                    changed = true;
                }
            }
        }

        let serialized = if changed {
            let mut ids: Vec<String> = users
                .iter()
                .filter(|(_, approved)| **approved)
                .map(|(id, _)| id.clone())
                .collect();
            ids.sort();
            Some(serde_json::to_vec_pretty(&ids)?)
        } else {
            None
        };
        (users.clone(), serialized)
    };

    if let Some(serialized) = serialized {
        let path = data_dir.join("authorized-users.json");
        tokio::fs::write(&path, serialized).await?;
        set_private_file_permissions(&path)?;
    }

    Ok(room_members
        .into_iter()
        .map(|member| {
            let user_id = member.user_id().to_string();
            let joined = member.membership() == &MembershipState::Join;
            let presence = member_presence
                .read()
                .ok()
                .and_then(|presences| presences.get(&user_id).copied())
                .unwrap_or(MemberPresence::Unknown);
            RoomMemberInfo {
                display_name: member.name().to_owned(),
                trusted: authorized.get(&user_id).copied().unwrap_or(false),
                user_id,
                membership: if joined { "joined" } else { "invited" }.to_owned(),
                presence,
            }
        })
        .collect())
}

/// Parse one Matrix user ID per line. Blank lines and lines beginning with '#'
/// are comments; duplicate IDs are normalized and kept only once.
pub fn parse_room_participant_list(contents: &str) -> Result<Vec<String>> {
    let mut user_ids = Vec::new();
    let mut seen = HashSet::new();

    for (index, raw_line) in contents.lines().enumerate() {
        let raw_line = if index == 0 {
            raw_line.strip_prefix('\u{feff}').unwrap_or(raw_line)
        } else {
            raw_line
        };
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let user_id = UserId::parse(line)
            .with_context(|| format!("invalid Matrix user ID on line {}", index + 1))?
            .to_string();
        if seen.insert(user_id.clone()) {
            user_ids.push(user_id);
        }
    }

    if user_ids.is_empty() {
        bail!("participant file does not contain any Matrix user IDs");
    }

    Ok(user_ids)
}

fn set_private_directory_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("could not restrict permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn set_private_file_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::{
        MemberPresence, PqcPublicBundle, RoomMemberInfo, RoomPeerTracker,
        parse_room_participant_list, reconcile_room_peer_members,
        reconcile_room_peer_membership_event, record_room_peer_announcement,
        select_pqc_recipients, validate_room_members_authorized,
    };
    use crate::discovery::{AnnouncementKind, VerifiedAnnouncement};
    use std::{collections::{HashMap, HashSet}, sync::{Arc, RwLock}};

    fn member(user_id: &str, joined: bool) -> RoomMemberInfo {
        RoomMemberInfo {
            user_id: user_id.to_owned(),
            display_name: user_id.to_owned(),
            membership: if joined { "joined" } else { "invited" }.to_owned(),
            trusted: true,
            presence: MemberPresence::Unknown,
        }
    }

    #[test]
    fn participant_list_parser_ignores_comments_and_deduplicates_ids() {
        let parsed = parse_room_participant_list(
            "# TheMatrix room participants v1\n@alice:example.org\n\n@bob:example.org\n@alice:example.org\n",
        ).expect("valid participant file");
        assert_eq!(
            parsed,
            vec!["@alice:example.org".to_owned(), "@bob:example.org".to_owned()]
        );
    }

    #[test]
    fn participant_list_parser_rejects_invalid_ids_with_line_number() {
        let error = parse_room_participant_list(
            "# participants\n@alice:example.org\nnot-a-matrix-id\n",
        ).expect_err("invalid ID must be rejected");
        assert!(format!("{error:#}").contains("line 3"));
    }

    #[test]
    fn participant_list_parser_rejects_empty_files() {
        assert!(parse_room_participant_list("# no participants yet\n\n").is_err());
    }

    fn announcement(user_id: &str, peer_id: &str) -> VerifiedAnnouncement {
        VerifiedAnnouncement {
            matrix_user_id: user_id.to_owned(),
            peer_id: peer_id.to_owned(),
            kind: AnnouncementKind::Announce,
            addresses: vec![format!("/ip4/127.0.0.1/tcp/4001/p2p/{peer_id}")],
            capabilities: vec!["kad".to_owned(), "file-transfer".to_owned()],
            issued_at: 1,
            expires_at: 901,
            relay_load: None,
            signed_announcement: String::new(),
        }
    }

    #[test]
    fn fallback_request_and_completion_control_messages_parse_only_valid_ids() {
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let request = format!("{}{}", super::P2P_FALLBACK_REQUEST_PREFIX, transfer_id);
        let completion = format!("{}{}", super::P2P_FALLBACK_COMPLETE_PREFIX, transfer_id);

        assert_eq!(super::parse_p2p_fallback_request(&request), Some(transfer_id.clone()));
        assert_eq!(super::parse_p2p_fallback_completion(&completion), Some(transfer_id));

        assert!(super::parse_p2p_fallback_request(
            &format!("{}not-a-uuid", super::P2P_FALLBACK_REQUEST_PREFIX),
        ).is_none());
        assert!(super::parse_p2p_fallback_completion(
            &format!("{}not-a-uuid", super::P2P_FALLBACK_COMPLETE_PREFIX),
        ).is_none());
    }

    #[test]
    fn fallback_member_validation_requires_local_membership_and_trust() {
        let mut members = vec![
            member("@me:example.org", true),
            member("@alice:example.org", true),
            member("@invited:example.org", false),
        ];
        assert!(validate_room_members_authorized(&members, Some("@me:example.org")).is_ok());

        members[0].membership = "left".to_owned();
        assert!(validate_room_members_authorized(&members, Some("@me:example.org")).is_err());
        members[0].membership = "joined".to_owned();

        members[1].trusted = false;
        assert!(validate_room_members_authorized(&members, Some("@me:example.org")).is_err());
        assert!(validate_room_members_authorized(&members, None).is_err());
    }

    #[test]
    fn maps_matrix_presence_without_conflating_unknown_with_offline() {
        assert_eq!(MemberPresence::from_matrix_state("online"), MemberPresence::Online);
        assert_eq!(MemberPresence::from_matrix_state("unavailable"), MemberPresence::Unavailable);
        assert_eq!(MemberPresence::from_matrix_state("offline"), MemberPresence::Offline);
        assert_eq!(MemberPresence::from_matrix_state("new-custom-state"), MemberPresence::Unknown);
    }

    #[test]
    fn pqc_recipient_selection_skips_missing_local_echo_but_keeps_secondary_local_devices() {
        let own_user = "@alice:example.org".to_owned();
        let remote_user = "@bob:example.org".to_owned();
        let local_peer = libp2p::PeerId::random().to_string();
        let secondary_local_peer = libp2p::PeerId::random().to_string();
        let remote_peer = libp2p::PeerId::random().to_string();
        let bundle = PqcPublicBundle {
            x25519_public: [7_u8; 32],
            ml_kem_public: vec![8_u8; 1_184],
        };
        let joined = HashSet::from([own_user.clone(), remote_user.clone()]);
        let peer_ids = HashMap::from([
            (own_user.clone(), HashSet::from([
                local_peer.clone(),
                secondary_local_peer.clone(),
            ])),
            (remote_user.clone(), HashSet::from([remote_peer.clone()])),
        ]);
        let keys = HashMap::from([
            (secondary_local_peer.clone(), bundle.clone()),
            (remote_peer.clone(), bundle.clone()),
        ]);

        let recipients = select_pqc_recipients(
            &joined,
            Some(&own_user),
            &peer_ids,
            &keys,
            &local_peer,
        ).expect("select remote and secondary local devices");

        assert_eq!(recipients.len(), 2);
        assert!(recipients.iter().any(|(peer, _)| peer == &secondary_local_peer));
        assert!(recipients.iter().any(|(peer, _)| peer == &remote_peer));
        assert!(!recipients.iter().any(|(peer, _)| peer == &local_peer));
    }

    #[test]
    fn pqc_recipient_selection_skips_only_a_missing_self_announcement() {
        let own_user = "@alice:example.org".to_owned();
        let remote_user = "@bob:example.org".to_owned();
        let remote_peer = libp2p::PeerId::random().to_string();
        let bundle = PqcPublicBundle {
            x25519_public: [3_u8; 32],
            ml_kem_public: vec![4_u8; 1_184],
        };
        let joined = HashSet::from([own_user.clone(), remote_user.clone()]);
        let peer_ids = HashMap::from([
            (remote_user.clone(), HashSet::from([remote_peer.clone()])),
        ]);
        let keys = HashMap::from([(remote_peer.clone(), bundle)]);

        let recipients = select_pqc_recipients(
            &joined,
            Some(&own_user),
            &peer_ids,
            &keys,
            "local-peer-not-yet-echoed",
        ).expect("skip missing own Matrix announcement");

        assert_eq!(recipients.len(), 1);
        assert_eq!(recipients[0].0, remote_peer);
    }

    #[test]
    fn pqc_recipient_selection_never_skips_a_missing_remote_room_member() {
        let own_user = "@alice:example.org".to_owned();
        let remote_user = "@bob:example.org".to_owned();
        let joined = HashSet::from([own_user.clone(), remote_user]);
        assert!(
            select_pqc_recipients(
                &joined,
                Some(&own_user),
                &HashMap::new(),
                &HashMap::new(),
                "local-peer",
            ).is_err(),
            "a remote joined member without an announcement must still fail closed",
        );
    }

    #[test]
    fn room_membership_revocation_withdraws_all_peer_ids_for_departed_user() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!room:example.org".to_owned()),
            joined_users: HashSet::from(["@alice:example.org".to_owned(), "@bob:example.org".to_owned()]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned(), "peer-b".to_owned()])),
                ("@bob:example.org".to_owned(), HashSet::from(["peer-c".to_owned()])),
            ]),
            latest_announcement_revision_by_user: HashMap::new(),
        }));

        let withdrawn = reconcile_room_peer_members(
            &tracker,
            "!room:example.org",
            &[member("@alice:example.org", true), member("@bob:example.org", false)],
        );
        let withdrawn_ids: HashSet<_> = withdrawn.into_iter().map(|record| record.peer_id).collect();
        assert_eq!(withdrawn_ids, HashSet::from(["peer-c".to_owned()]));
        assert_eq!(
            tracker.read().expect("tracker lock").peer_ids_by_user.keys().cloned().collect::<HashSet<_>>(),
            HashSet::from(["@alice:example.org".to_owned()])
        );
    }

    #[test]
    fn membership_event_withdraws_only_the_affected_users_peers() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!room:example.org".to_owned()),
            joined_users: HashSet::from([
                "@alice:example.org".to_owned(),
                "@bob:example.org".to_owned(),
            ]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned()])),
                ("@bob:example.org".to_owned(), HashSet::from(["peer-b".to_owned()])),
            ]),
            latest_announcement_revision_by_user: HashMap::new(),
        }));

        let withdrawn = reconcile_room_peer_membership_event(
            &tracker,
            "!room:example.org",
            "@bob:example.org",
            false,
        );

        assert_eq!(
            withdrawn.into_iter().map(|record| record.peer_id).collect::<HashSet<_>>(),
            HashSet::from(["peer-b".to_owned()])
        );
        let state = tracker.read().expect("tracker lock");
        assert_eq!(
            state.joined_users,
            HashSet::from(["@alice:example.org".to_owned()])
        );
        assert_eq!(
            state.peer_ids_by_user,
            HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned()])),
            ])
        );
    }

    #[test]
    fn join_membership_event_adds_only_that_user_without_withdrawing_peers() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!room:example.org".to_owned()),
            joined_users: HashSet::from(["@alice:example.org".to_owned()]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned()])),
            ]),
            latest_announcement_revision_by_user: HashMap::new(),
        }));

        let withdrawn = reconcile_room_peer_membership_event(
            &tracker,
            "!room:example.org",
            "@bob:example.org",
            true,
        );

        assert!(withdrawn.is_empty());
        let state = tracker.read().expect("tracker lock");
        assert!(state.joined_users.contains("@alice:example.org"));
        assert!(state.joined_users.contains("@bob:example.org"));
        assert!(state.peer_ids_by_user.contains_key("@alice:example.org"));
    }

    #[test]
    fn stale_membership_event_from_another_room_cannot_revoke_current_peers() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!current:example.org".to_owned()),
            joined_users: HashSet::from(["@alice:example.org".to_owned()]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned()])),
            ]),
            latest_announcement_revision_by_user: HashMap::new(),
        }));

        let withdrawn = reconcile_room_peer_membership_event(
            &tracker,
            "!previous:example.org",
            "@alice:example.org",
            false,
        );

        assert!(withdrawn.is_empty());
        let state = tracker.read().expect("tracker lock");
        assert!(state.joined_users.contains("@alice:example.org"));
        assert!(state.peer_ids_by_user.contains_key("@alice:example.org"));
    }

    #[test]
    fn switching_rooms_withdraws_every_peer_from_the_previous_room() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!old:example.org".to_owned()),
            joined_users: HashSet::from(["@alice:example.org".to_owned()]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned(), "peer-b".to_owned()])),
            ]),
            latest_announcement_revision_by_user: HashMap::new(),
        }));

        let withdrawn = reconcile_room_peer_members(
            &tracker,
            "!new:example.org",
            &[member("@alice:example.org", true)],
        );
        let withdrawn_ids: HashSet<_> = withdrawn.into_iter().map(|record| record.peer_id).collect();
        assert_eq!(withdrawn_ids, HashSet::from(["peer-a".to_owned(), "peer-b".to_owned()]));
        let state = tracker.read().expect("tracker lock");
        assert_eq!(state.room_id.as_deref(), Some("!new:example.org"));
        assert!(state.peer_ids_by_user.is_empty());
    }

    #[test]
    fn peer_events_are_accepted_only_for_a_joined_user_in_the_selected_room() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!room:example.org".to_owned()),
            joined_users: HashSet::from(["@alice:example.org".to_owned()]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::new(),
            latest_announcement_revision_by_user: HashMap::new(),
        }));
        let mut record = announcement("@alice:example.org", "peer-a");
        record_room_peer_announcement(&tracker, "!other:example.org", &record);
        record_room_peer_announcement(&tracker, "!room:example.org", &record);
        record.matrix_user_id = "@mallory:example.org".to_owned();
        record_room_peer_announcement(&tracker, "!room:example.org", &record);

        assert_eq!(
            tracker.read().expect("tracker lock").peer_ids_by_user,
            HashMap::from([("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned()]))])
        );
    }

    #[test]
    fn signed_sequence_orders_same_second_room_events() {
        let room = "!room:example.org";
        let user = "@alice:example.org";
        let key = libp2p::identity::Keypair::generate_ed25519();
        let peer = key.public().to_peer_id();
        let address = format!("/ip4/127.0.0.1/tcp/4001/p2p/{peer}");
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some(room.into()), joined_users: HashSet::from([user.into()]),
            ..Default::default()
        }));
        let signed = |kind, routes, sequence| {
            let body = crate::discovery::create_announcement_with_pqc_and_relay_load_sequence(
                &key, user, kind, routes, false, None, None, sequence,
            ).unwrap();
            crate::discovery::verify_announcement_details(&body, user).unwrap()
        };
        let older = signed("announce", vec![address.clone()], 10);
        let withdrawal = signed("withdraw", vec![], 11);
        let newer = signed("announce", vec![address], 12);
        assert!(record_room_peer_announcement(&tracker, room, &withdrawal));
        assert!(!record_room_peer_announcement(&tracker, room, &older));
        assert!(record_room_peer_announcement(&tracker, room, &newer));
    }

    #[test]
    fn mobile_discovery_replay_preserves_keys_until_withdrawal() {
        let room = "!room:example.org";
        let user = "@alice:example.org";
        let key = libp2p::identity::Keypair::generate_ed25519();
        let pqc = crate::pqc::PqcIdentity::generate().unwrap();
        let peer = key.public().to_peer_id().to_string();
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some(room.into()), joined_users: HashSet::from([user.into()]),
            ..Default::default()
        }));
        let signed = |kind, routes, sequence| {
            let body = crate::discovery::create_announcement_with_pqc_and_relay_load_sequence(
                &key, user, kind, routes, false, None, Some(&pqc.announcement_capability()), sequence,
            ).unwrap();
            crate::discovery::verify_announcement_details(&body, user).unwrap()
        };
        let admission = signed("admission", vec![], 1);
        let routes = vec![format!("/ip4/203.0.113.42/tcp/4001/p2p/{peer}")];
        let direct = signed("announce", routes.clone(), 2);
        let lost = signed("admission", vec![], 3);
        let restored = signed("announce", routes, 4);
        for event in [&admission, &direct, &lost, &restored] {
            assert!(record_room_peer_announcement(&tracker, room, event));
            let state = tracker.read().unwrap();
            assert!(state.peer_ids_by_user[user].contains(&peer));
            assert_eq!(state.pqc_public_keys_by_peer[&peer], pqc.public_bundle());
        }
        assert!(!record_room_peer_announcement(&tracker, room, &lost));
        assert!(record_room_peer_announcement(&tracker, room, &signed("withdraw", vec![], 5)));
        assert!(!record_room_peer_announcement(&tracker, room, &restored));
        assert!(!tracker.read().unwrap().pqc_public_keys_by_peer.contains_key(&peer));
    }

    #[test]
    fn delayed_signed_withdrawal_cannot_evict_a_newer_peer_announcement() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!room:example.org".to_owned()),
            joined_users: HashSet::from(["@alice:example.org".to_owned()]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned()])),
            ]),
            latest_announcement_revision_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashMap::from([("peer-a".to_owned(), 20_000_000_000)])),
            ]),
        }));

        let mut delayed_withdrawal = announcement("@alice:example.org", "peer-a");
        delayed_withdrawal.kind = AnnouncementKind::Withdraw;
        delayed_withdrawal.addresses.clear();
        delayed_withdrawal.issued_at = 10;
        delayed_withdrawal.expires_at = 910;

        assert!(!record_room_peer_announcement(
            &tracker, "!room:example.org", &delayed_withdrawal,
        ));
        let state = tracker.read().expect("tracker lock");
        assert!(state.peer_ids_by_user["@alice:example.org"].contains("peer-a"));
        assert_eq!(
            state.latest_announcement_revision_by_user["@alice:example.org"]["peer-a"],
            20_000_000_000,
        );
    }

    #[test]
    fn signed_withdrawal_tombstone_rejects_later_delivery_of_an_older_announce() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!room:example.org".to_owned()),
            joined_users: HashSet::from(["@alice:example.org".to_owned()]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned()])),
            ]),
            latest_announcement_revision_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashMap::from([("peer-a".to_owned(), 20_000_000_000)])),
            ]),
        }));

        let mut withdrawal = announcement("@alice:example.org", "peer-a");
        withdrawal.kind = AnnouncementKind::Withdraw;
        withdrawal.addresses.clear();
        withdrawal.issued_at = 30;
        withdrawal.expires_at = 930;
        assert!(record_room_peer_announcement(&tracker, "!room:example.org", &withdrawal));

        let mut delayed_announce = announcement("@alice:example.org", "peer-a");
        delayed_announce.issued_at = 25;
        delayed_announce.expires_at = 925;
        assert!(!record_room_peer_announcement(&tracker, "!room:example.org", &delayed_announce));

        let state = tracker.read().expect("tracker lock");
        assert!(!state.peer_ids_by_user.get("@alice:example.org")
            .is_some_and(|peer_ids| peer_ids.contains("peer-a")));
        assert_eq!(
            state.latest_announcement_revision_by_user["@alice:example.org"]["peer-a"],
            30_000_000_000,
        );
    }

    #[test]
    fn membership_withdrawal_is_not_blocked_by_signed_announcement_tombstones() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!room:example.org".to_owned()),
            joined_users: HashSet::from(["@alice:example.org".to_owned()]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned()])),
            ]),
            latest_announcement_revision_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashMap::from([("peer-a".to_owned(), 100)])),
            ]),
        }));

        let withdrawal = VerifiedAnnouncement::membership_withdrawal(
            "@alice:example.org".to_owned(),
            "peer-a".to_owned(),
        );
        assert!(record_room_peer_announcement(&tracker, "!room:example.org", &withdrawal));
        let state = tracker.read().expect("tracker lock");
        assert!(!state.peer_ids_by_user.get("@alice:example.org")
            .is_some_and(|peer_ids| peer_ids.contains("peer-a")));
        assert!(!state.latest_announcement_revision_by_user
            .get("@alice:example.org")
            .is_some_and(|peers| peers.contains_key("peer-a")));
    }

    #[test]
    fn signed_withdrawal_removes_only_the_announced_peer() {
        let tracker = Arc::new(RwLock::new(RoomPeerTracker {
            room_id: Some("!room:example.org".to_owned()),
            joined_users: HashSet::from(["@alice:example.org".to_owned()]),
            pqc_public_keys_by_peer: HashMap::new(),
            peer_ids_by_user: HashMap::from([
                ("@alice:example.org".to_owned(), HashSet::from(["peer-a".to_owned(), "peer-b".to_owned()])),
            ]),
            latest_announcement_revision_by_user: HashMap::new(),
        }));
        let mut withdrawal = announcement("@alice:example.org", "peer-a");
        withdrawal.kind = AnnouncementKind::Withdraw;
        withdrawal.addresses.clear();
        record_room_peer_announcement(&tracker, "!room:example.org", &withdrawal);
        assert_eq!(
            tracker.read().expect("tracker lock").peer_ids_by_user["@alice:example.org"],
            HashSet::from(["peer-b".to_owned()])
        );
    }
}

#[cfg(test)]
mod session_restore_tests {
    #[test]
    fn android_room_hints_are_account_and_room_bound() {
        let room = super::RoomId::parse("!room:example.org").unwrap();
        let hint = "adda2e559320e9c930067f20d9eefbbfd3734cbf86ea5696bb7e1e30738b7e04";
        assert!(super::matches_room_hint("@alice:example.org", &room, hint));
        assert!(!super::matches_room_hint("@bob:example.org", &room, hint));
        assert!(!super::matches_room_hint("@alice:example.org", &room, ""));
    }

    use super::read_saved_session;

    #[tokio::test]
    async fn only_absent_session_allows_fresh_login() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("matrix-session.json");
        assert!(read_saved_session(&path).await?.is_none());
        tokio::fs::write(&path, b"{").await?;
        assert!(read_saved_session(&path).await.is_err());
        assert_eq!(tokio::fs::read(&path).await?, b"{");
        assert!(read_saved_session(root.path()).await.is_err());
        Ok(())
    }
}
