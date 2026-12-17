//! Server-scheduled messages never enter the ordinary message model.
use crate::{
    AppWindow, ScheduledRow, drafts, format, menus,
    messages::{self, Compose},
    tg, ui, with_app,
};
use chrono::{Local, NaiveDateTime, TimeZone};
use oxigram_core::{
    scheduled::{self, Action},
    tr,
};
use slint::{Model, ModelRc, VecModel};
use std::sync::atomic::{AtomicU64, Ordering};

const DATE: &str = "%Y-%m-%d %H:%M";

fn parse(input: &str) -> Option<i32> {
    let date = NaiveDateTime::parse_from_str(input.trim(), DATE).ok()?;
    // Reject skipped and ambiguous wall times at DST transitions.
    Local.from_local_datetime(&date).single()?.timestamp().try_into().ok()
}

fn local(timestamp: i32) -> String {
    Local
        .timestamp_opt(timestamp.into(), 0)
        .unwrap()
        .format(DATE)
        .to_string()
}

// Also invalidates requests still resolving the peer or waiting for server time.
static EPOCH: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static QUEUE: std::cell::RefCell<Option<Vec<scheduled::Item>>> = const { std::cell::RefCell::new(None) };
}

// Every request consumes the snapshot. Only a successful list installs another.
fn begin_request(list: bool) -> bool {
    QUEUE.take().is_some() || list
}

pub fn clear(w: &AppWindow) {
    EPOCH.fetch_add(1, Ordering::SeqCst);
    w.set_schedule_open(false);
    QUEUE.set(None);
    w.set_schedule_uncertain(true);
    w.set_schedule_busy(false);
    w.set_schedule_writing(false);
    w.set_schedule_rows(Default::default());
    w.set_schedule_error(Default::default());
    w.set_schedule_date(Default::default());
    w.set_schedule_draft(Default::default());
    w.set_schedule_reply(0);
}

fn preset(minutes: i32) {
    if let Some(w) = ui().filter(|w| w.get_schedule_visible()) {
        w.set_schedule_date(
            (Local::now() + chrono::Duration::minutes(minutes.into()))
                .format(DATE)
                .to_string()
                .into(),
        );
    }
}

fn same_draft(current: &str, shown: &str, reply: i32, shown_reply: i32) -> bool {
    !shown.trim().is_empty() && current == shown && reply == shown_reply
}

pub fn wire(window: &AppWindow) {
    window.on_open_schedule(|| {
        let Some(w) = ui() else { return };
        if w.get_stage() != "ready" || !w.get_chat_open() || w.get_schedule_open() || tg().is_locked() {
            return;
        }
        let Some(compose) = with_app(|a| a.compose) else { return };
        w.set_schedule_draft(if matches!(compose, Compose::Edit(_)) {
            Default::default()
        } else {
            w.get_composer_text()
        });
        w.set_schedule_reply(match compose {
            Compose::Reply(id) => id,
            _ => 0,
        });
        w.invoke_close_commands();
        w.set_picker_open(false);
        w.invoke_focus_keys();
        w.set_schedule_uncertain(true);
        w.set_schedule_open(true);
        preset(15);
        perform(Action::List);
    });
    window.on_close_schedule(|| {
        if let Some(w) = ui().filter(|w| w.get_schedule_visible() && !w.get_schedule_writing()) {
            clear(&w);
            if !tg().is_locked()
                && let Some((Some(peer), None, compose)) = with_app(|a| (a.chat, a.thread, a.compose))
                && messages::can_restore(compose, &w.get_composer_text())
            {
                w.invoke_set_composer(drafts::get(peer).into());
            }
            w.invoke_focus_composer();
        }
    });
    window.on_schedule_refresh(|| perform(Action::List));
    window.on_schedule_preset(preset);
    window.on_schedule_submit(|| {
        let Some(w) = ui().filter(|w| w.get_schedule_visible() && !w.get_schedule_busy() && w.get_chat_can_post())
        else {
            return;
        };
        let Some((compose, thread)) = with_app(|a| (a.compose, a.thread)) else {
            return;
        };
        let reply = match compose {
            Compose::Edit(_) => return,
            Compose::Reply(id) => Some(id),
            Compose::None => None,
        };
        let draft = w.get_schedule_draft();
        if !same_draft(
            &w.get_composer_text(),
            &draft,
            reply.unwrap_or(0),
            w.get_schedule_reply(),
        ) {
            w.set_schedule_error(tr!("Draft or reply changed. Reopen scheduled messages.").into());
            return;
        }
        let Some(date) = parse(&w.get_schedule_date()) else {
            w.set_schedule_error(tr!("Enter a valid, unambiguous local date and time.").into());
            return;
        };
        if !scheduled::safe_date(date, Local::now().timestamp() as i32) {
            w.set_schedule_error(tr!("Choose a time at least one minute ahead.").into());
            return;
        }
        perform(Action::Schedule {
            text: draft.to_string(),
            date,
            reply,
            thread,
        });
    });
    window.on_schedule_manage(|id, send| {
        let Some(w) = ui().filter(|w| w.get_schedule_visible() && !w.get_schedule_busy() && !w.get_confirm_open())
        else {
            return;
        };
        let Some(row) = w.get_schedule_rows().iter().find(|row| row.id == id) else {
            return;
        };
        let Some(shown) = QUEUE.with_borrow(|q| q.as_ref()?.iter().find(|m| m.id == id).cloned()) else {
            return;
        };
        let epoch = EPOCH.load(Ordering::SeqCst);
        let (title, ok) = if send {
            (tr!("Send this message now?"), tr!("Send now"))
        } else {
            (tr!("Cancel this scheduled message?"), tr!("Cancel message"))
        };
        menus::confirm(
            &title,
            &format!("{} · {}", row.date, row.preview),
            &ok,
            "",
            move |_| {
                if epoch == EPOCH.load(Ordering::SeqCst) {
                    perform(Action::Manage { shown, send });
                }
            },
        );
    });
}

fn perform(action: Action) {
    let Some(w) = ui().filter(|w| w.get_schedule_visible() && !w.get_schedule_busy() && !w.get_confirm_open()) else {
        return;
    };
    let Some((owner, Some(peer), compose)) = with_app(|a| (a.me_id, a.chat, a.compose)) else {
        return;
    };
    let epoch = EPOCH.load(Ordering::SeqCst);
    let current = move || epoch == EPOCH.load(Ordering::SeqCst);
    let list = matches!(action, Action::List);
    if !begin_request(list) {
        return;
    }
    w.set_schedule_uncertain(true);
    let manage = matches!(action, Action::Manage { .. });
    let submitted = match &action {
        Action::Schedule { text, .. } => Some(text.clone()),
        _ => None,
    };
    w.set_schedule_busy(true);
    w.set_schedule_writing(!list);
    w.set_schedule_error(Default::default());
    messages::run_send(
        async move {
            tokio::time::timeout(
                std::time::Duration::from_secs(25),
                scheduled::perform(tg(), owner, peer, action, current),
            )
            .await
            .unwrap_or_else(|_| Err(oxigram_core::error::UiError::new("NETWORK", "Timed out")))
        },
        move |result| {
            if !current() || tg().is_locked() || with_app(|a| (a.me_id, a.chat)) != Some((owner, Some(peer))) {
                return;
            }
            let Some(w) = ui().filter(|w| w.get_schedule_visible()) else {
                return;
            };
            w.set_schedule_busy(false);
            w.set_schedule_writing(false);
            let rows = match result {
                Err(err) => {
                    let msg = match err.code.as_str() {
                        "SCHEDULE_TOO_SOON" => tr!("Choose a time at least one minute ahead."),
                        "SCHEDULE_CHANGED" | "MESSAGE_ID_INVALID" if manage => {
                            tr!("Message changed or missing. Refresh scheduled messages.")
                        }
                        "SCHEDULE_UNKNOWN" | "NETWORK" if !list => tr!("Not confirmed. Refresh before retrying."),
                        _ => format::error(&err),
                    };
                    w.set_schedule_error(msg.into());
                    return;
                }
                Ok(rows) => rows,
            };
            if list {
                let items = rows
                    .iter()
                    .map(|m| ScheduledRow {
                        id: m.id,
                        date: if m.date == i32::MAX - 1 {
                            tr!("When online")
                        } else {
                            local(m.date)
                        }
                        .into(),
                        preview: if m.message.is_empty() {
                            tr!("Media")
                        } else {
                            m.message
                                .chars()
                                .take(120)
                                .collect::<String>()
                                .replace(['\r', '\n'], " ")
                        }
                        .into(),
                    })
                    .collect::<Vec<_>>();
                w.set_schedule_rows(ModelRc::new(VecModel::from(items)));
                QUEUE.set(Some(rows));
                w.set_schedule_uncertain(false);
                return;
            }
            if let Some(text) = submitted {
                w.set_schedule_draft(Default::default());
                if w.get_composer_text().as_str() == text && with_app(|a| a.compose) == Some(compose) {
                    with_app(|a| a.compose = Compose::None);
                    w.set_schedule_reply(0);
                    w.set_bar_mode(Default::default());
                    w.invoke_set_composer(Default::default());
                    if drafts::get(peer) == text {
                        drafts::set(peer, "");
                    }
                }
            }
            w.set_schedule_rows(Default::default());
            perform(Action::List);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn writes_require_a_successful_refresh_even_after_reopen() {
        assert!(!begin_request(false));
        assert!(begin_request(true));
        assert!(!begin_request(false)); // failed initial load
        QUEUE.set(Some(vec![]));
        assert!(begin_request(false));
        assert!(!begin_request(false)); // uncertain write
        assert!(begin_request(true));
        assert!(!begin_request(false)); // failed refresh
        QUEUE.set(Some(vec![]));
        assert!(begin_request(true)); // reopen
        assert!(!begin_request(false));
    }

    #[test]
    fn changed_draft_is_not_scheduled() {
        assert!(same_draft("original", "original", 7, 7));
        assert!(!same_draft("other", "original", 7, 7));
        assert!(!same_draft("original", "original", 0, 7));
        assert!(!same_draft("", "", 0, 0));
    }

    #[test]
    fn local_minute_round_trip() {
        let date = parse("2030-06-01 12:30").unwrap();
        assert_eq!(local(date), "2030-06-01 12:30");
        for invalid in ["", "2026-02-29 10:00", "2029-01-02 25:30", "2100-01-01 00:00"] {
            assert_eq!(parse(invalid), None);
        }
    }
}
