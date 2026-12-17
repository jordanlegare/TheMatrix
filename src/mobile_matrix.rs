//! Protected mobile Matrix credentials and bounded presentation records.
//! The actual Matrix protocol, membership and transfers remain in MatrixController.
use crate::{atomic_file, crypto::{self, TransferKey}, matrix::{MatrixController, RoomTimelineContent, InviteStatus, MemberPresence}};
use anyhow::{Context, Result, ensure};
use matrix_sdk::authentication::matrix::MatrixSession;
use std::{fs, io::{ErrorKind, Read}, path::Path};
use zeroize::Zeroizing;

const SESSION_FILE: &str = "mobile-matrix-session-v1.bin";
const DOMAIN: &[u8] = b"TheMatrix/mobile-matrix-session/v1";
const MAX_SESSION: usize = 64 * 1024;
const PAGE: usize = 256;

/// Redacted failure categories for native clients. Never forward server bodies,
/// access tokens or local paths across the binding.
#[derive(Debug, Clone, Copy)]
pub enum MobileLoginFailure {
    Session,
    RestoreRequired,
    NoSession,
    Client,
    Server,
    Transport,
    Sync,
}

impl std::fmt::Display for MobileLoginFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Matrix login failed at {self:?}")
    }
}

pub(crate) struct MatrixSecrets {
    key: TransferKey,
    pub(crate) store_passphrase: Zeroizing<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredSession {
    homeserver: String,
    session: MatrixSession,
}

impl MatrixSecrets {
    pub(crate) fn derive(profile_key: &[u8; 32]) -> Result<Self> {
        let hkdf = hkdf::Hkdf::<sha2::Sha256>::new(Some(b"TheMatrix/mobile-matrix/v1"), profile_key);
        let mut key = TransferKey([0; 32]);
        hkdf.expand(b"session encryption", &mut key.0)
            .map_err(|_| anyhow::anyhow!("Matrix session key derivation failed"))?;
        let mut store = Zeroizing::new([0u8; 32]);
        hkdf.expand(b"SQLite store passphrase", &mut *store)
            .map_err(|_| anyhow::anyhow!("Matrix store key derivation failed"))?;
        Ok(Self { key, store_passphrase: Zeroizing::new(hex::encode(store.as_slice())) })
    }

    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        ensure!(plain.len() <= MAX_SESSION - crypto::NONCE_LEN - crypto::GCM_TAG_LEN,
            "Matrix session too large");
        let nonce = crypto::generate_file_nonce()?;
        let mut envelope = nonce.to_vec();
        envelope.extend(crypto::encrypt_chunk(&self.key, &nonce, DOMAIN, plain)?);
        Ok(envelope)
    }

    fn unseal(&self, envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        ensure!(envelope.len() > crypto::NONCE_LEN && envelope.len() <= MAX_SESSION,
            "invalid Matrix session envelope");
        let (nonce, encrypted) = envelope.split_at(crypto::NONCE_LEN);
        Ok(Zeroizing::new(crypto::decrypt_chunk(&self.key, nonce.try_into()?, DOMAIN, encrypted)?))
    }

    pub(crate) fn read(&self, root: &Path, homeserver: &str) -> Result<Option<MatrixSession>> {
        let path = root.join(SESSION_FILE);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        ensure!(meta.is_file() && meta.len() <= MAX_SESSION as u64, "invalid Matrix session file");
        let mut bytes = Vec::new();
        fs::File::open(path)?.take((MAX_SESSION + 1) as u64).read_to_end(&mut bytes)?;
        let plain = self.unseal(&bytes)?;
        let stored: StoredSession = serde_json::from_slice(&plain)
            .context("invalid protected Matrix session")?;
        ensure!(stored.homeserver == homeserver, "saved Matrix homeserver does not match");
        Ok(Some(stored.session))
    }

    pub(crate) async fn save(&self, root: &Path, homeserver: String, session: MatrixSession) -> Result<()> {
        let plain = Zeroizing::new(serde_json::to_vec(&StoredSession { homeserver, session })?);
        let envelope = self.seal(&plain)?;
        let path = root.join(SESSION_FILE);
        tokio::task::spawn_blocking(move || atomic_file::create_private(&path, &envelope)).await??;
        Ok(())
    }
}

pub(crate) fn mobile_homeserver(value: &str) -> Result<url::Url> {
    let url = url::Url::parse(value.trim()).context("invalid Matrix homeserver")?;
    ensure!(url.scheme() == "https" && url.host_str().is_some()
        && url.username().is_empty() && url.password().is_none()
        && url.query().is_none() && url.fragment().is_none(), "HTTPS Matrix homeserver required");
    Ok(url)
}

// Only a single regular file in the private staging directory may be shared.
// The UI supplies a display name, never an arbitrary path into the profile.
pub(crate) fn staged_file(root: &Path, name: &str, size: u64) -> Result<std::path::PathBuf> {
    ensure!(!name.is_empty() && name.len() <= 240 && name.trim() == name
        && !matches!(name, "." | "..") && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control), "invalid document name");
    let dir = root.join("outgoing");
    ensure!(dir.symlink_metadata()?.is_dir(), "invalid staging directory");
    let file = dir.join(name);
    let meta = file.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() == size, "document missing or changed");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "linked document");
    }
    Ok(file)
}

pub enum MobileMatrixAction {
    Connect { homeserver: String, username: String, password: Zeroizing<String>, restore: bool },
    CreateRoom,
    JoinRoom(String),
    Snapshot,
    Send(String),
    Authorize(String),
    Invite(String),
    AutoDownload(bool),
    Share { room_id: String, filename: String, size: u64 },
    ExportRoster,
    InviteRoster { contents: String },
    Bootstrap { address: String },
    RelayOnly { enabled: bool },
    GoOffline,
    RefreshTimeline,
    RelayServer { enabled: bool },
    QuitRoom { room_id: String },
    RestoreRoom(String),
}

impl MobileMatrixAction {
    pub fn connect(homeserver: String, username: String, password: String, restore: bool) -> Self {
        Self::Connect { homeserver, username, password: Zeroizing::new(password), restore }
    }
}

pub struct MobileMatrixRoom {
    pub room_id: String,
    pub invited: bool,
}
pub struct MobileMatrixMember {
    pub user_id: String,
    pub display_name: String,
    pub membership: String,
    pub trusted: bool,
    pub presence: String,
}
pub struct MobileMatrixMessage {
    pub event_id: String,
    pub sender: String,
    pub body: String,
    pub file: bool,
}
#[derive(Default)]
pub struct MobileMatrixView {
    pub user_id: String,
    pub room_id: Option<String>,
    pub rooms: Vec<MobileMatrixRoom>,
    pub rooms_total: u64,
    pub members: Vec<MobileMatrixMember>,
    pub members_total: u64,
    pub timeline: Vec<MobileMatrixMessage>,
    pub snapshot_available: bool,
    pub auto_download: bool,
    pub notice: String,
    pub roster: Option<String>,
}

fn bounded_text(text: &str) -> String { text.chars().take(4096).collect() }

pub(crate) fn messages(timeline: Vec<crate::matrix::RoomTimelineEntry>) -> Vec<MobileMatrixMessage> {
    timeline.into_iter().map(|m| {
        let (body, file) = match m.content {
            RoomTimelineContent::Chat { body } => (bounded_text(&body), false),
            RoomTimelineContent::FileShared { filename, total_bytes } =>
                (format!("{} ({} bytes)", bounded_text(&filename), total_bytes), true),
        };
        MobileMatrixMessage { event_id: m.event_id, sender: m.sender, body, file }
    }).collect()
}

pub(crate) async fn view(controller: &MatrixController, mut notice: String, load_room: bool) -> MobileMatrixView {
    let mut rooms = controller.known_rooms();
    rooms.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rooms_total = rooms.len() as u64;
    let mut view = MobileMatrixView {
        user_id: controller.user_id(),
        room_id: controller.active_room_id(),
        rooms: rooms.into_iter().take(PAGE).map(|(room_id, invited)| MobileMatrixRoom { room_id, invited }).collect(),
        rooms_total,
        members: Vec::new(), members_total: 0, timeline: Vec::new(), snapshot_available: false,
        auto_download: controller.auto_download_enabled(), notice: String::new(), roster: None,
    };
    if load_room && view.room_id.is_some() {
        match controller.room_members_snapshot().await {
            Ok(members) => {
                view.members_total = members.len() as u64;
                view.members = members.into_iter().take(PAGE).map(|m| MobileMatrixMember {
                    user_id: m.user_id, display_name: bounded_text(&m.display_name),
                    membership: m.membership, trusted: m.trusted,
                    presence: match m.presence {
                        MemberPresence::Online => "Online", MemberPresence::Unavailable => "Unavailable",
                        MemberPresence::Offline => "Offline", MemberPresence::Unknown => "Unknown",
                    }.into(),
                }).collect();
                view.snapshot_available = true;
            }
            Err(_) => {
                if !notice.is_empty() { notice.push(' '); }
                notice.push_str("Room membership unavailable; refresh to reconcile.");
            }
        }
        match controller.recent_messages().await {
            Ok(timeline) => view.timeline = messages(timeline),
            Err(_) => {
                if !notice.is_empty() { notice.push(' '); }
                notice.push_str("Room history unavailable; refresh to reconcile.");
            }
        }
    }
    view.notice = notice;
    view
}

pub(crate) fn invite_notice(status: InviteStatus) -> String {
    match status {
        InviteStatus::Invited => "Invitation sent; peer access requires joined membership.",
        InviteStatus::AlreadyInvited => "Invitation already pending.",
        InviteStatus::AlreadyJoined => "Account already joined; local authorization saved.",
    }.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outgoing_is_confined_to_one_regular_file() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("outgoing");
        fs::create_dir(&dir)?;
        let path = dir.join("résumé.pdf");
        fs::write(&path, b"abc")?;
        assert_eq!(staged_file(root.path(), "résumé.pdf", 3)?, path);
        assert!(staged_file(root.path(), "résumé.pdf", 2).is_err());
        for name in ["", "..", "../secret", "/etc/passwd", "a\\b", "a:b", "a\nb"] {
            assert!(staged_file(root.path(), name, 3).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&path, dir.join("link"))?;
            assert!(staged_file(root.path(), "link", 3).is_err());
            fs::hard_link(&path, dir.join("alias"))?;
            assert!(staged_file(root.path(), "alias", 3).is_err());
        }
        Ok(())
    }

    #[test]
    fn session_envelope_rejects_wrong_key_and_tampering() -> Result<()> {
        let keys = MatrixSecrets::derive(&[7; 32])?;
        let other = MatrixSecrets::derive(&[8; 32])?;
        let token = b"example secret session";
        let mut sealed = keys.seal(token)?;
        assert!(!sealed.windows(token.len()).any(|w| w == token));
        assert_eq!(keys.unseal(&sealed)?.as_slice(), token);
        assert!(other.unseal(&sealed).is_err());
        assert_ne!(&*keys.store_passphrase, &*other.store_passphrase);
        assert_eq!(&*keys.store_passphrase, &*MatrixSecrets::derive(&[7; 32])?.store_passphrase);
        sealed[0] ^= 1;
        assert!(keys.unseal(&sealed).is_err());
        assert!(keys.seal(&vec![0; MAX_SESSION]).is_err());
        Ok(())
    }

    #[test]
    fn mobile_credentials_require_https_without_embedded_secrets() {
        assert!(mobile_homeserver("https://matrix.example.org").is_ok());
        for url in ["http://matrix.example.org", "https://user:pass@matrix.example.org",
            "https://matrix.example.org/?token=x", "https://matrix.example.org/#fragment"] {
            assert!(mobile_homeserver(url).is_err());
        }
    }
}
