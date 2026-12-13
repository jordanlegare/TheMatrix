//! Explicit foreground quit only. A platform suspension must never leave a room.
use super::{MatrixController, MessagesOptions};
use anyhow::{Context, Result, ensure};
use matrix_sdk::{
    room::Room,
    ruma::{RoomId, api::client::{membership::joined_members, state::get_state_events}},
};
use std::time::Duration;
use tokio::time::timeout;

fn last_creator<'a>(creator: &str, account: &str, mut joined: impl Iterator<Item = &'a str>) -> bool {
    !account.is_empty() && creator == account
        && joined.next() == Some(account) && joined.next().is_none()
}

fn chat_event(kind: &str) -> bool {
    matches!(kind, "m.room.encrypted" | "m.room.message" | "m.sticker" | "m.reaction")
}

impl MatrixController {
    // Use the homeserver, never presence, the UI roster or cached P2P peers.
    async fn alone(&self, id: &RoomId, creator: &str) -> Result<bool> {
        let members = self.client.send(joined_members::v3::Request::new(id.to_owned())).await?;
        Ok(last_creator(creator, &self.user_id(), members.joined.keys().map(|id| id.as_str())))
    }

    async fn redact_last_room(&self, room: &Room) -> Result<bool> {
        let id = room.room_id();
        let state = self.client.send(get_state_events::v3::Request::new(id.to_owned())).await?;
        let mut creator = None;
        for event in state.room_state {
            if event.get_field::<String>("type")?.as_deref() == Some("m.room.create") {
                ensure!(creator.is_none() && event.get_field::<String>("state_key")?.as_deref() == Some(""),
                    "ambiguous room creation state");
                creator = Some(event.get_field::<String>("sender")?.context("missing creator")?);
            }
        }
        let creator = creator.context("room creation state unavailable")?;
        if creator != self.user_id() || !self.alone(id, &creator).await? {
            return Ok(false);
        }

        let mut cursor = None;
        let mut failed = false;
        loop {
            let mut options = MessagesOptions::backward();
            options.from = cursor.clone();
            options.limit = 50u32.into();
            let page = room.messages(options).await?;
            for event in page.chunk {
                let kind = event.raw().get_field::<String>("type")?.context("missing event type")?;
                if !chat_event(&kind) || event.raw().get_field::<String>("state_key")?.is_some() {
                    continue;
                }
                let event_id = event.event_id().context("missing message id")?;
                // Matrix has no atomic last-member-and-redact operation.
                ensure!(self.alone(id, &creator).await?, "membership changed");
                failed |= room.redact(event_id, None, None).await.is_err();
            }
            let Some(next) = page.end else { break };
            ensure!(cursor.as_ref() != Some(&next), "history cursor stalled");
            cursor = Some(next);
        }
        ensure!(!failed, "some redactions were rejected");
        Ok(true)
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
        let cleanup = if stopped && keys_stopped {
            timeout(Duration::from_secs(60), self.redact_last_room(&room)).await.ok().and_then(Result::ok)
        } else {
            None
        };
        // Independent deadlines leave time to exit even after rate limiting.
        let discarded = matches!(timeout(Duration::from_secs(5), room.discard_room_key()).await, Ok(Ok(())));
        let left = timeout(Duration::from_secs(10), room.leave()).await;
        let cached = matches!(timeout(Duration::from_secs(10), self.clear_quit_cache(&id)).await, Ok(Ok(())));
        left.context("leave timed out")??;
        *self.room_id.write().map_err(|_| anyhow::anyhow!("room lock poisoned"))? = None;
        let forgotten = cleanup != Some(true)
            || matches!(timeout(Duration::from_secs(10), room.forget()).await, Ok(Ok(())));
        let mut notice = match cleanup {
            Some(true) => "Left as the only joined member. The server accepted the visible chat redactions.",
            Some(false) => "Left the room. Shared history was preserved.",
            None => "Left the room. History cleanup was incomplete or could not be verified.",
        }.to_owned();
        if !forgotten || !discarded || !cached {
            notice.push_str(" Room, cache or key cleanup was incomplete.");
        }
        Ok(notice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_sole_joined_creator_can_redact() {
        let owner = "@owner:example.org";
        let other = "@other:example.org";
        assert!(last_creator(owner, owner, [owner].into_iter()));
        assert!(!last_creator(owner, other, [other].into_iter()));
        assert!(!last_creator(owner, owner, [owner, other].into_iter()));
        assert!(!last_creator(owner, owner, [other].into_iter()));
        assert!(!last_creator(owner, owner, std::iter::empty()));
        assert!(chat_event("m.room.encrypted"));
        assert!(chat_event("m.room.message"));
        assert!(!chat_event("m.room.member"));
        assert!(!chat_event("m.room.create"));
        assert!(!chat_event("m.room.encryption"));
    }
}
