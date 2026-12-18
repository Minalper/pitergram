use crate::{
    AppWindow, QuickPhrase, menus,
    messages::{self, Compose},
    settings, tg, with_app,
};
use oxigram_core::{tr, vault};
use slint::{Model, ModelRc, VecModel};
use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
};

fn path() -> io::Result<PathBuf> {
    Ok(settings::dir()
        .ok_or(io::ErrorKind::NotFound)?
        .join("quick-phrases.dat"))
}

fn valid(name: &str, text: &str) -> bool {
    !name.trim().is_empty()
        && !text.trim().is_empty()
        && name.chars().count() <= 80
        && text.encode_utf16().count() <= 4096
        && !name.chars().chain(text.chars()).any(char::is_control)
}

fn decode(owner: i64, raw: &str) -> Option<Vec<(&str, &str)>> {
    let (id, body) = raw.split_once('\n')?;
    if owner <= 0 {
        return None;
    }
    if id == owner.to_string() {
        let old: [&str; 3] = {
            let mut lines = body.split('\n');
            let slots = [lines.next()?, lines.next()?, lines.next()?];
            if lines.next().is_some() {
                return None;
            }
            slots
        };
        return old
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(|s| valid(s, s).then_some((s, s)))
            .collect();
    }
    if id != format!("v2:{owner}") {
        return None;
    }
    body.split_inclusive('\n')
        .map(|line| {
            let (name, text) = line.strip_suffix('\n')?.split_once('\t')?;
            valid(name, text).then_some((name, text))
        })
        .collect()
}

fn update<T>(rows: &mut Vec<T>, index: i32, value: Option<T>) -> bool {
    let i = index as usize;
    match value {
        Some(row) if index == -1 => rows.push(row),
        Some(row) if i < rows.len() => rows[i] = row,
        None if i < rows.len() => {
            rows.remove(i);
        }
        _ => return false,
    }
    true
}

// Bound untrusted local files, not the number of buttons.
const MAX_FILE: u64 = 64 * 1024 * 1024;

fn show(ui: &AppWindow, rows: Vec<QuickPhrase>) {
    ui.set_phrases(ModelRc::new(VecModel::from(rows)));
}

pub fn clear(ui: &AppWindow) {
    ui.set_phrases(Default::default());
}

pub fn forget_file() {
    if let Ok(file) = path() {
        let _ = fs::remove_file(file);
    }
}

pub fn load(ui: &AppWindow, owner: i64) {
    clear(ui);
    let Ok(file) = path() else { return };
    if tg().is_locked()
        || !fs::symlink_metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE)
    {
        return;
    }
    if let Ok(bytes) = vault::read_media(&file)
        && (!tg().passcode_on() || fs::metadata(&file).is_ok_and(|m| m.len() > bytes.len() as u64))
        && let Ok(raw) = std::str::from_utf8(&bytes)
        && let Some(values) = decode(owner, raw)
    {
        show(
            ui,
            values
                .into_iter()
                .map(|(name, text)| QuickPhrase {
                    name: name.into(),
                    text: text.into(),
                })
                .collect(),
        );
    }
}

fn save(rows: &[QuickPhrase]) -> io::Result<()> {
    let owner = with_app(|app| app.me_id).unwrap_or_default();
    if owner <= 0 || tg().is_locked() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let file = path()?;
    let mut raw = format!("v2:{owner}\n");
    for row in rows {
        raw.push_str(&row.name);
        raw.push('\t');
        raw.push_str(&row.text);
        raw.push('\n');
    }
    let len = raw.len();
    let bytes = vault::seal_media(raw.into_bytes());
    if bytes.len() as u64 > MAX_FILE || (tg().passcode_on() && bytes.len() == len) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let tmp = file.with_extension(format!("tmp-{}", std::process::id()));
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = options.create_new(true).write(true).open(&tmp)?;
    let result = out.write_all(&bytes).and_then(|_| out.sync_all());
    drop(out);
    let result = result.and_then(|_| fs::rename(&tmp, file));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

// The vault media key changes when a passcode is enabled, changed or removed.
pub fn rekey(ui: &AppWindow) {
    let rows = ui.get_phrases();
    if rows.row_count() == 0 {
        forget_file();
    } else if save(&rows.iter().collect::<Vec<_>>()).is_err() {
        forget_file();
        menus::toast(tr!("Could not save quick phrases"));
    }
}

pub fn wire(window: &AppWindow) {
    window.on_save_phrase(|index, name, text, delete| {
        let Some(ui) = crate::ui() else { return false };
        if !ui.get_phrases_allowed()
            || !ui.get_settings_open()
            || ui.get_settings_page() != "phrases"
            || tg().is_locked()
        {
            return false;
        }
        let mut rows = ui.get_phrases().iter().collect::<Vec<_>>();
        let (name, text) = (name.trim(), text.trim());
        let value = (!delete).then(|| QuickPhrase {
            name: name.into(),
            text: text.into(),
        });
        if (!delete && !valid(name, text))
            || !update(&mut rows, index, value)
            || save(&rows).is_err()
        {
            menus::toast(tr!("Could not save quick phrases"));
            return false;
        }
        show(&ui, rows);
        menus::toast(tr!("Saved"));
        true
    });
    window.on_send_phrase(|index| {
        let Some(ui) = crate::ui() else { return };
        if !ui.get_phrases_visible() || tg().is_locked() {
            return;
        }
        let Some(row) = ui.get_phrases().row_data(index as usize) else {
            return;
        };
        let Some((owner, Some(peer), generation, thread, compose)) =
            with_app(|app| (app.me_id, app.chat, app.generation, app.thread, app.compose))
        else {
            return;
        };
        if owner <= 0 || !valid(&row.name, &row.text) {
            return;
        }
        let reply = match compose {
            Compose::Edit(_) => return,
            Compose::Reply(id) => Some(id),
            Compose::None => thread,
        };
        let text = row.text.to_string();
        messages::run_send(
            async move { oxigram_core::chats::send_text(tg(), peer, &text, reply, true).await },
            move |sent| {
                with_app(|app| {
                    if tg().is_locked()
                        || app.me_id != owner
                        || app.generation != generation
                        || app.chat != Some(peer)
                        || app.thread != thread
                    {
                        return;
                    }
                    match sent {
                        Ok(row) => {
                            if matches!(compose, Compose::Reply(_)) && app.compose == compose {
                                app.compose = Compose::None;
                                if let Some(ui) = app.ui.upgrade() {
                                    ui.set_bar_mode(Default::default());
                                }
                            }
                            app.add_message(row);
                        }
                        Err(err) => app.chat_error(&err),
                    }
                });
            },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migration_and_unlimited() {
        assert_eq!(decode(42, "42\nПривет\n\n👍").unwrap().len(), 2);
        let raw = format!("v2:42\n{}", "Hi\tHello!\n".repeat(500));
        assert_eq!(decode(42, &raw).unwrap().len(), 500);
    }

    #[test]
    fn scoped_and_validated() {
        assert_eq!(
            decode(42, "42\nПривет\n\n👍").unwrap(),
            [("Привет", "Привет"), ("👍", "👍")]
        );
        for raw in [
            "43\na\nb\nc",
            "42\na\nb\nc\nd",
            "v2:43\na\tb\n",
            "v2:42\n \tb\n",
            "v2:42\na\tb",
            "v2:42\na\tb\tc\n",
        ] {
            assert!(decode(42, raw).is_none());
        }
        assert!(valid("ok", &"👍".repeat(2048)));
        assert!(!valid("ok", &"👍".repeat(2049)));
    }

    #[test]
    fn edits_do_not_overwrite_other_rows() {
        let mut rows = vec![1, 2];
        assert!(update(&mut rows, -1, Some(3)));
        assert!(update(&mut rows, 1, Some(4)));
        assert!(!update(&mut rows, 3, None));
        assert!(!update(&mut rows, -1, None));
        assert!(update(&mut rows, 0, None));
        assert_eq!(rows, [4, 3]);
    }
}
