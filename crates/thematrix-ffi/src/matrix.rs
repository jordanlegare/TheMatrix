//! Additive Matrix control plane. All actions are serialized by the Engine.
use thematrix::{MobileMatrixAction, MobileMatrixView};

#[derive(uniffi::Enum)]
pub enum MatrixAction {
    Connect { homeserver: String, username: String, password: String, restore: bool },
    CreateRoom,
    JoinRoom { room_id: String },
    Snapshot,
    Send { body: String },
    Authorize { user_id: String },
    Invite { user_id: String },
    AutoDownload { enabled: bool },
    Share { room_id: String, filename: String, size: u64 },
    ExportRoster,
    InviteRoster { contents: String },
    Bootstrap { address: String },
    RelayOnly { enabled: bool },
    GoOffline,
    RefreshTimeline,
    RelayServer { enabled: bool },
    QuitRoom { room_id: String },
    RestoreRoom { hint: String },
}

impl From<MatrixAction> for MobileMatrixAction {
    fn from(action: MatrixAction) -> Self {
        match action {
            MatrixAction::Connect { homeserver, username, password, restore } =>
                Self::connect(homeserver, username, password, restore),
            MatrixAction::CreateRoom => Self::CreateRoom,
            MatrixAction::JoinRoom { room_id } => Self::JoinRoom(room_id),
            MatrixAction::Share { room_id, filename, size } => Self::Share { room_id, filename, size },
            MatrixAction::ExportRoster => Self::ExportRoster,
            MatrixAction::InviteRoster { contents } => Self::InviteRoster { contents },
            MatrixAction::Bootstrap { address } => Self::Bootstrap { address },
            MatrixAction::RelayOnly { enabled } => Self::RelayOnly { enabled },
            MatrixAction::RelayServer { enabled } => Self::RelayServer { enabled },
            MatrixAction::QuitRoom { room_id } => Self::QuitRoom { room_id },
            MatrixAction::RestoreRoom { hint } => Self::RestoreRoom(hint),
            MatrixAction::GoOffline => Self::GoOffline,
            MatrixAction::RefreshTimeline => Self::RefreshTimeline,
            MatrixAction::Snapshot => Self::Snapshot,
            MatrixAction::Send { body } => Self::Send(body),
            MatrixAction::Authorize { user_id } => Self::Authorize(user_id),
            MatrixAction::Invite { user_id } => Self::Invite(user_id),
            MatrixAction::AutoDownload { enabled } => Self::AutoDownload(enabled),
        }
    }
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct MatrixRoom {
    pub room_id: String,
    pub invited: bool,
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct MatrixMember {
    pub user_id: String,
    pub display_name: String,
    pub membership: String,
    pub trusted: bool,
    pub presence: String,
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct MatrixMessage {
    pub event_id: String,
    pub sender: String,
    pub body: String,
    pub file: bool,
}

#[derive(uniffi::Record, serde::Serialize)]
pub struct MatrixView {
    pub user_id: String,
    pub room_id: Option<String>,
    pub rooms: Vec<MatrixRoom>,
    pub rooms_total: u64,
    pub members: Vec<MatrixMember>,
    pub members_total: u64,
    pub timeline: Vec<MatrixMessage>,
    pub snapshot_available: bool,
    pub auto_download: bool,
    pub notice: String,
    pub roster: Option<String>,
}

impl From<MobileMatrixView> for MatrixView {
    fn from(view: MobileMatrixView) -> Self {
        Self {
            user_id: view.user_id, room_id: view.room_id,
            rooms: view.rooms.into_iter().map(|r| MatrixRoom { room_id: r.room_id, invited: r.invited }).collect(),
            rooms_total: view.rooms_total,
            members: view.members.into_iter().map(|m| MatrixMember {
                user_id: m.user_id, display_name: m.display_name, membership: m.membership,
                trusted: m.trusted, presence: m.presence,
            }).collect(),
            members_total: view.members_total,
            timeline: view.timeline.into_iter().map(|m| MatrixMessage {
                event_id: m.event_id, sender: m.sender, body: m.body, file: m.file,
            }).collect(),
            snapshot_available: view.snapshot_available,
            auto_download: view.auto_download, notice: view.notice, roster: view.roster,
        }
    }
}
