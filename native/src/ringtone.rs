//! Local playback only. Never route ringtone samples into the microphone.
use crate::{AppWindow, Theme, audio, menus, notify, settings, tg};
use oxigram_core::{tr, vault};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    path::PathBuf,
    time::{Duration, Instant},
};

struct Playing {
    id: i64,
    incoming: bool,
    engine: audio::Engine,
    started: Instant,
    _timer: slint::Timer,
}
thread_local! { static SOUND: RefCell<Option<Playing>> = const { RefCell::new(None) }; }

fn file() -> Option<PathBuf> {
    settings::dir().map(|d| d.join("ringtone.audio"))
}

pub fn stop() {
    SOUND.with_borrow_mut(|slot| *slot = None);
}

fn tick() {
    SOUND.with_borrow_mut(|slot| {
        let Some(sound) = slot else { return };
        let preview = sound.id == 0;
        let elapsed = sound.started.elapsed();
        if sound.engine.failed()
            || tg().is_locked()
            || notify::streaming()
            || (sound.incoming && !preview && notify::mute_all())
            || elapsed >= Duration::from_secs(if preview { 5 } else { 60 })
            || crate::ui().is_none_or(|ui| {
                ui.get_space_open()
                    || ui.get_stage() != "ready"
                    || (preview
                        && (!ui.get_settings_open() || ui.get_settings_page() != "notifications"))
                    || (!preview
                        && (ui.get_voice_id().as_str() != sound.id.to_string()
                            || !tg().proxy().allows_calls()))
            })
        {
            *slot = None;
        } else if sound.engine.finished() {
            if sound.incoming && !preview {
                sound.engine = audio::Engine::ring(true, file());
            } else {
                *slot = None;
            }
        }
    });
}

fn play(id: i64, incoming: bool) {
    SOUND.with_borrow_mut(|slot| {
        if id != 0
            && slot
                .as_ref()
                .is_some_and(|s| s.id == id && s.incoming == incoming)
        {
            return;
        }
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(200), tick);
        *slot = Some(Playing {
            id,
            incoming,
            started: Instant::now(),
            _timer: timer,
            engine: audio::Engine::ring(incoming, file()),
        });
    });
}

fn allowed(
    id: i64,
    incoming: bool,
    dialing: bool,
    protected: bool,
    muted: bool,
    silent_dial: bool,
) -> bool {
    id != 0
        && incoming != dialing
        && if incoming {
            !muted && !protected
        } else {
            !silent_dial
        }
}

pub fn state(id: i64, incoming: bool, dialing: bool, protected: bool) {
    let silent = settings::dir().is_none_or(|dir| dir.join("silent-dial").exists());
    if !notify::streaming() && allowed(id, incoming, dialing, protected, notify::mute_all(), silent)
    {
        play(id, incoming);
    } else {
        stop();
    }
}

fn available(ui: &AppWindow) -> bool {
    ui.get_settings_open()
        && ui.get_settings_page() == "notifications"
        && ui.get_stage() == "ready"
        && !ui.get_space_open()
        && !tg().is_locked()
        && !notify::streaming()
        && ui.get_voice_id().is_empty()
}

pub fn wire(ui: &AppWindow) {
    let Some(dir) = settings::dir() else { return };
    let theme = ui.global::<Theme>();
    theme.set_custom_ring(file().is_some_and(|p| p.is_file()));
    theme.set_silent_dial(dir.join("silent-dial").exists());
    theme.on_ring_action(move |action| {
        let Some(ui) = crate::ui().filter(available) else {
            return;
        };
        let Some(path) = file() else { return };
        let theme = ui.global::<Theme>();
        stop();
        match action.as_str() {
            "preview" => play(0, true),
            "dial" => {
                let flag = dir.join("silent-dial");
                let off = !theme.get_silent_dial();
                if (if off {
                    vault::write_atomic(&flag, b"1")
                } else {
                    std::fs::remove_file(flag)
                })
                .is_ok()
                {
                    theme.set_silent_dial(off);
                } else {
                    menus::toast(tr!("Could not save call sounds"));
                }
            }
            "reset" if !theme.get_ring_busy() => match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    menus::toast(tr!("Could not save call sounds"))
                }
                _ => theme.set_custom_ring(false),
            },
            "pick" if !theme.get_ring_busy() => {
                theme.set_ring_busy(true);
                crate::run(
                    async {
                        let file = rfd::AsyncFileDialog::new()
                            .add_filter("MP3, WAV", &["mp3", "wav"])
                            .pick_file()
                            .await?;
                        Some(
                            tokio::task::spawn_blocking(move || audio::ringtone_bytes(file.path()))
                                .await
                                .ok()
                                .flatten(),
                        )
                    },
                    move |result| {
                        let Some(ui) = crate::ui() else { return };
                        let theme = ui.global::<Theme>();
                        theme.set_ring_busy(false);
                        let Some(bytes) = result else { return };
                        if !available(&ui) {
                            return;
                        }
                        let Some(bytes) = bytes else {
                            menus::toast(tr!("Choose a valid MP3 or WAV up to 8 MB"));
                            return;
                        };
                        if vault::write_atomic(&path, &bytes).is_ok() {
                            theme.set_custom_ring(true);
                        } else {
                            menus::toast(tr!("Could not save call sounds"));
                        }
                    },
                );
            }
            _ => (),
        }
    });
}

#[test]
fn call_sounds_respect_phase_and_privacy() {
    assert!(allowed(1, false, true, false, false, false));
    assert!(allowed(2, true, false, false, false, false));
    assert!(!allowed(2, true, false, true, false, false));
    assert!(!allowed(2, true, false, false, true, false));
    assert!(!allowed(1, false, true, false, false, true));
    assert!(!allowed(1, false, false, false, false, false));
    assert!(!allowed(0, false, true, false, false, false));
}
