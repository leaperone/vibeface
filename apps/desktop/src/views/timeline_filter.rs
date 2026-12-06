//! Filtering used by the Bot chat timeline.

use crate::ui::{Message, Question};
use std::collections::{HashMap, HashSet};

/// Keep the Node's canonical message order.  Ranked messages sort lexically by
/// their opaque rank; local messages without a rank remain at the end.
pub fn by_rank(messages: &[Message]) -> Vec<Message> {
    let mut ordered = messages.to_vec();
    ordered.sort_by(|a, b| match (&a.rank, &b.rank) {
        (Some(a), Some(b)) => a.cmp(b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    ordered
}

/// Thread the first assistant reply immediately after the message it answers.
/// Later replies to that same message stay at their ranked position. Messages
/// marked as merged/merging joined the active reply and are shown before it.
pub fn thread_replies(messages: &[Message], joined: &HashSet<String>) -> Vec<Message> {
    let ids: HashSet<&str> = messages
        .iter()
        .map(|message| message.message_id.as_str())
        .collect();
    let mut first: HashMap<String, Message> = HashMap::new();
    let mut merged: HashMap<String, Vec<Message>> = HashMap::new();
    let mut moved = HashSet::new();
    let mut head: Option<String> = None;

    for message in messages {
        let target = (message.role == "assistant")
            .then_some(message.in_reply_to.as_ref())
            .flatten()
            .filter(|target| ids.contains(target.as_str()))
            .cloned();
        if let Some(target) = target {
            if let std::collections::hash_map::Entry::Vacant(entry) = first.entry(target) {
                entry.insert(message.clone());
                moved.insert(message.message_id.clone());
            }
        } else if head.is_some() && joined.contains(&message.message_id) {
            if let Some(head) = &head {
                merged
                    .entry(head.clone())
                    .or_default()
                    .push(message.clone());
            }
            moved.insert(message.message_id.clone());
        } else {
            head = Some(message.message_id.clone());
        }
    }

    let reply = |message_id: &str| {
        first
            .get(message_id)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut result = Vec::with_capacity(messages.len());
    for message in messages {
        if moved.contains(&message.message_id) {
            continue;
        }
        result.push(message.clone());
        if let Some(items) = merged.get(&message.message_id) {
            for item in items {
                result.push(item.clone());
                result.extend(reply(&item.message_id));
            }
        }
        result.extend(reply(&message.message_id));
    }
    result
}

/// Bot chat keeps transcript messages and open/settled question cards in its main column.
/// Tool progress and other operational rows belong to the activity panel.
pub fn timeline_messages(messages: &[Message]) -> Vec<Message> {
    let transcript = messages
        .iter()
        .filter(|message| matches!(message.role.as_str(), "user" | "assistant" | "bot"))
        .cloned()
        .collect::<Vec<_>>();
    let joined = transcript
        .iter()
        .filter(|message| {
            message.role == "user"
                && (message.merged.is_some()
                    || matches!(
                        message.status.as_deref(),
                        Some("merging" | "merged" | "steering")
                    ))
        })
        .map(|message| message.message_id.clone())
        .collect();
    thread_replies(&by_rank(&transcript), &joined)
}

pub fn timeline_questions<'a>(
    questions: &'a [Question],
    conversation_id: &str,
) -> Vec<&'a Question> {
    questions
        .iter()
        .filter(|question| question.conversation_id == conversation_id)
        .collect()
}

/// Interleave question asides before the first strictly newer transcript message.
pub fn timeline_rows(
    messages: &[Message],
    questions: &[Question],
    conversation_id: &str,
) -> Vec<Message> {
    let scoped_questions = questions
        .iter()
        .filter(|question| question.conversation_id == conversation_id)
        .cloned()
        .collect::<Vec<_>>();
    let answer_ids = scoped_questions
        .iter()
        .map(|question| question.question_id.as_str())
        .collect::<HashSet<_>>();
    let transcript = messages
        .iter()
        .filter(|message| matches!(message.role.as_str(), "user" | "assistant" | "bot"))
        .filter(|message| {
            message
                .answers
                .as_deref()
                .is_none_or(|answer| !answer_ids.contains(answer))
        })
        .cloned()
        .collect::<Vec<_>>();
    let ranked = by_rank(&transcript);
    let joined = ranked
        .iter()
        .filter(|message| {
            message.role == "user"
                && (message.merged.is_some()
                    || matches!(
                        message.status.as_deref(),
                        Some("merging" | "merged" | "steering")
                    ))
        })
        .map(|message| message.message_id.clone())
        .collect();
    let messages = thread_replies(&ranked, &joined);
    let mut questions = scoped_questions;
    questions.sort_by_key(|question| question.created_at_ms);
    let mut before = HashMap::<String, Vec<Message>>::new();
    let mut rest = Vec::new();
    let mut cursor = 0;
    for question in questions {
        let aside = Message {
            message_id: format!("question:{}", question.question_id),
            role: "question".into(),
            created_at_ms: question.created_at_ms,
            ..Default::default()
        };
        while cursor < ranked.len() && ranked[cursor].created_at_ms <= question.created_at_ms {
            cursor += 1;
        }
        if let Some(next) = ranked.get(cursor) {
            before
                .entry(next.message_id.clone())
                .or_default()
                .push(aside);
        } else {
            rest.push(aside);
        }
    }
    let mut rows = Vec::with_capacity(
        messages.len() + before.values().map(Vec::len).sum::<usize>() + rest.len(),
    );
    for message in &messages {
        if let Some(asides) = before.remove(&message.message_id) {
            rows.extend(asides);
        }
        rows.push(message.clone());
    }
    rows.extend(rest);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, role: &str, rank: Option<&str>, in_reply_to: Option<&str>) -> Message {
        Message {
            message_id: id.into(),
            role: role.into(),
            rank: rank.map(str::to_owned),
            in_reply_to: in_reply_to.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn only_transcript_roles_remain() {
        let rows = vec![
            Message {
                role: "user".into(),
                message_id: "u".into(),
                ..Default::default()
            },
            Message {
                role: "tool".into(),
                message_id: "t".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                message_id: "a".into(),
                ..Default::default()
            },
        ];
        assert_eq!(
            timeline_messages(&rows)
                .iter()
                .map(|row| row.message_id.as_str())
                .collect::<Vec<_>>(),
            ["u", "a"]
        );
    }

    #[test]
    fn questions_are_scoped_to_chat() {
        let rows = vec![
            Question {
                conversation_id: "chat".into(),
                question_id: "q".into(),
                ..Default::default()
            },
            Question {
                conversation_id: "other".into(),
                question_id: "x".into(),
                ..Default::default()
            },
        ];
        assert_eq!(timeline_questions(&rows, "chat").len(), 1);
    }

    #[test]
    fn questions_are_interleaved_before_first_newer_ranked_message() {
        let mut first = message("m1", "user", Some("1"), None);
        first.created_at_ms = 10;
        let mut second = message("m2", "user", Some("2"), None);
        second.created_at_ms = 20;
        let mut reply = message("r1", "assistant", Some("3"), Some("m1"));
        reply.created_at_ms = 30;
        let rows = timeline_rows(
            &[first, second, reply],
            &[Question {
                question_id: "q".into(),
                conversation_id: "chat".into(),
                created_at_ms: 15,
                ..Default::default()
            }],
            "chat",
        );
        assert_eq!(
            rows.iter()
                .map(|row| row.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["m1", "r1", "question:q", "m2"]
        );
    }

    #[test]
    fn ranked_messages_are_reordered_and_unranked_messages_stay_last() {
        let rows = vec![
            message("late", "user", Some("0002"), None),
            message("local", "user", None, None),
            message("first", "user", Some("0001"), None),
        ];
        assert_eq!(
            by_rank(&rows)
                .iter()
                .map(|row| row.message_id.as_str())
                .collect::<Vec<_>>(),
            ["first", "late", "local"]
        );
    }

    #[test]
    fn first_assistant_reply_is_threaded_but_late_report_stays_ranked() {
        let rows = vec![
            message("a", "user", Some("0001"), None),
            message("ra", "assistant", Some("0002"), Some("a")),
            message("b", "user", Some("0003"), None),
            message("rb", "assistant", Some("0004"), Some("b")),
            message("report", "assistant", Some("0005"), Some("a")),
        ];
        assert_eq!(
            timeline_messages(&rows)
                .iter()
                .map(|row| row.message_id.as_str())
                .collect::<Vec<_>>(),
            ["a", "ra", "b", "rb", "report"]
        );
    }

    #[test]
    fn merged_messages_join_the_reply_before_it() {
        let mut joined = HashSet::from(["j1".to_owned(), "j2".to_owned()]);
        let rows = vec![
            message("a", "user", Some("0001"), None),
            message("j1", "user", Some("0002"), None),
            message("j2", "user", Some("0003"), None),
            message("ra", "assistant", Some("0004"), Some("a")),
            message("b", "user", Some("0005"), None),
            message("rb", "assistant", Some("0006"), Some("b")),
        ];
        assert_eq!(
            thread_replies(&rows, &joined)
                .iter()
                .map(|row| row.message_id.as_str())
                .collect::<Vec<_>>(),
            ["a", "j1", "j2", "ra", "b", "rb"]
        );
        joined.clear();
        let mut merged = rows[1].clone();
        merged.merged = Some("answered".into());
        let mut merged_again = rows[2].clone();
        merged_again.status = Some("merging".into());
        let rows = vec![rows[0].clone(), merged, merged_again, rows[3].clone()];
        assert_eq!(
            timeline_messages(&rows)
                .iter()
                .map(|row| row.message_id.as_str())
                .collect::<Vec<_>>(),
            ["a", "j1", "j2", "ra"]
        );
    }
}
