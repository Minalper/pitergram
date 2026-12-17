//! Stream navigation never opens a real composer, sets an active peer or marks history read.
use crate::{AppWindow, HISTORY_PAGE, notify, run, tg, ui, with_app};
use oxigram_core::chats;

pub fn init(window: &AppWindow) {
    window.on_stream_pick(|index| {
        let Some(window) = ui().filter(|w| w.get_stream_ready()) else {
            return;
        };
        let Some(peer) = with_app(|a| a.shown.get(index as usize).copied()).flatten() else {
            return;
        };
        if crate::chat_password::protected(peer) { return; }
        window.set_stream_selected(index);
        window.set_stream_count(-1);
        run(
            async move {
                let page = match chats::history(tg(), peer, None, HISTORY_PAGE).await {
                    Ok(rows) => Ok(rows),
                    Err(_) => chats::cached_history(tg(), peer, None, HISTORY_PAGE).await,
                };
                page.map_or(0, |rows| rows.len() as i32)
            },
            move |count| {
                let Some(window) =
                    ui().filter(|w| w.get_stream_ready() && w.get_stream_selected() == index)
                else {
                    return;
                };
                // Dialogs can reorder while history is in flight.
                if with_app(|a| a.shown.get(index as usize) == Some(&peer)) == Some(true) {
                    window.set_stream_count(count);
                } else {
                    window.set_stream_selected(-1);
                }
            },
        );
    });
}

pub fn toggle() {
    let Some(window) = ui() else { return };
    if !window.get_chat_password_mode().is_empty() { return; }
    crate::chat_password::leave();
    notify::toggle_streaming();
    let current = if notify::streaming() || window.get_stage() != "ready" || window.get_space_open()
    {
        None
    } else {
        with_app(|app| app.chat).flatten()
    };
    tg().ui.set_active_chat(current);
    window.set_streaming(notify::streaming());
    super::repaint_soon();
}

#[cfg(test)]
mod tests {
    #[test]
    fn stream_view_isolates_private_controls_and_models() {
        let ui = include_str!("../ui/app.slint");
        assert!(ui.contains("visible: !root.streaming && !root.space-visible;"));
        assert!(ui.contains("if !root.streaming && root.space-visible:"));
        assert!(ui.contains("title: root.streaming || root.space-secondary ?"));
        let (_, view) = ui
            .split_once("if root.streaming: stream := FocusScope")
            .unwrap();
        for line in view.lines() {
            for reference in line.split("root.").skip(1) {
                let name = reference
                    .split(|c: char| !c.is_alphanumeric() && c != '-')
                    .next()
                    .unwrap();
                assert!(
                    matches!(
                        name,
                        "width"
                            | "height"
                            | "stream-ready"
                            | "stream-pick"
                            | "stream-selected"
                            | "stream-count"
                            | "stage"
                            | "space-open"
                            | "lock-now"
                            | "passcode-on"
                            | "busy"
                            | "unlock"
                    ) || reference.starts_with("dialogs.length"),
                    "unexpected stream binding: {line}"
                );
            }
        }
    }
}
