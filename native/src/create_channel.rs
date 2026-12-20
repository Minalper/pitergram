use crate::{AppWindow, format, load_dialogs, menus::toast, open_chat, run, tg, ui, with_app};
use oxigram_core::{create_channel, tr};

pub fn wire(window: &AppWindow) {
    window.on_create_channel(|title, about| {
        let Some(window) = ui() else { return };
        if window.get_stage() != "ready"
            || !window.get_create_channel_open()
            || window.get_create_channel_busy()
            || window.get_space_open()
            || tg().is_locked()
        {
            return;
        }
        let Some((owner, epoch)) = with_app(|a| (a.me_id, a.dialogs_epoch)) else {
            return;
        };
        let (title, about) = (title.to_string(), about.to_string());
        let group = window.get_create_as_group();
        window.set_create_channel_busy(true);
        run(
            async move { create_channel::create(tg(), owner, &title, &about, group).await },
            move |result| {
                let Some(window) = ui() else { return };
                if with_app(|a| (a.me_id, a.dialogs_epoch)) != Some((owner, epoch)) {
                    return;
                }
                window.set_create_channel_busy(false);
                if window.get_stage() != "ready"
                    || !window.get_create_channel_open()
                    || window.get_space_open()
                    || tg().is_locked()
                {
                    return;
                }
                match result {
                    Ok(row) => {
                        window.set_create_channel_open(false);
                        let id = row.id;
                        with_app(|app| {
                            app.show_archive = false;
                            if !app.dialogs.iter().any(|d| d.id == id) {
                                app.dialogs.insert(0, row);
                            }
                            app.refresh_dialogs();
                        });
                        open_chat(id);
                    }
                    Err(err) => toast(match err.code.as_str() {
                        "CHAT_TITLE_EMPTY" | "CHAT_TITLE_INVALID" => {
                            if group {
                                tr!("Use 1–128 characters for the group name.")
                            } else {
                                tr!("Enter a channel name (1–128 characters).")
                            }
                        }
                        "CHAT_ABOUT_TOO_LONG" | "ABOUT_TOO_LONG" => {
                            tr!("The description can have up to 255 characters.")
                        }
                        "CHANNELS_TOO_MUCH" | "CHANNELS_ADMIN_PUBLIC_TOO_MUCH" => {
                            if group {
                                tr!("You have reached Telegram's group limit.")
                            } else {
                                tr!("You have reached Telegram's channel limit.")
                            }
                        }
                        "USER_RESTRICTED"
                        | "CHAT_ADMIN_REQUIRED"
                        | "USER_BANNED_IN_CHANNEL"
                        | "PREMIUM_ACCOUNT_REQUIRED"
                        | "FROZEN_METHOD_INVALID" => {
                            if group {
                                tr!("Telegram does not allow this account to create groups.")
                            } else {
                                tr!("Telegram does not allow this account to create channels.")
                            }
                        }
                        "CHANNEL_CREATED" | "CHAT_INVALID" | "NETWORK" | "INTERNAL" | "TIMEOUT" => {
                            window.set_create_channel_open(false);
                            load_dialogs();
                            if group {
                                tr!("Check your chats before creating another group.")
                            } else {
                                tr!("Check your chats before creating another channel.")
                            }
                        }
                        _ => format::error(&err),
                    }),
                }
            },
        );
    });
}
