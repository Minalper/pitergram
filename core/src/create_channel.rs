//! Create a private broadcast or supergroup; no username, invite or participant RPCs.
mod request;

use crate::{chats, error::UiError, store::chats::DialogRow, tg::Telegram};
use grammers_client::tl;
use grammers_session::{
    Session,
    types::{PeerId, PeerInfo},
};

pub async fn create(
    tg: &Telegram,
    owner: i64,
    title: &str,
    about: &str,
    group: bool,
) -> Result<DialogRow, UiError> {
    let request = request::request(title, about, group).map_err(|code| UiError::new(code, code))?;
    let handles = tg.handles().await?;
    if tg.is_locked() || owner <= 0 || handles.owner != owner {
        return Err(UiError::new("NOT_AUTHORIZED", "account changed"));
    }
    let reply = handles.client.invoke(&request).await?;
    // The mutation succeeded: a missing peer or failed cache write must not invite a retry.
    let unavailable = || UiError::new("CHANNEL_CREATED", "refresh dialogs");
    let channel = request::created(reply, group).ok_or_else(unavailable)?;
    let id = PeerId::channel(channel.id)
        .map(chats::dialog_id)
        .ok_or_else(unavailable)?;
    let title = channel.title.clone();
    let last_date = i64::from(channel.date);
    handles
        .session
        .cache_peers(vec![PeerInfo::from(tl::enums::Chat::Channel(channel))])
        .await
        .map_err(|_| unavailable())?;
    Ok(DialogRow {
        id,
        title,
        last_date,
        kind: if group { "group" } else { "channel" }.into(),
        can_post: true,
        last_text: String::new(),
        last_outgoing: false,
        last_id: 0,
        unread: 0,
        pinned: false,
        archived: false,
        photo_id: None,
        read_outbox: 0,
        read_inbox: 0,
        unread_reactions: 0,
        mentioned: false,
        muted: false,
        contact: false,
        bot: false,
        presence: None,
    })
}
