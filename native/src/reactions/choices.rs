/// Telegram standard reactions, with the compact row first.
const QUICK: [&str; 7] = ["👍", "❤", "🔥", "🤣", "😱", "😢", "🙏"];
const MORE: &str = "👎 🥰 👏 😁 🤔 🤯 🤬 🎉 🤩 🤮 💩 👌 🕊 🤡 🥱 🥴 😍 🐳 ❤‍🔥 🌚 🌭 💯 ⚡ 🍌 🏆 💔 🤨 😐 🍓 🍾 💋 🖕 😈 😴 😭 🤓 👻 👨‍💻 👀 🎃 🙈 😇 😨 🤝 ✍ 🤗 🫡 🎅 🎄 ☃ 💅 🤪 🗿 🆒 💘 🙉 🦄 😘 💊 🙊 😎 👾 🤷‍♂ 🤷 🤷‍♀ 😡";

#[derive(Default)]
pub enum Allowed {
    #[default]
    Unknown,
    Loading,
    Any,
    Only(Vec<String>),
}

impl Allowed {
    pub fn begin_lookup(&mut self) -> bool {
        if !matches!(self, Self::Unknown) {
            return false;
        }
        *self = Self::Loading;
        true
    }

    pub fn begin_change(
        &self,
        pending: &mut std::collections::HashSet<i32>,
        id: i32,
        key: &str,
        mine: bool,
    ) -> Option<String> {
        let next = self.toggle(key, mine)?;
        pending.insert(id).then_some(next)
    }

    fn toggle(&self, key: &str, mine: bool) -> Option<String> {
        if key.is_empty() || key == "paid" {
            return None;
        }
        if mine {
            return Some(String::new());
        }
        match self {
            Self::Unknown | Self::Loading => None,
            Self::Only(list) if !list.iter().any(|v| v.replace('\u{fe0f}', "") == key) => None,
            _ => Some(key.to_owned()),
        }
    }

    pub fn choices(&self) -> Vec<String> {
        match self {
            Self::Unknown | Self::Loading => vec![],
            Self::Any => QUICK
                .into_iter()
                .chain(MORE.split_whitespace())
                .map(String::from)
                .collect(),
            Self::Only(list) => {
                let mut out = Vec::new();
                for item in list {
                    let key = item.replace('\u{fe0f}', "");
                    if !key.is_empty()
                        && key != "paid"
                        && !key.starts_with("custom:")
                        && !out.contains(&key)
                    {
                        out.push(key);
                    }
                }
                out.sort_by_key(|key| QUICK.iter().position(|q| q == key).unwrap_or(QUICK.len()));
                out
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopen_retries_failed_lookup_but_not_pending_or_known_permissions() {
        let mut allowed = Allowed::Unknown;
        assert!(allowed.begin_lookup());
        assert!(!allowed.begin_lookup());
        assert!(allowed.choices().is_empty());
        assert_eq!(allowed.toggle("👍", false), None);
        allowed = Allowed::Unknown;
        assert!(allowed.begin_lookup());
        assert!(!Allowed::Only(vec![]).begin_lookup());
        assert!(!Allowed::Any.begin_lookup());
    }

    #[test]
    fn pending_change_blocks_only_the_same_message_until_completion() {
        let mut pending = std::collections::HashSet::new();
        let allowed = Allowed::Any;
        assert_eq!(allowed.begin_change(&mut pending, 1, "paid", false), None);
        assert!(allowed.begin_change(&mut pending, 1, "👍", false).is_some());
        assert_eq!(allowed.begin_change(&mut pending, 1, "🔥", false), None);
        assert_eq!(allowed.begin_change(&mut pending, 1, "👍", true), None);
        assert!(allowed.begin_change(&mut pending, 2, "🔥", false).is_some());
        pending.remove(&1);
        assert!(allowed.begin_change(&mut pending, 1, "🔥", false).is_some());
    }

    #[test]
    fn guard_additions_but_allow_removal_of_old_reactions() {
        let only = Allowed::Only(vec!["❤️".into()]);
        assert_eq!(only.toggle("❤", false).as_deref(), Some("❤"));
        assert_eq!(only.toggle("🔥", false), None);
        assert_eq!(only.toggle("🔥", true).as_deref(), Some(""));
        assert_eq!(Allowed::Unknown.toggle("👍", false), None);
        assert_eq!(Allowed::Any.toggle("paid", true), None);
        assert_eq!(Allowed::Any.toggle("", false), None);
    }

    #[test]
    fn picker_keeps_quick_first_and_all_allowed_extras() {
        let all = Allowed::Any.choices();
        assert!(all.len() > 60);
        assert_eq!(&all[..3], &["👍", "❤", "🔥"]);
        let only = Allowed::Only(
            "👀 👏 ❤️ ❤ 🔥 👍 😎 😢 👻 💔 paid custom:42"
                .split_whitespace()
                .map(String::from)
                .collect(),
        );
        assert_eq!(
            only.choices(),
            ["👍", "❤", "🔥", "😢", "👀", "👏", "😎", "👻", "💔"]
        );
        assert!(Allowed::Unknown.choices().is_empty());
        assert!(Allowed::Only(vec![]).choices().is_empty());
    }
}
