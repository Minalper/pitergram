use crate::{AppWindow, GroupMember, format, menus, run, tg, with_app};
use oxigram_core::{
    error::UiError,
    group_admin::{Action, Group, Moderation::*, Role, channel_handle},
    tr,
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::sync::Arc;

type Request = (i64, i64, u64, i32);
pub(crate) fn active() -> Option<(AppWindow, Request)> {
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
            || !matches!(app.chat_kind(), "group" | "channel")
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
    ui.set_info_channel_admin(false);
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
            ui.set_info_group(
                active().is_some() && with_app(|app| app.chat_kind() == "group").unwrap_or(false),
            );
        }
    });
    window.on_group_load(load);
}
fn load(list: i32, page: i32) {
    let Some((ui, request @ (owner, peer, _, _))) = active() else {
        return;
    };
    if ui.get_group_busy() || ui.get_confirm_open() || ui.get_invite_bot_busy() {
        return;
    }
    let initial = !ui.get_group_open();
    if initial {
        let channel = with_app(|app| app.chat_kind() == "channel").unwrap_or(false);
        if channel && !ui.get_info_channel_admin() {
            return;
        }
        ui.set_group_channel(channel);
    }
    ui.set_group_open(true);
    ui.set_group_busy(true);
    let q = ui.get_group_query().to_string();
    run(
        async move { Group::load(tg(), owner, peer, &q, list, page).await },
        move |result| {
            let Some(ui) = current(request) else { return };
            ui.set_group_busy(false);
            let group = match result {
                Ok(g) => Arc::new(g),
                Err(e) => {
                    if initial || e.code == "CHAT_ADMIN_REQUIRED" {
                        ui.invoke_close_group();
                    }
                    return error(e);
                }
            };
            if group.channel.is_some() != ui.get_group_channel() {
                ui.invoke_close_group();
                return;
            }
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
                        publisher: group.can(i, Publisher),
                        demote: group.can(i, Demote),
                    }
                })
                .collect();
            ui.set_group_rows(ModelRc::new(VecModel::from(rows)));
            ui.set_group_invite(group.rights.invite);
            ui.set_group_export(group.rights.link);
            ui.set_group_edit(group.rights.edit);
            ui.set_group_can_ban(group.channel_api() && group.rights.ban);
            ui.set_group_permissions(group.permissions().is_some());
            if let Some((invites, pins)) = group.permissions() {
                ui.set_group_allow_invites(invites);
                ui.set_group_allow_pins(pins);
            }
            ui.set_group_page(page);
            ui.set_group_more(group.more);
            ui.set_group_hidden(group.hidden);
            if list == 3 {
                ui.set_group_tab(3);
            } else if ui.get_group_tab() == 3 {
                ui.set_group_tab(2);
            }
            ui.set_group_list(list);
            ui.set_group_candidates(ModelRc::new(VecModel::from(
                group
                    .candidates
                    .iter()
                    .map(|g| g.label.as_str().into())
                    .collect::<Vec<slint::SharedString>>(),
            )));
            // Preserve drafts on search, but never silently rebase them onto changed server values.
            if initial || ui.get_group_original_title() != group.title.as_str() {
                ui.set_group_title(group.title.as_str().into());
                ui.set_group_original_title(group.title.as_str().into());
            }
            if initial || ui.get_group_original_about() != group.about.as_str() {
                ui.set_group_about(group.about.as_str().into());
                ui.set_group_original_about(group.about.as_str().into());
            }
            if let Some(ch) = &group.channel {
                ui.set_group_creator(ch.creator);
                ui.set_group_public_edit(ch.can_set_username);
                ui.set_group_can_hide(ch.can_hide());
                ui.set_group_aliases(ch.aliases);
                ui.set_group_signatures(ch.signatures);
                ui.set_group_profiles(ch.profiles);
                ui.set_group_protected(ch.protected);
                ui.set_group_discussion(
                    ch.discussion
                        .map(|v| v.to_string())
                        .unwrap_or_default()
                        .into(),
                );
                if initial || ui.get_group_original_handle() != ch.username.as_str() {
                    ui.set_group_handle(ch.username.as_str().into());
                    ui.set_group_original_handle(ch.username.as_str().into());
                }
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
                            return menus::toast(tr!("Use 1–128 characters for the name."));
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
                    "public" => {
                        let input = ui.get_group_handle();
                        let Ok(name) = channel_handle(&input) else { return menus::toast(tr!("Use 5–32 letters, digits or underscores. Start with a letter.")); };
                        (tr!("Make channel public"), format!("t.me/{name}"), Action::Username(name.to_owned()))
                    }
                    "private" => (tr!("Make channel private"), format!("@{}", ui.get_group_original_handle()), Action::Private),
                    "signatures" => (if ui.get_group_signatures() { tr!("Disable signatures and author profiles") } else { tr!("Sign messages") }, String::new(), Action::Signatures),
                    "profiles" => (if ui.get_group_profiles() { tr!("Hide author profiles") } else { tr!("Show author profiles") }, String::new(), Action::Profiles),
                    "protection" => (if ui.get_group_protected() { tr!("Allow saving content") } else { tr!("Restrict saving content") }, String::new(), Action::Protection),
                    "unlink" => (tr!("Unlink discussion group"), ui.get_group_discussion().to_string(), Action::Discussion(None)),
                    "discuss" => {
                        let Some(candidate) = group.candidates.get(i) else { return; };
                        (tr!("Link discussion group"), format!("{}\n{}", candidate.label, tr!("Channel posts will be forwarded to this group. Subscribers can see its messages.")), Action::Discussion(Some(i)))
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
                                if group.channel_api() {
                                    tr!("Promote to admin (invite users)")
                                } else {
                                    tr!("Promote to group admin")
                                },
                                Promote,
                            ),
                            "publisher" => (tr!("Promote to admin (post messages)"), Publisher),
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
        let channel = group.channel.is_some();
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
                        menus::toast(if channel {
                            tr!("Channel updated.")
                        } else {
                            tr!("Group updated.")
                        });
                        crate::profile::chat_changed();
                        if ui.get_group_list() == 3 {
                            load(0, 0);
                        } else {
                            load(ui.get_group_list(), ui.get_group_page());
                        }
                    }
                }
            },
        );
    });
}
fn error(e: UiError) {
    menus::toast(match e.code.as_str() {
        "USERNAME_INVALID"
        | "USERNAME_NOT_OCCUPIED"
        | "USERNAME_OCCUPIED"
        | "CHANNEL_HANDLE_INVALID" => tr!("Invalid or unavailable username."),
        "MEGAGROUP_PREHISTORY_HIDDEN" => tr!("Make the group history visible before linking it."),
        "INVITE_FAILED" | "USER_PRIVACY_RESTRICTED" => {
            tr!("Telegram could not add this person. Try an invite link.")
        }
        "CHAT_ADMIN_REQUIRED" => tr!("Permissions or settings changed. Reopen management."),
        _ => format::error(&e),
    });
}
