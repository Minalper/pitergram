use std::time::Instant;
#[derive(Default)]
struct Clock {
    id: i64,
    start: Option<Instant>,
}
impl Clock {
    fn update(&mut self, id: i64, connected: bool, now: Instant) -> String {
        if self.id != id || id == 0 {
            self.id = id;
            self.start = None;
        }
        if connected && id != 0 {
            self.start.get_or_insert(now);
        }
        self.start
            .map(|start| {
                let s = now.duration_since(start).as_secs();
                format!("{:02}:{:02}", s / 60, s % 60)
            })
            .unwrap_or_default()
    }
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
thread_local! {
    static CLOCK: std::cell::RefCell<Clock> = Default::default();
}
#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
pub fn update(id: i64, connected: bool) -> slint::SharedString {
    CLOCK.with_borrow_mut(|c| c.update(id, connected, Instant::now()).into())
}

// Play once, not a background loop. The embedded PCM lives for the full process.
#[cfg(target_os = "macos")]
pub fn ring(on: bool) {
    if on && !crate::notify::mute_all() {
        #[link(name = "AppKit", kind = "framework")]
        unsafe extern "C" { fn NSBeep(); }
        unsafe { NSBeep() };
    }
}

#[cfg(windows)]
pub fn ring(on: bool) {
    use windows::{
        Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT},
        core::PCWSTR,
    };
    static WAV: &[u8] = include_bytes!("chime.wav");
    let sound = if on && !crate::notify::mute_all() {
        PCWSTR(WAV.as_ptr().cast())
    } else {
        PCWSTR::null()
    };
    // SAFETY: SND_MEMORY accepts a pointer to RIFF bytes, null stops the sound.
    unsafe {
        let _ = PlaySoundW(sound, None, SND_ASYNC | SND_MEMORY | SND_NODEFAULT);
    }
}

fn label_devices(rows: &mut [(String, String)]) {
    rows.sort();
    for group in rows.chunk_by_mut(|a, b| a.0 == b.0) {
        if group.len() > 1 {
            for (index, (name, _)) in group.iter_mut().enumerate() {
                *name = format!("{name} ({})", index + 1);
            }
        }
    }
}

#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
pub fn wire(window: &crate::AppWindow) {
    use oxigram_core::{calls::AudioAction, tr};
    use slint::{ModelRc, SharedString, VecModel};
    window.on_voice_audio(|input, op, uid, label| {
        let Some(ui) = crate::ui() else { return };
        let call = ui.get_voice_id().to_string();
        let Ok(id) = call.parse() else { return };
        if ui.get_voice_pending() || ui.get_voice_time().is_empty() {
            return;
        }
        let muted = if input {
            !ui.get_voice_muted()
        } else {
            !ui.get_voice_silent()
        };
        let action = match op.as_str() {
            "list" => AudioAction::Devices { input },
            "select" => AudioAction::Select {
                input,
                uid: uid.to_string(),
            },
            "mute" => AudioAction::Mute { input, muted },
            _ => return,
        };
        let list = op == "list";
        let select = op == "select";
        let label = label.to_string();
        ui.set_voice_pending(true);
        crate::run(crate::tg().ui.call_audio(id, action), move |result| {
            let Some(ui) = crate::ui().filter(|ui| ui.get_voice_id().as_str() == call) else {
                return;
            };
            ui.set_voice_pending(false);
            match result {
                Err(e) => crate::menus::toast(e.message),
                Ok(mut rows) if list => {
                    label_devices(&mut rows);
                    rows.insert(0, (tr!("System default"), String::new()));
                    let model = rows
                        .into_iter()
                        .map(|(name, uid)| {
                            ModelRc::from([SharedString::from(name), SharedString::from(uid)])
                        })
                        .collect::<Vec<_>>();
                    ui.set_voice_devices(ModelRc::new(VecModel::from(model)));
                    ui.set_voice_picker(if input { 1 } else { 2 });
                }
                Ok(_) if select => {
                    if input {
                        ui.set_voice_input(label.into());
                    } else {
                        ui.set_voice_output(label.into());
                    }
                    ui.set_voice_picker(0);
                }
                Ok(_) if input => ui.set_voice_muted(muted),
                Ok(_) => ui.set_voice_silent(muted),
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_endpoint_names_stay_distinguishable() {
        let mut rows = vec![
            ("USB".into(), "a".into()),
            ("USB".into(), "b".into()),
            ("Desk".into(), "c".into()),
        ];
        label_devices(&mut rows);
        rows.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(rows[0], ("USB (1)".into(), "a".into()));
        assert_eq!(rows[1], ("USB (2)".into(), "b".into()));
        assert_eq!(rows[2].0, "Desk");
    }
    #[test]
    fn timer_starts_at_connection_not_ringing() {
        let now = std::time::Instant::now();
        let mut clock = Clock::default();
        assert_eq!(clock.update(1, false, now), "");
        assert_eq!(clock.update(1, true, now), "00:00");
        let later = now + std::time::Duration::from_secs(65);
        assert_eq!(clock.update(1, true, later), "01:05");
        assert_eq!(clock.update(2, false, later), "");
        assert_eq!(clock.update(2, true, later), "00:00");
        assert_eq!(clock.update(0, false, later), "");
    }
}
