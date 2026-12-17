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

#[cfg(windows)]
thread_local! {
    static CLOCK: std::cell::RefCell<Clock> = Default::default();
}
#[cfg(windows)]
pub fn update(id: i64, connected: bool) -> slint::SharedString {
    CLOCK.with_borrow_mut(|c| c.update(id, connected, Instant::now()).into())
}

// Play once, not a background loop. The embedded PCM lives for the full process.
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

#[cfg(test)]
mod tests {
    use super::*;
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
