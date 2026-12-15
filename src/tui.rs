use std::{
    collections::{HashMap, HashSet},
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use crossterm::{
    event::{Event as TerminalEvent, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use futures::StreamExt;
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap},
};
use tokio::sync::{broadcast, watch};

use crate::{
    StoragePaths,
    dht::{DhtHandle, PeerHealthStatus, RemoteRecipientProgress, RoomSeededFile},
    matrix::{
        InviteStatus, MatrixController, MemberPresence, RoomFileOffer, RoomMemberInfo,
        RoomTimelineContent, RoomTimelineEntry, RoomUpdate, parse_room_participant_list,
    },
    torrent::{TorrentJob, TorrentManager},
    transfer::{FileOffer, TransferDirection, TransferProgress},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Login,
    RoomPicker,
    Chat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Chat,
    Room,
    Transfers,
    Swarm,
    Network,
    Activity,
    Settings,
}

impl Tab {
    const ALL: [Self; 7] = [
        Self::Chat,
        Self::Room,
        Self::Transfers,
        Self::Swarm,
        Self::Network,
        Self::Activity,
        Self::Settings,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Room => "Room",
            Self::Transfers => "Transfers",
            Self::Swarm => "Swarm",
            Self::Network => "Network",
            Self::Activity => "Activity",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemberSort { Name, Presence, Membership, Trust }

#[derive(Debug, Clone)]
enum Action {
    EditHomeserver,
    EditUsername,
    EditPassword,
    Connect,
    StartOfflineP2p,
    CreateRoom,
    EditRoomId,
    JoinRoom,
    ChooseRoom(String),
    DownloadFrom(String, String, String),
    EditUserId,
    AuthorizeUser,
    InviteUser,
    SearchRoomMembers,
    CycleMemberSort,
    ExportParticipants,
    RestoreParticipants,
    Compose,
    EditFilePath,
    ShareFile,
    ImportTorrent,
    SelectMember(String),
    SelectOffer(String),
    SelectTransfer(String),
    DiscoverSelected,
    DownloadSelected,
    RetrySelected,
    CancelSelected,
    StopSeedingSelected,
    RefreshSwarm,
    EditSwarmSearch,
    SelectSeed(String),
    DownloadSeed,
    EditBootstrapAddress,
    AddBootstrapAddress,
    SelectPeer(String),
    TogglePeerBlock,
    ExportDiagnostics,
    ToggleAutoDownload,
    ToggleRelayMode,
    ToggleRelayOnly,
    Quit,
}

struct MenuItem {
    label: String,
    action: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputPurpose {
    Homeserver,
    Username,
    Password,
    RoomId,
    UserId,
    FilePath,
    TorrentFilePath,
    BootstrapAddress,
    ChatDraft,
    RosterExportPath,
    RosterImportPath,
    DiagnosticsPath,
    MemberSearch,
    SwarmSearch,
}

#[derive(Debug, Clone)]
struct PathCompletion {
    original_input: String,
    candidates: Vec<String>,
    active_index: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Confirmation {
    Invite,
    Share,
    Quit,
}

struct TuiApp {
    screen: Screen,
    tab: Tab,
    menu_index: usize,
    menu_scroll_offset: usize,
    content_scroll: u16,
    homeserver: String,
    username: String,
    password: String,
    room_id: String,
    user_id: String,
    member_search: String,
    member_sort: MemberSort,
    swarm_search: String,
    file_path: String,
    bootstrap_address: String,
    chat_draft: String,
    input_purpose: Option<InputPurpose>,
    input_value: String,
    path_completion: Option<PathCompletion>,
    confirmation: Option<Confirmation>,
    matrix: Option<MatrixController>,
    dht: Option<DhtHandle>,
    dht_offline: bool,
    room_updates: Option<broadcast::Receiver<RoomUpdate>>,
    matrix_transfer_updates: Option<broadcast::Receiver<TransferProgress>>,
    dht_transfer_updates: Option<broadcast::Receiver<TransferProgress>>,
    bootstrap_address_updates: Option<watch::Receiver<Option<String>>>,
    download_updates: Option<broadcast::Receiver<String>>,
    local_bootstrap_address: String,
    remote_recipient_updates: Option<watch::Receiver<Vec<RemoteRecipientProgress>>>,
    remote_recipient_progress: Vec<RemoteRecipientProgress>,
    status: String,
    activity: Vec<String>,
    room_members: Vec<RoomMemberInfo>,
    timeline: Vec<RoomTimelineEntry>,
    room_offers: Vec<RoomFileOffer>,
    room_peers: HashMap<String, HashSet<String>>,
    capabilities: HashMap<String, Vec<String>>,
    connected_peers: HashSet<String>,
    blocked_peers: HashSet<String>,
    peer_health: HashMap<String, crate::dht::PeerHealth>,
    peer_connections: HashMap<String, (bool, u64)>,
    provider_peers: HashMap<String, Vec<String>>,
    seed_inventory: Vec<RoomSeededFile>,
    transfer_queue: Vec<TransferProgress>,
    torrent_manager: Option<TorrentManager>,
    torrent_jobs: Vec<TorrentJob>,
    selected_member: String,
    selected_peer: String,
    selected_transfer: String,
    selected_seed: String,
    auto_download: bool,
    relay_mode: bool,
    last_inventory_refresh: Instant,
    should_quit: bool,
    dht_error_reported: bool,
}

impl Default for TuiApp {
    fn default() -> Self {
        Self {
            screen: Screen::Login,
            tab: Tab::Chat,
            menu_index: 0,
            menu_scroll_offset: 0,
            content_scroll: 0,
            homeserver: "https://matrix.org".to_owned(),
            username: String::new(),
            password: String::new(),
            room_id: String::new(),
            user_id: String::new(),
            member_search: String::new(),
            member_sort: MemberSort::Name,
            swarm_search: String::new(),
            file_path: String::new(),
            bootstrap_address: String::new(),
            chat_draft: String::new(),
            input_purpose: None,
            input_value: String::new(),
            path_completion: None,
            confirmation: None,
            matrix: None,
            dht: None,
            dht_offline: false,
            room_updates: None,
            matrix_transfer_updates: None,
            dht_transfer_updates: None,
            bootstrap_address_updates: None,
            download_updates: None,
            local_bootstrap_address: String::new(),
            remote_recipient_updates: None,
            remote_recipient_progress: Vec::new(),
            status: "Sign in to Matrix, or start offline P2P networking.".to_owned(),
            activity: vec!["TheMatrix terminal interface started.".to_owned()],
            room_members: Vec::new(),
            timeline: Vec::new(),
            room_offers: Vec::new(),
            room_peers: HashMap::new(),
            capabilities: HashMap::new(),
            connected_peers: HashSet::new(),
            blocked_peers: HashSet::new(),
            peer_health: HashMap::new(),
            peer_connections: HashMap::new(),
            provider_peers: HashMap::new(),
            seed_inventory: Vec::new(),
            transfer_queue: Vec::new(),
            torrent_manager: None,
            torrent_jobs: Vec::new(),
            selected_member: String::new(),
            selected_peer: String::new(),
            selected_transfer: String::new(),
            selected_seed: String::new(),
            auto_download: false,
            relay_mode: crate::config::current().relay.server_enabled,
            last_inventory_refresh: Instant::now() - Duration::from_secs(30),
            should_quit: false,
            dht_error_reported: false,
        }
    }
}

struct TerminalSession;

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, LeaveAlternateScreen);
    }
}

pub async fn run() -> Result<()> {
    enable_raw_mode().context("enable terminal raw mode")?;
    let mut stdout = io::stdout();
    if let Err(error) = execute!(stdout, EnterAlternateScreen) {
        let _ = disable_raw_mode();
        return Err(error).context("enter alternate terminal screen");
    }
    let _session = TerminalSession;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).context("initialize Ratatui terminal")?;
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    let mut app = TuiApp::default();

    while !app.should_quit {
        terminal.draw(|frame| draw(frame, &mut app)).context("draw terminal interface")?;
        tokio::select! {
            event = events.next() => {
                match event {
                    Some(Ok(TerminalEvent::Key(key))) if key.kind == KeyEventKind::Press => {
                        app.handle_key(key).await?;
                    }
                    Some(Ok(TerminalEvent::Resize(_, _))) => {}
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(error).context("read terminal event"),
                    None => bail!("terminal input stream closed unexpectedly"),
                }
            }
            _ = tick.tick() => {
                if let Err(error) = app.poll_updates().await {
                    app.set_status(format!("Refresh failed: {error:#}"));
                }
            },
        }
    }

    let _ = terminal.show_cursor();
    Ok(())
}

impl TuiApp {
    fn set_status(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.status = message.clone();
        self.activity.push(message);
        if self.activity.len() > 2_000 {
            let excess = self.activity.len() - 2_000;
            self.activity.drain(0..excess);
        }
    }

    fn begin_input(&mut self, purpose: InputPurpose, initial: impl Into<String>) {
        self.input_purpose = Some(purpose);
        self.input_value = initial.into();
        self.path_completion = None;
    }

    fn complete_path(&mut self, reverse: bool) {
        let current = self.input_value.clone();
        if let Some(previous) = self.path_completion.clone()
            && !previous.candidates.is_empty()
            && (previous.active_index.is_none() && previous.original_input == current
                || previous.active_index.is_some_and(|index| {
                    previous.candidates.get(index).is_some_and(|candidate| candidate == &current)
                        && (reverse || !current.ends_with('/'))
                }))
        {
            let next_index = next_completion_index(
                previous.active_index,
                previous.candidates.len(),
                reverse,
            );
            let candidate = previous.candidates[next_index].clone();
            self.input_value = candidate.clone();
            self.path_completion = Some(PathCompletion {
                original_input: previous.original_input,
                candidates: previous.candidates,
                active_index: Some(next_index),
            });
            self.set_status(format!("Path completion: {candidate}"));
            return;
        }

        let candidates = complete_filesystem_path(&current);
        if candidates.is_empty() {
            self.path_completion = None;
            self.set_status("No filesystem path matches this prefix.");
            return;
        }

        if candidates.len() == 1 {
            let candidate = candidates[0].clone();
            self.input_value = candidate.clone();
            self.path_completion = Some(PathCompletion {
                original_input: current,
                candidates,
                active_index: Some(0),
            });
            self.set_status(format!("Completed path: {candidate}"));
        } else {
            let preview = candidates.iter().take(8).cloned().collect::<Vec<_>>().join("  ");
            let remainder = if candidates.len() > 8 { "  …" } else { "" };
            self.path_completion = Some(PathCompletion {
                original_input: current,
                candidates: candidates.clone(),
                active_index: None,
            });
            self.set_status(format!(
                "{} matches: {preview}{remainder} · Tab / Shift+Tab cycles candidates",
                candidates.len()
            ));
        }
    }

    fn visible_members(&self) -> Vec<&RoomMemberInfo> {
        let query = self.member_search.trim().to_lowercase();
        let mut members = self.room_members.iter().filter(|member| {
            query.is_empty()
                || member.display_name.to_lowercase().contains(&query)
                || member.user_id.to_lowercase().contains(&query)
        }).collect::<Vec<_>>();
        match self.member_sort {
            MemberSort::Name => members.sort_by_key(|member| (member.display_name.to_lowercase(), member.user_id.clone())),
            MemberSort::Presence => members.sort_by_key(|member| {
                let rank = match member.presence {
                    MemberPresence::Online => 0,
                    MemberPresence::Unavailable => 1,
                    MemberPresence::Offline => 2,
                    MemberPresence::Unknown => 3,
                };
                (rank, member.display_name.to_lowercase())
            }),
            MemberSort::Trust => members.sort_by_key(|member| (!member.trusted, member.user_id.clone())),
            MemberSort::Membership => members.sort_by_key(|member| {
                (if member.membership == "joined" { 0 } else { 1 }, member.display_name.to_lowercase())
            }),
        }
        members
    }

    fn menu_items(&self) -> Vec<MenuItem> {
        let item = |label: String, action| MenuItem { label, action };
        let routing = || item(
            format!("Relay only: {}", if crate::config::relay_only_mode_enabled() { "ON" } else { "OFF" }),
            Action::ToggleRelayOnly,
        );
        if self.screen == Screen::Login {
            return vec![
                routing(),
                item("Edit Matrix homeserver".into(), Action::EditHomeserver),
                item("Edit username".into(), Action::EditUsername),
                item("Edit password".into(), Action::EditPassword),
                item("Connect / restore session".into(), Action::Connect),
                item("Start offline P2P".into(), Action::StartOfflineP2p),
                item(format!("Relay server for Matrix-connected sessions: {}", if self.relay_mode { "ON" } else { "OFF" }), Action::ToggleRelayMode),
                item("Quit".into(), Action::Quit),
            ];
        }
        if self.screen == Screen::RoomPicker {
            let mut choices = vec![
                item("Create encrypted room".into(), Action::CreateRoom),
                item("Edit room ID / alias".into(), Action::EditRoomId),
                item("Join encrypted room".into(), Action::JoinRoom),
                item("Start offline P2P".into(), Action::StartOfflineP2p),
                item(format!("Relay server for Matrix-connected sessions: {}", if self.relay_mode { "ON" } else { "OFF" }), Action::ToggleRelayMode),
                item("Quit".into(), Action::Quit),
                routing(),
            ];
            if let Some(matrix) = &self.matrix {
                for (id, invited) in matrix.known_rooms() {
                    let label = if invited { "Review invitation" } else { "Select room" };
                    choices.push(item(format!("{label} · {id}"), Action::ChooseRoom(id)));
                }
            }
            return choices;
        }

        let mut items = match self.tab {
            Tab::Chat => vec![
                item("Write / send chat message".into(), Action::Compose),
                item("Choose file path".into(), Action::EditFilePath),
                item("Share selected file…".into(), Action::ShareFile),
                item("Edit Matrix user ID".into(), Action::EditUserId),
                item("Authorize selected user".into(), Action::AuthorizeUser),
                item("Invite selected user…".into(), Action::InviteUser),
                item("Search room members".into(), Action::SearchRoomMembers),
                item(format!("Member sort: {:?}", self.member_sort), Action::CycleMemberSort),
            ],
            Tab::Room => vec![
                item("Create encrypted room".into(), Action::CreateRoom),
                item("Edit room ID / alias".into(), Action::EditRoomId),
                item("Join encrypted room".into(), Action::JoinRoom),
                item("Edit Matrix user ID".into(), Action::EditUserId),
                item("Authorize selected user".into(), Action::AuthorizeUser),
                item("Invite selected user…".into(), Action::InviteUser),
                item("Save room participant roster…".into(), Action::ExportParticipants),
                item("Restore invitations from roster…".into(), Action::RestoreParticipants),
                item("Search room members".into(), Action::SearchRoomMembers),
                item(format!("Member sort: {:?}", self.member_sort), Action::CycleMemberSort),
            ],
            Tab::Transfers => vec![
                item("Import .torrent and seed its files to this room".into(), Action::ImportTorrent),
                item("Find providers for selected offer".into(), Action::DiscoverSelected),
                item("Download selected offer via P2P".into(), Action::DownloadSelected),
                item("Retry selected P2P download".into(), Action::RetrySelected),
                item("Cancel selected P2P download".into(), Action::CancelSelected),
                item("Stop selected seed".into(), Action::StopSeedingSelected),
            ],
            Tab::Swarm => vec![
                item("Refresh live room seed inventory".into(), Action::RefreshSwarm),
                item("Filter by filename / member / Peer ID".into(), Action::EditSwarmSearch),
                item("Find providers for selected seed".into(), Action::DiscoverSelected),
                item("Download selected live seed via P2P".into(), Action::DownloadSeed),
            ],
            Tab::Network => vec![
                routing(),
                item("Edit bootstrap multiaddress".into(), Action::EditBootstrapAddress),
                item("Add bootstrap peer".into(), Action::AddBootstrapAddress),
                item("Block / unblock selected peer".into(), Action::TogglePeerBlock),
                item("Switch to offline P2P (keep this swarm)".into(), Action::StartOfflineP2p),
            ],
            Tab::Activity => vec![
                item("Export diagnostics report…".into(), Action::ExportDiagnostics),
            ],
            Tab::Settings => vec![
                item(
                    format!("Automatic downloads: {}", if self.auto_download { "ON" } else { "OFF" }),
                    Action::ToggleAutoDownload,
                ),
                item(
                    format!("Relay server for Matrix-connected P2P: {}", if self.relay_mode { "ON" } else { "OFF" }),
                    Action::ToggleRelayMode,
                ),
                item(
                    if self.dht_offline { "Offline P2P mode is active".to_owned() } else { "Switch to offline P2P (keep this swarm)".to_owned() },
                    Action::StartOfflineP2p,
                ),
                item("Quit".into(), Action::Quit),
            ],
        };

        // Put the Matrix disconnect/offline transition in the active room's own
        // action menu, where it is available without navigating to Network or
        // Settings. It detaches Matrix but keeps the existing P2P worker alive.
        if matches!(self.tab, Tab::Chat | Tab::Room) && self.dht.is_some() {
            items.push(item(
                if self.dht_offline {
                    "Offline P2P active".to_owned()
                } else {
                    "Disconnect Matrix · keep P2P running".to_owned()
                },
                Action::StartOfflineP2p,
            ));
        }

        match self.tab {
            Tab::Chat | Tab::Room => {
                for member in self.visible_members() {
                    items.push(item(
                        format!("Select member: {}", member.display_name),
                        Action::SelectMember(member.user_id.clone()),
                    ));
                }
            }
            Tab::Transfers => {
                let room_offer_ids = self.room_offers.iter()
                    .map(|entry| entry.offer.transfer_id.as_str())
                    .collect::<HashSet<_>>();
                for offer in self.room_offers.iter().rev() {
                    items.push(item(
                        format!("Offer: {} ({})", offer.offer.filename, short_id(&offer.offer.transfer_id)),
                        Action::SelectOffer(offer.offer.transfer_id.clone()),
                    ));
                }
                // Live inventory is authoritative for what the current room
                // participants are actually seeding. It remains downloadable
                // even when the file was advertised in a different room session
                // and therefore has no corresponding Matrix room-history offer.
                for seeded in self.seed_inventory.iter().rev()
                    .filter(|seeded| !room_offer_ids.contains(seeded.offer.transfer_id.as_str()))
                {
                    items.push(item(
                        format!(
                            "Live room seed: {} ({} seeder(s))",
                            seeded.offer.filename,
                            seeded.display_providers(self.dht.as_ref()).len(),
                        ),
                        Action::SelectSeed(seeded.offer.transfer_id.clone()),
                    ));
                    if seeded.offer.transfer_id == self.selected_seed {
                        for peer in &seeded.provider_peer_ids {
                            if !self.blocked_peers.contains(peer) {
                                items.push(item(format!("Download from {peer}"), Action::DownloadFrom(
                                    seeded.offer.transfer_id.clone(), seeded.offer.sha256.clone(), peer.clone(),
                                )));
                            }
                        }
                    }
                }
                for transfer in self.transfer_queue.iter().rev() {
                    items.push(item(
                        format!("Transfer: {} [{:?}]", transfer.filename, transfer.phase),
                        Action::SelectTransfer(transfer.transfer_id.clone()),
                    ));
                }
            }
            Tab::Swarm => {
                let query = self.swarm_search.trim().to_lowercase();
                for seeded in self.seed_inventory.iter().filter(|seeded| {
                    query.is_empty()
                        || seeded.offer.filename.to_lowercase().contains(&query)
                        || seeded.offer.transfer_id.to_lowercase().contains(&query)
                        || seeded.provider_peer_ids.iter().any(|peer| peer.to_lowercase().contains(&query))
                        || seeded.provider_peer_ids.iter().any(|peer| self.room_peers.iter().any(|(user, ids)| ids.contains(peer) && user.to_lowercase().contains(&query)))
                }) {
                    items.push(item(
                        format!("Seed: {} ({} peer(s))", seeded.offer.filename, seeded.display_providers(self.dht.as_ref()).len()),
                        Action::SelectSeed(seeded.offer.transfer_id.clone()),
                    ));
                }
            }
            Tab::Network => {
                let announced = sorted_room_peers(&self.room_peers);
                for peer in additional_network_peers(&self.connected_peers, &self.blocked_peers, &announced) {
                    items.push(item(format!("Peer: {peer} · observed or blocked"), Action::SelectPeer(peer)));
                }
                for (user, peer) in announced {
                    items.push(item(format!("Peer: {peer} · {user}"), Action::SelectPeer(peer)));
                }
            }
            Tab::Activity | Tab::Settings => {}
        }
        items
    }

    async fn handle_key(&mut self, key: KeyEvent) -> Result<()> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.confirmation = Some(Confirmation::Quit);
            return Ok(());
        }

        if self.confirmation.is_some() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    let confirmation = self.confirmation.take().expect("confirmation checked");
                    if let Err(error) = self.confirm(confirmation).await {
                        self.set_status(format!("Action failed: {error:#}"));
                    }
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.confirmation = None;
                    self.set_status("Action cancelled.");
                }
                _ => {}
            }
            return Ok(());
        }

        if let Some(purpose) = self.input_purpose {
            match key.code {
                KeyCode::Esc => {
                    self.input_purpose = None;
                    self.input_value.clear();
                    self.path_completion = None;
                    self.set_status("Input cancelled.");
                }
                KeyCode::Tab if is_path_input(purpose) => self.complete_path(false),
                KeyCode::BackTab if is_path_input(purpose) => self.complete_path(true),
                KeyCode::Enter if purpose == InputPurpose::ChatDraft => {
                    let body = std::mem::take(&mut self.input_value);
                    self.input_purpose = None;
                    self.chat_draft.clear();
                    if !body.trim().is_empty()
                        && let Err(error) = self.send_chat(&body).await
                    {
                        self.chat_draft = body;
                        self.set_status(format!("Message failed: {error:#}"));
                    }
                }
                KeyCode::Enter => {
                    let value = std::mem::take(&mut self.input_value);
                    self.input_purpose = None;
                    if let Err(error) = self.finish_input(purpose, value).await {
                        self.set_status(format!("Input failed: {error:#}"));
                    }
                }
                KeyCode::Backspace => {
                    self.input_value.pop();
                    self.path_completion = None;
                }
                KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.input_value.push(character);
                    self.path_completion = None;
                }
                KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End => {}
                _ => {}
            }
            return Ok(());
        }

        match key.code {
            KeyCode::Tab => self.cycle_tab(1),
            KeyCode::BackTab => self.cycle_tab(-1),
            KeyCode::Up => self.move_menu(-1),
            KeyCode::Down => self.move_menu(1),
            KeyCode::PageUp => self.content_scroll = self.content_scroll.saturating_sub(10),
            KeyCode::PageDown => self.content_scroll = self.content_scroll.saturating_add(10),
            KeyCode::Home => self.content_scroll = 0,
            KeyCode::Enter => {
                let items = self.menu_items();
                self.menu_index = if items.is_empty() {
                    0
                } else {
                    self.menu_index.min(items.len() - 1)
                };
                if let Some(selected) = items.get(self.menu_index)
                    && let Err(error) = self.activate(selected.action.clone()).await
                {
                    self.set_status(format!("Action failed: {error:#}"));
                }
            }
            KeyCode::Esc => {
                if self.screen == Screen::Chat {
                    self.confirmation = Some(Confirmation::Quit);
                }
            }
            KeyCode::Char('q') | KeyCode::Char('Q') => {
                self.confirmation = Some(Confirmation::Quit);
            }
            _ => {}
        }
        Ok(())
    }

    fn cycle_tab(&mut self, delta: isize) {
        if self.screen != Screen::Chat {
            return;
        }
        let len = Tab::ALL.len() as isize;
        let current = Tab::ALL.iter().position(|tab| *tab == self.tab).unwrap_or(0) as isize;
        let next = (current + delta).rem_euclid(len) as usize;
        self.tab = Tab::ALL[next];
        self.menu_index = 0;
        self.menu_scroll_offset = 0;
        self.content_scroll = 0;
        if self.tab == Tab::Swarm {
            self.last_inventory_refresh = Instant::now() - Duration::from_secs(30);
        }
    }

    fn move_menu(&mut self, delta: isize) {
        let len = self.menu_items().len();
        if len == 0 {
            self.menu_index = 0;
            return;
        }
        self.menu_index = (self.menu_index as isize + delta).rem_euclid(len as isize) as usize;
    }

    async fn finish_input(&mut self, purpose: InputPurpose, value: String) -> Result<()> {
        match purpose {
            InputPurpose::Homeserver => self.homeserver = value.trim().to_owned(),
            InputPurpose::Username => self.username = value.trim().to_owned(),
            InputPurpose::Password => self.password = value,
            InputPurpose::RoomId => self.room_id = value.trim().to_owned(),
            InputPurpose::UserId => self.user_id = value.trim().to_owned(),
            InputPurpose::FilePath => self.file_path = value.trim().to_owned(),
            InputPurpose::TorrentFilePath => {
                self.file_path = value.trim().to_owned();
                self.import_torrent().await?;
            }
            InputPurpose::BootstrapAddress => self.bootstrap_address = value.trim().to_owned(),
            InputPurpose::ChatDraft => self.chat_draft = value,
            InputPurpose::RosterExportPath => self.export_roster(expand_user_path(PathBuf::from(value))).await?,
            InputPurpose::RosterImportPath => self.restore_roster(expand_user_path(PathBuf::from(value))).await?,
            InputPurpose::DiagnosticsPath => {
                let report = self.diagnostics_report();
                let path = expand_user_path(PathBuf::from(&value));
                std::fs::write(&path, report)
                    .with_context(|| format!("write diagnostics to {}", path.display()))?;
                self.set_status(format!("Diagnostics exported to {}.", path.display()));
            }
            InputPurpose::MemberSearch => self.member_search = value.trim().to_owned(),
            InputPurpose::SwarmSearch => {
                self.swarm_search = value.trim().to_owned();
                self.menu_index = 0;
                self.menu_scroll_offset = 0;
            },
        }
        if self.input_purpose.is_none() && matches!(purpose, InputPurpose::Password | InputPurpose::Username) {
            self.set_status("Login field updated.");
        }
        Ok(())
    }

    async fn activate(&mut self, action: Action) -> Result<()> {
        match action {
            Action::EditHomeserver => self.begin_input(InputPurpose::Homeserver, self.homeserver.clone()),
            Action::EditUsername => self.begin_input(InputPurpose::Username, self.username.clone()),
            Action::EditPassword => self.begin_input(InputPurpose::Password, self.password.clone()),
            Action::Connect => self.connect_matrix().await?,
            Action::StartOfflineP2p => self.start_offline_p2p().await?,
            Action::CreateRoom => self.create_room().await?,
            Action::EditRoomId => self.begin_input(InputPurpose::RoomId, self.room_id.clone()),
            Action::ChooseRoom(id) => {
                self.room_id = id;
                self.set_status("Room selected. Choose Join encrypted room to confirm.");
            }
            Action::DownloadFrom(id, digest, peer) => {
                let handle = self.dht.clone().context("start P2P first")?;
                let handle = std::sync::Arc::new(handle);
                crate::NetworkSession(std::sync::Arc::downgrade(&handle)).download(&id, &digest, peer).await
                    .map_err(|_| anyhow::anyhow!("provider unavailable, refresh the swarm"))?;
                self.set_status("Download queued with selected provider.");
            }
            Action::JoinRoom => self.join_room().await?,
            Action::EditUserId => self.begin_input(InputPurpose::UserId, self.user_id.clone()),
            Action::AuthorizeUser => self.authorize_user().await?,
            Action::SearchRoomMembers => self.begin_input(InputPurpose::MemberSearch, self.member_search.clone()),
            Action::CycleMemberSort => {
                self.member_sort = match self.member_sort {
                    MemberSort::Name => MemberSort::Presence,
                    MemberSort::Presence => MemberSort::Membership,
                    MemberSort::Membership => MemberSort::Trust,
                    MemberSort::Trust => MemberSort::Name,
                };
                self.set_status(format!("Room members sorted by {:?}.", self.member_sort));
            }
            Action::InviteUser => {
                if self.user_id.trim().is_empty() {
                    self.begin_input(InputPurpose::UserId, String::new());
                    self.set_status("Enter a Matrix user ID, then choose Invite selected user.");
                } else {
                    self.confirmation = Some(Confirmation::Invite);
                }
            }
            Action::ExportParticipants => {
                self.begin_input(InputPurpose::RosterExportPath, "thematrix-room-participants.txt");
            }
            Action::RestoreParticipants => self.begin_input(InputPurpose::RosterImportPath, String::new()),
            Action::Compose => self.begin_input(InputPurpose::ChatDraft, self.chat_draft.clone()),
            Action::EditFilePath => self.begin_input(InputPurpose::FilePath, self.file_path.clone()),
            Action::ShareFile => {
                if self.file_path.trim().is_empty() {
                    self.begin_input(InputPurpose::FilePath, String::new());
                    self.set_status("Enter a file path, then choose Share selected file.");
                } else {
                    self.confirmation = Some(Confirmation::Share);
                }
            }
            Action::ImportTorrent => {
                // Never reuse file_path from the regular-share action: the user
                // must explicitly select/type a .torrent metainfo path each time.
                self.begin_input(InputPurpose::TorrentFilePath, String::new());
                self.set_status("Enter the path to a .torrent file and press Enter to queue it.");
            }
            Action::SelectMember(user_id) => {
                self.selected_member = user_id.clone();
                self.user_id = user_id;
                self.set_status("Room member selected.");
            }
            Action::SelectOffer(transfer_id) => {
                self.selected_transfer = transfer_id;
                self.set_status("Room offer selected.");
            }
            Action::SelectTransfer(transfer_id) => {
                self.selected_transfer = transfer_id;
                self.set_status("Transfer selected.");
            }
            Action::DiscoverSelected => self.discover_selected().await?,
            Action::DownloadSelected => self.download_selected().await?,
            Action::RetrySelected => self.retry_selected().await?,
            Action::CancelSelected => self.cancel_selected().await?,
            Action::StopSeedingSelected => self.stop_seeding_selected().await?,
            Action::RefreshSwarm => self.refresh_swarm().await?,
            Action::EditSwarmSearch => self.begin_input(InputPurpose::SwarmSearch, self.swarm_search.clone()),
            Action::SelectSeed(transfer_id) => {
                self.selected_transfer = transfer_id.clone();
                self.selected_seed = transfer_id;
                self.set_status("Live swarm seed selected for download.");
            }
            Action::DownloadSeed => self.download_seed().await?,
            Action::EditBootstrapAddress => self.begin_input(InputPurpose::BootstrapAddress, self.bootstrap_address.clone()),
            Action::AddBootstrapAddress => {
                if self.bootstrap_address.trim().is_empty() {
                    self.begin_input(InputPurpose::BootstrapAddress, String::new());
                } else {
                    self.add_bootstrap_address().await?;
                }
            }
            Action::SelectPeer(peer_id) => {
                self.selected_peer = peer_id;
                self.set_status("Peer selected.");
            }
            Action::TogglePeerBlock => self.toggle_selected_peer_block().await?,
            Action::ExportDiagnostics => self.begin_input(InputPurpose::DiagnosticsPath, "thematrix-diagnostics.txt"),
            Action::ToggleAutoDownload => self.toggle_auto_download().await?,
            Action::ToggleRelayOnly => {
                let enabled = !crate::config::relay_only_mode_enabled();
                crate::config::set_relay_only_mode(enabled)?;
                if let Some(handle) = &self.dht {
                    handle.set_relay_only_mode(enabled).await.context("routing saved but worker update failed")?;
                }
                self.set_status(if enabled { "Relay only enabled." } else { "Direct first enabled." });
            }
            Action::ToggleRelayMode => {
                self.relay_mode = !self.relay_mode;
                self.set_status(format!(
                    "Matrix-connected relay server mode is {} for the next P2P worker start.",
                    if self.relay_mode { "enabled" } else { "disabled" }
                ));
            }
            Action::Quit => self.confirmation = Some(Confirmation::Quit),
        }
        Ok(())
    }

    async fn confirm(&mut self, confirmation: Confirmation) -> Result<()> {
        match confirmation {
            Confirmation::Invite => self.invite_user().await?,
            Confirmation::Share => self.share_file().await?,
            Confirmation::Quit => self.shutdown().await?,
        }
        Ok(())
    }

    async fn connect_matrix(&mut self) -> Result<()> {
        self.set_status("Connecting to Matrix / restoring the saved session…");
        let controller = MatrixController::connect(
            &self.homeserver,
            &self.username,
            &self.password,
            StoragePaths::desktop(),
        ).await.context("connect to Matrix")?;
        self.password.clear();
        self.auto_download = controller.auto_download_enabled();
        self.room_updates = Some(controller.subscribe_room_updates());
        self.matrix_transfer_updates = Some(controller.subscribe_transfer_updates());
        for (_, progress) in controller.transfer_status_snapshot() {
            self.upsert_transfer(progress);
        }
        self.set_status(format!("Connected as {}. Create or join an encrypted room.", controller.user_id()));
        self.matrix = Some(controller);
        self.screen = Screen::RoomPicker;
        self.menu_index = 0;
        Ok(())
    }

    async fn start_offline_p2p(&mut self) -> Result<()> {
        if let Some(handle) = self.dht.clone() {
            if self.dht_offline {
                self.set_status("Offline P2P is already active; cached peers, relay routes, and seeds remain available.");
                return Ok(());
            }

            self.set_status("Pausing Matrix synchronization while retaining the existing P2P swarm…");
            let result = handle.detach_matrix().await;
            // DetachMatrix always switches the worker to cached-room policy;
            // an error only reports Matrix SDK cleanup trouble.
            self.matrix = None;
            self.room_updates = None;
            self.matrix_transfer_updates = None;
            self.dht_offline = true;
            self.refresh_dht_snapshots();
            if !self.room_id.is_empty() {
                self.screen = Screen::Chat;
                self.tab = Tab::Swarm;
                self.last_inventory_refresh = Instant::now() - Duration::from_secs(30);
                if let Err(error) = self.refresh_swarm().await {
                    self.set_status(format!("Offline P2P is active, but seed inventory refresh failed: {error:#}"));
                }
            }
            match result {
                Ok(()) => self.set_status(format!(
                    "Offline P2P is active; kept the existing {} connection(s), cached room authorization, relay reservations, and local seeds.",
                    handle.connected_peer_ids().len()
                )),
                Err(error) => self.set_status(format!(
                    "Offline P2P is active and the swarm was retained, but Matrix cleanup reported: {error:#}"
                )),
            }
            return Ok(());
        }

        self.set_status("Starting cached offline P2P networking…");
        let options = crate::OfflineOptions::desktop();
        let offline_relay_enabled = options.relay_server_enabled;
        let handle = options.start_worker().await.context("start offline P2P worker")?;
        self.install_dht(handle);
        self.dht_offline = true;
        if !self.room_id.is_empty() {
            self.screen = Screen::Chat;
            self.tab = Tab::Swarm;
            self.last_inventory_refresh = Instant::now() - Duration::from_secs(30);
            self.refresh_swarm().await?;
        }
        self.set_status(if offline_relay_enabled {
            "Offline P2P is running with automatic Circuit Relay enabled. Cached room membership remains usable offline; reconnect to Matrix to reconcile membership."
        } else {
            "Offline P2P is running without Circuit Relay serving. The cached room inventory remains available over direct P2P connections."
        });
        Ok(())
    }

    async fn create_room(&mut self) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix first")?;
        self.set_status("Creating private encrypted Matrix room…");
        let room_id = controller.create_encrypted_room().await.context("create encrypted room")?;
        self.room_id = room_id;
        self.select_active_room().await
    }

    async fn join_room(&mut self) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix first")?;
        if self.room_id.trim().is_empty() {
            self.begin_input(InputPurpose::RoomId, String::new());
            self.set_status("Enter a Matrix room ID or alias, then choose Join encrypted room.");
            return Ok(());
        }
        self.set_status(format!("Joining {} and enabling encryption…", self.room_id));
        controller.join_encrypted_room(&self.room_id).await.context("join encrypted Matrix room")?;
        self.select_active_room().await
    }

    async fn select_active_room(&mut self) -> Result<()> {
        let controller = self.matrix.clone().context("Matrix is not connected")?;
        let room_id = controller.active_room_id().context("Matrix has no selected room")?;
        self.room_id = room_id;
        self.set_status("Loading encrypted room history, members, and file offers…");
        let snapshot = controller.room_snapshot().await.context("load Matrix room snapshot")?;
        self.room_members = snapshot.members;
        self.timeline = snapshot.timeline;
        self.room_offers = snapshot.offers;
        self.screen = Screen::Chat;
        self.tab = Tab::Chat;
        self.menu_index = 0;
        self.content_scroll = 0;

        if let Some(handle) = self.dht.clone() {
            if let Err(error) = controller.attach_dht(&handle).await {
                self.set_status(format!("Room is ready, but the cached P2P worker could not attach: {error:#}"));
            } else {
                self.dht_offline = false;
            }
        } else {
            self.set_status("Starting authenticated Kademlia networking…");
            match controller.start_dht(
                crate::config::current().network.listen_port,
                self.relay_mode,
            ).await {
                Ok(handle) => {
                    self.install_dht(handle);
                    self.dht_offline = false;
                }
                Err(error) => {
                    self.set_status(format!("Matrix chat is ready, but P2P startup failed: {error:#}"));
                }
            }
        }
        self.refresh_dht_snapshots();
        self.set_status(if self.dht_offline {
            format!("Encrypted room ready: {} · cached P2P is running with the last verified room membership.", self.room_id)
        } else if self.dht.is_some() {
            format!("Encrypted room ready: {} · P2P discovery is active.", self.room_id)
        } else {
            format!("Encrypted room ready: {} · Matrix chat is active; P2P is unavailable.", self.room_id)
        });
        Ok(())
    }

    fn install_dht(&mut self, handle: DhtHandle) {
        if let Some(room_id) = handle.active_room_id() {
            self.room_id = room_id;
        }
        self.bootstrap_address_updates = Some(handle.subscribe_bootstrap_address());
        self.download_updates = Some(handle.subscribe_download_updates());
        let mut recipient_updates = handle.subscribe_remote_recipient_progress();
                    self.remote_recipient_progress = recipient_updates.borrow_and_update().clone();
                    self.remote_recipient_updates = Some(recipient_updates);
        self.dht_transfer_updates = Some(handle.subscribe_transfer_updates());
        for (_, progress) in handle.transfer_status_snapshot() {
            self.upsert_transfer(progress);
        }
        self.dht = Some(handle);
        self.dht_error_reported = false;
    }

    async fn send_chat(&mut self, body: &str) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix and select a room first")?;
        controller.send_chat_message(body).await.context("send encrypted Matrix message")?;
        self.chat_draft.clear();
        self.set_status("Encrypted Matrix message sent.");
        Ok(())
    }

    async fn authorize_user(&mut self) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix and select a room first")?;
        if self.user_id.trim().is_empty() {
            self.begin_input(InputPurpose::UserId, String::new());
            self.set_status("Enter a Matrix user ID, then choose Authorize selected user.");
            return Ok(());
        }
        controller.authorize_user(&self.user_id).await.context("authorize Matrix sender")?;
        self.room_members = controller.room_snapshot().await.context("refresh room after sender authorization")?.members;
        self.set_status(format!("Authorized {} in the local sender allow-list.", self.user_id));
        Ok(())
    }

    async fn invite_user(&mut self) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix and select a room first")?;
        if self.user_id.trim().is_empty() {
            self.begin_input(InputPurpose::UserId, String::new());
            self.set_status("Enter a Matrix user ID, then choose Invite selected user.");
            return Ok(());
        }
        self.set_status(format!("Inviting {}…", self.user_id));
        let outcome = controller.authorize_and_invite(&self.user_id).await.context("authorize and invite Matrix user")?;
        let detail = match outcome {
            InviteStatus::Invited => "invitation sent",
            InviteStatus::AlreadyInvited => "already invited",
            InviteStatus::AlreadyJoined => "already joined",
        };
        if let Some(dht) = self.dht.clone() {
            if let Err(error) = dht.announce_peer().await {
                self.set_status(format!("{detail}; peer announcement refresh failed: {error:#}"));
            } else {
                self.set_status(format!("{detail}: {}", self.user_id));
            }
        } else {
            self.set_status(format!("{detail}: {}", self.user_id));
        }
        self.room_members = controller.room_snapshot().await?.members;
        Ok(())
    }

    async fn import_torrent(&mut self) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix and select an encrypted room first")?;
        let dht = self.dht.clone().context("start P2P before importing a torrent for room seeding")?;
        if self.file_path.trim().is_empty() {
            self.begin_input(InputPurpose::TorrentFilePath, String::new());
            return Ok(());
        }
        let path = expand_user_path(PathBuf::from(&self.file_path));
        let manager = match self.torrent_manager.as_ref() {
            Some(manager) => manager.clone(),
            None => {
                let manager = TorrentManager::new(controller.downloads_dir());
                self.torrent_manager = Some(manager.clone());
                manager
            }
        };
        self.set_status(format!("Adding {} to the BitTorrent download queue…", path.display()));
        let job = manager.add_torrent(&path, controller, dht).await
            .context("import torrent and schedule download")?;
        self.torrent_jobs = manager.snapshot();
        self.set_status(format!(
            "Torrent queued: {} · downloading via BitTorrent, then detaching from trackers and seeding its files to this room.",
            job.name
        ));
        Ok(())
    }

    async fn share_file(&mut self) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix and select a room first")?;
        if self.file_path.trim().is_empty() {
            self.begin_input(InputPurpose::FilePath, String::new());
            self.set_status("Enter a file path, then choose Share selected file.");
            return Ok(());
        }
        self.set_status(format!("Encrypting and sharing {}…", self.file_path));
        let path = expand_user_path(PathBuf::from(&self.file_path));
        let digest = controller.share_file(
            &path,
            self.dht.as_ref(),
        ).await.context("share encrypted file")?;
        self.set_status(format!("File offered through automatic P2P / Matrix routing · SHA-256 {digest}"));
        Ok(())
    }

    async fn export_roster(&mut self, path: PathBuf) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix and select a room first")?;
        let (room_id, mut users) = controller.export_room_participants().await.context("refresh room participants")?;
        users.sort();
        let mut content = format!(
            "# TheMatrix room participants v1\n# Source room: {room_id}\n# One Matrix user ID per line; blank lines and lines beginning with # are ignored.\n\n"
        );
        for user in &users {
            content.push_str(user);
            content.push('\n');
        }
        std::fs::write(&path, content).with_context(|| format!("write participant roster to {}", path.display()))?;
        self.set_status(format!("Saved {} Matrix accounts to {}.", users.len(), path.display()));
        Ok(())
    }

    async fn restore_roster(&mut self, path: PathBuf) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix and select a room first")?;
        let contents = std::fs::read_to_string(&path).with_context(|| format!("read participant roster {}", path.display()))?;
        let own_user = controller.user_id();
        let users = parse_room_participant_list(&contents)
            .context("validate participant roster")?
            .into_iter()
            .filter(|user| user != &own_user)
            .collect::<Vec<_>>();
        if users.is_empty() {
            self.set_status("Roster contains no other Matrix accounts to invite.");
            return Ok(());
        }
        self.set_status(format!("Restoring {} room invitations…", users.len()));
        let summary = controller.invite_users(&users).await.context("restore Matrix room invitations")?;
        let report = format!(
            "Roster restore: {} invited, {} already invited, {} already joined, {} failed.",
            summary.invited, summary.already_invited, summary.already_joined, summary.failed.len()
        );
        if summary.failed.is_empty() {
            self.set_status(report);
        } else {
            let detail = summary.failed.iter().take(8)
                .map(|(user, error)| format!("{user}: {error}"))
                .collect::<Vec<_>>().join(" · ");
            self.set_status(format!("{report} {detail}"));
        }
        self.room_members = controller.room_snapshot().await?.members;
        Ok(())
    }

    fn selected_offer(&self) -> Option<(FileOffer, Vec<String>)> {
        // Keep a live swarm seed selectable after switching back to Transfers.
        // Its seeder identities are part of the offer's download route, not just
        // labels shown in the Swarm inventory.
        let selected_id = if self.tab == Tab::Swarm && !self.selected_seed.is_empty() {
            self.selected_seed.as_str()
        } else if !self.selected_transfer.is_empty() {
            self.selected_transfer.as_str()
        } else {
            self.selected_seed.as_str()
        };
        if let Some(seeded) = self.seed_inventory.iter()
            .find(|entry| entry.offer.transfer_id == selected_id)
        {
            return Some((seeded.offer.clone(), seeded.provider_peer_ids.clone()));
        }
        self.room_offers.iter()
            .find(|entry| entry.offer.transfer_id == selected_id)
            .map(|entry| (entry.offer.clone(), Vec::new()))
    }

    async fn discover_selected(&mut self) -> Result<()> {
        let dht = self.dht.clone().context("P2P worker is not running")?;
        let (offer, _) = self.selected_offer().context("select a room offer or live swarm seed first")?;
        dht.discover_providers(offer.clone()).await.context("start Kademlia provider discovery")?;
        self.set_status(format!("Searching Kademlia providers for {}…", offer.filename));
        Ok(())
    }

    async fn download_selected(&mut self) -> Result<()> {
        let dht = self.dht.clone().context("P2P worker is not running")?;
        let (offer, provider_peer_ids) = self.selected_offer()
            .context("select a room offer or live swarm seed first")?;
        if provider_peer_ids.is_empty() {
            dht.download_offer(offer.clone()).await.context("request manual P2P download")?;
        } else {
            dht.download_offer_from_room_peers(
                offer.clone(),
                self.room_id.clone(),
                provider_peer_ids,
            ).await.context("request manual P2P download from live room seeders in the current room")?;
        }
        self.set_status(format!(
            "Queued manual P2P download: {} · saving verified file under {}",
            offer.filename,
            dht.downloads_dir().display()
        ));
        Ok(())
    }

    async fn retry_selected(&mut self) -> Result<()> {
        self.download_selected().await
    }

    async fn cancel_selected(&mut self) -> Result<()> {
        let dht = self.dht.clone().context("P2P worker is not running")?;
        if self.selected_transfer.is_empty() {
            bail!("select an active transfer in the Transfers menu first");
        }
        let cancelled = dht.cancel_download(self.selected_transfer.clone()).await.context("cancel P2P download")?;
        self.set_status(if cancelled { "P2P download cancelled; authenticated resume data is retained." } else { "No queued or active download matched that transfer." });
        Ok(())
    }

    async fn stop_seeding_selected(&mut self) -> Result<()> {
        let dht = self.dht.clone().context("P2P worker is not running")?;
        if self.selected_transfer.is_empty() {
            bail!("select a transfer in the Transfers menu first");
        }
        let stopped = dht.stop_seeding(self.selected_transfer.clone()).await.context("stop seeding selected file")?;
        self.set_status(if stopped { "Seeding stopped; the local plaintext file was retained." } else { "No active seed matched that transfer." });
        Ok(())
    }

    async fn refresh_swarm(&mut self) -> Result<()> {
        let dht = self.dht.clone().context("P2P worker is not running")?;
        if self.room_id.is_empty() {
            bail!("no cached selected-room authorization is available; sign in to Matrix and select a room first");
        }
        dht.refresh_room_seed_inventory().await.context("refresh selected-room live seed inventory")?;
        self.last_inventory_refresh = Instant::now();
        self.refresh_dht_snapshots();
        self.set_status(format!("Requested live seed inventory from authorized peers in {}.", self.room_id));
        Ok(())
    }

    async fn download_seed(&mut self) -> Result<()> {
        let dht = self.dht.clone().context("P2P worker is not running")?;
        if self.room_id.is_empty() {
            bail!("no cached selected-room authorization is available; sign in to Matrix and select a room first");
        }
        let seeded = self.seed_inventory.iter()
            .find(|entry| entry.offer.transfer_id == self.selected_seed)
            .context("select a live seed in the Swarm menu first")?;
        let offer = seeded.offer.clone();
        dht.download_offer_from_room_peers(
            offer.clone(),
            self.room_id.clone(),
            seeded.provider_peer_ids.clone(),
        ).await.context("download live swarm seed via its authorized peers in the current room")?;
        self.set_status(format!(
            "Queued manual P2P download: {} · saving verified file under {}",
            offer.filename,
            dht.downloads_dir().display()
        ));
        Ok(())
    }

    async fn add_bootstrap_address(&mut self) -> Result<()> {
        let dht = self.dht.clone().context("P2P worker is not running")?;
        if self.bootstrap_address.trim().is_empty() {
            self.begin_input(InputPurpose::BootstrapAddress, String::new());
            return Ok(());
        }
        dht.add_bootstrap_address(self.bootstrap_address.clone()).await
            .context("add bootstrap multiaddress")?;
        self.set_status("Bootstrap peer address accepted by the P2P worker.");
        Ok(())
    }

    async fn toggle_selected_peer_block(&mut self) -> Result<()> {
        let dht = self.dht.clone().context("P2P worker is not running")?;
        if self.selected_peer.is_empty() {
            bail!("select a peer in the Network menu first");
        }
        let blocked = !self.blocked_peers.contains(&self.selected_peer);
        dht.set_peer_blocked(self.selected_peer.clone(), blocked).await
            .context("update local peer block list")?;
        self.set_status(format!(
            "{} peer {}.",
            if blocked { "Blocked" } else { "Unblocked" },
            self.selected_peer
        ));
        self.refresh_dht_snapshots();
        Ok(())
    }

    async fn toggle_auto_download(&mut self) -> Result<()> {
        let controller = self.matrix.clone().context("connect to Matrix first")?;
        let enabled = !self.auto_download;
        controller.set_auto_download(enabled).await.context("save automatic-download preference")?;
        self.auto_download = enabled;

        if enabled {
            // Replaying the selected room after enabling auto-download routes
            // existing offers into the DHT worker as well as future offers.
            let snapshot = controller.room_snapshot().await
                .context("replay existing room file offers for automatic downloads")?;
            self.room_members = snapshot.members;
            self.room_offers = snapshot.offers;
            for entry in snapshot.timeline {
                self.append_timeline(entry);
            }
            self.set_status("Automatic downloads enabled; existing room offers were queued for provider discovery.");
        } else {
            self.set_status("Automatic downloads disabled. Incoming Matrix file packets will be ignored.");
        }
        Ok(())
    }

    fn refresh_dht_snapshots(&mut self) {
        let Some(dht) = self.dht.as_ref() else { return; };
        self.connected_peers = dht.connected_peer_ids();
        self.blocked_peers = dht.blocked_peer_ids();
        self.peer_connections = dht.peer_connection_details();
        self.peer_health = dht.peer_health();
        self.provider_peers = dht.provider_peers();
        self.seed_inventory = dht.room_seed_inventory();
        if let Some(address) = self.bootstrap_address_updates.as_ref().and_then(|receiver| receiver.borrow().clone()) {
            self.local_bootstrap_address = address;
        }
    }

    async fn poll_updates(&mut self) -> Result<()> {
        if let Some(manager) = self.torrent_manager.as_ref() {
            self.torrent_jobs = manager.snapshot();
        }
        let mut updates = Vec::new();
        let mut lagged = false;
        let mut room_inventory_changed = false;
        if let Some(receiver) = self.room_updates.as_mut() {
            loop {
                match receiver.try_recv() {
                    Ok(update) => updates.push(update),
                    Err(broadcast::error::TryRecvError::Lagged(_)) => { lagged = true; break; }
                    Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => break,
                }
            }
        }
        for update in updates {
            match update {
                RoomUpdate::Timeline(entry) => self.append_timeline(entry),
                RoomUpdate::PeerOffer { sender, offer } => {
                    if !self.room_offers.iter().any(|entry| entry.offer.transfer_id == offer.transfer_id) {
                        self.room_offers.push(RoomFileOffer { sender, offer });
                    }
                }
                RoomUpdate::PeerSnapshot(peers) => {
                    self.room_peers.clear();
                    self.capabilities.clear();
                    for peer in peers {
                        self.room_peers.entry(peer.user_id).or_default().insert(peer.peer_id.clone());
                        self.capabilities.insert(peer.peer_id, peer.capabilities);
                    }
                    room_inventory_changed = true;
                }
                RoomUpdate::Members(members) => self.room_members = members,
                RoomUpdate::MemberPresence { user_id, presence } => {
                    if let Some(member) = self.room_members.iter_mut().find(|member| member.user_id == user_id) {
                        member.presence = presence;
                    }
                }
                RoomUpdate::PeerAnnouncement { user_id, peer_id, online, capabilities } => {
                    room_inventory_changed = true;
                    if online {
                        self.capabilities.insert(peer_id.clone(), capabilities);
                        self.room_peers.entry(user_id).or_default().insert(peer_id);
                    } else {
                        self.capabilities.remove(&peer_id);
                        if let Some(peers) = self.room_peers.get_mut(&user_id) {
                            peers.remove(&peer_id);
                            if peers.is_empty() { self.room_peers.remove(&user_id); }
                        }
                    }
                }
                RoomUpdate::InvitationJoined { room_id, selected: true } => {
                    self.room_id = room_id;
                    self.set_status("Automatically accepted a Matrix room invitation; refreshing the active room.");
                    if let Err(error) = self.select_active_room().await {
                        self.set_status(format!("Room update could not be applied: {error:#}"));
                    }
                    return Ok(());
                }
                RoomUpdate::InvitationJoined { room_id, selected: false } => {
                    self.set_status(format!("Joined invited room {room_id}."));
                }
                RoomUpdate::InvitationJoinFailed { room_id, error } => {
                    self.set_status(format!("Automatic room join failed for {room_id}: {error}"));
                }
            }
        }
        if lagged && let Some(controller) = self.matrix.clone() {
            let snapshot = controller.room_snapshot().await.context("reconcile Matrix room after missed updates")?;
            self.room_members = snapshot.members;
            self.room_offers = snapshot.offers;
            for entry in snapshot.timeline { self.append_timeline(entry); }
            room_inventory_changed = true;
        }

        // The DHT worker responds to signed peer announcements itself. When the
        // Swarm page is open, also request an inventory reconciliation here so
        // newly joined peers and withdrawals update the visible list immediately.
        if room_inventory_changed
            && self.screen == Screen::Chat
            && self.tab == Tab::Swarm
            && let Some(dht) = self.dht.clone()
        {
            if let Err(error) = dht.refresh_room_seed_inventory().await {
                self.set_status(format!("Room peer list changed, but live seed refresh failed: {error:#}"));
            } else {
                self.last_inventory_refresh = Instant::now();
            }
        }

        // Matrix packets and P2P chunks publish through separate transfer hubs.
        // Subscribe to both so the terminal UI can report automatic Matrix
        // fallback downloads and user-requested libp2p downloads in real time.
        let (matrix_progress, matrix_lagged) =
            drain_transfer_updates(&mut self.matrix_transfer_updates);
        for progress in matrix_progress {
            self.upsert_transfer(progress);
        }
        if matrix_lagged
            && let Some(matrix) = self.matrix.clone()
        {
            for (_, progress) in matrix.transfer_status_snapshot() {
                self.upsert_transfer(progress);
            }
        }

        let (dht_progress, dht_lagged) =
            drain_transfer_updates(&mut self.dht_transfer_updates);
        for progress in dht_progress {
            self.upsert_transfer(progress);
        }
        if dht_lagged
            && let Some(dht) = self.dht.clone()
        {
            for (_, progress) in dht.transfer_status_snapshot() {
                self.upsert_transfer(progress);
            }
        }

        self.refresh_dht_snapshots();
        if let Some(address) = self.bootstrap_address_updates.as_ref().and_then(|receiver| receiver.borrow().clone()) {
            if self.local_bootstrap_address != address {
                self.local_bootstrap_address = address.clone();
                self.set_status(format!("Local bootstrap address updated: {address}"));
            }
        } else if !self.local_bootstrap_address.is_empty() {
            self.local_bootstrap_address.clear();
            self.set_status("Local bootstrap address is no longer advertised.");
        }
        let mut network_updates = Vec::new();
        if let Some(receiver) = self.download_updates.as_mut() {
            loop {
                match receiver.try_recv() {
                    Ok(update) => network_updates.push(update),
                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => break,
                }
            }
        }
        for update in network_updates { self.set_status(update); }
        if let Some(receiver) = self.remote_recipient_updates.as_mut()
                && receiver.has_changed().unwrap_or(false)
            {
                self.remote_recipient_progress = receiver.borrow_and_update().clone();
            }

            if let Some(error) = self.dht.as_ref().and_then(|dht| {
            let mut receiver = dht.subscribe_errors();
            (*receiver.borrow_and_update()).clone()
        }) && !self.dht_error_reported
        {
            self.dht_error_reported = true;
            self.dht = None;
            self.connected_peers.clear();
            self.peer_connections.clear();
            self.peer_health.clear();
            self.provider_peers.clear();
            self.seed_inventory.clear();
            self.remote_recipient_updates = None;
            self.remote_recipient_progress.clear();
            self.set_status(format!("P2P worker stopped: {error}"));
        }
        if self.screen == Screen::Chat
            && self.tab == Tab::Swarm
            && self.last_inventory_refresh.elapsed() >= Duration::from_secs(15)
            && let Some(dht) = self.dht.clone()
        {
            if let Err(error) = dht.refresh_room_seed_inventory().await {
                self.set_status(format!("Live seed inventory refresh failed: {error:#}"));
            } else {
                self.last_inventory_refresh = Instant::now();
                self.seed_inventory = dht.room_seed_inventory();
            }
        }
        Ok(())
    }

    fn append_timeline(&mut self, entry: RoomTimelineEntry) {
        if self.timeline.iter().any(|existing| existing.event_id == entry.event_id) { return; }
        self.timeline.push(entry);
        if self.timeline.len() > 500 {
            let excess = self.timeline.len() - 500;
            self.timeline.drain(0..excess);
        }
    }

    fn upsert_transfer(&mut self, progress: TransferProgress) {
        if let Some(existing) = self.transfer_queue.iter_mut().find(|entry| entry.transfer_id == progress.transfer_id && entry.direction == progress.direction) {
            *existing = progress;
        } else {
            self.transfer_queue.push(progress);
        }
        if self.transfer_queue.len() > 500 {
            let excess = self.transfer_queue.len() - 500;
            self.transfer_queue.drain(0..excess);
        }
    }

    fn diagnostics_report(&self) -> String {
        let mut report = format!(
            "TheMatrix diagnostics\nVersion: {}\nSelected room: {}\nP2P running: {}\nConnected peers: {}\nBlocked peers: {}\nKnown room peers: {}\n",
            env!("CARGO_PKG_VERSION"),
            self.room_id,
            self.dht.is_some(),
            self.connected_peers.len(),
            self.blocked_peers.len(),
            self.room_peers.values().map(HashSet::len).sum::<usize>(),
        );
        if let Some(dht) = self.dht.as_ref() {
            report.push_str(&format!("Local Peer ID: {}\n", dht.local_peer_id()));
        }
        report.push_str("\nRoom peer inventory:\n");
        for (user, peer) in sorted_room_peers(&self.room_peers) {
            report.push_str(&format!("{user} / {peer} / {}\n", peer_status(self, &peer)));
        }
        report.push_str("\nRecent activity:\n");
        for line in self.activity.iter().rev().take(200) {
            report.push_str(line);
            report.push('\n');
        }
        report.push_str("\nThis report excludes Matrix passwords, access tokens, session files, and private libp2p keys. Review identifiers and diagnostic messages before sharing.\n");
        report
    }

    async fn shutdown(&mut self) -> Result<()> {
        self.set_status("Shutting down torrent intake, P2P, and Matrix room sync…");
        let result = crate::engine::shutdown_session(
            self.matrix.take(),
            self.dht.take(),
            self.torrent_manager.take(),
        ).await;
        self.should_quit = true;
        result.map_err(anyhow::Error::msg)
    }
}

fn panel<'a>() -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title_style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))
}

fn draw(frame: &mut ratatui::Frame<'_>, app: &mut TuiApp) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(if app.screen == Screen::Chat { 3 } else { 0 }),
            Constraint::Min(8),
            Constraint::Length(if app.input_purpose.is_some() { 4 } else { 3 }),
            Constraint::Length(1),
        ])
        .split(area);

    if app.screen == Screen::Chat {
        let tabs = if area.width < 72 { std::slice::from_ref(&app.tab) } else { &Tab::ALL };
        let titles = tabs.iter().map(|tab| Line::from(tab.title()));
        let selected = tabs.iter().position(|tab| *tab == app.tab).unwrap_or(0);
        frame.render_widget(
            Tabs::new(titles)
                .select(selected)
                .highlight_style(Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD))
                .divider(" │ ")
                .block(panel().title(" TheMatrix · Tab / Shift+Tab ")),
            chunks[0],
        );
    }

    let compact = area.width < 70;
    let body = Layout::default()
        .direction(if compact { Direction::Vertical } else { Direction::Horizontal })
        .constraints([Constraint::Length(if compact { 6 } else { (area.width / 3).min(36) }), Constraint::Min(1)])
        .split(chunks[1]);

    let items = app.menu_items();
    app.menu_index = if items.is_empty() {
        0
    } else {
        app.menu_index.min(items.len() - 1)
    };
    let menu_rows = items.iter().map(|item| ListItem::new(item.label.clone())).collect::<Vec<_>>();
    // Preserve ListState's viewport offset between frames. Ratatui adjusts it
    // while rendering whenever the selected row leaves the visible pane.
    let mut menu_state = ListState::default()
        .with_selected((!items.is_empty()).then_some(app.menu_index))
        .with_offset(app.menu_scroll_offset);
    let menu_title = match app.screen {
        Screen::Login => "Startup",
        Screen::RoomPicker => "Encrypted room",
        Screen::Chat => "Actions · ↑ / ↓",
    };
    frame.render_stateful_widget(
        List::new(menu_rows)
            .block(panel().title(menu_title))
            .highlight_symbol("› ")
            .highlight_style(Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)),
        body[0],
        &mut menu_state,
    );
    app.menu_scroll_offset = menu_state.offset();

    match app.screen {
        Screen::Login => draw_login(frame, body[1], app),
        Screen::RoomPicker => draw_room_picker(frame, body[1], app),
        Screen::Chat => draw_tab_content(frame, body[1], app),
    }

    let prompt = if app.confirmation.is_some() {
        Paragraph::new("")
    } else if let Some(purpose) = app.input_purpose {
        let value = if purpose == InputPurpose::Password {
            "•".repeat(app.input_value.chars().count())
        } else {
            app.input_value.clone()
        };
        let completion_hint = app.path_completion.as_ref()
            .filter(|_| is_path_input(purpose))
            .filter(|completion| completion.candidates.len() > 1)
            .map(|completion| {
                let names = completion.candidates.iter().take(6).cloned().collect::<Vec<_>>().join("  ");
                format!("Matches: {names}{}", if completion.candidates.len() > 6 { "  …" } else { "" })
            });
        let mut prompt = format!("{}  {}", input_label(purpose), value);
        if let Some(hint) = completion_hint {
            prompt.push('\n');
            prompt.push_str(&hint);
        }
        Paragraph::new(prompt)
            .style(Style::default().fg(Color::Yellow))
            .block(panel().title(if is_path_input(purpose) { "Path" } else { "Input" }))
    } else {
        Paragraph::new(app.status.clone())
            .block(panel().title("Status"))
    };
    frame.render_widget(prompt, chunks[2]);
    frame.render_widget(
        Paragraph::new(if app.confirmation.is_some() {
            "Y / Enter confirm   N / Esc cancel"
        } else if let Some(purpose) = app.input_purpose {
            if is_path_input(purpose) { "Enter accept   Esc cancel   Tab / Shift+Tab complete" }
            else if purpose == InputPurpose::ChatDraft { "Enter send   Esc cancel" }
            else { "Enter accept   Esc cancel" }
        } else if app.screen == Screen::Chat && compact {
            "↑↓ actions   Enter select   Tab switch   Q quit"
        } else if app.screen == Screen::Chat {
            "↑↓ actions   Enter select   Tab switch   PgUp/PgDn scroll   Q quit"
        } else {
            "↑↓ actions   Enter select   Q quit"
        })
            .style(Style::default().fg(Color::Gray)),
        chunks[3],
    );

    if let Some(confirmation) = app.confirmation {
        let popup = centered_rect(72, 5, area);
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(confirmation_text(confirmation))
                .wrap(Wrap { trim: true })
                .block(panel().title("Confirm")),
            popup,
        );
    }
}

fn draw_login(frame: &mut ratatui::Frame<'_>, area: Rect, app: &TuiApp) {
    let password = "•".repeat(app.password.chars().count());
    let body = vec![
        Line::from(Span::styled("TheMatrix", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))),
        Line::from("Encrypted Matrix chat and libp2p file distribution"),
        Line::from(""),
        Line::from(format!("Homeserver : {}", app.homeserver)),
        Line::from(format!("Username   : {}", app.username)),
        Line::from(format!("Password   : {password}")),
        Line::from(""),
        Line::from("Select a field to edit it."),
        Line::from("Connect restores an existing local Matrix session when available."),
        Line::from("Offline P2P can start before Matrix login and attach to a room later."),
        Line::from(format!("Matrix-connected relay server mode: {}", if app.relay_mode { "enabled" } else { "disabled" })),
        Line::from(format!("Offline relay server default: {}", if crate::config::current().relay.offline_server_enabled { "enabled" } else { "disabled" })),
    ];
    frame.render_widget(
        Paragraph::new(body).wrap(Wrap { trim: false })
            .block(panel().title("Sign in")),
        area,
    );
}

fn draw_room_picker(frame: &mut ratatui::Frame<'_>, area: Rect, app: &TuiApp) {
    let body = vec![
        Line::from(Span::styled("Matrix session connected", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))),
        Line::from("Create a new private encrypted room, or enter an existing room ID / alias."),
        Line::from(""),
        Line::from(format!("Room ID / alias: {}", app.room_id)),
        Line::from(""),
        Line::from("Your account's saved session is shared with the desktop client."),
        Line::from(format!("Matrix-connected relay server mode: {}", if app.relay_mode { "enabled" } else { "disabled" })),
        Line::from(format!("Offline relay server default: {}", if crate::config::current().relay.offline_server_enabled { "enabled" } else { "disabled" })),
    ];
    frame.render_widget(
        Paragraph::new(body).wrap(Wrap { trim: false })
            .block(panel().title("Select a room")),
        area,
    );
}

fn draw_tab_content(frame: &mut ratatui::Frame<'_>, area: Rect, app: &TuiApp) {
    let title = format!("{} · {}", app.tab.title(), app.room_id);
    match app.tab {
        Tab::Chat => {
            let split = Layout::default()
                .direction(Direction::Horizontal)
                .constraints(if area.width < 72 {
                    [Constraint::Min(0), Constraint::Length(0)]
                } else {
                    [Constraint::Percentage(70), Constraint::Percentage(30)]
                })
                .split(area);
            let chat_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(5), Constraint::Length(4)])
                .split(split[0]);
            let mut lines = Vec::new();
            for entry in app.timeline.iter().rev().take(200).rev() {
                match &entry.content {
                    RoomTimelineContent::Chat { body } => lines.push(Line::from(vec![
                        Span::styled(entry.sender.as_str(), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                        Span::raw(format!("  {body}")),
                    ])),
                    RoomTimelineContent::FileShared { filename, total_bytes } => {
                        lines.push(Line::from(format!("{}  [file] {} · {}", entry.sender, filename, format_bytes(*total_bytes))));
                    }
                }
            }
            if lines.is_empty() {
                lines.push(Line::from("No recent messages. Write a message from the Chat action menu."));
            }
            frame.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: true }).scroll((app.content_scroll, 0)).block(panel().title(title)),
                chat_chunks[0],
            );
            frame.render_widget(
                Paragraph::new(if app.input_purpose == Some(InputPurpose::ChatDraft) {
                    app.input_value.clone()
                } else {
                    "Select “Write / send chat message” to compose. Enter sends; Esc cancels.".to_owned()
                })
                    .wrap(Wrap { trim: true })
                    .block(panel().title("Encrypted message composer")),
                chat_chunks[1],
            );
            if split[1].width == 0 {
                return;
            }
            let members = app.visible_members().into_iter().take(100).map(|member| {
                let state = if member.membership == "joined" { "joined" } else { "invited" };
                let ids = app.room_peers.get(&member.user_id);
                let p2p = ids.and_then(|ids| ids.iter().find(|peer| app.connected_peers.contains(*peer)))
                    .map(|peer| peer_status(app, peer))
                    .unwrap_or_else(|| if ids.is_some_and(|ids| !ids.is_empty()) { "P2P announced".to_owned() } else { "P2P unknown".to_owned() });
                format!("{} · {} · {} · {}", member.display_name, state, presence_label(member.presence), p2p)
            }).collect::<Vec<_>>();
            frame.render_widget(
                Paragraph::new(format!("Filter: {} · Sort: {:?}\n{}", app.member_search, app.member_sort, if members.is_empty() { "No matching room members.".to_owned() } else { members.join("\n") }))
                    .wrap(Wrap { trim: true })
                    .scroll((app.content_scroll, 0))
                    .block(panel().title(format!("Members · {}", app.room_members.len()))),
                split[1],
            );
        }
        Tab::Room => {
            let mut lines = vec![
                Line::from(format!("Active encrypted room: {}", app.room_id)),
                Line::from(format!("Signed-in account: {}", app.matrix.as_ref().map(MatrixController::user_id).unwrap_or_default())),
                Line::from(format!("Joined members: {}", app.room_members.iter().filter(|member| member.membership == "joined").count())),
                Line::from(format!("Pending invitations: {}", app.room_members.iter().filter(|member| member.membership == "invited").count())),
                Line::from(""),
                Line::from("Select a member from the action menu, then authorize or invite the selected Matrix user ID."),
                Line::from(format!("Selected user: {}", app.selected_member)),
            ];
            lines.push(Line::from(format!("Filter: {} · Sort: {:?}", app.member_search, app.member_sort)));
            for member in app.visible_members().into_iter().take(100) {
                lines.push(Line::from(format!(
                    "{} · {} · {} · trusted={}",
                    member.display_name, member.user_id, member.membership, member.trusted
                )));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true })
                    .scroll((app.content_scroll, 0))
                .block(panel().title("Room members and roster tools")), area);
        }
        Tab::Transfers => {
            let mut lines = vec![
                Line::from(format!("Room-shared offers: {}", app.room_offers.len())),
                Line::from(format!("Selected transfer: {}", short_id(&app.selected_transfer))),
                Line::from(format!("Recipient reports: {} (not local verified receipts)", app.remote_recipient_progress.len())),
                Line::from("Room offers are not a list of active seeds. Use provider lookup, or Browse Swarm for live libp2p seeds."),
                Line::from("Import .torrent from the action menu: BitTorrent download → tracker disconnect → encrypted room P2P seeding."),
                Line::from(""),
            ];
            for job in app.torrent_jobs.iter().rev().take(60) {
                let percent = if job.total_bytes == 0 { 0.0 } else {
                    (job.completed_bytes as f64 / job.total_bytes as f64).clamp(0.0, 1.0) * 100.0
                };
                lines.push(Line::from(format!(
                    "Torrent: {} · {} · {:.0}% · {} room file(s) shared",
                    job.name, job.phase.label(), percent, job.shared_files
                )));
                if let Some(error) = job.error.as_ref() {
                    lines.push(Line::from(format!("   error: {error}")));
                }
            }
            lines.push(Line::from(""));
            for update in app.remote_recipient_progress.iter().rev().take(40) {
                lines.push(Line::from(format!("Recipient {} · {} · {} / {} · {}", short_id(&update.recipient_peer_id), update.filename, format_bytes(update.completed_bytes), format_bytes(update.total_bytes), if update.complete { "REPORTED COMPLETE" } else { "RECEIVING" })));
            }
            lines.push(Line::from(""));
            if let Some(dht) = app.dht.as_ref() {
                lines.push(Line::from(format!("Downloads folder: {}", dht.downloads_dir().display())));
                for seeded in dht.seeded_files().iter().take(100) {
                    let local_copy = seeded.download_path.as_ref()
                        .map(|path| format!("saved at {}", path.display()))
                        .unwrap_or_else(|| "plaintext copy not found in Downloads".to_owned());
                    lines.push(Line::from(format!(
                        "Local seed: {} · {} · {}",
                        seeded.filename,
                        format_bytes(seeded.total_bytes),
                        local_copy
                    )));
                }
            }
            for item in app.transfer_queue.iter().rev().take(100) {
                let direction = if item.direction == TransferDirection::Incoming { "↓" } else { "↑" };
                let provider_count = self_provider_count(app, &item.transfer_id)
                    .or(item.provider_count);
                lines.push(Line::from(format!(
                    "{direction} {} · {:?} · {} / {} · providers {}",
                    item.filename,
                    item.phase,
                    format_bytes(item.completed_bytes.min(item.total_bytes)),
                    format_bytes(item.total_bytes),
                    provider_count.map(|count| count.to_string()).unwrap_or_else(|| "?".to_owned())
                )));
            }
            lines.push(Line::from(""));
            for offer in app.room_offers.iter().rev().take(60) {
                lines.push(Line::from(format!(
                    "Offer: {} · {} · {}",
                    offer.offer.filename, format_bytes(offer.offer.total_bytes), short_id(&offer.offer.transfer_id)
                )));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true })
                    .scroll((app.content_scroll, 0))
                .block(panel().title("Transfers and room offers")), area);
        }
        Tab::Swarm => {
            let query = app.swarm_search.trim().to_lowercase();
            let visible = app.seed_inventory.iter().filter(|item| {
                query.is_empty()
                    || item.offer.filename.to_lowercase().contains(&query)
                    || item.offer.transfer_id.to_lowercase().contains(&query)
                    || item.provider_peer_ids.iter().any(|peer| peer.to_lowercase().contains(&query))
                    || item.provider_peer_ids.iter().any(|peer| app.room_peers.iter().any(|(user, ids)| ids.contains(peer) && user.to_lowercase().contains(&query)))
            }).collect::<Vec<_>>();
            let mut lines = vec![
                Line::from("Live seed inventory is paginated over authenticated libp2p. Matrix mode requires a current signed lease; offline mode reuses previously verified membership for the cached room. Local blocks always apply."),
                Line::from(format!("Live seeded files: {} / {} matching", app.seed_inventory.len(), visible.len())),
                Line::from(format!("Filter: {}", app.swarm_search)),
                Line::from(format!("Selected seed: {}", short_id(&app.selected_seed))),
                Line::from(format!(
                    "Local Downloads folder: {}",
                    app.dht.as_ref().map(|dht| dht.downloads_dir().display().to_string()).unwrap_or_else(|| "(P2P worker not running)".to_owned())
                )),
                Line::from(""),
            ];
            for seeded in visible {
                let providers = seeded.display_providers(app.dht.as_ref());
                lines.push(Line::from(format!(
                    "{} · {} · {} seeder(s) · {}",
                    seeded.offer.filename,
                    format_bytes(seeded.offer.total_bytes),
                    providers.len(),
                    short_id(&seeded.offer.transfer_id)
                )));
                for peer in providers.iter().take(8) {
                    let owner = room_peer_owner_label(app, peer);
                    lines.push(Line::from(format!("   {owner} · {peer}")));
                }
            }
            if app.seed_inventory.is_empty() {
                lines.push(Line::from("No live seeds reported yet. Refresh inventory or wait for room peers to respond."));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true })
                    .scroll((app.content_scroll, 0))
                .block(panel().title("Browse swarm · manual downloads")), area);
        }
        Tab::Network => {
            let relay_directory_records = app.dht.as_ref()
                .map(DhtHandle::relay_directory_records)
                .unwrap_or_default();
            let mut lines = vec![
                Line::from(format!("P2P worker: {}", if app.dht.is_some() { "running" } else { "offline" })),
                Line::from(format!("Local Peer ID: {}", app.dht.as_ref().map(DhtHandle::local_peer_id).unwrap_or("not started"))),
                Line::from(format!("Connected peers: {} · Room-announced peers: {}", app.connected_peers.len(), app.room_peers.values().map(HashSet::len).sum::<usize>())),
                Line::from(format!("Blocked peers: {}", app.blocked_peers.len())),
                Line::from(format!("Local advertised bootstrap address: {}", if app.local_bootstrap_address.is_empty() { "(not available yet)" } else { &app.local_bootstrap_address })),
                Line::from(format!("Bootstrap address to add: {}", app.bootstrap_address)),
                Line::from(format!("Relay server: {}", app.dht.as_ref().map(DhtHandle::is_relay_server_enabled).map(|enabled| if enabled { "enabled" } else { "disabled" }).unwrap_or("not started"))),
                Line::from(format!("Verified distributed relay directory: {} relay peer(s)", relay_directory_records.len())),
                Line::from(format!("Published discovery routes: {} (history, not reachability)",
                    app.dht.as_ref().and_then(|dht| dht.last_discovery_route_count())
                        .map(|count| count.to_string()).unwrap_or_else(|| "not confirmed".into()))),
                Line::from(format!("Selected peer: {}", app.selected_peer)),
                Line::from(""),
            ];
            for record in relay_directory_records.iter().take(200) {
                let direct = record.addresses.iter()
                    .filter(|address| !address.contains("/p2p-circuit/"))
                    .count();
                let circuits = record.addresses.len().saturating_sub(direct);
                lines.push(Line::from(format!(
                    "Relay: {} · {} · direct {direct} / circuit {circuits} · lease {}",
                    record.peer_id,
                    record.matrix_user_id,
                    record.expires_at,
                )));
            }
            let announced = sorted_room_peers(&app.room_peers);
            let additional = additional_network_peers(&app.connected_peers, &app.blocked_peers, &announced);
            lines.push(Line::from("Observed or blocked peers without a room announcement:"));
            for peer in additional.iter().take(200) {
                lines.push(Line::from(format!("{} · {}", peer_status(app, peer), peer)));
            }
            if additional.len() > 200 {
                lines.push(Line::from("Additional peers are available in the action menu."));
            }
            for (user, peer) in announced.into_iter().take(200) {
                lines.push(Line::from(format!("{} · {} · {}", peer_status(app, &peer), peer, user)));
                if let Some(caps) = app.capabilities.get(&peer)
                    && !caps.is_empty()
                {
                    lines.push(Line::from(format!("   capabilities: {}", caps.join(", "))));
                }
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true })
                    .scroll((app.content_scroll, 0))
                .block(panel().title("Network · peer health · trust · bootstrap")), area);
        }
        Tab::Activity => {
            let lines = app.activity.iter().rev().take(250).map(|line| Line::from(line.clone())).collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true })
                    .scroll((app.content_scroll, 0))
                .block(panel().title("Recent application activity")), area);
        }
        Tab::Settings => {
            let lines = vec![
                Line::from(format!("Automatic downloads: {}", if app.auto_download { "enabled" } else { "disabled" })),
                Line::from(format!("Matrix-connected relay server mode for next worker start: {}", if app.relay_mode { "enabled" } else { "disabled" })),
                Line::from(format!("Offline relay server default: {}", if crate::config::current().relay.offline_server_enabled { "enabled" } else { "disabled" })),
                Line::from(format!("P2P worker active: {}", app.dht.is_some())),
                Line::from(format!("P2P mode: {}", if app.dht_offline { "offline cached overlay" } else if app.dht.is_some() { "Matrix-authorized room overlay" } else { "not running" })),
                Line::from(format!("Config file: {}", crate::config::config_path().map(|path| path.display().to_string()).unwrap_or_else(|_| "unavailable".to_owned()))),
                Line::from(""),
                Line::from("Configuration values are loaded from config.toml at startup."),
                Line::from("Relay server selection here applies to Matrix-connected P2P starts. Offline startup uses relay.offline_server_enabled."),
            ];
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true })
                    .scroll((app.content_scroll, 0))
                .block(panel().title("Application settings")), area);
        }
    }
}

fn self_provider_count(app: &TuiApp, transfer_id: &str) -> Option<usize> {
    app.provider_peers.get(transfer_id).map(Vec::len)
}

fn confirmation_text(confirmation: Confirmation) -> &'static str {
    match confirmation {
        Confirmation::Invite => "Invite this Matrix account to the selected encrypted room and add it to the local sender allow-list?",
        Confirmation::Share => "Encrypt and share the selected file with joined members of the encrypted Matrix room?",
        Confirmation::Quit => "Exit TheMatrix and cleanly stop P2P networking and Matrix room sync?",
    }
}

fn input_label(purpose: InputPurpose) -> &'static str {
    match purpose {
        InputPurpose::Homeserver => "Homeserver URL:",
        InputPurpose::Username => "Matrix username:",
        InputPurpose::Password => "Matrix password:",
        InputPurpose::RoomId => "Room ID or alias:",
        InputPurpose::UserId => "Matrix user ID:",
        InputPurpose::FilePath => "File path:",
        InputPurpose::TorrentFilePath => "Torrent file path:",
        InputPurpose::BootstrapAddress => "Bootstrap multiaddress:",
        InputPurpose::ChatDraft => "Message:",
        InputPurpose::RosterExportPath => "Roster output path:",
        InputPurpose::RosterImportPath => "Roster input path:",
        InputPurpose::DiagnosticsPath => "Diagnostics output path:",
        InputPurpose::MemberSearch => "Filter room members:",
        InputPurpose::SwarmSearch => "Filter live swarm inventory:",
    }
}

fn next_completion_index(active_index: Option<usize>, candidate_count: usize, reverse: bool) -> usize {
    if candidate_count == 0 {
        return 0;
    }
    match (active_index, reverse) {
        (Some(index), true) => (index + candidate_count - 1) % candidate_count,
        (Some(index), false) => (index + 1) % candidate_count,
        (None, true) => candidate_count - 1,
        (None, false) => 0,
    }
}

fn expand_user_path(path: PathBuf) -> PathBuf {
    let value = path.to_string_lossy().into_owned();
    if value == "~" {
        return dirs::home_dir().unwrap_or(path);
    }
    if let Some(relative) = value.strip_prefix("~/") {
        return dirs::home_dir()
            .map(|home| home.join(relative))
            .unwrap_or(path);
    }
    path
}

fn is_path_input(purpose: InputPurpose) -> bool {
    matches!(
        purpose,
        InputPurpose::FilePath
            | InputPurpose::TorrentFilePath
            | InputPurpose::RosterExportPath
            | InputPurpose::RosterImportPath
            | InputPurpose::DiagnosticsPath
    )
}

/// Return matching filesystem entries while keeping the user's original path
/// spelling (including relative paths and ~/ prefixes) in the completion.
fn complete_filesystem_path(input: &str) -> Vec<String> {
    if input == "~" {
        return dirs::home_dir().filter(|home| home.is_dir()).map(|_| "~/".to_owned()).into_iter().collect();
    }

    let (typed_parent, name_prefix) = match input.rfind('/') {
        Some(index) => (&input[..=index], &input[index + 1..]),
        None => ("", input),
    };
    let search_parent = if typed_parent.is_empty() {
        PathBuf::from(".")
    } else if typed_parent == "~/" {
        match dirs::home_dir() {
            Some(home) => home,
            None => return Vec::new(),
        }
    } else if let Some(relative_to_home) = typed_parent.strip_prefix("~/") {
        match dirs::home_dir() {
            Some(home) => home.join(relative_to_home),
            None => return Vec::new(),
        }
    } else {
        PathBuf::from(typed_parent)
    };

    let Ok(entries) = std::fs::read_dir(search_parent) else {
        return Vec::new();
    };
    let mut candidates = entries.filter_map(|entry| {
        let entry = entry.ok()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(name_prefix) || name.is_empty() {
            return None;
        }
        // Match shell behavior: hidden entries are omitted unless the typed
        // component itself begins with a dot.
        if name.starts_with('.') && !name_prefix.starts_with('.') {
            return None;
        }
        let is_directory = entry.metadata().ok()?.is_dir();
        Some(format!("{typed_parent}{name}{}", if is_directory { "/" } else { "" }))
    }).collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        left.to_lowercase().cmp(&right.to_lowercase()).then_with(|| left.cmp(right))
    });
    candidates
}

fn presence_label(presence: MemberPresence) -> &'static str {
    match presence {
        MemberPresence::Online => "online",
        MemberPresence::Unavailable => "away",
        MemberPresence::Offline => "offline",
        MemberPresence::Unknown => "unknown",
    }
}

fn room_peer_owner_label(app: &TuiApp, peer_id: &str) -> String {
    let Some(user_id) = app.room_peers.iter()
        .find_map(|(user_id, peers)| peers.contains(peer_id).then_some(user_id))
    else {
        return "Room peer".to_owned();
    };
    app.room_members.iter()
        .find(|member| &member.user_id == user_id)
        .map(|member| format!("{} · {}", member.display_name, user_id))
        .unwrap_or_else(|| user_id.clone())
}

fn peer_status(app: &TuiApp, peer_id: &str) -> String {
    if app.blocked_peers.contains(peer_id) { return "BLOCKED".to_owned(); }
    if !app.connected_peers.contains(peer_id) { return "NOT CONNECTED".to_owned(); }
    let route = app.peer_connections.get(peer_id)
        .map(|(relayed, elapsed)| format!("{} · {} ms", if *relayed { "RELAY" } else { "DIRECT" }, elapsed))
        .unwrap_or_else(|| "route pending".to_owned());
    let health = match app.peer_health.get(peer_id).map(|health| health.status) {
        Some(PeerHealthStatus::Healthy) => "HEALTHY",
        Some(PeerHealthStatus::Degraded) => "DEGRADED",
        Some(PeerHealthStatus::Unsupported) => "PING UNSUPPORTED",
        _ => "CHECKING",
    };
    format!("CONNECTED · {route} · {health}")
}

// Both desktop SDK and TUI use the worker's actual connected peer snapshot.
// Room announcements are metadata, not proof of a current connection.
fn additional_network_peers(
    connected: &HashSet<String>,
    blocked: &HashSet<String>,
    announced: &[(String, String)],
) -> Vec<String> {
    let known: HashSet<&str> = announced.iter().map(|(_, peer)| peer.as_str()).collect();
    let mut peers: Vec<_> = connected.union(blocked)
        .filter(|peer| !known.contains(peer.as_str())).cloned().collect();
    peers.sort_unstable();
    peers
}

fn sorted_room_peers(peers: &HashMap<String, HashSet<String>>) -> Vec<(String, String)> {
    let mut result = peers.iter()
        .flat_map(|(user, ids)| ids.iter().map(move |id| (user.clone(), id.clone())))
        .collect::<Vec<_>>();
    result.sort_by(|left, right| left.1.cmp(&right.1));
    result
}

fn short_id(value: &str) -> String {
    value.chars().take(8).collect()
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.1} {}", UNITS[unit]) }
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let width = (area.width * percent_x / 100).max(20).min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

fn drain_transfer_updates(
    receiver: &mut Option<broadcast::Receiver<TransferProgress>>,
) -> (Vec<TransferProgress>, bool) {
    let Some(receiver) = receiver.as_mut() else {
        return (Vec::new(), false);
    };
    let mut updates = Vec::new();
    let mut lagged = false;
    loop {
        match receiver.try_recv() {
            Ok(update) => updates.push(update),
            Err(broadcast::error::TryRecvError::Lagged(_)) => lagged = true,
            Err(
                broadcast::error::TryRecvError::Empty
                | broadcast::error::TryRecvError::Closed,
            ) => break,
        }
    }
    (updates, lagged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_cycle_wraps_in_both_directions() {
        let mut app = TuiApp {
            screen: Screen::Chat,
            tab: Tab::Settings,
            ..TuiApp::default()
        };
        app.cycle_tab(1);
        assert_eq!(app.tab, Tab::Chat);
        app.cycle_tab(-1);
        assert_eq!(app.tab, Tab::Settings);
    }

    #[test]
    fn room_peer_rows_are_sorted_by_peer_id() {
        let mut peers = HashMap::new();
        peers.insert("@z:example.org".to_owned(), HashSet::from(["peer-z".to_owned()]));
        peers.insert("@a:example.org".to_owned(), HashSet::from(["peer-a".to_owned()]));
        let rows = sorted_room_peers(&peers);
        assert_eq!(rows[0].1, "peer-a");
        assert_eq!(rows[1].1, "peer-z");
    }

    #[test]
    fn path_completion_preserves_spaces_and_marks_directories() {
        let root = std::env::temp_dir().join(format!("thematrix-tui-completion-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("alpha folder")).unwrap();
        std::fs::write(root.join("alpha file.txt"), b"test").unwrap();
        let prefix = format!("{}/alpha", root.display());
        let candidates = complete_filesystem_path(&prefix);
        assert!(candidates.contains(&format!("{}/alpha folder/", root.display())));
        assert!(candidates.contains(&format!("{}/alpha file.txt", root.display())));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tilde_expansion_only_applies_to_the_home_path_prefix() {
        if let Some(home) = dirs::home_dir() {
            assert_eq!(expand_user_path(PathBuf::from("~/Downloads/file.txt")), home.join("Downloads/file.txt"));
            assert_eq!(expand_user_path(PathBuf::from("~/")), home);
        }
        assert_eq!(expand_user_path(PathBuf::from("./~/file.txt")), PathBuf::from("./~/file.txt"));
    }

    #[test]
    fn path_completion_hides_dotfiles_until_dot_is_typed() {
        let root = std::env::temp_dir().join(format!("thematrix-tui-hidden-completion-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("visible.txt"), b"test").unwrap();
        std::fs::write(root.join(".hidden"), b"test").unwrap();
        let all = complete_filesystem_path(&format!("{}/", root.display()));
        assert!(all.iter().any(|candidate| candidate.ends_with("visible.txt")));
        assert!(!all.iter().any(|candidate| candidate.ends_with(".hidden")));
        let root_display = root.display().to_string();
        let hidden = complete_filesystem_path(&format!("/{}/.h", root_display.trim_start_matches('/')));
        assert!(hidden.iter().any(|candidate| candidate.ends_with(".hidden")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn path_completion_cycles_forward_and_backward() {
        assert_eq!(next_completion_index(None, 2, false), 0);
        assert_eq!(next_completion_index(None, 2, true), 1);
        assert_eq!(next_completion_index(Some(0), 2, false), 1);
        assert_eq!(next_completion_index(Some(1), 2, false), 0);
        assert_eq!(next_completion_index(Some(0), 2, true), 1);
        assert_eq!(next_completion_index(Some(1), 2, true), 0);
    }

    #[test]
    fn relay_routing_is_separate_from_server_mode() {
        for (screen, tab) in [(Screen::Login, Tab::Chat), (Screen::RoomPicker, Tab::Chat), (Screen::Chat, Tab::Network)] {
            let app = TuiApp { screen, tab, ..TuiApp::default() };
            assert!(app.menu_items().iter().any(|entry| matches!(entry.action, Action::ToggleRelayOnly)));
        }
    }

    #[test]
    fn transfer_update_stream_reports_lag_and_keeps_newest_updates() {
        let (sender, receiver) = broadcast::channel(1);
        let progress = |transfer_id: &str, phase| TransferProgress {
            transfer_id: transfer_id.to_owned(),
            origin_room_id: None,
            filename: format!("{transfer_id}.bin"),
            direction: TransferDirection::Incoming,
            phase,
            completed_bytes: 0,
            total_bytes: 1,
            provider_count: None,
            sha256: None,
        };
        sender.send(progress("first", crate::transfer::TransferPhase::Preparing)).unwrap();
        sender.send(progress("second", crate::transfer::TransferPhase::Transferring)).unwrap();

        let mut receiver = Some(receiver);
        let (updates, lagged) = drain_transfer_updates(&mut receiver);

        assert!(lagged);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].transfer_id, "second");
    }

    #[test]
    fn chat_layout_keeps_actions_and_messages_visible_as_terminal_resizes() {
        use ratatui::backend::TestBackend;

        let mut app = TuiApp { screen: Screen::Chat, ..TuiApp::default() };
        for width in [56, 80, 132] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let buffer = terminal.backend().buffer();
            let screen = buffer.content.chunks(usize::from(width))
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>().join("\n");
            assert!(screen.contains("Actions"), "{width} columns");
            assert!(screen.contains("No recent messages"), "{width} columns");
            assert_eq!(screen.contains("Members ·"), width == 132);
        }
    }

    #[tokio::test]
    async fn long_swarm_inventory_can_be_scrolled_and_a_deep_seed_selected() {
        use ratatui::{buffer::Buffer, widgets::StatefulWidget};

        let mut app = TuiApp {
            screen: Screen::Chat,
            tab: Tab::Swarm,
            ..TuiApp::default()
        };
        app.seed_inventory = (0..160)
            .map(|index| RoomSeededFile {
                offer: FileOffer {
                    protocol_version: 3,
                    transfer_id: format!("seed-{index:03}"),
                    origin_room_id: Some("!seed-room:example.org".to_owned()),
                    filename: format!("seed-{index:03}.bin"),
                    total_bytes: 1,
                    encrypted_bytes: 17,
                    total_chunks: 1,
                    sha256: format!("{index:064x}"),
                    key_b64: String::new(),
                    nonce_b64: String::new(),
                    capability_b64: String::new(),
                },
                provider_peer_ids: vec!["room-peer".to_owned()],
            })
            .collect();

        let target_index = 123;
        let target_transfer_id = app.seed_inventory[target_index].offer.transfer_id.clone();
        let menu_seed_start = 4;
        let target_menu_index = menu_seed_start + target_index;
        for _ in 0..target_menu_index {
            app.move_menu(1);
        }
        assert_eq!(app.menu_index, target_menu_index);

        // Render into a short terminal viewport. Ratatui must advance the
        // ListState offset to keep a deep selection visible; the TUI stores
        // that offset and restores it on the next frame.
        let items = app.menu_items();
        let rows = items.iter()
            .map(|item| ListItem::new(item.label.clone()))
            .collect::<Vec<_>>();
        let area = Rect::new(0, 0, 36, 8);
        let mut state = ListState::default()
            .with_selected(Some(app.menu_index))
            .with_offset(app.menu_scroll_offset);
        let mut buffer = Buffer::empty(area);
        StatefulWidget::render(
            List::new(rows.clone()).block(Block::default().borders(Borders::ALL)),
            area,
            &mut buffer,
            &mut state,
        );
        app.menu_scroll_offset = state.offset();
        assert!(app.menu_scroll_offset > 0);

        let mut restored_state = ListState::default()
            .with_selected(Some(app.menu_index))
            .with_offset(app.menu_scroll_offset);
        let mut restored_buffer = Buffer::empty(area);
        StatefulWidget::render(
            List::new(rows).block(Block::default().borders(Borders::ALL)),
            area,
            &mut restored_buffer,
            &mut restored_state,
        );
        assert_eq!(restored_state.offset(), app.menu_scroll_offset);

        for _ in 0..12 {
            app.move_menu(-1);
        }
        for _ in 0..12 {
            app.move_menu(1);
        }
        assert_eq!(app.menu_index, target_menu_index);

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .expect("enter the highlighted swarm seed");
        assert_eq!(app.selected_seed, target_transfer_id);
        assert_eq!(app.selected_transfer, target_transfer_id);
        app.tab = Tab::Transfers;
        let (selected_offer, providers) = app.selected_offer()
            .expect("live swarm offer remains selectable from the Transfers actions");
        assert_eq!(selected_offer.transfer_id, target_transfer_id);
        assert_eq!(providers, vec!["room-peer".to_owned()]);
        assert!(!app.room_offers.iter().any(|entry| entry.offer.transfer_id == target_transfer_id));
        let transfer_menu = app.menu_items();
        assert!(transfer_menu.iter().any(|item| {
            item.label.contains("Live room seed: seed-123.bin")
                && matches!(&item.action, Action::SelectSeed(id) if id == &target_transfer_id)
        }));
    }

    #[test]
    fn transfer_ids_are_shortened_only_for_display() {
        assert_eq!(short_id("1234567890"), "12345678");
    }
}

#[cfg(test)]
mod cross_client_network_tests {
    use super::*;
    #[test]
    fn observed_and_blocked_peers_do_not_require_room_announcements() {
        let connected = HashSet::from(["c".to_owned(), "a".to_owned(), "b".to_owned()]);
        let blocked = HashSet::from(["d".to_owned(), "c".to_owned()]);
        let announced = vec![("user".to_owned(), "b".to_owned())];
        assert_eq!(additional_network_peers(&connected, &blocked, &announced), vec!["a", "c", "d"]);
    }
}
