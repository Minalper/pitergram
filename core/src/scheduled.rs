//! Server queue only. Scheduled IDs are not history IDs, even for the same peer.
use crate::{chats, error::UiError, tg::Telegram};
use grammers_client::tl::{self, functions::messages as rpc};
use ring::rand::{SecureRandom, SystemRandom};

pub type Item = std::sync::Arc<tl::types::Message>;

pub enum Action {
    List,
    Schedule {
        text: String,
        date: i32,
        reply: Option<i32>,
        thread: Option<i32>,
    },
    Manage {
        shown: Item,
        send: bool,
    },
}

fn messages(result: tl::enums::messages::Messages) -> Result<Vec<tl::enums::Message>, UiError> {
    use tl::enums::messages::Messages;
    match result {
        Messages::Messages(m) => Ok(m.messages),
        Messages::Slice(m) if !m.inexact && m.count as usize == m.messages.len() => Ok(m.messages),
        Messages::ChannelMessages(m) if !m.inexact && m.count as usize == m.messages.len() => Ok(m.messages),
        _ => Err(UiError::new("SCHEDULE_UNKNOWN", "Incomplete queue")),
    }
}

fn unchanged(shown: &tl::types::Message, fresh: &[tl::enums::Message]) -> bool {
    matches!(fresh, [tl::enums::Message::Message(m)] if m == shown)
}

// Telegram delivers immediately below 10s; leave room for transit and exclude when-online.
pub fn safe_date(date: i32, now: i32) -> bool {
    date < i32::MAX - 1 && date.saturating_sub(now) >= 60
}

fn request(
    peer: tl::enums::InputPeer,
    text: &str,
    reply: Option<i32>,
    thread: Option<i32>,
    date: i32,
) -> Result<rpc::SendMessage, UiError> {
    let (message, entities) = chats::prepare_text(text.trim(), false)?;
    let mut random = [0; 8];
    SystemRandom::new().fill(&mut random).map_err(UiError::internal)?;
    Ok(rpc::SendMessage {
        peer,
        message,
        random_id: i64::from_le_bytes(random),
        entities: (!entities.is_empty()).then_some(entities),
        reply_to: reply.or(thread).map(|reply_to_msg_id| {
            tl::types::InputReplyToMessage {
                reply_to_msg_id,
                top_msg_id: thread.filter(|&id| id != reply_to_msg_id),
                reply_to_peer_id: None,
                quote_text: None,
                quote_entities: None,
                quote_offset: None,
                monoforum_peer_id: None,
                todo_item_id: None,
                poll_option: None,
                quote_rich: None,
            }
            .into()
        }),
        schedule_date: Some(date),
        schedule_repeat_period: None,
        no_webpage: false,
        silent: false,
        background: false,
        clear_draft: false,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        allow_paid_floodskip: false,
        reply_markup: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
        rich_message: None,
    })
}

/// A write and its subsequent refresh are separate: a failed refresh must not retry a write.
pub async fn perform(
    tg: &Telegram,
    owner: i64,
    peer_id: i64,
    action: Action,
    current: impl Fn() -> bool,
) -> Result<Vec<Item>, UiError> {
    let handles = tg.chat_handles(peer_id).await?;
    let check = async || {
        let active = tg.chat_handles(peer_id).await?;
        if tg.is_locked() || !current() || !std::sync::Arc::ptr_eq(&handles.session, &active.session) {
            return Err(UiError::new("STALE", "Chat changed"));
        }
        Ok(())
    };
    if handles.owner != owner {
        return Err(UiError::new("STALE", "Account changed"));
    }
    let peer = chats::resolve_peer(&handles, peer_id).await?.into();
    let client = &handles.client;
    check().await?;
    match action {
        Action::List => {
            let mut items: Vec<_> = messages(client.invoke(&rpc::GetScheduledHistory { peer, hash: 0 }).await?)?
                .into_iter()
                .filter_map(|m| match m {
                    tl::enums::Message::Message(m) => Some(Item::new(m)),
                    _ => None,
                })
                .collect();
            items.sort_by_key(|m| (m.date, m.id));
            return Ok(items);
        }
        Action::Schedule {
            text,
            date,
            reply,
            thread,
        } => {
            let req = request(peer, &text, reply, thread, date)?;
            let started = std::time::Instant::now();
            let tl::enums::updates::State::State(state) = client.invoke(&tl::functions::updates::GetState {}).await?;
            check().await?;
            if !safe_date(date, state.date.saturating_add(started.elapsed().as_secs() as i32)) {
                return Err(UiError::new("SCHEDULE_TOO_SOON", "Choose a later time"));
            }
            use tl::enums::{Update, Updates};
            let queued = |u: &Update| matches!(u, Update::NewScheduledMessage(_));
            let confirmed = match client.invoke(&req).await? {
                Updates::Updates(v) => v.updates.iter().any(queued),
                Updates::Combined(v) => v.updates.iter().any(queued),
                Updates::UpdateShort(v) => queued(&v.update),
                _ => false,
            };
            if !confirmed {
                return Err(UiError::new("SCHEDULE_UNKNOWN", "Schedule not confirmed"));
            }
        }
        Action::Manage { shown, send } => {
            let id = vec![shown.id];
            let fresh = client
                .invoke(&rpc::GetScheduledMessages {
                    peer: peer.clone(),
                    id: id.clone(),
                })
                .await?;
            if !unchanged(&shown, &messages(fresh)?) {
                return Err(UiError::new(
                    "SCHEDULE_CHANGED",
                    "Scheduled message changed or disappeared",
                ));
            }
            check().await?;
            if send {
                client.invoke(&rpc::SendScheduledMessages { peer, id }).await?;
            } else {
                client.invoke(&rpc::DeleteScheduledMessages { peer, id }).await?;
            }
        }
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manage_requires_the_exact_displayed_message() {
        use tl::{Deserializable, Serializable};
        // Bare message: flags, flags2, id, peer, date, text.
        let mut bytes = vec![0; 8];
        bytes.extend(7i32.to_bytes());
        bytes.extend(tl::enums::Peer::User(tl::types::PeerUser { user_id: 3 }).to_bytes());
        bytes.extend(500i32.to_bytes());
        bytes.extend("x".repeat(121).to_bytes());
        let shown = tl::types::Message::from_bytes(&bytes).unwrap();
        let matches = |m: tl::types::Message| unchanged(&shown, &[m.into()]);
        assert!(matches(shown.clone()));
        assert!(!unchanged(&shown, &[]));
        assert!(!matches(tl::types::Message {
            message: format!("{}!", shown.message),
            ..shown.clone()
        }));
        assert!(!matches(tl::types::Message {
            media: Some(tl::enums::MessageMedia::Unsupported),
            ..shown.clone()
        }));
        assert!(!matches(tl::types::Message {
            edit_date: Some(1),
            ..shown.clone()
        }));
        assert!(!matches(tl::types::Message {
            date: 501,
            ..shown.clone()
        }));
        assert!(!matches(tl::types::Message { id: 8, ..shown.clone() }));
    }

    #[test]
    fn never_request_immediate_or_when_online() {
        assert!(!safe_date(110, 100));
        assert!(!safe_date(159, 100));
        assert!(safe_date(160, 100));
        assert!(!safe_date(i32::MAX - 1, 100));
        assert!(!safe_date(0, 100));
    }

    #[test]
    fn scheduled_request_preserves_entities_and_thread() {
        let req = request(tl::enums::InputPeer::PeerSelf, " **hello** ", Some(9), Some(7), 500).unwrap();
        assert_eq!(req.schedule_date, Some(500));
        assert_eq!(req.message, "hello");
        assert_eq!(req.entities.unwrap().len(), 1);
        let Some(tl::enums::InputReplyTo::Message(r)) = req.reply_to else {
            panic!()
        };
        assert_eq!((r.reply_to_msg_id, r.top_msg_id), (9, Some(7)));
        assert!(request(tl::enums::InputPeer::PeerSelf, " ", None, None, 500).is_err());
    }
}
