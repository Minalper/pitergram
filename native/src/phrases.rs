use crate::{AppWindow, menus, settings, tg, with_app};
use oxigram_core::{tr, vault};
use slint::{Model, ModelRc, SharedString, VecModel};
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

fn valid(phrase: &str) -> bool {
    phrase.chars().count() <= 80 && !phrase.chars().any(char::is_control)
}

fn decode(owner: i64, raw: &str) -> Option<[&str; 3]> {
    let (id, body) = raw.split_once('\n')?;
    let mut lines = body.split('\n');
    let values = [lines.next()?, lines.next()?, lines.next()?];
    (owner > 0
        && id == owner.to_string()
        && lines.next().is_none()
        && values.iter().all(|s| valid(s)))
    .then_some(values)
}

fn insert(text: &str, a: usize, b: usize, phrase: &str) -> Option<(String, i32)> {
    let (left, right) = (text.get(..a.min(b))?, text.get(a.max(b)..)?);
    Some((
        format!("{left}{phrase}{right}"),
        (left.len() + phrase.len()).try_into().ok()?,
    ))
}

fn show(ui: &AppWindow, values: [&str; 3]) {
    let rows = values
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(SharedString::from)
        .collect::<Vec<_>>();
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
        || !fs::symlink_metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= 1024)
    {
        return;
    }
    if let Ok(bytes) = vault::read_media(&file)
        && let Ok(raw) = std::str::from_utf8(&bytes)
        && let Some(values) = decode(owner, raw)
    {
        show(ui, values);
    }
}

fn save(values: [&str; 3]) -> io::Result<()> {
    let owner = with_app(|app| app.me_id).unwrap_or_default();
    if owner <= 0 || tg().is_locked() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let file = path()?;
    let raw = format!("{owner}\n{}", values.join("\n"));
    let len = raw.len();
    let bytes = vault::seal_media(raw.into_bytes());
    if tg().passcode_on() && bytes.len() == len {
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
    let values: [_; 3] = std::array::from_fn(|i| rows.row_data(i).unwrap_or_default());
    if rows.row_count() == 0 {
        forget_file();
    } else if save([&values[0], &values[1], &values[2]]).is_err() {
        forget_file();
        menus::toast(tr!("Could not save quick phrases"));
    }
}

pub fn wire(window: &AppWindow) {
    window.on_save_phrases(|a, b, c| {
        let Some(ui) = crate::ui() else { return };
        if !ui.get_phrases_allowed()
            || !ui.get_settings_open()
            || ui.get_settings_page() != "general"
        {
            return;
        }
        let values = [a.trim(), b.trim(), c.trim()];
        if !values.iter().all(|s| valid(s)) || save(values).is_err() {
            menus::toast(tr!("Could not save quick phrases"));
            return;
        }
        show(&ui, values);
        menus::toast(tr!("Saved"));
    });
    window.on_insert_phrase(|index, a, b| {
        let Some(ui) = crate::ui() else { return };
        if !ui.get_phrases_visible() || tg().is_locked() {
            return;
        }
        if let Some(phrase) = ui.get_phrases().row_data(index as usize)
            && let Some((text, cursor)) =
                insert(&ui.get_composer_text(), a as usize, b as usize, &phrase)
        {
            ui.invoke_close_commands();
            ui.invoke_insert_picker_text(text.into(), cursor);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_and_bounds() {
        let raw = "42\nПривет\n\n👍";
        assert_eq!(decode(42, raw), Some(["Привет", "", "👍"]));
        assert!(decode(43, raw).is_none());
        assert!(decode(42, &format!("{raw}\nextra")).is_none());
        assert!(decode(42, &format!("{raw}{}", "x".repeat(80))).is_none());
        assert!(decode(42, "42\n\n\n").is_some());
    }

    #[test]
    fn selection_is_utf8_and_reversible() {
        assert_eq!(insert("👍abc!", 7, 4, "да"), Some(("👍да!".into(), 8)));
        assert_eq!(insert("ab", 1, 1, "x"), Some(("axb".into(), 2)));
        assert_eq!(insert("👍", 1, 1, "x"), None);
    }
}
