use std::{collections::BTreeMap, path::Path, path::PathBuf};

use iced::{
    Element, Length, Subscription, Task, window,
    widget::{
        button, checkbox, column, container, opaque, row, scrollable, space, stack, text,
        text_input,
    },
};
use tokio::sync::{broadcast, watch};

use crate::{
    dht::DhtHandle,
    matrix::{
        InviteStatus, MatrixController, RoomMemberInfo, RoomSnapshot, RoomTimelineContent,
        RoomTimelineEntry, RoomUpdate,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modal {
    None,
    ConfirmInvite,
    ConfirmShare,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    Login,
    RoomPicker,
    Chat,
    Alert,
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
    CloseAlert,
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
    chat_draft: String,
    room_members: Vec<RoomMemberInfo>,
    room_timeline: Vec<RoomTimelineEntry>,
    room_events: Option<broadcast::Receiver<RoomUpdate>>,
    matrix: Option<MatrixController>,
    dht: Option<DhtHandle>,
    dht_errors: Option<watch::Receiver<Option<String>>>,
    bootstrap_address_updates: Option<watch::Receiver<Option<String>>>,
    dht_download_updates: Option<broadcast::Receiver<String>>,
    dht_error_reported: bool,
    auto_download: bool,
    modal: Modal,
    _status: String,
    busy: bool,
    windows: BTreeMap<window::Id, WindowKind>,
    login_window: Option<window::Id>,
    room_picker_window: Option<window::Id>,
    chat_window: Option<window::Id>,
    alert_window: Option<window::Id>,
    alert_text: Option<String>,
    dht_starting: bool,
    room_transition_pending: bool,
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
            chat_draft: String::new(),
            room_members: Vec::new(),
            room_timeline: Vec::new(),
            room_events: None,
            matrix: None,
            dht: None,
            dht_errors: None,
            bootstrap_address_updates: None,
            dht_download_updates: None,
            dht_error_reported: false,
            auto_download: false,
            modal: Modal::None,
            _status: "Not connected. Sign in to a Matrix account to begin.".to_owned(),
            busy: false,
            windows: BTreeMap::new(),
            login_window: None,
            room_picker_window: None,
            chat_window: None,
            alert_window: None,
            alert_text: None,
            dht_starting: false,
            room_transition_pending: false,
            shutting_down: false,
        }
    }
}

pub fn subscription(state: &App) -> Subscription<Message> {
    let mut subscriptions = vec![window::close_events().map(Message::WindowClosed)];
    if state.matrix.is_some() {
        // Drain the Matrix update channel so the active chat window repaints.
        subscriptions.push(
            iced::time::every(std::time::Duration::from_millis(200))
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
}

pub fn title(state: &App, id: window::Id) -> String {
    match state.windows.get(&id) {
        Some(WindowKind::Login) => "TheMatrix — Sign in".to_owned(),
        Some(WindowKind::RoomPicker) => "TheMatrix — Create or join a room".to_owned(),
        Some(WindowKind::Chat) => "TheMatrix — Encrypted room".to_owned(),
        Some(WindowKind::Alert) => "TheMatrix — Alert".to_owned(),
        None => "TheMatrix".to_owned(),
    }
}

pub fn theme(_state: &App, _id: window::Id) -> iced::Theme {
    iced::Theme::Dark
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
                state._status = "Automatically accepted a Matrix room invitation.".to_owned();
                return Task::batch(vec![close_task, load_room_snapshot(state)]);
            }
            close_task
        }
        Message::WindowClosed(id) => {
            state.windows.remove(&id);
            if state.login_window == Some(id) { state.login_window = None; }
            if state.room_picker_window == Some(id) { state.room_picker_window = None; }
            if state.chat_window == Some(id) { state.chat_window = None; }
            if state.alert_window == Some(id) {
                state.alert_window = None;
                state.alert_text = None;
            }
            if state.windows.is_empty() {
                begin_shutdown(state)
            } else {
                Task::none()
            }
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
        Message::HomeserverChanged(value) => state.homeserver = value,
        Message::UsernameChanged(value) => state.username = value,
        Message::PasswordChanged(value) => state.password = value,
        Message::RoomIdChanged(value) => state.room_id = value,
        Message::RoomIdCopyFieldChanged(value) => state.room_id_copy_field = value,
        Message::UserIdChanged(value) => state.user_id = value,
        Message::FilePathChanged(value) => state.file_path = value,
        Message::BootstrapAddressCopyFieldChanged(value) => state.bootstrap_address_copy_field = value,
        Message::ChatDraftChanged(value) => state.chat_draft = value,
        Message::Connect => {
            state.busy = true;
            state._status = "Connecting to Matrix…".to_owned();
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
                    state._status = format!(
                        "Connected as {}. Create or join an encrypted room.",
                        controller.user_id()
                    );
                    state.auto_download = controller.auto_download_enabled();
                    state.room_events = Some(controller.subscribe_room_updates());
                    state.matrix = Some(controller);
                    return open_window(WindowKind::RoomPicker, state.login_window);
                }
                Err(error) => return show_alert(state, "Matrix login failed", &error),
            }
        }
        Message::CreateRoom => {
            let Some(controller) = state.matrix.clone() else {
                state._status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            state.room_members.clear();
            state.room_timeline.clear();
            state.busy = true;
            state.room_transition_pending = true;
            state._status = "Creating encrypted room…".to_owned();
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
                return shutdown_task(state.matrix.clone(), state.dht.clone());
            }
            match result {
                Ok(room_id) => {
                    state.room_id = room_id;
                    state._status = "Private encrypted Matrix room created and selected.".to_owned();
                    return load_room_snapshot(state);
                }
                Err(error) => return show_alert(state, "Room creation failed", &error),
            }
        }
        Message::JoinRoom => {
            let Some(controller) = state.matrix.clone() else {
                state._status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            let room_id = state.room_id.clone();
            state.room_members.clear();
            state.room_timeline.clear();
            state.busy = true;
            state.room_transition_pending = true;
            state._status = "Joining room and enabling end-to-end encryption…".to_owned();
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
                return shutdown_task(state.matrix.clone(), state.dht.clone());
            }
            match result {
                Ok(()) => {
                    state._status = "Joined the selected room. Matrix E2EE is enabled.".to_owned();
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

                let mut tasks = Vec::new();
                if state.chat_window.is_none() {
                    tasks.push(open_window(
                        WindowKind::Chat,
                        state.room_picker_window.or(state.login_window),
                    ));
                }
                if state.dht.is_none() && !state.dht_starting
                    && let Some(controller) = state.matrix.clone()
                {
                    state.dht_starting = true;
                    state._status = "Starting automatic Kademlia discovery; encrypted Matrix file transfer remains available.".to_owned();
                    tasks.push(Task::perform(
                        async move {
                            controller
                                .start_dht(crate::dht::DEFAULT_LISTEN_PORT)
                                .await
                                .map_err(|error| format!("{error:#}"))
                        },
                        Message::DhtStarted,
                    ));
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
                return shutdown_task(state.matrix.clone(), dht);
            }
            match result {
                Ok(handle) => {
                    state.dht_errors = Some(handle.subscribe_errors());
                    state.bootstrap_address_updates = Some(handle.subscribe_bootstrap_address());
                    state.dht_download_updates = Some(handle.subscribe_download_updates());
                    if let Some(address) = state.bootstrap_address_updates.as_ref()
                        .and_then(|receiver| receiver.borrow().clone())
                    {
                        state.bootstrap_address_copy_field = address;
                    }
                    state.dht_error_reported = false;
                    state.dht = Some(handle);
                    state._status = "Kademlia discovery is running. Direct P2P is used when a peer is reachable; encrypted Matrix remains the fallback.".to_owned();
                }
                Err(error) => {
                    state._status = format!(
                        "Kademlia is unavailable; encrypted Matrix file transfer remains active. {error}"
                    );
                }
            }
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
                    RoomUpdate::InvitationJoined { room_id, selected: true } => {
                        state.room_id = room_id.clone();
                        state.room_id_copy_field = room_id;
                        state._status = "Automatically accepted the invitation and switched to the new encrypted room.".to_owned();
                        return load_room_snapshot(state);
                    }
                    RoomUpdate::InvitationJoined { room_id, selected: false } => {
                        state._status = format!(
                            "Joined invited room {room_id}, but could not switch the active chat because room state is unavailable."
                        );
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

            if let Some(receiver) = state.bootstrap_address_updates.as_ref()
                && let Some(address) = receiver.borrow().clone()
            {
                state.bootstrap_address_copy_field = address;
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
            if let Some(update) = download_updates.pop() {
                state._status = update;
            }

            let dht_error = state
                .dht_errors
                .as_ref()
                .and_then(|receiver| receiver.borrow().clone());
            if let Some(error) = dht_error
                && !state.dht_error_reported
            {
                state.dht_error_reported = true;
                return show_alert(state, "Kademlia worker stopped", &error);
            }
        }
        Message::SendChat => {
            let body = state.chat_draft.trim().to_owned();
            if body.is_empty() {
                return Task::none();
            }
            let Some(controller) = state.matrix.clone() else {
                state._status = "Connect to Matrix and join a room before chatting.".to_owned();
                return Task::none();
            };
            state.chat_draft.clear();
            state._status = "Sending encrypted Matrix room message…".to_owned();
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
            if let Err(error) = result {
                return show_alert(state, "Message could not be sent", &error);
            }
        }
        Message::AutoDownloadChanged(enabled) => {
            let Some(controller) = state.matrix.clone() else {
                state._status = "Connect to Matrix before changing download preferences.".to_owned();
                return Task::none();
            };
            state.auto_download = enabled;
            state._status = if enabled {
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
                return show_alert(state, "Could not save automatic-download preference", &error);
            }
        },
        Message::AuthorizeOnly => {
            let Some(controller) = state.matrix.clone() else {
                state._status = "Connect to Matrix first.".to_owned();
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
            match result {
                Ok(message) => state._status = message,
                Err(error) => return show_alert(state, "User authorization failed", &error),
            }
            return load_room_snapshot(state);
        }
        Message::InviteClicked => state.modal = Modal::ConfirmInvite,
        Message::ConfirmInvite => {
            state.modal = Modal::None;
            let Some(controller) = state.matrix.clone() else {
                state._status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            let user_id = state.user_id.clone();
            state.busy = true;
            state._status = format!("Inviting {user_id}…");
            return Task::perform(
                async move {
                    controller
                        .authorize_and_invite(&user_id)
                        .await
                        .map(|status| match status {
                            InviteStatus::Invited => format!(
                                "Invited {user_id}. They can receive new encrypted room messages; pre-invitation history is not shared automatically."
                            ),
                            InviteStatus::AlreadyInvited => format!(
                                "{user_id} already has a pending invitation. Local sender authorization is enabled."
                            ),
                            InviteStatus::AlreadyJoined => format!(
                                "{user_id} is already a joined room member. Local sender authorization is enabled."
                            ),
                        })
                        .map_err(|e| format!("{e:#}"))
                },
                Message::InviteFinished,
            );
        }
        Message::InviteFinished(result) => {
            state.busy = false;
            match result {
                Ok(message) => state._status = message,
                Err(error) => return show_alert(state, "Invitation failed", &error),
            }
            return load_room_snapshot(state);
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
                state._status = "Connect to Matrix first.".to_owned();
                return Task::none();
            };
            let file_path = state.file_path.clone();
            let dht = state.dht.clone();
            state.busy = true;
            state._status = "Preparing the encrypted file share…".to_owned();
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
            match result {
                Ok(message) => state._status = message,
                Err(error) => return show_alert(state, "File transfer failed", &error),
            }
        }
        Message::CloseModal => state.modal = Modal::None,
        // Window-management messages are consumed by the outer update function.
        Message::Ui(_, _)
        | Message::WindowOpened { .. }
        | Message::WindowClosed(_)
        | Message::ShutdownFinished(_) => {}
        Message::CloseAlert => {
            if let Some(alert_window) = state.alert_window {
                return window::close(alert_window);
            }
        }
    }
    Task::none()
}

fn shutdown_task(matrix: Option<MatrixController>, dht: Option<DhtHandle>) -> Task<Message> {
    Task::perform(
        async move {
            let mut failures = Vec::new();
            if let Some(dht) = dht
                && let Err(error) = dht.shutdown().await
            {
                failures.push(format!("Kademlia shutdown: {error:#}"));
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
    state.shutting_down = true;

    // Wait for room selection and DHT startup tasks before leaving Matrix.
    if state.dht_starting || state.room_transition_pending {
        return Task::none();
    }

    shutdown_task(state.matrix.clone(), state.dht.clone())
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

pub fn view(state: &App, window_id: window::Id) -> Element<'_, Message> {
    let content = match state.windows.get(&window_id) {
        Some(WindowKind::Login) => login_view(state),
        Some(WindowKind::RoomPicker) => room_picker_view(state),
        Some(WindowKind::Chat) => chat_view(state),
        Some(WindowKind::Alert) => alert_view(state),
        None => column![text("Window unavailable")].into()
    };
    content.map(move |message| Message::Ui(window_id, Box::new(message)))
}

fn login_view(state: &App) -> Element<'_, Message> {
    container(
        column![
            text("TheMatrix").size(36),
            text("Secure, encrypted file sharing over Matrix").size(16),
            text("1 · Sign in").size(24),
            text_input("Homeserver URL", &state.homeserver)
                .on_input(Message::HomeserverChanged),
            text_input("Matrix username or user ID", &state.username)
                .on_input(Message::UsernameChanged),
            text_input("Matrix password", &state.password)
                .on_input(Message::PasswordChanged)
                .secure(true),
            button(if state.busy { "Connecting…" } else { "Sign in to Matrix" })
                .on_press_maybe((!state.busy).then_some(Message::Connect)),
            text("Your Matrix session is saved locally after a successful login.")
                .size(13),
        ]
        .spacing(16)
        .padding(28)
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .into()
}

fn room_picker_view(state: &App) -> Element<'_, Message> {
    container(
        column![
            text("TheMatrix").size(32),
            text("2 · Create or join an encrypted room").size(23),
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
        .spacing(18)
        .padding(28)
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .into()
}

fn chat_view(state: &App) -> Element<'_, Message> {
    let members = state.room_members.iter().fold(
        column![text(format!("Members · {}", state.room_members.len())).size(17)],
        |list, member| {
            let trust = if member.trusted { "trusted" } else { "not trusted" };
            list.push(
                container(
                    column![
                        text(&member.display_name).size(14),
                        text(&member.user_id).size(11),
                        text(format!("{} · {}", member.membership, trust)).size(11),
                    ]
                    .spacing(3),
                )
                .padding(8)
                .width(Length::Fill)
                .style(container::rounded_box),
            )
        },
    );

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
            RoomTimelineContent::FileShared { filename, total_bytes } => list.push(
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

    let dht_controls: Element<'_, Message> = column![
        row![
            text("Kademlia discovery · automatic").size(16),
            text(if state.dht.is_some() {
                "Running"
            } else if state.dht_starting {
                "Starting…"
            } else {
                "Matrix fallback active"
            })
            .size(12),
        ]
        .spacing(10),
        text_input(
            "Published bootstrap address · select and copy",
            &state.bootstrap_address_copy_field,
        )
        .on_input(Message::BootstrapAddressCopyFieldChanged),
        text("New clients discover active bootstrap announcements from this encrypted room's history. File sharing uses direct P2P when a peer is reachable and encrypted Matrix otherwise.")
            .size(12),
        text(&state._status).size(12),
    ]
    .spacing(10)
    .into();

    let file_controls = column![
        text("Share a file").size(17),
        row![
            text_input("File path", &state.file_path)
                .on_input(Message::FilePathChanged),
            button("Browse…").on_press(Message::PickFile),
        ]
        .spacing(8),
        button("Share file…")
            .on_press_maybe((!state.busy && !state.file_path.trim().is_empty()).then_some(Message::ShareClicked)),
    ]
    .spacing(9);

    let invite_controls = column![
        text("Room access").size(17),
        text_input("Matrix user ID to invite", &state.user_id)
            .on_input(Message::UserIdChanged),
        row![
            button("Allow as sender (local)")
                .on_press_maybe((!state.busy && !state.user_id.trim().is_empty()).then_some(Message::AuthorizeOnly)),
            button("Allow + invite")
                .on_press_maybe((!state.busy && !state.user_id.trim().is_empty()).then_some(Message::InviteClicked)),
        ]
        .spacing(8),
    ]
    .spacing(9);

    let sidebar = column![
        container(scrollable(members).height(Length::Fill))
            .height(Length::FillPortion(3)),
        container(column![file_controls, invite_controls].spacing(18))
            .padding(12)
            .style(container::rounded_box),
    ]
    .spacing(12)
    .height(Length::Fill);

    let conversation = column![
        scrollable(timeline).height(Length::Fill),
        row![
            text_input("Write a message to this room…", &state.chat_draft)
                .on_input(Message::ChatDraftChanged)
                .on_submit(Message::SendChat),
            button("Send")
                .on_press_maybe((!state.busy && !state.chat_draft.trim().is_empty()).then_some(Message::SendChat)),
        ]
        .spacing(8),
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
        container(dht_controls)
            .padding(12)
            .width(Length::Fill)
            .style(container::rounded_box),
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

fn alert_view(state: &App) -> Element<'_, Message> {
    container(
        column![
            text("Something went wrong").size(23),
            text(state.alert_text.as_deref().unwrap_or("The operation could not be completed.")),
            row![
                space().width(Length::Fill),
                button("Close").on_press(Message::CloseAlert),
            ],
        ]
        .spacing(16)
        .padding(24)
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .into()
}

fn show_alert(state: &mut App, title: &str, error: &str) -> Task<Message> {
    state.alert_text = Some(format!("{title}\n\n{error}"));
    if state.alert_window.is_some() {
        Task::none()
    } else {
        open_window(WindowKind::Alert, None)
    }
}

fn open_window(kind: WindowKind, close_after: Option<window::Id>) -> Task<Message> {
    let size = match kind {
        WindowKind::Login => iced::Size::new(560.0, 520.0),
        WindowKind::RoomPicker => iced::Size::new(700.0, 540.0),
        WindowKind::Chat => iced::Size::new(1280.0, 900.0),
        WindowKind::Alert => iced::Size::new(540.0, 300.0),
    };
    let (id, open) = window::open(window::Settings {
        size,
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
