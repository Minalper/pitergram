use grammers_client::tl::{self, functions::channels::CreateChannel};

pub(super) fn created(reply: tl::enums::Updates, group: bool) -> Option<tl::types::Channel> {
    let chats = match reply {
        tl::enums::Updates::Updates(u) => u.chats,
        tl::enums::Updates::Combined(u) => u.chats,
        _ => return None,
    };
    let mut matches = chats.into_iter().filter_map(|chat| match chat {
        tl::enums::Chat::Channel(c)
            if c.creator
                && c.megagroup == group
                && c.broadcast != group
                && !c.left
                && !c.min
                && c.access_hash.is_some() =>
        {
            Some(c)
        }
        _ => None,
    });
    let channel = matches.next()?;
    matches.next().is_none().then_some(channel)
}

#[test]
fn opens_only_one_owned_chat_of_the_requested_kind() {
    use tl::{
        Deserializable, Serializable,
        enums::{Chat, Updates},
    };
    // Bare channel: creator + broadcast + access hash, no optional metadata.
    let mut data = vec![];
    let mut sink = |b: &[u8]| data.extend_from_slice(b);
    (1u32 | 32 | 8192).serialize(&mut sink);
    0u32.serialize(&mut sink);
    123i64.serialize(&mut sink);
    456i64.serialize(&mut sink);
    String::from("News").serialize(&mut sink);
    tl::enums::ChatPhoto::Empty.serialize(&mut sink);
    0i32.serialize(&mut sink);
    let channel = tl::types::Channel::from_bytes(&data).unwrap();
    let mut other = channel.clone();
    other.creator = false;
    other.id = 789;
    let reply = |chats| {
        Updates::Updates(tl::types::Updates {
            updates: vec![],
            users: vec![],
            chats,
            date: 0,
            seq: 0,
        })
    };
    let mut group = channel.clone();
    group.id = 321;
    group.megagroup = true;
    group.broadcast = false;
    let both = || {
        reply(vec![
            Chat::Channel(group.clone()),
            Chat::Channel(channel.clone()),
        ])
    };
    assert!(created(Updates::TooLong, false).is_none());
    assert!(created(reply(vec![Chat::Channel(other)]), false).is_none());
    assert_eq!(created(both(), false).unwrap().id, 123);
    assert_eq!(created(both(), true).unwrap().id, 321);
    assert!(created(reply(vec![Chat::Channel(channel)]), true).is_none());
    assert!(created(reply(vec![Chat::Channel(group.clone()); 2]), true).is_none());
    group.access_hash = None;
    assert!(created(reply(vec![Chat::Channel(group)]), true).is_none());
}

pub(super) fn request(
    title: &str,
    about: &str,
    group: bool,
) -> Result<CreateChannel, &'static str> {
    let (title, about) = (title.trim(), about.trim());
    if title.is_empty() || title.chars().count() > 128 || title.contains(['\n', '\r']) {
        return Err("CHAT_TITLE_INVALID");
    }
    if about.chars().count() > 255 {
        return Err("CHAT_ABOUT_TOO_LONG");
    }
    Ok(CreateChannel {
        broadcast: !group,
        megagroup: group,
        for_import: false,
        forum: false,
        title: title.into(),
        about: about.into(),
        geo_point: None,
        address: None,
        ttl_period: None,
    })
}

#[test]
fn private_supergroup_uses_the_same_validation() {
    let r = request("  Команда  ", "", true).unwrap();
    assert!(r.megagroup && !r.broadcast && !r.forum && !r.for_import);
    assert!(r.geo_point.is_none() && r.address.is_none());
    assert_eq!(r.title, "Команда");
    assert!(request("  ", "", true).is_err());
    assert!(request("a\nb", "", true).is_err());
    assert!(request("x", &"я".repeat(256), true).is_err());
}

#[test]
fn private_broadcast_with_optional_description() {
    let r = request("  Новости  ", " News ", false).unwrap();
    assert!(r.broadcast && !r.megagroup && !r.forum && !r.for_import);
    assert!(r.geo_point.is_none() && r.address.is_none() && r.ttl_period.is_none());
    assert_eq!((r.title.as_str(), r.about.as_str()), ("Новости", "News"));
    assert!(request(" News ", "", false).unwrap().about.is_empty());
    assert!(request(" \n", "x", false).is_err());
    assert!(request(&"я".repeat(129), "", false).is_err());
    assert!(request("x", &"я".repeat(256), false).is_err());
}
