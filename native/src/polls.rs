fn toggle(selected: &mut [bool], index: usize, multiple: bool) {
    if !multiple {
        selected.fill(false);
    }
    selected[index] = !selected[index];
}

use crate::{AppWindow, PollChoice, format, messages, tg, ui, with_app};
use oxigram_core::{
    polls::{self, Poll},
    tr,
};
use slint::{ModelRc, VecModel};
use std::sync::atomic::{AtomicU64, Ordering};

static EPOCH: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static SHOWN: std::cell::RefCell<Option<(Poll, Vec<bool>)>> = const { std::cell::RefCell::new(None) };
}

pub fn clear(w: &AppWindow) {
    EPOCH.fetch_add(1, Ordering::SeqCst);
    SHOWN.set(None);
    w.set_poll_id(0);
    w.set_poll_busy(false);
    w.set_poll_editable(false);
    w.set_poll_selected(false);
    w.set_poll_question(Default::default());
    w.set_poll_info(Default::default());
    w.set_poll_solution(Default::default());
    w.set_poll_choices(Default::default());
}

pub fn inline(m: &crate::MessageRow) -> ModelRc<PollChoice> {
    let Some(poll) = &m.poll else {
        return ModelRc::default();
    };
    let rows = poll
        .choices
        .iter()
        .map(|c| PollChoice {
            label: match poll.percentage(c) {
                Some(n) => format!("{n}%  {}", c.text).into(),
                None => c.text.as_str().into(),
            },
            selected: c.chosen,
        })
        .collect::<Vec<_>>();
    ModelRc::new(VecModel::from(rows))
}

fn show_choices(w: &AppWindow, poll: &Poll, selected: &[bool]) {
    let rows = poll
        .choices
        .iter()
        .zip(selected)
        .map(|(choice, &selected)| {
            let mut label = choice.text.clone();
            if let Some(n) = choice.voters {
                label.push_str(&format!(" · {n}"));
                if let Some(percent) = poll.percentage(choice) {
                    label.push_str(&format!(" ({percent}%)"));
                }
            }
            if choice.correct {
                label.push_str(&format!(" · {}", tr!("Correct answer")));
            }
            PollChoice {
                label: label.into(),
                selected,
            }
        })
        .collect::<Vec<_>>();
    w.set_poll_choices(ModelRc::new(VecModel::from(rows)));
    w.set_poll_selected(selected.contains(&true));
}

fn show(w: &AppWindow, poll: Poll) {
    let mut info = vec![if poll.public {
        tr!("Public votes")
    } else {
        tr!("Anonymous poll")
    }];
    if poll.quiz {
        info.push(tr!("Quiz"));
    }
    if poll.multiple {
        info.push(tr!("Multiple answers"));
    }
    if poll.closed {
        info.push(tr!("Poll closed"));
    }
    if let Some(n) = poll.total {
        info.push(tr!("Voters: {}", n));
    }
    w.set_poll_info(info.join(" · ").into());
    w.set_poll_question(poll.question.as_str().into());
    w.set_poll_solution(poll.solution.as_deref().unwrap_or_default().into());
    w.set_poll_editable(poll.can_vote());
    let selected: Vec<_> = poll.choices.iter().map(|c| c.chosen).collect();
    show_choices(w, &poll, &selected);
    if poll.can_vote() {
        SHOWN.set(Some((poll, selected)));
    }
}

pub fn wire(window: &AppWindow) {
    window.on_close_poll(|| {
        if let Some(w) = ui() {
            clear(&w);
        }
    });
    window.on_open_poll(|id| {
        let Some(w) = ui() else { return };
        if id <= 0
            || w.get_poll_visible()
            || w.get_stage() != "ready"
            || !w.get_chat_open()
            || tg().is_locked()
        {
            return;
        }
        clear(&w);
        w.invoke_focus_keys();
        w.set_poll_id(id);
        request(false);
    });
    window.on_pick_poll(|index| {
        let Some(w) =
            ui().filter(|w| w.get_poll_visible() && w.get_poll_editable() && !w.get_poll_busy())
        else {
            return;
        };
        SHOWN.with_borrow_mut(|shown| {
            let Some((poll, selected)) = shown else {
                return;
            };
            if (index as usize) < selected.len() {
                toggle(selected, index as usize, poll.multiple);
                show_choices(&w, poll, selected);
            }
        });
    });
    window.on_refresh_poll(|| request(false));
    window.on_send_vote(|| request(true));
}

fn request(send: bool) {
    let Some(w) = ui().filter(|w| w.get_poll_visible() && !w.get_poll_busy()) else {
        return;
    };
    let id = w.get_poll_id();
    let Some((owner, Some(peer))) = with_app(|a| (a.me_id, a.chat)) else {
        return;
    };
    if tg().is_locked()
        || with_app(|a| {
            a.messages
                .iter()
                .any(|m| m.id == id && m.peer_id == peer && m.kind == "poll")
        }) != Some(true)
    {
        clear(&w);
        return;
    }
    if send && (!w.get_poll_selected() || !w.get_poll_editable()) {
        return;
    }
    let shown = SHOWN.take();
    let vote = if send {
        let Some((poll, selected)) = shown else {
            return;
        };
        Some((
            poll,
            selected
                .iter()
                .enumerate()
                .filter_map(|(i, &on)| on.then_some(i))
                .collect(),
        ))
    } else {
        None
    };
    w.set_poll_busy(true);
    w.set_poll_editable(false);
    w.set_poll_choices(Default::default());
    w.set_poll_solution(Default::default());
    let epoch = EPOCH.load(Ordering::SeqCst);
    let current = move || epoch == EPOCH.load(Ordering::SeqCst);
    messages::run_send(
        async move {
            tokio::time::timeout(
                std::time::Duration::from_secs(25),
                polls::perform(tg(), owner, peer, id, vote, current),
            )
            .await
            .unwrap_or_else(|_| Err(oxigram_core::error::UiError::new("NETWORK", "Timed out")))
        },
        move |result| {
            if !current()
                || tg().is_locked()
                || with_app(|a| (a.me_id, a.chat)) != Some((owner, Some(peer)))
            {
                return;
            }
            let Some(w) = ui().filter(|w| w.get_poll_visible() && w.get_poll_id() == id) else {
                return;
            };
            w.set_poll_busy(false);
            match result {
                Ok(poll) => {
                    let updated = with_app(|a| {
                        let i = a
                            .messages
                            .iter()
                            .position(|m| m.peer_id == peer && m.id == id && m.kind == "poll")?;
                        a.messages[i].poll = Some(Box::new(poll.clone()));
                        a.refresh_row(i);
                        Some(())
                    });
                    if updated.flatten().is_some() {
                        show(&w, poll);
                    } else {
                        clear(&w);
                    }
                }
                Err(err) => {
                    let text = match err.code.as_str() {
                        "POLL_MEDIA" => tr!("Open this media poll in Telegram to vote."),
                        "POLL_CHANGED" | "POLL_CLOSED" => {
                            tr!("Poll changed or unavailable. Refresh the poll.")
                        }
                        "POLL_UNCONFIRMED" | "NETWORK" if send => {
                            tr!("Not confirmed. Refresh before retrying.")
                        }
                        _ => format::error(&err),
                    };
                    w.set_poll_info(text.into());
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_replaces_multiple_toggles() {
        let mut selected = [true, false];
        toggle(&mut selected, 1, false);
        assert_eq!(selected, [false, true]);
        toggle(&mut selected, 0, true);
        assert_eq!(selected, [true, true]);
        toggle(&mut selected, 1, true);
        assert_eq!(selected, [true, false]);
    }
}
