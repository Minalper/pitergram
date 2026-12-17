#[derive(Default)]
pub struct Gate {
    pub request: u64,
    seen: bool,
}

impl Gate {
    pub fn reset(&mut self) -> u64 {
        self.request += 1;
        self.seen = false;
        self.request
    }

    pub fn show(&mut self, request: u64, visible: bool, now: i64, expires: i64) -> bool {
        if request != self.request || self.seen || !visible || now >= expires {
            return false;
        }
        self.seen = true;
        true
    }
}

#[test]
fn only_first_visible_frame_of_current_request_counts() {
    let mut gate = Gate::default();
    let old = gate.reset();
    let current = gate.reset();
    assert!(!gate.show(old, true, 10, 11));
    assert!(!gate.show(current, false, 10, 11));
    assert!(!gate.show(current, true, 11, 11));
    assert!(gate.show(current, true, 10, 11));
    assert!(!gate.show(current, true, 10, 11));
}
