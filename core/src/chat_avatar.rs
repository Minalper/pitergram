use crate::{
    chats::{peer_summary, profile_chat, resolve_peer, with_db},
    error::UiError,
    tg::{Handles, Telegram},
};
use grammers_client::tl::{enums as en, functions as api, types as ty};
use grammers_session::types::{PeerKind, PeerRef};
use std::sync::Arc;

fn denied() -> UiError {
    UiError::new("CHAT_ADMIN_REQUIRED", "Chat or permissions changed")
}

fn can_edit(creator: bool, admin: Option<&en::ChatAdminRights>) -> bool {
    creator || matches!(admin, Some(en::ChatAdminRights::Rights(r)) if r.change_info)
}

async fn fresh(h: &Handles, target: PeerRef) -> Result<en::Chat, UiError> {
    let id = target.id.bare_id().ok_or_else(denied)?;
    let chats = match target.id.kind() {
        PeerKind::Chat => {
            h.client
                .invoke(&api::messages::GetChats { id: vec![id] })
                .await?
        }
        PeerKind::Channel => {
            h.client
                .invoke(&api::channels::GetChannels {
                    id: vec![target.into()],
                })
                .await?
        }
        _ => return Err(denied()),
    };
    chats
        .chats()
        .into_iter()
        .find(|chat| chat.id() == id)
        .ok_or_else(denied)
}

async fn check(tg: &Telegram, h: &Handles, peer: i64, target: PeerRef) -> Result<(), UiError> {
    let allowed = match fresh(h, target).await? {
        en::Chat::Chat(c)
            if target.id.kind() == PeerKind::Chat
                && !c.left
                && !c.deactivated
                && c.migrated_to.is_none() =>
        {
            can_edit(c.creator, c.admin_rights.as_ref())
        }
        en::Chat::Channel(c)
            if target.id.kind() == PeerKind::Channel
                && !c.left
                && !c.min
                && (c.megagroup != c.broadcast) =>
        {
            can_edit(c.creator, c.admin_rights.as_ref())
        }
        _ => false,
    };
    let now = tg.chat_handles(peer).await?;
    if !allowed || tg.is_locked() || now.owner != h.owner || !Arc::ptr_eq(&now.session, &h.session)
    {
        return Err(denied());
    }
    Ok(())
}

/// None explicitly removes the photo; a cancelled picker must not call this.
pub async fn edit(
    tg: &Telegram,
    owner: i64,
    peer: i64,
    jpeg: Option<Vec<u8>>,
) -> Result<Option<String>, UiError> {
    let h = tg.chat_handles(peer).await?;
    if tg.is_locked() || owner != h.owner {
        return Err(denied());
    }
    let target = resolve_peer(&h, peer).await?;
    check(tg, &h, peer, target).await?;
    let photo = if let Some(bytes) = jpeg {
        if !valid(&bytes) {
            return Err(UiError::new("PHOTO_INVALID", "Invalid JPEG"));
        }
        let file = h
            .client
            .upload_stream(&mut bytes.as_slice(), bytes.len(), "avatar.jpg".into())
            .await
            .map_err(|e| UiError::new("UPLOAD_FAILED", e.to_string()))?;
        check(tg, &h, peer, target).await?;
        ty::InputChatUploadedPhoto {
            file: Some(file.raw),
            video: None,
            video_start_ts: None,
            video_emoji_markup: None,
        }
        .into()
    } else {
        en::InputChatPhoto::Empty
    };
    let reply = match target.id.kind() {
        PeerKind::Chat => {
            h.client
                .invoke(&api::messages::EditChatPhoto {
                    chat_id: target.id.bare_id().ok_or_else(denied)?,
                    photo,
                })
                .await?
        }
        PeerKind::Channel => {
            h.client
                .invoke(&api::channels::EditPhoto {
                    channel: target.into(),
                    photo,
                })
                .await?
        }
        _ => return Err(denied()),
    };
    let chats = match reply {
        en::Updates::Updates(u) => u.chats,
        en::Updates::Combined(u) => u.chats,
        _ => vec![],
    };
    let updated = match profile_chat(&h.client, chats, target.id) {
        Ok(chat) => chat,
        Err(_) => profile_chat(&h.client, vec![fresh(&h, target).await?], target.id)?,
    };
    let id = peer_summary(Some(&updated)).photo_id;
    with_db(&h.db, |db| {
        db.execute(
            "UPDATE dialogs SET photo_id = ?1 WHERE peer_id = ?2",
            rusqlite::params![id, peer],
        )
    })?;
    Ok(id)
}

fn valid(bytes: &[u8]) -> bool {
    bytes.len() <= 8 << 20
        && bytes.starts_with(&[0xff, 0xd8, 0xff])
        && bytes.ends_with(&[0xff, 0xd9])
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_client::tl::Deserializable;

    #[test]
    fn only_creator_or_change_info() {
        assert!(can_edit(true, None));
        assert!(!can_edit(false, None));
        let mut rights = ty::ChatAdminRights::from_bytes(&[0; 4]).unwrap();
        rights.post_messages = true;
        assert!(!can_edit(
            false,
            Some(&en::ChatAdminRights::Rights(rights.clone()))
        ));
        rights.change_info = true;
        assert!(can_edit(false, Some(&en::ChatAdminRights::Rights(rights))));
    }
    #[test]
    fn reject_empty_wrong_type_and_oversize() {
        assert!(!valid(&[]));
        assert!(!valid(b"not a JPEG"));
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0, 0xff, 0xd9];
        assert!(valid(&bytes));
        bytes.resize((8 << 20) + 1, 0);
        bytes[8 << 20] = 0xd9;
        bytes[(8 << 20) - 1] = 0xff;
        assert!(!valid(&bytes));
    }
}
