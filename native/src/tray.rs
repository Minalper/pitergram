//! Tray icon: left click restores the window, the menu opens it, mutes every
//! notification or quits. Closing the window hides it to the tray (as the
//! Tauri build does); without a tray icon, closing quits.
//!
//! Windows and macOS: the icon lives on the UI thread. Linux: tray-icon needs
//! a GTK main loop, which runs on its own thread; if GTK cannot start, or the
//! AppIndicator library is missing or does not load, there is no tray and the
//! app behaves like a plain window. Menu and click events are polled from a
//! slint timer on every platform.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oxigram_core::tr;
use slint::ComponentHandle;
use slint::winit_030::{WinitWindowAccessor, winit};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::{AppWindow, notify, settings, with_app};

#[path = "streamer.rs"]
mod streamer;

const POLL: Duration = Duration::from_millis(100);
/// The unread count is looked up once per this many polls.
const UNREAD_EVERY: u32 = 10;
const ICON: &[u8] = include_bytes!("../icons/32x32.png");

/// Set once the icon is up; without it closing the window must quit.
static AVAILABLE: AtomicBool = AtomicBool::new(false);
/// The tooltip the tray should show; the Linux GTK thread reads it.
static TOOLTIP: Mutex<String> = Mutex::new(String::new());

pub fn available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

fn mute_label(mute: bool) -> String {
    if mute { tr!("Turn On All Notifications") } else { tr!("Turn Off All Notifications") }
}

fn tooltip(unread: i32) -> String {
    match unread {
        n if n > 0 => format!("Pitergram — {}", tr!("{} unread", n)),
        _ => "Pitergram".to_owned(),
    }
}

/// The icon and its menu item whose label follows the mute flag.
struct Tray {
    icon: TrayIcon,
    mute: MenuItem,
    label: bool,
    tip: String,
}

impl Tray {
    fn new() -> Option<Self> {
        let image = image::load_from_memory(ICON).ok()?.into_rgba8();
        let (w, h) = image.dimensions();
        let icon = Icon::from_rgba(image.into_raw(), w, h).ok()?;
        let label = notify::muted_by_user();
        let open = MenuItem::with_id("open", tr!("Open Pitergram"), true, None);
        let mute = MenuItem::with_id("mute", mute_label(label), true, None);
        let lock = MenuItem::with_id("lock", tr!("Lock"), true, None);
        let quit = MenuItem::with_id("quit", tr!("Quit"), true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &mute, &lock, &PredefinedMenuItem::separator(), &quit]).ok()?;
        let icon = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("Pitergram")
            .with_menu(Box::new(menu))
            // Left click opens the window; the menu is for the right button.
            .with_menu_on_left_click(false)
            .build()
            .ok()?;
        Some(Self { icon, mute, label, tip: "Pitergram".into() })
    }

    /// Brings label and tooltip in line with the shared state.
    fn sync(&mut self) {
        let mute = notify::muted_by_user();
        if mute != self.label {
            self.label = mute;
            self.mute.set_text(mute_label(mute));
        }
        let tip = TOOLTIP.lock().map(|t| t.clone()).unwrap_or_default();
        if !tip.is_empty() && tip != self.tip {
            let _ = self.icon.set_tooltip(Some(&tip));
            self.tip = tip;
        }
    }
}

#[cfg(not(target_os = "linux"))]
thread_local! {
    static TRAY: std::cell::RefCell<Option<Tray>> = const { std::cell::RefCell::new(None) };
}

/// The libraries `libappindicator-sys` accepts, in the order it tries them.
#[cfg(target_os = "linux")]
const APPINDICATOR_LIBS: [&str; 2] = ["libayatana-appindicator3.so.1", "libappindicator3.so.1"];

/// Whether a shared library can actually be loaded.
#[cfg(target_os = "linux")]
fn library_loads(name: &str) -> bool {
    use std::ffi::CString;
    let Ok(name) = CString::new(name) else { return false };
    // SAFETY: `name` is a valid NUL-terminated string. The handle is closed
    // again at once: only the answer to "does it load" matters here, and the
    // caller opens it for real afterwards. RTLD_LAZY mirrors libloading, which
    // libappindicator-sys uses.
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY);
        if handle.is_null() {
            false
        } else {
            libc::dlclose(handle);
            true
        }
    }
}

/// Whether tray-icon can bring up the AppIndicator backend at all.
///
/// `libappindicator-sys` loads the library lazily and *panics* when neither
/// name opens (missing package, or a bundled library whose own dependencies do
/// not resolve). The release profile is `panic = "abort"`, so that panic kills
/// the process before the window is drawn. Asking first turns it into what the
/// module documents: no tray, plain window.
#[cfg(target_os = "linux")]
fn appindicator_loads() -> bool {
    APPINDICATOR_LIBS.iter().any(|name| library_loads(name))
}

fn start_icon() {
    #[cfg(not(target_os = "linux"))]
    if let Some(tray) = Tray::new() {
        TRAY.with(|t| *t.borrow_mut() = Some(tray));
        AVAILABLE.store(true, Ordering::Relaxed);
    }
    #[cfg(target_os = "linux")]
    {
        if !appindicator_loads() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("tray".into()).stack_size(512 * 1024).spawn(move || {
            if gtk::init().is_err() {
                let _ = tx.send(false);
                return;
            }
            let Some(mut tray) = Tray::new() else {
                let _ = tx.send(false);
                return;
            };
            let _ = tx.send(true);
            gtk::glib::timeout_add_local(Duration::from_millis(200), move || {
                tray.sync();
                gtk::glib::ControlFlow::Continue
            });
            gtk::main();
        });
        if spawned.is_ok() && rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false) {
            AVAILABLE.store(true, Ordering::Relaxed);
        }
    }
}

fn sync_icon() {
    #[cfg(not(target_os = "linux"))]
    TRAY.with(|t| {
        if let Some(tray) = t.borrow_mut().as_mut() {
            tray.sync();
        }
    });
}

/// Shows, restores and focuses the window.
pub fn show_window(ui: &AppWindow) {
    let window = ui.window();
    let _ = ui.show();
    window.set_minimized(false);
    window.with_winit_window(|w| {
        w.set_visible(true);
        w.focus_window();
    });
    repaint_all(ui);
}

/// Repaints the whole window, now and again shortly after (the first frame
/// after showing can come before the surface is ready).
pub fn repaint_all(ui: &AppWindow) {
    ui.set_repaint_flip(!ui.get_repaint_flip());
    for delay in [60, 300] {
        let weak = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(delay), move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_repaint_flip(!ui.get_repaint_flip());
            }
        });
    }
}

fn toggle_mute() {
    let on = !notify::muted_by_user();
    notify::set_mute_all(on);
    with_app(|app| {
        app.settings.mute_all = on;
        app.settings.save();
    });
    sync_icon();
}

/// `repaint_all` from inside a winit event, where the window is borrowed.
fn repaint_soon() {
    slint::Timer::single_shot(std::time::Duration::ZERO, || {
        if let Some(ui) = crate::ui() {
            repaint_all(&ui);
        }
    });
}

/// Creates the tray, hooks window close and focus, and starts the poll timer.
/// The returned timer must be kept alive for as long as the loop runs.
pub fn init(ui: &AppWindow) -> slint::Timer {
    streamer::init(ui);
    start_icon();

    ui.window().on_close_requested(|| {
        if !available() {
            let _ = slint::quit_event_loop();
        }
        // Hidden, not destroyed: the event loop keeps running for the tray.
        slint::CloseRequestResponse::HideWindow
    });
    let mut emergency = crate::network_audit::hotkey();
    ui.window().on_winit_window_event(move |_, event| {
        emergency(event);
        match event {
            winit::event::WindowEvent::KeyboardInput { event, is_synthetic, .. }
                if event.logical_key == winit::keyboard::NamedKey::F8 =>
            {
                if !is_synthetic && event.state.is_pressed() && !event.repeat {
                    crate::passcode::touch();
                    streamer::toggle();
                    if let Ok(mut tip) = TOOLTIP.lock() {
                        *tip = tooltip(0);
                    }
                    sync_icon();
                }
                return slint::winit_030::EventResult::PreventDefault;
            }
            winit::event::WindowEvent::DroppedFile(_) | winit::event::WindowEvent::HoveredFile(_)
                if notify::streaming() => return slint::winit_030::EventResult::PreventDefault,
            winit::event::WindowEvent::Focused(on) => {
                notify::set_focused(*on);
                if *on {
                    repaint_soon();
                }
            }
            // Restored or uncovered: the old picture may be gone.
            winit::event::WindowEvent::Occluded(false) => repaint_soon(),
            // Files dragged onto the window (see sending.rs).
            winit::event::WindowEvent::DroppedFile(path) => crate::sending::dropped(path.clone()),
            winit::event::WindowEvent::HoveredFile(_) => crate::sending::hover(true),
            winit::event::WindowEvent::HoveredFileCancelled => crate::sending::hover(false),
            // Activity for the passcode's auto-lock, plus Mouse 4/5 chat navigation.
            winit::event::WindowEvent::MouseInput { state, button, .. } => {
                crate::passcode::touch();
                if !notify::streaming() && *state == winit::event::ElementState::Pressed {
                    match button {
                        winit::event::MouseButton::Back => crate::navigate_chat_soon(false),
                        winit::event::MouseButton::Forward => crate::navigate_chat_soon(true),
                        _ => {}
                    }
                }
            }
            winit::event::WindowEvent::KeyboardInput { .. }
            | winit::event::WindowEvent::MouseWheel { .. }
            | winit::event::WindowEvent::CursorMoved { .. } => crate::passcode::touch(),
            _ => {}
        }
        slint::winit_030::EventResult::Propagate
    });

    let weak = ui.as_weak();
    let mut tick = 0u32;
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, POLL, move || {
        let Some(ui) = weak.upgrade() else { return };
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            match event.id.as_ref() {
                "open" => show_window(&ui),
                "mute" => toggle_mute(),
                "lock" => {
                    show_window(&ui);
                    crate::passcode::lock_now();
                }
                "quit" => {
                    let _ = slint::quit_event_loop();
                }
                _ => {}
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(&ui);
            }
        }
        let window = ui.window();
        notify::set_shown(window.is_visible() && !window.is_minimized());
        if tick % UNREAD_EVERY == 0 {
            let unread = if notify::streaming() { 0 } else { with_app(|app| app.unread_total()).unwrap_or(0) };
            if let Ok(mut tip) = TOOLTIP.lock() {
                *tip = tooltip(unread);
            }
        }
        tick = tick.wrapping_add(1);
        sync_icon();
    });
    timer
}

/// Start-up hook: registers the notifier with the core.
pub fn install_notifier(ui: &oxigram_core::updates::UiSink) {
    notify::install(ui, settings::Settings::load().mute_all);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_follow_state() {
        assert_eq!(mute_label(false), "Turn Off All Notifications");
        assert_eq!(mute_label(true), "Turn On All Notifications");
        assert_eq!(tooltip(0), "Pitergram");
        assert!(tooltip(3).contains('3'));
    }

    #[test]
    fn icon_decodes() {
        assert!(image::load_from_memory(ICON).is_ok());
    }

    /// A missing library must read as "no tray", not as a panic.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_missing_library_does_not_load() {
        assert!(!library_loads("liboxigram-no-such-library.so.0"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn libc_loads() {
        assert!(library_loads("libc.so.6"));
    }
}
