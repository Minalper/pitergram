//! Server-backed group management. Never resolve a confirmed target a second time by name.
use crate::{
    chats::{profile_chat, resolve_peer},
    error::UiError,
    store::session::SqliteSession,
    tg::{Handles, Telegram},
};
use grammers_client::{
    peer::{Peer, User},
    tl::{enums as en, functions as api, types as ty},
};
use grammers_session::types::{PeerKind, PeerRef};
use std::sync::{Arc, Weak};

type Result<T> = std::result::Result<T, UiError>;
fn denied() -> UiError {
    UiError::new("CHAT_ADMIN_REQUIRED", "Group or permissions changed")
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Admin(bool),
    Member,
    Banned,
    Restricted,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Moderation {
    Remove,
    Ban,
    Unban,
    Promote,
    Demote,
}
use Moderation::*;
#[derive(Default)]
pub struct Rights {
    pub invite: bool,
    pub link: bool,
    pub edit: bool,
    pub ban: bool,
    pub appoint: bool,
}
impl Rights {
    fn allows(&self, id: i64, owner: i64, role: Role, op: Moderation) -> bool {
        id > 0
            && id != owner
            && match op {
                Remove | Ban => self.ban && role == Role::Member,
                Unban => self.ban && role == Role::Banned,
                Promote => self.appoint && role == Role::Member,
                Demote => self.appoint && role == Role::Admin(true),
            }
    }
}

pub struct Member {
    pub label: String,
    pub role: Role,
    target: Option<PeerRef>,
}
pub struct Invite {
    session: Weak<SqliteSession>,
    peer: i64,
    pub label: String,
    target: PeerRef,
}
pub enum Action {
    Invite(Invite),
    Moderate(usize, Moderation),
    Title(String),
    About(String),
    ToggleInvites,
    TogglePins,
    Link,
}
pub struct Group {
    owner: i64,
    peer: i64,
    session: Weak<SqliteSession>,
    target: PeerRef,
    pub title: String,
    pub about: String,
    pub rights: Rights,
    pub members: Vec<Member>,
    pub more: bool,
    pub hidden: bool,
    defaults: Option<ty::ChatBannedRights>,
}
fn participant(p: en::ChannelParticipant) -> Option<(i64, Role)> {
    use en::ChannelParticipant::*;
    Some(match p {
        Creator(v) => (v.user_id, Role::Owner),
        Admin(v) => (v.user_id, Role::Admin(v.can_edit)),
        Participant(v) => (v.user_id, Role::Member),
        ParticipantSelf(v) => (v.user_id, Role::Member),
        Banned(v) => {
            let en::Peer::User(u) = v.peer else {
                return None;
            };
            let en::ChatBannedRights::Rights(r) = v.banned_rights;
            (
                u.user_id,
                if r.view_messages {
                    Role::Banned
                } else {
                    Role::Restricted
                },
            )
        }
        Left(_) => return None,
    })
}
fn label(u: &User) -> String {
    let name = u.full_name();
    let handle = u.username().map(|s| format!(" @{s}")).unwrap_or_default();
    format!(
        "{}{} · {}",
        name.trim(),
        handle,
        u.id().bare_id().unwrap_or_default()
    )
}
const PAGE: i32 = 50;
impl Group {
    pub fn supergroup(&self) -> bool {
        self.target.id.kind() == PeerKind::Channel
    }
    pub fn permissions(&self) -> Option<(bool, bool)> {
        self.defaults
            .as_ref()
            .filter(|_| self.rights.ban)
            .map(|r| (!r.invite_users, !r.pin_messages))
    }
    pub fn can(&self, index: usize, op: Moderation) -> bool {
        let Some(m) = self.members.get(index) else {
            return false;
        };
        let Some(id) = m.target.and_then(|t| t.id.bare_id()) else {
            return false;
        };
        (op != Promote || !self.supergroup() || self.rights.link)
            && (self.supergroup() || !matches!(op, Ban | Unban))
            && self.rights.allows(id, self.owner, m.role, op)
    }
    async fn handles(&self, tg: &Telegram) -> Result<Handles> {
        let h = tg.chat_handles(self.peer).await?;
        if tg.is_locked()
            || self.owner != h.owner
            || !self.session.ptr_eq(&Arc::downgrade(&h.session))
        {
            return Err(denied());
        }
        Ok(h)
    }
    pub async fn load(
        tg: &Telegram,
        owner: i64,
        peer: i64,
        q: &str,
        kicked: bool,
        page: i32,
    ) -> Result<Self> {
        let mut group = Self::fetch(tg, owner, peer).await?;
        if group.hidden && !kicked {
            return Ok(group);
        }
        let q = q.trim().trim_start_matches('@');
        if !group.supergroup() {
            let needle = q.to_lowercase();
            group
                .members
                .retain(|m| m.label.to_lowercase().contains(&needle));
        } else {
            let h = group.handles(tg).await?;
            let filter = if kicked {
                if !group.rights.ban {
                    return Err(denied());
                }
                ty::ChannelParticipantsKicked { q: q.into() }.into()
            } else if q.is_empty() {
                en::ChannelParticipantsFilter::ChannelParticipantsRecent
            } else {
                ty::ChannelParticipantsSearch { q: q.into() }.into()
            };
            let offset = page.max(0).checked_mul(PAGE).ok_or_else(denied)?;
            let en::channels::ChannelParticipants::Participants(list) = h
                .client
                .invoke(&api::channels::GetParticipants {
                    channel: group.target.into(),
                    filter,
                    offset,
                    limit: PAGE,
                    hash: 0,
                })
                .await?
            else {
                return Err(denied());
            };
            group.more = list.participants.len() == PAGE as usize
                && list.count > offset.saturating_add(PAGE);
            group
                .fill(
                    &h,
                    list.users,
                    list.participants.into_iter().filter_map(participant),
                )
                .await;
        }
        Ok(group)
    }
    async fn fill(
        &mut self,
        h: &Handles,
        users: Vec<en::User>,
        roles: impl Iterator<Item = (i64, Role)>,
    ) {
        let mut users: std::collections::HashMap<_, _> =
            users.into_iter().map(|u| (u.id(), u)).collect();
        for (id, role) in roles {
            let Some(raw) = users.remove(&id) else {
                continue;
            };
            let user = User::from_raw(&h.client, raw);
            let target = if user.deleted() || user.is_self() || id == self.owner {
                None
            } else {
                user.to_ref().await.ok().flatten()
            };
            self.members.push(Member {
                label: label(&user),
                role,
                target,
            });
        }
    }
    async fn fetch(tg: &Telegram, owner: i64, peer: i64) -> Result<Self> {
        let h = tg.chat_handles(peer).await?;
        if owner != h.owner || tg.is_locked() {
            return Err(denied());
        }
        let target = resolve_peer(&h, peer).await?;
        let en::messages::ChatFull::Full(full) = match target.id.kind() {
            PeerKind::Chat => {
                h.client
                    .invoke(&api::messages::GetFullChat {
                        chat_id: target.id.bare_id().ok_or_else(denied)?,
                    })
                    .await?
            }
            PeerKind::Channel => {
                h.client
                    .invoke(&api::channels::GetFullChannel {
                        channel: target.into(),
                    })
                    .await?
            }
            _ => return Err(denied()),
        };
        let Peer::Group(chat) = profile_chat(&h.client, full.chats, target.id)? else {
            return Err(denied());
        };
        let (title, creator, admin, defaults, restricted) = match chat.raw {
            en::Chat::Chat(c) if !c.left && !c.deactivated && c.migrated_to.is_none() => (
                c.title,
                c.creator,
                c.admin_rights,
                c.default_banned_rights,
                None,
            ),
            en::Chat::Channel(c) if !c.left && c.megagroup && !c.broadcast && !c.min => (
                c.title,
                c.creator,
                c.admin_rights,
                c.default_banned_rights,
                c.banned_rights,
            ),
            _ => return Err(denied()),
        };
        let admin = admin.map(|en::ChatAdminRights::Rights(r)| r);
        let defaults = defaults.map(|en::ChatBannedRights::Rights(r)| r);
        let link = creator || admin.as_ref().is_some_and(|r| r.invite_users);
        let rights = Rights {
            invite: link
                || (admin.is_none()
                    && defaults.as_ref().is_some_and(|r| !r.invite_users)
                    && !matches!(restricted,Some(en::ChatBannedRights::Rights(r)) if r.invite_users||r.view_messages)),
            link,
            edit: creator || admin.as_ref().is_some_and(|r| r.change_info),
            ban: creator || admin.as_ref().is_some_and(|r| r.ban_users),
            appoint: creator
                || (target.id.kind() == PeerKind::Channel
                    && admin.as_ref().is_some_and(|r| r.add_admins)),
        };
        let mut group = Group {
            owner,
            peer,
            session: Arc::downgrade(&h.session),
            target,
            title,
            rights,
            defaults,
            about: String::new(),
            members: vec![],
            more: false,
            hidden: false,
        };
        match full.full_chat {
            en::ChatFull::Full(c) if !group.supergroup() => {
                group.about = c.about;
                let en::ChatParticipants::Participants(list) = c.participants else {
                    return Err(denied());
                };
                group
                    .fill(
                        &h,
                        full.users,
                        list.participants.into_iter().map(|p| {
                            (
                                p.user_id(),
                                match p {
                                    en::ChatParticipant::Creator(_) => Role::Owner,
                                    en::ChatParticipant::Admin(_) => Role::Admin(creator),
                                    _ => Role::Member,
                                },
                            )
                        }),
                    )
                    .await;
            }
            en::ChatFull::ChannelFull(c) if group.supergroup() => {
                group.about = c.about;
                group.hidden = !c.can_view_participants && c.participants_hidden;
            }
            _ => return Err(denied()),
        }
        Ok(group)
    }
    pub async fn lookup(&self, tg: &Telegram, input: &str) -> Result<Invite> {
        let name = input.trim();
        let name = name.strip_prefix('@').unwrap_or(name);
        let invalid = || UiError::new("USERNAME_INVALID", "Expected a person's username");
        if !self.rights.invite
            || !(1..=32).contains(&name.len())
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(invalid());
        }
        let h = self.handles(tg).await?;
        let Some(Peer::User(u)) = h.client.resolve_username(name).await? else {
            return Err(invalid());
        };
        if u.is_bot() || u.deleted() || u.is_self() || u.id().bare_id() == Some(self.owner) {
            return Err(invalid());
        }
        let target = u
            .to_ref()
            .await
            .map_err(UiError::internal)?
            .ok_or_else(invalid)?;
        Ok(Invite {
            session: self.session.clone(),
            peer: self.peer,
            label: label(&u),
            target,
        })
    }

    pub async fn apply(&self, tg: &Telegram, action: Action) -> Result<Option<String>> {
        self.handles(tg).await?;
        let fresh = Self::fetch(tg, self.owner, self.peer).await?;
        let h = self.handles(tg).await?;
        let target = fresh.target;
        if fresh.title != self.title || fresh.supergroup() != self.supergroup() {
            return Err(denied());
        }
        let peer = target.into();
        let channel = || en::InputChannel::from(target);
        let chat_id = target.id.bare_id().ok_or_else(denied)?;
        let client = &h.client;
        match action {
            Action::Moderate(index, op) if self.can(index, op) => {
                let user = self.members[index].target.ok_or_else(denied)?;
                let id = user.id.bare_id().ok_or_else(denied)?;
                let role = if self.supergroup() {
                    let en::channels::ChannelParticipant::Participant(p) = client
                        .invoke(&api::channels::GetParticipant {
                            channel: channel(),
                            participant: user.into(),
                        })
                        .await?;
                    participant(p.participant)
                        .filter(|(actual, _)| *actual == id)
                        .ok_or_else(denied)?
                        .1
                } else {
                    fresh
                        .members
                        .iter()
                        .find(|m| m.target.is_some_and(|t| t.id == user.id))
                        .ok_or_else(denied)?
                        .role
                };
                if !fresh.rights.allows(id, self.owner, role, op)
                    || (op == Promote && self.supergroup() && !fresh.rights.link)
                {
                    return Err(denied());
                }
                let client = self.handles(tg).await?.client;
                match op {
                    Remove => client.kick_participant(target, user).await?,
                    Ban | Unban => {
                        client
                            .set_banned_rights(target, user)
                            .view_messages(op == Unban)
                            .await?
                    }
                    Promote | Demote if self.supergroup() => {
                        client
                            .set_admin_rights(target, user)
                            .invite_users(op == Promote)
                            .await?
                    }
                    Promote | Demote => {
                        if !client
                            .invoke(&api::messages::EditChatAdmin {
                                chat_id,
                                user_id: user.into(),
                                is_admin: op == Promote,
                            })
                            .await?
                        {
                            return Err(denied());
                        }
                    }
                }
            }
            Action::Invite(invite)
                if fresh.rights.invite
                    && invite.session.ptr_eq(&self.session)
                    && invite.peer == self.peer
                    && invite.target.id.bare_id() != Some(self.owner) =>
            {
                let user_id = invite.target.into();
                let en::messages::InvitedUsers::Users(result) = if self.supergroup() {
                    client
                        .invoke(&api::channels::InviteToChannel {
                            channel: channel(),
                            users: vec![user_id],
                        })
                        .await?
                } else {
                    client
                        .invoke(&api::messages::AddChatUser {
                            chat_id,
                            user_id,
                            fwd_limit: 0,
                        })
                        .await?
                };
                if !result.missing_invitees.is_empty() {
                    return Err(UiError::new(
                        "INVITE_FAILED",
                        "Telegram did not add this user",
                    ));
                }
            }
            Action::Title(title)
                if fresh.rights.edit
                    && !title.trim().is_empty()
                    && title.chars().count() <= 128 =>
            {
                if self.supergroup() {
                    client
                        .invoke(&api::channels::EditTitle {
                            channel: channel(),
                            title,
                        })
                        .await?;
                } else {
                    client
                        .invoke(&api::messages::EditChatTitle { chat_id, title })
                        .await?;
                }
            }
            Action::About(about)
                if fresh.rights.edit
                    && self.about == fresh.about
                    && about.chars().count() <= 255 =>
            {
                if !client
                    .invoke(&api::messages::EditChatAbout { peer, about })
                    .await?
                {
                    return Err(denied());
                }
            }
            Action::ToggleInvites | Action::TogglePins
                if fresh.rights.ban && fresh.defaults == self.defaults =>
            {
                let mut r = fresh.defaults.ok_or_else(denied)?;
                if matches!(action, Action::ToggleInvites) {
                    r.invite_users = !r.invite_users
                } else {
                    r.pin_messages = !r.pin_messages
                }
                client
                    .invoke(&api::messages::EditChatDefaultBannedRights {
                        peer,
                        banned_rights: r.into(),
                    })
                    .await?;
            }
            Action::Link if fresh.rights.link => {
                let link = client
                    .invoke(&api::messages::ExportChatInvite {
                        peer,
                        legacy_revoke_permanent: false,
                        request_needed: false,
                        expire_date: None,
                        usage_limit: Some(1),
                        title: None,
                        subscription_pricing: None,
                    })
                    .await?;
                if let en::ExportedChatInvite::ChatInviteExported(link) = link
                    && !link.revoked
                    && link.usage_limit == Some(1)
                    && link.admin_id == self.owner
                    && !link.link.is_empty()
                {
                    return Ok(Some(link.link));
                }
                return Err(denied());
            }
            _ => return Err(denied()),
        }
        Ok(None)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn moderation_requires_matching_target_and_rights() {
        let all = Rights {
            ban: true,
            appoint: true,
            ..Default::default()
        };
        assert!(all.allows(2, 1, Role::Member, Ban));
        assert!(all.allows(2, 1, Role::Banned, Unban));
        assert!(all.allows(2, 1, Role::Admin(true), Demote));
        for action in [Remove, Ban, Unban, Promote, Demote] {
            assert!(!all.allows(1, 1, Role::Member, action));
            assert!(!all.allows(2, 1, Role::Owner, action));
            assert!(!all.allows(2, 1, Role::Admin(false), action));
            assert!(!Rights::default().allows(2, 1, Role::Member, action));
        }
        assert!(!all.allows(2, 1, Role::Member, Unban));
        assert!(!all.allows(2, 1, Role::Admin(true), Ban));
    }
}
