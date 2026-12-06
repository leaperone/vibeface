use crate::app::Desktop;
use gpui_kit::{
    component::{Disableable, button::Button, input::Textarea},
    *,
};
use vibeface_protocol::workspace::Attachment;

#[derive(Clone, Debug)]
pub(crate) struct FeedbackDraft {
    pub source: FeedbackSource,
    pub conversation_id: String,
    pub bot_id: String,
    pub bot_name: String,
    pub generation: u64,
    pub operation_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct FeedbackSaved {
    pub conversation_id: String,
    pub bot_name: String,
    pub message_id: Option<String>,
    pub task_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedbackSource {
    TaskResult {
        scope_id: String,
        task_id: String,
        revision: u64,
        event_hash: String,
    },
    WorkResult {
        scope_id: String,
        work_id: String,
        event_hash: String,
    },
    Attachment {
        scope_id: String,
        attachment: Attachment,
    },
}

pub(crate) fn valid_feedback_source(source: &FeedbackSource) -> bool {
    let valid_hash = |hash: &str| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    };
    match source {
        FeedbackSource::TaskResult {
            revision,
            event_hash,
            ..
        } => *revision > 0 && *revision <= 9_007_199_254_740_991 && valid_hash(event_hash),
        FeedbackSource::WorkResult { event_hash, .. } => valid_hash(event_hash),
        FeedbackSource::Attachment { attachment, .. } => valid_hash(&attachment.hash),
    }
}

#[allow(dead_code)]
pub(crate) fn feedback_label(source: &FeedbackSource) -> String {
    match source {
        FeedbackSource::TaskResult { revision, .. } => format!("第 {revision} 版任务结果"),
        FeedbackSource::WorkResult { .. } => "这个工作结果".into(),
        FeedbackSource::Attachment { attachment, .. } => format!("附件 {}", attachment.name),
    }
}

pub(crate) fn feedback_reference(source: &FeedbackSource) -> String {
    match source {
        FeedbackSource::TaskResult {
            task_id,
            revision,
            event_hash,
            ..
        } => format!("任务 {task_id} · 第 {revision} 版\n结果事件 {event_hash}"),
        FeedbackSource::WorkResult {
            work_id,
            event_hash,
            ..
        } => format!("工作 {work_id}\n结果事件 {event_hash}"),
        FeedbackSource::Attachment { attachment, .. } => format!(
            "附件 {} · {} 字节\n文件指纹 {}",
            attachment.name, attachment.size, attachment.hash
        ),
    }
}

pub(crate) fn feedback_message_for_source(
    source: &FeedbackSource,
    conversation_id: &str,
    text: &str,
) -> Result<String, String> {
    if !valid_feedback_source(source) || text.trim().is_empty() {
        return Err("请确认成果版本并填写反馈。".into());
    }
    Ok(format!(
        "这是对已有成果的反馈，请先讨论反馈，不继续或重新执行原任务。\n反馈会话 {conversation_id}\n引用范围 {}\n{}\n\n我的反馈：\n{}",
        source_scope_id(source),
        feedback_reference(source),
        text.trim()
    ))
}

fn source_scope_id(source: &FeedbackSource) -> &str {
    match source {
        FeedbackSource::TaskResult { scope_id, .. }
        | FeedbackSource::WorkResult { scope_id, .. }
        | FeedbackSource::Attachment { scope_id, .. } => scope_id,
    }
}

impl Desktop {
    pub(crate) fn feedback_panel(
        &self,
        source: FeedbackSource,
        conversation_id: String,
        bot_id: String,
        bot_name: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !valid_feedback_source(&source) {
            return div().into_any_element();
        }
        let active = self.feedback_draft.as_ref().is_some_and(|draft| {
            draft.source == source && draft.conversation_id == conversation_id
        });
        if !active {
            let saved = self
                .feedback_saved
                .as_ref()
                .filter(|saved| saved.conversation_id == conversation_id);
            let saved_conversation = saved.map(|saved| saved.conversation_id.clone());
            let saved_bot = saved.map(|saved| saved.bot_name.clone());
            let saved_message = saved.and_then(|saved| saved.message_id.clone());
            let mut panel = div().flex().flex_col().gap_1().child(
                Button::new(SharedString::from(format!(
                    "feedback-open-{}",
                    source_scope_id(&source)
                )))
                .label("针对这个结果补充")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.feedback_draft = Some(FeedbackDraft {
                        source: source.clone(),
                        conversation_id: conversation_id.clone(),
                        bot_id: bot_id.clone(),
                        bot_name: bot_name.clone(),
                        generation: this.snapshot.generation,
                        operation_id: None,
                    });
                    this.feedback_saved = None;
                    this.feedback_editor
                        .update(cx, |state, cx| state.set_value("", window, cx));
                    cx.notify();
                })),
            );
            if let (Some(conversation), Some(bot)) = (saved_conversation, saved_bot) {
                panel = panel
                    .child(
                        div()
                            .text_sm()
                            .text_color(self.palette().muted)
                            .child(match saved_message {
                                Some(message) => format!("反馈已保存到 {bot} 的主聊天，消息 {message} 的送达状态请查看原消息。"),
                                None => format!("反馈已保存到 {bot} 的主聊天，送达状态请查看原消息。"),
                            }),
                    )
                    .child(
                        Button::new("feedback-open-chat")
                            .label("查看反馈消息")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.navigate(crate::ui::Route::Chat(conversation.clone()), cx);
                            })),
                    )
                    .children(saved.and_then(|saved| saved.task_id.as_ref()).map(|task_id| {
                        self.nav("feedback-return-task", "返回原任务", crate::ui::Route::Task(task_id.clone()), cx)
                    }));
            }
            return panel.into_any_element();
        }
        let draft = self.feedback_draft.as_ref().expect("active feedback draft");
        let reference = feedback_reference(&draft.source);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(format!(
                "针对{}反馈给 {}",
                feedback_label(&draft.source),
                draft.bot_name
            ))
            .child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("发到这个 Bot 的主聊天，原任务保持现状；是否继续工作由后续对话确认。"),
            )
            .child(div().text_sm().child(reference))
            .children(self.feedback_error.as_ref().map(|error| {
                div()
                    .text_sm()
                    .text_color(self.palette().danger)
                    .child(error.clone())
            }))
            .children(draft.operation_id.as_ref().map(|operation_id| {
                let operation_id = operation_id.clone();
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("服务器结果未知，先查询原回执。草稿已保留。")
                    .child(
                        Button::new("feedback-query")
                            .label("查询原回执")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send(
                                    crate::views::backend::Command::QueryInput(
                                        operation_id.clone(),
                                    ),
                                    cx,
                                );
                            })),
                    )
            }))
            .children((draft.generation != self.snapshot.generation).then(|| {
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("连接已切换，草稿仍在。取消后从原成果重新开始。")
            }))
            .child(
                if draft.operation_id.is_some() || draft.generation != self.snapshot.generation {
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(self.feedback_editor.read(cx).value().to_string())
                        .into_any_element()
                } else {
                    Textarea::new(&self.feedback_editor)
                        .h(px(90.))
                        .aria_label("成果反馈")
                        .into_any_element()
                },
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("feedback-send")
                            .label(if self.feedback_busy {
                                "正在保存反馈…"
                            } else {
                                "发送反馈到主聊天"
                            })
                            .disabled(
                                self.feedback_busy
                                    || draft.operation_id.is_some()
                                    || draft.generation != self.snapshot.generation
                                    || self.feedback_editor.read(cx).value().trim().is_empty(),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                let Some(draft) = this.feedback_draft.clone() else {
                                    return;
                                };
                                let text = this.feedback_editor.read(cx).value().to_string();
                                this.feedback_busy = true;
                                this.send(
                                    crate::views::backend::Command::Feedback {
                                        conversation_id: draft.conversation_id,
                                        bot_id: draft.bot_id,
                                        source: draft.source,
                                        text,
                                    },
                                    cx,
                                );
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("feedback-cancel")
                            .label("取消反馈")
                            .disabled(self.feedback_busy || draft.operation_id.is_some())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.feedback_draft = None;
                                this.feedback_saved = None;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[allow(dead_code)]
pub(crate) fn feedback_message(
    kind: &str,
    scope_id: &str,
    id: &str,
    revision: Option<u64>,
    event_hash: &str,
    text: &str,
) -> Result<String, String> {
    let source = match kind {
        "task_result" => FeedbackSource::TaskResult {
            scope_id: scope_id.into(),
            task_id: id.into(),
            revision: revision.unwrap_or_default(),
            event_hash: event_hash.into(),
        },
        "work_result" => FeedbackSource::WorkResult {
            scope_id: scope_id.into(),
            work_id: id.into(),
            event_hash: event_hash.into(),
        },
        _ => return Err("不支持的成果引用。".into()),
    };
    feedback_message_for_source(&source, scope_id, text)
}

#[cfg(test)]
mod tests {
    use super::{
        FeedbackSource, feedback_label, feedback_message, feedback_reference, valid_feedback_source,
    };
    use vibeface_protocol::workspace::Attachment;
    #[test]
    fn feedback_message_quotes_result_and_rejects_empty_text() {
        let hash = "a".repeat(64);
        let message =
            feedback_message("task_result", "chat", "task", Some(2), &hash, "请讨论").unwrap();
        assert!(message.contains("反馈会话 chat"));
        assert!(message.contains("任务 task · 第 2 版"));
        assert!(feedback_message("task_result", "chat", "task", Some(2), &hash, " ").is_err());
    }
    #[test]
    fn attachment_source_includes_name_size_and_fingerprint() {
        let source = FeedbackSource::Attachment {
            scope_id: "scope".into(),
            attachment: Attachment {
                hash: "b".repeat(64),
                size: 42,
                name: "结果.txt".into(),
            },
        };
        assert!(valid_feedback_source(&source));
        assert_eq!(feedback_label(&source), "附件 结果.txt");
        assert!(feedback_reference(&source).contains("42 字节"));
    }
    #[test]
    fn task_revision_must_fit_web_safe_integer() {
        let source = FeedbackSource::TaskResult {
            scope_id: "scope".into(),
            task_id: "task".into(),
            revision: 9_007_199_254_740_992,
            event_hash: "a".repeat(64),
        };
        assert!(!valid_feedback_source(&source));
    }
}
