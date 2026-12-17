//! Bot reply keyboards and inline buttons under messages: links through the link
//! dialog, callbacks answered by the bot (a toast, or a dialog for alerts),
//! copy buttons, profile buttons. The rest works only in Telegram's apps.

use oxigram_core::actions;
use oxigram_core::store::chats::{InlineButton, MessageRow, ReplyKey, active_keyboard};
use slint::{ModelRc, VecModel};

use crate::{AppWindow, ButtonRow, KeyButton, format, run, tg, ui, with_app};

pub fn wire(window: &AppWindow) {
    window.on_press_button(press);
    window.on_press_reply_key(press_reply_key);
}

/// The rows of a message's buttons for its bubble.
pub fn rows(m: &MessageRow) -> ModelRc<ButtonRow> {
    button_rows(&m.buttons, |b| (b.text.clone(), b.kind == "url"))
}

fn button_rows<T>(rows: &[Vec<T>], label: impl Fn(&T) -> (String, bool)) -> ModelRc<ButtonRow> {
    let rows: Vec<ButtonRow> = rows.iter()
        .enumerate()
        .map(|(r, row)| ButtonRow {
            items: ModelRc::new(VecModel::from(
                row.iter()
                    .enumerate()
                    .map(|(c, b)| {
                        let (text, link) = label(b);
                        KeyButton { text: text.into(), link, row: r as i32, col: c as i32 }
                    })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

impl crate::App {
    pub(crate) fn refresh_keyboard(&mut self) {
        self.keyboard_revision += 1;
        self.keyboard = active_keyboard(&self.messages).map(|(id, k, used)| (id, k.clone(), used));
        if self.keyboard.is_none() && !self.messages.is_empty() && !self.history_done
            && self.thread.is_none() && !self.search.detached && let Some(peer) = self.chat
        {
            let (generation, revision) = (self.generation, self.keyboard_revision);
            run(oxigram_core::chats::cached_keyboard(tg(), peer), move |result| {
                with_app(|app| {
                    if app.chat != Some(peer) || app.generation != generation || app.keyboard_revision != revision {
                        return;
                    }
                    app.keyboard = result.ok().flatten();
                    app.show_keyboard();
                });
            });
        } else {
            self.show_keyboard();
        }
    }

    fn show_keyboard(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some((id, ref keyboard, used)) = self.keyboard else {
            ui.set_keyboard_id(0);
            ui.set_keyboard_used(0);
            ui.set_keyboard_open(false);
            ui.set_keyboard_rows(Default::default());
            return;
        };
        if ui.get_keyboard_id() != id || ui.get_keyboard_used() != used {
            ui.set_keyboard_open(used == 0);
        }
        ui.set_keyboard_id(id);
        ui.set_keyboard_used(used);
        ui.set_keyboard_rows(button_rows(&keyboard.rows, |key| match key {
            ReplyKey::Text(text) => (text.clone(), false),
            ReplyKey::Unsupported(text) => (format!("⊘ {text}"), false),
        }));
    }
}

fn press_reply_key(id: i32, row: i32, col: i32) {
    use crate::messages::Compose;
    let Some(Some((peer, generation, key, compose, once))) = with_app(|app| {
        let ui = app.ui.upgrade()?;
        if !ui.get_keyboard_enabled() || !ui.get_keyboard_open() || matches!(app.compose, Compose::Edit(_)) {
            return None;
        }
        let (source, keyboard, _) = app.keyboard.as_ref()?;
        if id != *source { return None; }
        let key = keyboard.rows.get(row as usize)?.get(col as usize)?.clone();
        Some((app.chat?, app.generation, key, app.compose, keyboard.single_use))
    }) else { return };
    let reply = if let Compose::Reply(target) = compose { Some(target) } else { None };
    let Some((text, reply_to)) = key.press(peer, id, reply) else {
        crate::menus::toast(oxigram_core::tr!("This button works only in the Telegram app"));
        return;
    };
    let text = text.to_owned();
    if once && let Some(ui) = ui() {
        ui.set_keyboard_open(false);
    }
    crate::messages::run_send(async move {
        oxigram_core::chats::send_text(tg(), peer, &text, reply_to, true).await
    }, move |sent| {
        with_app(|app| {
            if app.generation != generation || app.chat != Some(peer) { return; }
            let Some(ui) = app.ui.upgrade() else { return };
            match sent {
                Ok(row) => {
                    if reply.is_some() && reply == reply_to && app.compose == compose {
                        app.compose = Compose::None;
                        ui.set_bar_mode(Default::default());
                    }
                    app.add_message(row);
                }
                Err(err) => {
                    if once && ui.get_keyboard_id() == id { ui.set_keyboard_open(true); }
                    app.chat_error(&err);
                }
            }
        });
    });
}

fn button(id: i32, row: i32, col: i32) -> Option<(MessageRow, InlineButton)> {
    with_app(|app| {
        let m = app.messages.iter().find(|m| m.id == id)?.clone();
        let b = m.buttons.get(row.max(0) as usize)?.get(col.max(0) as usize)?.clone();
        Some((m, b))
    })
    .flatten()
}

fn press(id: i32, row: i32, col: i32) {
    let Some((m, b)) = button(id, row, col) else { return };
    match b.kind.as_str() {
        // A button's address is not visible beforehand: asked, as hidden links.
        "url" => crate::links::confirm_url(&b.value),
        "copy" => {
            if let Some(ui) = ui() {
                ui.invoke_copy_text(b.value.into());
            }
            crate::menus::toast(oxigram_core::tr!("Copied"));
        }
        "user" => {
            if let Ok(user) = b.value.parse::<i64>() {
                crate::open_chat(user);
            }
        }
        "callback" => {
            let (peer, data) = (m.peer_id, b.value.clone());
            run(async move { actions::press_button(tg(), peer, id, &data).await }, |result| match result {
                Ok(answer) => {
                    if let Some(text) = answer.message {
                        if answer.alert {
                            crate::menus::confirm(&text, "", "OK", "", |_| {});
                        } else {
                            crate::menus::toast(&text);
                        }
                    }
                    if let Some(url) = answer.url {
                        crate::links::confirm_url(&url);
                    }
                }
                Err(err) => crate::menus::toast(format::error(&err)),
            });
        }
        _ => crate::menus::toast(oxigram_core::tr!("This button works only in the Telegram app")),
    }
}
