//! Files (documents) in messages: the card in the bubble, downloading into
//! Downloads/Pitergram with progress and cancel, opening with the system's
//! application, "Показать в папке" and "Сохранить как…".
//!
//! Nothing downloads by itself: only a click on the card or the menu starts
//! it. What downloads, and where it went, lives here (not in the rows, which
//! Slint recreates while scrolling); rows read it when they are built.

use oxigram_core::downloads::{Attachment, directory, pin, regular, safe_name};
use oxigram_core::store::chats::MessageRow;
use oxigram_core::tr;
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::{FileItem, RUNTIME, downloads, ui, with_app};

thread_local! {
    static SAVED: RefCell<HashMap<(i64, i32), PathBuf>> = RefCell::new(HashMap::new());
    static PINNING: RefCell<HashSet<(i64, i32)>> = RefCell::new(HashSet::new());
}

pub fn wire(ui: &crate::AppWindow) {
    ui.on_file_click(click);
    downloads::wire(ui);
}

pub fn clear(ui: &crate::AppWindow) {
    PINNING.with_borrow_mut(HashSet::clear);
    SAVED.with_borrow_mut(HashMap::clear);
    downloads::clear(ui);
}

pub fn saved(key: (i64, i32), path: PathBuf) {
    SAVED.with_borrow_mut(|paths| paths.insert(key, path));
}

/// Whether a message is shown as a file card.
pub fn is_file(m: &MessageRow) -> bool {
    m.kind == "document"
}

/// The card of a file message, as the row shows it now.
pub fn item(m: &MessageRow) -> FileItem {
    let name = display_name(m);
    let total = m.file_size.max(0) as u64;
    let key = (m.peer_id, m.id);
    let (state, progress, bytes) = SAVED.with_borrow(|paths| {
        if let Some(status) = downloads::card(key) {
            return status;
        }
        // Matching a local filename and length does not identify a Telegram attachment.
        if paths.contains_key(&key) {
            (2, 1.0, total)
        } else {
            (0, 0.0, 0)
        }
    });
    let size = match (state, total) {
        (1, 0) => format!("{} …", crate::menus::format_size(bytes)),
        (1, _) => tr!(
            "{} of {}",
            crate::menus::format_size(bytes),
            crate::menus::format_size(total)
        ),
        (_, 0) => String::new(),
        _ => crate::menus::format_size(total),
    };
    FileItem {
        id: m.id,
        ext: extension(&name).into(),
        name: name.into(),
        size: size.into(),
        state,
        progress,
    }
}

/// The file's own name, or "File".
fn display_name(m: &MessageRow) -> String {
    let name = m.file_name.trim();
    if name.is_empty() {
        tr!("File")
    } else {
        name.to_owned()
    }
}

/// "PDF", "ZIP"… (at most 4 letters), or an empty string.
fn extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.chars().count() <= 4 => {
            ext.to_uppercase()
        }
        _ => String::new(),
    }
}

pub fn downloading() -> bool {
    PINNING.with_borrow(|pending| !pending.is_empty()) || downloads::busy()
}

/// Keep each account's downloads in its own directory.
fn default_dir() -> Option<PathBuf> {
    let root = dirs::download_dir()?.join("Pitergram");
    directory(&root).ok()?;
    crate::accounts::folder(&root, *crate::ACCOUNT.get()?).ok()
}

fn row_of(id: i32) -> Option<MessageRow> {
    with_app(|app| app.messages.iter().find(|m| m.id == id).cloned()).flatten()
}

/// Redraws the bubble of a message of the open chat.
pub fn refresh(peer: i64, id: i32) {
    with_app(|app| {
        if app.chat == Some(peer)
            && let Some(index) = app.messages.iter().position(|m| m.id == id)
        {
            app.refresh_row(index);
        }
    });
}

fn finished_path(key: (i64, i32)) -> Option<PathBuf> {
    SAVED.with_borrow(|paths| paths.get(&key).filter(|p| regular(p)).cloned())
}

/// A click on the card: download, cancel the download, or open the file.
fn click(id: i32) {
    if !downloads::allowed() {
        return;
    }
    let Some(row) = row_of(id) else { return };
    let key = (row.peer_id, id);
    if downloads::click(key) {
        return;
    }
    if let Some(path) = finished_path(key) {
        open(&path);
        return;
    }
    prepare(row, |row, original| {
        let Some(dir) = default_dir() else {
            crate::menus::toast(tr!("There is no Downloads folder"));
            return;
        };
        let name = safe_name(&row.file_name);
        downloads::enqueue(
            &row,
            original,
            dir,
            if name.is_empty() {
                default_name(&row)
            } else {
                name
            },
            None,
        );
    });
}

fn prepare(row: MessageRow, ready: fn(MessageRow, Attachment)) {
    let Some(owner) = with_app(|app| app.me_id).filter(|id| *id != 0) else {
        return;
    };
    let key = (row.peer_id, row.id);
    if !PINNING.with_borrow_mut(|pending| pending.insert(key)) {
        return;
    }
    let epoch = downloads::epoch();
    crate::run(
        async move {
            let result = pin(crate::tg(), owner, &row).await;
            (row, result)
        },
        move |(row, result)| {
            if epoch != downloads::epoch() {
                return;
            }
            PINNING.with_borrow_mut(|pending| pending.remove(&key));
            if !downloads::allowed() || with_app(|app| app.me_id) != Some(owner)
                || (crate::chat_password::protected(key.0) && with_app(|a| a.chat) != Some(Some(key.0)))
            {
                return;
            }
            match result {
                Ok(original) => ready(row, original),
                Err(err) => crate::menus::toast(&crate::format::error(&err)),
            }
        },
    );
}

/// Menu entries of a file message: "Показать в папке" once downloaded, and
/// "Сохранить как…".
pub fn menu_entries(m: &MessageRow) -> Vec<crate::MenuEntry> {
    use crate::context_menu::{SAVE, entry};
    let mut items = Vec::new();
    if !can_save(m) {
        return items;
    }
    if finished_path((m.peer_id, m.id)).is_some_and(|p| p.is_file()) {
        items.push(entry(
            "file-reveal",
            &tr!("Show in Folder"),
            crate::context_menu::OPEN,
        ));
    }
    items.push(entry("file-save-as", &tr!("Save As…"), SAVE));
    items
}

/// Files, videos, audio and photos can be saved; self-destructing media is
/// refused by the core.
fn can_save(m: &MessageRow) -> bool {
    matches!(
        m.kind.as_str(),
        "document" | "video" | "gif" | "audio" | "voice" | "round" | "photo"
    )
}

/// What the menu entries do.
pub fn menu_action(id: i32, action: &str) {
    if !downloads::allowed() {
        return;
    }
    let Some(row) = row_of(id) else { return };
    match action {
        "file-reveal" => {
            if let Some(path) = finished_path((row.peer_id, id)) {
                reveal(&path);
            }
        }
        "file-save-as" => prepare(row, save_as),
        _ => {}
    }
}

/// Asks where to save, then downloads there; the card shows the progress.
fn save_as(row: MessageRow, original: Attachment) {
    let epoch = downloads::epoch();
    let default = if row.file_name.trim().is_empty() {
        default_name(&row)
    } else {
        safe_name(&row.file_name)
    };
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title(tr!("Save As"))
        .set_file_name(&default);
    if let Some(dir) = dirs::download_dir() {
        dialog = dialog.set_directory(dir);
    }
    if let Some(ui) = ui()
        && let Some(with_parent) = ui
            .window()
            .with_winit_window(|w| dialog.clone().set_parent(w))
    {
        dialog = with_parent;
    }
    let Some(runtime) = RUNTIME.get() else { return };
    runtime.spawn(async move {
        let Some(file) = dialog.save_file().await else {
            return;
        };
        let path = file.path().to_path_buf();
        let _ = slint::invoke_from_event_loop(move || {
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                return;
            };
            if epoch != downloads::epoch() || !downloads::allowed() {
                return;
            }
            let Some(name) = name
                .to_str()
                .filter(|n| safe_name(n) == *n && !n.is_empty())
            else {
                crate::menus::toast(tr!("Invalid file name"));
                return;
            };
            let replace = path.metadata().ok().and_then(|m| m.modified().ok());
            downloads::enqueue(&row, original, dir.to_owned(), name.to_owned(), replace);
        });
    });
}

/// A name for media without one of its own ("video_123.mp4").
fn default_name(row: &MessageRow) -> String {
    let (base, ext) = match row.kind.as_str() {
        "photo" => ("photo", "jpg"),
        "video" | "gif" | "round" => ("video", "mp4"),
        "voice" => ("voice", "ogg"),
        "audio" => ("audio", "mp3"),
        _ => ("file", "bin"),
    };
    format!("{base}_{}.{ext}", row.id)
}

/// Opens a file with the system's application for it.
fn open(path: &Path) {
    // ShellExecuteW "open": the application associated with the file type.
    #[cfg(windows)]
    let result: Result<(), ()> = {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{PCWSTR, w};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let code = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide.as_ptr()),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 mean success.
        if code.0 as usize > 32 {
            Ok(())
        } else {
            Err(())
        }
    };
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open")
        .arg(path)
        .spawn()
        .map(drop)
        .map_err(drop);
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = std::process::Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map(drop)
        .map_err(drop);
    if result.is_err() {
        crate::menus::toast(tr!("Could not open the file"));
    }
}

pub fn reveal(path: &Path) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(dir) = path.parent() {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_is_short_and_upper() {
        assert_eq!(extension("report.pdf"), "PDF");
        assert_eq!(extension("archive.tar.gz"), "GZ");
        assert_eq!(extension("notes"), "");
        assert_eq!(extension(".bashrc"), "");
        assert_eq!(extension("x.verylong"), "");
    }

    #[test]
    fn safe_name_matches_the_core() {
        assert_eq!(safe_name("a:b?.txt"), "a_b_.txt");
        assert_eq!(safe_name("  x.txt. "), "x.txt");
    }
}
