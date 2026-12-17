use std::collections::HashSet;

#[derive(Default)]
pub struct Policy(pub Option<HashSet<i64>>);

impl Policy {
    pub fn allows(&self, peer: Option<i64>) -> bool {

        self.0.as_ref().is_some_and(|ids| match peer {
            Some(id) => !ids.contains(&id),
            None => ids.is_empty(),
        })
    }
}

#[test]
fn previews_fail_closed_and_unidentified_notifications_need_an_empty_list() {
    let mut policy = Policy::default();
    assert!(!policy.allows(Some(7)));
    assert!(!policy.allows(None));
    policy.0 = Some(HashSet::new());
    assert!(policy.allows(None));
    policy.0.as_mut().unwrap().insert(7);
    assert!(!policy.allows(Some(7)));
    assert!(policy.allows(Some(8)));
    assert!(!policy.allows(None));
}
