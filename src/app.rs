use std::{path::Path, path::PathBuf};

use iced::{
    Element, Length, Subscription, Task,
    widget::{
        Column, button, checkbox, column, container, opaque, row, scrollable, stack, text,
        text_input,
    },
};
use tokio::sync::broadcast;

use crate::{
    dht::DhtHandle,
    matrix::{
        MatrixController, RoomMemberInfo, RoomSnapshot, RoomTimelineContent, RoomTimelineEntry,
        RoomUpdate,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modal {
    None,
    ConfirmInvite,
    ConfirmShare,
}

#[derive(Debug, Clone)]
pub enum Message {
    HomeserverChanged(String),
    UsernameChanged(String),
    PasswordChanged(String),
    RoomIdChanged(String),
    UserIdChanged(String),
    FilePathChanged(String),
    BootstrapChanged(String),
    ListenPortChanged(String),
    AdvertisedAddressChanged(String),
    ChatDraftChanged(String),
    Connect,
    Connected(Result<MatrixController, String>),
    CreateRoom,
    RoomCreated(Result<String, String>),
    JoinRoom,
    RoomJoined(Result<(), String>),
    RoomSnapshotLoaded(Result<RoomSnapshot, String>),
    PollRoomUpdates,
    SendChat,
    ChatSent(Result<(), String>),
    AutoDownloadChanged(bool),
    AutoDownloadSaved(Result<bool, String>),
    AuthorizeOnly,
    Authorized(Result<String, String>),
    InviteClicked,
    ConfirmInvite,
    InviteFinished(Result<String, String>),
    PickFile,
    ShareClicked,
    ConfirmShare,
    ShareFinished(Result<String, String>),
    StartDht,
    DhtStarted(Result<DhtHandle, String>),
    FindProviders,
    OperationFinished(Result<String, String>),
    CloseModal,
}

pub struct App {
    homeserver: String,
    username: String,
    password: String,
    room_id: String,
    user_id: String,
    file_path: String,
    bootstrap_addresses: String,
    listen_port: String,
    advertised_address: String,
    chat_draft: String,
    room_members: Vec<RoomMemberInfo>,
    room_timeline: Vec<RoomTimelineEntry>,
    room_events: Option<broadcast::Receiver<RoomUpdate>>,
    matrix: Option<MatrixController>,
    dht: Option<DhtHandle>,
    auto_download: bool,
    modal: Modal,
    status: String,
    busy: bool,
}

impl Default for App {
    fn default() -> Self {
        Self {
            homeserver: "https://matrix.org".to_owned(),
            username: String::new(),
            password: String::new(),
            room_id: String::new(),
            user_id: String::new(),
            file_path: String::new(),
            bootstrap_addresses: String::new(),
            listen_port: "4001".to_owned(),
            advertised_address: String::new(),
            chat_draft: String::new(),
            room_members: Vec::new(),
            room_timeline: Vec::new(),
            room_events: None,
            matrix: None,
            dht: None,
            auto_download: false,
            modal: Modal::None,
            status: "Not connected. Sign in to a Matrix account to begin.".to_owned(),
            busy: false,
        }
    }
}

pub fn subscription(state: &App) -> Subscription<Message> {
    if state.matrix.is_some() {
        // The server connection itself is Matrix sync; this small UI timer only
        // drains the local event channel so Iced can repaint on received updates.
        iced::time::every(std::time::Duration::from_millis(200))
            .map(|_| Message::PollRoomUpdates)
    } else {
        Subscription::none()
    }
}

pub fn update(state: &mut App, message: Message) -> Task<Message> {
    match message {
        Message::HomeserverChanged(value) => state.homeserver = value,
        Message::UsernameChanged(value) => state.username = value,
        Message::PasswordChanged(value) => state.password = value,
        Message::RoomIdChanged(value) => state.room_id = value,
        Message::UserIdChanged(value) => state.user_id = value,
        Message::FilePathChanged(value) => state.file_path = value,
        Message::BootstrapChanged(value) => state.bootstrap_addresses = value,
        Message::ListenPortChanged(value) => state.listen_port = value,
        Message::AdvertisedAddressChanged(value) => state.advertised_address = value,
        Message::ChatDraftChanged(value) => state.chat_draft = value,
        Message::Connect => {
            state.busy = true;
            state.status = "Connecting to Matrix…".to_owned();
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
                    state.status = format!(
                        "Connected as {}. Create or join an encrypted room.",
                        controller.user_id()
                    );
                    state.auto_download = controller.auto_download_enabled();
                    state.room_events = Some(controller.subscribe_room_updates());
                    state.matrix = Some(controller);
                }
                Err(error) => state.status = format!("Matrix connection failed: {error}"),
            }
        }
        Message::CreateRoom => {
            let Some(controller) = state.matrix.clone() else {
                state.status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            state.room_members.clear();
            state.room_timeline.clear();
            state.busy = true;
            state.status = "Creating encrypted room…".to_owned();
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
            match result {
                Ok(room_id) => {
                    state.room_id = room_id;
                    state.status = "Private encrypted Matrix room created and selected.".to_owned();
                    return load_room_snapshot(state);
                }
                Err(error) => state.status = format!("Room creation failed: {error}"),
            }
        }
        Message::JoinRoom => {
            let Some(controller) = state.matrix.clone() else {
                state.status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            let room_id = state.room_id.clone();
            state.room_members.clear();
            state.room_timeline.clear();
            state.busy = true;
            state.status = "Joining room and enabling end-to-end encryption…".to_owned();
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
            match result {
                Ok(()) => {
                    state.status = "Joined the selected room. Matrix E2EE is enabled.".to_owned();
                    return load_room_snapshot(state);
                }
                Err(error) => state.status = format!("Could not join encrypted room: {error}"),
            }
        }
        Message::RoomSnapshotLoaded(result) => match result {
            Ok(snapshot) => {
                state.room_members = snapshot.members;
                let pending_updates = std::mem::take(&mut state.room_timeline);
                state.room_timeline = snapshot.timeline;
                for entry in pending_updates {
                    append_timeline_entry(&mut state.room_timeline, entry);
                }
            }
            Err(error) => state.status = format!("Could not load room window: {error}"),
        },
        Message::PollRoomUpdates => {
            let mut updates = Vec::new();
            if let Some(receiver) = state.room_events.as_mut() {
                loop {
                    match receiver.try_recv() {
                        Ok(update) => updates.push(update),
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(broadcast::error::TryRecvError::Empty)
                        | Err(broadcast::error::TryRecvError::Closed) => break,
                    }
                }
            }

            for update in updates {
                match update {
                    RoomUpdate::Timeline(entry) => {
                        append_timeline_entry(&mut state.room_timeline, entry)
                    }
                    RoomUpdate::Members(members) => state.room_members = members,
                }
            }
        }
        Message::SendChat => {
            let body = state.chat_draft.trim().to_owned();
            if body.is_empty() {
                return Task::none();
            }
            let Some(controller) = state.matrix.clone() else {
                state.status = "Connect to Matrix and join a room before chatting.".to_owned();
                return Task::none();
            };
            state.chat_draft.clear();
            state.status = "Sending encrypted Matrix room message…".to_owned();
            return Task::perform(
                async move {
                    controller
                        .send_chat_message(&body)
                        .await
                        .map_err(|error| format!("{error:#}"))
                },
                Message::ChatSent,
            );
        }
        Message::ChatSent(result) => {
            state.status = result
                .map(|_| "Message sent to the encrypted Matrix room.".to_owned())
                .unwrap_or_else(|error| format!("Message could not be sent: {error}"));
        }
        Message::AutoDownloadChanged(enabled) => {
            let Some(controller) = state.matrix.clone() else {
                state.status = "Connect to Matrix before changing download preferences.".to_owned();
                return Task::none();
            };
            state.auto_download = enabled;
            state.status = if enabled {
                "Automatic downloads enabled for approved room members.".to_owned()
            } else {
                "Automatic downloads disabled. Incoming file packets will be ignored.".to_owned()
            };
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
                state.status = format!("Could not save automatic-download preference: {error}");
            }
        },
        Message::AuthorizeOnly => {
            let Some(controller) = state.matrix.clone() else {
                state.status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            let user_id = state.user_id.clone();
            state.busy = true;
            return Task::perform(
                async move {
                    controller
                        .authorize_user(&user_id)
                        .await
                        .map(|_| format!("Authorized {user_id} on this device."))
                        .map_err(|e| format!("{e:#}"))
                },
                Message::Authorized,
            );
        }
        Message::Authorized(result) => {
            state.busy = false;
            let succeeded = result.is_ok();
            state.status = result.unwrap_or_else(|error| format!("Authorization failed: {error}"));
            if succeeded {
                return load_room_snapshot(state);
            }
        }
        Message::InviteClicked => state.modal = Modal::ConfirmInvite,
        Message::ConfirmInvite => {
            state.modal = Modal::None;
            let Some(controller) = state.matrix.clone() else {
                state.status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            let user_id = state.user_id.clone();
            state.busy = true;
            state.status = format!("Inviting {user_id}…");
            return Task::perform(
                async move {
                    controller
                        .authorize_and_invite(&user_id)
                        .await
                        .map(|_| {
                            format!(
                                "Authorized and invited {user_id}. They must accept the Matrix invitation to join."
                            )
                        })
                        .map_err(|e| format!("{e:#}"))
                },
                Message::InviteFinished,
            );
        }
        Message::InviteFinished(result) => {
            state.busy = false;
            let succeeded = result.is_ok();
            state.status = result.unwrap_or_else(|error| format!("Invite failed: {error}"));
            if succeeded {
                return load_room_snapshot(state);
            }
        }
        Message::PickFile => {
            if let Some(file) = rfd::FileDialog::new().pick_file() {
                state.file_path = file.display().to_string();
            }
        }
        Message::ShareClicked => state.modal = Modal::ConfirmShare,
        Message::ConfirmShare => {
            state.modal = Modal::None;
            let Some(controller) = state.matrix.clone() else {
                state.status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            let file_path = state.file_path.clone();
            let dht = state.dht.clone();
            state.busy = true;
            state.status = "Encrypting file chunks and sending them to the Matrix room…".to_owned();
            return Task::perform(
                async move {
                    let digest = controller
                        .share_file(Path::new(&file_path))
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                    if let Some(dht) = dht {
                        dht.advertise_file(&digest)
                            .await
                            .map_err(|e| format!("DHT announcement failed: {e:#}"))?;
                    }
                    Ok::<String, String>(format!("File sent. SHA-256: {digest}"))
                },
                Message::ShareFinished,
            );
        }
        Message::ShareFinished(result) => {
            state.busy = false;
            state.status = result.unwrap_or_else(|error| format!("File transfer failed: {error}"));
        }
        Message::StartDht => {
            let Some(controller) = state.matrix.clone() else {
                state.status = "Connect to Matrix and select an encrypted room first.".to_owned();
                return Task::none();
            };
            let port = match state.listen_port.parse::<u16>() {
                Ok(port) if port > 0 => port,
                _ => {
                    state.status = "DHT listen port must be a number from 1 to 65535.".to_owned();
                    return Task::none();
                }
            };
            let bootstraps = state.bootstrap_addresses.clone();
            let advertised = state.advertised_address.clone();
            state.busy = true;
            state.status = "Starting libp2p Kademlia discovery; fallback timer is five minutes…".to_owned();
            return Task::perform(
                async move {
                    controller
                        .start_dht(&bootstraps, port, Some(&advertised))
                        .await
                        .map_err(|e| format!("{e:#}"))
                },
                Message::DhtStarted,
            );
        }
        Message::DhtStarted(result) => {
            state.busy = false;
            match result {
                Ok(handle) => {
                    state.dht = Some(handle);
                    state.status = "Kademlia node started. Provider announcements will use file SHA-256 keys.".to_owned();
                }
                Err(error) => state.status = format!("DHT startup failed: {error}"),
            }
        }
        Message::FindProviders => {
            let Some(dht) = state.dht.clone() else {
                state.status = "Start DHT discovery first.".to_owned();
                return Task::none();
            };
            let file_path = state.file_path.clone();
            let controller = state.matrix.clone();
            state.busy = true;
            return Task::perform(
                async move {
                    let _controller = controller
                        .ok_or_else(|| "Connect to Matrix first".to_owned())?;
                    let bytes = tokio::fs::read(&file_path)
                        .await
                        .map_err(|e| format!("Could not read file for SHA-256: {e}"))?;
                    use sha2::{Digest, Sha256};
                    let hash = hex::encode(Sha256::digest(bytes));
                    dht.find_file_providers(&hash)
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                    Ok::<String, String>(format!(
                        "Started DHT provider lookup for {hash}. Results are written to the application log; the DHT locates providers but the file payload still travels through Matrix."
                    ))
                },
                Message::OperationFinished,
            );
        }
        Message::OperationFinished(result) => {
            state.busy = false;
            state.status = result.unwrap_or_else(|error| format!("Operation failed: {error}"));
        }
        Message::CloseModal => state.modal = Modal::None,
    }
    Task::none()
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

fn append_timeline_entry(timeline: &mut Vec<RoomTimelineEntry>, entry: RoomTimelineEntry) {
    if timeline.iter().any(|existing| existing.event_id == entry.event_id) {
        return;
    }
    timeline.push(entry);
    const MAX_VISIBLE_EVENTS: usize = 500;
    if timeline.len() > MAX_VISIBLE_EVENTS {
        let excess = timeline.len() - MAX_VISIBLE_EVENTS;
        timeline.drain(0..excess);
    }
}

pub fn view(state: &App) -> Element<'_, Message> {
    let members: Column<'_, Message> = state
        .room_members
        .iter()
        .fold(column![text(format!("People · {}", state.room_members.len())).size(16)], |list, member| {
            let trust = if member.trusted { "trusted" } else { "not trusted" };
            list.push(text(format!(
                "{}\n{}\n{} · {}",
                member.display_name, member.user_id, member.membership, trust
            )).size(12))
        });

    let timeline: Column<'_, Message> = state
        .room_timeline
        .iter()
        .fold(column![text("Conversation and shared files").size(16)], |list, entry| {
            match &entry.content {
                RoomTimelineContent::Chat { body } => list.push(
                    text(format!("{}\n{}", entry.sender, body)).size(14),
                ),
                RoomTimelineContent::FileShared { filename, total_bytes } => list.push(
                    text(format!(
                        "📎 {} shared {}\n{} bytes · encrypted Matrix room file",
                        entry.sender, filename, total_bytes
                    )).size(14),
                ),
            }
        });

    let room_window: Element<'_, Message> = column![
        row![
            container(scrollable(members).height(Length::Fixed(260.0)))
                .width(Length::FillPortion(1))
                .padding(10),
            container(column![
                scrollable(timeline).height(Length::Fixed(260.0)),
                row![
                    text_input("Write a message to this room…", &state.chat_draft)
                        .on_input(Message::ChatDraftChanged)
                        .on_submit(Message::SendChat),
                    button("Send").on_press_maybe(
                        (!state.chat_draft.trim().is_empty())
                            .then_some(Message::SendChat)
                    ),
                ].spacing(8),
            ])
                .width(Length::FillPortion(3))
                .padding(10),
        ]
        .spacing(12),
        checkbox(state.auto_download)
            .label("Auto-download files shared in this room")
            .on_toggle_maybe(
                state.matrix.is_some().then_some(Message::AutoDownloadChanged as fn(bool) -> Message),
            ),
        text("Only senders who are members of this room and approved by this client are processed. Newly joined members are added to the local sender allow-list automatically; invitees are not trusted until they join.").size(12),
    ]
    .spacing(10)
    .padding(12)
    .into();

    let content: Column<'_, Message> = column![
        text("TheMatrix").size(34),
        text("Encrypted file distribution over Matrix + libp2p Kademlia").size(15),
        text("1 · Matrix account").size(22),
        text_input("Homeserver URL", &state.homeserver).on_input(Message::HomeserverChanged),
        text_input("Matrix username or user ID", &state.username).on_input(Message::UsernameChanged),
        text_input("Matrix password (only used for first login)", &state.password)
            .on_input(Message::PasswordChanged)
            .secure(true),
        button(if state.busy { "Working…" } else { "Connect to Matrix" })
            .on_press_maybe((!state.busy).then_some(Message::Connect)),
        text("2 · Encrypted room and membership").size(22),
        row![
            button("Create encrypted room").on_press_maybe((!state.busy).then_some(Message::CreateRoom)),
            text_input("Existing room ID (!…:server)", &state.room_id).on_input(Message::RoomIdChanged),
            button("Join / enable E2EE").on_press_maybe((!state.busy).then_some(Message::JoinRoom)),
        ]
        .spacing(8),
        text_input("Matrix user ID to invite", &state.user_id).on_input(Message::UserIdChanged),
        row![
            button("Trust user on this device").on_press_maybe((!state.busy).then_some(Message::AuthorizeOnly)),
            button("Authorize + invite").on_press_maybe((!state.busy).then_some(Message::InviteClicked)),
        ]
        .spacing(8),
        text("3 · Live Matrix room").size(22),
        room_window,
        text("4 · Share files").size(22),
        row![
            text_input("File path", &state.file_path).on_input(Message::FilePathChanged),
            button("Browse…").on_press(Message::PickFile),
        ]
        .spacing(8),
        button("Share file (confirm)")
            .on_press_maybe((!state.busy && !state.file_path.is_empty()).then_some(Message::ShareClicked)),
        text("5 · DHT discovery and fallback").size(22),
        text_input("Bootstrap multiaddresses (one per line; /p2p/<peer-id> required)", &state.bootstrap_addresses)
            .on_input(Message::BootstrapChanged),
        row![
            text_input("TCP listen port", &state.listen_port).on_input(Message::ListenPortChanged),
            text_input("Public address / DNS (e.g. /ip4/203.0.113.8/tcp/4001)", &state.advertised_address)
                .on_input(Message::AdvertisedAddressChanged),
        ]
        .spacing(8),
        row![
            button("Start Kademlia node").on_press_maybe((!state.busy && state.matrix.is_some()).then_some(Message::StartDht)),
            button("Find providers for selected file").on_press_maybe((!state.busy && state.dht.is_some() && !state.file_path.is_empty()).then_some(Message::FindProviders)),
        ]
        .spacing(8),
        text("Fallback after 5 minutes: switch to Kademlia server mode and publish the configured public multiaddress into the encrypted Matrix room. A port-forward and reachable bootstrap address are required for other peers to dial it.").size(13),
        text("Status").size(18),
        text(&state.status).size(14),
    ]
    .spacing(12)
    .padding(24)
    .width(Length::Fill);

    let base: Element<'_, Message> = scrollable(content).into();
    let dialog: Option<Element<'_, Message>> = match state.modal {
        Modal::ConfirmInvite => Some(column![
            text("Confirm Matrix invitation").size(21),
            text(format!(
                "Authorize {} on this device and invite that account to the selected room?",
                state.user_id
            )),
            row![
                button("Confirm invite").on_press(Message::ConfirmInvite),
                button("Cancel").on_press(Message::CloseModal),
            ]
            .spacing(10),
        ]
        .spacing(10)
        .into()),
        Modal::ConfirmShare => {
            let dialog = column![
                text("Confirm file transfer").size(21),
                text(format!(
                    "Send {} to every joined member of the encrypted Matrix room?",
                    state.file_path
                )),
                text("The app checks the room allow-list before sending. Every eligible device in the encrypted room can receive the transfer key."),
                row![
                    button("Encrypt and share").on_press(Message::ConfirmShare),
                    button("Cancel").on_press(Message::CloseModal),
                ]
                .spacing(10),
            ]
            .spacing(10);
            Some(dialog.into())
        }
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

fn app_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("thematrix")
}
