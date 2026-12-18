use crate::{AppWindow, ProfileTint, format, menus, run, tg, with_app};
use oxigram_core::{profile_tools as api, tr, vault};
use slint::{Model, ModelRc, VecModel};
use std::{fs, path::PathBuf};

fn ready(ui: &AppWindow) -> bool {
    ui.get_stage() == "ready" && !ui.get_space_open() && !ui.get_streaming() && !tg().is_locked()
}

type Chat = (i64, i64, u64, i32);
fn chat() -> Option<(AppWindow, Chat)> {
    with_app(|app| {
        let ui = app.ui.upgrade()?;
        let peer = app.chat?;
        if !ready(&ui)
            || !ui.get_info_open()
            || !ui.get_chat_open()
            || peer <= 0
            || peer == app.me_id
            || app.chat_kind() != "user"
            || ui.get_chat_protected() != crate::chat_password::protected(peer)
        {
            return None;
        }
        let key = (app.me_id, peer, app.generation, ui.get_invite_bot_epoch());
        Some((ui, key))
    })?
}

fn block(key: Chat, change: Option<bool>) {
    let Some((ui, _)) = chat().filter(|(ui, k)| {
        *k == key && ui.get_block_state() != "busy" && ui.get_chat_password_mode().is_empty()
    }) else {
        return;
    };
    ui.set_block_state("busy".into());
    run(api::blocked(tg(), key.0, key.1, change), move |result| {
        let Some((ui, _)) = chat().filter(|(_, k)| *k == key) else {
            return;
        };
        match result {
            Ok(blocked) => ui.set_block_state(if blocked { "blocked" } else { "allowed" }.into()),
            Err(err) => {
                ui.set_block_state("retry".into());
                if change.is_some() {
                    menus::toast(format::error(&err));
                }
            }
        }
    });
}

fn toggle() {
    let Some((ui, key)) = chat() else { return };
    if ui.get_confirm_open() || !ui.get_chat_password_mode().is_empty() {
        return;
    }
    let (change, title, question) = match ui.get_block_state().as_str() {
        "retry" => return block(key, None),
        "allowed" => (
            true,
            tr!("Block user"),
            tr!("Block {} on Telegram?", ui.get_info_title()),
        ),
        "blocked" => (
            false,
            tr!("Unblock user"),
            tr!("Unblock {} on Telegram?", ui.get_info_title()),
        ),
        _ => return,
    };
    menus::confirm(&title, &question, &title, "", move |_| {
        block(key, Some(change))
    });
}

type Settings = (i64, i32);
fn settings() -> Option<(AppWindow, Settings)> {
    with_app(|app| {
        let ui = app.ui.upgrade()?;
        let key = (app.me_id, ui.get_banner_epoch());
        (app.me_id > 0 && ready(&ui) && ui.get_settings_open()).then_some((ui, key))
    })?
}

fn current(key: Settings) -> Option<AppWindow> {
    settings().and_then(|(ui, k)| (key == k).then_some(ui))
}

fn load_colors(ui: &AppWindow, key: Settings) {
    ui.set_color_busy(true);
    run(api::palette(tg(), key.0), move |result| {
        let Some(ui) = current(key) else { return };
        ui.set_color_busy(false);
        match result {
            Ok(list) => {
                let index = list
                    .colors
                    .iter()
                    .position(|(id, _)| Some(*id) == list.current);
                let colors: Vec<_> = list
                    .colors
                    .into_iter()
                    .map(|(id, rgb)| ProfileTint {
                        id,
                        tint: slint::Color::from_argb_encoded(0xff000000 | rgb as u32),
                    })
                    .collect();
                ui.set_profile_colors(ModelRc::new(VecModel::from(colors)));
                ui.set_profile_color(index.map_or(-1, |i| i as i32));
            }
            Err(err) => menus::toast(if err.code == "COLLECTIBLE_COLOR" {
                tr!("Collectible colors cannot be edited here.")
            } else {
                format::error(&err)
            }),
        }
    });
}

fn change_color(index: i32) {
    let Some((ui, key)) = settings() else { return };
    if ui.get_color_busy() || ui.get_confirm_open() {
        return;
    }
    if index == -2 {
        return load_colors(&ui, key);
    }
    let id = if index == -1 {
        None
    } else {
        let Some(choice) = ui.get_profile_colors().row_data(index as usize) else {
            return;
        };
        Some(choice.id)
    };
    menus::confirm(
        &tr!("Telegram profile color"),
        &tr!("Change your public profile color on Telegram? Premium may be required."),
        &tr!("Apply"),
        "",
        move |_| {
            let Some(ui) = current(key) else { return };
            ui.set_color_busy(true);
            run(api::set_color(tg(), key.0, id), move |result| {
                let Some(ui) = current(key) else { return };
                ui.set_color_busy(false);
                match result {
                    Ok(()) => ui.set_profile_color(index),
                    Err(err) => menus::toast(if err.code == "PREMIUM_ACCOUNT_REQUIRED" {
                        tr!("Telegram Premium is required.")
                    } else {
                        format::error(&err)
                    }),
                }
            });
        },
    );
}

fn path(owner: i64) -> PathBuf {
    tg().cache_dir.join(format!("banner-{owner}.rgb"))
}

fn show(ui: &AppWindow, bytes: &[u8]) {
    let valid = bytes.len() == (W * H * 3) as usize;
    ui.set_has_banner(valid);
    ui.set_banner(if valid {
        slint::Image::from_rgb8(slint::SharedPixelBuffer::clone_from_slice(bytes, W, H))
    } else {
        Default::default()
    });
}

fn save(owner: i64, pixels: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    fs::create_dir_all(&tg().cache_dir)?;
    let path = path(owner);
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let bytes = vault::seal_media([b"RGB".as_slice(), pixels].concat());
    if tg().passcode_on() && bytes.starts_with(b"RGB") {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(&bytes);
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, &path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn pick(remove: bool) {
    let Some((ui, key)) = settings() else { return };
    if ui.get_banner_busy() || ui.get_passcode_busy() {
        return;
    }
    if remove {
        if let Err(e) = fs::remove_file(path(key.0))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return menus::toast(tr!("Could not remove the banner."));
        }
        return show(&ui, &[]);
    }
    ui.set_banner_busy(true);
    run(
        async {
            let file = rfd::AsyncFileDialog::new()
                .add_filter("JPEG, PNG", &["jpeg", "jpg", "png"])
                .pick_file()
                .await?;
            Some(
                tokio::task::spawn_blocking(move || decode(file.path()))
                    .await
                    .ok()
                    .flatten(),
            )
        },
        move |result| {
            let Some(ui) = current(key) else { return };
            ui.set_banner_busy(false);
            if ui.get_passcode_busy() {
                return;
            }
            match result {
                None => (),
                Some(None) => {
                    menus::toast(tr!("Choose a JPEG or PNG up to 8 MB and 8 megapixels."))
                }
                Some(Some(pixels)) => {
                    if save(key.0, &pixels).is_ok() {
                        show(&ui, &pixels)
                    } else {
                        menus::toast(tr!("Could not save the banner."))
                    }
                }
            }
        },
    );
}

fn clear_banner(ui: &AppWindow) {
    ui.set_banner_epoch(ui.get_banner_epoch().wrapping_add(1));
    ui.set_banner_busy(false);
    ui.set_color_busy(false);
    ui.set_profile_color(-1);
    ui.set_profile_colors(Default::default());
    show(ui, &[]);
}

pub fn clear(ui: &AppWindow) {
    ui.set_block_state(Default::default());
    clear_banner(ui);
}

pub fn wire(window: &AppWindow) {
    window.on_block_context(|| {
        if let Some((_, key)) = chat() {
            block(key, None)
        }
    });
    window.on_toggle_block(toggle);
    window.on_change_color(change_color);
    window.on_pick_banner(pick);
    window.on_banner_context(|| {
        let Some(ui) = crate::ui() else { return };
        clear_banner(&ui);
        let Some((_, key)) = settings() else { return };
        let file = path(key.0);
        if fs::symlink_metadata(&file)
            .is_ok_and(|m| m.is_file() && m.len() <= (W * H * 3 + 128) as u64)
            && let Ok(bytes) = vault::read_media(&file)
            && let Some(rgb) = bytes.strip_prefix(b"RGB")
        {
            show(&ui, rgb);
        }
        load_colors(&ui, key);
    });
}

fn allowed(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= 8192 && h <= 8192 && w * h <= 8_000_000
}

const W: u32 = 640;
const H: u32 = 224;
const LIMIT: u64 = 8 << 20;

fn decode(path: &std::path::Path) -> Option<Vec<u8>> {
    use image::{ImageFormat, ImageReader};
    use std::io::{Cursor, Read};
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    let format = image::guess_format(&bytes).ok()?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return None;
    }
    let reader = || ImageReader::with_format(Cursor::new(&bytes), format);
    let (w, h) = reader().into_dimensions().ok()?;
    if !allowed(w, h) {
        return None;
    }
    let mut r = reader();
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(32 << 20);
    r.limits(limits);
    let img = r.decode().ok()?;
    // Crop before scaling so thin inputs cannot create huge intermediate images.
    let cw = w.min((h * W / H).max(1));
    let ch = h.min((w * H / W).max(1));
    Some(
        img.crop_imm((w - cw) / 2, (h - ch) / 2, cw, ch)
            .resize_exact(W, H, image::imageops::FilterType::Triangle)
            .into_rgb8()
            .into_raw(),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn banner_bounds() {
        assert!(allowed(1920, 1080));
        assert!(!allowed(0, 10));
        assert!(!allowed(4096, 4096));
        assert!(!allowed(1, u32::MAX));
    }
    #[test]
    fn crop_and_reject_invalid_image() {
        let path = std::env::temp_dir().join(format!("banner-{}.png", std::process::id()));
        image::RgbImage::new(1, 4096).save(&path).unwrap();
        assert_eq!(decode(&path).unwrap().len(), (W * H * 3) as usize);
        std::fs::write(&path, b"not a png").unwrap();
        assert!(decode(&path).is_none());
        std::fs::remove_file(path).unwrap();
    }
}
