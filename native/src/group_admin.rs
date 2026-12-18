use crate::{AppWindow, GroupMember, format, menus, run, tg, with_app};
use oxigram_core::{
    error::UiError,
    group_admin::{Action, Group, Moderation::*, Role},
    tr,
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::sync::Arc;

type Request = (i64, i64, u64, i32);
fn active() -> Option<(AppWindow, Request)> {
    if tg().is_locked() {
        return None;
    }
    with_app(|app| {
        let ui = app.ui.upgrade()?;
        let peer = app.chat?;
        if ui.get_stage() != "ready"
            || ui.get_space_open()
            || !ui.get_info_open()
            || !ui.get_chat_open()
            || app.chat_kind() != "group"
            || app.search.joinable(peer)
        {
            return None;
        }
        let request = (app.me_id, peer, app.generation, ui.get_group_epoch());
        Some((ui, request))
    })?
}
fn current(request: Request) -> Option<AppWindow> {
    let (ui, now) = active()?;
    (ui.get_group_open() && now == request).then_some(ui)
}
pub fn clear(ui: &AppWindow) {
    ui.invoke_close_group();
    ui.set_info_group(false);
}
pub fn wire(window: &AppWindow) {
    let weak = window.as_weak();
    window.on_group_discard(move || {
        if let Some(ui) = weak.upgrade() {
            ui.on_group_action(|_, _| {});
        }
    });
    let weak = window.as_weak();
    window.on_group_context(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_info_group(active().is_some());
        }
    });
    window.on_group_load(load);
}
fn load(kicked: bool, page: i32) {
    let Some((ui, request @ (owner, peer, _, _))) = active() else {
        return;
    };
    if ui.get_group_busy() || ui.get_confirm_open() || ui.get_invite_bot_busy() {
        return;
    }
    let initial = !ui.get_group_open();
    ui.set_group_open(true);
    ui.set_group_busy(true);
    let q = ui.get_group_query().to_string();
    run(
        async move { Group::load(tg(), owner, peer, &q, kicked, page).await },
        move |result| {
            let Some(ui) = current(request) else { return };
            ui.set_group_busy(false);
            let group = match result {
                Ok(g) => Arc::new(g),
                Err(e) => {
                    if initial {
                        ui.invoke_close_group();
                    }
                    return error(e);
                }
            };
            let rows: Vec<_> = group
                .members
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let role = match m.role {
                        Role::Owner => tr!("Owner"),
                        Role::Admin(_) => tr!("Admin"),
                        Role::Banned => tr!("Banned"),
                        Role::Restricted => tr!("Restricted"),
                        Role::Member => String::new(),
                    };
                    GroupMember {
                        label: if role.is_empty() {
                            m.label.clone()
                        } else {
                            format!("{role} · {}", m.label)
                        }
                        .into(),
                        remove: group.can(i, Remove),
                        ban: group.can(i, Ban),
                        unban: group.can(i, Unban),
                        promote: group.can(i, Promote),
                        demote: group.can(i, Demote),
                    }
                })
                .collect();
            ui.set_group_rows(ModelRc::new(VecModel::from(rows)));
            ui.set_group_invite(group.rights.invite);
            ui.set_group_export(group.rights.link);
            ui.set_group_edit(group.rights.edit);
            ui.set_group_can_ban(group.supergroup() && group.rights.ban);
            ui.set_group_permissions(group.permissions().is_some());
            if let Some((invites, pins)) = group.permissions() {
                ui.set_group_allow_invites(invites);
                ui.set_group_allow_pins(pins);
            }
            ui.set_group_page(page);
            ui.set_group_more(group.more);
            ui.set_group_hidden(group.hidden);
            ui.set_group_kicked(kicked);
            // A member search or saving the other field must not erase an edit.
            if initial {
                ui.set_group_title(group.title.as_str().into());
                ui.set_group_about(group.about.as_str().into());
            }
            if !group.rights.link {
                ui.set_group_link(Default::default());
            }
            if !group.rights.invite {
                ui.set_group_username(Default::default());
            }
            if (ui.get_group_tab() == 1 && !group.rights.link && !group.rights.invite)
                || (ui.get_group_tab() == 2 && !group.rights.edit && group.permissions().is_none())
            {
                ui.set_group_tab(0);
            }
            ui.on_group_action(move |kind, i| {
                let Some(ui) = current(request) else { return };
                if ui.get_group_busy() || ui.get_confirm_open() {
                    return;
                }
                let group = group.clone();
                let i = i as usize;
                let (title, detail, action) = match kind.as_str() {
                    "invite" => {
                        let name = ui.get_group_username().to_string();
                        ui.set_group_busy(true);
                        let lookup = group.clone();
                        return run(
                            async move { lookup.lookup(tg(), &name).await },
                            move |result| {
                                let Some(ui) = current(request) else { return };
                                ui.set_group_busy(false);
                                if ui.get_confirm_open() {
                                    return;
                                }
                                match result {
                                    Ok(invite) => confirm(
                                        request,
                                        group,
                                        tr!("Invite"),
                                        invite.label.clone(),
                                        Action::Invite(invite),
                                    ),
                                    Err(e) => error(e),
                                }
                            },
                        );
                    }
                    "link" => (
                        tr!("Create single-use invite link"),
                        String::new(),
                        Action::Link,
                    ),
                    "title" => {
                        let value = ui.get_group_title().trim().to_owned();
                        if !(1..=128).contains(&value.chars().count()) {
                            return menus::toast(tr!("Use 1–128 characters for the group name."));
                        }
                        (tr!("Save name"), value.clone(), Action::Title(value))
                    }
                    "about" => {
                        let value = ui.get_group_about().to_string();
                        if value.chars().count() > 255 {
                            return menus::toast(tr!(
                                "Use at most 255 characters for the description."
                            ));
                        }
                        (
                            if value.is_empty() {
                                tr!("Clear description")
                            } else {
                                tr!("Save description")
                            },
                            value.clone(),
                            Action::About(value),
                        )
                    }
                    "invites" => (
                        if ui.get_group_allow_invites() {
                            tr!("Stop members inviting people")
                        } else {
                            tr!("Allow members to invite people")
                        },
                        String::new(),
                        Action::ToggleInvites,
                    ),
                    "pins" => (
                        if ui.get_group_allow_pins() {
                            tr!("Stop members pinning messages")
                        } else {
                            tr!("Allow members to pin messages")
                        },
                        String::new(),
                        Action::TogglePins,
                    ),
                    _ => {
                        let (title, op) = match kind.as_str() {
                            "remove" => (tr!("Remove"), Remove),
                            "ban" => (tr!("Ban"), Ban),
                            "unban" => (tr!("Unban"), Unban),
                            "promote" => (
                                if group.supergroup() {
                                    tr!("Promote to admin (invite users)")
                                } else {
                                    tr!("Promote to group admin")
                                },
                                Promote,
                            ),
                            "demote" => (tr!("Demote"), Demote),
                            _ => return,
                        };
                        if !group.can(i, op) {
                            return;
                        }
                        (
                            title,
                            group.members[i].label.clone(),
                            Action::Moderate(i, op),
                        )
                    }
                };
                confirm(request, group, title, detail, action);
            });
        },
    );
}
fn confirm(request: Request, group: Arc<Group>, title: String, detail: String, action: Action) {
    let text = format!("{} · {}\n{}", group.title, request.1, detail);
    menus::confirm(&title, &text, &tr!("Confirm"), "", move |_| {
        let Some(ui) = current(request) else { return };
        if ui.get_group_busy() || ui.get_confirm_open() {
            return;
        }
        ui.set_group_busy(true);
        let invited = matches!(action, Action::Invite(_));
        run(
            async move { group.apply(tg(), action).await },
            move |result| {
                let Some(ui) = current(request) else { return };
                ui.set_group_busy(false);
                match result {
                    Err(e) => error(e),
                    Ok(Some(link)) => ui.set_group_link(link.into()),
                    Ok(None) => {
                        if invited {
                            ui.set_group_username(Default::default());
                        }
                        menus::toast(tr!("Group updated."));
                        crate::profile::chat_changed();
                        load(ui.get_group_kicked(), ui.get_group_page());
                    }
                }
            },
        );
    });
}
fn error(e: UiError) {
    menus::toast(match e.code.as_str() {
        "USERNAME_INVALID" | "USERNAME_NOT_OCCUPIED" => tr!("Enter another person's username."),
        "INVITE_FAILED" | "USER_PRIVACY_RESTRICTED" => {
            tr!("Telegram could not add this person. Try an invite link.")
        }
        "CHAT_ADMIN_REQUIRED" => tr!("Check your group permissions and refresh the member list."),
        _ => format::error(&e),
    });
}
