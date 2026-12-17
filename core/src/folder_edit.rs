use super::tl;
use tl::enums::{DialogFilter as Filter, InputPeer};
use tl::types::DialogFilter;

fn title(name: &str) -> Result<tl::enums::TextWithEntities, &'static str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 12 || name.chars().any(char::is_control) {
        return Err("FILTER_TITLE_INVALID");
    }
    Ok(tl::types::TextWithEntities {
        text: name.into(),
        entities: vec![],
    }
    .into())
}

pub(super) fn create(
    filters: &[Filter],
    name: &str,
    [contacts, non_contacts, groups, broadcasts, bots]: [bool; 5],
    peer: Option<InputPeer>,
) -> Result<DialogFilter, &'static str> {
    let id = (2..=255)
        .find(|&id| {
            !filters.iter().any(|item| match item {
                Filter::Filter(f) => f.id == id,
                Filter::Chatlist(f) => f.id == id,
                Filter::Default => false,
            })
        })
        .ok_or("FILTERS_TOO_MUCH")?;
    validate(DialogFilter {
        id,
        title: title(name)?,
        contacts,
        non_contacts,
        groups,
        broadcasts,
        bots,
        exclude_muted: false,
        exclude_read: false,
        exclude_archived: false,
        title_noanimate: false,
        color: None,
        emoticon: None,
        pinned_peers: vec![],
        include_peers: peer.into_iter().collect(),
        exclude_peers: vec![],
    })
}

fn validate(f: DialogFilter) -> Result<DialogFilter, &'static str> {
    if !(f.contacts || f.non_contacts || f.groups || f.broadcasts || f.bots)
        && f.include_peers.is_empty()
        && f.pinned_peers.is_empty()
    {
        return Err("FILTER_INCLUDE_EMPTY");
    }
    Ok(f)
}

// Telegram replaces the entire filter. Detect stale tabs without retaining a second peer list.
pub(super) fn revision(f: &DialogFilter) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    use tl::Serializable;
    let mut h = DefaultHasher::new();
    f.serialize(&mut |bytes| h.write(bytes));
    h.finish()
}

pub(super) fn checked(
    filters: Vec<Filter>,
    id: i32,
    rev: u64,
) -> Result<DialogFilter, &'static str> {
    filters
        .into_iter()
        .find_map(|item| match item {
            Filter::Filter(f) if id >= 2 && f.id == id && revision(&f) == rev => Some(f),
            _ => None,
        })
        .ok_or("FILTER_CHANGED")
}

pub(super) fn rename(mut f: DialogFilter, name: &str) -> Result<DialogFilter, &'static str> {
    let tl::enums::TextWithEntities::Entities(old) = &f.title;
    if !old.entities.is_empty() {
        return Err("FILTER_FORMATTED");
    }
    f.title = title(name)?;
    Ok(f)
}

pub(super) fn pin(
    mut f: DialogFilter,
    peer: InputPeer,
    pinned: bool,
    matches: impl Fn(&InputPeer) -> bool,
) -> Result<DialogFilter, &'static str> {
    if !matches(&peer)
        || f.pinned_peers.iter().any(&matches) == pinned
        || f.exclude_peers.iter().any(&matches)
    {
        return Err("FILTER_CHANGED");
    }
    if pinned {
        f.include_peers.retain(|p| !matches(p));
        f.pinned_peers.insert(0, peer);
    } else {
        f.pinned_peers.retain(|p| !matches(p));
        // A pin can be the only reason the chat is in the folder.
        if !f.include_peers.iter().any(matches) {
            f.include_peers.push(peer);
        }
    }
    validate(f)
}

pub(super) fn membership(
    mut f: DialogFilter,
    peer: InputPeer,
    add: bool,
    matches: impl Fn(&InputPeer) -> bool,
) -> Result<DialogFilter, &'static str> {
    if add {
        f.exclude_peers.retain(|p| !matches(p));
        if !f.pinned_peers.iter().chain(&f.include_peers).any(matches) {
            f.include_peers.push(peer);
        }
    } else {
        f.pinned_peers.retain(|p| !matches(p));
        f.include_peers.retain(|p| !matches(p));
        if (f.contacts || f.non_contacts || f.groups || f.broadcasts || f.bots)
            && !f.exclude_peers.iter().any(matches)
        {
            f.exclude_peers.push(peer);
        }
    }
    validate(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_and_shared_filters_cannot_be_deleted_or_changed() {
        let f = create(&[], "Work", [true; 5], None).unwrap();
        let rev = revision(&f);
        assert!(checked(vec![Filter::Default], 2, rev).is_err());
        assert!(checked(vec![Filter::Filter(f.clone())], 2, rev).is_ok());
        let mut changed = f;
        changed.color = Some(3);
        assert!(checked(vec![Filter::Filter(changed)], 2, rev).is_err());
    }
    #[test]
    fn membership_preserves_pins_entities_and_rules() {
        let mut f = create(&[], "Work", [true; 5], None).unwrap();
        f.exclude_read = true;
        let tl::enums::TextWithEntities::Entities(t) = &mut f.title;
        t.entities.push(
            tl::types::MessageEntityBold {
                offset: 0,
                length: 4,
            }
            .into(),
        );
        let peer = InputPeer::PeerSelf;
        f.pinned_peers.push(peer.clone());
        let mine = |p: &InputPeer| p == &peer;
        assert_eq!(membership(f.clone(), peer.clone(), true, mine).unwrap(), f);
        let removed = membership(f.clone(), peer.clone(), false, mine).unwrap();
        assert!(removed.pinned_peers.is_empty());
        assert_eq!(removed.exclude_peers, vec![peer.clone()]);
        let added = membership(removed, peer.clone(), true, mine).unwrap();
        assert!(added.exclude_peers.is_empty() && added.exclude_read);
        assert_eq!(added.title, f.title);
        assert!(rename(f, "New").is_err());
        let plain = create(&[], "Old", [false; 5], Some(peer.clone())).unwrap();
        assert_eq!(
            rename(plain.clone(), "New").unwrap().title,
            title("New").unwrap()
        );
        assert!(membership(plain, peer.clone(), false, mine).is_err());
    }
    #[test]
    fn folder_pin_moves_only_the_target_and_unpin_keeps_membership() {
        let chat = |chat_id| InputPeer::Chat(tl::types::InputPeerChat { chat_id });
        let mine = |p: &InputPeer| p == &InputPeer::PeerSelf;
        let mut f = create(&[], "Work", [true; 5], None).unwrap();
        f.exclude_read = true;
        f.exclude_peers = vec![chat(9)];
        f.pinned_peers = vec![chat(1), chat(2)];
        f.include_peers = vec![chat(3), InputPeer::PeerSelf];
        let pinned = pin(f.clone(), InputPeer::PeerSelf, true, mine).unwrap();
        assert_eq!(pinned.pinned_peers, [InputPeer::PeerSelf, chat(1), chat(2)]);
        assert_eq!(pinned.include_peers, [chat(3)]);
        assert!(pin(pinned.clone(), InputPeer::PeerSelf, true, mine).is_err());
        assert_eq!(pin(pinned, InputPeer::PeerSelf, false, mine).unwrap(), f);
        f.include_peers.pop();
        assert!(pin(f.clone(), chat(8), true, mine).is_err());
        assert!(pin(f.clone(), InputPeer::PeerSelf, false, mine).is_err());
        assert!(pin(f.clone(), InputPeer::PeerSelf, true, mine).is_ok());
        f.exclude_peers.push(InputPeer::PeerSelf);
        assert!(pin(f, InputPeer::PeerSelf, true, mine).is_err());
    }
    #[test]
    fn create_skips_shared_ids_and_rejects_empty() {
        let shared = Filter::Chatlist(tl::types::DialogFilterChatlist {
            id: 2,
            has_my_invites: false,
            title_noanimate: false,
            title: title("Shared").unwrap(),
            emoticon: None,
            color: None,
            pinned_peers: vec![],
            include_peers: vec![],
        });
        assert!(checked(vec![shared.clone()], 2, 0).is_err());
        assert!(create(&[], "  ", [true; 5], None).is_err());
        assert!(create(&[], "1234567890123", [true; 5], None).is_err());
        assert!(create(&[], "Work", [false; 5], None).is_err());
        let f = create(
            &[shared],
            " Work ",
            [false, false, true, false, false],
            None,
        )
        .unwrap();
        assert_eq!(f.id, 3);
        assert!(f.groups && !f.contacts);
        assert_eq!(f.title, title("Work").unwrap());
    }
}
