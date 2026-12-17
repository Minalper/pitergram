pub struct Identity {
    pub id: i64,
    pub admin: i64,
    pub participant: i64,
}

impl Identity {
    pub fn matches(&self, id: i64, admin: i64, participant: i64) -> bool {
        (self.id, self.admin, self.participant) == (id, admin, participant)
    }

    pub fn incoming(&self, me: i64, date: i32, now: i64) -> bool {
        self.participant == me
            && self.admin > 0
            && self.admin != me
            && (-30..60).contains(&(now - i64::from(date)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_replayed_or_swapped_calls() {
        let call = Identity {
            id: 7,
            admin: 12,
            participant: 34,
        };
        assert!(call.matches(7, 12, 34));
        assert!(!call.matches(6, 12, 34));
        assert!(!call.matches(7, 34, 12));
        assert!(!call.matches(7, 12, 45));
        assert!(call.incoming(34, 100, 105));
        assert!(!call.incoming(12, 100, 105));
        assert!(!call.incoming(34, 100, 300));
    }
}
