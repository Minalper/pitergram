#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Choice {
    key: Vec<u8>,
    pub text: String,
    pub chosen: bool,
    pub correct: bool,
    pub voters: Option<i32>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Poll {
    id: i64,
    pub question: String,
    pub multiple: bool,
    pub quiz: bool,
    pub public: bool,
    pub closed: bool,
    pub total: Option<i32>,
    pub solution: Option<String>,
    pub choices: Vec<Choice>,
}

impl Poll {
    fn apply(&mut self, results: Vec<tl::enums::PollAnswerVoters>) {
        for tl::enums::PollAnswerVoters::Voters(v) in results {
            if let Some(c) = self.choices.iter_mut().find(|c| c.key == v.option) {
                c.chosen = v.chosen;
                c.correct = v.correct;
                c.voters = v.voters;
            }
        }
    }
    pub fn percentage(&self, choice: &Choice) -> Option<i64> {
        let total = i64::from(self.total?);
        let votes = i64::from(choice.voters?);
        (total > 0 && (0..=total).contains(&votes)).then(|| (100 * votes + total / 2) / total)
    }
    pub fn can_vote(&self) -> bool {
        !self.closed && !self.choices.iter().any(|c| c.chosen)
    }
    fn ballot(&self, shown: &Self, indices: &[usize]) -> Option<Vec<Vec<u8>>> {
        if !self.can_vote()
            || self.id != shown.id
            || self.question != shown.question
            || self.public != shown.public
            || self.quiz != shown.quiz
            || self.multiple != shown.multiple
            || self.choices.len() != shown.choices.len()
            || !shown.choices.iter().all(|choice| {
                self.choices
                    .iter()
                    .any(|c| c.key == choice.key && c.text == choice.text)
            })
            || indices.is_empty()
            || (!self.multiple && indices.len() != 1)
        {
            return None;
        }
        let mut keys = Vec::new();
        for &i in indices {
            let choice = shown.choices.get(i)?;
            if keys.contains(&choice.key) {
                return None;
            }
            keys.push(choice.key.clone());
        }
        Some(keys)
    }
}

use crate::{chats, error::UiError, tg::Telegram};
use grammers_client::tl::{self, enums as e};

fn unavailable() -> UiError {
    UiError::new("POLL_CHANGED", "Poll unavailable or changed")
}

#[test]
fn hidden_attachments_cannot_be_voted_on() {
    assert!(text_ballot(false, [false, false]).is_ok());
    assert!(text_ballot(true, [false, false]).is_err());
    assert!(text_ballot(false, [false, true]).is_err());
}

fn text_ballot(
    question_media: bool,
    answers: impl IntoIterator<Item = bool>,
) -> Result<(), UiError> {
    if question_media || answers.into_iter().any(|present| present) {
        return Err(UiError::new(
            "POLL_MEDIA",
            "Poll contains unsupported media",
        ));
    }
    Ok(())
}

pub(crate) fn decode(media: tl::types::MessageMediaPoll) -> Result<Poll, UiError> {
    let e::Poll::Poll(p) = media.poll;
    text_ballot(
        media.attached_media.is_some(),
        p.answers
            .iter()
            .map(|item| !matches!(item, e::PollAnswer::Answer(answer) if answer.media.is_none())),
    )?;
    let e::PollResults::Results(results) = media.results;
    let e::TextWithEntities::Entities(question) = p.question;
    let mut poll = Poll {
        id: p.id,
        question: question.text,
        multiple: p.multiple_choice,
        quiz: p.quiz,
        public: p.public_voters,
        closed: p.closed,
        total: results.total_voters,
        solution: results.solution,
        choices: Vec::new(),
    };
    for answer in p.answers {
        let e::PollAnswer::Answer(a) = answer else {
            return Err(unavailable());
        };
        let e::TextWithEntities::Entities(text) = a.text;
        if text.text.trim().is_empty() || poll.choices.iter().any(|c| c.key == a.option) {
            return Err(unavailable());
        }
        poll.choices.push(Choice {
            key: a.option,
            text: text.text,
            ..Default::default()
        });
    }
    poll.apply(results.results.unwrap_or_default());
    if p.hide_results_until_close && !p.closed {
        for choice in &mut poll.choices {
            choice.voters = None;
            choice.correct = false;
        }
        poll.solution = None;
    }
    Ok(poll)
}

pub async fn perform(
    tg: &Telegram,
    owner: i64,
    peer_id: i64,
    id: i32,
    vote: Option<(Poll, Vec<usize>)>,
    current: impl Fn() -> bool,
) -> Result<Poll, UiError> {
    let handles = tg.handles().await?;
    if handles.owner != owner || !current() || id <= 0 {
        return Err(unavailable());
    }
    let peer = chats::resolve_peer(&handles, peer_id).await?;
    let client = &handles.client;
    let fetch = async || {
        let m = client
            .get_messages_by_id(peer, &[id])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(unavailable)?;
        if m.id() != id || chats::dialog_id(m.peer_id()) != peer_id {
            return Err(unavailable());
        }
        let e::Message::Message(m) = m.raw else {
            return Err(unavailable());
        };
        let Some(e::MessageMedia::Poll(media)) = m.media else {
            return Err(unavailable());
        };
        decode(*media)
    };
    let cache = |poll: &Poll| {
        if !tg.is_locked() && current() {
            // A cache failure must not turn a confirmed vote into a retry.
            let _ = chats::with_db(&handles.db, |conn| {
                crate::store::chats::set_poll(conn, peer_id, id, poll)
            });
        }
    };
    let fresh = fetch().await?;
    let Some((shown, indices)) = vote else {
        cache(&fresh);
        return Ok(fresh);
    };
    let options = fresh.ballot(&shown, &indices).ok_or_else(unavailable)?;
    let active = tg.handles().await?;
    if !std::sync::Arc::ptr_eq(&handles.session, &active.session) || tg.is_locked() || !current() {
        return Err(unavailable());
    }
    client
        .invoke(&tl::functions::messages::SendVote {
            peer: peer.into(),
            msg_id: id,
            options,
        })
        .await?;
    // Never synthesize totals or retry a vote when the read-back fails.
    let result = fetch()
        .await
        .map_err(|_| UiError::new("POLL_UNCONFIRMED", "Refresh poll"))?;
    if result.id != shown.id
        || !indices.iter().all(|&i| {
            result
                .choices
                .iter()
                .any(|c| c.key == shown.choices[i].key && c.chosen)
        })
    {
        return Err(UiError::new("POLL_UNCONFIRMED", "Refresh poll"));
    }
    cache(&result);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Poll {
        Poll {
            id: 1,
            question: "Which?".into(),
            choices: [vec![0, 255], vec![8]]
                .into_iter()
                .map(|key| Choice {
                    key,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn ballot_uses_binary_keys_and_rejects_invalid_selection() {
        let mut p = sample();
        assert_eq!(p.ballot(&p, &[0]), Some(vec![vec![0, 255]]));
        for indices in [&[][..], &[0, 1], &[0, 0], &[2]] {
            assert!(p.ballot(&p, indices).is_none());
        }
        p.multiple = true;
        assert_eq!(p.ballot(&p, &[1, 0]), Some(vec![vec![8], vec![0, 255]]));
        assert!(p.ballot(&p, &[0, 0]).is_none());
    }
    #[test]
    fn stale_and_completed_ballots_are_read_only() {
        let shown = sample();
        let mut p = sample();
        p.closed = true;
        assert!(p.ballot(&shown, &[1]).is_none());
        p.closed = false;
        p.quiz = true;
        p.choices[0].chosen = true;
        assert!(!p.can_vote());
        p = sample();
        p.choices[1].key = vec![0];
        assert!(p.ballot(&shown, &[1]).is_none());
        p = sample();
        p.choices[0].text = "Changed alternative".into();
        assert!(p.ballot(&shown, &[1]).is_none());
        p = sample();
        p.public = true;
        assert!(p.ballot(&shown, &[1]).is_none());
    }
    #[test]
    fn percentages_use_people_not_selections_and_never_guess_hidden_counts() {
        let mut p = sample();
        p.multiple = true;
        p.total = Some(3);
        p.choices[0].voters = Some(2);
        p.choices[1].voters = Some(2);
        assert_eq!(p.percentage(&p.choices[0]), Some(67));
        p.choices[0].voters = None;
        assert_eq!(p.percentage(&p.choices[0]), None);
        p.total = None;
        assert_eq!(p.percentage(&p.choices[1]), None);
        p.total = Some(0);
        assert_eq!(p.percentage(&p.choices[1]), None);
        p.total = Some(i32::MAX);
        p.choices[1].voters = p.total;
        assert_eq!(p.percentage(&p.choices[1]), Some(100));
    }
    #[test]
    fn quiz_results_match_by_key_not_position() {
        let mut poll = sample();
        poll.quiz = true;
        let votes = |option, chosen, correct, voters| {
            tl::types::PollAnswerVoters {
                option,
                chosen,
                correct,
                voters,
                recent_voters: None,
            }
            .into()
        };
        poll.apply(vec![
            votes(vec![8], true, false, None),
            votes(vec![0, 255], false, true, Some(3)),
        ]);
        assert!(poll.choices[0].correct && poll.choices[1].chosen);
        assert_eq!(poll.choices[0].voters, Some(3));
        assert_eq!(poll.choices[1].voters, None);
        assert!(!poll.can_vote());
    }
}
