//! Right-click menus, drawn by the window itself rather than by the platform.

use slint::{ModelRc, VecModel};

use crate::{AppWindow, MenuEntry, menus, messages, with_app};
use crate::folders::{self, PinTarget};
use oxigram_core::tr;

// 24x24 stroke icons, the same paths as the web client's context menu.
pub(crate) const OPEN: &str = "M5 12h14M13 6l6 6-6 6";
const PIN: &str = "M9 4h6l-1 6 3 3v2H7v-2l3-3-1-6zM12 15v5";
const UNPIN: &str = "M9 4h6l-1 6 3 3v2H7v-2l3-3-1-6zM12 15v5M4 4l16 16";
const READ: &str = "M3 12.5l4 4 7-9M11 15l2 2 8-10";
const UNREAD: &str = "M12 7a5 5 0 1 0 0 10 5 5 0 0 0 0-10z";
const ARCHIVE: &str = "M4 5h16v4H4zM5 9v10h14V9M10 13h4";
const UNARCHIVE: &str = "M4 5h16v4H4zM5 9v10h14V9M12 17v-5M9.5 14.5 12 12l2.5 2.5";
const CLEAR: &str = "M5 7h14M10 7V4h4v3M7 7l1 13h8l1-13M10 11v6M14 11v6";
const DELETE: &str = "M5 7h14M10 7V4h4v3M7 7l1 13h8l1-13";
const LEAVE: &str = "M10 4H5v16h5M14 8l4 4-4 4M18 12H9";
const REPLY: &str = "M10 7 4 12l6 5v-3c5 0 8 1 10 5 0-6-3-10-10-10V7z";
/// A text cursor between selection handles.
const SELECT: &str = "M9 4h6M9 20h6M12 4v16";
pub(crate) const COPY: &str = "M8 8h11v12H8zM5 16V4h11";
const LINK: &str = "M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71";
const EDIT: &str = "M4 20h4L19 9l-4-4L4 16v4zM13 7l4 4";
pub(crate) const FORWARD: &str = "M14 7l6 5-6 5v-3c-5 0-8 1-10 5 0-6 3-10 10-10V7z";
/// A ticked circle.
const CHOOSE: &str = "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM8 12.5l3 3 5-6";
pub(crate) const SAVE: &str = "M12 4v11M7 10l5 5 5-5M5 19h14";
const MUTE: &str = "M11 5 6 9H3v6h3l5 4V5zM16 9l5 6M21 9l-5 6";
const UNMUTE: &str = "M11 5 6 9H3v6h3l5 4V5zM15.5 8.5a5 5 0 0 1 0 7M18.5 5.5a9 9 0 0 1 0 13";

/// What the open menu acts on.
#[derive(Clone, Copy)]
pub(crate) enum MenuTarget {
    /// A chat in the list, by peer ID.
    Dialog(i64, Option<PinTarget>),
    /// A message of the open chat.
    Message(i32),
    /// The picture open in the viewer, by message ID.
    Viewer(i32),
}

pub(crate) fn entry(id: &str, label: &str, icon: &str) -> MenuEntry {
    MenuEntry { id: id.into(), label: label.into(), icon: icon.into(), danger: false }
}

fn danger(id: &str, label: &str, icon: &str) -> MenuEntry {
    MenuEntry { danger: true, ..entry(id, label, icon) }
}

fn separator() -> MenuEntry {
    entry("-", "", "")
}

impl crate::App {
    // Message IDs can be reused by the next chat, including after a lock.
    pub(crate) fn change_chat_generation(&mut self) {
        self.generation += 1;
        self.allowed = crate::reactions::Allowed::Unknown;
        self.pending_reactions.clear();
        self.menu_target = None;
        self.linked_group = None;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_info_discussion(false);
            ui.set_in_discussion(self.thread.is_some());
            ui.set_chat_protected(self.chat.is_some_and(crate::chat_password::protected));
            ui.set_info_media_items(Default::default());
            ui.set_info_title(Default::default());
            ui.set_info_subtitle(Default::default());
            ui.set_info_photo(Default::default());
            ui.set_info_has_photo(false);
            ui.set_pinned_title(Default::default());
            ui.set_pinned_text(Default::default());
            ui.set_info_media_tabs(Default::default());
            ui.set_info_lines(Default::default());
            ui.set_bar_title(Default::default());
            ui.set_bar_text(Default::default());
            ui.set_forward_open(false);
            ui.set_forward_items(Default::default());
            self.forward_ids.clear();
            self.forward_shown.clear();
            crate::polls::clear(&ui);
            crate::invite_bot::clear(&ui);
            if ui.get_schedule_open() {
                if ui.get_confirm_open() {
                    self.pending = None;
                    ui.set_confirm_open(false);
                    ui.set_confirm_text(Default::default());
                }
                crate::scheduled::clear(&ui);
            }
            ui.set_menu_open(false);
            ui.set_menu_expanded(false);
            ui.set_menu_items(ModelRc::default());
            ui.set_menu_reactions(ModelRc::default());
            ui.set_menu_reaction_mine(Default::default());
        }
    }
}

pub(crate) fn show(items: Vec<MenuEntry>, target: MenuTarget, x: f32, y: f32) {
    with_app(|app| {
        app.menu_target = Some(target);
        if let Some(ui) = app.ui.upgrade() {
            ui.set_menu_items(ModelRc::new(VecModel::from(items)));
            // The quick reactions row belongs to message menus only.
            ui.set_menu_expanded(false);
            ui.set_menu_reaction_mine(Default::default());
            ui.set_menu_reactions(ModelRc::default());
            if let MenuTarget::Message(id) = target {
                crate::reactions::load_allowed(app);
                crate::reactions::fill_menu(app, &ui, id);
            }
            ui.set_menu_x(x);
            ui.set_menu_y(y);
            ui.set_menu_open(true);
        }
    });
}

pub fn wire(ui: &AppWindow) {
    ui.on_dialog_menu(|index, x, y| {
        let found = with_app(|app| {
            let peer = app.shown.get(index as usize).copied()?;
            let d = app.dialog(peer)?;
            Some((d.clone(), app.local_pins.contains(&peer), folders::pin_target(app, d)))
        })
        .flatten();
        let Some((d, local, pin)) = found else { return };
        let mut items = vec![entry("open", &tr!("Open"), OPEN)];
        if crate::chat_password::protected(d.id) && with_app(|a| a.chat) != Some(Some(d.id)) {
            show(items, MenuTarget::Dialog(d.id, None), x, y);
            return;
        }
        if let Some(target) = pin {
            items.push(match target {
                PinTarget::Folder { pinned: true, .. } => entry("folder-pin", &tr!("Unpin from folder"), UNPIN),
                PinTarget::Folder { .. } => entry("folder-pin", &tr!("Pin in folder"), PIN),
                PinTarget::Global if local => entry("unpin-local", &tr!("Unpin locally"), UNPIN),
                PinTarget::Global if d.pinned => entry("unpin", &tr!("Unpin"), UNPIN),
                PinTarget::Global => entry("pin", &tr!("Pin"), PIN),
            });
        }
        items.extend([
            if d.unread > 0 {
                entry("read", &tr!("Mark as Read"), READ)
            } else {
                entry("unread", &tr!("Mark as Unread"), UNREAD)
            },
            if d.archived { entry("archive", &tr!("Unarchive"), UNARCHIVE) } else { entry("archive", &tr!("Archive"), ARCHIVE) },
        ]);
        if d.kind != "saved" {
            items.push(if d.muted {
                entry("mute", &tr!("Unmute"), UNMUTE)
            } else {
                entry("mute", &tr!("Mute"), MUTE)
            });
        }
        items.push(separator());
        if d.kind != "channel" {
            items.push(danger("clear", &tr!("Clear History"), CLEAR));
        }
        items.push(match d.kind.as_str() {
            "group" => danger("delete", &tr!("Leave Group"), LEAVE),
            "channel" => danger("delete", &tr!("Leave Channel"), LEAVE),
            _ => danger("delete", &tr!("Delete Chat"), DELETE),
        });
        show(items, MenuTarget::Dialog(d.id, pin), x, y);
    });

    ui.on_message_menu(|id, x, y| {
        let found = with_app(|app| {
            let m = app.messages.iter().find(|m| m.id == id).cloned()?;
            let can_post = app.chat.and_then(|peer| app.dialog(peer)).is_none_or(|d| d.can_post);
            Some((m, can_post))
        })
        .flatten();
        let Some((m, can_post)) = found else { return };
        // A channel read by a subscriber: only reading actions make sense.
        let mut items = Vec::new();
        if can_post {
            items.push(entry("reply", &tr!("Reply"), REPLY));
        }
        if m.kind == "photo" && m.playable {
            items.push(entry("copy-image", &tr!("Copy Image"), COPY));
        }
        if !m.text.is_empty() {
            items.push(entry("copy", &tr!("Copy Text"), COPY));
            items.push(entry("select", &tr!("Select Text"), SELECT));
        }
        if can_post && m.outgoing && m.kind == "text" {
            items.push(entry("edit", &tr!("Edit"), EDIT));
        }
        if can_post {
            items.push(entry("pin", &tr!("Pin"), PIN));
        }
        if m.peer_id <= -1_000_000_000_000 {
            items.push(entry("copy-msg-link", &tr!("Copy Message Link"), LINK));
        }
        items.extend(crate::files::menu_entries(&m));
        // One entry per link (up to three), with the address when several.
        let message_links = crate::links::links(&m);
        for (index, link) in message_links.iter().take(3).enumerate() {
            let label = if message_links.len() == 1 {
                tr!("Copy Link")
            } else {
                let short: String = link.copy.chars().take(28).collect();
                let more = if link.copy.chars().count() > 28 { "…" } else { "" };
                tr!("Copy: {}", format!("{short}{more}"))
            };
            items.push(entry(&format!("link-{index}"), &label, COPY));
        }
        items.push(entry("forward", &tr!("Forward"), FORWARD));
        items.push(entry("choose", &tr!("Select"), CHOOSE));
        if can_post {
            items.push(separator());
            items.push(danger("delete", &tr!("Delete"), DELETE));
        }
        show(items, MenuTarget::Message(id), x, y);
    });

    ui.on_menu_pick(|id| {
        let target = with_app(|app| app.menu_target.take()).flatten();
        match target {
            Some(MenuTarget::Dialog(peer, pin)) => match id.as_str() {
                "folder-pin" | "pin" | "unpin" | "unpin-local" => {
                    if let Some(target) = pin { folders::pick_pin(peer, target, id.as_str()); }
                }
                action => menus::dialog_action(peer, action),
            },
            Some(MenuTarget::Message(message)) if id == "copy-image" => crate::pictures::copy_message_image(message),
            Some(MenuTarget::Message(message)) if id == "choose" => crate::select::start(message),
            Some(MenuTarget::Message(message)) if id.starts_with("file-") => crate::files::menu_action(message, id.as_str()),
            Some(MenuTarget::Message(message)) if id.starts_with("link-") => crate::links::copy_link(message, id.as_str()),
            Some(MenuTarget::Message(message)) => messages::message_action(message, id),
            Some(MenuTarget::Viewer(message)) => crate::pictures::viewer_action(message, id.as_str()),
            None => {}
        }
    });
}
