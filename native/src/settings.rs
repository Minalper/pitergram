//! "Экономия памяти": what costs memory and traffic, each switchable. Kept in
//! `native-settings.json` next to the keys, but never inside `config.json`,
//! which holds the API keys and is not ours to rewrite.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use oxigram_core::tr;
use serde::{Deserialize, Serialize};
use slint::{ModelRc, VecModel};

use crate::{AppWindow, SaverOption, menus, ui, with_app};

mod palette;

const FILE: &str = "native-settings.json";
/// How many chats from the top get their history fetched ahead of time.
pub const PREFETCH_CHATS: usize = 10;
/// Matches the first page a chat loads when opened.
pub const PREFETCH_PAGE: usize = 50;

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Remembers the config folder; call once at startup.
pub fn set_dir(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The config folder, once `set_dir` has run.
pub fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

/// Same keys and defaults as the WebView client's settings.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub avatars: bool,
    #[serde(rename = "autoloadImages")]
    pub autoload_images: bool,
    #[serde(rename = "autoplayGifs")]
    pub autoplay_gifs: bool,
    #[serde(rename = "customEmoji")]
    pub custom_emoji: bool,
    #[serde(rename = "prefetchChats")]
    pub prefetch_chats: bool,
    /// OpenGL renderer instead of the software one; read once at start-up.
    #[serde(rename = "gpuRender")]
    pub gpu_render: bool,
    /// "Выключить все уведомления": no system notifications at all.
    #[serde(rename = "muteAll")]
    pub mute_all: bool,
    /// The light look (as in the WebView build); dark by default.
    #[serde(rename = "lightTheme")]
    pub light_theme: bool,
    pub accent: i32,
    pub animations: bool,
    pub flat: bool,
    pub horizontal: bool,
    pub font_family: String,
    pub microphone: String,
    /// "small", "normal" or "large" message text.
    #[serde(rename = "textSize")]
    pub text_size: String,
    /// "Проверять обновления автоматически": one request a day to GitHub.
    #[serde(rename = "autoUpdate")]
    pub auto_update: bool,
    /// When the last check ran (Unix seconds).
    #[serde(rename = "updateChecked")]
    pub update_checked: i64,
    /// Minutes of idle time before the passcode locks the app (0 = never).
    #[serde(rename = "autoLock")]
    pub auto_lock: u32,
    /// "" (the system's), "en", "ru" or "uk".
    pub language: String,
    /// Player volume (0.0..=1.0), remembered across runs.
    #[serde(rename = "playerVolume")]
    pub player_volume: f32,
    /// Player repeat mode: "off", "all", or "one".
    #[serde(rename = "playerRepeat")]
    pub player_repeat: String,
    /// Custom UI scale set by Ctrl+wheel; `None` uses `text_size`.
    #[serde(rename = "uiScale")]
    pub ui_scale: Option<f32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            avatars: true,
            autoload_images: false,
            autoplay_gifs: false,
            custom_emoji: false,
            prefetch_chats: false,
            gpu_render: false,
            mute_all: false,
            light_theme: false,
            accent: 2,
            animations: true,
            flat: false,
            horizontal: false,
            font_family: if cfg!(windows) { "Segoe UI" } else { "Open Sans" }.into(),
            text_size: "normal".to_owned(),
            auto_update: true,
            update_checked: 0,
            auto_lock: 60,
            language: String::new(),
            microphone: String::new(),
            player_volume: 1.0,
            player_repeat: "off".to_owned(),
            ui_scale: None,
        }
    }
}

impl Settings {
    /// Defaults when the file is missing or unreadable.
    pub fn load_from(dir: &Path) -> Self {
        std::fs::read_to_string(dir.join(FILE))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, dir: &Path) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            // Kept for this session only if the disk refuses.
            let _ = std::fs::write(dir.join(FILE), text);
        }
    }

    pub fn load() -> Self {
        DIR.get().map(|dir| Self::load_from(dir)).unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(dir) = DIR.get() {
            self.save_to(dir);
        }
    }

    fn flag(&mut self, key: &str) -> Option<&mut bool> {
        Some(match key {
            "avatars" => &mut self.avatars,
            "autoloadImages" => &mut self.autoload_images,
            "autoplayGifs" => &mut self.autoplay_gifs,
            "customEmoji" => &mut self.custom_emoji,
            "prefetchChats" => &mut self.prefetch_chats,
            "animations" => &mut self.animations,
            "flat" => &mut self.flat,
            "horizontal" => &mut self.horizontal,
            "gpuRender" => &mut self.gpu_render,
            "muteAll" => &mut self.mute_all,
            "lightTheme" => &mut self.light_theme,
            "autoUpdate" => &mut self.auto_update,
            _ => return None,
        })
    }

    /// The rows of the saver window.
    pub fn options(&self) -> Vec<SaverOption> {
        let mut copy = self.clone();
        let rows = [
            ("avatars", tr!("Profile pictures"), tr!("Without them, a coloured circle with a letter.")),
            ("autoloadImages", tr!("Load images automatically"), tr!("Without this, an image or a video preview loads on click. Works together with pictures.")),
            ("autoplayGifs", tr!("Play GIFs and stickers"), tr!("Without this, they stay still until you open them. Works together with pictures.")),
            ("customEmoji", tr!("Custom emoji in reactions"), tr!("The pictures of such reactions; click to add the same one. Without this, a single ✨ with the total count. Works together with reactions.")),
            ("prefetchChats", tr!("Preload top chats"), tr!("The top ten chats open at once, without waiting for the network.")),
            ("flat", tr!("Discord-style feed"), tr!("Names and messages on the left, no bubbles.")),
            ("horizontal", tr!("Sideways scrolling"), tr!("Turn the wheel to travel left and right through messages.")),
            ("animations", tr!("Animations"), tr!("A little bounce when you type, switch chats or get a message.")),
            #[cfg(feature = "gpu")]
            ("gpuRender", tr!("GPU rendering"), tr!("Smoother scrolling and colour emoji, but the OpenGL driver adds about 75 MB of RAM. Applies after a restart.")),
            ("muteAll", tr!("Turn off all notifications"), tr!("System notifications about new messages are not shown.")),
            ("autostart", tr!("Start with the system"), tr!("Pitergram starts when you sign in to the system and waits in the tray; the window does not open.")),
            ("lightTheme", tr!("Light theme"), tr!("A light look instead of the dark one.")),
            ("autoUpdate", tr!("Check for updates automatically"), tr!("Once a day, one request to GitHub, through the proxy if one is set.")),
        ];
        rows.into_iter()
            .map(|(key, title, note)| SaverOption {
                on: match key {
                    "autostart" => crate::autostart::enabled(),
                    _ => copy.flag(key).is_some_and(|f| *f),
                },
                key: key.into(),
                title: title.as_str().into(),
                group: group(key).into(),
                // About 34 characters fit a line of the settings column.
                note_lines: (note.chars().count() as i32 + 33) / 34,
                note: note.as_str().into(),
            })
            .collect()
    }
}

/// The settings page an option is on.
fn group(key: &str) -> &'static str {
    match key {
        "muteAll" => "notifications",
        "flat" | "horizontal" | "animations" | "gpuRender" | "autostart" | "lightTheme" | "autoUpdate" => "general",
        _ => "data",
    }
}

/// "Как в системе" or the language's own name.
pub fn language_label(setting: &str) -> String {
    match crate::i18n::LANGUAGES.iter().find(|(code, _)| *code == setting) {
        Some((_, name)) => (*name).to_owned(),
        None => oxigram_core::tr!("As in the system"),
    }
}

/// "Язык": the system's → English → Русский → Українська → the system's.
fn cycle_language() {
    let order = ["", "en", "ru", "uk"];
    let Some(setting) = with_app(|app| {
        let at = order.iter().position(|c| *c == app.settings.language).unwrap_or(0);
        app.settings.language = order[(at + 1) % order.len()].to_owned();
        app.settings.save();
        app.settings.language.clone()
    }) else {
        return;
    };
    crate::i18n::set_language(&setting);
    if let Some(ui) = ui() {
        ui.set_language_label(language_label(&setting).into());
    }
    crate::relabel();
}

#[cfg(windows)]
fn choose_font() -> Option<String> {
    use windows::Win32::{Graphics::Gdi::LOGFONTW, UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::GetActiveWindow}};
    let mut font = LOGFONTW::default();
    let mut dialog = CHOOSEFONTW {
        lStructSize: std::mem::size_of::<CHOOSEFONTW>() as u32,
        hwndOwner: unsafe { GetActiveWindow() },
        lpLogFont: &mut font,
        Flags: CF_SCREENFONTS | CF_FORCEFONTEXIST | CF_SCALABLEONLY | CF_NOVERTFONTS | CF_NOSIZESEL | CF_NOSTYLESEL,
        ..Default::default()
    };
    if !unsafe { ChooseFontW(&mut dialog) }.as_bool() {
        return None;
    }
    let end = font.lfFaceName.iter().position(|&c| c == 0)?;
    String::from_utf16(&font.lfFaceName[..end]).ok().filter(|s| !s.is_empty())
}

#[cfg(target_os = "macos")]
fn choose_font() -> Option<String> {
    // Static script: neither font names nor user input are evaluated as code.
    let result = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", r#"use framework "AppKit"
use scripting additions
set families to current application's NSFontManager's sharedFontManager()'s availableFontFamilies() as list
set choice to choose from list families with title "Pitergram" with prompt "Aa"
if choice is not false then return item 1 of choice"#])
        .output().ok()?;
    let family = String::from_utf8(result.stdout).ok()?.trim().to_owned();
    (result.status.success() && !family.is_empty() && !family.chars().any(char::is_control)).then_some(family)
}

pub fn wire(window: &AppWindow) {
    use slint::ComponentHandle;
    let theme = window.global::<crate::Theme>();
    theme.on_pick_accent(|index| {
        with_app(|app| {
            app.settings.accent = palette::selected(index) as i32;
            app.settings.save();
        });
        if let Some(ui) = ui() { apply_look(&ui); }
    });
    #[cfg(any(windows, target_os = "macos"))]
    {
        theme.set_can_pick_microphone(true);
        theme.set_call_microphone(oxigram_core::voice_supported());
        let microphone = with_app(|app| app.settings.microphone.clone()).unwrap_or_default();
        #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
        crate::tg().ui.set_microphone(microphone.clone());
        theme.set_microphone(microphone.into());
        theme.on_list_microphones(|| {
            let Some(window) = ui() else { return };
            let theme = window.global::<crate::Theme>();
            let names: Vec<slint::SharedString> = crate::recording::inputs::available()
                .into_iter().map(|(name, _)| name.into()).collect();
            let current = theme.get_microphone();
            theme.set_microphone_missing(!current.is_empty() && !names.contains(&current));
            theme.set_microphones(ModelRc::new(VecModel::from(names)));
        });
        theme.on_pick_microphone(|name| {
            with_app(|app| {
                app.settings.microphone = name.to_string();
                app.settings.save();
                #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
                crate::tg().ui.set_microphone(app.settings.microphone.clone());
            });
            if let Some(window) = ui() {
                let theme = window.global::<crate::Theme>();
                theme.set_microphone(name);
                theme.set_microphone_missing(false);
            }
        });
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        theme.set_can_pick_font(true);
        theme.on_pick_font(|reset| {
            let family = if reset { Settings::default().font_family }
                else if let Some(name) = choose_font() { name } else { return };
            with_app(|app| {
                app.settings.font_family = family;
                app.settings.save();
            });
            if let Some(ui) = ui() { apply_look(&ui); }
        });
    }
    window.on_cycle_text_size(cycle_text_size);
    window.on_zoom_ui(zoom_ui);
    window.on_cycle_language(cycle_language);
    window.set_language_label(language_label(&Settings::load().language).into());
    apply_look(window);
    // "Экономия памяти" in the burger menu opens the settings on that page.
    window.on_open_saver(|| {
        if let Some(ui) = ui() {
            fill(&ui);
            ui.set_cache_text(crate::menus::format_size(crate::tg().cache_size()).into());
            ui.set_settings_page("data".into());
            ui.set_settings_open(true);
        }
    });
    window.on_saver_toggle(|key| {
        let Some(Some(on)) = with_app(|app| {
            if key == "autostart" {
                let on = !crate::autostart::enabled();
                crate::autostart::set(on);
                return Some(on);
            }
            let flag = app.settings.flag(&key)?;
            *flag = !*flag;
            let on = *flag;
            app.settings.save();
            Some(on)
        }) else {
            return;
        };
        if let Some(ui) = ui() {
            fill(&ui);
        }
        match key.as_str() {
            "avatars" => apply_avatars(on),
            "muteAll" => crate::notify::set_mute_all(on),
            "prefetchChats" if on => crate::prefetch_top(),
            "flat" | "horizontal" | "animations" | "lightTheme" => {
                if let Some(ui) = ui() {
                    apply_look(&ui);
                    if key == "flat" {
                        with_app(|app| app.refresh_all_rows());
                    }
                }
            }
            // Custom emoji reactions: pictures, or one ✨ for all of them.
            "customEmoji" => {
                with_app(|app| {
                    if !on {
                        crate::reactions::drop_pictures(app);
                    }
                    app.refresh_all_rows();
                });
            }
            // Cells waiting for a click start loading, or the other way round.
            "autoloadImages" => {
                with_app(|app| app.refresh_all_rows());
            }
            _ => {}
        }
    });
}

/// The message text scale of a "Text size" choice (as in the WebView build).
fn scale(size: &str) -> f32 {
    match size {
        "small" => 0.9,
        "large" => 1.12,
        _ => 1.0,
    }
}

fn size_label(size: &str) -> String {
    match size {
        "small" => tr!("Small"),
        "large" => tr!("Large"),
        _ => tr!("Normal"),
    }
}

/// Puts the theme and the text size from the settings on screen.
pub fn apply_look(ui: &AppWindow) {
    if let Some(settings) = with_app(|app| app.settings.clone()) {
        show_look(ui, settings);
    }
}

pub(crate) fn show_look(ui: &AppWindow, settings: Settings) {
    use slint::ComponentHandle;
    let theme = ui.global::<crate::Theme>();
    theme.set_light(settings.light_theme);
    theme.set_motion(settings.animations);
    theme.set_flat(settings.flat);
    theme.set_horizontal(settings.horizontal);
    theme.set_family(settings.font_family.into());
    let colors = palette::ACCENTS.map(|(day, night)| {
        slint::Color::from_argb_encoded(0xff000000 | if settings.light_theme { day } else { night })
    });
    let index = palette::selected(settings.accent);
    theme.set_accent(colors[index]);
    theme.set_swatches(ModelRc::new(VecModel::from(colors.to_vec())));
    theme.set_scale(settings.ui_scale.unwrap_or_else(|| scale(&settings.text_size)));
    ui.set_text_size_label(size_label(&settings.text_size).into());
}

/// Adjusts the interface scale with Ctrl+wheel over the chat or chat list.
fn zoom_ui(delta: f32) {
    if delta == 0.0 {
        return;
    }
    with_app(|app| {
        let current = app.settings.ui_scale.unwrap_or_else(|| scale(&app.settings.text_size));
        let step = if delta > 0.0 { 0.05 } else { -0.05 };
        let next = ((current + step).clamp(0.75, 1.6) * 100.0).round() / 100.0;
        app.settings.ui_scale = Some(next);
        app.settings.save();
    });
    if let Some(ui) = ui() {
        apply_look(&ui);
    }
}

/// "Размер текста" in the settings: normal → large → small → normal.
fn cycle_text_size() {
    with_app(|app| {
        let next = match app.settings.text_size.as_str() {
            "normal" => "large",
            "large" => "small",
            _ => "normal",
        };
        app.settings.text_size = next.to_owned();
        app.settings.ui_scale = None;
        app.settings.save();
    });
    if let Some(ui) = ui() {
        apply_look(&ui);
    }
}

pub(crate) fn fill(ui: &AppWindow) {
    let options = with_app(|app| app.settings.options()).unwrap_or_default();
    ui.set_saver_options(ModelRc::new(VecModel::from(options)));
}

/// Off drops every decoded photo; on lets the rows ask for theirs again.
fn apply_avatars(on: bool) {
    with_app(|app| {
        if !on {
            app.avatars.clear();
            app.avatar_order.clear();
            app.avatar_pending.clear();
        }
        // Rebuilding the model re-creates the visible rows, which ask for
        // their photos again through `want-avatar`.
        app.refresh_dialogs();
        if let Some(ui) = app.ui.upgrade() {
            app.show_chat_photo(&ui);
            if !on {
                ui.set_me_has_photo(false);
            }
        }
    });
    if on {
        menus::reload_me_photo();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oxigram-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = temp("missing");
        assert_eq!(Settings::load_from(&dir), Settings::default());
    }

    #[test]
    fn garbled_file_gives_defaults() {
        let dir = temp("garbled");
        std::fs::write(dir.join(FILE), "{ not json").unwrap();
        assert_eq!(Settings::load_from(&dir), Settings::default());
    }

    #[test]
    fn unknown_and_missing_fields_are_tolerated() {
        let dir = temp("partial");
        std::fs::write(dir.join(FILE), r#"{"avatars": false, "future": 1}"#).unwrap();
        let loaded = Settings::load_from(&dir);
        assert!(!loaded.avatars);
        assert!(!loaded.prefetch_chats && !loaded.custom_emoji);
        assert!(!loaded.autoload_images && !loaded.autoplay_gifs);
        assert!(loaded.microphone.is_empty());
        assert!(loaded.animations);
        assert!(!loaded.flat && !loaded.horizontal);
        assert_eq!(loaded.accent, 2);
    }

    #[test]
    fn round_trip() {
        let dir = temp("round");
        let mut s = Settings::default();
        s.avatars = false;
        s.custom_emoji = true;
        s.accent = 3;
        s.animations = false;
        s.flat = true;
        s.horizontal = true;
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("rainbow") && !json.contains("chaos"));
        s.microphone = "USB Мікрофон".into();
        s.font_family = "Georgia".into();
        s.save_to(&dir);
        assert_eq!(Settings::load_from(&dir), s);
    }

    #[test]
    fn gpu_render_is_off_by_default() {
        assert!(!Settings::default().gpu_render);
        let dir = temp("gpu");
        std::fs::write(dir.join(FILE), r#"{"gpuRender": true}"#).unwrap();
        assert!(Settings::load_from(&dir).gpu_render);
    }

    #[test]
    fn legacy_profiles_share_system_autostart() {
        let enabled = |s: &Settings| s.options().into_iter().find(|o| o.key == "autostart").unwrap().on;
        let system = crate::autostart::enabled();
        for legacy in [!system, system] {
            let json = serde_json::json!({"autostart": legacy, "avatars": false});
            let s: Settings = serde_json::from_value(json).unwrap();
            assert!(!s.avatars);
            assert_eq!(enabled(&s), system);
            assert!(serde_json::to_value(s).unwrap().get("autostart").is_none());
        }
    }

    #[test]
    fn every_profile_option_maps_to_a_flag() {
        let mut s = Settings::default();
        for option in s.options() {
            assert_eq!(s.flag(&option.key).is_some(), option.key != "autostart");
        }
    }
}
