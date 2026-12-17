//! Chat folders (Telegram's dialog filters) as tabs above the chat list.
//! Same rules as `inFolder` in `src/lib/ipc.ts` of the WebView build; the
//! chosen tab is remembered in `native-folder` next to the settings.

use std::cell::RefCell;

use oxigram_core::chats::{self, Folder, FolderChange};
use crate::{format, menus};
use oxigram_core::store::chats::DialogRow;
use oxigram_core::tr;
use slint::{ModelRc, VecModel};

use crate::{AppWindow, FolderTab, run, tg, ui, with_app};

const FILE: &str = "native-folder";

struct State {
    list: Vec<Folder>,
    /// 0 is "Все чаты".
    active: i32,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { list: Vec::new(), active: load_active() });
}

fn load_active() -> i32 {
    crate::settings::dir()
        .and_then(|dir| std::fs::read_to_string(dir.join(FILE)).ok())
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

fn save_active(id: i32) {
    if let Some(dir) = crate::settings::dir() {
        let _ = std::fs::write(dir.join(FILE), id.to_string());
    }
}

/// Whether a chat belongs to a folder.
pub fn in_folder(dialog: &DialogRow, folder: &Folder) -> bool {
    if folder.exclude.contains(&dialog.id) {
        return false;
    }
    if folder.include.contains(&dialog.id) {
        return true;
    }
    if folder.exclude_archived && dialog.archived {
        return false;
    }
    if folder.exclude_muted && dialog.muted {
        return false;
    }
    if folder.exclude_read && dialog.unread == 0 {
        return false;
    }
    match dialog.kind.as_str() {
        "user" if dialog.bot => folder.bots,
        "user" if dialog.contact => folder.contacts,
        "user" => folder.non_contacts,
        "group" => folder.groups,
        "channel" => folder.channels,
        _ => false,
    }
}

/// The folder whose chats the list shows now; none for "Все чаты" (or when
/// the remembered folder no longer exists).
fn with_active<R>(f: impl FnOnce(Option<&Folder>) -> R) -> R {
    STATE.with(|state| {
        let state = state.borrow();
        f(state.list.iter().find(|folder| folder.id == state.active))
    })
}

/// Whether the main list (not the archive, not a search) shows this chat.
pub fn keep(dialog: &DialogRow) -> bool {
    with_active(|folder| match folder {
        Some(folder) => in_folder(dialog, folder),
        None => !dialog.archived,
    })
}

/// "Все чаты" is the one showing, so the archive row belongs to the list.
pub fn is_all() -> bool {
    with_active(|folder| folder.is_none())
}

/// Redraws the tabs and their unread counters (chats with unread messages,
/// not muted ones, as in the WebView build).
pub fn refresh_tabs(ui: &AppWindow, dialogs: &[DialogRow]) {
    let tabs: Vec<FolderTab> = STATE.with(|state| {
        let state = state.borrow();
        if state.list.is_empty() {
            return Vec::new();
        }
        let current = state.list.iter().any(|f| f.id == state.active);
        let mut tabs = vec![FolderTab { title: tr!("All Chats").into(), unread: 0, on: !current }];
        for folder in &state.list {
            let unread = dialogs
                .iter()
                .filter(|d| d.unread > 0 && !d.muted && in_folder(d, folder))
                .count();
            tabs.push(FolderTab {
                title: folder.title.as_str().into(),
                unread: unread as i32,
                on: current && folder.id == state.active,
            });
        }
        tabs
    });
    ui.set_folder_tabs(ModelRc::new(VecModel::from(tabs)));
    ui.set_folder_all(is_all());
}

pub fn load() {
    refresh(false);
}

fn refresh(open: bool) {
    let Some(ui) = ui() else { return };
    if ui.get_folders_busy() || (open && ui.get_stage() != "ready") { return; }
    let Some((me, epoch)) = with_app(|app| (app.me_id, app.dialogs_epoch)) else { return };
    ui.set_folders_busy(true);
    run(async move { chats::folders(tg(), me).await }, move |found| {
        if with_app(|app| (app.me_id, app.dialogs_epoch)) != Some((me, epoch)) { return; }
        let Some(ui) = crate::ui() else { return };
        ui.set_folders_busy(false);
        let list = match found {
            Ok(list) => list,
            Err(err) => return menus::toast(format::error(&err)),
        };
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            if state.active != 0 && !list.iter().any(|f| f.id == state.active) {
                state.active = 0;
                save_active(0);
            }
            state.list = list;
        });
        with_app(|app| app.refresh_dialogs());
        if open && ui.get_stage() == "ready" {
            ui.set_folder_index(-1);
            ui.set_folders_open(true);
        }
    });
}

pub fn clear(ui: &AppWindow) {
    STATE.with(|state| state.borrow_mut().list.clear());
    ui.set_folders_open(false);
    ui.set_folders_busy(false);
    ui.set_folder_index(-1);
    ui.set_folder_name(Default::default());
    ui.set_folder_member(false);
    ui.set_folder_tabs(Default::default());
    ui.set_folder_all(true);
}

fn submit((me, epoch): (i64, u64), id: i32, revision: u64, change: FolderChange) {
    let Some(ui) = ui() else { return };
    if ui.get_folders_busy() || ui.get_stage() != "ready" { return; }
    if with_app(|app| (app.me_id, app.dialogs_epoch)) != Some((me, epoch)) { return; }
    ui.set_folders_busy(true);
    run(async move { chats::change_folder(tg(), me, id, revision, change).await }, move |result| {
        if with_app(|app| (app.me_id, app.dialogs_epoch)) != Some((me, epoch)) { return; }
        let Some(ui) = crate::ui() else { return };
        ui.set_folders_busy(false);
        match result {
            Ok(new_id) => {
                if id == 0 {
                    STATE.with(|state| state.borrow_mut().active = new_id);
                    save_active(new_id);
                }
            }
            Err(err) => {
                menus::toast(match err.code.as_str() {
                    "FILTER_TITLE_INVALID" => tr!("Enter a folder name (1–12 characters)."),
                    "FILTER_INCLUDE_EMPTY" => tr!("A folder needs a chat or category."),
                    "FILTER_FORMATTED" => tr!("Rename formatted titles in Telegram."),
                    "FILTER_CHANGED" => tr!("Folder changed. Please reopen it."),
                    "FILTERS_TOO_MUCH" => tr!("Telegram folder limit reached."),
                    _ => format::error(&err),
                });
                if err.code != "FILTER_CHANGED" { return; }
            }
        }
        ui.set_folders_open(false);
        load();
    });
}

pub fn wire(window: &AppWindow) {
    window.on_manage_folders(|| refresh(true));
    window.on_edit_folder(|index| {
        let Some(ui) = ui() else { return };
        let edit = STATE.with(|state| {
            let state = state.borrow();
            let folder = state.list.get(index.wrapping_sub(1) as usize);
            if index != 0 && folder.is_none_or(|f| f.revision.is_none()) {
                return None;
            }
            let member = with_app(|app| app.chat.and_then(|peer| app.dialog(peer))
                .is_some_and(|d| folder.is_some_and(|f| in_folder(d, f)))).unwrap_or(false);
            Some((member, folder.map_or("", |f| f.title.as_str()).into()))
        });
        let Some((member, name)) = edit else { return menus::toast(tr!("Shared folders are read-only.")) };
        ui.set_folder_member(member);
        ui.set_folder_name(name);
        ui.set_folder_index(index);
    });
    window.on_folder_action(|action, options| {
        let Some(ui) = ui() else { return };
        let Some((session, chat)) = with_app(|app| ((app.me_id, app.dialogs_epoch), app.chat)) else { return };
        let index = ui.get_folder_index();
        let name = ui.get_folder_name().to_string();
        if index == 0 && action == "create" {
            return submit(session, 0, 0, FolderChange::Create {
                name, categories: [options.contacts, options.others, options.groups, options.channels, options.bots],
                chat: chat.filter(|_| options.current),
            });
        }
        let Some((id, revision, title)) = STATE.with(|state| {
            let state = state.borrow();
            let f = state.list.get(index.wrapping_sub(1) as usize)?;
            Some((f.id, f.revision?, f.title.clone()))
        }) else { return };
        match action.as_str() {
            "rename" => submit(session, id, revision, FolderChange::Rename(name)),
            "member" => if let Some(chat) = chat {
                submit(session, id, revision, FolderChange::Membership { chat, add: !ui.get_folder_member() });
            },
            "delete" => menus::confirm(&tr!("Delete folder?"), &tr!("Delete folder «{}»? Chats will be kept.", title),
                &tr!("Delete"), "", move |_| submit(session, id, revision, FolderChange::Delete)),
            _ => {}
        }
    });

    window.on_pick_folder(|index| {
        let changed = STATE.with(|state| {
            let mut state = state.borrow_mut();
            let id = if index <= 0 { 0 } else { state.list.get(index as usize - 1).map_or(0, |f| f.id) };
            let changed = state.active != id;
            state.active = id;
            if changed {
                save_active(id);
            }
            changed
        });
        if changed {
            with_app(|app| app.refresh_dialogs());
            if let Some(ui) = ui() {
                ui.invoke_scroll_dialogs_top();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> Folder {
        Folder {
            id: 2,
            revision: Some(1),
            title: "Работа".into(),
            emoticon: None,
            contacts: true,
            non_contacts: false,
            groups: true,
            channels: false,
            bots: false,
            exclude_muted: true,
            exclude_read: false,
            exclude_archived: true,
            include: vec![7],
            exclude: vec![9],
        }
    }

    fn dialog(id: i64, kind: &str) -> DialogRow {
        DialogRow {
            id,
            kind: kind.into(),
            title: String::new(),
            last_text: String::new(),
            last_date: 0,
            last_outgoing: false,
            last_id: 0,
            unread: 0,
            pinned: false,
            archived: false,
            photo_id: None,
            read_outbox: 0,
            read_inbox: 0,
            unread_reactions: 0,
            muted: false,
            contact: false,
            bot: false,
            presence: None,
            can_post: true,
        }
    }

    #[test]
    fn rules_follow_the_webview_build() {
        let f = folder();
        assert!(in_folder(&dialog(1, "group"), &f));
        assert!(!in_folder(&dialog(1, "channel"), &f));
        assert!(!in_folder(&dialog(1, "user"), &f), "not a contact");
        assert!(in_folder(&DialogRow { contact: true, ..dialog(1, "user") }, &f));
        // Listed by hand, whatever the kind or flags
        assert!(in_folder(&DialogRow { muted: true, ..dialog(7, "channel") }, &f));
        // Excluded wins over the kind
        assert!(!in_folder(&dialog(9, "group"), &f));
        assert!(!in_folder(&DialogRow { muted: true, ..dialog(1, "group") }, &f));
        assert!(!in_folder(&DialogRow { archived: true, ..dialog(1, "group") }, &f));
    }
}
