use crate::{AppWindow, format, group_admin, menus, run, tg, with_app};
use oxigram_core::{chat_avatar, tr};

type Request = (i64, i64, u64, i32);

fn context() -> Option<(AppWindow, Request)> {
    group_admin::active().filter(|(ui, _)| ui.get_group_open() && ui.get_group_edit())
}

pub fn wire(window: &AppWindow) {
    window.on_admin_avatar(|remove| {
        let Some((ui, key)) = context() else { return };
        if ui.get_group_busy() || ui.get_confirm_open() {
            return;
        }
        if remove {
            let detail = format!("{} · {}", ui.get_info_title(), key.1);
            return menus::confirm(
                &tr!("Remove photo"),
                &detail,
                &tr!("Remove"),
                "",
                move |_| submit(key, None),
            );
        }
        ui.set_group_busy(true);
        run(
            async {
                let file = rfd::AsyncFileDialog::new()
                    .add_filter("JPEG, PNG", &["jpg", "jpeg", "png"])
                    .pick_file()
                    .await?;
                Some(
                    tokio::task::spawn_blocking(move || read(file.path()))
                        .await
                        .ok()
                        .flatten(),
                )
            },
            move |result| {
                let Some((ui, _)) = context().filter(|(_, now)| *now == key) else {
                    return;
                };
                ui.set_group_busy(false);
                match result {
                    None => (),
                    Some(None) => {
                        menus::toast(tr!("Choose a JPEG or PNG up to 8 MB and 8 megapixels."))
                    }
                    Some(Some(jpeg)) => submit(key, Some(jpeg)),
                }
            },
        );
    });
}

fn submit(key: Request, jpeg: Option<Vec<u8>>) {
    let Some((ui, _)) = context().filter(|(_, now)| *now == key) else {
        return;
    };
    if ui.get_group_busy() || ui.get_confirm_open() {
        return;
    }
    ui.set_group_busy(true);
    let (owner, peer, _, _) = key;
    run(
        async move { chat_avatar::edit(tg(), owner, peer, jpeg).await },
        move |result| {
            let panel = context().filter(|(_, now)| *now == key);
            if let Some((ui, _)) = &panel {
                ui.set_group_busy(false);
            }
            match result {
                Err(e) if panel.is_some() => menus::toast(match e.code.as_str() {
                    "CHAT_ADMIN_REQUIRED" => {
                        tr!("Permissions or settings changed. Reopen management.")
                    }
                    "PHOTO_INVALID" | "UPLOAD_FAILED" => tr!("Could not upload the photo."),
                    _ => format::error(&e),
                }),
                Err(_) => (),
                Ok(id) => {
                    if tg().is_locked() {
                        return;
                    }
                    let open = with_app(|app| {
                        if app.me_id != owner {
                            return false;
                        }
                        if let Some(row) = app.dialogs.iter_mut().find(|row| row.id == peer) {
                            row.photo_id = id;
                        }
                        app.avatars.remove(&peer);
                        app.avatar_pending.remove(&peer);
                        app.avatar_order.retain(|p| *p != peer);
                        app.refresh_dialogs();
                        if app.chat != Some(peer) {
                            return false;
                        }
                        if let Some(ui) = app.ui.upgrade() {
                            app.show_chat_photo(&ui);
                        }
                        true
                    });
                    if open == Some(true) {
                        crate::request_avatar(peer);
                        crate::profile::chat_changed();
                    }
                    if panel.is_some() {
                        menus::toast(tr!("Photo updated."));
                    }
                }
            }
        },
    );
}

fn allowed(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= 8192 && h <= 8192 && w * h <= 8_000_000
}
const LIMIT: u64 = 8 << 20;

fn read(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::{fs, io::Read};
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut bytes = vec![];
    fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    prepare(&bytes)
}

fn prepare(bytes: &[u8]) -> Option<Vec<u8>> {
    use image::{ImageFormat, ImageReader, codecs::jpeg::JpegEncoder};
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return None;
    }
    let reader = || ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let (w, h) = reader().into_dimensions().ok()?;
    if !allowed(w, h) {
        return None;
    }
    let mut reader = reader();
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(32 << 20);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let side = w.min(h);
    let square = img
        .crop_imm((w - side) / 2, (h - side) / 2, side, side)
        .resize_exact(640, 640, image::imageops::FilterType::Triangle)
        .into_rgb8();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 90)
        .encode_image(&square)
        .ok()?;
    Some(jpeg)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dimensions_are_bounded_before_decode() {
        assert!(allowed(4000, 2000));
        assert!(!allowed(4000, 2001));
        assert!(!allowed(0, 1));
        assert!(!allowed(u32::MAX, u32::MAX));
    }
    #[test]
    fn convert_png_and_reject_bad_data() {
        let mut buf = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(40, 20)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        let jpeg = prepare(buf.get_ref()).unwrap();
        assert_eq!(
            image::guess_format(&jpeg).unwrap(),
            image::ImageFormat::Jpeg
        );
        let img = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (640, 640));
        assert!(prepare(b"not a png").is_none());
    }
}
