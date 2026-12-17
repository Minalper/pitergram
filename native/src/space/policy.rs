pub fn selectable(peer: i64) -> bool {
    // Never mirror Telegram sign-in codes or verification-service messages.
    !matches!(peer, 0 | 777000 | 42777)
}

pub fn include(peer: i64, id: i32, expected: i64, hidden: &[i32]) -> bool {
    selectable(peer) && peer == expected && id > 0 && !hidden.contains(&id)
}

pub fn allowed(action: &str, secondary: bool) -> bool {
    matches!(
        action,
        "select" | "delete" | "remove" | "pause" | "close" | "lock"
    ) || (!secondary && matches!(action, "add" | "refresh" | "clear-code" | "code"))
}

pub fn updates(peer: i64, paused: bool, changed: Option<i64>) -> bool {
    !paused && changed.is_none_or(|id| peer == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_deletes_survive_sync() {
        assert!(!include(3, 8, 3, &[2, 8]));
        assert!(include(3, 7, 3, &[2, 8]));
        assert!(!include(3, 7, 4, &[]));
        assert!(!include(3, 0, 3, &[]));
        assert!(!include(777000, 1, 777000, &[]));
    }

    #[test]
    fn secondary_cannot_manage_primary() {
        for a in ["open", "add", "clear-code", "refresh", "code", "send"] {
            assert!(!allowed(a, true));
        }
        for a in ["select", "delete", "remove", "pause", "close", "lock"] {
            assert!(allowed(a, true));
        }
        assert!(allowed("add", false));
    }

    #[test]
    fn no_updates_to_frozen_or_other_chats() {
        assert!(!updates(8, true, Some(8)));
        assert!(!updates(8, false, Some(7)));
        assert!(updates(8, false, None));
        assert!(updates(8, false, Some(8)));
    }
}
