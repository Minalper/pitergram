//! The pinned message bar under the chat header (Telegram's pinned bar): the
//! newest pinned message first; a click jumps to it and the bar moves on to
//! the one pinned before it.

use oxigram_core::chats;
use oxigram_core::tr;
use slint::SharedString;

use crate::{AppWindow, format, run, tg, with_app};

/// Telegram keeps at most this many in the bar's cycle.
const LIMIT: usize = 50;

#[derive(Default)]
pub struct Pinned {
    /// (id, preview), newest first.
    rows: Vec<(i32, String)>,
    index: usize,
}

pub fn wire(window: &AppWindow) {
    window.on_open_pinned(|| {
        let Some(Some((peer, id, generation))) = with_app(|app| {
            let peer = app.chat?;
            let (id, _) = *app.pinned.rows.get(app.pinned.index)?;
            app.pinned.index = (app.pinned.index + 1) % app.pinned.rows.len();
            show(app.ui.upgrade(), &app.pinned);
            Some((peer, id, app.generation))
        }) else {
            return;
        };
        crate::search::goto_message(peer, id, generation);
    });
}

/// Fetches the pinned messages of the open chat `peer`.
pub fn load(peer: i64) {
    let generation = with_app(|app| {
        app.pinned = Pinned::default();
        show(app.ui.upgrade(), &app.pinned);
        app.generation
    });
    run(
        async move { chats::shared_media(tg(), peer, "pinned", None, LIMIT).await },
        move |result| {
            let Ok(rows) = result else { return };
            with_app(|app| {
                if app.chat != Some(peer) || generation != Some(app.generation) {
                    return;
                }
                app.pinned = Pinned {
                    rows: rows
                        .iter()
                        .map(|row| (row.id, format::preview_text(&format::message_preview(row))))
                        .collect(),
                    index: 0,
                };
                show(app.ui.upgrade(), &app.pinned);
            });
        },
    );
}

fn show(window: Option<AppWindow>, pinned: &Pinned) {
    let Some(window) = window else { return };
    let Some((_, text)) = pinned.rows.get(pinned.index) else {
        window.set_pinned_text(SharedString::new());
        return;
    };
    let title = if pinned.rows.len() > 1 {
        tr!("Pinned Message #{}", pinned.rows.len() - pinned.index)
    } else {
        tr!("Pinned Message")
    };
    window.set_pinned_title(title.into());
    window.set_pinned_text(text.as_str().into());
}
