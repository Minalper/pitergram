//! Telegram dialog filters. The selected folder ID is account-specific.

use std::cell::RefCell;

use oxigram_core::chats::{self, Folder, FolderChange};
use crate::{format, menus};
use oxigram_core::store::chats::DialogRow;
use oxigram_core::tr;
use slint::{ModelRc, VecModel};

use crate::{AppWindow, FolderTab, run, tg, ui, with_app};

const FILE: &str = "native-folder";

#[derive(Default)]
struct State {
    owner: i64,
    pending: bool,
    list: Vec<Folder>,
    /// 0 is "Все чаты".
    active: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinTarget {
    Global,
    Folder { id: i32, revision: u64, pinned: bool },
}

impl State {
    fn pin_target(&self, d: &DialogRow, folder_view: bool) -> Option<PinTarget> {
        if self.active == 0 { return Some(PinTarget::Global); }
        if !folder_view || self.active < 2 || self.pending { return None; }
        let f = self.list.iter().find(|f| f.id == self.active)?;
        let revision = f.revision?;
        in_folder(d, f).then(|| PinTarget::Folder {
            id: f.id, revision, pinned: f.include[..f.pinned_count].contains(&d.id),
        })
    }

    fn request(&mut self, owner: i64, busy: bool) -> bool {
        if owner == 0 || owner != self.owner { return false; }
        // A remote change during a read or write needs one trailing fetch.
        self.pending = busy;
        !busy
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn load_active(owner: i64) -> i32 {
    crate::settings::dir()
        .and_then(|dir| std::fs::read_to_string(dir.join(format!("{FILE}-{owner}"))).ok())
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

fn save_active(owner: i64, id: i32) {
    if let Some(dir) = crate::settings::dir() {
        let _ = std::fs::write(dir.join(format!("{FILE}-{owner}")), id.to_string());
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
    if folder.exclude_muted && dialog.muted && (!dialog.mentioned || dialog.archived) {
        return false;
    }
    if folder.exclude_read && dialog.unread == 0 && !dialog.mentioned {
        return false;
    }
    match dialog.kind.as_str() {
        "user" if dialog.bot => folder.bots,
        "saved" => folder.contacts,
        "user" if dialog.contact => folder.contacts,
        "user" => folder.non_contacts,
        "group" => folder.groups,
        "channel" => folder.channels,
        _ => false,
    }
}

/// The folder whose chats the list shows now; none for "Все чаты" (or when
/// the remembered folder no longer exists).
pub fn with_active<R>(f: impl FnOnce(Option<&Folder>) -> R) -> R {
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

pub fn sort_rows(rows: &mut [&DialogRow], folder: &Folder) {
    let pins = &folder.include[..folder.pinned_count];
    rows.sort_by_cached_key(|d| crate::pin_order(pins, d.id, false, d.last_date));
}

fn badge(dialogs: &[DialogRow], folder: Option<&Folder>, visible: impl Fn(i64) -> bool) -> i32 {
    dialogs.iter().filter(|d| {
        ((!d.muted && d.unread > 0) || (d.mentioned && (!d.muted || !d.archived)))
            && folder.map_or(!d.archived, |f| in_folder(d, f)) && visible(d.id)
    }).count() as i32
}

fn editor_index(list: &[Folder], edit: Option<(i32, u64)>) -> i32 {
    list.iter().position(|f| edit.is_some_and(|(id, rev)| f.id == id && f.revision == Some(rev)))
        .map_or(-1, |i| i as i32 + 1)
}

/// Redraws the tabs and their unread chat counts.
pub fn refresh_tabs(ui: &AppWindow, dialogs: &[DialogRow]) {
    let tabs: Vec<FolderTab> = STATE.with(|state| {
        let state = state.borrow();
        if state.list.is_empty() {
            return Vec::new();
        }
        let current = state.list.iter().any(|f| f.id == state.active);
        let mut tabs = vec![FolderTab { title: tr!("All Chats").into(), unread: badge(dialogs, None, |id| !crate::chat_password::protected(id)), on: !current }];
        for folder in &state.list {
            tabs.push(FolderTab {
                title: folder.title.as_str().into(),
                unread: badge(dialogs, Some(folder), |id| !crate::chat_password::protected(id)),
                on: current && folder.id == state.active,
            });
        }
        tabs
    });
    ui.set_folder_tabs(ModelRc::new(VecModel::from(tabs)));
    ui.set_folder_all(is_all());
}

pub fn start(owner: i64) {
    STATE.with(|state| *state.borrow_mut() = State {
        owner, active: load_active(owner), ..State::default()
    });
    load();
}

pub fn load() {
    refresh(false);
}

fn refresh(open: bool) {
    let Some(ui) = ui() else { return };
    if tg().is_locked() || (open && ui.get_stage() != "ready") { return; }
    let Some((me, epoch)) = with_app(|app| (app.me_id, app.dialogs_epoch)) else { return };
    if !STATE.with(|s| s.borrow_mut().request(me, ui.get_folders_busy())) { return; }
    ui.set_folders_busy(true);
    run(async move { chats::folders(tg(), me).await }, move |found| {
        if with_app(|app| (app.me_id, app.dialogs_epoch)) != Some((me, epoch)) { return; }
        let Some(ui) = crate::ui() else { return };
        ui.set_folders_busy(false);
        if STATE.with(|s| s.borrow().pending) { return refresh(open); }
        let list = match found {
            Ok(list) => list,
            Err(err) => return menus::toast(format::error(&err)),
        };
        let index = ui.get_folder_index();
        let next = STATE.with(|state| {
            let mut state = state.borrow_mut();
            let edit = state.list.get(index.wrapping_sub(1) as usize)
                .and_then(|f| Some((f.id, f.revision?)));
            if state.active != 0 && !list.iter().any(|f| f.id == state.active) {
                state.active = 0;
                save_active(state.owner, 0);
            }
            state.list = list;
            editor_index(&state.list, edit)
        });
        if index > 0 && ui.get_folders_open() {
            ui.set_folder_index(next);
            if next < 0 {
                ui.set_folder_name(Default::default());
                ui.set_folder_member(false);
                menus::toast(tr!("Folder changed. Please reopen it."));
            }
        }
        with_app(|app| app.refresh_dialogs());
        if open && ui.get_stage() == "ready" {
            ui.set_folder_index(-1);
            ui.set_folders_open(true);
        }
    });
}

pub fn clear(ui: &AppWindow) {
    STATE.with(|state| *state.borrow_mut() = State::default());
    ui.set_folders_open(false);
    ui.set_folders_busy(false);
    ui.set_folder_index(-1);
    ui.set_folder_name(Default::default());
    ui.set_folder_member(false);
    ui.set_folder_tabs(Default::default());
    ui.set_folder_all(true);
}

pub(crate) fn pin_target(app: &crate::App, d: &DialogRow) -> Option<PinTarget> {
    let ui = app.ui.upgrade()?;
    if ui.get_stage() != "ready" || ui.get_folders_open() { return None; }
    STATE.with(|s| {
        let state = s.borrow();
        if state.owner == 0 || state.owner != app.me_id { return None; }
        state.pin_target(d, app.filter.is_empty() && !app.show_archive && !ui.get_folders_busy())
    })
}

pub(crate) fn pick_pin(peer: i64, target: PinTarget, action: &str) {
    let Some(Some(session)) = with_app(|app| {
        (pin_target(app, app.dialog(peer)?) == Some(target)).then_some((app.me_id, app.dialogs_epoch))
    }) else { return };
    match target {
        PinTarget::Global => menus::dialog_action(peer, action),
        PinTarget::Folder { id, revision, pinned } if action == "folder-pin" => {
            submit(session, id, revision, FolderChange::Pin { chat: peer, pinned: !pinned });
        }
        _ => {}
    }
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
                    save_active(me, new_id);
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
                if err.code != "FILTER_CHANGED" {
                    if STATE.with(|s| s.borrow().pending) { load(); }
                    return;
                }
            }
        }
        ui.set_folders_open(false);
        load();
    });
}

pub fn wire(window: &AppWindow) {
    window.on_reorder_folder(|from, to| {
        let Some(ui) = ui() else { return };
        if from <= 0 || to <= 0 || from == to || ui.get_folders_busy() || tg().is_locked()
            || ui.get_stage() != "ready" || ui.get_space_open() || ui.get_streaming() { return; }
        let Some((me, epoch)) = with_app(|app| (app.me_id, app.dialogs_epoch)) else { return };
        let Some(ids) = STATE.with(|s| {
            let s = s.borrow();
            (s.owner == me && from.max(to) as usize <= s.list.len())
                .then(|| s.list.iter().map(|f| f.id).collect::<Vec<_>>())
        }) else { return };
        ui.set_folders_busy(true);
        run(async move { Folder::reorder(tg(), me, &ids, (from-1) as usize, (to-1) as usize).await }, move |result| {
            if with_app(|app| (app.me_id, app.dialogs_epoch)) != Some((me, epoch)) { return; }
            let Some(ui) = crate::ui() else { return };
            ui.set_folders_busy(false);
            if let Err(err) = result { menus::toast(format::error(&err)); }
            load();
        });
    });
    window.on_manage_folders(|| refresh(true));
    window.on_edit_folder(|index| {
        let Some(ui) = ui() else { return };
        if ui.get_stage() != "ready" || !ui.get_folders_open() { return; }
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
        if ui.get_stage() != "ready" || !ui.get_folders_open() { return; }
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
        if ui().is_none_or(|ui| ui.get_stage() != "ready") { return; }
        let changed = STATE.with(|state| {
            let mut state = state.borrow_mut();
            let id = if index <= 0 { 0 } else { state.list.get(index as usize - 1).map_or(0, |f| f.id) };
            let changed = state.active != id;
            state.active = id;
            if changed {
                save_active(state.owner, id);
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
            pinned_count: 0,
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
            mentioned: false,
            muted: false,
            contact: false,
            bot: false,
            presence: None,
            can_post: true,
        }
    }

    #[test]
    fn saved_messages_are_contacts_and_bots_are_separate() {
        let f = folder();
        assert!(in_folder(&dialog(1, "saved"), &f));
        assert!(!in_folder(&DialogRow { bot: true, contact: true, ..dialog(1, "user") }, &f));
    }

    #[test]
    fn pin_menu_tracks_folder_revision_not_global_pin_or_slot() {
        let mut state = State { owner: 10, list: vec![folder()], ..State::default() };
        let mut d = dialog(7, "group");
        d.pinned = true;
        assert_eq!(state.pin_target(&d, true), Some(PinTarget::Global));
        state.active = 2;
        let target = state.pin_target(&d, true);
        assert_eq!(target, Some(PinTarget::Folder { id: 2, revision: 1, pinned: false }));
        assert_eq!(state.pin_target(&d, false), None);
        state.pending = true;
        assert_eq!(state.pin_target(&d, true), None);
        state.pending = false;
        assert_eq!(state.pin_target(&dialog(9, "group"), true), None);
        state.list[0].revision = Some(2);
        assert_ne!(state.pin_target(&d, true), target);
        state.list[0].pinned_count = 1;
        d.pinned = false;
        assert_eq!(state.pin_target(&d, true), Some(PinTarget::Folder { id: 2, revision: 2, pinned: true }));
        state.list[0].revision = None;
        assert_eq!(state.pin_target(&d, true), None);
        state.active = 3;
        assert_eq!(state.pin_target(&d, true), None);
    }

    #[test]
    fn folder_pins_override_main_order_but_includes_do_not() {
        let mut f = folder();
        f.include = vec![5, 7, 3];
        let mut chats = [dialog(3, "group"), dialog(7, "group"), dialog(5, "group"), dialog(1, "group")];
        chats[0].pinned = true;
        chats[3].last_date = 90;
        let mut rows: Vec<_> = chats.iter().collect();
        for revision in [Some(1), None] {
            f.revision = revision;
            f.pinned_count = 2;
            sort_rows(&mut rows, &f);
            assert_eq!(rows.iter().map(|d| d.id).collect::<Vec<_>>(), [5, 7, 1, 3]);
        }
    }

    #[test]
    fn badges_count_chats_and_mentions_respect_archive() {
        let mut f = folder();
        f.exclude_read = true;
        let mut chats = [dialog(1, "group"), dialog(2, "group"), dialog(3, "channel")];
        chats[0].unread = 8;
        chats[1].muted = true;
        chats[2].unread = 1;
        assert!(!in_folder(&chats[1], &f));
        assert_eq!(badge(&chats, None, |_| true), 2);
        assert_eq!(badge(&chats, None, |id| id != 1), 1);
        assert_eq!(badge(&chats, Some(&f), |_| true), 1);
        chats[1].mentioned = true;
        assert!(in_folder(&chats[1], &f));
        assert_eq!(badge(&chats, Some(&f), |_| true), 2);
        chats[1].archived = true;
        assert!(!in_folder(&chats[1], &f));
        f.exclude_archived = false;
        assert!(!in_folder(&chats[1], &f));
        chats[0].archived = true;
        assert_eq!(badge(&chats, None, |_| true), 1);
    }

    #[test]
    fn reorder_tracks_edit_by_id_and_revision_not_slot() {
        let ordinary = folder();
        let shared = Folder { id: 3, revision: None, ..folder() };
        let mut list = vec![ordinary, shared];
        let edit = list[0].revision.map(|rev| (list[0].id, rev));
        list.swap(0, 1);
        assert_eq!(editor_index(&list, edit), 2);
        list[1].revision = Some(2);
        assert_eq!(editor_index(&list, edit), -1);
        list[1].revision = None;
        assert_eq!(editor_index(&list, edit), -1);
        list.pop();
        assert_eq!(editor_index(&list, edit), -1);
    }

    #[test]
    fn coalesce_remote_updates_and_ignore_locked_or_switched_accounts() {
        let mut state = State::default();
        assert!(!state.request(42, false));
        state.owner = 42;
        assert!(!state.request(43, false));
        assert!(state.request(42, false));
        assert!(!state.request(42, true));
        assert!(!state.request(42, true));
        assert!(state.pending);
        assert!(state.request(42, false));
        assert!(!state.pending);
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
