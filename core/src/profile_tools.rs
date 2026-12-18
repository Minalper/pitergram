use crate::{
    chats::resolve_peer,
    error::UiError,
    tg::{Handles, Telegram},
};
use grammers_client::tl::{enums as en, functions as api, types};

async fn account(tg: &Telegram, owner: i64) -> Result<Handles, UiError> {
    let h = tg.handles().await?;
    if owner <= 0 || owner != h.owner || tg.is_locked() {
        return Err(UiError::new("SESSION_CHANGED", "account changed"));
    }
    Ok(h)
}

pub async fn blocked(
    tg: &Telegram,
    owner: i64,
    peer: i64,
    change: Option<bool>,
) -> Result<bool, UiError> {
    if peer <= 0 || peer == owner {
        return Err(UiError::new("PEER_UNKNOWN", "another user required"));
    }
    let h = account(tg, owner).await?;
    tg.check_chat(owner, peer).await?;
    let target = resolve_peer(&h, peer).await?;
    if let Some(block) = change {
        tg.check_chat(owner, peer).await?;
        let id = (&target).into();
        let ok = if block {
            h.client
                .invoke(&api::contacts::Block {
                    my_stories_from: false,
                    id,
                })
                .await?
        } else {
            h.client
                .invoke(&api::contacts::Unblock {
                    my_stories_from: false,
                    id,
                })
                .await?
        };
        if !ok {
            return Err(UiError::new("BLOCK_FAILED", "Telegram declined the change"));
        }
    }
    let en::users::UserFull::Full(full) = h
        .client
        .invoke(&api::users::GetFullUser {
            id: (&target).into(),
        })
        .await?;
    tg.check_chat(owner, peer).await?;
    let en::UserFull::Full(user) = full.full_user;
    if user.id != peer || change.is_some_and(|b| b != user.blocked) {
        return Err(UiError::new("BLOCK_FAILED", "block status not confirmed"));
    }
    Ok(user.blocked)
}

pub struct Palette {
    pub current: Option<i32>,
    pub colors: Vec<(i32, i32)>,
}

async fn own_color(h: &Handles) -> Result<types::PeerColor, UiError> {
    let me = h.client.get_me().await?;
    if let en::User::User(user) = me.raw
        && user.id == h.owner
    {
        match user.profile_color {
            None => {
                return Ok(types::PeerColor {
                    color: None,
                    background_emoji_id: None,
                });
            }
            Some(en::PeerColor::Color(color)) => return Ok(color),
            _ => {
                return Err(UiError::new(
                    "COLLECTIBLE_COLOR",
                    "collectible profile color",
                ));
            }
        }
    }
    Err(UiError::new("SESSION_CHANGED", "account changed"))
}

pub async fn palette(tg: &Telegram, owner: i64) -> Result<Palette, UiError> {
    let h = account(tg, owner).await?;
    let current = own_color(&h).await?.color;
    let en::help::PeerColors::Colors(list) = h
        .client
        .invoke(&api::help::GetPeerProfileColors { hash: 0 })
        .await?
    else {
        return Err(UiError::new("COLOR_UNAVAILABLE", "no profile colors"));
    };
    let colors = list
        .colors
        .into_iter()
        .filter_map(|en::help::PeerColorOption::Option(opt)| {
            if opt.hidden || opt.color_id < 0 {
                return None;
            }
            let rgb = match opt.colors.or(opt.dark_colors)? {
                en::help::PeerColorSet::PeerColorProfileSet(set) => {
                    *set.bg_colors.first().or(set.palette_colors.first())?
                }
                en::help::PeerColorSet::Set(set) => *set.colors.first()?,
            };
            Some((opt.color_id, rgb))
        })
        .collect();
    Ok(Palette { current, colors })
}

pub async fn set_color(tg: &Telegram, owner: i64, id: Option<i32>) -> Result<(), UiError> {
    let h = account(tg, owner).await?;
    let mut color = own_color(&h).await?;
    color.color = id;
    let color = (id.is_some() || color.background_emoji_id.is_some())
        .then_some(en::PeerColor::Color(color));
    if !std::sync::Arc::ptr_eq(&h.session, &account(tg, owner).await?.session) {
        return Err(UiError::new("SESSION_CHANGED", "account changed"));
    }
    if !h
        .client
        .invoke(&api::account::UpdateColor {
            for_profile: true,
            color,
        })
        .await?
        || own_color(&h).await?.color != id
    {
        return Err(UiError::new("COLOR_FAILED", "profile color not confirmed"));
    }
    Ok(())
}
