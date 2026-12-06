//! Pure question-card labels and pending-list helpers shared by desktop views.

use crate::ui::{Notification, Question};

pub const IGNORED_ANSWER: &str = "忽略";
pub const BULK_IGNORE_CONFIRM_AFTER_MS: i64 = 400;
pub const BULK_IGNORE_CONFIRM_AFTER_MS_ALIAS: i64 = BULK_IGNORE_CONFIRM_AFTER_MS;

pub fn declined(answer: &str) -> bool {
    let value = answer.trim();
    ["拒绝", "不允许", "不同意", "不行", "不要", "否", "取消"]
        .iter()
        .any(|prefix| value.starts_with(prefix))
        || ["deny", "decline", "no"].iter().any(|prefix| {
            let lower = value.to_ascii_lowercase();
            lower == *prefix
                || lower.strip_prefix(prefix).is_some_and(|tail| {
                    tail.chars()
                        .next()
                        .is_some_and(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
                })
        })
}

pub fn answer_label(answer: &str) -> String {
    let value = answer.trim();
    if value == IGNORED_ANSWER {
        "已忽略".into()
    } else if declined(value) {
        let bare = [
            "拒绝",
            "不允许",
            "不同意",
            "不行",
            "不要",
            "否",
            "取消",
            "deny",
            "decline",
            "no",
        ]
        .iter()
        .any(|item| value.eq_ignore_ascii_case(item));
        if bare {
            "已拒绝".into()
        } else {
            format!("已拒绝 · {answer}")
        }
    } else {
        format!("已回答 · {answer}")
    }
}

pub fn held_approval(question: &Question) -> bool {
    question
        .about
        .as_ref()
        .and_then(|about| about.request_id.as_ref())
        .is_some()
        && question.choices.iter().any(|choice| {
            choice.action.as_deref() == Some("allow_once")
                || choice.action.as_deref() == Some("deny")
        })
}

pub fn approval_note(question: &Question) -> Option<&'static str> {
    (held_approval(question)
        && question
            .choices
            .iter()
            .any(|choice| choice.action.as_deref() == Some("allow_once")))
    .then_some("只允许这一次；自己写回答或直接发新消息都算拒绝。")
}

pub fn answer_text(question: &Question, answer: &str) -> String {
    match question
        .choices
        .iter()
        .find(|choice| choice.label == answer)
        .and_then(|choice| choice.action.as_deref())
    {
        Some("allow_once") => "允许本次".into(),
        Some("deny") => "拒绝".into(),
        _ => answer.into(),
    }
}

pub fn settled_label(question: &Question, answer: &str) -> (String, &'static str) {
    if answer.trim() == IGNORED_ANSWER {
        return ("已忽略".into(), "ignored");
    }
    if held_approval(question) && !question.choices.iter().any(|choice| choice.label == answer) {
        return (format!("已拒绝 · {answer}"), "declined");
    }
    let text = answer_text(question, answer);
    let mark = if declined(&text) {
        "declined"
    } else {
        "answered"
    };
    (answer_label(&text), mark)
}

pub fn question_open(question: &Question) -> bool {
    question.answer.is_none() && question.closed.is_none()
}

pub fn question_inbox_dismissible(question: &Question) -> bool {
    question_open(question)
        && question
            .about
            .as_ref()
            .and_then(|about| about.request_id.as_ref())
            .is_none()
        && question.attention.as_ref().is_none_or(|attention| {
            attention.kind != "approval" && attention.kind != "browser_takeover"
        })
        && question
            .choices
            .iter()
            .all(|choice| choice.action.is_none())
}

pub struct BulkIgnoreLabels {
    pub ask: String,
    pub confirm: String,
    pub consequence: String,
}

pub fn bulk_ignore_labels(questions: &[Question]) -> BulkIgnoreLabels {
    let approvals = questions
        .iter()
        .filter(|question| held_approval(question))
        .count();
    BulkIgnoreLabels {
        ask: format!("全部忽略（{}）", questions.len()),
        confirm: format!("确认忽略 {} 个", questions.len()),
        consequence: if approvals > 0 {
            format!("其中 {approvals} 个审批会被拒绝，忽略后不能撤回。")
        } else {
            "忽略后不能撤回。".into()
        },
    }
}

pub fn bulk_ignore_summary(ignored: usize, closed: usize, failed: usize) -> String {
    let mut parts = Vec::new();
    if ignored > 0 {
        parts.push(format!("已忽略 {ignored} 个问题"));
    }
    if closed > 0 {
        parts.push(format!("{closed} 个已失效，已关闭"));
    }
    if failed > 0 {
        parts.push(format!("{failed} 个没成功，可以再试一次"));
    }
    format!(
        "{}。",
        if parts.is_empty() {
            "没有需要忽略的问题".into()
        } else {
            parts.join("，")
        }
    )
}

pub fn question_notice_ids(notifications: &[Notification], questions: &[Question]) -> Vec<String> {
    let ids: std::collections::HashSet<_> = questions
        .iter()
        .map(|question| format!("question:{}", question.question_id))
        .collect();
    notifications
        .iter()
        .filter(|notification| notification.kind == "question")
        .filter(|notification| {
            notification
                .focus
                .as_ref()
                .is_some_and(|focus| ids.contains(focus))
        })
        .map(|notification| notification.notification_id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{Choice, Question, QuestionAbout};

    fn plain() -> Question {
        Question {
            question_id: "q1".into(),
            choices: vec![Choice {
                label: "是".into(),
                action: None,
                ..Default::default()
            }],
            ..Default::default()
        }
    }
    fn approval() -> Question {
        Question {
            question_id: "q2".into(),
            about: Some(QuestionAbout {
                request_id: Some("r".into()),
                ..Default::default()
            }),
            choices: vec![
                Choice {
                    label: "允许一次".into(),
                    action: Some("allow_once".into()),
                    ..Default::default()
                },
                Choice {
                    label: "拒绝".into(),
                    action: Some("deny".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn labels_match_web() {
        assert_eq!(answer_label("拒绝"), "已拒绝");
        assert_eq!(answer_label("忽略"), "已忽略");
        assert_eq!(
            settled_label(&approval(), "自定义"),
            ("已拒绝 · 自定义".into(), "declined")
        );
        assert_eq!(
            approval_note(&approval()),
            Some("只允许这一次；自己写回答或直接发新消息都算拒绝。")
        );
        assert_eq!(
            bulk_ignore_labels(&[plain(), approval()]).ask,
            "全部忽略（2）"
        );
        assert_eq!(
            bulk_ignore_summary(2, 1, 1),
            "已忽略 2 个问题，1 个已失效，已关闭，1 个没成功，可以再试一次。"
        );
        assert!(question_inbox_dismissible(&plain()));
        assert!(!question_inbox_dismissible(&approval()));
        let notices = vec![
            Notification {
                notification_id: "n1".into(),
                kind: "question".into(),
                focus: Some("question:q1".into()),
                ..Default::default()
            },
            Notification {
                notification_id: "n2".into(),
                kind: "manager_response".into(),
                focus: Some("question:q1".into()),
                ..Default::default()
            },
        ];
        assert_eq!(question_notice_ids(&notices, &[plain()]), vec!["n1"]);
    }
}
