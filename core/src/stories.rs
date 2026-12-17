//! Active feed only. Never put story media in the message cache.
mod limits;
use crate::{store::session::SqliteSession, tg::Telegram};
use grammers_client::{
    Client,
    media::{Downloadable, Media},
    tl::{self, enums as e, functions::stories as rpc},
};
use std::sync::{Arc, Weak};

#[derive(Clone)]
pub struct Story {
    session: Weak<SqliteSession>,
    peer: e::InputPeer,
    pub author: String,
    pub id: i32,
    pub expires: i64,
    pub unread: bool,
}

pub struct Content {
    pub caption: String,
    pub video: bool,
    pub bytes: Vec<u8>,
    pub expires: i64,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub async fn list(tg: &Telegram) -> Option<Vec<Story>> {
    let h = tg.handles().await.ok()?;
    let e::stories::AllStories::Stories(feed) = h
        .client
        .invoke(&rpc::GetAllStories {
            next: false,
            hidden: false,
            state: None,
        })
        .await
        .ok()?
    else {
        return None;
    };
    let mut rows = Vec::new();
    // shortcut: first feed page only; add state pagination for larger feeds.
    for e::PeerStories::Stories(group) in feed.peer_stories {
        let owner = match group.peer {
            e::Peer::User(p) => feed.users.iter().find_map(|u| {
                let e::User::User(u) = u else { return None };
                if u.id != p.user_id || u.deleted || u.min || u.restricted {
                    return None;
                }
                let peer = if u.is_self {
                    e::InputPeer::PeerSelf
                } else {
                    tl::types::InputPeerUser {
                        user_id: u.id,
                        access_hash: u.access_hash?,
                    }
                    .into()
                };
                let name = format!(
                    "{} {}",
                    u.first_name.as_deref().unwrap_or_default(),
                    u.last_name.as_deref().unwrap_or_default()
                );
                Some((peer, name.trim().to_owned()))
            }),
            e::Peer::Channel(p) => feed.chats.iter().find_map(|c| {
                let e::Chat::Channel(c) = c else { return None };
                if c.id != p.channel_id || c.min || c.restricted {
                    return None;
                }
                Some((
                    tl::types::InputPeerChannel {
                        channel_id: c.id,
                        access_hash: c.access_hash?,
                    }
                    .into(),
                    c.title.clone(),
                ))
            }),
            _ => None,
        };
        let Some((peer, author)) = owner else {
            continue;
        };
        for item in group.stories {
            let (id, expires) = match item {
                e::StoryItem::Item(i) => (i.id, i.expire_date as i64),
                e::StoryItem::Skipped(i) if !i.live => (i.id, i.expire_date as i64),
                _ => continue,
            };
            if id <= 0 || expires <= now() {
                continue;
            }
            rows.push(Story {
                session: Arc::downgrade(&h.session),
                peer: peer.clone(),
                author: author.clone(),
                id,
                expires,
                unread: id > group.max_read_id.unwrap_or_default(),
            });
            if rows.len() == 128 {
                return Some(rows);
            }
        }
    }
    Some(rows)
}

impl Story {
    async fn client(&self, tg: &Telegram) -> Option<Client> {
        let h = tg.handles().await.ok()?;
        (Arc::ptr_eq(&h.session, &self.session.upgrade()?)
            && !tg.is_locked()
            && self.expires > now())
        .then_some(h.client)
    }

    pub async fn load(&self, tg: &Telegram) -> Option<Content> {
        let client = self.client(tg).await?;
        // Revalidate access on every open, including skipped feed items.
        let e::stories::Stories::Stories(mut result) = client
            .invoke(&rpc::GetStoriesById {
                peer: self.peer.clone(),
                id: vec![self.id],
            })
            .await
            .ok()?;
        let e::StoryItem::Item(item) = result.stories.pop()? else {
            return None;
        };
        let expires = self.expires.min(item.expire_date as i64);
        if item.id != self.id || expires <= now() {
            return None;
        }
        let (bytes, video) = match &item.media {
            e::MessageMedia::Photo(photo) => {
                let source = crate::media::photo_thumbnail(photo.photo.as_ref()?)?;
                (download(&client, &source, None).await?, false)
            }
            e::MessageMedia::Document(doc) => {
                let e::Document::Document(d) = doc.document.as_ref()? else {
                    return None;
                };
                let size = usize::try_from(d.size).ok()?;
                if d.mime_type != "video/mp4" || !(1..=limits::VIDEO).contains(&size) {
                    return None;
                }
                let media = Media::from_raw(item.media)?;
                (download(&client, &media, Some(size)).await?, true)
            }
            _ => return None,
        };
        self.client(tg).await?;
        (expires > now()).then_some(Content {
            caption: item.caption.unwrap_or_default(),
            video,
            bytes,
            expires,
        })
    }

    pub async fn mark(&self, tg: &Telegram) -> Option<()> {
        let client = self.client(tg).await?;
        if !matches!(self.peer, e::InputPeer::PeerSelf)
            && !client
                .invoke(&rpc::IncrementStoryViews {
                    peer: self.peer.clone(),
                    id: vec![self.id],
                })
                .await
                .ok()?
        {
            return None;
        }
        if self.unread {
            self.client(tg)
                .await?
                .invoke(&rpc::ReadStories {
                    peer: self.peer.clone(),
                    max_id: self.id,
                })
                .await
                .ok()?;
        }
        Some(())
    }
}

async fn download(
    client: &Client,
    source: &impl Downloadable,
    size: Option<usize>,
) -> Option<Vec<u8>> {
    let limit = size.unwrap_or(limits::PHOTO);
    let mut bytes = Vec::with_capacity(size.unwrap_or(0));
    let mut iter = client.iter_download(source);
    while let Some(chunk) = iter.next().await.ok()? {
        if chunk.len() > limit - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    limits::allowed(bytes.len(), size).then_some(bytes)
}
