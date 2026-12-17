use crate::{chats::resolve_peer, error::UiError, store::session::SqliteSession, tg::Telegram};
use grammers_client::{
    peer::Peer,
    tl::{enums as en, functions as api},
};
use std::sync::{Arc, Weak};

// Pin the exact identities shown at confirmation without keeping a session alive.
pub struct Invite {
    owner: i64,
    session: Weak<SqliteSession>,
    group: Group,
    bot: en::InputUser,
}

enum Group {
    Basic(i64),
    Super(en::InputChannel),
}

fn username(input: &str) -> Option<&str> {
    let name = input.trim();
    let name = name.strip_prefix('@').unwrap_or(name);
    ((1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .then_some(name)
}

pub async fn lookup(tg: &Telegram, owner: i64, peer: i64, input: &str) -> Result<Invite, UiError> {
    let name =
        username(input).ok_or_else(|| UiError::new("USERNAME_INVALID", "invalid username"))?;
    let handles = tg.handles().await?;
    if handles.owner != owner || tg.is_locked() {
        return Err(UiError::new("SESSION_CHANGED", "account changed"));
    }
    let target = resolve_peer(&handles, peer).await?;
    let unavailable = || UiError::new("GROUP_UNAVAILABLE", "not an active group");
    use grammers_session::types::PeerKind;
    let en::messages::ChatFull::Full(full) = match target.id.kind() {
        PeerKind::Chat => {
            handles
                .client
                .invoke(&api::messages::GetFullChat {
                    chat_id: target.id.bare_id().ok_or_else(unavailable)?,
                })
                .await?
        }
        PeerKind::Channel => {
            handles
                .client
                .invoke(&api::channels::GetFullChannel {
                    channel: (&target).into(),
                })
                .await?
        }
        _ => return Err(unavailable()),
    };
    let Peer::Group(group) = crate::chats::profile_chat(&handles.client, full.chats, target.id)?
    else {
        return Err(unavailable());
    };
    let group = match group.raw {
        en::Chat::Chat(c) if !c.left && !c.deactivated && c.migrated_to.is_none() => {
            Group::Basic(c.id)
        }
        en::Chat::Channel(c) if c.megagroup && !c.broadcast && !c.left => {
            Group::Super((&target).into())
        }
        _ => return Err(unavailable()),
    };
    let not_bot = || UiError::new("NOT_BOT", "not a bot");
    let Some(Peer::User(user)) = handles.client.resolve_username(name).await? else {
        return Err(not_bot());
    };
    if !user.is_bot() || user.deleted() {
        return Err(not_bot());
    }
    if matches!(&user.raw, en::User::User(u) if u.bot_nochats) {
        return Err(UiError::new("BOT_GROUPS_BLOCKED", "bot cannot join groups"));
    }
    let bot = user
        .to_ref()
        .await
        .map_err(UiError::internal)?
        .ok_or_else(not_bot)?;
    Ok(Invite {
        owner,
        session: Arc::downgrade(&handles.session),
        group,
        bot: (&bot).into(),
    })
}

impl Invite {
    pub async fn send(self, tg: &Telegram) -> Result<(), UiError> {
        let handles = tg.handles().await?;
        if self.owner != handles.owner
            || !self.session.ptr_eq(&Arc::downgrade(&handles.session))
            || tg.is_locked()
        {
            return Err(UiError::new("SESSION_CHANGED", "account changed"));
        }
        let en::messages::InvitedUsers::Users(result) = match self.group {
            Group::Basic(chat_id) => {
                handles
                    .client
                    .invoke(&api::messages::AddChatUser {
                        chat_id,
                        user_id: self.bot,
                        fwd_limit: 0,
                    })
                    .await?
            }
            Group::Super(channel) => {
                handles
                    .client
                    .invoke(&api::channels::InviteToChannel {
                        channel,
                        users: vec![self.bot],
                    })
                    .await?
            }
        };
        if !result.missing_invitees.is_empty() {
            return Err(UiError::new(
                "INVITE_FAILED",
                "Telegram did not add the bot",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_one_handle_only() {
        assert_eq!(username(" @Test_42bot "), Some("Test_42bot"));
        assert_eq!(username("BotFather"), Some("BotFather"));
        for invalid in [
            "",
            "@",
            "@@bot",
            "foo bar",
            "t.me/bot",
            "бот",
            &"a".repeat(33),
        ] {
            assert_eq!(username(invalid), None);
        }
    }
}
