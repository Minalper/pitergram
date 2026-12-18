use grammers_client::tl::{self, functions::channels::CreateChannel};

pub(super) fn created(reply: tl::enums::Updates) -> Option<tl::types::Channel> {
    let chats = match reply {
        tl::enums::Updates::Updates(u) => u.chats,
        tl::enums::Updates::Combined(u) => u.chats,
        _ => return None,
    };
    let mut matches = chats.into_iter().filter_map(|chat| match chat {
        tl::enums::Chat::Channel(c)
            if c.creator && c.broadcast && !c.megagroup && !c.left && c.access_hash.is_some() =>
        {
            Some(c)
        }
        _ => None,
    });
    let channel = matches.next()?;
    matches.next().is_none().then_some(channel)
}

#[test]
fn opens_only_an_owned_broadcast_from_the_reply() {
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
    assert!(created(Updates::TooLong).is_none());
    assert!(created(reply(vec![Chat::Channel(other.clone())])).is_none());
    let result = created(reply(vec![Chat::Channel(other), Chat::Channel(channel)])).unwrap();
    assert_eq!(result.id, 123);
}

pub(super) fn request(title: &str, about: &str) -> Result<CreateChannel, &'static str> {
    let (title, about) = (title.trim(), about.trim());
    if title.is_empty() || title.chars().count() > 128 || title.contains(['\n', '\r']) {
        return Err("CHAT_TITLE_INVALID");
    }
    if about.chars().count() > 255 {
        return Err("CHAT_ABOUT_TOO_LONG");
    }
    Ok(CreateChannel {
        broadcast: true,
        megagroup: false,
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
fn private_broadcast_with_optional_description() {
    let r = request("  Новости  ", " News ").unwrap();
    assert!(r.broadcast && !r.megagroup && !r.forum && !r.for_import);
    assert!(r.geo_point.is_none() && r.address.is_none() && r.ttl_period.is_none());
    assert_eq!((r.title.as_str(), r.about.as_str()), ("Новости", "News"));
    assert!(request(" News ", "").unwrap().about.is_empty());
    assert!(request(" \n", "x").is_err());
    assert!(request(&"я".repeat(129), "").is_err());
    assert!(request("x", &"я".repeat(256)).is_err());
}
