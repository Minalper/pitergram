//! Local access control. A protected peer is never previewable, even while open.
mod policy;
use crate::{AppWindow, menus, notify, passcode, run, tg, ui, with_app};
use oxigram_core::tr;
use std::{cell::Cell, sync::RwLock};

static POLICY: RwLock<policy::Policy> = RwLock::new(policy::Policy(None));

pub fn preview(peer: Option<i64>) -> bool {
    POLICY.read().is_ok_and(|p| p.allows(peer))
}

pub fn protected(peer: i64) -> bool {
    !preview(Some(peer))
}

pub fn install(ids: Option<Vec<i64>>) {
    POLICY.write().unwrap().0 = ids.map(|ids| ids.into_iter().collect());
    notify::invalidate();
}

#[derive(Clone, Copy)]
pub enum Action {
    Open(Option<i32>, bool),
    Thread(i64, i32, i32),
    Set,
    Remove,
}
use Action::*;
thread_local! {
    static PENDING: Cell<Option<(i64, Action)>> = const { Cell::new(None) };
}

pub fn clear(w: &AppWindow) {
    PENDING.set(None);
    w.set_chat_password_mode(Default::default());
    w.set_chat_password_error(Default::default());
    w.set_chat_password_busy(false);
}

fn ready(w: &AppWindow) -> bool {
    w.get_stage() == "ready"
        && !w.get_space_open()
        && !w.get_streaming()
        && !tg().is_locked()
        && POLICY.read().is_ok_and(|p| p.0.is_some())
}

pub fn leave() {
    if with_app(|a| a.chat.is_some_and(protected)) == Some(true)
        && let Some(w) = ui()
    {
        w.invoke_close_chat();
    }
}

pub fn request(peer: i64, action: Action) {
    let Some(w) = ui().filter(ready) else { return };
    if PENDING.get().is_some() || w.get_passcode_busy() {
        return;
    }
    if matches!(action, Open(..) | Thread(..)) {
        if with_app(|a| a.chat) == Some(Some(peer)) {
            open(peer, action);
            return;
        }
        leave();
        if !protected(peer) {
            open(peer, action);
            return;
        }
    }
    if !tg().passcode_on() {
        menus::toast(tr!("Turn on the main passcode in Settings first."));
        return;
    }
    PENDING.set(Some((peer, action)));
    w.set_chat_password_mode(
        match action {
            Set => "set",
            Remove => "remove",
            _ => "unlock",
        }
        .into(),
    );
}

fn open(peer: i64, action: Action) {
    match action {
        Open(target, record) => crate::open_chat_internal(peer, target, record),
        Thread(channel, post, thread) => crate::open_thread(channel, post, peer, thread),
        _ => unreachable!(),
    }
}

pub fn wire(window: &AppWindow) {
    window.on_manage_chat_password(|| {
        if let Some(peer) = with_app(|a| a.chat).flatten() {
            request(peer, if protected(peer) { Remove } else { Set });
        }
    });
    window.on_cancel_chat_password(|| {
        if let Some(w) = ui().filter(|w| !w.get_chat_password_busy()) {
            clear(&w);
            w.invoke_focus_keys();
        }
    });
    window.on_submit_chat_password(|password, repeat| {
        let Some(w) = ui().filter(ready) else { return };
        let Some((peer, action)) = PENDING.get() else {
            return;
        };
        if w.get_chat_password_busy() || !tg().passcode_on() {
            return;
        }
        if matches!(action, Set) && password != repeat {
            w.set_chat_password_error(tr!("The codes do not match").into());
            return;
        }
        let Some((owner, epoch)) = with_app(|a| (a.me_id, a.dialogs_epoch)) else {
            return;
        };
        w.set_chat_password_busy(true);
        w.set_chat_password_error(Default::default());
        // Suppress queued notifications before the backend commits enrollment.
        if matches!(action, Set) {
            POLICY.write().unwrap().0.as_mut().unwrap().insert(peer);
            notify::invalidate();
        }
        run(
            async move {
                match action {
                    Set => tg().set_chat_password(owner, peer, &password).await,
                    Remove => tg().remove_chat_password(owner, peer, &password).await,
                    _ => tg().unlock_chat(owner, peer, &password).await,
                }
            },
            move |result| {
                let Some(w) = ui() else { return };
                if with_app(|a| (a.me_id, a.dialogs_epoch)) != Some((owner, epoch))
                    || PENDING.get().is_none()
                {
                    if result.is_ok() && matches!(action, Open(..) | Thread(..)) {
                        tg().lock_chats();
                    }
                    return;
                }
                w.set_chat_password_busy(false);
                if let Err(err) = result {
                    if matches!(
                        err.code.as_str(),
                        "CHAT_PASSWORD_SET" | "CHAT_PASSWORD_DAMAGED" | "CHAT_PASSWORD_NONE"
                    ) {
                        // The registry disagrees with the UI: never fall back to an unguarded chat.
                        passcode::lock_now();
                        return;
                    }
                    if matches!(action, Set) {
                        POLICY.write().unwrap().0.as_mut().unwrap().remove(&peer);
                    }
                    let text = match err.code.as_str() {
                        "CHAT_PASSWORD_SAME" => {
                            tr!("Choose a password different from your main passcode.")
                        }
                        "PASSCODE_SHORT" => tr!("At least 4 characters are needed"),
                        "PASSCODE_UPGRADE" => tr!("Change your main passcode first."),
                        "SPACE_RESET_REQUIRED" => tr!("Remove this chat from Hidden potato first."),
                        "PASSCODE_NONE" => tr!("Turn on the main passcode in Settings first."),
                        _ => passcode::unlock_error(&err),
                    };
                    w.set_chat_password_error(text.into());
                    return;
                }
                clear(&w);
                match action {
                    Set => {
                        with_app(|a| {
                            a.search.clear_global(&w);
                            a.filter.clear();
                        });
                        w.invoke_clear_dialog_filter();
                        w.invoke_close_chat();
                    }
                    Remove => {
                        POLICY.write().unwrap().0.as_mut().unwrap().remove(&peer);
                        w.set_chat_protected(false);
                        with_app(|a| a.refresh_dialogs());
                    }
                    _ if ready(&w) => open(peer, action),
                    _ => tg().lock_chats(),
                }
            },
        );
    });
}
