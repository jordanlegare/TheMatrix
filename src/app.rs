use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use iced::{
    Element, Event, Length, Subscription, Task, event, window,
    widget::{
        button, checkbox, column, container, opaque, progress_bar, row, scrollable,
        space, stack, text, text_input,
    },
};
use tokio::sync::{broadcast, watch};

const MAX_AUTOMATIC_PROVIDER_SEARCHES: usize = 32;
const MAX_EVENT_LOG_ENTRIES: usize = 2_000;

use crate::{
    dht::{DhtHandle, PeerHealth, PeerHealthStatus, RemoteRecipientProgress, RoomSeededFile},
    matrix::{
        InviteBatchResult, InviteStatus, MatrixController, MemberPresence, RoomFileOffer,
        RoomMemberInfo, RoomPeerInfo, RoomSnapshot, RoomTimelineContent, RoomTimelineEntry,
        RoomUpdate, parse_room_participant_list,
    },
    torrent::{TorrentJob, TorrentManager},
    transfer::{FileOffer, TransferDirection, TransferPhase, TransferProgress},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modal {
    None,
    ConfirmInvite,
    ConfirmShare,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComposerPopup {
    None,
    File,
    Invite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberSort {
    Name,
    Presence,
    Membership,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    Login,
    RoomPicker,
    Chat,
    Alert,
    Network,
    Downloads,
    Swarm,
}

#[derive(Debug, Clone)]
pub enum Message {
    Ui(window::Id, Box<Message>),
    WindowOpened {
        id: window::Id,
        kind: WindowKind,
        close_after: Option<window::Id>,
    },
    WindowClosed(window::Id),
    FileHovered(window::Id, PathBuf),
    FileDropped(window::Id, PathBuf),
    FilesHoveredLeft(window::Id),
    CloseAlert,
    OpenLog,
    OpenNetwork,
    CloseNetwork,
    OpenDownloads,
    CloseDownloads,
    OpenSwarm,
    CloseSwarm,
    SwarmSearchChanged(String),
    ToggleDownloadsFullscreen,
    SearchProviders(String),
    RequestDownload(String),
    RetryDownload(String),
    CancelDownload(String),
    DownloadCancelled { transfer_id: String, result: Result<bool, String> },
    StopSeeding(String),
    ProviderSearchQueued(Result<(), String>),
    RoomSeedInventoryRefreshFinished(Result<(), String>),
    DownloadRequested(Result<(), String>),
    SeedingStopped { transfer_id: String, result: Result<bool, String> },
    SelectPeer(String),
    BlockPeer(String),
    PeerBlockUpdated(Result<(String, bool), String>),
    BootstrapAddressInputChanged(String),
    AddBootstrapAddress,
    BootstrapAddressAdded(Result<String, String>),
    ExportDiagnostics,
    ExportRoomParticipants,
    RoomParticipantsExported(Result<(String, Vec<String>), String>),
    ImportRoomParticipants,
    RestoreInvitesFinished(Result<(InviteBatchResult, Option<String>), String>),
    ToggleFilePopup,
    ToggleInvitePopup,
    CloseComposerPopup,
    MemberSearchChanged(String),
    MemberSortChanged(MemberSort),
    HomeserverChanged(String),
    UsernameChanged(String),
    PasswordChanged(String),
    RoomIdChanged(String),
    RoomIdCopyFieldChanged(String),
    UserIdChanged(String),
    FilePathChanged(String),
    BootstrapAddressCopyFieldChanged(String),
    ChatDraftChanged(String),
    Connect,
    StartOfflineP2p,
    DhtDetached(Result<(), String>),
    DhtAttached(Result<(), String>),
    RoomPeerAnnouncementPublished(Result<(), String>),
    Connected(Result<MatrixController, String>),
    CreateRoom,
    RoomCreated(Result<String, String>),
    JoinRoom,
    RoomJoined(Result<(), String>),
    RoomSnapshotLoaded(Result<RoomSnapshot, String>),
    PollRoomUpdates,
    SendChat,
    ChatSent { body: String, result: Result<(), String> },
    AutoDownloadChanged(bool),
    AutoDownloadSaved(Result<bool, String>),
    RelayModeChanged(bool),
    RelayOnlyModeChanged(bool),
    RelayOnlyModeApplied { enabled: bool, result: Result<(), String> },
    AuthorizeOnly,
    Authorized(Result<String, String>),
    InviteClicked,
    ConfirmInvite,
    InviteFinished(Result<String, String>),
    PickFile,
    ImportTorrent,
    TorrentImported(Result<TorrentJob, String>),
    ShareClicked,
    ConfirmShare,
    ShareFinished(Result<String, String>),
    DhtStarted(Result<DhtHandle, String>),
    ShutdownFinished(Result<(), String>),
    CloseModal,
}

pub struct App {
    homeserver: String,
    username: String,
    password: String,
    room_id: String,
    room_id_copy_field: String,
    user_id: String,
    file_path: String,
    bootstrap_address_copy_field: String,
    bootstrap_address_input: String,
    selected_peer_id: String,
    blocked_peer_ids: HashSet<String>,
    peer_capabilities_by_id: HashMap<String, Vec<String>>,
    chat_draft: String,
    room_members: Vec<RoomMemberInfo>,
    member_search: String,
    member_sort: MemberSort,
    peer_ids_by_user: HashMap<String, HashSet<String>>,
    connected_peer_ids: HashSet<String>,
    peer_connection_details: HashMap<String, (bool, u64)>,
    peer_health: HashMap<String, PeerHealth>,
    room_timeline: Vec<RoomTimelineEntry>,
    peer_offers: Vec<RoomFileOffer>,
    provider_peers_by_transfer: HashMap<String, Vec<String>>,
    room_events: Option<broadcast::Receiver<RoomUpdate>>,
    matrix: Option<MatrixController>,
    dht: Option<DhtHandle>,
    dht_errors: Option<watch::Receiver<Option<String>>>,
    bootstrap_address_updates: Option<watch::Receiver<Option<String>>>,
    dht_download_updates: Option<broadcast::Receiver<String>>,
    matrix_transfer_updates: Option<broadcast::Receiver<TransferProgress>>,
    dht_transfer_updates: Option<broadcast::Receiver<TransferProgress>>,
    remote_recipient_updates: Option<broadcast::Receiver<RemoteRecipientProgress>>,
    remote_recipient_progress: Vec<RemoteRecipientProgress>,
    transfer_queue: Vec<TransferProgress>,
    torrent_manager: Option<TorrentManager>,
    torrent_jobs: Vec<TorrentJob>,
    stopping_seed_ids: HashSet<String>,
    drag_drop_hovered: bool,
    dht_error_reported: bool,
    auto_download: bool,
    relay_mode: bool,
    relay_only_mode: bool,
    modal: Modal,
    composer_popup: ComposerPopup,
    event_log: Vec<String>,
    _status: String,
    busy: bool,
    windows: BTreeMap<window::Id, WindowKind>,
    login_window: Option<window::Id>,
    room_picker_window: Option<window::Id>,
    chat_window: Option<window::Id>,
    alert_window: Option<window::Id>,
    network_window: Option<window::Id>,
    downloads_window: Option<window::Id>,
    swarm_window: Option<window::Id>,
    swarm_search: String,
    downloads_fullscreen: bool,
    transfer_started_at: HashMap<String, (Instant, u64)>,
    dht_starting: bool,
    dht_offline: bool,
    dht_attaching: bool,
    room_transition_pending: bool,
    room_selection_changed: bool,
    shutting_down: bool,
}

impl Default for App {
    fn default() -> Self {
        Self {
            homeserver: "https://matrix.org".to_owned(),
            username: String::new(),
            password: String::new(),
            room_id: String::new(),
            room_id_copy_field: String::new(),
            user_id: String::new(),
            file_path: String::new(),
            bootstrap_address_copy_field: String::new(),
            bootstrap_address_input: String::new(),
            selected_peer_id: String::new(),
            blocked_peer_ids: HashSet::new(),
            peer_capabilities_by_id: HashMap::new(),
            chat_draft: String::new(),
            room_members: Vec::new(),
            member_search: String::new(),
            member_sort: MemberSort::Name,
            peer_ids_by_user: HashMap::new(),
            connected_peer_ids: HashSet::new(),
            peer_connection_details: HashMap::new(),
            peer_health: HashMap::new(),
            room_timeline: Vec::new(),
            peer_offers: Vec::new(),
            provider_peers_by_transfer: HashMap::new(),
            room_events: None,
            matrix: None,
            dht: None,
            dht_errors: None,
            bootstrap_address_updates: None,
            dht_download_updates: None,
            matrix_transfer_updates: None,
            dht_transfer_updates: None,
            remote_recipient_updates: None,
            remote_recipient_progress: Vec::new(),
            transfer_queue: Vec::new(),
            torrent_manager: None,
            torrent_jobs: Vec::new(),
            stopping_seed_ids: HashSet::new(),
            drag_drop_hovered: false,
            dht_error_reported: false,
            auto_download: false,
            relay_mode: crate::config::current().relay.server_enabled,
            relay_only_mode: crate::config::relay_only_mode_enabled(),
            modal: Modal::None,
            composer_popup: ComposerPopup::None,
            event_log: vec!["Application started. Sign in to connect to Matrix.".to_owned()],
            _status: "Not connected. Sign in to a Matrix account to begin.".to_owned(),
            busy: false,
            windows: BTreeMap::new(),
            login_window: None,
            room_picker_window: None,
            chat_window: None,
            alert_window: None,
            network_window: None,
            downloads_window: None,
            swarm_window: None,
            swarm_search: String::new(),
            downloads_fullscreen: false,
            transfer_started_at: HashMap::new(),
            dht_starting: false,
            dht_offline: false,
            dht_attaching: false,
            room_transition_pending: false,
            room_selection_changed: false,
            shutting_down: false,
        }
    }
}

const LIVE_NETWORK_REFRESH_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(200);

fn should_poll_live_updates(
    matrix_connected: bool,
    dht_running: bool,
    network_window_open: bool,
) -> bool {
    matrix_connected || dht_running || network_window_open
}

pub fn subscription(state: &App) -> Subscription<Message> {
    let mut subscriptions = vec![
        window::close_events().map(Message::WindowClosed),
        event::listen_with(file_drop_event),
    ];
    if should_poll_live_updates(
        state.matrix.is_some(),
        state.dht.is_some(),
        state.network_window.is_some(),
    ) {
        // Drain Matrix and P2P update channels so open windows repaint while
        // network, peer-announcement, and transfer state changes.
        subscriptions.push(
            iced::time::every(LIVE_NETWORK_REFRESH_INTERVAL)
                .map(|_| Message::PollRoomUpdates),
        );
    }
    Subscription::batch(subscriptions)
}

impl App {
    pub fn new() -> (Self, Task<Message>) {
        let state = Self::default();
        let task = open_window(WindowKind::Login, None);
        (state, task)
    }

    fn set_status(&mut self, message: impl Into<String>) {
        let message = message.into();
        self._status = message.clone();
        self.record_event(message);
    }

    fn record_event(&mut self, message: String) {
        self.event_log.push(message);
        if self.event_log.len() > MAX_EVENT_LOG_ENTRIES {
            let excess = self.event_log.len() - MAX_EVENT_LOG_ENTRIES;
            self.event_log.drain(0..excess);
        }
    }
}

fn file_drop_event(event: Event, _status: event::Status, id: window::Id) -> Option<Message> {
    match event {
        Event::Window(window::Event::FileHovered(path)) => Some(Message::FileHovered(id, path)),
        Event::Window(window::Event::FileDropped(path)) => Some(Message::FileDropped(id, path)),
        Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FilesHoveredLeft(id)),
        _ => None,
    }
}

pub fn title(state: &App, id: window::Id) -> String {
    match state.windows.get(&id) {
        Some(WindowKind::Login) => "TheMatrix — Sign in".to_owned(),
        Some(WindowKind::RoomPicker) => "TheMatrix — Create or join a room".to_owned(),
        Some(WindowKind::Chat) => "TheMatrix — Encrypted room".to_owned(),
        Some(WindowKind::Alert) => "TheMatrix — Activity log".to_owned(),
        Some(WindowKind::Network) => "TheMatrix — Network".to_owned(),
        Some(WindowKind::Downloads) => "TheMatrix — Downloads".to_owned(),
        Some(WindowKind::Swarm) => "TheMatrix — Room swarm".to_owned(),
        None => "TheMatrix".to_owned(),
    }
}

pub fn theme(_state: &App, _id: window::Id) -> iced::Theme {
    iced::Theme::TokyoNight
}

pub fn update(state: &mut App, message: Message) -> Task<Message> {
    match message {
        Message::Ui(_window, message) => update_action(state, *message),
        Message::WindowOpened { id, kind, close_after } => {
            state.windows.insert(id, kind);
            match kind {
                WindowKind::Login => state.login_window = Some(id),
                WindowKind::RoomPicker => state.room_picker_window = Some(id),
                WindowKind::Chat => state.chat_window = Some(id),
                WindowKind::Alert => state.alert_window = Some(id),
                WindowKind::Network => state.network_window = Some(id),
                WindowKind::Downloads => {
                    state.downloads_window = Some(id);
                    state.downloads_fullscreen = false;
                }
                WindowKind::Swarm => state.swarm_window = Some(id),
            }
            let close_task = if let Some(previous_window) = close_after {
                window::close(previous_window)
            } else {
                Task::none()
            };
            if kind == WindowKind::RoomPicker
                && let Some(controller) = state.matrix.as_ref()
                && let Some(room_id) = controller.active_room_id()
                && state.room_id_copy_field != room_id
            {
                // A pending invite may have arrived before the room-picker window
                // finished opening. Select the already-joined room and go straight
                // to its encrypted chat instead of asking the user to join manually.
                state.room_id = room_id.clone();
                state.room_id_copy_field = room_id;
                state.room_selection_changed = true;
                state.set_status("Automatically accepted a Matrix room invitation.".to_owned());
                return Task::batch(vec![close_task, load_room_snapshot(state)]);
            }
            if kind == WindowKind::Swarm
                && let Some(dht) = state.dht.clone()
            {
                return Task::batch(vec![
                    close_task,
                    Task::perform(
                        async move { dht.refresh_room_seed_inventory().await.map_err(|error| format!("{error:#}")) },
                        Message::RoomSeedInventoryRefreshFinished,
                    ),
                ]);
            }
            if kind == WindowKind::Downloads
                && let Some(dht) = state.dht.clone()
            {
                return Task::batch(vec![
                    close_task,
                    Task::batch(provider_discovery_tasks(dht, p2p_offers(state))),
                ]);
            }
            close_task
        }
        Message::WindowClosed(id) => {
            let closed_kind = state.windows.remove(&id);
            tracing::info!(
                ?closed_kind,
                remaining_window_count = state.windows.len(),
                remaining_window_kinds = ?state.windows.values().collect::<Vec<_>>(),
                "application window closed"
            );
            if state.login_window == Some(id) { state.login_window = None; }
            if state.room_picker_window == Some(id) { state.room_picker_window = None; }
            if state.chat_window == Some(id) { state.chat_window = None; }
            if state.alert_window == Some(id) {
                state.alert_window = None;
            }
            if state.network_window == Some(id) { state.network_window = None; }
            if state.downloads_window == Some(id) {
                state.downloads_window = None;
                state.downloads_fullscreen = false;
            }
            if state.swarm_window == Some(id) { state.swarm_window = None; }
            if state.windows.is_empty() {
                tracing::warn!(
                    shutting_down = state.shutting_down,
                    "no application windows remain; beginning network shutdown"
                );
                begin_shutdown(state)
            } else {
                Task::none()
            }
        }
        Message::FileHovered(id, _path) => {
            if state.chat_window == Some(id) {
                state.drag_drop_hovered = true;
            }
            Task::none()
        }
        Message::FileDropped(id, path) => {
            if state.chat_window == Some(id) {
                state.drag_drop_hovered = false;
                state.file_path = path.display().to_string();
                state.composer_popup = ComposerPopup::File;
                state.set_status(format!("Added {} from drag and drop.", path.display()));
            }
            Task::none()
        }
        Message::FilesHoveredLeft(id) => {
            if state.chat_window == Some(id) {
                state.drag_drop_hovered = false;
            }
            Task::none()
        }
        Message::ShutdownFinished(result) => {
            if let Err(error) = result {
                tracing::warn!(%error, "application shutdown completed with Matrix cleanup errors");
            }
            iced::exit()
        }
        Message::CloseAlert => {
            if let Some(alert_window) = state.alert_window {
                window::close(alert_window)
            } else {
                Task::none()
            }
        }
        other => update_action(state, other),
    }
}

fn update_action(state: &mut App, message: Message) -> Task<Message> {
    match message {
        Message::OpenNetwork => {
            if state.network_window.is_none() { return open_window(WindowKind::Network, None); }
        }
        Message::CloseNetwork => {
            if let Some(id) = state.network_window { return window::close(id); }
        }
        Message::OpenDownloads => {
            let mut tasks = Vec::new();
            if state.downloads_window.is_none() {
                tasks.push(open_window(WindowKind::Downloads, None));
            }
            if let Some(dht) = state.dht.clone() {
                tasks.extend(provider_discovery_tasks(dht, p2p_offers(state)));
            } else {
                state.set_status("Kademlia is not running; peer availability appears after P2P connects.".to_owned());
            }
            return Task::batch(tasks);
        }
        Message::CloseDownloads => {
            if let Some(id) = state.downloads_window { return window::close(id); }
        }
        Message::OpenSwarm => {
            let mut tasks = Vec::new();
            let already_open = state.swarm_window.is_some();
            if !already_open {
                tasks.push(open_window(WindowKind::Swarm, None));
            }
            // Refresh on both first-open and subsequent visits. Offline DHT
            // mode uses only the persisted, previously verified selected-room set.
            if let Some(dht) = state.dht.clone() {
                tasks.push(Task::perform(
                    async move { dht.refresh_room_seed_inventory().await.map_err(|error| format!("{error:#}")) },
                    Message::RoomSeedInventoryRefreshFinished,
                ));
            } else {
                state.set_status("P2P is not running; start offline P2P to browse the last room's cached live seed inventory.".to_owned());
            }
            return Task::batch(tasks);
        }
        Message::CloseSwarm => {
            if let Some(id) = state.swarm_window { return window::close(id); }
        }
        Message::SwarmSearchChanged(query) => state.swarm_search = query,
        Message::ToggleDownloadsFullscreen => {
            if let Some(id) = state.downloads_window {
                state.downloads_fullscreen = !state.downloads_fullscreen;
                let mode = if state.downloads_fullscreen { window::Mode::Fullscreen } else { window::Mode::Windowed };
                return window::set_mode(id, mode);
            }
        }
        Message::SearchProviders(transfer_id) => {
            let Some(dht) = state.dht.clone() else {
                state.set_status("Kademlia is not running; connect to P2P before searching for providers.".to_owned());
                return Task::none();
            };
            let Some(offer) = swarm_offer_for_transfer(state, &transfer_id)
                .or_else(|| p2p_offer_for_transfer(state, &transfer_id))
            else {
                state.set_status("This item is not a live P2P seed or a room-shared P2P offer.".to_owned());
                return Task::none();
            };
            return Task::perform(
                async move { dht.discover_providers(offer).await.map_err(|error| format!("{error:#}")) },
                Message::ProviderSearchQueued,
            );
        }
        Message::CancelDownload(transfer_id) => {
            let Some(dht) = state.dht.clone() else {
                state.set_status("P2P is not running; no download can be cancelled.".to_owned());
                return Task::none();
            };
            return Task::perform(async move {
                let result = dht.cancel_download(transfer_id.clone())
                    .await.map_err(|error| format!("{error:#}"));
                (transfer_id, result)
            }, |(transfer_id, result)| Message::DownloadCancelled { transfer_id, result });
        }
        Message::DownloadCancelled { transfer_id, result } => match result {
            Ok(true) => state.set_status(format!("Download cancelled. Verified partial chunks for {transfer_id} were retained for retry.")),
            Ok(false) => state.set_status("That download is no longer active.".to_owned()),
            Err(error) => return show_alert(state, "Could not cancel download", &error),
        },
        Message::RequestDownload(transfer_id) | Message::RetryDownload(transfer_id) => {
            let Some(dht) = state.dht.clone() else {
                state.set_status("Kademlia is not running; connect to P2P before downloading.".to_owned());
                return Task::none();
            };
            let swarm_seed = swarm_seed_for_transfer(state, &transfer_id);
            let offer = swarm_seed.as_ref().map(|seed| seed.offer.clone())
                .or_else(|| p2p_offer_for_transfer(state, &transfer_id));
            let Some(offer) = offer else {
                state.set_status("This item is not a live P2P seed or a room-shared P2P offer.".to_owned());
                return Task::none();
            };
            let room_seed_providers = swarm_seed
                .map(|seed| seed.provider_peer_ids);
            let room_id = state.room_id.clone();
            return Task::perform(
                async move {
                    let result = if let Some(provider_peer_ids) = room_seed_providers {
                        dht.download_offer_from_room_peers(
                            offer,
                            room_id,
                            provider_peer_ids,
                        ).await
                    } else {
                        dht.download_offer(offer).await
                    };
                    result.map_err(|error| format!("{error:#}"))
                },
                Message::DownloadRequested,
            );
        }
        Message::ProviderSearchQueued(result) => {
            if let Err(error) = result {
                return show_alert(state, "Could not search for file providers", &error);
            }
        }
        Message::RoomSeedInventoryRefreshFinished(result) => {
            if let Err(error) = result {
                return show_alert(state, "Could not refresh the live room seed inventory", &error);
            }
        }
        Message::DownloadRequested(result) => match result {
            Ok(()) => state.set_status("Download requested. Searching advertised peers…".to_owned()),
            Err(error) => return show_alert(state, "Could not start download", &error),
        },
        Message::StopSeeding(transfer_id) => {
            let Some(dht) = state.dht.clone() else {
                state.set_status("P2P is not running; no local seeds can be changed.".to_owned());
                return Task::none();
            };
            if !state.stopping_seed_ids.insert(transfer_id.clone()) {
                return Task::none();
            }
            return Task::perform(async move {
                let result = dht.stop_seeding(transfer_id.clone())
                    .await.map_err(|error| format!("{error:#}"));
                (transfer_id, result)
            }, |(transfer_id, result)| Message::SeedingStopped { transfer_id, result });
        }
        Message::SeedingStopped { transfer_id, result } => {
            state.stopping_seed_ids.remove(&transfer_id);
            match result {
                Ok(true) => {
                    let cancelled_upload = if let Some(progress) = state.transfer_queue.iter_mut().rev().find(|progress| {
                        progress.transfer_id == transfer_id
                            && progress.direction == TransferDirection::Outgoing
                            && progress.phase != TransferPhase::Complete
                    }) {
                        progress.phase = TransferPhase::Cancelled;
                        true
                    } else {
                        false
                    };
                    if cancelled_upload {
                        state.set_status(
                            "Outgoing P2P upload cancelled. The local source file remains untouched.".to_owned()
                        );
                    } else {
                        state.set_status(
                            "Stopped seeding this download. The plaintext file remains in your Downloads folder.".to_owned()
                        );
                    }
                }
                Ok(false) => state.set_status(
                    "This download is no longer registered as a local seed.".to_owned()
                ),
                Err(error) => return show_alert(state, "Could not stop seeding this download", &error),
            }
        }
        Message::SelectPeer(peer_id) => state.selected_peer_id = peer_id,
        Message::BootstrapAddressInputChanged(value) => state.bootstrap_address_input = value,
        Message::AddBootstrapAddress => {
            let Some(dht) = state.dht.clone() else {
                state.set_status("Kademlia is not running; join an encrypted room first.".to_owned());
                return Task::none();
            };
            let address = state.bootstrap_address_input.trim().to_owned();
            if address.is_empty() { return Task::none(); }
            return Task::perform(async move {
                dht.add_bootstrap_address(address.clone()).await
                    .map(|_| address.clone()).map_err(|error| format!("{error:#}"))
            }, Message::BootstrapAddressAdded);
        }
        Message::BootstrapAddressAdded(result) => match result {
            Ok(address) => {
                state.bootstrap_address_input.clear();
                state.set_status(format!("Added bootstrap peer: {address}"));
            }
            Err(error) => return show_alert(state, "Could not add bootstrap peer", &error),
        },
        Message::BlockPeer(peer_id) => {
            let Some(dht) = state.dht.clone() else {
                state.set_status("Kademlia is not running.".to_owned());
                return Task::none();
            };
            let blocked = !state.blocked_peer_ids.contains(&peer_id);
            return Task::perform(async move {
                dht.set_peer_blocked(peer_id.clone(), blocked).await
                    .map(|_| (peer_id, blocked)).map_err(|error| format!("{error:#}"))
            }, Message::PeerBlockUpdated);
        }
        Message::PeerBlockUpdated(result) => match result {
            Ok((peer_id, blocked)) => {
                if blocked {
                    state.blocked_peer_ids.insert(peer_id.clone());
                    state.set_status(format!("Blocked peer {peer_id}; future dials will be suppressed."));
                } else {
                    state.blocked_peer_ids.remove(&peer_id);
                    state.set_status(format!("Unblocked peer {peer_id}; it can be rediscovered."));
                }
                if state.downloads_window.is_some()
                    && let Some(dht) = state.dht.clone()
                {
                    // Blocking retires in-flight discovery queries and removes that
                    // peer from active source sets; refresh current offer cards against
                    // the updated local trust list. Unblocking can restore availability.
                    return Task::batch(provider_discovery_tasks(dht, p2p_offers(state)));
                }
            }
            Err(error) => return show_alert(state, "Could not update peer trust", &error),
        },
        Message::ExportDiagnostics => {
            let diagnostics = diagnostics_report(state);
            if let Some(path) = rfd::FileDialog::new()
                .set_file_name("thematrix-diagnostics.txt")
                .save_file()
            {
                match std::fs::write(&path, diagnostics) {
                    Ok(()) => state.set_status(format!("Diagnostics exported to {}.", path.display())),
                    Err(error) => return show_alert(state, "Diagnostics export failed", &error.to_string()),
                }
            }
        }
        Message::ExportRoomParticipants => {
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix and select a room first.".to_owned());
                return Task::none();
            };
            state.busy = true;
            state.set_status("Refreshing the selected Matrix room membership…".to_owned());
            return Task::perform(
                async move {
                    controller.export_room_participants().await
                        .map_err(|error| format!("{error:#}"))
                },
                Message::RoomParticipantsExported,
            );
        }
        Message::RoomParticipantsExported(result) => {
            state.busy = false;
            match result {
                Ok((room_id, user_ids)) => {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name("thematrix-room-participants.txt")
                        .add_filter("Text files", &["txt"])
                        .save_file()
                    {
                        let contents = room_participant_file_contents(&room_id, &user_ids);
                        match std::fs::write(&path, contents) {
                            Ok(()) => state.set_status(format!(
                                "Saved {} Matrix room accounts to {}.",
                                user_ids.len(),
                                path.display()
                            )),
                            Err(error) => return show_alert(
                                state,
                                "Participant list export failed",
                                &error.to_string()
                            ),
                        }
                    }
                }
                Err(error) => return show_alert(
                    state,
                    "Could not read the selected room participants",
                    &error
                ),
            }
        }
        Message::ImportRoomParticipants => {
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix and select a room first.".to_owned());
                return Task::none();
            };
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("Text files", &["txt"])
                .pick_file()
            {
                let contents = match std::fs::read_to_string(&path) {
                    Ok(contents) => contents,
                    Err(error) => return show_alert(
                        state,
                        "Could not read participant list",
                        &error.to_string()
                    ),
                };
                let user_ids = match parse_room_participant_list(&contents) {
                    Ok(user_ids) => user_ids,
                    Err(error) => return show_alert(
                        state,
                        "Participant list is invalid",
                        &format!("{error:#}")
                    ),
                };
                let own_user_id = controller.user_id();
                let user_ids = user_ids.into_iter()
                    .filter(|user_id| user_id != &own_user_id)
                    .collect::<Vec<_>>();
                if user_ids.is_empty() {
                    state.set_status(
                        "The participant file contains no other Matrix accounts to invite; the signed-in account is excluded.".to_owned()
                    );
                    return Task::none();
                }

                // Choosing a roster file is the user's explicit restore action:
                // begin inviting immediately without an additional confirmation dialog.
                let dht = state.dht.clone();
                state.busy = true;
                state.set_status(format!(
                    "Restoring {} Matrix room invitations from {}…",
                    user_ids.len(),
                    path.display()
                ));
                return Task::perform(
                    async move {
                        let summary = controller.invite_users(&user_ids).await
                            .map_err(|error| format!("{error:#}"))?;
                        let announcement_warning = if summary.invited
                            + summary.already_invited
                            + summary.already_joined > 0
                        {
                            if let Some(dht) = dht {
                                dht.announce_peer().await.err()
                                    .map(|error| format!("Peer discovery refresh failed: {error:#}"))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        Ok((summary, announcement_warning))
                    },
                    Message::RestoreInvitesFinished,
                );
            }
        }
        Message::RestoreInvitesFinished(result) => {
            state.busy = false;
            match result {
                Ok((summary, announcement_warning)) => {
                    let mut report = format!(
                        "Participant restore finished: {} invited, {} already invited, {} already joined, {} failed.",
                        summary.invited,
                        summary.already_invited,
                        summary.already_joined,
                        summary.failed.len()
                    );
                    if let Some(warning) = announcement_warning {
                        report.push('\n');
                        report.push_str(&warning);
                    }
                    if !summary.failed.is_empty() {
                        report.push_str("\n\nFailed accounts:");
                        for (user_id, error) in summary.failed.iter().take(20) {
                            report.push_str(&format!("\n{user_id}: {error}"));
                        }
                        if summary.failed.len() > 20 {
                            report.push_str(&format!(
                                "\n…and {} additional failures.",
                                summary.failed.len() - 20
                            ));
                        }
                        let alert = show_alert(
                            state,
                            "Some room invitations could not be restored",
                            &report
                        );
                        return Task::batch(vec![load_room_snapshot(state), alert]);
                    }
                    state.set_status(report);
                    return load_room_snapshot(state);
                }
                Err(error) => return show_alert(
                    state,
                    "Could not restore Matrix room invitations",
                    &error
                ),
            }
        }
        Message::OpenLog => {
            if state.alert_window.is_none() {
                return open_window(WindowKind::Alert, None);
            }
        }
        Message::ToggleFilePopup => {
            state.composer_popup = if state.composer_popup == ComposerPopup::File {
                ComposerPopup::None
            } else {
                ComposerPopup::File
            };
        }
        Message::ToggleInvitePopup => {
            state.composer_popup = if state.composer_popup == ComposerPopup::Invite {
                ComposerPopup::None
            } else {
                ComposerPopup::Invite
            };
        }
        Message::CloseComposerPopup => state.composer_popup = ComposerPopup::None,
        Message::MemberSearchChanged(value) => state.member_search = value,
        Message::MemberSortChanged(sort) => state.member_sort = sort,
        Message::RelayModeChanged(enabled) => {
            state.relay_mode = enabled;
            state.set_status(if enabled {
                "Relay mode selected. It will start with P2P networking when you open a room.".to_owned()
            } else {
                "Relay mode disabled. This device will not accept Circuit Relay reservations.".to_owned()
            });
        }
        Message::RelayOnlyModeChanged(enabled) => {
            match crate::config::set_relay_only_mode(enabled) {
                Ok(()) => {
                    state.relay_only_mode = enabled;
                    let description = if enabled {
                        "Relay-only mode enabled: ordinary room-peer routes will use signed Circuit Relay v2 circuits."
                    } else {
                        "Relay-only mode disabled: direct TCP/QUIC is preferred, with immediate signed relay fallback after a failed dial."
                    };
                    if let Some(dht) = state.dht.clone() {
                        state.set_status(format!("{description} Applying to the running P2P worker…"));
                        return Task::perform(
                            async move { dht.set_relay_only_mode(enabled).await.map_err(|error| format!("{error:#}")) },
                            move |result| Message::RelayOnlyModeApplied { enabled, result },
                        );
                    }
                    state.set_status(format!("{description} Saved to config.toml; it will apply when P2P starts."));
                }
                Err(error) => {
                    state.set_status(format!("Could not save relay.only_mode to config.toml; the previous routing policy remains active: {error:#}"));
                }
            }
        }
        Message::RelayOnlyModeApplied { enabled, result } => {
            match result {
                Ok(()) => state.set_status(if enabled {
                    "Relay-only mode is active. Room peers without an available signed circuit route will remain disconnected.".to_owned()
                } else {
                    "Direct-first routing is active. Known signed Circuit Relay v2 routes are retried immediately after outbound dial failures.".to_owned()
                }),
                Err(error) => state.set_status(format!("Could not apply relay-only mode to the running P2P worker: {error}")),
            }
        }
        Message::HomeserverChanged(value) => state.homeserver = value,
        Message::UsernameChanged(value) => state.username = value,
        Message::PasswordChanged(value) => state.password = value,
        Message::RoomIdChanged(value) => state.room_id = value,
        Message::RoomIdCopyFieldChanged(value) => state.room_id_copy_field = value,
        Message::UserIdChanged(value) => state.user_id = value,
        Message::FilePathChanged(value) => state.file_path = value,
        Message::BootstrapAddressCopyFieldChanged(value) => state.bootstrap_address_copy_field = value,
        Message::ChatDraftChanged(value) => state.chat_draft = value,
        Message::StartOfflineP2p => {
            if state.dht_starting || state.dht_attaching || state.busy {
                return Task::none();
            }
            if state.dht_offline {
                state.set_status("Offline P2P is already active; cached room peers and seeds remain available.".to_owned());
                return Task::none();
            }
            if let Some(dht) = state.dht.clone() {
                state.busy = true;
                state.set_status("Pausing Matrix synchronization and retaining the current P2P swarm…".to_owned());
                return Task::perform(
                    async move {
                        dht.detach_matrix().await.map_err(|error| format!("{error:#}"))
                    },
                    Message::DhtDetached,
                );
            }
            state.dht_starting = true;
            state.dht_offline = true;
            state.set_status("Starting cached P2P networking without Matrix…".to_owned());
            let data_dir = app_data_dir();
            let relay_server_enabled = crate::config::current().relay.offline_server_enabled;
            return Task::perform(
                async move {
                    crate::dht::start_offline(
                        crate::dht::configured_listen_port(),
                        data_dir,
                        relay_server_enabled,
                    )
                        .await
                        .map_err(|error| format!("{error:#}"))
                },
                Message::DhtStarted,
            );
        }
        Message::Connect => {
            state.busy = true;
            state.set_status("Connecting to Matrix…".to_owned());
            let homeserver = state.homeserver.clone();
            let username = state.username.clone();
            let password = state.password.clone();
            let data_dir = app_data_dir();
            return Task::perform(
                async move {
                    MatrixController::connect(&homeserver, &username, &password, data_dir)
                        .await
                        .map_err(|error| format!("{error:#}"))
                },
                Message::Connected,
            );
        }
        Message::Connected(result) => {
            state.busy = false;
            state.password.clear();
            match result {
                Ok(controller) => {
                    state.set_status(format!(
                        "Connected as {}. Create or join an encrypted room.",
                        controller.user_id()
                    ));
                    state.auto_download = controller.auto_download_enabled();
                    state.room_events = Some(controller.subscribe_room_updates());
                    state.matrix_transfer_updates = Some(controller.subscribe_transfer_updates());
                    upsert_transfer_progress(
                        state,
                        controller.transfer_status_snapshot()
                            .into_iter()
                            .map(|(_, update)| update)
                            .collect(),
                    );
                    state.matrix = Some(controller);
                    return open_window(WindowKind::RoomPicker, state.login_window);
                }
                Err(error) => return show_alert(state, "Matrix login failed", &error),
            }
        }
        Message::CreateRoom => {
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix first.".to_owned());
                return Task::none();
            };
            state.room_members.clear();
            state.peer_ids_by_user.clear();
            state.peer_capabilities_by_id.clear();
            state.connected_peer_ids.clear();
            state.peer_connection_details.clear();
            state.peer_health.clear();
            state.room_timeline.clear();
            state.peer_offers.clear();
            state.provider_peers_by_transfer.clear();
            state.busy = true;
            state.room_transition_pending = true;
            state.set_status("Creating encrypted room…".to_owned());
            return Task::perform(
                async move {
                    controller
                        .create_encrypted_room()
                        .await
                        .map_err(|e| format!("{e:#}"))
                },
                Message::RoomCreated,
            );
        }
        Message::RoomCreated(result) => {
            state.busy = false;
            state.room_transition_pending = false;
            if state.shutting_down {
                return shutdown_task(state.matrix.clone(), state.dht.clone(), state.torrent_manager.clone());
            }
            match result {
                Ok(room_id) => {
                    state.room_id = room_id;
                    state.room_selection_changed = true;
                    state.set_status("Private encrypted Matrix room created and selected.".to_owned());
                    return load_room_snapshot(state);
                }
                Err(error) => return show_alert(state, "Room creation failed", &error),
            }
        }
        Message::JoinRoom => {
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix first.".to_owned());
                return Task::none();
            };
            let room_id = state.room_id.clone();
            state.room_members.clear();
            state.peer_ids_by_user.clear();
            state.connected_peer_ids.clear();
            state.peer_connection_details.clear();
            state.peer_health.clear();
            state.room_timeline.clear();
            state.peer_offers.clear();
            state.provider_peers_by_transfer.clear();
            state.busy = true;
            state.room_transition_pending = true;
            state.set_status("Joining room and enabling end-to-end encryption…".to_owned());
            return Task::perform(
                async move {
                    controller
                        .join_encrypted_room(&room_id)
                        .await
                        .map_err(|e| format!("{e:#}"))
                },
                Message::RoomJoined,
            );
        }
        Message::RoomJoined(result) => {
            state.busy = false;
            state.room_transition_pending = false;
            if state.shutting_down {
                return shutdown_task(state.matrix.clone(), state.dht.clone(), state.torrent_manager.clone());
            }
            match result {
                Ok(()) => {
                    state.room_selection_changed = true;
                    state.set_status("Joined the selected room. Matrix E2EE is enabled.".to_owned());
                    return load_room_snapshot(state);
                }
                Err(error) => return show_alert(state, "Could not join the room", &error),
            }
        }
        Message::RoomSnapshotLoaded(result) => match result {
            Ok(snapshot) => {
                if state.shutting_down {
                    return Task::none();
                }
                state.room_id_copy_field = state.room_id.clone();
                state.room_members = snapshot.members;
                let pending_updates = std::mem::take(&mut state.room_timeline);
                state.room_timeline = snapshot.timeline;
                for entry in pending_updates {
                    append_timeline_entry(&mut state.room_timeline, entry);
                }
                // A live offer can arrive while the history snapshot is loading.
                // Rebuild from the authoritative history first, then reapply those
                // pending live updates so a full inventory cannot evict newer offers.
                let pending_offers = std::mem::take(&mut state.peer_offers);
                state.peer_offers.clear();
                state.provider_peers_by_transfer.clear();
                for offer in snapshot.offers {
                    upsert_room_offer(&mut state.peer_offers, offer);
                }
                for offer in pending_offers {
                    upsert_room_offer(&mut state.peer_offers, offer);
                }

                let mut tasks = Vec::new();
                if state.room_selection_changed {
                    state.room_selection_changed = false;
                    if !state.dht_offline && let Some(dht) = state.dht.clone() {
                        tasks.push(Task::perform(
                            async move {
                                dht.announce_peer().await.map_err(|error| format!("{error:#}"))
                            },
                            Message::RoomPeerAnnouncementPublished,
                        ));
                    }
                }
                if state.chat_window.is_none() {
                    tasks.push(open_window(
                        WindowKind::Chat,
                        state.room_picker_window.or(state.login_window),
                    ));
                }
                if state.dht.is_some() && state.dht_offline && !state.dht_attaching
                    && let (Some(controller), Some(handle)) = (state.matrix.clone(), state.dht.clone())
                {
                    state.dht_attaching = true;
                    tasks.push(Task::perform(
                        async move {
                            controller.attach_dht(&handle).await
                                .map_err(|error| format!("{error:#}"))
                        },
                        Message::DhtAttached,
                    ));
                }
                if state.dht.is_none() && !state.dht_starting
                    && let Some(controller) = state.matrix.clone()
                {
                    let relay_server_enabled = state.relay_mode;
                    state.dht_offline = false;
                    state.dht_starting = true;
                    state.set_status("Starting automatic Kademlia discovery; encrypted Matrix file transfer remains available.".to_owned());
                    tasks.push(Task::perform(
                        async move {
                            controller
                                .start_dht(crate::config::current().network.listen_port, relay_server_enabled)
                                .await
                                .map_err(|error| format!("{error:#}"))
                        },
                        Message::DhtStarted,
                    ));
                }
                if state.downloads_window.is_some()
                    && let Some(dht) = state.dht.clone()
                {
                    tasks.extend(provider_discovery_tasks(dht, p2p_offers(state)));
                }
                if !tasks.is_empty() {
                    return Task::batch(tasks);
                }
            }
            Err(error) => {
                if state.shutting_down {
                    tracing::warn!(%error, "room snapshot failed while application was shutting down");
                } else {
                    return show_alert(state, "Could not load the room", &error);
                }
            }
        },
        Message::DhtStarted(result) => {
            state.dht_starting = false;
            if state.shutting_down {
                let dht = match result {
                    Ok(handle) => Some(handle),
                    Err(error) => {
                        tracing::warn!(%error, "automatic Kademlia startup failed while application was shutting down");
                        None
                    }
                };
                return shutdown_task(state.matrix.clone(), dht, state.torrent_manager.clone());
            }
            match result {
                Ok(handle) => {
                    state.dht_errors = Some(handle.subscribe_errors());
                    state.blocked_peer_ids = handle.blocked_peer_ids();
                    state.peer_connection_details = handle.peer_connection_details();
                    state.peer_health = handle.peer_health();
                    state.bootstrap_address_updates = Some(handle.subscribe_bootstrap_address());
                    state.dht_download_updates = Some(handle.subscribe_download_updates());
                    state.dht_transfer_updates = Some(handle.subscribe_transfer_updates());
                    state.remote_recipient_updates = Some(handle.subscribe_remote_recipient_progress());
                    upsert_transfer_progress(
                        state,
                        handle.transfer_status_snapshot()
                            .into_iter()
                            .map(|(_, update)| update)
                            .collect(),
                    );
                    if let Some(address) = state.bootstrap_address_updates.as_ref()
                        .and_then(|receiver| receiver.borrow().clone())
                    {
                        state.bootstrap_address_copy_field = address.clone();
                        state.set_status(format!("Kademlia bootstrap address available: {address}"));
                    }
                    state.dht_error_reported = false;
                    if state.dht_offline
                        && let Some(room_id) = handle.active_room_id()
                    {
                        state.room_id = room_id.clone();
                        state.room_id_copy_field = room_id;
                    }
                    state.dht = Some(handle);
                    if state.dht_offline
                        && state.matrix.as_ref().is_some_and(|controller| controller.active_room_id().is_some())
                        && let (Some(controller), Some(handle)) = (state.matrix.clone(), state.dht.clone())
                    {
                        state.dht_attaching = true;
                        return Task::perform(
                            async move {
                                controller.attach_dht(&handle).await
                                    .map_err(|error| format!("{error:#}"))
                            },
                            Message::DhtAttached,
                        );
                    }
                    let offline_relay_enabled = state.dht.as_ref()
                        .is_some_and(DhtHandle::is_relay_server_enabled);
                    state.set_status(if state.dht_offline {
                        format!(
                            "Offline P2P is running from cached peers and provider snapshots; automatic Circuit Relay is {}. The cached selected room remains usable offline; reconnect to Matrix to reconcile membership and refresh leases.",
                            if offline_relay_enabled { "enabled" } else { "disabled" }
                        )
                    } else {
                        "Kademlia discovery is running. Direct P2P is used when a peer is reachable; encrypted Matrix remains the fallback.".to_owned()
                    });
                    if state.downloads_window.is_some()
                        && let Some(dht) = state.dht.clone()
                    {
                        return Task::batch(provider_discovery_tasks(dht, p2p_offers(state)));
                    }
                }
                Err(error) => {
                    state.dht_offline = false;
                    state.set_status(format!(
                        "Kademlia is unavailable; encrypted Matrix file transfer remains active. {error}"
                    ));
                }
            }
        },
        Message::RoomPeerAnnouncementPublished(result) => {
            if let Err(error) = result {
                state.set_status(format!(
                    "The room switched, but the local libp2p peer announcement could not be refreshed: {error}"
                ));
            }
        }
        Message::DhtDetached(result) => {
            // The DHT command detaches Matrix even when its store-pause cleanup
            // reports a warning. The existing P2P worker is intentionally kept.
            state.busy = false;
            state.dht_offline = true;
            state.matrix = None;
            state.room_events = None;
            state.matrix_transfer_updates = None;
            // Keep the last room roster, timeline and offers visible as a
            // read-only offline snapshot until Matrix reconnects and reconciles.
            state.set_status(match result {
                Ok(()) => "Offline P2P is active. The existing swarm, connections, cached room authorization, relay reservations, and seeds were retained.".to_owned(),
                Err(error) => format!("Offline P2P is active and the existing swarm was retained, but Matrix cleanup reported: {error}"),
            });
            if let Some(dht) = state.dht.clone() {
                return Task::perform(
                    async move {
                        dht.refresh_room_seed_inventory().await.map_err(|error| format!("{error:#}"))
                    },
                    Message::RoomSeedInventoryRefreshFinished,
                );
            }
        }
        Message::DhtAttached(result) => {
            state.dht_attaching = false;
            match result {
                Ok(()) => {
                    state.dht_offline = false;
                    state.set_status("Matrix discovery attached to the running P2P swarm. Cached providers and peers remain active.".to_owned());
                    if state.downloads_window.is_some()
                        && let Some(dht) = state.dht.clone()
                    {
                        return Task::batch(provider_discovery_tasks(dht, p2p_offers(state)));
                    }
                }
                Err(error) => {
                    state.set_status(format!("P2P remains in offline mode; Matrix could not attach: {error}"));
                }
            }
        }
        Message::PollRoomUpdates => {
            if let Some(manager) = state.torrent_manager.as_ref() {
                state.torrent_jobs = manager.snapshot();
            }
            let mut updates = Vec::new();
            let mut auto_discover_offers = Vec::new();
            let mut auto_discovered_ids = HashSet::new();
            let mut invited_member_joined = false;
            let mut room_updates_lagged = false;
            if let Some(receiver) = state.room_events.as_mut() {
                loop {
                    match receiver.try_recv() {
                        Ok(update) => updates.push(update),
                        Err(broadcast::error::TryRecvError::Lagged(_)) => {
                            room_updates_lagged = true;
                            break;
                        }
                        Err(broadcast::error::TryRecvError::Empty)
                        | Err(broadcast::error::TryRecvError::Closed) => break,
                    }
                }
            }
            if room_updates_lagged {
                state.set_status("Matrix room updates were missed; reconciling the selected room history and peer snapshot.".to_owned());
                return load_room_snapshot(state);
            }

            for update in updates {
                match update {
                    RoomUpdate::Timeline(entry) => {
                        append_timeline_entry(&mut state.room_timeline, entry);
                    }
                    RoomUpdate::PeerOffer { sender, offer } => {
                        let item = RoomFileOffer { sender, offer };
                        let discovered = item.offer.clone();
                        upsert_room_offer(&mut state.peer_offers, item);
                        if state.downloads_window.is_some()
                            && auto_discovered_ids.insert(discovered.transfer_id.clone())
                        {
                            auto_discover_offers.push(discovered);
                        }
                    }
                    RoomUpdate::PeerSnapshot(peers) => replace_room_peer_snapshot(state, peers),
                    RoomUpdate::Members(members) => {
                        invited_member_joined |= has_invited_member_joined(&state.room_members, &members);
                        state.room_members = members;
                    },
                    RoomUpdate::MemberPresence { user_id, presence } => {
                        if let Some(member) = state.room_members.iter_mut().find(|member| member.user_id == user_id) {
                            member.presence = presence;
                        }
                    }
                    RoomUpdate::PeerAnnouncement { user_id, peer_id, online, capabilities } => {
                        if online {
                            state.peer_capabilities_by_id.insert(peer_id.clone(), capabilities);
                            state.peer_ids_by_user.entry(user_id).or_default().insert(peer_id);
                        } else {
                            state.peer_capabilities_by_id.remove(&peer_id);
                            let remove_user = if let Some(peers) = state.peer_ids_by_user.get_mut(&user_id) {
                                peers.remove(&peer_id);
                                peers.is_empty()
                            } else {
                                false
                            };
                            if remove_user {
                                state.peer_ids_by_user.remove(&user_id);
                            }
                        }
                    }
                    RoomUpdate::InvitationJoined { room_id, selected: true } => {
                        state.peer_ids_by_user.clear();
                        state.peer_capabilities_by_id.clear();
                        state.peer_connection_details.clear();
                        state.peer_health.clear();
                        state.room_timeline.clear();
                        state.peer_offers.clear();
                        state.provider_peers_by_transfer.clear();
                        state.room_id = room_id.clone();
                        state.room_id_copy_field = room_id;
                        state.room_selection_changed = true;
                        state.set_status("Automatically accepted the invitation and switched to the new encrypted room.".to_owned());
                        return load_room_snapshot(state);
                    }
                    RoomUpdate::InvitationJoined { room_id, selected: false } => {
                        state.set_status(format!(
                            "Joined invited room {room_id}, but could not switch the active chat because room state is unavailable."
                        ));
                    }
                    RoomUpdate::InvitationJoinFailed { room_id, error } => {
                        return show_alert(
                            state,
                            "Could not accept Matrix invitation",
                            &format!("Automatic join failed for {room_id}: {error}"),
                        );
                    }
                }
            }

            if invited_member_joined {
                state.set_status(
                    "An invited member joined. Refreshing signed P2P announcements and local peer trust.",
                );
                return load_room_snapshot(state);
            }

            if let Some(dht) = state.dht.as_ref() {
                state.connected_peer_ids = dht.connected_peer_ids();
                state.blocked_peer_ids = dht.blocked_peer_ids();
                state.peer_connection_details = dht.peer_connection_details();
                state.peer_health = dht.peer_health();
                state.provider_peers_by_transfer = dht.provider_peers();
            } else {
                state.connected_peer_ids.clear();
                state.peer_connection_details.clear();
                state.peer_health.clear();
                state.provider_peers_by_transfer.clear();
            }

            let bootstrap_address = state.bootstrap_address_updates.as_ref()
                .and_then(|receiver| receiver.borrow().clone());
            match bootstrap_address {
                Some(address) if address != state.bootstrap_address_copy_field => {
                    state.bootstrap_address_copy_field = address.clone();
                    state.set_status(format!("Kademlia bootstrap address updated: {address}"));
                }
                None if !state.bootstrap_address_copy_field.is_empty() => {
                    state.bootstrap_address_copy_field.clear();
                    state.set_status("Kademlia bootstrap address is no longer advertised.".to_owned());
                }
                _ => {}
            }
            let mut download_updates = Vec::new();
            if let Some(receiver) = state.dht_download_updates.as_mut() {
                loop {
                    match receiver.try_recv() {
                        Ok(update) => download_updates.push(update),
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(broadcast::error::TryRecvError::Empty)
                        | Err(broadcast::error::TryRecvError::Closed) => break,
                    }
                }
            }
            for update in download_updates {
                state.set_status(update);
            }

            let mut transfer_updates = Vec::new();
            let mut transfer_updates_lagged = false;
            for receiver in [
                state.matrix_transfer_updates.as_mut(),
                state.dht_transfer_updates.as_mut(),
            ].into_iter().flatten() {
                loop {
                    match receiver.try_recv() {
                        Ok(update) => transfer_updates.push(update),
                        Err(broadcast::error::TryRecvError::Lagged(_)) => {
                            transfer_updates_lagged = true;
                            break;
                        }
                        Err(broadcast::error::TryRecvError::Empty)
                        | Err(broadcast::error::TryRecvError::Closed) => break,
                    }
                }
            }
            if transfer_updates_lagged {
                let mut snapshot = Vec::new();
                if let Some(matrix) = state.matrix.as_ref() {
                    snapshot.extend(matrix.transfer_status_snapshot());
                }
                if let Some(dht) = state.dht.as_ref() {
                    snapshot.extend(dht.transfer_status_snapshot());
                }
                snapshot.sort_by_key(|(updated_at, _)| *updated_at);
                transfer_updates = snapshot.into_iter().map(|(_, update)| update).collect();
            }
            upsert_transfer_progress(state, transfer_updates);

            let mut recipient_updates = Vec::new();
            if let Some(receiver) = state.remote_recipient_updates.as_mut() {
                loop {
                    match receiver.try_recv() {
                        Ok(update) => recipient_updates.push(update),
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(broadcast::error::TryRecvError::Empty)
                        | Err(broadcast::error::TryRecvError::Closed) => break,
                    }
                }
            }
            upsert_remote_recipient_progress(state, recipient_updates);

            let dht_error = state
                .dht_errors
                .as_ref()
                .and_then(|receiver| receiver.borrow().clone());
            if let Some(error) = dht_error
                && !state.dht_error_reported
            {
                state.dht_error_reported = true;
                // The worker has already cleared its live watch snapshots. Drop
                // the dead handle so the Network window cannot present it as a
                // running worker or keep offering commands to a stopped task.
                state.dht = None;
                state.dht_starting = false;
                state.dht_offline = false;
                state.connected_peer_ids.clear();
                state.peer_connection_details.clear();
                state.peer_health.clear();
                state.bootstrap_address_copy_field.clear();
                state.provider_peers_by_transfer.clear();
                return show_alert(state, "Kademlia worker stopped", &error);
            }
            if state.downloads_window.is_some()
                && !auto_discover_offers.is_empty()
                && let Some(dht) = state.dht.clone()
            {
                return Task::batch(provider_discovery_tasks(
                    dht,
                    auto_discover_offers.into_iter().rev().collect(),
                ));
            }
        }
        Message::SendChat => {
            let body = state.chat_draft.trim().to_owned();
            if body.is_empty() {
                return Task::none();
            }
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix and join a room before chatting.".to_owned());
                return Task::none();
            };
            state.chat_draft.clear();
            state.set_status("Sending encrypted Matrix room message…".to_owned());
            return Task::perform(
                async move {
                    let result = controller
                        .send_chat_message(&body)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    (body, result)
                },
                |(body, result)| Message::ChatSent { body, result },
            );
        }
        Message::ChatSent { body, result } => {
            if let Err(error) = result {
                restore_failed_chat_draft(&mut state.chat_draft, body);
                return show_alert(state, "Message could not be sent", &error);
            }
        }
        Message::AutoDownloadChanged(enabled) => {
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix before changing download preferences.".to_owned());
                return Task::none();
            };
            state.auto_download = enabled;
            state.set_status(if enabled {
                "Automatic downloads enabled for approved room members.".to_owned()
            } else {
                "Automatic downloads disabled. Incoming file packets will be ignored.".to_owned()
            });
            return Task::perform(
                async move {
                    controller
                        .set_auto_download(enabled)
                        .await
                        .map(|_| enabled)
                        .map_err(|error| format!("{error:#}"))
                },
                Message::AutoDownloadSaved,
            );
        }
        Message::AutoDownloadSaved(result) => match result {
            Ok(enabled) => {
                state.auto_download = enabled;
            }
            Err(error) => {
                if let Some(controller) = &state.matrix {
                    state.auto_download = controller.auto_download_enabled();
                }
                return show_alert(state, "Could not save automatic-download preference", &error);
            }
        },
        Message::AuthorizeOnly => {
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix first.".to_owned());
                return Task::none();
            };
            let user_id = state.user_id.clone();
            state.busy = true;
            return Task::perform(
                async move {
                    controller
                        .authorize_user(&user_id)
                        .await
                        .map(|_| format!("Added {user_id} to this installation's local sender allow-list."))
                        .map_err(|e| format!("{e:#}"))
                },
                Message::Authorized,
            );
        }
        Message::Authorized(result) => {
            state.busy = false;
            state.composer_popup = ComposerPopup::None;
            match result {
                Ok(message) => state.set_status(message),
                Err(error) => return show_alert(state, "User authorization failed", &error),
            }
            return load_room_snapshot(state);
        }
        Message::InviteClicked => state.modal = Modal::ConfirmInvite,
        Message::ConfirmInvite => {
            state.modal = Modal::None;
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix first.".to_owned());
                return Task::none();
            };
            let user_id = state.user_id.clone();
            let dht = state.dht.clone();
            let relay_mode = state.relay_mode;
            state.busy = true;
            state.set_status(format!("Inviting {user_id}…"));
            return Task::perform(
                async move {
                    let status = controller
                        .authorize_and_invite(&user_id)
                        .await
                        .map_err(|error| format!("{error:#}"))?;
                    let message = match status {
                        InviteStatus::Invited => format!(
                            "Invited {user_id}. They can receive new encrypted room messages; pre-invitation history is not shared automatically."
                        ),
                        InviteStatus::AlreadyInvited => format!(
                            "{user_id} already has a pending invitation. Local sender authorization is enabled."
                        ),
                        InviteStatus::AlreadyJoined => format!(
                            "{user_id} is already a joined room member. Local sender authorization is enabled."
                        ),
                    };
                    if let Some(dht) = dht {
                        match dht.announce_peer().await {
                            Ok(()) if relay_mode => Ok(format!(
                                "{message} A fresh signed relay announcement was posted to the encrypted room for the invitee."
                            )),
                            Ok(()) => Ok(format!(
                                "{message} Peer discovery was refreshed in the encrypted room for the invitee."
                            )),
                            Err(error) => Ok(format!(
                                "{message} The invitation succeeded, but the peer announcement could not be refreshed yet: {error:#}"
                            )),
                        }
                    } else {
                        Ok(message)
                    }
                },
                Message::InviteFinished,
            );
        }
        Message::InviteFinished(result) => {
            state.busy = false;
            state.composer_popup = ComposerPopup::None;
            match result {
                Ok(message) => state.set_status(message),
                Err(error) => return show_alert(state, "Invitation failed", &error),
            }
            return load_room_snapshot(state);
        }
        Message::PickFile => {
            if let Some(file) = rfd::FileDialog::new().pick_file() {
                state.file_path = file.display().to_string();
                state.composer_popup = ComposerPopup::File;
            }
        }
        Message::ImportTorrent => {
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix and select an encrypted room before importing a torrent.".to_owned());
                return Task::none();
            };
            let Some(dht) = state.dht.clone() else {
                state.set_status("Start the P2P worker before importing a torrent for room seeding.".to_owned());
                return Task::none();
            };
            let Some(path) = rfd::FileDialog::new()
                .add_filter("BitTorrent metainfo", &["torrent"])
                .pick_file()
            else {
                return Task::none();
            };
            let manager = state.torrent_manager.get_or_insert_with(|| {
                TorrentManager::new(controller.downloads_dir())
            }).clone();
            state.set_status(format!("Adding {} to the BitTorrent download queue…", path.display()));
            return Task::perform(
                async move {
                    manager.add_torrent(&path, controller, dht).await
                        .map_err(|error| format!("{error:#}"))
                },
                Message::TorrentImported,
            );
        }
        Message::TorrentImported(result) => match result {
            Ok(job) => {
                if let Some(manager) = state.torrent_manager.as_ref() {
                    state.torrent_jobs = manager.snapshot();
                }
                state.set_status(format!("Torrent queued: {} · {}", job.name, job.info_hash));
            }
            Err(error) => return show_alert(state, "Could not import torrent", &error),
        },
        Message::ShareClicked => state.modal = Modal::ConfirmShare,
        Message::ConfirmShare => {
            state.modal = Modal::None;
            let Some(controller) = state.matrix.clone() else {
                state.set_status("Connect to Matrix first.".to_owned());
                return Task::none();
            };
            let file_path = state.file_path.clone();
            let dht = state.dht.clone();
            state.busy = true;
            state.set_status("Preparing the encrypted file share…".to_owned());
            return Task::perform(
                async move {
                    let digest = controller
                        .share_file(Path::new(&file_path), dht.as_ref())
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                    Ok::<String, String>(format!("File offered using automatic P2P/Matrix routing. SHA-256: {digest}"))
                },
                Message::ShareFinished,
            );
        }
        Message::ShareFinished(result) => {
            state.busy = false;
            state.composer_popup = ComposerPopup::None;
            match result {
                Ok(message) => state.set_status(message),
                Err(error) => {
                    if let Some(progress) = state.transfer_queue.iter_mut().rev().find(|progress| {
                        progress.direction == TransferDirection::Outgoing
                            && !matches!(progress.phase, TransferPhase::Offered | TransferPhase::Complete | TransferPhase::Failed)
                    }) {
                        progress.phase = TransferPhase::Failed;
                    }
                    return show_alert(state, "File transfer failed", &error);
                }
            }
        }
        Message::CloseModal => state.modal = Modal::None,
        // Window-management messages are consumed by the outer update function.
        Message::Ui(_, _)
        | Message::WindowOpened { .. }
        | Message::WindowClosed(_)
        | Message::FileHovered(_, _)
        | Message::FileDropped(_, _)
        | Message::FilesHoveredLeft(_)
        | Message::ShutdownFinished(_) => {}
        Message::CloseAlert => {
            if let Some(alert_window) = state.alert_window {
                return window::close(alert_window);
            }
        }
    }
    Task::none()
}

fn shutdown_task(matrix: Option<MatrixController>, dht: Option<DhtHandle>, torrents: Option<TorrentManager>) -> Task<Message> {
    Task::perform(
        async move {
            let mut failures = Vec::new();
            if let Some(manager) = torrents
                && tokio::time::timeout(Duration::from_secs(5), manager.shutdown())
                    .await
                    .is_err()
            {
                failures.push("BitTorrent session shutdown timed out".to_owned());
            }
            if let Some(dht) = dht {
                match tokio::time::timeout(Duration::from_secs(8), dht.shutdown()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => failures.push(format!("Kademlia shutdown: {error:#}")),
                    Err(_) => failures.push(
                        "Kademlia shutdown timed out; continuing Matrix room cleanup".to_owned(),
                    ),
                }
            }
            if let Some(matrix) = matrix
                && let Err(error) = matrix.leave_room_with_notice().await
            {
                failures.push(format!("Matrix room cleanup: {error:#}"));
            }
            if failures.is_empty() {
                Ok(())
            } else {
                Err(failures.join("\n"))
            }
        },
        Message::ShutdownFinished,
    )
}

fn begin_shutdown(state: &mut App) -> Task<Message> {
    if state.shutting_down {
        return Task::none();
    }
    tracing::warn!(
        open_windows = state.windows.len(),
        matrix_attached = state.matrix.is_some(),
        dht_running = state.dht.is_some(),
        dht_starting = state.dht_starting,
        room_transition_pending = state.room_transition_pending,
        "application shutdown requested after the last window closed"
    );
    state.shutting_down = true;

    // Wait for room selection and DHT startup tasks before leaving Matrix.
    if state.dht_starting || state.room_transition_pending {
        return Task::none();
    }

    shutdown_task(state.matrix.clone(), state.dht.clone(), state.torrent_manager.clone())
}

fn load_room_snapshot(state: &App) -> Task<Message> {
    let Some(controller) = state.matrix.clone() else {
        return Task::none();
    };
    Task::perform(
        async move {
            controller
                .room_snapshot()
                .await
                .map_err(|error| format!("{error:#}"))
        },
        Message::RoomSnapshotLoaded,
    )
}

fn restore_failed_chat_draft(current: &mut String, failed: String) {
    // Preserve text typed while the send was in flight, without discarding the
    // message that the server rejected.
    if current.trim().is_empty() {
        *current = failed;
    } else if !failed.trim().is_empty() && current != &failed {
        *current = format!("{failed}\n{current}");
    }
}

fn append_timeline_entry(timeline: &mut Vec<RoomTimelineEntry>, entry: RoomTimelineEntry) -> bool {
    if timeline.iter().any(|existing| existing.event_id == entry.event_id) {
        return false;
    }
    timeline.push(entry);
    const MAX_VISIBLE_EVENTS: usize = 500;
    if timeline.len() > MAX_VISIBLE_EVENTS {
        let excess = timeline.len() - MAX_VISIBLE_EVENTS;
        timeline.drain(0..excess);
    }
    true
}

pub fn view(state: &App, window_id: window::Id) -> Element<'_, Message> {
    let content = match state.windows.get(&window_id) {
        Some(WindowKind::Login) => login_view(state),
        Some(WindowKind::RoomPicker) => room_picker_view(state),
        Some(WindowKind::Chat) => chat_view(state),
        Some(WindowKind::Alert) => alert_view(state),
        Some(WindowKind::Network) => network_view(state),
        Some(WindowKind::Downloads) => downloads_view(state),
        Some(WindowKind::Swarm) => swarm_view(state),
        None => column![text("Window unavailable")].into()
    };
    content.map(move |message| Message::Ui(window_id, Box::new(message)))
}

fn login_view(state: &App) -> Element<'_, Message> {
    setup_page(
        column![
            text("TheMatrix").size(16),
            text("Sign in to Matrix").size(32),
            text("Homeserver").size(14),
            text_input("Homeserver URL", &state.homeserver)
                .on_input(Message::HomeserverChanged),
            text("Matrix account").size(14),
            text_input("Matrix username or user ID", &state.username)
                .on_input(Message::UsernameChanged),
            text("Password").size(14),
            text_input("Matrix password", &state.password)
                .on_input(Message::PasswordChanged)
                .secure(true)
                .on_submit_maybe((!state.busy).then_some(Message::Connect)),
            button(if state.busy { "Connecting…" } else { "Sign in to Matrix" })
                .on_press_maybe((!state.busy).then_some(Message::Connect)),
            text("Your Matrix session is saved locally after a successful login.")
                .size(13),
            text("Peer-to-peer network").size(21),
            checkbox(state.relay_mode)
                .label("Enable Circuit Relay mode for Matrix-connected P2P")
                .on_toggle_maybe(
                    (state.dht.is_none() && !state.dht_starting)
                        .then_some(Message::RelayModeChanged as fn(bool) -> Message),
                ),
            text(if state.dht_offline {
                "Offline relay capacity is controlled by relay.offline_server_enabled in config.toml (true by default). Offline mode keeps previously verified members of the last selected room authorized beyond their signed announcement lease; local blocks still apply until Matrix reconnects and reconciles membership."
            } else if state.dht.is_some() || state.dht_starting {
                "Matrix-connected relay mode is fixed while the P2P worker is running. Restart P2P to change it."
            } else {
                "When enabled, this device can relay peer connections for members of the selected room. Offline P2P has a separate default-on setting in config.toml."
            }).size(12),
            button(if state.dht_starting { "Starting offline P2P…" } else if state.dht.is_some() { "Offline P2P is running" } else { "Start offline P2P" })
                .on_press_maybe((!state.busy && !state.dht_starting && state.dht.is_none()).then_some(Message::StartOfflineP2p)),
            text("Offline mode restores the saved P2P identity, cached room members, and provider snapshots without Matrix. Previously verified membership for the last selected room remains usable offline beyond its original 15-minute announcement lease. Local blocks still apply immediately; Matrix reconnect reconciles room membership.")
                .size(12),
            row![
                button("Network").style(button::secondary)
                    .on_press_maybe(state.dht.is_some().then_some(Message::OpenNetwork)),
                button("Browse cached room seeds").style(button::secondary)
                    .on_press_maybe((state.dht.is_some() && !state.room_id.is_empty()).then_some(Message::OpenSwarm)),
            ]
            .spacing(8)
            .wrap(),
            text(&state._status).size(12),
        ]
        .spacing(9)
        .width(Length::Fill),
    )
}

fn room_picker_view(state: &App) -> Element<'_, Message> {
    setup_page(
        column![
            text("TheMatrix").size(16),
            text("Choose an encrypted room").size(32),
            text(format!("Signed in as {}", state.matrix.as_ref().map(MatrixController::user_id).unwrap_or_else(|| "unknown".to_owned()))).size(14),
            container(
                column![
                    text("Create a new room").size(18),
                    text("Create a private Matrix room with end-to-end encryption enabled."),
                    button(if state.busy { "Working…" } else { "Create encrypted room" })
                        .on_press_maybe((!state.busy).then_some(Message::CreateRoom)),
                ]
                .spacing(12)
                .padding(18)
            )
            .width(Length::Fill)
            .style(container::rounded_box),
            container(
                column![
                    text("Join an existing room").size(18),
                    text_input("Room ID or alias (!…:server / #…:server)", &state.room_id)
                        .on_input(Message::RoomIdChanged),
                    button(if state.busy { "Working…" } else { "Join room and enable E2EE" })
                        .on_press_maybe((!state.busy && !state.room_id.trim().is_empty()).then_some(Message::JoinRoom)),
                ]
                .spacing(12)
                .padding(18)
            )
            .width(Length::Fill)
            .style(container::rounded_box),
            text("Pending Matrix invitations are accepted automatically. After the room is fully synced, TheMatrix opens it in the chat window.").size(13),
        ]
        .spacing(16)
        .width(Length::Fill),
    )
}

fn setup_page<'a>(content: iced::widget::Column<'a, Message>) -> Element<'a, Message> {
    let card = container(content)
        .padding(24)
        .width(Length::Fill)
        .max_width(600)
        .style(container::rounded_box);
    scrollable(container(card).padding(16).center_x(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn chat_view(state: &App) -> Element<'_, Message> {
    let search = state.member_search.trim().to_lowercase();
    let mut visible_members = state
        .room_members
        .iter()
        .filter(|member| {
            search.is_empty()
                || member.display_name.to_lowercase().contains(&search)
                || member.user_id.to_lowercase().contains(&search)
        })
        .collect::<Vec<_>>();

    match state.member_sort {
        MemberSort::Name => visible_members.sort_by_key(|member| {
            (member.display_name.to_lowercase(), member.user_id.clone())
        }),
        MemberSort::Presence => visible_members.sort_by_key(|member| {
            (member_presence_rank(member.presence), member.display_name.to_lowercase())
        }),
        MemberSort::Membership => visible_members.sort_by_key(|member| {
            (if member.membership == "joined" { 0 } else { 1 }, member.display_name.to_lowercase())
        }),
    }

    let shown = visible_members.len();
    let members = visible_members.into_iter().fold(column![], |list, member| {
        let membership = if member.membership == "joined" { "JOINED" } else { "INVITED" };
        let trust = if member.trusted { "TRUSTED" } else { "NOT TRUSTED" };
        let presence = match member.presence {
            MemberPresence::Online => "Matrix online",
            MemberPresence::Unavailable => "Matrix away",
            MemberPresence::Offline => "Matrix offline",
            MemberPresence::Unknown => "Matrix unknown",
        };
        let peer_ids = state.peer_ids_by_user.get(&member.user_id);
        let p2p_known = peer_ids.is_some_and(|peers| !peers.is_empty());
        let p2p_status = peer_ids
            .and_then(|peers| peers.iter().find(|peer_id| state.connected_peer_ids.contains(*peer_id)))
            .map(|peer_id| network_peer_status(state, peer_id))
            .unwrap_or_else(|| {
                if peer_ids.is_some_and(|peers| {
                    !peers.is_empty() && peers.iter().all(|peer_id| state.blocked_peer_ids.contains(peer_id))
                }) {
                    "P2P BLOCKED".to_owned()
                } else if p2p_known {
                    "P2P announced, not connected".to_owned()
                } else {
                    "P2P unknown".to_owned()
                }
            });
        list.push(
            container(
                column![
                    row![
                        text(&member.display_name).size(14),
                        space().width(Length::Fill),
                        text(membership).size(10),
                    ],
                    text(&member.user_id).size(11),
                    text(format!("{presence} · {p2p_status}")).size(11),
                    text(trust).size(10),
                ]
                .spacing(3)
                .width(Length::Fill),
            )
            .padding(8)
            .width(Length::Fill)
            .style(container::rounded_box),
        )
    });

    let timeline = state.room_timeline.iter().fold(
        column![text("Conversation").size(18)],
        |list, entry| match &entry.content {
            RoomTimelineContent::Chat { body } => list.push(
                container(
                    column![
                        text(&entry.sender).size(12),
                        text(body).size(14),
                    ]
                    .spacing(4),
                )
                .padding(10)
                .width(Length::Fill)
                .style(container::rounded_box),
            ),
            RoomTimelineContent::FileShared { filename, total_bytes, .. } => list.push(
                container(
                    column![
                        text(format!("{} shared a file", entry.sender)).size(12),
                        text(format!("📎 {filename}")).size(14),
                        text(format!("{total_bytes} bytes · encrypted file share")).size(11),
                    ]
                    .spacing(4),
                )
                .padding(10)
                .width(Length::Fill)
                .style(container::rounded_box),
            ),
        },
    );

    let timeline = if state.room_timeline.is_empty() {
        timeline.push(text("Send the first message or share a file with this room.").size(14))
    } else {
        timeline
    }.spacing(8);

    let file_popup: Element<'_, Message> = container(
        column![
            row![
                text("Share a file").size(17),
                space().width(Length::Fill),
                button("×").on_press(Message::CloseComposerPopup),
            ],
            row![
                text_input("File path", &state.file_path)
                    .on_input(Message::FilePathChanged)
                    .width(Length::Fill),
                button("Browse…").on_press(Message::PickFile),
            ]
            .spacing(8),
            button("Share file…").on_press_maybe(
                (!state.busy && !state.file_path.trim().is_empty())
                    .then_some(Message::ShareClicked)
            ),
        ]
        .spacing(9),
    )
    .padding(12)
    .width(Length::Fill)
    .style(container::rounded_box)
    .into();

    let invite_popup: Element<'_, Message> = container(
        column![
            row![
                text("Invite a room member").size(17),
                space().width(Length::Fill),
                button("×").on_press(Message::CloseComposerPopup),
            ],
            text_input("Matrix user ID to invite", &state.user_id)
                .on_input(Message::UserIdChanged),
            row![
                button("Allow as sender")
                    .on_press_maybe((!state.busy && !state.user_id.trim().is_empty())
                        .then_some(Message::AuthorizeOnly)),
                button("Invite…")
                    .on_press_maybe((!state.busy && !state.user_id.trim().is_empty())
                        .then_some(Message::InviteClicked)),
            ]
            .spacing(8),
        ]
        .spacing(9),
    )
    .padding(12)
    .width(Length::Fill)
    .style(container::rounded_box)
    .into();

    // Search and sort controls remain fixed while the room's full member list scrolls.
    let sidebar = column![
        row![
            text(format!("Room members · {}", state.room_members.len())).size(17),
            space().width(Length::Fill),
            text(format!("{shown} shown")).size(11),
        ],
        text_input("Search name or Matrix ID", &state.member_search)
            .on_input(Message::MemberSearchChanged),
        row![
            button(if state.member_sort == MemberSort::Name { "✓ Name" } else { "Name" })
                .on_press(Message::MemberSortChanged(MemberSort::Name)),
            button(if state.member_sort == MemberSort::Presence { "✓ Presence" } else { "Presence" })
                .on_press(Message::MemberSortChanged(MemberSort::Presence)),
            button(if state.member_sort == MemberSort::Membership { "✓ Membership" } else { "Membership" })
                .on_press(Message::MemberSortChanged(MemberSort::Membership)),
        ]
        .spacing(4),
        row![
            button("Save participants…")
                .on_press_maybe((state.matrix.is_some() && !state.busy)
                    .then_some(Message::ExportRoomParticipants))
                .width(Length::Fill),
            button("Restore from file…")
                .on_press_maybe((state.matrix.is_some() && !state.busy)
                    .then_some(Message::ImportRoomParticipants))
                .width(Length::Fill),
        ]
        .spacing(4),
        scrollable(if shown == 0 {
            members.push(text(if search.is_empty() { "No room members yet." } else { "No members match your search." }).size(14))
        } else { members }).height(Length::Fill),
    ]
    .spacing(8)
    .height(Length::Fill);

    // Share and invite panels open below the composer row and span the full
    // width of the conversation pane instead of staying beside their icons.
    let composer_popup: Element<'_, Message> = match state.composer_popup {
        ComposerPopup::None => space().height(Length::Fixed(0.0)).into(),
        ComposerPopup::File => file_popup,
        ComposerPopup::Invite => invite_popup,
    };

    // Keep the message editor and Send action together on the first row.
    // Room actions live on a separate row below so they do not squeeze the
    // available width of the message input on narrower chat windows.
    let composer_input = row![
        text_input("Write a message to this room…", &state.chat_draft)
            .on_input(Message::ChatDraftChanged)
            .on_submit(Message::SendChat)
            .width(Length::Fill),
        button("Send")
            .on_press_maybe((!state.busy && !state.chat_draft.trim().is_empty()).then_some(Message::SendChat)),
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center);

    let composer_actions = row![
        button("Share file").style(button::secondary).on_press(Message::ToggleFilePopup),
        button("Invite").style(button::secondary).on_press(Message::ToggleInvitePopup),
        button("Downloads").style(button::secondary).on_press(Message::OpenDownloads),
        button("Network").style(button::secondary).on_press(Message::OpenNetwork),
        button(if state.dht_offline {
            "Offline P2P active"
        } else {
            "Disconnect Matrix · keep P2P running"
        })
        .style(button::secondary)
        .on_press_maybe(
            (state.dht.is_some() && !state.dht_offline && state.matrix.is_some()
                && !state.busy && !state.dht_starting && !state.dht_attaching)
                .then_some(Message::StartOfflineP2p),
        ),
        button("Activity").style(button::secondary).on_press(Message::OpenLog),
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center)
    .wrap();

    let composer_bar = column![composer_input, composer_actions].spacing(8);

    let active_transfers = state.transfer_queue.iter().filter(|item| {
        matches!(item.phase, TransferPhase::Preparing | TransferPhase::Transferring)
    }).count();
    let transfer_rows = state.transfer_queue.iter()
        .filter(|item| !matches!(item.phase, TransferPhase::Available | TransferPhase::Unavailable))
        .rev().take(8).fold(
        column![text(format!("Transfers · {active_transfers} active")).size(13)],
        |list, item| {
            let direction = match item.direction {
                TransferDirection::Incoming => "Receiving",
                TransferDirection::Outgoing => "Sharing",
            };
            let is_offer = item.direction == TransferDirection::Outgoing
                && item.phase == TransferPhase::Offered;
            let phase = match item.phase {
                TransferPhase::Preparing => "Preparing",
                TransferPhase::Discovering => "Finding peers",
                TransferPhase::DiscoveryFailed => "Peer search failed",
                TransferPhase::Transferring => "Transferring",
                TransferPhase::Available => "Available from peers",
                TransferPhase::Unavailable => "No P2P providers",
                TransferPhase::FallbackPending => "Waiting for Matrix fallback",
                TransferPhase::Offered => "Offer published",
                TransferPhase::Complete => "Complete",
                TransferPhase::Failed => "Failed",
                TransferPhase::Cancelled => "Cancelled",
            };
            let ratio = if item.total_bytes == 0 {
                if item.phase == TransferPhase::Complete { 1.0 } else { 0.0 }
            } else {
                (item.completed_bytes as f64 / item.total_bytes as f64).clamp(0.0, 1.0) as f32
            };
            let progress: Element<'_, Message> = if is_offer {
                text("Recipient download progress is not available for P2P offers")
                    .size(10)
                    .into()
            } else {
                container(progress_bar(0.0..=1.0, ratio)).width(Length::Fill).into()
            };
            let amount = if is_offer {
                "Encrypted offer published to the room".to_owned()
            } else {
                format!(
                    "{} / {} · {:.0}%",
                    format_bytes(item.completed_bytes.min(item.total_bytes)),
                    format_bytes(item.total_bytes),
                    ratio * 100.0
                )
            };
            let amount = match item.provider_count {
                Some(count) if item.direction == TransferDirection::Incoming =>
                    format!("{amount} · {count} peer(s) advertising"),
                _ => amount,
            };
            list.push(
                column![
                    row![
                        text(format!("{direction} · {}", item.filename)).size(12),
                        space().width(Length::Fill),
                        text(phase).size(11),
                    ],
                    progress,
                    text(amount).size(10),
                    text(transfer_eta_label(state, item)).size(10),
                ]
                .spacing(3)
            )
        },
    );
    let transfer_panel: Element<'_, Message> = if state.transfer_queue.is_empty() {
        space().into()
    } else {
        container(scrollable(transfer_rows).height(Length::Fixed(116.0)))
            .padding(8)
            .width(Length::Fill)
            .style(container::rounded_box)
            .into()
    };
    let drag_hint: Element<'_, Message> = if state.drag_drop_hovered {
        container(text("Drop a file to attach it to this room"))
            .padding(10)
            .width(Length::Fill)
            .style(container::rounded_box)
            .into()
    } else {
        space().into()
    };
    let composer = column![drag_hint, transfer_panel, composer_bar, composer_popup].spacing(8);

    let conversation = column![
        scrollable(timeline).height(Length::Fill),
        composer,
    ]
    .spacing(10)
    .height(Length::Fill);

    let content = column![
        row![
            column![
                text("TheMatrix").size(28),
                text("Room ID · select, copy or paste").size(11),
                text_input("Matrix room ID", &state.room_id_copy_field)
                    .on_input(Message::RoomIdCopyFieldChanged),
                text("Editing this field does not change the active room.")
                    .size(10),
            ]
            .spacing(3),
            space().width(Length::Fill),
            checkbox(state.auto_download)
                .label("Automatically download verified files")
                .on_toggle_maybe(
                    state.matrix.is_some().then_some(Message::AutoDownloadChanged as fn(bool) -> Message),
                ),
        ]
        .spacing(12),
        row![
            container(sidebar)
                .width(Length::FillPortion(1))
                .height(Length::Fill),
            container(conversation)
                .padding(12)
                .width(Length::FillPortion(3))
                .height(Length::Fill)
                .style(container::rounded_box),
        ]
        .spacing(14)
        .height(Length::Fill),
    ]
    .spacing(14)
    .padding(18)
    .height(Length::Fill);

    let base: Element<'_, Message> = content.into();
    let dialog: Option<Element<'_, Message>> = match state.modal {
        Modal::ConfirmInvite => Some(
            column![
                text("Confirm Matrix invitation").size(21),
                text(format!(
                    "Add {} to this installation's local sender allow-list and invite that account to the selected room? Pre-invitation encrypted history will not be shared automatically; future room messages remain end-to-end encrypted.",
                    state.user_id
                )),
                row![
                    button("Confirm invite").on_press(Message::ConfirmInvite),
                    button("Cancel").on_press(Message::CloseModal),
                ]
                .spacing(10),
            ]
            .spacing(10)
            .into(),
        ),
        Modal::ConfirmShare => Some(
            column![
                text("Confirm file transfer").size(21),
                text(format!(
                    "Send {} to every joined member of the encrypted Matrix room?",
                    state.file_path
                )),
                text("Every eligible device in this encrypted room can receive the transfer key."),
                row![
                    button("Encrypt and share").on_press(Message::ConfirmShare),
                    button("Cancel").on_press(Message::CloseModal),
                ]
                .spacing(10),
            ]
            .spacing(10)
            .into(),
        ),
        Modal::None => None,
    };

    if let Some(dialog) = dialog {
        let overlay = container(
            container(dialog)
                .padding(24)
                .max_width(560)
                .style(container::rounded_box),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(container::dark);
        stack![base, opaque(overlay)].into()
    } else {
        base
    }
}



fn upsert_remote_recipient_progress(
    state: &mut App,
    updates: Vec<RemoteRecipientProgress>,
) {
    for mut update in updates {
        update.completed_bytes = update.completed_bytes.min(update.total_bytes);
        if let Some(existing) = state.remote_recipient_progress.iter_mut().find(|item| {
            item.transfer_id == update.transfer_id
                && item.recipient_peer_id == update.recipient_peer_id
        }) {
            *existing = update;
        } else {
            state.remote_recipient_progress.push(update);
        }
    }
    if state.remote_recipient_progress.len() > 200 {
        let excess = state.remote_recipient_progress.len() - 200;
        state.remote_recipient_progress.drain(0..excess);
    }
}

fn remote_recipient_progress_view(
    updates: &[RemoteRecipientProgress],
) -> Element<'_, Message> {
    if updates.is_empty() {
        return container(
            text("Recipient progress appears here when peers report their download status over libp2p.")
                .size(11),
        )
        .padding(13)
        .width(Length::Fill)
        .style(container::rounded_box)
        .into();
    }

    updates.iter().rev().take(40).fold(column![], |list, update| {
        let ratio = if update.total_bytes == 0 {
            0.0
        } else {
            (update.completed_bytes as f64 / update.total_bytes as f64)
                .clamp(0.0, 1.0) as f32
        };
        let status = if update.complete { "COMPLETE" } else { "RECEIVING" };
        list.push(
            container(
                column![
                    row![
                        column![
                            text(update.filename.clone()).size(13),
                            text(format!("Recipient · {}", update.recipient_peer_id)).size(9),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        text(status).size(9),
                    ]
                    .align_y(iced::Alignment::Center),
                    progress_bar(0.0..=1.0, ratio),
                    text(format!(
                        "{} of {} · {:.0}%",
                        format_bytes(update.completed_bytes),
                        format_bytes(update.total_bytes),
                        ratio * 100.0,
                    ))
                    .size(10),
                ]
                .spacing(7)
                .width(Length::Fill),
            )
            .padding(12)
            .width(Length::Fill)
            .style(container::rounded_box),
        )
    }).into()
}

fn upsert_transfer_progress(state: &mut App, updates: Vec<TransferProgress>) {
    for update in updates {
        let previous_phase = state.transfer_queue.iter()
            .find(|entry| entry.transfer_id == update.transfer_id)
            .map(|entry| entry.phase);
        if update.phase == TransferPhase::Transferring
            && previous_phase != Some(TransferPhase::Transferring)
        {
            state.transfer_started_at.insert(update.transfer_id.clone(), (Instant::now(), update.completed_bytes));
        } else {
            state.transfer_started_at.entry(update.transfer_id.clone())
                .or_insert_with(|| (Instant::now(), update.completed_bytes));
        }
        if let Some(existing) = state
            .transfer_queue
            .iter_mut()
            .find(|entry| entry.transfer_id == update.transfer_id)
        {
            *existing = update;
        } else {
            state.transfer_queue.push(update);
        }
    }
    // Keep the visible queue useful without letting it grow like the activity log.
    if state.transfer_queue.len() > 60 {
        let remove = state.transfer_queue.len() - 60;
        let removed: Vec<String> = state.transfer_queue.drain(0..remove)
            .map(|item| item.transfer_id).collect();
        for transfer_id in removed {
            state.transfer_started_at.remove(&transfer_id);
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn member_presence_rank(presence: MemberPresence) -> u8 {
    match presence {
        MemberPresence::Online => 0,
        MemberPresence::Unavailable => 1,
        MemberPresence::Offline => 2,
        MemberPresence::Unknown => 3,
    }
}

fn network_view(state: &App) -> Element<'_, Message> {
    let relay_directory_records = state.dht.as_ref()
        .map(DhtHandle::relay_directory_records)
        .unwrap_or_default();
    let relay_directory_rows = relay_directory_records.iter().fold(column![], |list, record| {
        let direct = record.addresses.iter()
            .filter(|address| !address.contains("/p2p-circuit/"))
            .count();
        let circuits = record.addresses.len().saturating_sub(direct);
        let short_peer = record.peer_id.chars().take(14).collect::<String>();
        list.push(container(column![
            text(format!("{short_peer} · {}", record.matrix_user_id)).size(10),
            text(format!("Direct routes: {direct} · Circuit routes: {circuits} · Signed lease expires: {}", record.expires_at)).size(10),
        ].spacing(3)).padding(7).width(Length::Fill).style(container::rounded_box))
    });
    let mut peers = state.peer_ids_by_user.iter()
        .flat_map(|(user_id, peer_ids)| peer_ids.iter().map(move |peer_id| (user_id.clone(), peer_id.clone())))
        .collect::<Vec<_>>();
    // Keep disconnected and blocked records visible so an operator can still
    // inspect or unblock a peer after its Matrix withdrawal event.
    for peer_id in state.blocked_peer_ids.union(&state.connected_peer_ids) {
        if !peers.iter().any(|(_, known_peer_id)| known_peer_id == peer_id) {
            peers.push(("(not currently announced)".to_owned(), peer_id.clone()));
        }
    }
    peers.sort_by(|left, right| left.1.cmp(&right.1));
    let rows = peers.into_iter().fold(column![], |list, (user_id, peer_id)| {
        let blocked = state.blocked_peer_ids.contains(&peer_id);
        let status = network_peer_status(state, &peer_id);
        let capabilities = state.peer_capabilities_by_id.get(&peer_id)
            .map(|items| items.join(", ")).filter(|items| !items.is_empty())
            .unwrap_or_else(|| "legacy / unknown capabilities".to_owned());
        list.push(container(column![
            row![
                text(status).size(10),
                space().width(Length::Fill),
                button("Select ID").on_press(Message::SelectPeer(peer_id.clone())),
                button(if blocked { "Unblock" } else { "Block" }).on_press(Message::BlockPeer(peer_id.clone())),
            ].spacing(6),
            text(peer_id).size(12),
            text(user_id).size(11),
            text(format!("Capabilities: {capabilities}")).size(10),
        ].spacing(4)).padding(9).width(Length::Fill).style(container::rounded_box))
    });
    let network_connected = state.dht.as_ref().is_some_and(DhtHandle::is_connected_to_network);
    let network_status = if state.dht.is_none() { "DHT worker not running" }
        else if network_connected { "At least one libp2p connection is active" }
        else { "DHT worker running · waiting for peers" };
    let relay_selected = if state.dht_offline {
        crate::config::current().relay.offline_server_enabled
    } else {
        state.relay_mode
    };
    let relay_bytes = crate::config::current().relay.max_circuit_bytes;
    let active_relay_server = state.dht.as_ref().map(DhtHandle::is_relay_server_enabled);
    let relay_status = network_relay_status(
        active_relay_server,
        relay_selected,
        state.dht_starting,
        relay_bytes,
    );
    container(column![
        row![
            column![
                text("Network").size(25),
                text(network_status).size(12),
                text("Live connection and libp2p ping health · refreshes every 200 ms").size(10),
                text(relay_status).size(11),
            ].spacing(3),
            space().width(Length::Fill),
            button(if state.dht_offline { "Offline P2P active" } else { "Switch to offline P2P" })
                .on_press_maybe((state.dht.is_some() && !state.dht_offline && !state.busy && !state.dht_attaching)
                    .then_some(Message::StartOfflineP2p)),
            button("Close").style(button::secondary).on_press(Message::CloseNetwork),
        ],
        row![
            checkbox(state.relay_only_mode)
                .label("Relay-only mode · use signed Circuit Relay v2 paths for room peers")
                .on_toggle(Message::RelayOnlyModeChanged),
        ].spacing(8),
        text("When enabled, direct room-peer sessions are closed and reconnects use signed circuit routes only. Direct transport to upstream relay servers remains necessary for reservation control. This setting is saved to config.toml.").size(10),
        text("Your advertised bootstrap address · select and copy").size(12),
        text_input("No verified local address advertised yet", &state.bootstrap_address_copy_field)
            .on_input(Message::BootstrapAddressCopyFieldChanged),
        text("Add another peer's shared bootstrap multiaddress").size(12),
        row![
            text_input("/ip4/.../tcp/.../p2p/<peer-id>", &state.bootstrap_address_input)
                .on_input(Message::BootstrapAddressInputChanged).width(Length::Fill),
            button("Add peer").on_press_maybe((!state.bootstrap_address_input.trim().is_empty() && state.dht.is_some()).then_some(Message::AddBootstrapAddress)),
        ].spacing(8),
        text(format!("Known room peers · {} · Connected · {} · Healthy · {} · Degraded · {} · Blocked · {}",
            peers_count(&state.peer_ids_by_user),
            state.connected_peer_ids.len(),
            state.peer_health.values().filter(|health| health.status == PeerHealthStatus::Healthy).count(),
            state.peer_health.values().filter(|health| health.status == PeerHealthStatus::Degraded).count(),
            state.blocked_peer_ids.len())).size(12),
        text("Select a peer ID below to copy it. Blocking persists locally and suppresses future dials.").size(11),
        text(format!("Verified distributed relay directory · {} relay peer(s)", relay_directory_records.len())).size(12),
        scrollable(relay_directory_rows).height(Length::Fixed(150.0)),
        text_input("Selected Peer ID · select and copy", &state.selected_peer_id)
            .on_input(Message::SelectPeer),
        scrollable(rows).height(Length::Fill),
    ].spacing(12).padding(20).width(Length::Fill).height(Length::Fill))
        .width(Length::Fill).height(Length::Fill).into()
}
fn network_peer_status(state: &App, peer_id: &str) -> String {
    if state.blocked_peer_ids.contains(peer_id) { return "BLOCKED".to_owned(); }
    if !state.connected_peer_ids.contains(peer_id) { return "ANNOUNCED · NOT CONNECTED".to_owned(); }

    let route = state.peer_connection_details.get(peer_id)
        .map(|(relayed, established_ms)| format!(
            "{} · established in {established_ms} ms",
            if *relayed { "RELAYED" } else { "DIRECT" }
        )).unwrap_or_else(|| "route pending".to_owned());
    let health = match state.peer_health.get(peer_id) {
        Some(health) => match health.status {
            PeerHealthStatus::Checking => "CHECKING".to_owned(),
            PeerHealthStatus::Healthy => format!("HEALTHY · RTT {} ms", health.last_rtt_ms.unwrap_or_default()),
            PeerHealthStatus::Degraded => format!("DEGRADED · {} consecutive ping failures", health.consecutive_failures),
            PeerHealthStatus::Unsupported => "PING UNSUPPORTED".to_owned(),
        },
        None => "CHECKING".to_owned(),
    };
    format!("CONNECTED · {route} · {health}")
}

fn network_relay_status(
    active_relay_server: Option<bool>,
    relay_selected: bool,
    relay_starting: bool,
    relay_bytes: u64,
) -> String {
    match active_relay_server {
        Some(enabled) => relay_server_status(enabled, relay_bytes),
        None if relay_starting && relay_selected => {
            "Relay server selected · starting with the P2P worker".to_owned()
        }
        None if relay_selected => {
            "Relay server selected · will be enabled when P2P networking starts".to_owned()
        }
        None => relay_server_status(false, relay_bytes),
    }
}

fn relay_server_status(enabled: bool, relay_bytes: u64) -> String {
    if !enabled {
        return "Relay server disabled · relay client remains available".to_owned();
    }
    if relay_bytes == 0 {
        "Relay server enabled · per-circuit byte budget unlimited".to_owned()
    } else {
        format!("Relay server enabled · per-circuit budget {}", format_bytes(relay_bytes))
    }
}

fn has_invited_member_joined(previous: &[RoomMemberInfo], current: &[RoomMemberInfo]) -> bool {
    current.iter().any(|member| {
        member.membership == "joined"
            && previous.iter().any(|previous| {
                previous.user_id == member.user_id && previous.membership == "invited"
            })
    })
}

fn peers_count(peers: &HashMap<String, HashSet<String>>) -> usize {
    peers.values().map(HashSet::len).sum()
}
fn diagnostics_report(state: &App) -> String {
    let mut report = format!(
        "TheMatrix diagnostics\nVersion: {}\nDHT running: {}\nConnected peers: {}\nBlocked peers: {}\nKnown room peers: {}\n",
        env!("CARGO_PKG_VERSION"), state.dht.is_some(), state.connected_peer_ids.len(),
        state.blocked_peer_ids.len(), peers_count(&state.peer_ids_by_user),
    );
    if let Some(address) = state.bootstrap_address_updates.as_ref()
        .and_then(|receiver| receiver.borrow().clone())
    { report.push_str(&format!("Local advertised address: {address}\n")); }
    report.push_str("\nPeer inventory (Matrix user ID / Peer ID / connection state):\n");
    let mut peers = state.peer_ids_by_user.iter()
        .flat_map(|(user_id, ids)| ids.iter().map(move |id| (user_id, id))).collect::<Vec<_>>();
    peers.sort_by(|a,b| a.1.cmp(b.1));
    for (user_id, peer_id) in peers {
        let status = network_peer_status(state, peer_id);
        let caps = state.peer_capabilities_by_id.get(peer_id).map(|v| v.join(", ")).unwrap_or_default();
        report.push_str(&format!("{user_id} / {peer_id} / {status} / {caps}\n"));
    }
    report.push_str("\nLive P2P connections (Peer ID / Matrix association / route):\n");
    let mut live_peer_ids = state.connected_peer_ids.iter().collect::<Vec<_>>();
    live_peer_ids.sort();
    for peer_id in live_peer_ids {
        let owners = state.peer_ids_by_user.iter()
            .filter(|(_, ids)| ids.contains(peer_id))
            .map(|(user_id, _)| user_id.as_str())
            .collect::<Vec<_>>();
        let association = if owners.is_empty() {
            "(not mapped to a current room announcement)".to_owned()
        } else {
            owners.join(", ")
        };
        let route = state.peer_connection_details.get(peer_id)
            .map(|(relayed, elapsed)| format!(
                "{} · established in {elapsed} ms",
                if *relayed { "relayed" } else { "direct" }
            ))
            .unwrap_or_else(|| "route details unavailable".to_owned());
        report.push_str(&format!("{peer_id} / {association} / {route}\n"));
    }
    let announced_without_connection = state.peer_ids_by_user.iter()
        .flat_map(|(user_id, ids)| ids.iter().map(move |peer_id| (user_id, peer_id)))
        .filter(|(_, peer_id)| {
            !state.connected_peer_ids.contains(*peer_id)
                && !state.blocked_peer_ids.contains(*peer_id)
        })
        .collect::<Vec<_>>();
    report.push_str("\nRoom-announced peers without an active P2P session:\n");
    for (user_id, peer_id) in announced_without_connection {
        report.push_str(&format!("{user_id} / {peer_id}\n"));
    }
    report.push_str("\nRecent application activity (newest first):\n");
    for entry in state.event_log.iter().rev().take(200) {
        report.push_str(entry); report.push_str("\n\n");
    }
    report.push_str("\nThis report excludes Matrix passwords, access tokens, session files, and private libp2p keys. It may contain Matrix user IDs, Peer IDs, IP addresses, and diagnostic messages. Review before sharing.\n");
    report
}

fn replace_room_peer_snapshot(state: &mut App, peers: Vec<RoomPeerInfo>) {
    state.peer_ids_by_user.clear();
    state.peer_capabilities_by_id.clear();
    for peer in peers {
        state.peer_ids_by_user.entry(peer.user_id).or_default().insert(peer.peer_id.clone());
        state.peer_capabilities_by_id.insert(peer.peer_id, peer.capabilities);
    }
}

fn upsert_room_offer(offers: &mut Vec<RoomFileOffer>, item: RoomFileOffer) -> bool {
    if offers.iter().any(|existing| existing.offer.transfer_id == item.offer.transfer_id) {
        return false;
    }
    // Keep the complete authorized room offer history. The old fixed 2,500
    // item truncation hid older files even though Matrix history had replayed
    // them and their P2P provider records could still be live.
    offers.push(item);
    true
}

fn p2p_offers(state: &App) -> Vec<FileOffer> {
    state.peer_offers.iter().rev().map(|item| item.offer.clone()).collect()
}

fn provider_discovery_tasks(dht: DhtHandle, offers: Vec<FileOffer>) -> Vec<Task<Message>> {
    offers.into_iter().take(MAX_AUTOMATIC_PROVIDER_SEARCHES).map(|offer| {
        let dht = dht.clone();
        Task::perform(
            async move {
                dht.discover_providers(offer).await
                    .map_err(|error| format!("{error:#}"))
            },
            Message::ProviderSearchQueued,
        )
    }).collect()
}

fn p2p_offer_for_transfer(state: &App, transfer_id: &str) -> Option<FileOffer> {
    state.peer_offers.iter()
        .find(|item| item.offer.transfer_id == transfer_id)
        .map(|item| item.offer.clone())
}

fn swarm_seed_for_transfer(state: &App, transfer_id: &str) -> Option<RoomSeededFile> {
    state.dht.as_ref()?.room_seed_inventory().into_iter()
        .find(|item| item.offer.transfer_id == transfer_id)
}

fn swarm_offer_for_transfer(state: &App, transfer_id: &str) -> Option<FileOffer> {
    swarm_seed_for_transfer(state, transfer_id).map(|seed| seed.offer)
}

fn swarm_provider_label(state: &App, peer_id: &str) -> String {
    let identity = state.peer_ids_by_user.iter()
        .find(|(_, peer_ids)| peer_ids.contains(peer_id))
        .map(|(user_id, _)| user_id.clone())
        .unwrap_or_else(|| format!("Peer {}", peer_id.chars().take(14).collect::<String>()));
    let connection = if state.connected_peer_ids.contains(peer_id) {
        "connected"
    } else {
        "not connected"
    };
    format!("{identity} ({connection})")
}

fn transfer_eta_label(state: &App, progress: &TransferProgress) -> String {
    if progress.phase != TransferPhase::Transferring || progress.completed_bytes >= progress.total_bytes {
        return String::new();
    }
    let Some((started, initial_bytes)) = state.transfer_started_at.get(&progress.transfer_id) else {
        return "ETA calculating…".to_owned();
    };
    let elapsed = started.elapsed().as_secs_f64();
    let transferred = progress.completed_bytes.saturating_sub(*initial_bytes);
    if elapsed < 1.5 || transferred == 0 { return "ETA calculating…".to_owned(); }
    let speed = transferred as f64 / elapsed;
    if !speed.is_finite() || speed < 1.0 { return "ETA unavailable".to_owned(); }
    let seconds = (progress.total_bytes.saturating_sub(progress.completed_bytes) as f64 / speed).ceil() as u64;
    format!("ETA {} · {}/s", format_duration(seconds), format_bytes(speed as u64))
}

fn format_duration(seconds: u64) -> String {
    if seconds < 60 { return "less than a minute".to_owned(); }
    let minutes = seconds / 60;
    if minutes < 60 { format!("{minutes} min") } else {
        let hours = minutes / 60;
        let remaining = minutes % 60;
        if remaining == 0 { format!("{hours} hr") } else { format!("{hours} hr {remaining} min") }
    }
}

fn is_active_transfer_phase(phase: TransferPhase) -> bool {
    matches!(phase, TransferPhase::Preparing | TransferPhase::Transferring | TransferPhase::Offered)
}

/// A failed or exhausted lookup can always be restarted with a manual request.
/// Discovery and transfer phases already have a live worker job and must not
/// offer a duplicate retry button.
fn can_retry_p2p_download(
    phase: Option<TransferPhase>,
    provider_count: Option<usize>,
) -> bool {
    if matches!(
        phase,
        Some(
            TransferPhase::Preparing
                | TransferPhase::Discovering
                | TransferPhase::Transferring
        )
    ) {
        return false;
    }
    matches!(
        phase,
        Some(TransferPhase::Failed | TransferPhase::DiscoveryFailed | TransferPhase::Cancelled)
    ) || provider_count == Some(0)
}

fn downloads_view(state: &App) -> Element<'_, Message> {
    // Provider discovery is activity, but it is not yet a file transfer. Keep
    // the transfer counter and progress list reserved for bytes being prepared
    // or moved; the offer card reports its own live search state.
    let active_count = state.transfer_queue.iter()
        .filter(|item| is_active_transfer_phase(item.phase))
        .count();
    let completed_count = state.transfer_queue.iter()
        .filter(|item| item.phase == TransferPhase::Complete).count();
    let failed_count = state.transfer_queue.iter()
        .filter(|item| matches!(item.phase, TransferPhase::Failed | TransferPhase::Cancelled)).count();
    let mut offers = p2p_offers(state);
    if let Some(dht) = state.dht.as_ref() {
        for seeded in dht.room_seed_inventory() {
            if !offers.iter().any(|offer| offer.transfer_id == seeded.offer.transfer_id) {
                offers.push(seeded.offer);
            }
        }
    }
    offers.sort_by(|left, right| left.filename.cmp(&right.filename)
        .then_with(|| left.transfer_id.cmp(&right.transfer_id)));
    let seeded_files = state.dht.as_ref()
        .map(DhtHandle::seeded_files)
        .unwrap_or_default();
    let p2p_status = if state.dht.is_none() {
        "P2P worker offline"
    } else if state.dht.as_ref().is_some_and(DhtHandle::is_connected_to_network) {
        "P2P connected"
    } else {
        "P2P waiting for peers"
    };

    let section_title = |title: &'static str, count: usize| {
        row![
            text(title).size(16),
            space().width(Length::Fill),
            text(count.to_string()).size(11),
        ]
        .align_y(iced::Alignment::Center)
    };

    let empty_state = |heading: &'static str, detail: &'static str| -> Element<'_, Message> {
        container(
            column![
                text("—").size(22),
                text(heading).size(13),
                text(detail).size(11),
            ]
            .spacing(5)
            .align_x(iced::Alignment::Center)
            .width(Length::Fill),
        )
        .padding(20)
        .width(Length::Fill)
        .style(container::rounded_box)
        .into()
    };

    let active_rows = state.transfer_queue.iter()
        .filter(|item| is_active_transfer_phase(item.phase))
        .rev()
        .fold(column![], |list, item| {
            let ratio = if item.total_bytes == 0 {
                0.0
            } else {
                (item.completed_bytes as f64 / item.total_bytes as f64).clamp(0.0, 1.0) as f32
            };
            let (action, state_label) = match item.phase {
                TransferPhase::Preparing => ("PREPARING", "Preparing file"),
                TransferPhase::Discovering => ("DISCOVERING", "Finding available peers"),
                TransferPhase::Transferring => (
                    if item.direction == TransferDirection::Incoming { "DOWNLOADING" } else { "UPLOADING" },
                    if item.direction == TransferDirection::Incoming { "Downloading" } else { "Uploading" },
                ),
                _ => ("ACTIVE", "Transfer in progress"),
            };
            let direction = if item.direction == TransferDirection::Incoming {
                "Download"
            } else {
                "Upload"
            };
            let amount = format!(
                "{} of {} · {:.0}%",
                format_bytes(item.completed_bytes.min(item.total_bytes)),
                format_bytes(item.total_bytes),
                ratio * 100.0
            );
            let peers = item.provider_count.map(|count| {
                if count == 1 { "1 provider".to_owned() } else { format!("{count} providers") }
            }).unwrap_or_else(|| "Provider count unavailable".to_owned());
            let eta = transfer_eta_label(state, item);
            let progress_detail = if item.phase == TransferPhase::Transferring {
                amount
            } else {
                state_label.to_owned()
            };

            let cancel_action: Element<'_, Message> = if item.direction == TransferDirection::Incoming
                && p2p_offer_for_transfer(state, &item.transfer_id)
                    .or_else(|| swarm_offer_for_transfer(state, &item.transfer_id))
                    .is_some_and(|offer| offer.protocol_version == 3)
            {
                button("Cancel")
                    .on_press(Message::CancelDownload(item.transfer_id.clone()))
                    .into()
            } else if item.direction == TransferDirection::Outgoing
                && item.phase == TransferPhase::Offered
                && seeded_files.iter().any(|seeded| seeded.transfer_id == item.transfer_id)
            {
                button("Cancel upload")
                    .on_press(Message::StopSeeding(item.transfer_id.clone()))
                    .into()
            } else {
                space().width(Length::Fixed(0.0)).into()
            };
            list.push(
                container(
                    column![
                        row![
                            column![
                                text(item.filename.clone()).size(14),
                                text(format!("{direction} · {}", format_bytes(item.total_bytes))).size(11),
                            ]
                            .spacing(3)
                            .width(Length::Fill),
                            container(text(action).size(9))
                                .padding([5, 8])
                                .style(container::rounded_box),
                            cancel_action,
                        ]
                        .align_y(iced::Alignment::Center),
                        progress_bar(0.0..=1.0, ratio),
                        row![
                            text(progress_detail).size(10),
                            space().width(Length::Fill),
                            text(peers).size(10),
                            text(eta).size(10),
                        ]
                        .align_y(iced::Alignment::Center),
                    ]
                    .spacing(8)
                    .width(Length::Fill),
                )
                .padding(13)
                .width(Length::Fill)
                .style(container::rounded_box),
            )
        });
    let active_content: Element<'_, Message> = if active_count == 0 {
        empty_state("No transfers in progress", "New downloads and uploads will appear here automatically.")
    } else {
        active_rows.into()
    };

    let offer_rows = offers.iter().fold(column![], |list, offer| {
        let room_seed = swarm_seed_for_transfer(state, &offer.transfer_id);
        let sender = state.peer_offers.iter()
            .find(|item| item.offer.transfer_id == offer.transfer_id)
            .map(|item| item.sender.clone())
            .unwrap_or_else(|| "Current room seed inventory".to_owned());
        let progress = state.transfer_queue.iter()
            .find(|item| item.transfer_id == offer.transfer_id);
        let mut provider_ids = state.provider_peers_by_transfer
            .get(&offer.transfer_id)
            .cloned()
            .unwrap_or_default();
        if let Some(seed) = room_seed.as_ref() {
            provider_ids.extend(seed.provider_peer_ids.iter().cloned());
        }
        provider_ids.retain(|peer_id| !state.blocked_peer_ids.contains(peer_id));
        provider_ids.sort();
        provider_ids.dedup();
        let provider_count = (!provider_ids.is_empty())
            .then_some(provider_ids.len())
            .or_else(|| state.provider_peers_by_transfer
                .contains_key(&offer.transfer_id)
                .then_some(0))
            .or_else(|| progress.and_then(|item| item.provider_count));
        let provider_detail = if provider_ids.is_empty() {
            match provider_count {
                Some(0) => "Seeder peers: no provider records found in the latest lookup.".to_owned(),
                Some(count) => format!("Seeder peers: {count} provider record(s); peer identities are still being refreshed."),
                None => "Seeder peers: open the swarm lookup to discover providers.".to_owned(),
            }
        } else {
            let labels = provider_ids.iter()
                .map(|peer_id| swarm_provider_label(state, peer_id))
                .collect::<Vec<_>>();
            format!("Seeder peers ({}): {}", labels.len(), labels.join(" · "))
        };
        let phase = progress.map(|item| item.phase);
        let is_complete = phase == Some(TransferPhase::Complete);
        let is_fallback_pending = phase == Some(TransferPhase::FallbackPending);
        let is_discovering = phase == Some(TransferPhase::Discovering);
        let is_search_failed = phase == Some(TransferPhase::DiscoveryFailed);
        let is_downloading = phase.is_some_and(is_active_transfer_phase);
        let status = if is_complete {
            "DOWNLOADED".to_owned()
        } else if is_downloading {
            "DOWNLOADING".to_owned()
        } else if is_fallback_pending {
            "MATRIX FALLBACK REQUESTED".to_owned()
        } else if is_discovering {
            match provider_count {
                Some(count) if count > 0 => format!("SEARCHING · {count} FOUND"),
                _ => "SEARCHING FOR PEERS".to_owned(),
            }
        } else if is_search_failed {
            "PEER SEARCH FAILED".to_owned()
        } else {
            match provider_count {
                Some(0) => "NO PROVIDERS FOUND".to_owned(),
                Some(1) => "SWARM · 1 SEEDER".to_owned(),
                Some(count) => format!("SWARM · {count} SEEDERS"),
                None => "AVAILABILITY NOT CHECKED".to_owned(),
            }
        };
        let status_detail = if is_complete {
            "This file is already in your completed transfers.".to_owned()
        } else if is_downloading {
            if provider_count.is_some() {
                "A P2P transfer is running. Newly discovered providers will update the live count.".to_owned()
            } else {
                "A transfer is running, but this path does not expose a Kademlia provider count.".to_owned()
            }
        } else if is_fallback_pending {
            "The P2P attempt failed and an encrypted Matrix fallback was requested. It is not marked downloaded until the fallback is received and verified.".to_owned()
        } else if is_discovering {
            match provider_count {
                Some(0) => "Searching Kademlia. No providers have been reported yet.".to_owned(),
                Some(1) => "Searching Kademlia. One provider found so far; more may still be discovered.".to_owned(),
                Some(count) => format!("Searching Kademlia. {count} providers found so far; more may still be discovered."),
                None => "Searching Kademlia for peers advertising this file.".to_owned(),
            }
        } else if is_search_failed {
            "The previous download could not complete provider discovery. Retry the download to start a fresh lookup; verified P2P chunks are reused.".to_owned()
        } else {
            match provider_count {
                Some(0) => "Kademlia returned no provider records. Search again to refresh availability, or retry the download to start a new transfer job.".to_owned(),
                Some(1) => "Kademlia lists one remote provider. Its live reachability is verified when a transfer is attempted.".to_owned(),
                Some(count) => format!("Kademlia lists {count} remote providers. Their live reachability is verified as transfer requests succeed."),
                None => "Check peer availability or start a download to search the network.".to_owned(),
            }
        };
        let action: Element<'_, Message> = if is_complete {
            container(text("Downloaded").size(11))
                .padding([7, 10])
                .style(container::rounded_box)
                .into()
        } else if is_downloading {
            container(text("Downloading").size(11))
                .padding([7, 10])
                .style(container::rounded_box)
                .into()
        } else if is_fallback_pending {
            button("Try P2P instead")
                .on_press(Message::RequestDownload(offer.transfer_id.clone()))
                .into()
        } else if is_discovering {
            let cancel_button: Element<'_, Message> = button("Cancel")
                .on_press(Message::CancelDownload(offer.transfer_id.clone()))
                .into();
            row![
                container(text("Searching…").size(11))
                    .padding([7, 10])
                    .style(container::rounded_box),
                cancel_button,
            ]
            .spacing(6)
            .into()
        } else if can_retry_p2p_download(phase, provider_count) {
            row![
                button("Search again")
                    .on_press(Message::SearchProviders(offer.transfer_id.clone())),
                button("Retry download")
                    .on_press(Message::RetryDownload(offer.transfer_id.clone())),
            ]
            .spacing(6)
            .into()
        } else {
            button("Download from swarm")
                .on_press(Message::RequestDownload(offer.transfer_id.clone()))
                .into()
        };
        list.push(
            container(
                row![
                    column![
                        row![
                            text(offer.filename.clone()).size(14),
                            space().width(Length::Fill),
                            container(text(status).size(9))
                                .padding([5, 8])
                                .style(container::rounded_box),
                        ]
                        .align_y(iced::Alignment::Center),
                        text(format!("Shared by {sender} · {}", format_bytes(offer.total_bytes))).size(10),
                        text(provider_detail).size(11),
                        text(status_detail).size(11),
                    ]
                    .spacing(5)
                    .width(Length::Fill),
                    action,
                ]
                .spacing(12)
                .align_y(iced::Alignment::Center)
                .width(Length::Fill),
            )
            .padding(13)
            .width(Length::Fill)
            .style(container::rounded_box),
        )
    });
    let offer_content: Element<'_, Message> = if offers.is_empty() {
        empty_state(
            "No peer-shared files yet",
            "Files shared by room peers appear here with their advertised Kademlia seeders and download action.",
        )
    } else {
        offer_rows.into()
    };

    let failed_rows = state.transfer_queue.iter()
        .filter(|item| matches!(item.phase, TransferPhase::Failed | TransferPhase::Cancelled))
        .rev()
        .fold(column![], |list, item| {
            let offer_available = p2p_offer_for_transfer(state, &item.transfer_id)
                .or_else(|| swarm_offer_for_transfer(state, &item.transfer_id))
                .is_some();
            let action: Element<'_, Message> = if offer_available {
                button("Retry download")
                    .on_press(Message::RetryDownload(item.transfer_id.clone()))
                    .into()
            } else {
                text("Offer no longer available in this room").size(10).into()
            };
            list.push(
                container(
                    row![
                        column![
                            text(item.filename.clone()).size(13),
                            text(format!(
                                "{} · {} of {} received",
                                if item.phase == TransferPhase::Cancelled { "Download cancelled" } else if item.direction == TransferDirection::Incoming { "Download failed" } else { "Upload failed" },
                                format_bytes(item.completed_bytes),
                                format_bytes(item.total_bytes),
                            )).size(10),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        action,
                    ]
                    .align_y(iced::Alignment::Center),
                )
                .padding(12)
                .width(Length::Fill)
                .style(container::rounded_box),
            )
        });
    let failed_content: Element<'_, Message> = if failed_count == 0 {
        space().height(Length::Fixed(0.0)).into()
    } else {
        column![
            section_title("Needs attention", failed_count),
            failed_rows,
        ]
        .spacing(8)
        .into()
    };

    let completed_rows = state.transfer_queue.iter()
        .filter(|item| item.phase == TransferPhase::Complete)
        .rev()
        .take(40)
        .fold(column![], |list, item| {
            let seeded = seeded_files.iter()
                .any(|seeded| seeded.transfer_id == item.transfer_id);
            let direction = if item.direction == TransferDirection::Incoming {
                if seeded { "Downloaded · now seeding" } else { "Downloaded" }
            } else {
                "Uploaded"
            };
            let completion_label = if seeded { "SEEDED" } else { "COMPLETE" };
            list.push(
                container(
                    row![
                        column![
                            text(item.filename.clone()).size(13),
                            text(format!("{direction} · {}", format_bytes(item.total_bytes))).size(10),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        container(text(completion_label).size(9))
                            .padding([5, 8])
                            .style(container::rounded_box),
                    ]
                    .align_y(iced::Alignment::Center),
                )
                .padding(11)
                .width(Length::Fill)
                .style(container::rounded_box),
            )
        });
    let completed_content: Element<'_, Message> = if completed_count == 0 {
        empty_state("No completed transfers", "Successfully finished downloads and uploads will be listed here.")
    } else {
        completed_rows.into()
    };

    let torrent_rows = state.torrent_jobs.iter().rev().fold(column![], |list, job| {
        let ratio = if job.total_bytes == 0 { 0.0 } else {
            (job.completed_bytes as f64 / job.total_bytes as f64).clamp(0.0, 1.0) as f32
        };
        let error: Element<'_, Message> = job.error.as_ref()
            .map(|message| text(message.clone()).size(10).into())
            .unwrap_or_else(|| space().height(Length::Fixed(0.0)).into());
        list.push(
            container(column![
                row![
                    column![
                        text(job.name.clone()).size(13),
                        text(format!("{} · {} file(s) shared to this room", job.phase.label(), job.shared_files)).size(10),
                    ].spacing(3).width(Length::Fill),
                    text(format!("{:.0}%", ratio * 100.0)).size(10),
                ].align_y(iced::Alignment::Center),
                progress_bar(0.0..=1.0, ratio),
                error,
            ].spacing(6).width(Length::Fill))
            .padding(11)
            .width(Length::Fill)
            .style(container::rounded_box),
        )
    });
    let torrent_content: Element<'_, Message> = if state.torrent_jobs.is_empty() {
        empty_state("No torrent jobs", "Import a .torrent file to download it, disconnect from BitTorrent when complete, then seed its files to this encrypted room.")
    } else {
        torrent_rows.into()
    };

    let seeding_rows = seeded_files.iter().fold(column![], |list, seeded| {
        let action: Element<'_, Message> = if state.stopping_seed_ids.contains(&seeded.transfer_id) {
            text("Stopping…").size(10).into()
        } else {
            button("Stop seeding")
                .on_press(Message::StopSeeding(seeded.transfer_id.clone()))
                .into()
        };
        list.push(
            container(
                row![
                    column![
                        text(seeded.filename.clone()).size(13),
                        text(format!(
                            "Seeding · {} · Available to other P2P peers",
                            format_bytes(seeded.total_bytes)
                        )).size(10),
                    ]
                    .spacing(3)
                    .width(Length::Fill),
                    action,
                ]
                .align_y(iced::Alignment::Center),
            )
            .padding(12)
            .width(Length::Fill)
            .style(container::rounded_box),
        )
    });
    let seeding_content: Element<'_, Message> = if seeded_files.is_empty() {
        empty_state("No files being seeded", "Completed P2P downloads appear here while this device is advertising them to other peers.")
    } else {
        seeding_rows.into()
    };

    container(
        column![
            row![
                column![
                    text("Downloads").size(26),
                    text("Live swarm inventory, seeder peers, active transfers, and verified files this device is sharing.").size(12),
                    row![
                        container(text(p2p_status).size(10))
                            .padding([5, 9])
                            .style(container::rounded_box),
                        text(format!("{} connected P2P peers", state.connected_peer_ids.len())).size(10),
                    text(format!("{} room peers announced", peers_count(&state.peer_ids_by_user))).size(10),
                    text(format!("{} peer-shared files", offers.len())).size(10),
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                ]
                .spacing(5)
                .width(Length::Fill),
                column![
                    row![
                        button("Refresh peers").on_press(Message::OpenDownloads),
                        button("Browse swarm").on_press(Message::OpenSwarm),
                        button("Import .torrent").on_press(Message::ImportTorrent),
                        button(if state.downloads_fullscreen { "Exit full screen" } else { "Full screen" })
                            .on_press(Message::ToggleDownloadsFullscreen),
                    ]
                    .spacing(7),
                    row![
                        space().width(Length::Fill),
                        button("Close").style(button::secondary).on_press(Message::CloseDownloads),
                    ],
                ]
                .spacing(5),
            ]
            .spacing(14)
            .align_y(iced::Alignment::Center),
            row![
                container(column![
                    text("IN PROGRESS").size(9),
                    text(active_count.to_string()).size(23),
                    text("Active transfers").size(10),
                ].spacing(3))
                    .padding(13)
                    .width(Length::Fill)
                    .style(container::rounded_box),
                container(column![
                    text("COMPLETED").size(9),
                    text(completed_count.to_string()).size(23),
                    text("Finished transfers").size(10),
                ].spacing(3))
                    .padding(13)
                    .width(Length::Fill)
                    .style(container::rounded_box),
                container(column![
                    text("SEEDING").size(9),
                    text(seeded_files.len().to_string()).size(23),
                    text("Local P2P seeds").size(10),
                ].spacing(3))
                    .padding(13)
                    .width(Length::Fill)
                    .style(container::rounded_box),
                container(column![
                    text("SWARM FILES").size(9),
                    text(offers.len().to_string()).size(23),
                    text("Files shared by room peers").size(10),
                ].spacing(3))
                    .padding(13)
                    .width(Length::Fill)
                    .style(container::rounded_box),
            ]
            .spacing(10),
            scrollable(
                column![
                    section_title("In progress", active_count),
                    active_content,
                    section_title("Torrent intake · tracker download → room seed", state.torrent_jobs.len()),
                    torrent_content,
                    section_title("Remote recipients", state.remote_recipient_progress.len()),
                    remote_recipient_progress_view(&state.remote_recipient_progress),
                    section_title("Seeding", seeded_files.len()),
                    seeding_content,
                    section_title("Swarm inventory", offers.len()),
                    offer_content,
                    failed_content,
                    section_title("Completed", completed_count),
                    completed_content,
                ]
                .spacing(9)
                .width(Length::Fill),
            )
            .height(Length::Fill),
        ]
        .spacing(16)
        .padding(20)
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}


/// A live catalogue of files currently seeded over libp2p by peers authorized
/// in the selected room, using cached verified membership while offline.
fn swarm_view(state: &App) -> Element<'_, Message> {
    let query = state.swarm_search.trim().to_lowercase();
    let inventory = state.dht.as_ref()
        .map(DhtHandle::room_seed_inventory)
        .unwrap_or_default();
    let offers = inventory.iter().filter(|item| {
        query.is_empty()
            || item.offer.filename.to_lowercase().contains(&query)
            || item.offer.transfer_id.to_lowercase().contains(&query)
            || item.provider_peer_ids.iter().any(|peer| peer.to_lowercase().contains(&query))
            || item.provider_peer_ids.iter().any(|peer| {
                state.peer_ids_by_user.iter().any(|(user, peer_ids)| {
                    peer_ids.contains(peer) && user.to_lowercase().contains(&query)
                })
            })
    }).collect::<Vec<_>>();
    let rows = offers.iter().fold(column![], |list, item| {
        let offer = &item.offer;
        let progress = state.transfer_queue.iter()
            .find(|entry| entry.transfer_id == offer.transfer_id);
        let mut providers = item.provider_peer_ids.clone();
        providers.retain(|peer| !state.blocked_peer_ids.contains(peer));
        providers.sort();
        providers.dedup();
        let provider_count = providers.len();
        let connected_count = providers.iter()
            .filter(|peer| state.connected_peer_ids.contains(*peer))
            .count();
        let availability = format!(
            "{provider_count} active seeder(s) · {connected_count} currently connected"
        );
        let provider_labels = providers.iter()
            .map(|peer| swarm_provider_label(state, peer))
            .collect::<Vec<_>>()
            .join(" · ");
        let phase = progress.map(|entry| entry.phase);
        let downloaded = phase == Some(TransferPhase::Complete);
        let active = phase.is_some_and(is_active_transfer_phase);
        let action: Element<'_, Message> = if downloaded {
            text("Already downloaded").size(11).into()
        } else if active {
            text("Download in progress").size(11).into()
        } else {
            button("Download via P2P")
                .on_press(Message::RequestDownload(offer.transfer_id.clone()))
                .into()
        };
        list.push(
            container(
                row![
                    column![
                        text(offer.filename.clone()).size(14),
                        text(format!(
                            "Seeded by {} · {} · {}",
                            provider_labels,
                            format_bytes(offer.total_bytes),
                            availability,
                        )).size(10),
                    ]
                    .spacing(5)
                    .width(Length::Fill),
                    action,
                ]
                .spacing(12)
                .align_y(iced::Alignment::Center)
                .width(Length::Fill),
            )
            .padding(13)
            .width(Length::Fill)
            .style(container::rounded_box),
        )
    });
    let content: Element<'_, Message> = if offers.is_empty() {
        container(
            column![
                text("No live room seeds found").size(15),
                text("Files appear here when authorized room peers report active libp2p seeds. Matrix chat posts and room history are not used as the file catalogue.").size(11),
            ]
            .spacing(6)
            .align_x(iced::Alignment::Center)
            .width(Length::Fill),
        )
        .padding(24)
        .width(Length::Fill)
        .style(container::rounded_box)
        .into()
    } else {
        rows.into()
    };
    let connected = state.connected_peer_ids.len();
    container(
        column![
            row![
                column![
                    text("Room swarm downloads").size(25),
                    text("Live files actually seeded over libp2p by peers authorized for this room. Matrix-connected mode enforces the 15-minute signed lease; offline mode continues using previously verified membership for the last selected room. Local blocks always apply. Nothing downloads until you select it.").size(11),
                    text(format!("Room: {}", state.room_id)).size(10),
                    row![
                        text(format!("{} live seeded files", offers.len())).size(10),
                        text(format!("{connected} P2P peers connected")).size(10),
                    ].spacing(12),
                ]
                .spacing(6)
                .width(Length::Fill),
                column![
                    button("Refresh inventory").on_press(Message::OpenSwarm),
                    button("Close").style(button::secondary).on_press(Message::CloseSwarm),
                ].spacing(7),
            ]
            .spacing(14)
            .align_y(iced::Alignment::Center),
            text_input("Filter by filename, member, or Peer ID", &state.swarm_search)
                .on_input(Message::SwarmSearchChanged),
            scrollable(content).height(Length::Fill),
        ]
        .spacing(14)
        .padding(20)
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn alert_view(state: &App) -> Element<'_, Message> {
    let log_text = state
        .event_log
        .iter()
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n");

    container(
        column![
            text("Activity log").size(23),
            text(format!("{} events · newest first", state.event_log.len())).size(12),
            text_input(
                "Kademlia bootstrap address · select and copy",
                &state.bootstrap_address_copy_field,
            )
            .on_input(Message::BootstrapAddressCopyFieldChanged),
            container(
                scrollable(text(log_text).size(13))
                    .height(Length::Fill)
                    .width(Length::Fill),
            )
            .height(Length::Fill)
            .width(Length::Fill)
            .padding(10)
            .style(container::rounded_box),
            button("Export diagnostics…").on_press(Message::ExportDiagnostics),
            row![
                space().width(Length::Fill),
                button("Close").style(button::secondary).on_press(Message::CloseAlert),
            ],
        ]
        .spacing(12)
        .padding(20)
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn show_alert(state: &mut App, title: &str, error: &str) -> Task<Message> {
    state.record_event(format!("{title}\n{error}"));
    if state.alert_window.is_some() {
        Task::none()
    } else {
        open_window(WindowKind::Alert, None)
    }
}

fn open_window(kind: WindowKind, close_after: Option<window::Id>) -> Task<Message> {
    let size = match kind {
        // The login view now includes account fields, relay configuration,
        // offline P2P controls, network access, and status text. Start tall
        // enough to display every control without requiring the user to resize.
        WindowKind::Login => iced::Size::new(640.0, 740.0),
        WindowKind::RoomPicker => iced::Size::new(700.0, 540.0),
        WindowKind::Chat => iced::Size::new(1280.0, 900.0),
        WindowKind::Alert => iced::Size::new(900.0, 700.0),
        WindowKind::Network => iced::Size::new(980.0, 760.0),
        WindowKind::Downloads => iced::Size::new(1040.0, 820.0),
        WindowKind::Swarm => iced::Size::new(920.0, 760.0),
    };
    let (id, open) = window::open(window::Settings {
        size,
        min_size: matches!(kind, WindowKind::Downloads | WindowKind::Swarm).then_some(iced::Size::new(640.0, 480.0)),
        resizable: true,
        ..window::Settings::default()
    });
    open.map(move |_| Message::WindowOpened {
        id,
        kind,
        close_after,
    })
}

fn app_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("thematrix")
}

fn room_participant_file_contents(room_id: &str, user_ids: &[String]) -> String {
    let mut contents = format!(
        "# TheMatrix room participants v1\n# Source room: {room_id}\n# One Matrix user ID per line; blank lines and lines beginning with # are ignored.\n\n"
    );
    for user_id in user_ids {
        contents.push_str(user_id);
        contents.push('\n');
    }
    contents
}


#[cfg(test)]
mod downloads_tests {
    use super::*;

    fn test_offer(id: &str) -> FileOffer {
        FileOffer {
            protocol_version: 3,
            transfer_id: id.to_owned(),
            origin_room_id: None,
            filename: "sample.bin".to_owned(),
            total_bytes: 5_000,
            encrypted_bytes: 5_016,
            total_chunks: 1,
            sha256: "0".repeat(64),
            key_b64: String::new(),
            nonce_b64: String::new(),
            capability_b64: String::new(),
        }
    }

    #[test]
    fn participant_export_is_a_commentable_plain_text_matrix_id_list() {
        let contents = room_participant_file_contents(
            "!source:example.org",
            &["@alice:example.org".to_owned(), "@bob:example.org".to_owned()],
        );
        assert!(contents.starts_with("# TheMatrix room participants v1\n"));
        assert!(contents.contains("# Source room: !source:example.org\n"));
        assert!(contents.contains("@alice:example.org\n@bob:example.org\n"));
    }

    #[test]
    fn failed_chat_send_restores_draft_without_overwriting_new_input() {
        let mut empty = String::new();
        restore_failed_chat_draft(&mut empty, "retry this message".to_owned());
        assert_eq!(empty, "retry this message");

        let mut newer_text = "new message typed during send".to_owned();
        restore_failed_chat_draft(&mut newer_text, "failed earlier message".to_owned());
        assert_eq!(
            newer_text,
            "failed earlier message\nnew message typed during send"
        );
    }

    #[test]
    fn timeline_append_only_reports_new_events_once() {
        let mut timeline = Vec::new();
        let entry = RoomTimelineEntry {
            event_id: "$offer-event".to_owned(),
            sender: "@peer:example.org".to_owned(),
            content: RoomTimelineContent::FileShared {
                filename: "sample.bin".to_owned(),
                total_bytes: 5_000,
            },
        };

        assert!(append_timeline_entry(&mut timeline, entry.clone()));
        assert!(!append_timeline_entry(&mut timeline, entry));
        assert_eq!(timeline.len(), 1);
    }

    #[test]
    fn failed_downloads_and_exhausted_lookups_can_be_restarted_in_session() {
        assert!(can_retry_p2p_download(Some(TransferPhase::Failed), None));
        assert!(can_retry_p2p_download(Some(TransferPhase::Cancelled), None));
        assert!(can_retry_p2p_download(Some(TransferPhase::Failed), Some(0)));
        assert!(can_retry_p2p_download(Some(TransferPhase::DiscoveryFailed), None));
        assert!(can_retry_p2p_download(Some(TransferPhase::Unavailable), Some(0)));
        assert!(!can_retry_p2p_download(Some(TransferPhase::Preparing), Some(0)));
        assert!(!can_retry_p2p_download(Some(TransferPhase::Discovering), Some(0)));
        assert!(!can_retry_p2p_download(Some(TransferPhase::Transferring), None));
    }

    #[test]
    fn provider_discovery_is_not_counted_as_a_running_download() {
        assert!(!is_active_transfer_phase(TransferPhase::Discovering));
        assert!(!is_active_transfer_phase(TransferPhase::DiscoveryFailed));
        assert!(is_active_transfer_phase(TransferPhase::Preparing));
        assert!(is_active_transfer_phase(TransferPhase::Transferring));
        assert!(is_active_transfer_phase(TransferPhase::Offered));
        assert!(!is_active_transfer_phase(TransferPhase::Available));
    }

    #[test]
    fn transfer_queue_uses_the_latest_provider_count_for_each_transfer() {
        let mut state = App::default();
        let mut progress = TransferProgress {
            transfer_id: "live-provider-count".to_owned(),
            origin_room_id: None,
            filename: "sample.bin".to_owned(),
            direction: TransferDirection::Incoming,
            phase: TransferPhase::Discovering,
            completed_bytes: 0,
            total_bytes: 5_000,
            provider_count: None,
            sha256: None,
        };
        upsert_transfer_progress(&mut state, vec![progress.clone()]);
        progress.provider_count = Some(1);
        upsert_transfer_progress(&mut state, vec![progress.clone()]);
        progress.phase = TransferPhase::Transferring;
        progress.provider_count = Some(3);
        upsert_transfer_progress(&mut state, vec![progress]);

        assert_eq!(state.transfer_queue.len(), 1);
        assert_eq!(state.transfer_queue[0].phase, TransferPhase::Transferring);
        assert_eq!(state.transfer_queue[0].provider_count, Some(3));
    }

    #[test]
    fn remote_recipient_progress_is_keyed_by_transfer_and_peer() {
        let mut state = App::default();
        let first = RemoteRecipientProgress {
            transfer_id: "same-transfer".to_owned(),
            filename: "sample.bin".to_owned(),
            recipient_peer_id: "peer-a".to_owned(),
            completed_bytes: 40,
            total_bytes: 100,
            complete: false,
        };
        let mut second = first.clone();
        second.recipient_peer_id = "peer-b".to_owned();
        second.completed_bytes = 70;
        upsert_remote_recipient_progress(&mut state, vec![first.clone(), second]);
        let mut latest = first;
        latest.completed_bytes = 60;
        upsert_remote_recipient_progress(&mut state, vec![latest]);

        assert_eq!(state.remote_recipient_progress.len(), 2);
        assert_eq!(
            state.remote_recipient_progress.iter()
                .find(|item| item.recipient_peer_id == "peer-a")
                .map(|item| item.completed_bytes),
            Some(60),
        );
        assert_eq!(
            state.remote_recipient_progress.iter()
                .find(|item| item.recipient_peer_id == "peer-b")
                .map(|item| item.completed_bytes),
            Some(70),
        );
    }

    #[test]
    fn swarm_provider_labels_show_room_identity_and_connection_state() {
        let mut state = App::default();
        let peer_id = "12D3KooWSeederPeer";
        state.peer_ids_by_user.insert(
            "@seed:example.org".to_owned(),
            HashSet::from([peer_id.to_owned()]),
        );

        assert_eq!(
            swarm_provider_label(&state, peer_id),
            "@seed:example.org (not connected)"
        );

        state.connected_peer_ids.insert(peer_id.to_owned());
        assert_eq!(
            swarm_provider_label(&state, peer_id),
            "@seed:example.org (connected)"
        );
    }

    #[test]
    fn eta_waits_for_progress_before_estimating() {
        let mut state = App::default();
        state.transfer_started_at.insert(
            "transfer".to_owned(),
            (Instant::now() - std::time::Duration::from_secs(4), 500),
        );
        let progress = TransferProgress {
            transfer_id: "transfer".to_owned(),
            origin_room_id: None,
            filename: "sample.bin".to_owned(),
            direction: TransferDirection::Incoming,
            phase: TransferPhase::Transferring,
            completed_bytes: 500,
            total_bytes: 5_000,
            provider_count: Some(2),
            sha256: None,
        };
        assert_eq!(transfer_eta_label(&state, &progress), "ETA calculating…");
    }

    #[test]
    fn eta_uses_observed_throughput() {
        let mut state = App::default();
        state.transfer_started_at.insert(
            "transfer".to_owned(),
            (Instant::now() - std::time::Duration::from_secs(4), 0),
        );
        let progress = TransferProgress {
            transfer_id: "transfer".to_owned(),
            origin_room_id: None,
            filename: "sample.bin".to_owned(),
            direction: TransferDirection::Incoming,
            phase: TransferPhase::Transferring,
            completed_bytes: 1_000,
            total_bytes: 5_000,
            provider_count: Some(2),
            sha256: None,
        };
        let eta = transfer_eta_label(&state, &progress);
        assert!(eta.starts_with("ETA less than a minute"), "{eta}");
        assert!(eta.contains("/s"), "{eta}");
    }

    #[test]
    fn network_window_keeps_live_refresh_active_while_open() {
        assert!(should_poll_live_updates(false, false, true));
        assert!(should_poll_live_updates(true, false, false));
        assert!(should_poll_live_updates(false, true, false));
        assert!(!should_poll_live_updates(false, false, false));
    }

    #[test]
    fn network_peer_rows_reflect_connection_snapshot_transitions() {
        let peer_id = "12D3KooWTestPeer";
        let mut state = App::default();
        state.peer_ids_by_user.insert(
            "@peer:example.org".to_owned(),
            HashSet::from([peer_id.to_owned()]),
        );

        assert_eq!(network_peer_status(&state, peer_id), "ANNOUNCED · NOT CONNECTED");

        state.connected_peer_ids.insert(peer_id.to_owned());
        assert_eq!(network_peer_status(&state, peer_id), "CONNECTED · route pending · CHECKING");

        state.peer_connection_details.insert(peer_id.to_owned(), (false, 27));
        assert_eq!(
            network_peer_status(&state, peer_id),
            "CONNECTED · DIRECT · established in 27 ms · CHECKING"
        );

        state.peer_connection_details.clear();
        state.connected_peer_ids.remove(peer_id);
        assert_eq!(network_peer_status(&state, peer_id), "ANNOUNCED · NOT CONNECTED");

        state.blocked_peer_ids.insert(peer_id.to_owned());
        assert_eq!(network_peer_status(&state, peer_id), "BLOCKED");
    }

    #[test]
    fn network_peer_status_reports_ping_health_transitions() {
        let peer_id = "12D3KooWHealthPeer";
        let mut state = App::default();
        state.connected_peer_ids.insert(peer_id.to_owned());
        state.peer_connection_details.insert(peer_id.to_owned(), (true, 42));
        assert_eq!(network_peer_status(&state, peer_id), "CONNECTED · RELAYED · established in 42 ms · CHECKING");

        state.peer_health.insert(peer_id.to_owned(), PeerHealth {
            status: PeerHealthStatus::Healthy, last_rtt_ms: Some(18), consecutive_failures: 0,
        });
        assert_eq!(network_peer_status(&state, peer_id), "CONNECTED · RELAYED · established in 42 ms · HEALTHY · RTT 18 ms");

        state.peer_health.insert(peer_id.to_owned(), PeerHealth {
            status: PeerHealthStatus::Degraded, last_rtt_ms: Some(18), consecutive_failures: 2,
        });
        assert!(network_peer_status(&state, peer_id).contains("DEGRADED · 2 consecutive ping failures"));
    }

    #[test]
    fn newly_joined_invitee_triggers_room_history_replay() {
        let previous = vec![RoomMemberInfo {
            user_id: "@invitee:example.org".to_owned(),
            display_name: "Invitee".to_owned(),
            membership: "invited".to_owned(),
            trusted: true,
            presence: MemberPresence::Unknown,
        }];
        let joined = vec![RoomMemberInfo {
            user_id: "@invitee:example.org".to_owned(),
            display_name: "Invitee".to_owned(),
            membership: "joined".to_owned(),
            trusted: true,
            presence: MemberPresence::Unknown,
        }];

        assert!(has_invited_member_joined(&previous, &joined));
        assert!(!has_invited_member_joined(&joined, &joined));
        assert!(!has_invited_member_joined(&[], &joined));
    }

    #[test]
    fn diagnostics_exposes_connected_peer_ids_not_mapped_to_room_announcements() {
        let mut state = App::default();
        state.peer_ids_by_user.insert(
            "@peer:example.org".to_owned(),
            HashSet::from(["announced-old-id".to_owned()]),
        );
        state.connected_peer_ids.insert("live-new-id".to_owned());

        let report = diagnostics_report(&state);
        assert!(report.contains("live-new-id / (not mapped to a current room announcement)"));
        assert!(report.contains("@peer:example.org / announced-old-id"));
    }

    #[test]
    fn network_window_uses_the_running_workers_relay_setting() {
        let status = network_relay_status(Some(true), false, false, 1024);
        assert!(status.starts_with("Relay server enabled"), "{status}");

        let disabled = network_relay_status(Some(false), true, false, 1024);
        assert!(disabled.starts_with("Relay server disabled"), "{disabled}");

        let unlimited = network_relay_status(Some(true), false, false, 0);
        assert!(unlimited.contains("byte budget unlimited"), "{unlimited}");
    }

    #[test]
    fn network_window_reports_selected_relay_mode_before_worker_startup() {
        let status = network_relay_status(None, true, false, 1024);
        assert!(status.contains("will be enabled"), "{status}");

        let starting = network_relay_status(None, true, true, 1024);
        assert!(starting.contains("starting"), "{starting}");
    }

    #[test]
    fn peer_snapshot_replaces_stale_rows_in_one_reconciliation() {
        let mut state = App::default();
        state.peer_ids_by_user.insert(
            "@old:example.org".to_owned(),
            HashSet::from(["old-peer".to_owned()]),
        );
        state.peer_capabilities_by_id.insert(
            "old-peer".to_owned(),
            vec!["file-transfer".to_owned()],
        );

        replace_room_peer_snapshot(&mut state, vec![RoomPeerInfo {
            user_id: "@current:example.org".to_owned(),
            peer_id: "current-peer".to_owned(),
            capabilities: vec!["kad".to_owned(), "file-transfer".to_owned()],
        }]);

        assert!(!state.peer_ids_by_user.contains_key("@old:example.org"));
        assert_eq!(
            state.peer_ids_by_user["@current:example.org"],
            HashSet::from(["current-peer".to_owned()])
        );
        assert!(!state.peer_capabilities_by_id.contains_key("old-peer"));
        assert_eq!(
            state.peer_capabilities_by_id["current-peer"],
            vec!["kad".to_owned(), "file-transfer".to_owned()]
        );
    }

    #[test]
    fn replayed_offer_inventory_is_independent_of_visible_timeline() {
        let mut state = App::default();
        let offer = test_offer("history-only-transfer");
        let item = RoomFileOffer {
            sender: "@peer:example.org".to_owned(),
            offer: offer.clone(),
        };

        assert!(upsert_room_offer(&mut state.peer_offers, item.clone()));
        assert!(!upsert_room_offer(&mut state.peer_offers, item));
        state.room_timeline.push(RoomTimelineEntry {
            event_id: "$untrusted-timeline-offer".to_owned(),
            sender: "@unapproved:example.org".to_owned(),
            content: RoomTimelineContent::FileShared {
                filename: "unapproved.bin".to_owned(),
                total_bytes: 5_000,
            },
        });

        let offers = p2p_offers(&state);
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].transfer_id, "history-only-transfer");
        assert_eq!(
            p2p_offer_for_transfer(&state, "history-only-transfer")
                .expect("historical offer is downloadable").transfer_id,
            offer.transfer_id
        );
    }

    #[test]
    fn room_offer_inventory_retains_all_authorized_room_offers() {
        let mut offers = Vec::new();
        for index in 0..=2_500 {
            assert!(upsert_room_offer(
                &mut offers,
                RoomFileOffer {
                    sender: "@peer:example.org".to_owned(),
                    offer: test_offer(&format!("offer-{index}")),
                },
            ));
        }
        assert_eq!(offers.len(), 2_501);
        assert!(offers.iter().any(|item| item.offer.transfer_id == "offer-0"));
        assert!(offers.iter().any(|item| item.offer.transfer_id == "offer-2500"));
    }

    #[test]
    fn activity_log_discards_oldest_entries_at_its_limit() {
        let mut state = App::default();
        for index in 0..=MAX_EVENT_LOG_ENTRIES {
            state.record_event(format!("event-{index}"));
        }
        assert_eq!(state.event_log.len(), MAX_EVENT_LOG_ENTRIES);
        assert_eq!(state.event_log.first().map(String::as_str), Some("event-1"));
        assert_eq!(state.event_log.last().map(String::as_str), Some("event-2000"));
    }
}
