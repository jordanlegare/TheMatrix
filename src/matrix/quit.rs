//! Explicit foreground quit only. A platform suspension must never leave a room.
use super::MatrixController;
use anyhow::{Context, Result};
use matrix_sdk::ruma::{RoomId, api::client::membership::joined_members};
use std::time::Duration;
use tokio::time::timeout;

// Only the account that created the room needs a live membership check.
// If the server is slow or unavailable, still leave and skip optional forget.
async fn should_forget(
    creator: Option<&str>,
    account: &str,
    sole_member: impl Future<Output = Result<bool>>,
) -> Option<bool> {
    let creator = creator?;
    if account.is_empty() || creator != account {
        return Some(false);
    }
    timeout(Duration::from_secs(3), sole_member)
        .await
        .ok()?
        .ok()
}

impl MatrixController {
    async fn sole_joined_account(&self, id: &RoomId) -> Result<bool> {
        let members = self
            .client
            .send(joined_members::v3::Request::new(id.to_owned()))
            .await?;
        Ok(members.joined.len() == 1
            && members
                .joined
                .contains_key(self.client.user_id().context("missing Matrix account")?))
    }

    async fn clear_quit_cache(&self, id: &RoomId) -> Result<()> {
        let mut directory = crate::peer_manager::PeerDirectory::load(&self.data_dir).await?;
        if directory.active_room_id() == Some(id.as_str()) {
            directory.set_active_room_id(None);
            directory.save().await?;
        }
        let _guard = self.replay_lock.lock().await;
        let path = self.history_path(&self.user_id(), id);
        match tokio::fs::remove_file(path).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub(crate) async fn quit_selected_room(&self) -> Result<String> {
        self.clear_dht_announcement_targets();
        let id = self.current_room_id()?;
        let room = self.client.get_room(&id).context("missing selected room")?;
        let stopped = self.stop_sync_loop().await.is_ok();
        let keys_stopped = self.stop_room_key_worker().await.is_ok();
        // Room creation is immutable. Use the SDK's create event instead of
        // fetching all room state. Never enumerate or redact timeline events.
        let create = room.create_content();
        let account = self.user_id();
        let (forget, discarded) = tokio::join!(
            should_forget(
                create.as_ref().map(|c| c.creator.as_str()),
                &account,
                self.sole_joined_account(&id)
            ),
            timeout(Duration::from_secs(5), room.discard_room_key()),
        );
        let discarded = matches!(discarded, Ok(Ok(())));
        let left = timeout(Duration::from_secs(10), room.leave()).await;
        let cached = matches!(
            timeout(Duration::from_secs(10), self.clear_quit_cache(&id)).await,
            Ok(Ok(()))
        );
        left.context("leave timed out")??;
        *self
            .room_id
            .write()
            .map_err(|_| anyhow::anyhow!("room lock poisoned"))? = None;
        let forgotten = forget != Some(true)
            || matches!(
                timeout(Duration::from_secs(10), room.forget()).await,
                Ok(Ok(()))
            );
        let mut notice = match forget {
            Some(true) if forgotten => "Left and forgot the room for this account.",
            Some(true) => "Left the room, but could not confirm forgetting it.",
            Some(false) => "Left the room.",
            None => {
                "Left the room. Could not verify sole ownership, so the room was not forgotten."
            }
        }
        .to_owned();
        if !stopped || !keys_stopped || !discarded || !cached {
            notice.push_str(" Local shutdown or key cleanup was incomplete.");
        }
        Ok(notice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "@owner:example.org";

    #[tokio::test]
    async fn only_sole_creator_requests_forget() {
        for alone in [false, true] {
            assert_eq!(
                should_forget(Some(OWNER), OWNER, async { Ok(alone) }).await,
                Some(alone)
            );
        }
    }

    #[tokio::test]
    async fn non_owner_and_missing_creation_skip_membership_lookup() {
        for (creator, expected) in [(Some("@other:example.org"), Some(false)), (None, None)] {
            assert_eq!(
                should_forget(creator, OWNER, async { panic!("unexpected server lookup") }).await,
                expected
            );
        }
    }

    #[tokio::test]
    async fn unavailable_membership_skips_forget_without_failing_quit() {
        assert_eq!(
            should_forget(Some(OWNER), OWNER, async { anyhow::bail!("offline") }).await,
            None
        );
    }
}
