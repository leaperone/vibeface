pub(crate) fn feedback_message(
    kind: &str,
    scope_id: &str,
    id: &str,
    revision: Option<u64>,
    event_hash: &str,
    text: &str,
) -> Result<String, String> {
    if text.trim().is_empty()
        || event_hash.len() != 64
        || !event_hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("请确认成果版本并填写反馈。".into());
    }
    let reference = match kind {
        "task_result" => format!(
            "任务 {id} · 第 {} 版\n结果事件 {event_hash}",
            revision.unwrap_or(0)
        ),
        "work_result" => format!("工作 {id}\n结果事件 {event_hash}"),
        _ => return Err("不支持的成果引用。".into()),
    };
    Ok(format!(
        "这是对已有成果的反馈，请先讨论反馈，不继续或重新执行原任务。\n反馈会话 {scope_id}\n引用范围 {scope_id}\n{reference}\n\n我的反馈：\n{}",
        text.trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::feedback_message;

    #[test]
    fn feedback_message_quotes_result_and_rejects_empty_text() {
        let hash = "a".repeat(64);
        let message =
            feedback_message("task_result", "chat", "task", Some(2), &hash, "请讨论").unwrap();
        assert!(message.contains("反馈会话 chat"));
        assert!(message.contains("任务 task · 第 2 版"));
        assert!(feedback_message("task_result", "chat", "task", Some(2), &hash, " ").is_err());
    }
}
