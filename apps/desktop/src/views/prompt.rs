//! Prompt-derived composer intent and Bot-chat starter copy.

use vibeface_protocol::workspace::InputIntent;

pub const COOPERATION_EXAMPLES: [(&str, &str); 2] = [
    (
        "需要选择时再问我",
        "能继续的先做，需要我选择、补充信息或确认结果时告诉我。",
    ),
    ("先给结论和下一步", "先给结论，再说下一步，需要时附上出处。"),
];

pub fn prompt_intent(text: &str) -> InputIntent {
    let trimmed = text.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    let chinese = lower.strip_prefix("新任务").is_some_and(|rest| {
        rest.is_empty()
            || rest
                .chars()
                .next()
                .is_some_and(|ch| ch.is_whitespace() || matches!(ch, '：' | ':' | '，' | ','))
    });
    let english = lower.strip_prefix("new").is_some_and(|rest| {
        let suffix = rest.trim_start();
        suffix.strip_prefix("task").is_some_and(|tail| {
            tail.is_empty()
                || tail
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_whitespace() || matches!(ch, '：' | ':' | '，' | ','))
        })
    });
    if chinese || english {
        InputIntent::NewTask
    } else {
        InputIntent::Continue
    }
}

pub fn input_intent_label(intent: InputIntent, running: bool) -> &'static str {
    match (intent, running) {
        (InputIntent::Continue, false) => "发送",
        (InputIntent::Continue, true) => "补充当前工作",
        (InputIntent::Defer, _) => "稍后处理",
        (InputIntent::NewTask, _) => "另开一件",
    }
}

pub fn starter_examples(project: bool, attachments: bool, can_run: bool) -> Vec<&'static str> {
    let mut values = Vec::new();
    if attachments {
        values.push("把附件整理成一份可复制的通知，缺少的信息标待补，先别发送");
    }
    if project && can_run {
        values.extend([
            "只读排查这个项目的登录流程，给出问题和依据，先别改代码",
            "整理这个项目最近的改动，写成可复制的发布说明",
        ]);
    } else {
        values.extend([
            "把我提供的活动说明写成给家长的通知，缺少的信息标待补，先别发送",
            "把我提供的会议记录整理成决定和待办",
        ]);
    }
    values
}

pub fn bot_can_send(nodes: &[crate::ui::Node]) -> bool {
    nodes.iter().any(|node| !node.revoked && node.online)
}

pub fn can_choose_starter(text: &str, attachments: bool) -> bool {
    text.trim().is_empty() && !attachments
}

pub fn activity_label(marked: usize, running: usize) -> String {
    if marked > 0 {
        format!("动态，{marked} 项要处理")
    } else if running > 0 {
        format!("动态，{running} 项进行中")
    } else {
        "动态".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_prefix_matches_web() {
        assert_eq!(prompt_intent(" 新任务：整理"), InputIntent::NewTask);
        assert_eq!(prompt_intent("new task, write it"), InputIntent::NewTask);
        assert_eq!(prompt_intent("new   task:整理"), InputIntent::NewTask);
        assert_eq!(prompt_intent("新任务名词"), InputIntent::Continue);
        assert_eq!(prompt_intent("继续整理"), InputIntent::Continue);
    }

    #[test]
    fn labels_and_starters_match_web() {
        assert_eq!(input_intent_label(InputIntent::Continue, false), "发送");
        assert_eq!(
            input_intent_label(InputIntent::Continue, true),
            "补充当前工作"
        );
        assert_eq!(
            starter_examples(true, false, true)[0],
            "只读排查这个项目的登录流程，给出问题和依据，先别改代码"
        );
        assert_eq!(
            starter_examples(false, true, true)[0],
            "把附件整理成一份可复制的通知，缺少的信息标待补，先别发送"
        );
        assert!(!can_choose_starter("已有文字", false));
        assert!(!can_choose_starter("", true));
        assert_eq!(activity_label(2, 4), "动态，2 项要处理");
        assert_eq!(activity_label(0, 3), "动态，3 项进行中");
        assert_eq!(activity_label(0, 0), "动态");
    }
}
