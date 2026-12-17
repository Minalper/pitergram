use crate::{AppWindow, format, menus, run, tg, with_app};
use oxigram_core::{error::UiError, invite_bot, tr};


type Request = (i64, i64, u64, i32);

fn current(request: Request, active: Request, locked: bool) -> bool {
    !locked && request == active
}

fn active() -> Option<(AppWindow, Request)> {
    with_app(|app| {
        let ui = app.ui.upgrade()?;
        let peer = app.chat?;
        if !ui.get_info_open()
            || ui.get_stage() != "ready"
            || ui.get_space_open()
            || app.chat_kind() != "group"
            || app.search.joinable(peer)
        {
            return None;
        }
        let request = (app.me_id, peer, app.generation, ui.get_invite_bot_epoch());
        Some((ui, request))
    })?
}

fn resume(request: Request) -> Option<AppWindow> {
    let (ui, now) = active()?;
    if !current(request, now, tg().is_locked()) {
        return None;
    }
    ui.set_invite_bot_busy(false);
    (!ui.get_confirm_open()).then_some(ui)
}

pub fn clear(ui: &AppWindow) {
    ui.invoke_clear_invite_bot();
}

pub fn wire(window: &AppWindow) {
    window.on_invite_bot(|| {
        let Some((ui, request @ (owner, peer, _, _))) = active() else {
            return;
        };
        if ui.get_confirm_open() || ui.get_invite_bot_busy() || tg().is_locked() {
            return;
        }
        ui.set_invite_bot_busy(true);
        let input = ui.get_invite_bot_name().trim().to_owned();
        let name = input.trim_start_matches('@').to_owned();
        run(
            async move { invite_bot::lookup(tg(), owner, peer, &input).await },
            move |result| {
                let Some(ui) = resume(request) else { return };
                let invite = match result {
                    Ok(invite) => invite,
                    Err(err) => return show_error(err),
                };
                menus::confirm(
                    &tr!("Add bot"),
                    &tr!("Add @{} to {}?", name, ui.get_info_title()),
                    &tr!("Add"),
                    "",
                    move |_| {
                        let Some(ui) = resume(request) else { return };
                        ui.set_invite_bot_busy(true);
                        run(invite.send(tg()), move |result| {
                            let Some(ui) = resume(request) else { return };
                            match result {
                                Ok(()) => {
                                    clear(&ui);
                                    menus::toast(tr!("Bot added."));
                                    crate::profile::chat_changed();
                                }
                                Err(err) => show_error(err),
                            }
                        });
                    },
                );
            },
        );
    });
}

fn show_error(err: UiError) {
    menus::toast(match err.code.as_str() {
        "USERNAME_INVALID" | "USERNAME_NOT_OCCUPIED" | "NOT_BOT" => {
            tr!("No bot found. Check the username.")
        }
        "BOT_GROUPS_BLOCKED" | "BOT_INVALID" => tr!("This bot cannot join groups."),
        "CHAT_ADMIN_REQUIRED" | "CHAT_WRITE_FORBIDDEN" | "USER_BANNED_IN_CHANNEL" => {
            tr!("You cannot add members to this group.")
        }
        "USER_ALREADY_PARTICIPANT" => tr!("This bot is already in the group."),
        "BOTS_TOO_MUCH" | "USERS_TOO_MUCH" => tr!("This group has reached its limit."),
        "GROUP_UNAVAILABLE" | "SESSION_CHANGED" | "INVITE_FAILED" | "USER_PRIVACY_RESTRICTED" => {
            tr!("Could not add the bot to this group.")
        }
        _ => format::error(&err),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_stale_confirmation_or_result() {
        let request = (1, -2, 3, 4);
        assert!(current(request, request, false));
        assert!(!current(request, request, true));
        for changed in [(2, -2, 3, 4), (1, -3, 3, 4), (1, -2, 4, 4), (1, -2, 3, 5)] {
            assert!(!current(request, changed, false));
        }
    }
}
