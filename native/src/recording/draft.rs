// Peer, chat generation (even when returning to the same peer), reply/thread.
pub type Target = (i64, u64, Option<i32>);

pub struct Draft {
    pub target: Target,
    pub ready: Option<(Vec<u8>, u32)>,
}

impl Draft {
    pub fn new(target: Target) -> Self {
        Self {
            target,
            ready: None,
        }
    }

    pub fn take(&mut self, current: Option<Target>) -> Option<(Vec<u8>, u32)> {
        if current != Some(self.target) {
            return None;
        }
        self.ready.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_reviewed_voice_for_original_target_can_leave_once() {
        let mut draft = Draft::new((42, 7, Some(8)));
        assert!(draft.take(Some((42, 7, Some(8)))).is_none());
        draft.ready = Some((vec![1], 1));
        for other in [
            None,
            Some((41, 7, Some(8))),
            Some((42, 8, Some(8))),
            Some((42, 7, None)),
        ] {
            assert!(draft.take(other).is_none());
        }
        assert_eq!(draft.take(Some((42, 7, Some(8)))), Some((vec![1], 1)));
        assert!(draft.take(Some((42, 7, Some(8)))).is_none());
    }
}
