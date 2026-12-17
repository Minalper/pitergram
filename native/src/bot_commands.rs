use crate::{AppWindow, BotCommandRow, run, tg, with_app};
use oxigram_core::bot_commands;
use slint::{Model, ModelRc, VecModel};

type Request = (i64, u64, i32);

fn current(request: Request, active: Request, open: bool) -> bool {
    open && request == active
}

fn insert(command: &str, draft: &str) -> String {
    let args = if draft == "/" { "" } else { draft };
    format!("{command} {args}")
}

fn active() -> Option<(AppWindow, Request)> {
    with_app(|app| {
        let ui = app.ui.upgrade()?;
        if tg().is_locked() || !ui.get_commands_enabled() {
            return None;
        }
        let request = (app.chat?, app.generation, ui.get_commands_epoch());
        Some((ui, request))
    })?
}

pub fn wire(window: &AppWindow) {
    window.on_load_commands(|| {
        let Some((ui, (peer, generation, last))) = active() else {
            return;
        };
        if ui.get_commands_open() {
            ui.invoke_close_commands();
            return;
        }
        let epoch = last.wrapping_add(1);
        ui.set_commands_epoch(epoch);
        ui.set_commands_status("loading".into());
        ui.set_commands_open(true);
        run(bot_commands::load(tg(), peer), move |result| {
            let Some((ui, now)) = active() else { return };
            if !current((peer, generation, epoch), now, ui.get_commands_open()) {
                return;
            }
            let Ok(commands) = result else {
                ui.set_commands_status("error".into());
                return;
            };
            let rows: Vec<_> = commands
                .into_iter()
                .map(|(command, description)| BotCommandRow {
                    command: command.into(),
                    description: description.into(),
                    epoch,
                })
                .collect();
            ui.set_command_rows(ModelRc::new(VecModel::from(rows)));
            ui.set_commands_status(Default::default());
        });
    });
    window.on_pick_command(|index, epoch| {
        let Some((ui, (peer, _, active_epoch))) = active() else {
            return;
        };
        if !ui.get_commands_open() || epoch != active_epoch {
            return;
        }
        let Some(row) = ui.get_command_rows().row_data(index as usize) else {
            return;
        };
        if row.epoch != epoch {
            return;
        }
        let text = insert(&row.command, &ui.get_composer_text());
        ui.invoke_close_commands();
        crate::drafts::set(peer, &text);
        ui.invoke_insert_picker_text(text.into(), (row.command.len() + 1) as i32);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_closed_reopened_or_switched_requests() {
        assert!(current((5, 7, 1), (5, 7, 1), true));
        assert!(!current((5, 7, 1), (5, 7, 1), false));
        assert!(!current((5, 7, 1), (5, 7, 2), true));
        assert!(!current((5, 7, 1), (5, 8, 1), true));
        assert!(!current((5, 7, 1), (6, 7, 1), true));
    }

    #[test]
    fn command_precedes_the_unmodified_draft() {
        assert_eq!(insert("/help", "/"), "/help ");
        assert_eq!(
            insert("/help@ABot", "  привіт\n🙂"),
            "/help@ABot   привіт\n🙂"
        );
        assert_eq!(insert("/help", "/other args"), "/help /other args");
    }
}
