//! Updates: a quiet "↑ 0.3.1" badge when a newer release is published, and
//! in "О программе" the check, the download with its progress and the
//! install. The request and the download are in `oxigram_core::update`
//! (through the user's proxy, SHA-256 checked); here are the window and the
//! hand-over to the installer.

use std::cell::RefCell;
use std::path::Path;
#[cfg(all(unix, not(target_os = "macos")))]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};

use oxigram_core::update::{self, Release};
use oxigram_core::tr;

use crate::{AppWindow, format, run, tg, ui, with_app};

/// At most one automatic check per day.
const EVERY: i64 = 24 * 60 * 60;

thread_local! {
    static AUTO: slint::Timer = slint::Timer::default();
    static FOUND: RefCell<Option<Release>> = const { RefCell::new(None) };
}

pub fn wire(window: &AppWindow) {
    AUTO.with(|timer| {
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(3600), || {
            if ui().is_some_and(|w| w.get_stage() == "ready" && !w.get_space_open()) {
                at_start();
            }
        });
    });
    window.set_update_trusted(update::signed_updates_enabled() && crate::portable_home().is_none());
    window.on_update_check(|| check(true));
    window.on_update_install(install);
    window.on_update_notes(|| {
        if let Some(page) = FOUND.with(|f| f.borrow().as_ref().map(|r| r.page.clone())) {
            crate::links::open_url(&page);
        }
    });
    window.on_open_update(|| {
        if let Some(ui) = ui() {
            crate::settings::fill(&ui);
            ui.set_settings_page("about".into());
            ui.set_settings_open(true);
        }
    });
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn due(enabled: bool, last: i64, now: i64) -> bool {
    enabled && (last > now || now.saturating_sub(last) >= EVERY)
}

/// Also called periodically for sessions that stay open overnight.
pub fn at_start() {
    if !tg().is_locked() && with_app(|app| due(app.settings.auto_update, app.settings.update_checked, now())).unwrap_or(false) {
        check(false);
    }
}

#[cfg(test)]
#[test]
fn automatic_check_respects_opt_out_and_day_boundary() {
    assert!(!due(false, 0, EVERY));
    assert!(!due(true, 1, EVERY));
    assert!(due(true, 1, EVERY + 1));
    assert!(due(true, EVERY + 1, EVERY));
}

fn status(text: &str) {
    if let Some(ui) = ui() {
        ui.set_update_status(text.into());
    }
}

/// Asks GitHub; `manual` is the button (it reports "no update" too).
fn check(manual: bool) {
    if let Some(ui) = ui() {
        if ui.get_update_busy() {
            return;
        }
        ui.set_update_busy(true);
        ui.set_update_progress(0.0);
        if manual {
            ui.set_update_status(tr!("Checking…").into());
        }
    }
    let proxy = tg().proxy();
    run(
        async move { update::check(&proxy, env!("CARGO_PKG_VERSION")).await },
        move |result| {
            with_app(|app| {
                app.settings.update_checked = now();
                app.settings.save();
            });
            let Some(ui) = ui() else { return };
            ui.set_update_busy(false);
            match result {
                Ok(Some(release)) => {
                    ui.set_update_version(release.version.clone().into());
                    ui.set_update_status(tr!("Version {} is available", release.version).into());
                    FOUND.with(|f| *f.borrow_mut() = Some(release));
                }
                Ok(None) => {
                    FOUND.with(|f| f.borrow_mut().take());
                    ui.set_update_version("".into());
                    ui.set_update_status("".into());
                    if manual {
                        ui.set_update_status(tr!("You have the latest version").into());
                    }
                }
                // A quiet check stays quiet when GitHub is unreachable.
                Err(err) if manual => ui.set_update_status(tr!("Could not check: {}", format::error(&err)).into()),
                Err(_) => {}
            }
        },
    );
}

/// "Обновить": download, check, then hand over to the installer.
fn install() {
    let Some(release) = FOUND.with(|f| f.borrow().clone()) else { return };
    {
        let Some(window) = ui() else { return };
        if window.get_update_busy() {
            return;
        }
    }
    if !update::signed_updates_enabled() {
        status(&tr!("Automatic installation disabled: no trusted signing key."));
        return;
    }
    // Portable users must replace the files beside their existing profile.
    if crate::portable_home().is_some() {
        crate::links::open_url(&release.page);
        return;
    }
    // No installer for this system in the release: its page.
    let Some(_asset) = release.asset.as_ref() else {
        crate::links::open_url(&release.page);
        return;
    };
    #[cfg(target_os = "macos")]
    {
        crate::menus::confirm(
            &tr!("Version {} is available", release.version),
            &format!("{}\n{}", _asset.name, tr!("Pitergram will restart. If automatic replacement is unavailable, install from the disk image.")),
            &tr!("Update"), "", move |_| download(release),
        );
    }
    #[cfg(not(target_os = "macos"))]
    download(release);
}

fn download(release: Release) {
    let Some(window) = ui() else { return };
    if window.get_update_busy() || tg().is_locked() || window.get_stage() != "ready" || window.get_space_open() {
        return;
    }
    let Some(asset) = release.asset.as_ref() else { return };
    window.set_update_busy(true);
    window.set_update_progress(0.0);
    window.set_update_status(tr!("Downloading…").into());
    let dir = std::env::temp_dir().join("pitergram-update");
    let proxy = tg().proxy();
    let total = asset.size;
    let version = release.version.clone();
    let last = Arc::new(AtomicI32::new(-1));
    run(
        async move {
            update::download(&proxy, &release, &dir, move |bytes| {
                let percent = if total > 0 { (bytes.min(total) * 100 / total) as i32 } else { 0 };
                if last.swap(percent, Ordering::Relaxed) == percent {
                    return;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui() {
                        ui.set_update_progress(percent as f32 / 100.0);
                        ui.set_update_status(
                            tr!(
                                "Downloading… {} of {}",
                                crate::menus::format_size(bytes),
                                crate::menus::format_size(total)
                            )
                            .into(),
                        );
                    }
                });
            })
            .await
        },
        move |result| {
            let Some(ui) = ui() else { return };
            ui.set_update_busy(false);
            match result {
                Ok(path) if tg().is_locked() || ui.get_stage() != "ready" || ui.get_space_open() => {
                    let _ = std::fs::remove_file(path);
                    ui.set_update_status("".into());
                }
                Ok(path) => hand_over(&path, &version),
                Err(err) if err.code == "UPDATE_SIGNATURE" => {
                    ui.set_update_status(tr!("Missing or invalid update signature. Installation cancelled.").into())
                }
                Err(err) if err.code == "UPDATE_CHECKSUM" => {
                    ui.set_update_status(tr!("The file is damaged (checksum mismatch), the update was cancelled").into())
                }
                Err(err) if err.code == "UPDATE_NO_SUMS" => {
                    ui.set_update_status(tr!("The release has no checksums, the update was cancelled").into())
                }
                Err(err) => ui.set_update_status(tr!("Could not download: {}", format::error(&err)).into()),
            }
        },
    );
}

/// Runs the checked installer.
fn hand_over(path: &Path, _version: &str) {
    #[cfg(windows)]
    {
        // The NSIS installer replaces the program; Pitergram quits so its exe
        // is free, and the installer starts it again at the end.
        if open_file(path) {
            status(&tr!("Starting the installer…"));
            let _ = slint::quit_event_loop();
        } else {
            status(&tr!("Could not start the installer"));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(target) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
            match replace_appimage(path, &target) {
                Ok(()) => {
                    let _ = std::process::Command::new(&target).spawn();
                    let _ = slint::quit_event_loop();
                }
                Err(err) => status(&tr!("Could not replace the AppImage: {}", err)),
            }
        } else if open_file(path) {
            status(&tr!("Open the package and install it"));
        } else {
            status(&tr!("Package downloaded: {}", path.display()));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if !quarantine(path) {
            let _ = std::fs::remove_file(path);
            status(&tr!("Could not start the installer"));
        } else {
            install_mac(path.to_owned(), _version.to_owned());
        }
    }
}

#[cfg(target_os = "macos")]
fn install_mac(image: std::path::PathBuf, version: String) {
    use std::process::Command;
    use std::path::PathBuf;
    let Some(window) = ui() else { return };
    window.set_update_busy(true);
    status(&tr!("Starting the installer…"));
    let dmg = image.clone();
    run(
        async move {
            tokio::task::spawn_blocking(move || {
                let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
                let app = exe.ancestors().nth(3)?;
                let home = PathBuf::from(std::env::var_os("HOME")?);
                if exe != app.join("Contents/MacOS/Pitergram")
                    || (app != Path::new("/Applications/Pitergram.app") && app != home.join("Applications/Pitergram.app"))
                {
                    return None;
                }
                let output = Command::new("/bin/bash").env_remove("BASH_ENV")
                    .args(["-c", include_str!("update/stage.sh"), "stage"])
                    .arg(dmg).arg(app).arg(version).output().ok()?;
                let stage = PathBuf::from(String::from_utf8(output.stdout).ok()?);
                (output.status.success() && stage.parent() == app.parent() && stage.join("Pitergram.app").is_dir())
                    .then(|| (app.to_owned(), stage))
            }).await.ok().flatten()
        },
        move |prepared| {
            let Some(window) = ui() else { return };
            window.set_update_busy(false);
            if tg().is_locked() || window.get_stage() != "ready" || window.get_space_open() {
                window.set_update_status("".into());
                return;
            }
            if let Some((app, stage)) = prepared {
                let script = concat!(include_str!("update/swap.sh"), r#"
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
for ((i=0; i<300; i++)); do
    if ! kill -0 "$3" 2>/dev/null; then replace "$1" "$2"; exit $?; fi
    sleep 0.1
done
exit 1
"#);
                if Command::new("/bin/bash").env_remove("BASH_ENV").args(["-c", script, "replace"])
                    .arg(app).arg(stage).arg(std::process::id().to_string()).spawn().is_ok()
                {
                    let _ = slint::quit_event_loop();
                    return;
                }
            }
            if open_file(&image) {
                status(&tr!("Drag Pitergram to Applications, then restart"));
            } else {
                status(&tr!("Image downloaded: {}", image.display()));
            }
        },
    );
}

// Rust's HTTPS client does not mark Internet downloads for Gatekeeper.
#[cfg(target_os = "macos")]
fn quarantine(path: &Path) -> bool {
    use objc2_foundation::{NSDictionary, NSString, NSURL, NSURLQuarantinePropertiesKey};

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        static kLSQuarantineTypeKey: &'static NSString;
        static kLSQuarantineTypeWebDownload: &'static NSString;
    }
    let Some(url) = NSURL::from_file_path(path) else { return false };
    // Launch Services exposes these CFString constants as toll-free bridged NSStrings.
    unsafe {
        let properties = NSDictionary::from_slices(&[kLSQuarantineTypeKey], &[kLSQuarantineTypeWebDownload]);
        url.setResourceValue_forKey_error(Some(&properties), NSURLQuarantinePropertiesKey).is_ok()
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn disk_image_is_quarantined() {
    let path = std::env::temp_dir().join(format!("pitergram-test-{}.dmg", std::process::id()));
    std::fs::File::create_new(&path).unwrap();
    let marked = quarantine(&path);
    let attr = std::process::Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(&path).output();
    std::fs::remove_file(path).unwrap();
    assert!(marked && attr.unwrap().status.success());
}

/// The new AppImage takes the place of the running one (Linux keeps the
/// running file's data alive until it exits).
#[cfg(all(unix, not(target_os = "macos")))]
fn replace_appimage(new: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let staged: PathBuf = target.with_extension("new");
    std::fs::copy(new, &staged)?;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&staged, target)?;
    let _ = std::fs::remove_file(new);
    Ok(())
}

/// Opens a file with the system (runs an installer, mounts a disk image).
fn open_file(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{PCWSTR, w};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let code = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL) };
        code.0 as usize > 32
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open").arg(path).status().is_ok_and(|s| s.success())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(path).spawn().is_ok()
    }
}
