//! Filtering used by the Bot chat timeline.

use crate::ui::{Message, Question};

/// Bot chat keeps transcript messages and open/settled question cards in its main column.
/// Tool progress and other operational rows belong to the activity panel.
pub fn timeline_messages(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .filter(|message| matches!(message.role.as_str(), "user" | "assistant" | "bot"))
        .cloned()
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
