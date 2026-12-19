//! Drafts: text typed in the composer and left unsent stays with its chat.
//! As in the WebView build they live on this computer only (never sent to
//! Telegram) and survive a restart: `native-drafts.json` next to the settings.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use crate::messages::Compose;
use crate::{AppWindow, with_app};

/// Typing is written to disk this long after the last keystroke.
const SAVE_AFTER: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Drafts {
    by_peer: HashMap<i64, String>,
    save_pending: bool,
    save_failed: bool,
    unavailable: bool,
}

thread_local! {
    static DRAFTS: RefCell<Drafts> = RefCell::new(Drafts::default());
}

/// Only after primary sign-in; the second code never opens these drafts.
pub fn load() {
    let mut drafts = Drafts::default();
    match crate::tg().load_drafts() {
        Ok(mut rows) => {
            rows.retain(|_, text| !text.trim().is_empty());
            drafts.by_peer = rows;
        }
        Err(err) => {
            drafts.unavailable = true;
            crate::menus::toast(crate::format::error(&err));
        }
    }
    DRAFTS.set(drafts);
}

/// The draft of a chat, empty when there is none.
pub fn get(peer: i64) -> String {
    DRAFTS.with(|drafts| drafts.borrow().by_peer.get(&peer).cloned().unwrap_or_default())
}

/// The draft as the chat list's one-line preview.
pub fn preview(peer: i64) -> Option<String> {
    DRAFTS.with(|drafts| {
        let drafts = drafts.borrow();
        let text = drafts.by_peer.get(&peer)?;
        Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
    })
}

/// Remembers (or, for blank text, drops) a draft. True when it changed.
pub fn set(peer: i64, text: &str) -> bool {
    let changed = DRAFTS.with(|drafts| {
        let mut drafts = drafts.borrow_mut();
        if text.trim().is_empty() {
            drafts.by_peer.remove(&peer).is_some()
        } else if drafts.by_peer.get(&peer).is_some_and(|old| old == text) {
            false
        } else {
            drafts.by_peer.insert(peer, text.to_owned());
            true
        }
    });
    if changed {
        save_soon();
    }
    changed
}

fn save_soon() {
    if crate::settings::dir().is_none() {
        return;
    }
    let start = DRAFTS.with(|drafts| {
        let mut drafts = drafts.borrow_mut();
        !std::mem::replace(&mut drafts.save_pending, true)
    });
    if start {
        slint::Timer::single_shot(SAVE_AFTER, write_now);
    }
}

/// Reset the timer flags too: an old callback must not save an empty map.
pub fn forget_all() {
    DRAFTS.set(Drafts { unavailable: true, ..Default::default() });
}

pub fn flush() -> bool {
    DRAFTS.with(|drafts| {
        let mut drafts = drafts.borrow_mut();
        if drafts.save_pending || drafts.save_failed {
            drafts.save_pending = false;
            drafts.save_failed = drafts.unavailable || crate::tg().save_drafts(&drafts.by_peer).is_err();
        }
        !drafts.save_failed
    })
}

fn write_now() {
    if !flush() {
        crate::menus::toast(oxigram_core::tr!("Could not save"));
    }
}

pub fn wire(window: &AppWindow) {
    // Every change of the composer lands here, typed or set by the program.
    window.on_composer_changed(|text| {
        // An edit shows the message's own text in the field: not a draft.
        let Some((Some(peer), editing)) = with_app(|app| (app.chat.filter(|_| app.thread.is_none()), matches!(app.compose, Compose::Edit(_)))) else {
            return;
        };
        if !editing {
            set(peer, text.as_str());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_discards_pending_callbacks_not_the_saved_file() {
        set(7, "private draft");
        DRAFTS.with(|d| d.borrow_mut().save_pending = true);
        forget_all();
        assert!(flush());
        assert_eq!(preview(7), None);
        assert!(get(7).is_empty());
    }

    #[test]
    fn blank_text_is_no_draft() {
        assert!(set(5, "привет"));
        assert!(!set(5, "привет"));
        assert_eq!(get(5), "привет");
        assert!(set(5, "  \n"));
        assert_eq!(get(5), "");
        assert!(!set(5, ""));
    }

    #[test]
    fn preview_is_one_line() {
        set(6, "раз\n два   три");
        assert_eq!(preview(6).as_deref(), Some("раз два три"));
        set(6, "");
        assert_eq!(preview(6), None);
    }
}
