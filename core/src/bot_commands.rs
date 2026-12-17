use crate::{chats::resolve_peer, error::UiError, tg::Telegram};
use grammers_client::tl::{enums as en, functions as api};
use grammers_session::types::PeerKind;

fn route(command: &str, username: Option<&str>) -> Option<String> {
    let valid = |s: &str| {
        (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    if !valid(command) {
        return None;
    }
    match username {
        None => Some(format!("/{command}")),
        Some(name) if valid(name) => Some(format!("/{command}@{name}")),
        _ => None,
    }
}

pub async fn load(tg: &Telegram, peer: i64) -> Result<Vec<(String, String)>, UiError> {
    let handles = tg.handles().await?;
    let id = resolve_peer(&handles, peer).await?;
    let client = &handles.client;
    let group = match id.id.kind() {
        PeerKind::User => {
            let en::users::UserFull::Full(full) = client
                .invoke(&api::users::GetFullUser { id: (&id).into() })
                .await?;
            let en::UserFull::Full(user) = full.full_user;
            return Ok(commands(
                user.bot_info.and_then(|en::BotInfo::Info(b)| b.commands),
                None,
            ));
        }
        PeerKind::Chat => {
            client
                .invoke(&api::messages::GetFullChat {
                    chat_id: id.id.bare_id().unwrap_or_default(),
                })
                .await?
        }
        PeerKind::Channel => {
            client
                .invoke(&api::channels::GetFullChannel {
                    channel: (&id).into(),
                })
                .await?
        }
    };
    let en::messages::ChatFull::Full(full) = group;
    let infos = match full.full_chat {
        en::ChatFull::Full(chat) => chat.bot_info.unwrap_or_default(),
        en::ChatFull::ChannelFull(channel) => channel.bot_info,
        _ => return Ok(vec![]),
    };
    let mut rows = Vec::new();
    for en::BotInfo::Info(info) in infos {
        // Never turn a missing group username into an unqualified command.
        let Some(name) = full.users.iter().find_map(|user| match user {
            en::User::User(u) if Some(u.id) == info.user_id && u.bot && !u.deleted => {
                u.username.as_deref().or_else(|| {
                    u.usernames
                        .as_ref()?
                        .iter()
                        .find_map(|en::Username::Username(n)| {
                            (n.active && !n.expired).then_some(n.username.as_str())
                        })
                })
            }
            _ => None,
        }) else {
            continue;
        };
        rows.extend(commands(info.commands, Some(name)));
    }
    Ok(rows)
}

fn commands(list: Option<Vec<en::BotCommand>>, username: Option<&str>) -> Vec<(String, String)> {
    list.unwrap_or_default()
        .into_iter()
        .filter_map(|en::BotCommand::Command(cmd)| {
            Some((route(&cmd.command, username)?, cmd.description))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_only_to_the_advertising_bot() {
        assert_eq!(route("help", None).as_deref(), Some("/help"));
        for name in ["OneBot", "Two_Bot"] {
            assert_eq!(route("help", Some(name)), Some(format!("/help@{name}")));
        }
        assert!(route("help", Some("")).is_none());
        assert!(route("help@other", None).is_none());
        assert!(route("help", Some("bad name")).is_none());
    }
}
