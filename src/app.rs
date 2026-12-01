use std::{path::Path, path::PathBuf};

use iced::{Element, Length, Task, widget::{Column, Opaque, button, column, container, row, scrollable, stack, text, text_input}};

use crate::{dht::DhtHandle, matrix::MatrixController};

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
    Connect,
    Connected(Result<MatrixController, String>),
    CreateRoom,
    RoomCreated(Result<String, String>),
    JoinRoom,
    RoomJoined(Result<(), String>),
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
    matrix: Option<MatrixController>,
    dht: Option<DhtHandle>,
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
            matrix: None,
            dht: None,
            modal: Modal::None,
            status: "Not connected. Sign in to a Matrix account to begin.".to_owned(),
            busy: false,
        }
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
                    state.status = format!("Connected as {}. Create or join an encrypted room.", controller.user_id());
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
            state.busy = true;
            state.status = "Creating encrypted room…".to_owned();
            return Task::perform(
                async move { controller.create_encrypted_room().await.map_err(|e| format!("{e:#}")) },
                Message::RoomCreated,
            );
        }
        Message::RoomCreated(result) => {
            state.busy = false;
            match result {
                Ok(room_id) => {
                    state.room_id = room_id;
                    state.status = "Private encrypted Matrix room created and selected.".to_owned();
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
            state.busy = true;
            state.status = "Joining room and enabling end-to-end encryption…".to_owned();
            return Task::perform(
                async move { controller.join_encrypted_room(&room_id).await.map_err(|e| format!("{e:#}")) },
                Message::RoomJoined,
            );
        }
        Message::RoomJoined(result) => {
            state.busy = false;
            state.status = match result {
                Ok(()) => "Joined the selected room. Matrix E2EE is enabled.".to_owned(),
                Err(error) => format!("Could not join encrypted room: {error}"),
            };
        }
        Message::AuthorizeOnly => {
            let Some(controller) = state.matrix.clone() else {
                state.status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            let user_id = state.user_id.clone();
            state.busy = true;
            return Task::perform(
                async move {
                    controller.authorize_user(&user_id).await
                        .map(|_| format!("Authorized {user_id} on this device."))
                        .map_err(|e| format!("{e:#}"))
                },
                Message::Authorized,
            );
        }
        Message::Authorized(result) => {
            state.busy = false;
            state.status = result.unwrap_or_else(|error| format!("Authorization failed: {error}"));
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
                    controller.authorize_and_invite(&user_id).await
                        .map(|_| format!("Authorized and invited {user_id}. The recipient must accept the Matrix invite and trust this sender in their client."))
                        .map_err(|e| format!("{e:#}"))
                },
                Message::InviteFinished,
            );
        }
        Message::InviteFinished(result) => {
            state.busy = false;
            state.status = result.unwrap_or_else(|error| format!("Invite failed: {error}"));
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
                    let digest = controller.share_file(Path::new(&file_path)).await
                        .map_err(|e| format!("{e:#}"))?;
                    if let Some(dht) = dht {
                        dht.advertise_file(&digest).await.map_err(|e| format!("DHT announcement failed: {e:#}"))?;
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
                    controller.start_dht(&bootstraps, port, Some(&advertised)).await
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
                    let _controller = controller.ok_or_else(|| "Connect to Matrix first".to_owned())?;
                    let bytes = tokio::fs::read(&file_path).await
                        .map_err(|e| format!("Could not read file for SHA-256: {e}"))?;
                    use sha2::{Digest, Sha256};
                    let hash = hex::encode(Sha256::digest(bytes));
                    dht.find_file_providers(&hash).await.map_err(|e| format!("{e:#}"))?;
                    Ok::<String, String>(format!("Started DHT provider lookup for {hash}. Results are written to the application log; the DHT locates providers but the file payload still travels through Matrix."))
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

pub fn view(state: &App) -> Element<'_, Message> {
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
        text("2 · Encrypted room and authorization").size(22),
        row![
            button("Create encrypted room").on_press_maybe((!state.busy).then_some(Message::CreateRoom)),
            text_input("Existing room ID (!…:server)", &state.room_id).on_input(Message::RoomIdChanged),
            button("Join / enable E2EE").on_press_maybe((!state.busy).then_some(Message::JoinRoom)),
        ].spacing(8),
        text_input("Matrix user ID to trust or invite", &state.user_id).on_input(Message::UserIdChanged),
        row![
            button("Trust user on this device").on_press_maybe((!state.busy).then_some(Message::AuthorizeOnly)),
            button("Authorize + invite").on_press_maybe((!state.busy).then_some(Message::InviteClicked)),
        ].spacing(8),
        text("Only users explicitly trusted in this app are accepted as file-packet senders. Before sharing, every joined room member must be in this device's allow-list.").size(13),
        text("3 · Share files").size(22),
        row![
            text_input("File path", &state.file_path).on_input(Message::FilePathChanged),
            button("Browse…").on_press(Message::PickFile),
        ].spacing(8),
        row![
            button("Share file (confirm)").on_press_maybe((!state.busy && !state.file_path.is_empty()).then_some(Message::ShareClicked)),
        ],
        text("4 · DHT discovery and fallback").size(22),
        text_input("Bootstrap multiaddresses (one per line; /p2p/<peer-id> required)", &state.bootstrap_addresses)
            .on_input(Message::BootstrapChanged),
        row![
            text_input("TCP listen port", &state.listen_port).on_input(Message::ListenPortChanged),
            text_input("Public address / DNS (e.g. /ip4/203.0.113.8/tcp/4001)", &state.advertised_address)
                .on_input(Message::AdvertisedAddressChanged),
        ].spacing(8),
        row![
            button("Start Kademlia node").on_press_maybe((!state.busy && state.matrix.is_some()).then_some(Message::StartDht)),
            button("Find providers for selected file").on_press_maybe((!state.busy && state.dht.is_some() && !state.file_path.is_empty()).then_some(Message::FindProviders)),
        ].spacing(8),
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
            text(format!("Authorize {} on this device and invite that account to the selected room?", state.user_id)),
            row![
                button("Confirm invite").on_press(Message::ConfirmInvite),
                button("Cancel").on_press(Message::CloseModal),
            ].spacing(10),
        ].spacing(10).into()),
        Modal::ConfirmShare => {
            let content = column![
                text("Confirm file transfer").size(21),
                text(format!("Send {} to every joined member of the encrypted Matrix room?", state.file_path)),
                text("The app checks the room allow-list before sending. Every eligible device in the encrypted room can receive the transfer key."),
                row![
                    button("Encrypt and share").on_press(Message::ConfirmShare),
                    button("Cancel").on_press(Message::CloseModal),
                ].spacing(10),
            ].spacing(10);
            Some(content.into())
        },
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
        stack![base, Opaque::new(overlay).capture_scroll(true)].into()
    } else {
        base
    }
}

fn app_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("thematrix")
}
