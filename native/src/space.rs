//! A local reader. The second passcode leaves the Telegram client locked.
mod policy;
use crate::{AppWindow, SpaceChat, SpaceLine, format, run, tg, ui, with_app};
use oxigram_core::{
    chats,
    error::UiError,
    space::{Chat, Line, Space},
    store::chats::mask_spoilers,
    tr,
};
use slint::{ModelRc, SharedString, VecModel};
use std::{cell::RefCell, time::Duration};

#[derive(Default)]
struct State {
    view: Option<Space>,
    options: Vec<(i64, String)>,
    watch: Vec<i64>,
    epoch: u64,
    pending: bool,
    syncing: bool,
    dirty: bool,
}
thread_local! { static STATE: RefCell<State> = Default::default(); }
fn epoch() -> u64 {
    STATE.with_borrow(|s| s.epoch)
}
fn valid(w: &AppWindow) -> bool {
    w.get_space_open()
        && if w.get_space_secondary() {
            w.get_stage() == "locked" && tg().is_locked()
        } else {
            w.get_stage() == "ready" && !tg().is_locked()
        }
}
fn reset(w: &AppWindow, forget: bool) {
    let secondary = w.get_space_secondary();
    if secondary {
        tg().space_close();
    }
    STATE.with_borrow_mut(|s| {
        let watch = if secondary || forget {
            Vec::new()
        } else {
            std::mem::take(&mut s.watch)
        };
        *s = State {
            epoch: s.epoch.wrapping_add(1),
            watch,
            ..Default::default()
        };
    });
    w.set_space_open(false);
    w.set_space_secondary(false);
    w.set_space_has_code(false);
    w.set_space_busy(false);
    w.set_space_status(Default::default());
    w.set_space_selected(-1);
    w.set_space_options(Default::default());
    w.set_space_chats(Default::default());
    w.set_space_dates(Default::default());
    w.set_space_lines(Default::default());
}
pub fn clear(w: &AppWindow) {
    reset(w, true);
}
pub fn close(w: &AppWindow) {
    let secondary = w.get_space_secondary();
    reset(w, false);
    crate::passcode::touch();
    if !secondary {
        changed(None);
    }
}
fn watch(s: &mut State, view: &Space) {
    s.watch = view
        .chats
        .iter()
        .filter(|c| !c.paused)
        .map(|c| c.peer)
        .collect();
}
fn lines(w: &AppWindow, index: i32) {
    let rows = STATE.with_borrow(|s| {
        let chat = s.view.as_ref()?.chats.get(index as usize)?;
        Some(
            chat.lines
                .iter()
                .map(|m| SpaceLine {
                    text: m.text.as_str().into(),
                    sender: if m.outgoing {
                        tr!("You").into()
                    } else {
                        m.sender.as_str().into()
                    },
                    outgoing: m.outgoing,
                    date: format!(
                        "{} · {}",
                        format::list_date(m.date.into()),
                        format::time(m.date.into())
                    )
                    .into(),
                })
                .collect::<Vec<_>>(),
        )
    });
    w.set_space_selected(if rows.is_some() { index } else { -1 });
    w.set_space_lines(ModelRc::new(VecModel::from(rows.unwrap_or_default())));
}
fn render(w: &AppWindow, mut view: Space, selected: i32) {
    // Secondary entry has no primary policy; the core authorizes its snapshot.
    if !w.get_space_secondary() {
        view.chats.retain(|c| !crate::chat_password::protected(c.peer));
    }
    let dates = view.chats.iter().map(|chat| {
        chat.lines.first().map(|m| SharedString::from(format::list_date(m.date.into()))).unwrap_or_default()
    }).collect::<Vec<_>>();
    let rows = view
        .chats
        .iter()
        .map(|c| SpaceChat {
            title: c.title.as_str().into(),
            initial: format::initial(&c.title).into(),
            tint: format::avatar_color(c.peer),
            paused: c.paused,
            preview: c
                .lines
                .first()
                .map(|m| {
                    m.text
                        .chars()
                        .take(72)
                        .collect::<String>()
                        .replace(['\n', '\r'], " ")
                })
                .unwrap_or_default()
                .into(),
        })
        .collect::<Vec<_>>();
    let selected = selected.min(rows.len() as i32 - 1);
    STATE.with_borrow_mut(|s| {
        if !w.get_space_secondary() {
            watch(s, &view);
        }
        s.view = Some(view);
    });
    w.set_space_has_code(w.get_space_secondary() || tg().space_has_code());
    w.set_space_dates(ModelRc::new(VecModel::from(dates)));
    w.set_space_chats(ModelRc::new(VecModel::from(rows)));
    lines(w, selected);
    if !w.get_space_secondary() {
        search(SharedString::new());
    }
}
pub fn secondary(view: Space) {
    let Some(w) =
        ui().filter(|w| w.get_stage() == "locked" && tg().is_locked() && !w.get_space_open())
    else {
        tg().space_close();
        return;
    };
    clear(&w);
    w.set_busy(false);
    w.set_error(Default::default());
    w.set_accounts_open(false);
    w.set_space_secondary(true);
    w.set_space_open(true);
    render(&w, view, 0);
    crate::passcode::touch();
}
fn search(query: SharedString) {
    let Some(w) = ui().filter(|w| valid(w) && !w.get_space_secondary()) else {
        return;
    };
    let q = query.trim().to_lowercase();
    let options = with_app(|a| {
        STATE.with_borrow(|s| {
            let Some(view) = &s.view else {
                return Vec::new();
            };
            if a.me_id != view.owner {
                return Vec::new();
            }
            let mut out = Vec::new();
            let current = a.chat.and_then(|peer| a.dialog(peer));
            for d in current
                .into_iter()
                .chain(a.dialogs.iter().filter(|d| Some(d.id) != a.chat))
            {
                if crate::chat_password::protected(d.id) || !policy::selectable(d.id) || view.chats.iter().any(|c| c.peer == d.id) {
                    continue;
                }
                let title = format::dialog_title(d);
                if title.to_lowercase().contains(&q) {
                    out.push((d.id, title));
                    if out.len() == 200 {
                        break;
                    }
                }
            }
            out
        })
    })
    .unwrap_or_default();
    let names = options
        .iter()
        .map(|(_, n)| SharedString::from(n.as_str()))
        .collect::<Vec<_>>();
    STATE.with_borrow_mut(|s| s.options = options);
    w.set_space_options(ModelRc::new(VecModel::from(names)));
}
type Result<T> = std::result::Result<T, UiError>;
async fn copy(chat: &mut Chat, owner: i64) -> Result<bool> {
    if crate::chat_password::protected(chat.peer) || !policy::updates(chat.peer, chat.paused, None) || !policy::selectable(chat.peer) {
        return Ok(false);
    }
    let rows = chats::space_history(tg(), owner, chat.peer).await?;
    let next = rows
        .into_iter()
        .filter(|m| policy::include(m.peer_id, m.id, chat.peer, &chat.hidden))
        .map(|m| Line {
            id: m.id,
            date: m.date.clamp(0, i32::MAX as i64) as i32,
            outgoing: m.outgoing,
            sender: m.sender_name.chars().take(128).collect(),
            text: if m.text.trim().is_empty() {
                format::kind_label(&m.kind).unwrap_or_else(|| tr!("Media"))
            } else {
                mask_spoilers(&m.text, &m.entities)
                    .chars()
                    .take(2048)
                    .collect()
            },
        })
        .collect::<Vec<_>>();
    if chat.lines == next {
        return Ok(false);
    }
    chat.lines = next;
    Ok(true)
}
async fn sync(owner: i64) -> Result<Space> {
    if tg().is_locked() {
        return Err(UiError::new("LOCKED", "Locked"));
    }
    let mut view = tg().space_read(owner).await?;
    let mut dirty = false;
    for chat in &mut view.chats {
        dirty |= copy(chat, owner).await?;
    }
    if dirty {
        tg().space_write(view).await?;
        return tg().space_read(owner).await;
    }
    Ok(view)
}
// Keep only watched IDs between visits. Coalesce cache changes, no idle polling.
pub fn start(owner: i64) {
    let e = epoch();
    STATE.with_borrow_mut(|s| s.syncing = true);
    run(sync(owner), move |result| {
        if epoch() != e || tg().is_locked() || with_app(|a| a.me_id) != Some(owner) {
            return;
        }
        let again = STATE.with_borrow_mut(|s| {
            s.syncing = false;
            if let Ok(view) = result {
                watch(s, &view);
            }
            std::mem::take(&mut s.dirty)
        });
        if again {
            changed(None);
        }
    });
}
pub fn changed(peer: Option<i64>) {
    if peer.is_some_and(crate::chat_password::protected) { return; }
    let Some(e) = STATE.with_borrow_mut(|s| {
        if s.syncing {
            s.dirty = true;
            return None;
        }
        if s.pending
            || s.view.is_some()
            || !s.watch.iter().any(|id| policy::updates(*id, false, peer))
        {
            return None;
        }
        s.pending = true;
        Some(s.epoch)
    }) else {
        return;
    };
    slint::Timer::single_shot(Duration::from_secs(2), move || {
        if epoch() != e {
            return;
        }
        STATE.with_borrow_mut(|s| s.pending = false);
        if let Some(w) = ui()
            && w.get_stage() == "ready"
            && !w.get_space_open()
            && !tg().is_locked()
            && let Some(owner) = with_app(|a| a.me_id)
        {
            start(owner);
        }
    });
}
fn error(err: &UiError) -> String {
    match err.code.as_str() {
        "SPACE_LIMIT" => tr!("Space limit reached"),
        "SPACE_STALE" => tr!("Reopen the space to refresh it."),
        "PASSCODE_SHORT" => tr!("At least 4 characters are needed"),
        "SPACE_SAME" => tr!("Choose a different second code."),
        _ => tr!("Could not open or save the local space."),
    }
}
fn launch(
    w: &AppWindow,
    selected: i32,
    work: impl Future<Output = Result<Space>> + Send + 'static,
    success: String,
) {
    let e = epoch();
    w.set_space_busy(true);
    w.set_space_status(Default::default());
    run(work, move |result| {
        if epoch() != e {
            return;
        }
        let Some(w) = ui().filter(valid) else { return };
        w.set_space_busy(false);
        match result {
            Ok(view) => {
                if !w.get_space_secondary() && with_app(|a| a.me_id) != Some(view.owner) {
                    clear(&w);
                    return;
                }
                render(&w, view, selected);
                w.set_space_status(success.into());
            }
            Err(err) => w.set_space_status(error(&err).into()),
        }
    });
}
fn code(first: SharedString, second: SharedString) {
    let Some(w) = ui().filter(|w| {
        valid(w) && !w.get_space_secondary() && !w.get_space_busy() && tg().passcode_on()
    }) else {
        return;
    };
    if first != second {
        w.set_space_status(tr!("The codes do not match").into());
        return;
    }
    if !first.is_empty() && !oxigram_core::vault::valid_passcode(&first) {
        w.set_space_status(tr!("At least 4 characters are needed").into());
        return;
    }
    let Some(owner) = STATE.with_borrow(|s| s.view.as_ref().map(|v| v.owner)) else {
        return;
    };
    let text = if first.is_empty() {
        tr!("Second code removed")
    } else {
        tr!("Second code saved")
    };
    launch(
        &w,
        w.get_space_selected(),
        async move {
            tg().space_code(owner, &first).await?;
            tg().space_read(owner).await
        },
        text,
    );
}
fn action(a: SharedString, index: i32) {
    let Some(w) = ui() else { return };
    let a = a.as_str();
    if a == "open" {
        if w.get_stage() != "ready"
            || !w.get_settings_open()
            || w.get_space_open()
            || w.get_passcode_busy()
            || tg().is_locked()
        {
            return;
        }
        let Some(owner) = with_app(|a| a.me_id) else {
            return;
        };
        reset(&w, false);
        w.set_settings_open(false);
        w.set_space_open(true);
        launch(&w, 0, sync(owner), String::new());
        return;
    }
    let secondary = w.get_space_secondary();
    if !valid(&w) || !policy::allowed(a, secondary) {
        return;
    }
    if a == "lock" {
        crate::passcode::lock_now();
        return;
    }
    if w.get_space_busy() {
        return;
    }
    if a == "close" {
        close(&w);
        return;
    }
    if a == "clear-code" {
        code(Default::default(), Default::default());
        return;
    }
    if a == "select" {
        lines(&w, index);
        return;
    }
    let mut selected = w.get_space_selected();
    let Some(mut v) = STATE.with_borrow(|s| s.view.clone()) else {
        return;
    };
    if !secondary && with_app(|app| app.me_id) != Some(v.owner) {
        return;
    }
    if a == "refresh" {
        launch(&w, selected, sync(v.owner), tr!("Local copies updated"));
        return;
    }
    let mut fetch = None;
    match a {
        "add" => {
            let Some((peer, title)) = STATE.with_borrow(|s| s.options.get(index as usize).cloned())
            else {
                return;
            };
            if crate::chat_password::protected(peer) || v.chats.iter().any(|c| c.peer == peer) || !policy::selectable(peer) {
                return;
            }
            if v.chats.len() >= 24 {
                w.set_space_status(tr!("Space limit reached").into());
                return;
            }
            selected = v.chats.len() as i32;
            fetch = Some(selected as usize);
            v.chats.push(Chat {
                peer,
                title: title.chars().take(160).collect(),
                ..Default::default()
            });
        }
        "remove" if index == selected && (index as usize) < v.chats.len() => {
            v.chats.remove(index as usize);
        }
        "pause" if index == selected => {
            let Some(c) = v.chats.get_mut(index as usize) else {
                return;
            };
            c.paused = !c.paused;
            if !secondary && !c.paused {
                fetch = Some(index as usize);
            }
        }
        "delete" => {
            let Some(c) = v.chats.get_mut(selected as usize) else {
                return;
            };
            if c.hidden.len() >= 4096 {
                w.set_space_status(tr!("Space limit reached").into());
                return;
            }
            let Some(line) = c.lines.get(index as usize) else {
                return;
            };
            c.hidden.push(line.id);
            c.lines.remove(index as usize);
        }
        _ => return,
    }
    launch(
        &w,
        selected,
        async move {
            let owner = v.owner;
            if let Some(index) = fetch {
                copy(&mut v.chats[index], owner).await?;
            }
            tg().space_write(v).await?;
            tg().space_read(owner).await
        },
        String::new(),
    );
}
pub fn wire(w: &AppWindow) {
    w.on_space_search(search);
    w.on_space_action(action);
    w.on_space_code(|a, b| {
        if a.is_empty() {
            if let Some(w) = ui() {
                w.set_space_status(tr!("At least 4 characters are needed").into());
            }
            return;
        }
        code(a, b);
    });
}
