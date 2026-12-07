//! Pure question-card labels and pending-list helpers shared by desktop views.

use crate::ui::{Member, Node, Notification, Question};

pub const IGNORED_ANSWER: &str = "忽略";
pub const BROWSER_TAKEOVER_HINT: &str = "请在运行设备的浏览器中完成操作，确认结果后再回来回答。";
pub const QUESTION_FOCUS_SYNC_PENDING: &str = "最近记录尚未同步完，原问题状态待确认。";
pub const QUESTION_FOCUS_GONE_IN_WORK: &str =
    "原问题已不在这个工作的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。";
pub const BULK_IGNORE_CONFIRM_AFTER_MS: i64 = 400;
pub const BULK_IGNORE_CONFIRM_AFTER_MS_ALIAS: i64 = BULK_IGNORE_CONFIRM_AFTER_MS;

pub fn attention_label(question: &Question) -> &'static str {
    match question
        .attention
        .as_ref()
        .map(|attention| attention.kind.as_str())
    {
        Some("approval") => "需要你同意",
        Some("browser_takeover") => "需要接管浏览器",
        _ => "需要你回答",
    }
}

pub fn node_name(id: &str, nodes: &[Node], members: &[Member]) -> String {
    if id.is_empty() {
        return "未知设备".into();
    }
    let node = nodes.iter().find(|item| item.device_id == id);
    if let Some(name) = node
        .map(|item| item.name.as_str())
        .filter(|name| !name.is_empty())
    {
        return name.to_owned();
    }
    if let Some(name) = members
        .iter()
        .find(|item| item.device_id == id)
        .map(|item| item.name.as_str())
        .filter(|name| !name.is_empty())
    {
        return name.to_owned();
    }
    if node.is_some_and(|item| item.local) {
        return "本机".into();
    }
    "另一台设备".into()
}

pub fn attention_line(question: &Question, nodes: &[Node], members: &[Member]) -> String {
    let label = attention_label(question);
    match question
        .attention
        .as_ref()
        .and_then(|attention| attention.device_id.as_deref())
        .filter(|device_id| !device_id.is_empty())
    {
        Some(device_id) => format!(
            "{label} · 处理设备 {}",
            node_name(device_id, nodes, members)
        ),
        None => label.into(),
    }
}

pub fn browser_takeover_hint(question: &Question) -> Option<&'static str> {
    question
        .attention
        .as_ref()
        .is_some_and(|attention| attention.kind == "browser_takeover")
        .then_some(BROWSER_TAKEOVER_HINT)
}

pub fn question_focus_id(focus: Option<&str>) -> Option<&str> {
    focus
        .and_then(|value| value.strip_prefix("question:"))
        .filter(|id| !id.is_empty())
}

pub fn question_focus_gone_in_scope(channel: bool) -> &'static str {
    if channel {
        "原问题已不在当前频道的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。"
    } else {
        "原问题已不在当前任务的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。"
    }
}

pub fn question_focus_notice_in_work(
    focus: Option<&str>,
    synced: bool,
    online: bool,
    present: bool,
) -> Option<&'static str> {
    question_focus_id(focus)?;
    if present {
        return None;
    }
    if !synced || !online {
        Some(QUESTION_FOCUS_SYNC_PENDING)
    } else {
        Some(QUESTION_FOCUS_GONE_IN_WORK)
    }
}

pub fn question_focus_notice_in_scope(
    focus: Option<&str>,
    channel: bool,
    synced: bool,
    online: bool,
    present: bool,
) -> Option<&'static str> {
    question_focus_id(focus)?;
    if present {
        return None;
    }
    if !synced || !online {
        Some(QUESTION_FOCUS_SYNC_PENDING)
    } else {
        Some(question_focus_gone_in_scope(channel))
    }
}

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
    use crate::ui::{Choice, Member, Node, Question, QuestionAbout, QuestionAttention};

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

    #[test]
    fn attention_takeover_and_focus_copy_match_web() {
        assert_eq!(attention_label(&plain()), "需要你回答");
        assert_eq!(browser_takeover_hint(&plain()), None);

        let question_kind = Question {
            attention: Some(QuestionAttention {
                kind: "question".into(),
                device_id: None,
            }),
            ..plain()
        };
        assert_eq!(attention_label(&question_kind), "需要你回答");
        assert_eq!(browser_takeover_hint(&question_kind), None);

        let approval_kind = Question {
            attention: Some(QuestionAttention {
                kind: "approval".into(),
                device_id: Some("node-mac".into()),
            }),
            ..approval()
        };
        assert_eq!(attention_label(&approval_kind), "需要你同意");
        assert_eq!(browser_takeover_hint(&approval_kind), None);

        let takeover = Question {
            attention: Some(QuestionAttention {
                kind: "browser_takeover".into(),
                device_id: Some("node-local".into()),
            }),
            ..plain()
        };
        assert_eq!(attention_label(&takeover), "需要接管浏览器");
        assert_eq!(
            browser_takeover_hint(&takeover),
            Some("请在运行设备的浏览器中完成操作，确认结果后再回来回答。")
        );

        let nodes = vec![
            Node {
                device_id: "node-mac".into(),
                name: "Mac Studio".into(),
                online: true,
                revoked: false,
                local: false,
            },
            Node {
                device_id: "node-local".into(),
                name: String::new(),
                online: true,
                revoked: false,
                local: true,
            },
        ];
        let members = vec![Member {
            device_id: "node-member".into(),
            name: "办公本".into(),
            kind: "node".into(),
            manage: false,
        }];
        assert_eq!(
            attention_line(&approval_kind, &nodes, &members),
            "需要你同意 · 处理设备 Mac Studio"
        );
        assert_eq!(
            attention_line(&takeover, &nodes, &members),
            "需要接管浏览器 · 处理设备 本机"
        );
        let member_named = Question {
            attention: Some(QuestionAttention {
                kind: "question".into(),
                device_id: Some("node-member".into()),
            }),
            ..plain()
        };
        assert_eq!(
            attention_line(&member_named, &nodes, &members),
            "需要你回答 · 处理设备 办公本"
        );
        let unknown_device = Question {
            attention: Some(QuestionAttention {
                kind: "approval".into(),
                device_id: Some("node-other".into()),
            }),
            ..approval()
        };
        assert_eq!(
            attention_line(&unknown_device, &nodes, &members),
            "需要你同意 · 处理设备 另一台设备"
        );
        assert_eq!(attention_line(&plain(), &nodes, &members), "需要你回答");

        assert_eq!(
            QUESTION_FOCUS_SYNC_PENDING,
            "最近记录尚未同步完，原问题状态待确认。"
        );
        assert_eq!(
            QUESTION_FOCUS_GONE_IN_WORK,
            "原问题已不在这个工作的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。"
        );
        assert_eq!(
            question_focus_gone_in_scope(true),
            "原问题已不在当前频道的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。"
        );
        assert_eq!(
            question_focus_gone_in_scope(false),
            "原问题已不在当前任务的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。"
        );
        assert_eq!(
            question_focus_notice_in_work(Some("question:q1"), false, true, false),
            Some(QUESTION_FOCUS_SYNC_PENDING)
        );
        assert_eq!(
            question_focus_notice_in_work(Some("question:q1"), true, false, false),
            Some(QUESTION_FOCUS_SYNC_PENDING)
        );
        assert_eq!(
            question_focus_notice_in_work(Some("question:q1"), true, true, false),
            Some(QUESTION_FOCUS_GONE_IN_WORK)
        );
        assert_eq!(
            question_focus_notice_in_work(Some("question:q1"), true, true, true),
            None
        );
        assert_eq!(
            question_focus_notice_in_work(Some("msg-1"), true, true, false),
            None
        );
        assert_eq!(
            question_focus_notice_in_scope(Some("question:q1"), true, false, true, false),
            Some(QUESTION_FOCUS_SYNC_PENDING)
        );
        assert_eq!(
            question_focus_notice_in_scope(Some("question:q1"), true, true, false, false),
            Some(QUESTION_FOCUS_SYNC_PENDING)
        );
        assert_eq!(
            question_focus_notice_in_scope(Some("question:q1"), true, true, true, false),
            Some(question_focus_gone_in_scope(true))
        );
        assert_eq!(
            question_focus_notice_in_scope(Some("question:q1"), false, true, true, false),
            Some(question_focus_gone_in_scope(false))
        );
        assert_eq!(
            question_focus_notice_in_scope(Some("question:q1"), false, true, true, true),
            None
        );
    }
}
