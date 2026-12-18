use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Potato,
    Freeze,
}

impl Mode {
    pub fn bounds(self, width: u32, height: u32, max: (u32, u32)) -> (u32, u32) {
        if self == Self::Normal {
            return max;
        }
        let (w, h) = if width >= height {
            (256, 144)
        } else {
            (144, 256)
        };
        (max.0.min(w), max.1.min(h))
    }
}

// Hold the last picture only; never pause the engine or wait on the UI thread.
#[derive(Default)]
pub struct Clock {
    next: Option<Instant>,
    count: u8,
}

impl Clock {
    pub fn due(&self, mode: Mode, now: Instant) -> bool {
        mode == Mode::Normal || self.next.is_none_or(|t| now >= t)
    }

    pub fn shown(&mut self, mode: Mode, now: Instant) {
        self.count = if mode == Mode::Freeze {
            (self.count + 1) % 36
        } else {
            0
        };
        let hold = mode == Mode::Freeze && self.count == 0;
        self.next = (mode != Mode::Normal)
            .then(|| now + Duration::from_millis(if hold { 400 } else { 67 }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_frames_and_holds_only_the_picture() {
        let start = Instant::now();
        for mode in [Mode::Potato, Mode::Freeze] {
            let mut clock = Clock::default();
            let mut shown = Vec::new();
            for ms in 0..4000 {
                let now = start + Duration::from_millis(ms);
                if clock.due(mode, now) {
                    clock.shown(mode, now);
                    shown.push(ms);
                }
            }
            assert_eq!(shown[0], 0);
            assert_eq!(shown.iter().filter(|&&t| t < 1000).count(), 15);
            assert!(shown.windows(2).all(|w| w[1] - w[0] >= 67));
            assert_eq!(
                shown.windows(2).any(|w| w[1] - w[0] >= 400),
                mode == Mode::Freeze
            );
            assert!(clock.due(Mode::Normal, start + Duration::from_millis(4000)));
        }
    }

    #[test]
    fn bounds_follow_orientation_and_viewport() {
        assert_eq!(Mode::Normal.bounds(1920, 1080, (900, 600)), (900, 600));
        assert_eq!(Mode::Potato.bounds(1920, 1080, (900, 600)), (256, 144));
        assert_eq!(Mode::Freeze.bounds(1080, 1920, (900, 600)), (144, 256));
        assert_eq!(Mode::Potato.bounds(1920, 1080, (200, 100)), (200, 100));
    }
}
