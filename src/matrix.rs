use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use anyhow::{Context, Result, bail};
use matrix_sdk::{
    Client,
    authentication::matrix::MatrixSession,
    config::SyncSettings,
    ruma::{
        OwnedRoomId, RoomId, UserId,
        api::client::room::create_room::v3::Request as CreateRoomRequest,
        events::room::message::RoomMessageEventContent,
    },
    store::RoomLoadSettings,
};
use tracing::{error, info};
use tokio::sync::mpsc;

use crate::{dht::{self, DhtHandle}, transfer::{self, PacketReceiver}};

#[derive(Clone)]
pub struct MatrixController {
    client: Client,
    room_id: Arc<RwLock<Option<OwnedRoomId>>>,
    authorized_users: Arc<RwLock<HashMap<String, bool>>>,
    data_dir: PathBuf,
}

impl fmt::Debug for MatrixController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MatrixController")
            .field("user_id", &self.client.user_id().map(ToString::to_string))
            .finish_non_exhaustive()
    }
}

impl MatrixController {
    pub async fn connect(
        homeserver: &str,
        username: &str,
        password: &str,
        data_dir: PathBuf,
    ) -> Result<Self> {
        let homeserver = url::Url::parse(homeserver).context("invalid Matrix homeserver URL")?;
        tokio::fs::create_dir_all(&data_dir).await?;
        let store_path = data_dir.join("matrix-store");
        let client = Client::builder()
            .homeserver_url(homeserver)
            .sqlite_store(&store_path, None)
            .build()
            .await
            .context("could not create Matrix client")?;

        let session_path = data_dir.join("matrix-session.json");
        if tokio::fs::try_exists(&session_path).await.unwrap_or(false) {
            let bytes = tokio::fs::read(&session_path).await?;
            let session: MatrixSession = serde_json::from_slice(&bytes)
                .context("saved Matrix session is invalid; remove matrix-session.json to log in again")?;
            client
                .matrix_auth()
                .restore_session(session, RoomLoadSettings::default())
                .await
                .context("could not restore the saved Matrix session")?;
        } else {
            client
                .matrix_auth()
                .login_username(username, password)
                .initial_device_display_name("TheMatrix desktop")
                .send()
                .await
                .context("Matrix login failed")?;
            let session: MatrixSession = client
                .matrix_auth()
                .session()
                .context("Matrix SDK did not return a session after login")?;
            let serialized = serde_json::to_vec_pretty(&session)?;
            tokio::fs::write(&session_path, serialized).await?;
            set_private_file_permissions(&session_path)?;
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
        let room_id = Arc::new(RwLock::new(None));
        let downloads_dir = dirs::download_dir()
            .unwrap_or_else(|| data_dir.join("Downloads").to_path_buf())
            .join("TheMatrix");
        PacketReceiver::new(downloads_dir).register(
            &client,
            authorized_users.clone(),
            room_id.clone(),
        );

        let sync_client = client.clone();
        tokio::spawn(async move {
            if let Err(sync_error) = sync_client.sync(SyncSettings::default()).await {
                error!(error = %sync_error, "Matrix sync loop stopped");
            }
        });

        info!(user = ?client.user_id(), "Matrix session is connected");
        Ok(Self {
            client,
            room_id,
            authorized_users,
            data_dir,
        })
    }

    pub fn user_id(&self) -> String {
        self.client
            .user_id()
            .map(ToString::to_string)
            .unwrap_or_else(|| "unknown Matrix user".to_owned())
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

    pub async fn join_encrypted_room(&self, room_id: &str) -> Result<()> {
        let parsed = RoomId::parse(room_id).context("invalid Matrix room ID")?;
        let room = self
            .client
            .join_room_by_id(&parsed)
            .await
            .context("could not join the Matrix room")?;
        room.enable_encryption()
            .await
            .context("could not enable end-to-end encryption for this room")?;
        *self.room_id.write().map_err(|_| anyhow::anyhow!("room state lock poisoned"))? =
            Some(parsed);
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

    pub async fn authorize_and_invite(&self, user_id: &str) -> Result<()> {
        let parsed = UserId::parse(user_id).context("invalid Matrix user ID")?;
        let room_id = self.current_room_id()?;
        let room = self.client.get_room(&room_id).context("selected room is not available")?;
        room.invite_user_by_id(&parsed)
            .await
            .context("Matrix invitation failed")?;
        self.authorize_user(user_id).await?;
        Ok(())
    }

    pub async fn share_file(&self, file_path: &Path) -> Result<String> {
        let room_id = self.current_room_id()?;
        self.ensure_all_members_authorized(&room_id).await?;
        transfer::send_file(&self.client, &room_id, file_path).await
    }

    pub async fn start_dht(
        &self,
        bootstrap_addresses: &str,
        listen_port: u16,
        advertised_address: Option<&str>,
    ) -> Result<DhtHandle> {
        let room_id = self.current_room_id()?;
        self.ensure_all_members_authorized(&room_id).await?;
        dht::start(
            bootstrap_addresses,
            listen_port,
            advertised_address,
            self.clone(),
        )
        .await
    }

    pub async fn send_dht_announcement(&self, message: &str) -> Result<()> {
        let room_id = self.current_room_id()?;
        self.ensure_all_members_authorized(&room_id).await?;
        let room = self.client.get_room(&room_id).context("selected room is not available")?;
        room.enable_encryption().await?;
        room.send(RoomMessageEventContent::text_plain(message.to_owned()))
            .await
            .context("could not publish the DHT bootstrap announcement to the encrypted Matrix room")?;
        Ok(())
    }

    pub fn subscribe_dht_announcements(&self, sender: mpsc::Sender<String>) {
        let allowed_users = self.authorized_users.clone();
        let active_room = self.room_id.clone();
        let own_user = self.client.user_id().map(ToString::to_string);
        self.client.add_event_handler(move |event: matrix_sdk::ruma::events::room::message::SyncRoomMessageEvent, room: matrix_sdk::room::Room| {
            let sender = sender.clone();
            let allowed_users = allowed_users.clone();
            let active_room = active_room.clone();
            let own_user = own_user.clone();
            async move {
                let selected_room = active_room.read().ok().and_then(|id| id.clone());
                if selected_room.as_deref() != Some(room.room_id().as_str()) {
                    return;
                }
                if let matrix_sdk::ruma::events::room::message::SyncRoomMessageEvent::Original(original) = event {
                    let user_id = original.sender.to_string();
                    if own_user.as_deref() == Some(user_id.as_str()) {
                        return;
                    }
                    let approved = allowed_users
                        .read()
                        .map(|users| users.get(&user_id).copied().unwrap_or(false))
                        .unwrap_or(false);
                    if !approved {
                        return;
                    }
                    const PREFIX: &str = "THEMATRIX_DHT_BOOTSTRAP/1 ";
                    if let Some(address) = original.content.body().strip_prefix(PREFIX) {
                        let address = address.lines().next().unwrap_or_default().trim().to_owned();
                        if !address.is_empty() {
                            let _ = sender.send(address).await;
                        }
                    }
                }
            }
        });
    }

    async fn ensure_all_members_authorized(&self, room_id: &RoomId) -> Result<()> {
        let room = self.client.get_room(room_id).context("selected room is not available")?;
        let joined = room.joined_user_ids().await.context("could not list Matrix room members")?;
        let own_user = self.client.user_id().map(|user| user.as_str());
        let allowed = self.authorized_users.read()
            .map_err(|_| anyhow::anyhow!("authorized-user lock poisoned"))?;
        for member in joined {
            let id = member.as_str();
            if Some(id) != own_user && !allowed.get(id).copied().unwrap_or(false) {
                bail!("room contains unapproved member {id}; authorize every member in TheMatrix before sharing");
            }
        }
        Ok(())
    }

    fn current_room_id(&self) -> Result<OwnedRoomId> {
        self.room_id
            .read()
            .map_err(|_| anyhow::anyhow!("room state lock poisoned"))?
            .clone()
            .context("create or join an encrypted Matrix room first")
    }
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
