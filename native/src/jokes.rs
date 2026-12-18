use crate::AppWindow;
use slint::{ComponentHandle, Image};

pub fn wire(ui: &AppWindow) {
    ui.on_lesson_delay(|| {
        use std::hash::{BuildHasher, RandomState};
        30 + (RandomState::new().hash_one(()) % 151) as i32
    });
    let weak = ui.as_weak();
    ui.on_shatter(move || {
        let Some(ui) = weak.upgrade() else { return };
        if !ui.get_jokes_allowed() || ui.get_joke() != "bomb" {
            return;
        }
        // Only Slint's own scene, never the desktop, clipboard or a file.
        if let Ok(frame) = ui.window().take_snapshot() {
            ui.set_joke_frame(Image::from_rgba8(frame));
        } else {
            clear(&ui);
        }
    });
}

pub fn clear(ui: &AppWindow) {
    ui.invoke_clear_jokes();
}

#[test]
fn privacy_changes_drop_the_blast_frame() {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter};
    use std::rc::Rc;

    struct Offscreen;
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
    }
    slint::platform::set_platform(Box::new(Offscreen)).unwrap();
    let ui = AppWindow::new().unwrap();
    wire(&ui);
    ui.window().set_size(slint::PhysicalSize::new(640, 480));
    ui.set_stage("ready".into());
    let theme = ui.global::<crate::Theme>();
    assert!((30..=180).contains(&ui.invoke_lesson_delay()));
    theme.set_teacher_enabled(true);
    ui.set_settings_open(true);
    ui.invoke_lesson_due();
    assert_eq!(ui.get_joke(), "");
    ui.set_settings_open(false);
    assert_eq!(ui.get_joke(), "");
    ui.invoke_lesson_due();
    assert_eq!(ui.get_joke(), "math");
    ui.invoke_answer_lesson("".into());
    assert_eq!(ui.get_joke(), "math");
    ui.invoke_answer_lesson("12".into());
    assert_eq!(ui.get_joke(), "");
    ui.invoke_lesson_due();
    ui.invoke_answer_lesson("999".into());
    assert_eq!(ui.get_joke(), "bomb");
    clear(&ui);
    assert!(!theme.get_teacher_enabled());
    ui.invoke_lesson_due();
    assert_eq!(ui.get_joke(), "");
    for boundary in ["stream", "switch", "lock"] {
        ui.invoke_start_joke("bomb".into());
        ui.invoke_shatter();
        assert_eq!(ui.get_joke_frame().size().width, 640);
        match boundary {
            "stream" => ui.set_streaming(true),
            "switch" => ui.set_account_slot(2),
            _ => ui.set_stage("locked".into()),
        }
        slint::platform::update_timers_and_animations();
        assert_eq!(ui.get_joke(), "");
        assert_eq!(ui.get_joke_frame().size().width, 0);
        ui.set_streaming(false);
        slint::platform::update_timers_and_animations();
    }
    ui.invoke_start_joke("math".into());
    assert_eq!(ui.get_joke(), "");
}
