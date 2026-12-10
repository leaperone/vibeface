use crate::{
    app::Desktop,
    ui::{Message, Question, Route},
    views::{backend::Command, forms::Editor, presence, prompt},
};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::{
    base::TestTextExt as _,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        input::Textarea,
    },
    *,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::collections::HashSet;
use vibeface_protocol::workspace::{InputControl, InputTarget, WorkspaceCommand};

impl Desktop {
    fn companion_recap(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Some(InputTarget::Routine { trigger, .. }) = self.selected_target.as_ref() else {
            return None;
        };
        let job = self
            .snapshot
            .conversation
            .scheduler
            .effective_scope_jobs()
            .into_iter()
            .rev()
            .find(|job| job.trigger == *trigger)?;
        let state = if !self.snapshot.online
            || self
                .snapshot
                .conversation
                .scheduler
                .remote
                .as_ref()
                .is_some_and(|remote| !remote.reachable)
            || matches!(job.state.as_str(), "unknown" | "unverified" | "reconciling")
        {
            "状态待确认"
        } else if job.state == "completed" {
            "本轮已结束"
        } else if matches!(job.state.as_str(), "failed" | "rejected") {
            "本轮未完成"
        } else if matches!(job.state.as_str(), "cancelled" | "interrupted") {
            "本轮已停止"
        } else {
            "尚未结束"
        };
        let conversation_id = self.conversation_id().unwrap_or_default();
        let note = self.snapshot.notifications.iter().find(|note| {
            note.conversation_id == conversation_id
                && note.target.as_ref() == self.selected_target.as_ref()
        });
        let key = note.and_then(|note| {
            serde_json::to_string(&(
                note.notification_id.clone(),
                conversation_id.clone(),
                self.selected_target.clone(),
            ))
            .ok()
        });
        let record = key.as_ref().and_then(|key| {
            (self.snapshot.notification_record_key.as_ref() == Some(key))
                .then(|| self.snapshot.notification_record.as_ref())
                .flatten()
        });
        let mut body = div()
            .id("companion-recap")
            .flex()
            .flex_col()
            .gap_1()
            .px_6()
            .py_3()
            .child("原例行记录")
            .child(format!("{state} · 原例行执行记录"));
        if let Some(record) =
            record.filter(|record| record.get("kind").and_then(Value::as_str) == Some("message"))
        {
            let message: Message =
                match serde_json::from_value(record.get("message").cloned().unwrap_or_default()) {
                    Ok(message) => message,
                    Err(_) => {
                        return Some(body.child("这个提醒的原记录已不可用。").into_any_element());
                    }
                };
            body = body
                .child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child("本轮结果"),
                )
                .child(self.record_text(&format!("routine:{}", message.message_id), &message.text));
        } else if let Some(record) =
            record.filter(|record| record.get("kind").and_then(Value::as_str) == Some("question"))
        {
            let question: Question =
                match serde_json::from_value(record.get("question").cloned().unwrap_or_default()) {
                    Ok(question) => question,
                    Err(_) => {
                        return Some(body.child("这个提醒的原记录已不可用。").into_any_element());
                    }
                };
            body = body.child(self.question_card(&question, cx));
        } else {
            let text = if self.snapshot.notification_record_loading {
                "正在读取原例行记录…"
            } else if self.snapshot.notification_record_error.is_some() {
                self.snapshot
                    .notification_record_error
                    .as_deref()
                    .unwrap_or("原例行记录读取失败")
            } else if note.is_none() {
                "这个例行记录没有原提醒标识，请从原通知重新打开。"
            } else if !self.snapshot.online {
                "原例行记录需要连接后读取；当前无法确认它的状态。"
            } else {
                "尚未读取到本轮的结果正文或问题；执行记录不代表结果已验收。"
            };
            body = body.child(text.to_owned());
            if let Some(note) = note.filter(|note| note.target.is_some()) {
                let target = note.target.clone().expect("filtered target");
                body = body.child(
                    self.button(
                        "companion-recap-reread",
                        "重新读取原记录",
                        Command::ReadNotificationRecord {
                            notification_id: note.notification_id.clone(),
                            conversation_id: conversation_id.clone(),
                            target,
                        },
                        cx,
                    )
                    .disabled(!self.snapshot.online || self.snapshot.notification_record_loading),
                );
            }
        }
        Some(body.into_any_element())
    }

    fn chat_target_label(&self) -> String {
        match self.selected_target.as_ref() {
            Some(InputTarget::Routine { trigger, .. }) => format!("例行任务 · {trigger}"),
            _ => self
                .selected_bot()
                .map(|bot| bot.name.clone())
                .unwrap_or_else(|| "Bot".into()),
        }
    }

    fn activity_counts(&self) -> (usize, usize) {
        let task_attention = self
            .snapshot
            .tasks
            .iter()
            .filter(|task| {
                task.owner_bot
                    == self
                        .selected_bot()
                        .map(|bot| bot.bot_id.as_str())
                        .unwrap_or_default()
                    && matches!(
                        task.state.as_str(),
                        "waiting_user"
                            | "needs_reconciliation"
                            | "failed"
                            | "rejected"
                            | "dispatch_rejected"
                    )
            })
            .count();
        let marked = self
            .snapshot
            .pending
            .iter()
            .filter(|pending| pending.state.contains("未知") || pending.state.contains("核对"))
            .count()
            + self
                .snapshot
                .questions
                .iter()
                .filter(|question| {
                    question.conversation_id == self.selected.as_deref().unwrap_or_default()
                        && crate::views::questions::question_open(question)
                })
                .count()
            + task_attention;
        let marked = marked + self.snapshot.conversation.checks.len();
        let running = self
            .snapshot
            .conversation
            .scheduler
            .effective_jobs()
            .into_iter()
            .filter(|job| matches!(job.state.as_str(), "running" | "starting" | "replying"))
            .count();
        (marked, running)
    }

    fn activity_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let (marked, running) = self.activity_counts();
        let label = prompt::activity_label(marked, running);
        let panel = div()
            .id("chat-activity-panel")
            .w(px(360.))
            .h_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(self.palette().border)
            .bg(self.palette().sidebar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(self.palette().border)
                    .child(div().text_lg().child(label))
                    .child(
                        Button::new("close-activity")
                            .label("关闭")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.activity_open = false;
                                cx.notify();
                            })),
                    ),
            );
        let mut content = div().flex().flex_col().gap_4().p_4();
        if self.snapshot.online && !self.snapshot.synced {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("同步中"),
            );
        }
        let conversation = &self.snapshot.conversation;
        if let Some(identity) = &conversation.conversation {
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().child("负责设备"))
                    .child(div().text_sm().text_color(self.palette().muted).child(
                        match identity.owner.as_deref().and_then(|owner| {
                            self.snapshot
                                .nodes
                                .iter()
                                .find(|node| node.device_id == owner)
                        }) {
                            Some(node) if node.local => "由本机负责".into(),
                            Some(node) if node.online => format!("{} · 负责设备可达", node.name),
                            Some(node) => format!("{} · 负责设备不可达，状态未知", node.name),
                            None => "负责设备未知".into(),
                        },
                    )),
            );
            let owner_offline = identity
                .owner
                .as_ref()
                .and_then(|owner| {
                    self.snapshot
                        .nodes
                        .iter()
                        .find(|node| &node.device_id == owner)
                })
                .is_some_and(|node| !node.online);
            if owner_offline
                && identity.owner.as_deref()
                    != self
                        .snapshot
                        .nodes
                        .iter()
                        .find(|node| node.local)
                        .map(|node| node.device_id.as_str())
                && self
                    .snapshot
                    .nodes
                    .iter()
                    .any(|node| node.local && node.online && !node.revoked)
                && let Some(conversation_id) = self.conversation_id()
            {
                content = content.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_sm().child("负责设备离线，对话在等它"))
                        .child(self.button(
                            "take-over-owner",
                            "换到本机",
                            Command::SetOwner { conversation_id },
                            cx,
                        )),
                );
            }
        } else {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("负责设备未知"),
            );
        }
        if let Some(remote) = &conversation.scheduler.remote {
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().child("远端调度器"))
                    .child(div().text_sm().text_color(self.palette().muted).child(
                        if remote.reachable {
                            "远端可达"
                        } else {
                            "远端不可达，状态未知"
                        },
                    )),
            );
        }
        if marked > 0 {
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().child("要处理"))
                    .child(self.deferred_input_status(cx)),
            );
        }
        let sending_target = self.selected_bot().and_then(|bot| {
            serde_json::to_value(InputTarget::BotMain {
                bot_id: bot.bot_id.clone(),
            })
            .ok()
        });
        let sending = self
            .snapshot
            .pending_inputs
            .iter()
            .filter(|pending| {
                pending.conversation_id == self.selected.as_deref().unwrap_or_default()
                    && sending_target.as_ref() == Some(&pending.target)
                    && pending.rejected.is_none()
                    && pending.delivery != vibeface_client::InputDelivery::Unknown
                    && pending.receipt.as_ref().is_none_or(|receipt| {
                        receipt.stage != vibeface_client::InputReceiptStage::Unknown
                    })
            })
            .collect::<Vec<_>>();
        if !sending.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child("发送中"));
            for pending in sending {
                let text = pending.text.as_str();
                rows = rows.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_sm()
                        .child(text.to_owned())
                        .child(
                            div()
                                .text_xs()
                                .text_color(self.palette().muted)
                                .child(vibeface_client::pending_input_label(pending)),
                        ),
                );
            }
            content = content.child(rows);
        }
        let tasks = self.snapshot.conversation.works.iter().collect::<Vec<_>>();
        if !tasks.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child("任务"));
            for work in tasks {
                let route = Route::Work {
                    conversation_id: self.conversation_id().unwrap_or_default(),
                    work_id: work.work_id.clone(),
                };
                rows = rows.child(
                    Button::new(SharedString::from(format!(
                        "activity-work-{}",
                        work.work_id
                    )))
                    .label(format!(
                        "{} · {} · {}{}",
                        if work.title.is_empty() {
                            "任务"
                        } else {
                            &work.title
                        },
                        work.state,
                        work.target_node,
                        work.dispatched_at_ms
                            .map(|at| format!(" · {at}"))
                            .unwrap_or_default()
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(route.clone(), cx))),
                );
            }
            content = content.child(rows);
        }
        let task_conversations = self
            .snapshot
            .tasks
            .iter()
            .filter(|task| {
                task.owner_bot
                    == self
                        .selected_bot()
                        .map(|bot| bot.bot_id.as_str())
                        .unwrap_or_default()
            })
            .collect::<Vec<_>>();
        if !task_conversations.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child("任务对话"));
            for task in task_conversations {
                rows = rows.child(
                    Button::new(SharedString::from(format!(
                        "activity-task-{}",
                        task.task_id
                    )))
                    .label(format!(
                        "{}{} · {}",
                        task.title,
                        task.waiting_reason
                            .as_deref()
                            .map(|reason| format!(" · {reason}"))
                            .unwrap_or_default(),
                        task.state
                    ))
                    .on_click(cx.listener({
                        let id = task.task_id.clone();
                        move |this, _, _, cx| this.navigate(Route::Task(id.clone()), cx)
                    })),
                );
            }
            content = content.child(rows);
        }
        if !self.detail.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().child("最近改动"));
            for (name, value) in &self.detail {
                rows = rows.child(self.row(name.clone(), value.clone()));
            }
            content = content.child(rows);
        }
        if !conversation.changes.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().child("最近改动"));
            for change in &conversation.changes {
                let label = match &change.change {
                    crate::views::history::BotChange::Profile { .. } => "Bot 配置变更",
                    crate::views::history::BotChange::Skill { .. } => "技能变更",
                    crate::views::history::BotChange::Schedule { .. } => "计划变更",
                    crate::views::history::BotChange::Memory { .. } => "记忆变更",
                };
                rows = rows.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(format!("{label} · {}", change.created_at_ms)),
                );
            }
            content = content.child(rows);
        }
        if running > 0 {
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().child("运行信息"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(self.palette().muted)
                            .child(format!("{running} 项进行中")),
                    ),
            );
        }
        let jobs = conversation.scheduler.effective_jobs();
        if !jobs.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child("后台工作"));
            rows = rows.child(
                Button::new("toggle-background-details")
                    .label(if self.activity_unfolded.contains("__jobs__") {
                        "收起"
                    } else {
                        "展开"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.activity_unfolded.remove("__jobs__") {
                            this.activity_unfolded.insert("__jobs__".into());
                        }
                        cx.notify();
                    })),
            );
            for job in jobs {
                let runtime = job
                    .runtime
                    .as_ref()
                    .map(|runtime| {
                        format!(
                            " · {} · {}{}{}{}{}",
                            runtime.provider,
                            runtime.stage,
                            runtime
                                .model
                                .as_deref()
                                .map(|model| format!(" · {model}"))
                                .unwrap_or_default(),
                            runtime
                                .reasoning_effort
                                .as_deref()
                                .map(|effort| format!(" · {effort}"))
                                .unwrap_or_default(),
                            runtime
                                .switched_from
                                .as_deref()
                                .map(|provider| format!(" · 切换自 {provider}"))
                                .unwrap_or_default(),
                            runtime
                                .switch_reason
                                .as_deref()
                                .map(|reason| format!(" · {reason}"))
                                .unwrap_or_default()
                        )
                    })
                    .unwrap_or_default();
                let hold = job
                    .hold_reason
                    .as_deref()
                    .map(|reason| format!(" · {reason}"))
                    .unwrap_or_default();
                let failure = job
                    .failure
                    .as_ref()
                    .map(|failure| format!(" · {}", failure.detail))
                    .unwrap_or_default();
                let outcome = job
                    .reply_message_id
                    .as_deref()
                    .map(|id| format!(" · 回复 {id}"))
                    .unwrap_or_default();
                let lane = job
                    .lane
                    .as_deref()
                    .map(|value| format!(" · {value}"))
                    .unwrap_or_default();
                let uncertain = if job.uncertain {
                    " · 状态未知"
                } else {
                    ""
                };
                let receipt = job
                    .receipt
                    .as_ref()
                    .map(|value| format!(" · 回执 {value}"))
                    .unwrap_or_default();
                let context = job
                    .context
                    .as_ref()
                    .map(|value| format!(" · 上下文 {value}"))
                    .unwrap_or_default();
                let capabilities = job
                    .capabilities
                    .as_ref()
                    .map(|value| format!(" · 能力 {value}"))
                    .unwrap_or_default();
                if self.activity_unfolded.contains("__jobs__") {
                    rows = rows.child(div().text_sm().text_color(self.palette().muted).child(
                        format!(
                            "{} · {}{}{}{}{}{}{}{}{}{}",
                            job.trigger,
                            job.state,
                            runtime,
                            hold,
                            failure,
                            outcome,
                            lane,
                            uncertain,
                            receipt,
                            context,
                            capabilities
                        ),
                    ));
                }
            }
            content = content.child(rows);
        } else if conversation.scheduler.remote.is_some() || !conversation.scheduler.jobs.is_empty()
        {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("后台工作状态暂未提供。"),
            );
        }
        let (runs, loose) = crate::views::activity::request_runs(
            &conversation.messages,
            &conversation.works,
            &conversation.sent,
            &conversation.questions,
            &conversation
                .scheduler
                .effective_jobs()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>(),
        );
        if !runs.is_empty()
            || !loose.works.is_empty()
            || !loose.sent.is_empty()
            || !loose.questions.is_empty()
        {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child("请求记录"));
            for run in runs {
                let detail = format!(
                    "{} · {} 个任务 · {} 条协作消息 · {} 个问题{}",
                    run.text,
                    run.works.len(),
                    run.sent.len(),
                    run.questions.len(),
                    if run.active { " · 进行中" } else { "" }
                );
                let mut row = div().flex().flex_col().gap_1().child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .text_color(self.palette().muted)
                                .child(detail),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "toggle-request-{}",
                                run.message_id
                            )))
                            .label(if self.activity_unfolded.contains(&run.message_id) {
                                "收起"
                            } else {
                                "展开"
                            })
                            .on_click({
                                let run_id = run.message_id.clone();
                                cx.listener(move |this, _, _, cx| {
                                    if !this.activity_unfolded.remove(&run_id) {
                                        this.activity_unfolded.insert(run_id.clone());
                                    }
                                    cx.notify();
                                })
                            }),
                        ),
                );
                if self.activity_unfolded.contains(&run.message_id) {
                    for work in &run.works {
                        row = row.child(
                            div()
                                .text_xs()
                                .text_color(self.palette().muted)
                                .child(format!("任务 · {} · {}", work.title, work.state)),
                        );
                    }
                    for sent in &run.sent {
                        row = row.child(
                            div()
                                .text_xs()
                                .text_color(self.palette().muted)
                                .child(format!("发给 {} · {}", sent.to, sent.text)),
                        );
                    }
                    for question in &run.questions {
                        row = row.child(
                            div()
                                .text_xs()
                                .text_color(self.palette().muted)
                                .child(format!("问题 · {}", question.text)),
                        );
                    }
                }
                rows = rows.child(row);
            }
            if !loose.works.is_empty() {
                rows = rows.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(format!("未归属任务 · {}", loose.works.len())),
                );
            }
            content = content.child(rows);
        }
        if !conversation.scheduler.unanswered.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().child("未等到回复"));
            let ids = conversation.scheduler.unanswered.clone();
            for id in &ids {
                let text = conversation
                    .messages
                    .iter()
                    .find(|message| &message.message_id == id)
                    .map(|message| message.text.as_str())
                    .unwrap_or(id.as_str());
                rows = rows.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(format!("消息未等到回复 · {text}")),
                );
            }
            let conversation_id = self.conversation_id().unwrap_or_default();
            let actions = div()
                .flex()
                .gap_2()
                .child(self.button(
                    "dismiss-unanswered",
                    "不回复",
                    Command::Unanswered {
                        conversation_id: conversation_id.clone(),
                        message_ids: ids.clone(),
                        action: vibeface_client::UnansweredAction::Dismiss,
                    },
                    cx,
                ))
                .child(self.button(
                    "reply-unanswered",
                    "现在回复",
                    Command::Unanswered {
                        conversation_id,
                        message_ids: ids,
                        action: vibeface_client::UnansweredAction::Reply,
                    },
                    cx,
                ));
            rows = rows.child(actions);
            content = content.child(rows);
        }
        if !conversation.deliveries.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().child("交付"));
            for delivery in &conversation.deliveries {
                let text = match delivery {
                    crate::ui::DeliveryControl::StopWaiting {
                        work_id,
                        target_node,
                    } => format!("停止等待 · {work_id} · {target_node}"),
                    crate::ui::DeliveryControl::StopTimedOut {
                        work_id,
                        target_node,
                    } => format!("停止超时 · {work_id} · {target_node}"),
                    crate::ui::DeliveryControl::DispatchWaiting {
                        work_id,
                        target_node,
                        cwd,
                        trigger,
                        title,
                        reason,
                        ..
                    } => format!(
                        "等待交付 · {work_id} · {target_node} · {cwd} · {}{}{}",
                        title.as_deref().unwrap_or("任务"),
                        trigger
                            .as_deref()
                            .map(|value| format!(" · {value}"))
                            .unwrap_or_default(),
                        reason
                            .as_deref()
                            .map(|value| format!(" · {value}"))
                            .unwrap_or_default()
                    ),
                    crate::ui::DeliveryControl::DispatchRejected {
                        work_id,
                        target_node,
                        cwd,
                        trigger,
                        title,
                        reason,
                        ..
                    } => format!(
                        "交付被拒绝 · {work_id} · {target_node} · {cwd} · {}{}{}",
                        title.as_deref().unwrap_or("任务"),
                        trigger
                            .as_deref()
                            .map(|value| format!(" · {value}"))
                            .unwrap_or_default(),
                        reason
                            .as_deref()
                            .map(|value| format!(" · {value}"))
                            .unwrap_or_default()
                    ),
                    crate::ui::DeliveryControl::DispatchUnverified {
                        work_id,
                        target_node,
                        cwd,
                        trigger,
                        title,
                        reason,
                        ..
                    } => format!(
                        "交付待确认 · {work_id} · {target_node} · {cwd} · {}{}{}",
                        title.as_deref().unwrap_or("任务"),
                        trigger
                            .as_deref()
                            .map(|value| format!(" · {value}"))
                            .unwrap_or_default(),
                        reason
                            .as_deref()
                            .map(|value| format!(" · {value}"))
                            .unwrap_or_default()
                    ),
                };
                rows = rows.child(div().text_sm().text_color(self.palette().muted).child(text));
            }
            content = content.child(rows);
        }
        let scope_jobs = conversation.scheduler.effective_scope_jobs();
        if !scope_jobs.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().child("任务/例行状态"));
            for job in scope_jobs {
                rows = rows.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(format!(
                            "{} · {} · {}",
                            job.trigger,
                            job.state,
                            match &job.scope {
                                crate::ui::Scope::Routine { .. } => "例行任务",
                                crate::ui::Scope::Task { .. } => "任务",
                                crate::ui::Scope::WorkspaceTask { .. } => "任务对话",
                                crate::ui::Scope::Main => "主对话",
                            }
                        )),
                );
            }
            content = content.child(rows);
        }
        if let Some(conflicts) = conversation
            .scheduler
            .remote
            .as_ref()
            .and_then(|remote| remote.memory_conflicts.as_ref())
            && !conflicts.is_empty()
        {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().child("负责设备的记忆冲突"));
            for conflict in conflicts {
                rows = rows.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(format!(
                            "{} · {} · {} · {}",
                            conflict.memory_id,
                            conflict.expected_revision,
                            conflict.actual_revision,
                            conflict.reason
                        )),
                );
            }
            content = content.child(rows);
        }
        if let Some(owner) = &conversation.conversation
            && owner.owner_epoch > 0
        {
            content = content.child(
                div()
                    .text_xs()
                    .text_color(self.palette().muted)
                    .child(format!("负责设备任期：{}", owner.owner_epoch)),
            );
        }
        let incomplete = conversation
            .history
            .values()
            .filter(|coverage| !coverage.complete)
            .count();
        if incomplete > 0 {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("活动记录尚未完整读取"),
            );
            for section in [
                vibeface_protocol::history::HistorySection::Works,
                vibeface_protocol::history::HistorySection::Checks,
                vibeface_protocol::history::HistorySection::Deliveries,
                vibeface_protocol::history::HistorySection::Unanswered,
            ] {
                let key = serde_json::to_string(&section)
                    .unwrap()
                    .trim_matches('"')
                    .to_owned();
                if let Some(coverage) = conversation.history.get(&key)
                    && !coverage.complete
                {
                    content = content.child(self.history_coverage(section, cx));
                }
            }
        }
        if !conversation.sessions.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().child("Bot 关注的外部会话"));
            for session in &conversation.sessions {
                rows = rows.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(format!(
                            "{:?} · {} · {} · {} · {} · {}",
                            session.agent,
                            if session.muted {
                                "已静音"
                            } else {
                                "关注中"
                            },
                            session.node,
                            session.cwd,
                            session.summary,
                            session.created_at_ms
                        )),
                );
            }
            content = content.child(rows);
        } else {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("Bot 关注的外部会话 · 尚无外部会话归属记录"),
            );
        }
        if !conversation.checks.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child("确认"));
            for check in &conversation.checks {
                let check = check.clone();
                rows = rows.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(self.palette().muted)
                                .child(format!("{} · {}", check.detail, check.attempt_id)),
                        )
                        .child(self.button(
                            SharedString::from(format!("resolve-check-{}", check.check_id)),
                            "确认",
                            Command::ResolveCheck(check),
                            cx,
                        )),
                );
            }
            content = content.child(rows);
        }
        if !conversation.sent.is_empty() || conversation.sent_coverage.omitted > 0 {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child("Bot 协作消息"));
            for sent in &conversation.sent {
                rows = rows.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(format!(
                            "发给 {} · {} · {}{}",
                            sent.to,
                            sent.text,
                            sent.created_at_ms,
                            sent.replied_by
                                .as_deref()
                                .map(|id| format!(" · 回复 {id}"))
                                .unwrap_or_default()
                        )),
                );
            }
            if conversation.sent_coverage.omitted > 0 {
                rows = rows.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(format!(
                            "另有 {} 条发往其他 Bot 的消息未列出",
                            conversation.sent_coverage.omitted
                        )),
                );
            }
            content = content.child(rows);
        }
        let incoming = conversation
            .messages
            .iter()
            .filter(|message| message.role == "bot" && message.sender.is_some())
            .collect::<Vec<_>>();
        if !incoming.is_empty() {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child("Bot 协作消息"));
            for message in incoming {
                rows = rows.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(format!(
                            "{} · {} · {}",
                            message
                                .sender
                                .as_ref()
                                .map(|sender| sender.name.as_str())
                                .unwrap_or("另一个 Bot"),
                            message.text,
                            message.created_at_ms
                        )),
                );
            }
            content = content.child(rows);
        }
        panel
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(content),
            )
            .into_any_element()
    }

    pub(crate) fn ensure_presence_timer(&mut self, cx: &mut Context<Self>) {
        if self.presence_timer.is_some() {
            return;
        }
        self.presence_timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                let stop = this
                    .update(cx, |this, cx| {
                        if !matches!(this.route, Route::Chat(_)) {
                            this.presence_timer = None;
                            return true;
                        }
                        cx.notify();
                        false
                    })
                    .is_err();
                if stop {
                    break;
                }
            }
        }));
    }

    fn chat_presence(&self, now_ms: i64) -> Option<presence::ReplyPresence> {
        let conversation = &self.snapshot.conversation;
        let owner_reachable = conversation
            .conversation
            .as_ref()
            .and_then(|identity| identity.owner.as_ref())
            .and_then(|owner| {
                self.snapshot
                    .nodes
                    .iter()
                    .find(|node| &node.device_id == owner)
            })
            .map(|node| node.online);
        let mut pending = self
            .snapshot
            .pending_inputs
            .iter()
            .filter(|item| item.conversation_id == self.selected.as_deref().unwrap_or_default())
            .map(|item| {
                let created_at_ms = conversation
                    .messages
                    .iter()
                    .find(|message| message.message_id == item.message_id)
                    .map(|message| message.created_at_ms)
                    .unwrap_or(now_ms);
                let receipt = item
                    .receipt
                    .as_ref()
                    .map(|receipt| presence::PendingReceipt {
                        stage: match receipt.stage {
                            vibeface_client::InputReceiptStage::EntryAccepted => {
                                presence::ReceiptStage::EntryAccepted
                            }
                            vibeface_client::InputReceiptStage::OwnerAccepted => {
                                presence::ReceiptStage::OwnerAccepted
                            }
                            vibeface_client::InputReceiptStage::Submitting => {
                                presence::ReceiptStage::Submitting
                            }
                            vibeface_client::InputReceiptStage::ProviderAccepted => {
                                presence::ReceiptStage::ProviderAccepted
                            }
                            vibeface_client::InputReceiptStage::Associated => {
                                presence::ReceiptStage::Associated
                            }
                            vibeface_client::InputReceiptStage::Refused => {
                                presence::ReceiptStage::Refused
                            }
                            vibeface_client::InputReceiptStage::Unknown => {
                                presence::ReceiptStage::Unknown
                            }
                        },
                    });
                presence::PresencePending {
                    message_id: item.message_id.clone(),
                    created_at_ms,
                    delivery: match item.delivery {
                        vibeface_client::InputDelivery::Saved => presence::PendingDelivery::Saved,
                        vibeface_client::InputDelivery::Submitting => {
                            presence::PendingDelivery::Submitting
                        }
                        vibeface_client::InputDelivery::Accepted => {
                            presence::PendingDelivery::Accepted
                        }
                        vibeface_client::InputDelivery::Unknown => {
                            presence::PendingDelivery::Unknown
                        }
                    },
                    rejected: item.rejected.clone(),
                    receipt,
                }
            })
            .collect::<Vec<_>>();
        let known = pending
            .iter()
            .map(|item| item.message_id.as_str())
            .collect::<HashSet<_>>();
        pending.extend(
            conversation
                .messages
                .iter()
                .filter(|message| message.role == "user")
                .filter(|message| !known.contains(message.message_id.as_str()))
                .filter_map(|message| {
                    let delivery = match message.status.as_deref()? {
                        "sending" => presence::PendingDelivery::Saved,
                        "queued" | "merging" => presence::PendingDelivery::Submitting,
                        "unknown" => presence::PendingDelivery::Unknown,
                        _ => return None,
                    };
                    Some(presence::PresencePending {
                        message_id: message.message_id.clone(),
                        created_at_ms: message.created_at_ms,
                        delivery,
                        rejected: None,
                        receipt: None,
                    })
                })
                .collect::<Vec<_>>(),
        );
        let jobs = conversation
            .scheduler
            .effective_jobs()
            .into_iter()
            .map(|job| presence::PresenceJob {
                state: job.state.clone(),
                hold_reason: job
                    .hold_reason
                    .as_deref()
                    .and_then(|reason| serde_json::from_value(serde_json::json!(reason)).ok()),
                runtime: job.runtime.as_ref().and_then(|runtime| {
                    Some(presence::TurnRuntime {
                        provider: runtime.provider.clone(),
                        stage: serde_json::from_value(serde_json::json!(runtime.stage)).ok()?,
                        attempted_at_ms: runtime.attempted_at_ms,
                    })
                }),
                message_id: job.message_id.clone(),
                reply_message_id: job.reply_message_id.clone(),
                trigger: job.trigger.clone(),
            })
            .collect::<Vec<_>>();
        let progress = self
            .snapshot
            .live
            .iter()
            .filter_map(|item| match item.kind.as_deref() {
                Some("manager_progress") => Some(presence::LiveProgress::Manager(
                    presence::ManagerLiveProgress {
                        conversation_id: item.conversation_id.clone(),
                        trigger: item.trigger.clone().unwrap_or_default(),
                        at: item.at_ms,
                        tools: item
                            .tools
                            .iter()
                            .map(|tool| presence::ProgressTool {
                                item_id: tool.item_id.clone(),
                                name: tool.name.clone(),
                            })
                            .collect(),
                    },
                )),
                Some("native_progress") => Some(presence::LiveProgress::Native(
                    presence::NativeLiveProgress {
                        work_id: item.work_id.clone().unwrap_or_default(),
                        target_node: item.target_node.clone().unwrap_or_default(),
                        at: item.at_ms,
                        tools: item
                            .tools
                            .iter()
                            .map(|tool| presence::ProgressTool {
                                item_id: tool.item_id.clone(),
                                name: tool.name.clone(),
                            })
                            .collect(),
                    },
                )),
                _ => None,
            })
            .collect::<Vec<_>>();
        let works = conversation
            .works
            .iter()
            .map(|work| presence::PresenceWork {
                work_id: work.work_id.clone(),
                state: work.state.clone(),
                outcome: work.outcome.map(|outcome| match outcome {
                    crate::views::records::WorkOutcome::Completed => {
                        presence::WorkOutcome::Completed
                    }
                    crate::views::records::WorkOutcome::Failed => presence::WorkOutcome::Failed,
                    crate::views::records::WorkOutcome::Interrupted => {
                        presence::WorkOutcome::Interrupted
                    }
                    crate::views::records::WorkOutcome::Rejected => presence::WorkOutcome::Rejected,
                    crate::views::records::WorkOutcome::Unverified => {
                        presence::WorkOutcome::Unverified
                    }
                }),
                finished_at_ms: work.finished_at_ms,
                dispatched_at_ms: work.dispatched_at_ms,
                target: work.target.as_ref().map(|target| presence::WorkTarget {
                    kind: match target {
                        InputTarget::BotMain { .. } => "bot_main".into(),
                        InputTarget::Routine { .. } => "routine".into(),
                        _ => "other".into(),
                    },
                }),
                trigger: (!work.trigger.is_empty()).then(|| work.trigger.clone()),
            })
            .collect::<Vec<_>>();
        let newest_sent = conversation
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| presence::NewestSent {
                message_id: message.message_id.clone(),
                created_at_ms: message.created_at_ms,
            });
        let latest_assistant_at = presence::latest_assistant_time(Some(
            &conversation
                .messages
                .iter()
                .map(|message| presence::TranscriptRoleMessage {
                    role: message.role.clone(),
                    created_at_ms: message.created_at_ms,
                })
                .collect::<Vec<_>>(),
        ));
        let sent_times = conversation
            .messages
            .iter()
            .map(|message| (message.message_id.clone(), message.created_at_ms))
            .collect::<BTreeMap<_, _>>();
        let connection = presence::reply_connection(self.snapshot.online, owner_reachable);
        presence::reply_presence(presence::ReplyPresenceInput {
            conversation_id: self.selected.as_deref().unwrap_or_default(),
            pending: &pending,
            newest_sent: newest_sent.as_ref(),
            jobs: &jobs,
            progress: &progress,
            works: Some(&works),
            latest_assistant_at,
            sent_at: &|id| sent_times.get(id).copied(),
            connection,
            now_ms,
        })
    }

    fn presence_line(&self, now_ms: i64, cx: &mut Context<Self>) -> AnyElement {
        let Some(presence) = self.chat_presence(now_ms) else {
            return div().into_any_element();
        };
        let streaming = self.snapshot.live.iter().any(|item| {
            item.conversation_id == self.selected.as_deref().unwrap_or_default()
                && !item.text.is_empty()
        });
        if !presence::presence_own_row(Some(&presence), streaming) {
            return div().into_any_element();
        }
        let elapsed = presence::presence_elapsed(presence.since, now_ms);
        let mut text = presence.label;
        if let Some(hint) = presence.hint {
            text.push_str(" · ");
            text.push_str(&hint);
        }
        if let Some(elapsed) = elapsed {
            text.push_str(" · ");
            text.push_str(&elapsed);
        }
        let _ = cx;
        div()
            .px_6()
            .py_2()
            .text_sm()
            .text_color(self.palette().muted)
            .child(text)
            .into_any_element()
    }

    fn handoff_strip(&self, now_ms: i64, cx: &mut Context<Self>) -> AnyElement {
        let works = self
            .snapshot
            .conversation
            .works
            .iter()
            .map(|work| presence::HandoffWork {
                work_id: work.work_id.clone(),
                target_node: work.target_node.clone(),
                title: work.title.clone(),
                state: work.state.clone(),
                summary: work.summary.clone(),
                outcome: work.outcome.map(|outcome| match outcome {
                    crate::views::records::WorkOutcome::Completed => {
                        presence::WorkOutcome::Completed
                    }
                    crate::views::records::WorkOutcome::Failed => presence::WorkOutcome::Failed,
                    crate::views::records::WorkOutcome::Interrupted => {
                        presence::WorkOutcome::Interrupted
                    }
                    crate::views::records::WorkOutcome::Rejected => presence::WorkOutcome::Rejected,
                    crate::views::records::WorkOutcome::Unverified => {
                        presence::WorkOutcome::Unverified
                    }
                }),
                failure_reason: None,
                failure: None,
                kind: work.kind.clone(),
                parent: work.parent.clone(),
                stop: work.stop.clone(),
                phase: work.phase.map(|phase| match phase {
                    crate::views::records::WorkPhase::Started => presence::WorkPhase::Started,
                    crate::views::records::WorkPhase::Running => presence::WorkPhase::Running,
                    crate::views::records::WorkPhase::Interrupting => {
                        presence::WorkPhase::Interrupting
                    }
                    crate::views::records::WorkPhase::Finishing => presence::WorkPhase::Finishing,
                }),
                dispatched_at_ms: work.dispatched_at_ms,
                finished_at_ms: work.finished_at_ms,
            })
            .collect::<Vec<_>>();
        let nodes = self
            .snapshot
            .nodes
            .iter()
            .map(|node| presence::NodeInfo {
                device_id: node.device_id.clone(),
                online: node.online,
                revoked: node.revoked,
                codex_connected: None,
            })
            .collect::<Vec<_>>();
        let progress = self
            .snapshot
            .live
            .iter()
            .filter_map(|item| {
                item.kind
                    .as_deref()
                    .filter(|kind| *kind == "native_progress")
                    .map(|_| {
                        presence::LiveProgress::Native(presence::NativeLiveProgress {
                            work_id: item.work_id.clone().unwrap_or_default(),
                            target_node: item.target_node.clone().unwrap_or_default(),
                            at: item.at_ms,
                            tools: item
                                .tools
                                .iter()
                                .map(|tool| presence::ProgressTool {
                                    item_id: tool.item_id.clone(),
                                    name: tool.name.clone(),
                                })
                                .collect(),
                        })
                    })
            })
            .collect::<Vec<_>>();
        let summary = presence::active_handoffs(presence::ActiveHandoffsInput {
            works: &works,
            nodes: &nodes,
            progress: &progress,
            online: self.snapshot.online,
            asking_work_ids: None,
            device_name: &|id| {
                self.snapshot
                    .nodes
                    .iter()
                    .find(|node| node.device_id == id)
                    .map(|node| node.name.clone())
                    .unwrap_or_else(|| "未知设备".into())
            },
            now_ms,
        });
        if summary.items.is_empty() {
            return div().into_any_element();
        }
        let conversation_id = self.conversation_id().unwrap_or_default();
        let mut strip = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_6()
            .py_2()
            .border_y_1()
            .border_color(self.palette().border);
        for item in summary.items.into_iter().take(2) {
            let glyph = if item.away || item.stale {
                "⌁"
            } else if item.active {
                "●"
            } else {
                "○"
            };
            let elapsed = item
                .since
                .and_then(|since| presence::presence_elapsed(Some(since), now_ms));
            let label = format!(
                "{glyph} {} · {} · {}{}",
                item.title,
                item.device,
                item.step,
                elapsed
                    .map(|value| format!(" · {value}"))
                    .unwrap_or_default()
            );
            let route = Route::Work {
                conversation_id: conversation_id.clone(),
                work_id: item.work_id,
            };
            strip = strip.child(
                Button::new(SharedString::from(format!("handoff-{}", label)))
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(route.clone(), cx))),
            );
        }
        let presence = self.chat_presence(now_ms);
        let streaming = self.snapshot.live.iter().any(|item| {
            item.conversation_id == self.selected.as_deref().unwrap_or_default()
                && !item.text.is_empty()
        });
        let show_presence_row = presence
            .as_ref()
            .is_some_and(|presence| presence::presence_own_row(Some(presence), streaming));
        if let Some(reassurance) = summary
            .reassurance
            .filter(|_| !presence::hide_reassurance(presence.as_ref(), show_presence_row))
        {
            strip = strip.child(
                div()
                    .text_xs()
                    .text_color(self.palette().muted)
                    .child(reassurance),
            );
        }
        strip.into_any_element()
    }

    pub(crate) fn pending_input_status(
        &self,
        conversation_id: &str,
        target: Option<&InputTarget>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut cards = div().flex().flex_col().gap_2().px_6().py_2();
        let target = target.and_then(|target| serde_json::to_value(target).ok());
        for pending in self.snapshot.pending_inputs.iter().filter(|pending| {
            pending.conversation_id == conversation_id
                && target
                    .as_ref()
                    .is_none_or(|target| &pending.target == target)
        }) {
            let id = pending.operation_id.clone();
            let input_missing =
                pending.rejection_code == Some(vibeface_client::InputRejectionCode::InputMissing);
            let release_pending =
                pending.release_expected_event.is_some() || pending.release_command_id.is_some();
            let receipt_matches = pending.receipt.as_ref().is_some_and(|receipt| {
                receipt.message_id == pending.message_id
                    && serde_json::to_value(&receipt.target).ok().as_ref() == Some(&pending.target)
            });
            let queued_blocked = self.snapshot.inputs.iter().any(|queued| {
                queued.conversation_id == pending.conversation_id
                    && queued.input.message_id == pending.message_id
                    && (queued.cancelled || queued.deferred)
            });
            let can_close = !input_missing
                && pending.delivery == vibeface_client::InputDelivery::Accepted
                && pending.receipt.as_ref().is_some_and(|receipt| {
                    receipt.stage == vibeface_client::InputReceiptStage::Refused
                })
                && pending.rejection_code
                    != Some(vibeface_client::InputRejectionCode::InputConflict)
                && !release_pending
                && receipt_matches;
            let can_discard = !input_missing
                && pending.delivery == vibeface_client::InputDelivery::Saved
                && pending.receipt.is_none()
                && pending.rejection_code
                    != Some(vibeface_client::InputRejectionCode::InputConflict)
                && !release_pending;
            let can_retry = !input_missing
                && self.snapshot.writable
                && !release_pending
                && !queued_blocked
                && ((pending.delivery == vibeface_client::InputDelivery::Saved
                    && pending.rejection_code
                        == Some(vibeface_client::InputRejectionCode::InputNotSaved)
                    && pending.receipt.is_none())
                    || pending.delivery == vibeface_client::InputDelivery::Accepted
                        && pending.receipt.as_ref().is_some_and(|receipt| {
                            receipt.stage == vibeface_client::InputReceiptStage::Refused
                                && receipt.retry_safe
                                && receipt
                                    .control_event
                                    .as_ref()
                                    .is_some_and(|event| !event.trim().is_empty())
                        })
                        && pending.rejection_code
                            != Some(vibeface_client::InputRejectionCode::InputConflict)
                        && receipt_matches);
            let label = vibeface_client::pending_input_label(pending);
            let mut card = div()
                .flex()
                .flex_col()
                .gap_1()
                .p_3()
                .border_1()
                .border_color(self.palette().border)
                .child(
                    div()
                        .text_sm()
                        .text_color(
                            if pending.rejected.is_some()
                                || pending.delivery == vibeface_client::InputDelivery::Unknown
                                || pending.receipt.as_ref().is_some_and(|receipt| {
                                    receipt.stage == vibeface_client::InputReceiptStage::Unknown
                                })
                            {
                                self.palette().danger
                            } else {
                                self.palette().muted
                            },
                        )
                        .child(label),
                );
            if let Some(reason) = pending
                .receipt
                .as_ref()
                .and_then(|receipt| receipt.reason.as_deref())
            {
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(reason.to_owned()),
                );
            }
            let mut actions = div().flex().flex_wrap().gap_2();
            if !input_missing {
                let query_id = id.clone();
                actions = actions.child(
                    Button::new(SharedString::from(format!("query-result-{id}")))
                        .label("查询结果")
                        .disabled(self.pending_action)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.send(Command::QueryInput(query_id.clone()), cx)
                        })),
                );
            }
            if can_retry {
                let retry_id = id.clone();
                actions = actions.child(
                    Button::new(SharedString::from(format!("retry-input-{id}")))
                        .label("重试原输入")
                        .disabled(self.pending_action)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.send(Command::RetryInput(retry_id.clone()), cx)
                        })),
                );
            }
            if can_close || can_discard {
                let release_id = id.clone();
                actions = actions.child(
                    Button::new(SharedString::from(format!("release-input-{id}")))
                        .label(if can_close {
                            "关闭提醒"
                        } else {
                            "不再发送"
                        })
                        .disabled(self.pending_action)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.send(Command::ReleaseInput(release_id.clone()), cx)
                        })),
                );
            }
            card = card.child(actions);
            cards = cards.child(card);
        }
        cards.into_any_element()
    }

    fn deferred_input_status(&self, cx: &mut Context<Self>) -> AnyElement {
        self.pending_input_status(self.selected.as_deref().unwrap_or_default(), None, cx)
    }

    pub(crate) fn chat(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.selected_conversation_loaded() {
            let mut page = self.page().child(self.bot_context_header(cx));
            if self.snapshot.cached {
                if let Some(bot) = self.selected_bot() {
                    page=page.child("此Bot没有当前可用的离线消息历史。输入只使用上次验证的目标，存本机等待连接。").child(self.record_composer(bot.conversation_id.clone(),InputTarget::BotMain{bot_id:bot.bot_id.clone()},None,true,cx));
                }
            } else {
                page = page.child("正在读取所选Bot的对话，尚未确认的历史不会显示在这里。");
            }
            return page.into_any_element();
        }
        let mut header = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .px_6()
            .py_3()
            .border_b_1()
            .border_color(self.palette().border)
            .child(self.nav("bot-settings", "Bot 设置", Route::Bot, cx));
        let (marked, running) = self.activity_counts();
        let activity_label = prompt::activity_label(marked, running);
        header = header.child(Button::new("chat-activity").label(activity_label).on_click(
            cx.listener(|this, _, _, cx| {
                this.activity_open = !this.activity_open;
                cx.notify();
            }),
        ));
        header = header.child(self.nav(
            "conversation-history",
            "历史与变更",
            Route::History(vibeface_protocol::history::HistorySection::Works),
            cx,
        ));
        if let Some(id) = self.conversation_id() {
            header = header
                .child(self.button("stop-reply", "停止回复", Command::StopReply(id.clone()), cx))
                .child(self.button(
                    "read-context",
                    "查看当前上下文",
                    Command::ScopeContext {
                        conversation_id: id,
                        target: self.selected_target.clone().unwrap_or_else(|| {
                            InputTarget::BotMain {
                                bot_id: self
                                    .selected_bot()
                                    .map(|b| b.bot_id.clone())
                                    .unwrap_or_default(),
                            }
                        }),
                    },
                    cx,
                ));
        }
        let list_state = self.timeline.list.clone();
        let timeline = list(
            list_state,
            cx.processor(|this, index, _, cx| this.timeline_row(index, cx)),
        )
        .flex_1()
        .min_h_0()
        .w_full();
        let unknown_target = self.snapshot.conversation.messages.iter().any(|message| {
            message.role == "user"
                && message.status.as_deref() == Some("unknown")
                && match (&message.target, self.selected_target.as_ref()) {
                    (Some(message_target), Some(target)) => message_target == target,
                    (None, None) => true,
                    (None, Some(InputTarget::BotMain { .. })) => true,
                    _ => false,
                }
        });
        let starters = prompt::starter_examples(
            self.selected_bot()
                .and_then(|bot| bot.project.as_ref())
                .is_some(),
            !self.attachments.is_empty(),
            prompt::bot_can_send(&self.snapshot.nodes),
        );
        let empty = self.composer.read(cx).value().trim().is_empty() && self.attachments.is_empty();
        let first_use =
            empty && self.timeline.message(0).is_none() && self.first_cooperation_visible;
        let composer = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .border_1()
            .border_color(self.palette().border)
            .rounded(px(crate::theme_tokens::RADIUS_PANEL))
            .bg(self.palette().surface)
            .child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child(format!("发给 {}", self.chat_target_label())),
            )
            .children((empty && !first_use).then(|| {
                let mut row = div().flex().flex_wrap().gap_2();
                for (index, example) in starters.iter().enumerate() {
                    let value = (*example).to_string();
                    row = row.child(
                        Button::new(SharedString::from(format!("starter-{index}")))
                            .label(value.clone())
                            .secondary()
                            .small()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !prompt::can_choose_starter(
                                    this.composer.read(cx).value().as_str(),
                                    !this.attachments.is_empty(),
                                ) {
                                    return;
                                }
                                this.composer.update(cx, |state, cx| {
                                    state.set_value(value.clone(), window, cx)
                                });
                                this.schedule_draft_save(cx);
                                this.composer
                                    .update(cx, |state, cx| state.focus(window, cx));
                                cx.notify();
                            })),
                    );
                }
                row
            }))
            .children(first_use.then(|| {
                let mut guide = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(self.palette().muted)
                            .child(format!(
                                "Bot 已创建 · {} · 首条回复尚未收到",
                                if self.snapshot.online && self.snapshot.writable {
                                    "执行设备已就绪"
                                } else {
                                    "执行设备待就绪"
                                }
                            )),
                    )
                    .child(div().text_lg().child("先帮我做一件事"));
                for (index, example) in starters.iter().enumerate() {
                    let value = (*example).to_string();
                    guide = guide.child(
                        Button::new(SharedString::from(format!("first-starter-{index}")))
                            .label(value.clone())
                            .secondary()
                            .small()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !this.composer.read(cx).value().trim().is_empty()
                                    || !this.attachments.is_empty()
                                {
                                    return;
                                }
                                this.composer.update(cx, |state, cx| {
                                    state.set_value(value.clone(), window, cx)
                                });
                                this.dismiss_first_cooperation(cx);
                                this.composer
                                    .update(cx, |state, cx| state.focus(window, cx));
                            })),
                    );
                }
                guide = guide.child(
                    div().text_lg().child("合作约定").child(
                        div()
                            .text_sm()
                            .text_color(self.palette().muted)
                            .child("可选"),
                    ),
                );
                for (index, (label, text)) in prompt::COOPERATION_EXAMPLES.iter().enumerate() {
                    let value = format!("请把下面内容保存为这个 Bot 的职责与合作约定：\n\n{text}");
                    guide = guide.child(
                        Button::new(SharedString::from(format!("cooperation-{index}")))
                            .label(*label)
                            .secondary()
                            .small()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !this.composer.read(cx).value().trim().is_empty()
                                    || !this.attachments.is_empty()
                                {
                                    return;
                                }
                                this.composer.update(cx, |state, cx| {
                                    state.set_value(value.clone(), window, cx)
                                });
                                this.dismiss_first_cooperation(cx);
                                this.composer
                                    .update(cx, |state, cx| state.focus(window, cx));
                            })),
                    );
                }
                guide
                    .child(
                        div()
                            .text_sm()
                            .text_color(self.palette().muted)
                            .child("选择只填入可编辑草稿，由你发送；不会启动任务或增加权限。"),
                    )
                    .child(
                        Button::new("skip-cooperation")
                            .label("跳过，直接聊天")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.dismiss_first_cooperation(cx)),
                            ),
                    )
            }))
            .children(self.quoting.as_ref().map(|message| {
                let speaker = if message.role == "user" {
                    "你".to_owned()
                } else if message.role == "bot" {
                    message
                        .sender
                        .as_ref()
                        .map(|sender| sender.name.clone())
                        .unwrap_or_else(|| "另一个 Bot".into())
                } else {
                    self.selected_bot()
                        .map(|bot| bot.name.clone())
                        .unwrap_or_else(|| "Bot".into())
                };
                let preview = if message.text.trim().is_empty() {
                    "附件".to_owned()
                } else {
                    message
                        .text
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                div()
                    .flex()
                    .gap_2()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child(div().max_w(relative(0.4)).truncate().child(speaker))
                    .child(div().max_w(relative(0.4)).truncate().child(preview))
                    .child(
                        Button::new("cancel-quote")
                            .label("取消引用")
                            .tooltip("取消引用（Esc）")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quoting = None;
                                cx.notify();
                            })),
                    )
            }))
            .child(
                div()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            this.quoting = None;
                            cx.notify();
                        }
                    }))
                    .child(
                        Textarea::new(&self.composer)
                            .min_h(px(72.))
                            .aria_label("消息内容"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("attach")
                            .label("添加附件")
                            .secondary()
                            .small()
                            .disabled(!self.snapshot.can_stage_input())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.pick_attachment(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("send")
                            .label(if !self.snapshot.online {
                                "保存，等待连接"
                            } else if !self.snapshot.writable {
                                "保存待发，等待可写状态"
                            } else {
                                "保存并发送"
                            })
                            .primary()
                            .small()
                            .disabled(
                                self.sending
                                    || !self.snapshot.can_stage_input()
                                    || unknown_target
                                    || !self.selected_conversation_loaded(),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.send_message(cx))),
                    ),
            )
            .children(unknown_target.then(|| {
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("这条输入的结果待确认。先查询原操作，再继续发送。")
            }))
            .child(
                div()
                    .text_xs()
                    .text_color(self.palette().muted)
                    .child(format!("{} 个附件", self.attachments.len())),
            );
        let question_focus_notice = crate::views::questions::question_focus_id(
            self.question_focus.as_deref(),
        )
        .and_then(|focus_id| {
            let conversation_id = self.conversation_id().unwrap_or_default();
            let present = self.snapshot.questions.iter().any(|question| {
                question.conversation_id == conversation_id && question.question_id == focus_id
            }) || self.snapshot.conversation.questions.iter().any(|question| {
                question.conversation_id == conversation_id && question.question_id == focus_id
            });
            if present {
                return None;
            }
            if !self.snapshot.synced || !self.snapshot.online {
                return Some(crate::views::questions::QUESTION_FOCUS_SYNC_PENDING);
            }
            match self.selected_target.as_ref() {
                Some(InputTarget::Work { .. }) => {
                    Some(crate::views::questions::QUESTION_FOCUS_GONE_IN_WORK)
                }
                Some(InputTarget::ChannelMember { .. } | InputTarget::ChannelTask { .. }) => {
                    Some(crate::views::questions::question_focus_gone_in_scope(true))
                }
                Some(InputTarget::Task { .. }) => {
                    Some(crate::views::questions::question_focus_gone_in_scope(false))
                }
                _ => None,
            }
        });
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(self.history_coverage(vibeface_protocol::history::HistorySection::Messages, cx))
            .children(self.companion_recap(cx))
            .children(question_focus_notice.map(|notice| {
                div()
                    .id("chat-question-focus")
                    .px_6()
                    .py_2()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child(notice)
                    .test_text(notice)
            }))
            .child(timeline)
            // Queued inputs and status cards can pile up; cap them so the composer always stays
            // inside the window instead of being pushed below it.
            .child(
                div()
                    .flex_shrink(1.)
                    .min_h_0()
                    .max_h(relative(0.4))
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(self.queued_inputs(cx))
                            .children((!unknown_target).then(|| self.deferred_input_status(cx)))
                            .children(unknown_target.then(|| {
                                self.pending_input_status(
                                    self.selected.as_deref().unwrap_or_default(),
                                    self.selected_target.as_ref(),
                                    cx,
                                )
                            })),
                    ),
            )
            .child(self.handoff_strip(vibeface_protocol::now_ms() as i64, cx))
            .child(self.presence_line(vibeface_protocol::now_ms() as i64, cx))
            .child(composer);
        if self.activity_open {
            div()
                .flex()
                .flex_col()
                .size_full()
                .child(header)
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .child(body)
                        .child(self.activity_panel(cx)),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .size_full()
                .child(header)
                .child(body)
                .into_any_element()
        }
    }
    pub(crate) fn timeline_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        if let Some(message) = self.timeline.message(index)
            && message.role == "question"
            && let Some(question) =
                self.snapshot.questions.iter().find(|question| {
                    format!("question:{}", question.question_id) == message.message_id
                })
        {
            return self.question_card(question, cx);
        }
        let mut row = div()
            .flex()
            .flex_col()
            .child(self.timeline.render_row(index));
        if let Some(message) = self.timeline.message(index) {
            let text = message.text.clone();
            let mut actions = div().flex().flex_wrap().gap_2().px_6().pb_2().child(
                Button::new(SharedString::from(format!("copy-{}", message.message_id)))
                    .label("复制内容")
                    .on_click(move |_, _, cx| crate::host::platform::copy_text(cx, text.clone())),
            );
            if let Some(conversation_id) = self.conversation_id() {
                if !matches!(
                    message.status.as_deref(),
                    Some("sending" | "streaming" | "interrupted")
                ) && !message.message_id.starts_with("live:")
                {
                    let quoted = message.clone();
                    actions = actions.child(
                        Button::new(SharedString::from(format!("quote-{}", message.message_id)))
                            .label("引用")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.quoting = Some(quoted.clone());
                                cx.notify();
                            })),
                    );
                }
                if message.role == "user"
                    && self
                        .snapshot
                        .conversation
                        .scheduler
                        .retry_job_for_message(&message.message_id)
                        .is_some_and(|job| job.can_retry())
                {
                    actions = actions.child(self.ask(
                        SharedString::from(format!("retry-{}", message.message_id)),
                        "核对原执行后继续未完成内容",
                        Command::RetryReply {
                            conversation_id: conversation_id.clone(),
                            message_id: message.message_id.clone(),
                        },
                        cx,
                    ));
                }
                if self.can_remember_message(message) {
                    let message_id = message.message_id.clone();
                    let active = self
                        .memory_preference
                        .as_ref()
                        .is_some_and(|draft| draft.message_id == message_id);
                    if active {
                        let bot_name = self
                            .selected_bot()
                            .map(|bot| bot.name.clone())
                            .unwrap_or_else(|| "这个 Bot".into());
                        actions = actions
                            .child(format!("确认给 {bot_name} 的偏好"))
                            .child(
                                Textarea::new(&self.memory_editor)
                                    .h(px(90.))
                                    .aria_label("偏好内容"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(self.palette().muted)
                                    .child("只保存你在这里确认的偏好。引用、转贴和附件不会自动成为记忆。最多 500 个字符，保存后由你维护。"),
                            )
                            .children(self.memory_preference.as_ref().and_then(|draft| {
                                draft.result.as_ref().map(|current| {
                                    let message_id = message.message_id.clone();
                                    let current_text = current.text.clone();
                                    let base = vibeface_client::MemoryBase {
                                        epoch: current.metadata.epoch.try_into().unwrap_or(1),
                                        version: Some(vibeface_client::MemoryVersion {
                                            revision: current.metadata.revision.clone(),
                                            control_revision: current
                                                .metadata
                                                .control_revision
                                                .try_into()
                                                .unwrap_or(u32::MAX),
                                            source_event_hash: current
                                                .metadata
                                                .source_event_hash
                                                .clone(),
                                        }),
                                    };
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div().text_sm().text_color(self.palette().muted).child(
                                                format!(
                                                    "当前版本：{}",
                                                    current_text
                                                        .as_deref()
                                                        .unwrap_or("已删除或尚无记录")
                                                ),
                                            ),
                                        )
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "memory-preference-reedit-{message_id}"
                                            )))
                                            .label("按当前版本继续编辑")
                                            .disabled(self.sending)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let Some(draft) = this.memory_preference.as_mut()
                                                else {
                                                    return;
                                                };
                                                draft.base = Some(base.clone());
                                                draft.result = None;
                                                draft.unknown = false;
                                                draft.pending_operation = None;
                                                this.memory_editor.update(cx, |state, cx| {
                                                    state.set_readonly(false, cx);
                                                    state.set_value(draft.text.clone(), window, cx)
                                                });
                                                cx.notify();
                                            })),
                                        )
                                })
                            }))
                            .children(self.memory_preference.as_ref().and_then(|draft| {
                                draft
                                    .pending_operation
                                    .as_ref()
                                    .filter(|_| draft.unknown)
                                    .map(|operation_id| {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child("草稿已保留，重试会先查询原操作结果。")
                                            .child(self.button(
                                                SharedString::from(format!(
                                                    "memory-reconcile-{}",
                                                    message.message_id
                                                )),
                                                "查询原回执",
                                                Command::Reconcile(operation_id.clone()),
                                                cx,
                                            ))
                                    })
                            }))
                            .child(
                                Button::new(SharedString::from(format!(
                                    "memory-preference-confirm-{}",
                                    message.message_id
                                )))
                                .label(if self.pending_action {
                                    "正在查明结果…"
                                } else {
                                    "确认保存偏好"
                                })
                                .disabled(
                                    !self.snapshot.writable
                                        || self.sending
                                        || self
                                            .memory_preference
                                            .as_ref()
                                            .is_some_and(|draft| !draft.loaded)
                                        || self
                                            .memory_preference
                                            .as_ref()
                                            .is_some_and(|draft| draft.pending_operation.is_some())
                                        || self
                                            .memory_preference
                                            .as_ref()
                                            .is_some_and(|draft| draft.result.is_some()),
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        if this.memory_preference.is_some() {
                                            let text =
                                                this.memory_editor.read(cx).value().to_string();
                                            if text.trim().is_empty() || text.chars().count() > 500
                                            {
                                                this.notice =
                                                    Some("记忆须为 1 至 500 个字符。".into());
                                                cx.notify();
                                                return;
                                            }
                                            let (conversation_id, memory_id, base) = {
                                                let draft = this
                                                    .memory_preference
                                                    .as_mut()
                                                    .expect("checked");
                                                draft.text = text.clone();
                                                (
                                                    draft.conversation_id.clone(),
                                                    draft.memory_id.clone(),
                                                    draft.base.clone().unwrap_or(
                                                        vibeface_client::MemoryBase {
                                                            epoch: 1,
                                                            version: None,
                                                        },
                                                    ),
                                                )
                                            };
                                            this.send(
                                                Command::MemoryControl {
                                                    conversation_id,
                                                    memory_id,
                                                    base,
                                                    after: text,
                                                },
                                                cx,
                                            );
                                        }
                                    },
                                )),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "memory-preference-cancel-{}",
                                    message.message_id
                                )))
                                .label("取消")
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.memory_preference = None;
                                        cx.notify();
                                    },
                                )),
                            );
                    } else {
                        let conversation_for_memory = conversation_id.clone();
                        let memory_text = message.text.clone();
                        actions = actions.child(
                            Button::new(SharedString::from(format!(
                                "memory-preference-{}",
                                message.message_id
                            )))
                            .label("记为这个 Bot 的偏好")
                            .disabled(!self.snapshot.writable)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    let saved = this.memory_saved.as_ref().filter(|saved| {
                                        saved.conversation_id == conversation_for_memory
                                            && saved.message_id == message_id
                                    });
                                    this.memory_preference =
                                        Some(crate::ui::MemoryPreferenceDraft {
                                            conversation_id: conversation_for_memory.clone(),
                                            message_id: message_id.clone(),
                                            memory_id: saved
                                                .map(|saved| saved.memory.memory_id.clone())
                                                .unwrap_or_else(|| {
                                                    uuid::Uuid::new_v4().to_string()
                                                }),
                                            base: saved.map(|saved| vibeface_client::MemoryBase {
                                                epoch: saved
                                                    .memory
                                                    .metadata
                                                    .epoch
                                                    .try_into()
                                                    .unwrap_or(1),
                                                version: Some(vibeface_client::MemoryVersion {
                                                    revision: saved
                                                        .memory
                                                        .metadata
                                                        .revision
                                                        .clone(),
                                                    control_revision: saved
                                                        .memory
                                                        .metadata
                                                        .control_revision
                                                        .try_into()
                                                        .unwrap_or(u32::MAX),
                                                    source_event_hash: saved
                                                        .memory
                                                        .metadata
                                                        .source_event_hash
                                                        .clone(),
                                                }),
                                            }),
                                            loaded: saved.is_some(),
                                            text: saved
                                                .and_then(|saved| saved.memory.text.clone())
                                                .unwrap_or_else(|| memory_text.clone()),
                                            pending_operation: None,
                                            unknown: false,
                                            result: None,
                                        });
                                    let editor_text = this
                                        .memory_preference
                                        .as_ref()
                                        .map(|draft| draft.text.clone())
                                        .unwrap_or(memory_text.clone());
                                    this.memory_editor.update(cx, |state, cx| {
                                        state.set_readonly(false, cx);
                                        state.set_value(editor_text, window, cx)
                                    });
                                    if !saved.is_some() {
                                        this.send(
                                            Command::ReadMemory {
                                                conversation_id: conversation_for_memory.clone(),
                                                memory_id: this
                                                    .memory_preference
                                                    .as_ref()
                                                    .map(|draft| draft.memory_id.clone())
                                                    .unwrap_or_default(),
                                            },
                                            cx,
                                        );
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                    }
                }
                for file in &message.attachments {
                    let save = file.clone();
                    let id = conversation_id.clone();
                    actions = actions
                        .child(self.button(
                            SharedString::from(format!(
                                "preview-{}-{}",
                                message.message_id, file.hash
                            )),
                            format!("预览 {}", file.name),
                            Command::ArtifactPreview {
                                conversation_id: conversation_id.clone(),
                                file: file.clone(),
                                offset: 0,
                            },
                            cx,
                        ))
                        .child(
                            Button::new(SharedString::from(format!(
                                "download-{}-{}",
                                message.message_id, file.hash
                            )))
                            .label(format!("保存 {}", file.name))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.save_artifact(id.clone(), save.clone(), cx)
                                },
                            )),
                        );
                }
            }
            row = row.child(actions);
        }
        row.into_any_element()
    }

    fn question_card(&self, question: &crate::ui::Question, cx: &mut Context<Self>) -> AnyElement {
        let mut card = div()
            .id(SharedString::from(format!(
                "question-card-{}",
                question.question_id
            )))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(self.palette().border)
            .child(if question.title.is_empty() {
                question.text.clone()
            } else {
                question.title.clone()
            });
        if let Some(answer) = &question.answer {
            let text = answer.as_str().unwrap_or_else(|| {
                answer
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("已回答")
            });
            let (label, _) = crate::views::questions::settled_label(question, text);
            card = card.child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child(label.clone())
                    .test_text(label),
            );
        } else if question.closed.is_some() {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child("已失效"),
            );
        } else {
            let attention = crate::views::questions::attention_line(
                question,
                &self.snapshot.nodes,
                &self.snapshot.members,
            );
            card = card.child(
                div()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .child(attention.clone())
                    .test_text(attention),
            );
            if let Some(note) = crate::views::questions::approval_note(question) {
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(note)
                        .test_text(note),
                );
            }
            if let Some(hint) = crate::views::questions::browser_takeover_hint(question) {
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(self.palette().muted)
                        .child(hint)
                        .test_text(hint),
                );
            }
            for choice in &question.choices {
                let conversation_id = question.conversation_id.clone();
                let question_id = question.question_id.clone();
                let text = choice.label.clone();
                card = card.child(
                    Button::new(SharedString::from(format!(
                        "answer-{}-{}",
                        question_id, text
                    )))
                    .label(text.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send(
                            Command::Answer {
                                conversation_id: conversation_id.clone(),
                                question_id: question_id.clone(),
                                text: text.clone(),
                            },
                            cx,
                        )
                    })),
                );
            }
        }
        card.test_support().into_any_element()
    }

    fn can_remember_message(&self, message: &Message) -> bool {
        let Some(client_id) = self.snapshot.client_id.as_deref() else {
            return false;
        };
        let bot_id = self.selected_bot().map(|bot| bot.bot_id.as_str());
        message.role == "user"
            && message.author.as_deref() == Some(client_id)
            && message.state.is_none()
            && message.answers.is_none()
            && !message.text.trim().is_empty()
            && !message.text.trim_start().starts_with('>')
            && message.attachments.is_empty()
            && message.event_hash.len() == 64
            && message
                .event_hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && message.target.as_ref().is_none_or(|target| {
                matches!(target, InputTarget::BotMain { bot_id: target_bot } if Some(target_bot.as_str()) == bot_id)
            })
    }
    pub(crate) fn save_artifact(
        &mut self,
        conversation_id: String,
        file: vibeface_protocol::workspace::Attachment,
        cx: &mut Context<Self>,
    ) {
        let generation = self.snapshot.generation;
        let network = self.snapshot.network.clone();
        let picker = crate::host::platform::choose_save_path(cx, &std::env::temp_dir(), &file.name);
        cx.spawn(async move |this, cx| match picker.await {
            Ok(Some(path)) => {
                let _ = this.update(cx, |this, cx| {
                    if this.same_view_scope(generation, &network) {
                        this.send(
                            Command::ArtifactSave {
                                conversation_id,
                                file,
                                path,
                            },
                            cx,
                        );
                    }
                });
            }
            Ok(None) => {}
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    if this.same_view_scope(generation, &network) {
                        this.notice = Some(format!("保存对话框失败：{error}"));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn queued_inputs(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = div().flex().flex_col().gap_2().px_4();
        let mut queue = self
            .snapshot
            .inputs
            .iter()
            .filter(|q| Some(&q.conversation_id) == self.selected.as_ref() && !q.cancelled)
            .collect::<Vec<_>>();
        queue.sort_by_key(|q| q.effective_order);
        for (index, queued) in queue.iter().enumerate() {
            let mut row = div().flex().flex_wrap().gap_2().child(format!(
                "{} · {}",
                if queued.deferred {
                    "已延后"
                } else {
                    "等待执行"
                },
                queued.input.text
            ));
            for (label, action) in [
                ("释放", InputControl::Release),
                ("取消", InputControl::Cancel),
            ] {
                row = row.child(self.button(
                    SharedString::from(format!("queued-{}-{label}", queued.input.message_id)),
                    label,
                    Command::Workspace(WorkspaceCommand::ControlInput {
                        message_id: queued.input.message_id.clone(),
                        expected_event: queued.control_event.clone(),
                        action,
                    }),
                    cx,
                ));
            }
            if index > 0 {
                row = row.child(self.button(
                    SharedString::from(format!("queued-up-{}", queued.input.message_id)),
                    "上移",
                    Command::Workspace(WorkspaceCommand::ControlInput {
                        message_id: queued.input.message_id.clone(),
                        expected_event: queued.control_event.clone(),
                        action: InputControl::Move {
                            before_message_id: Some(queue[index - 1].input.message_id.clone()),
                        },
                    }),
                    cx,
                ));
            }
            if index + 1 < queue.len() {
                row = row.child(self.button(
                    SharedString::from(format!("queued-down-{}", queued.input.message_id)),
                    "下移",
                    Command::Workspace(WorkspaceCommand::ControlInput {
                        message_id: queued.input.message_id.clone(),
                        expected_event: queued.control_event.clone(),
                        action: InputControl::Move {
                            before_message_id:
                                queue.get(index + 2).map(|q| q.input.message_id.clone()),
                        },
                    }),
                    cx,
                ));
            }
            row = row.child(self.open_editor(
                SharedString::from(format!("queued-edit-{}", queued.input.message_id)),
                "编辑输入",
                Editor::QueuedEdit((*queued).clone()),
                BTreeMap::from([("text", queued.input.text.clone())]),
                cx,
            ));
            rows = rows.child(row);
        }
        rows.into_any_element()
    }

    pub(crate) fn pick_attachment(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(scope) = self
            .attachment_scope
            .clone()
            .or_else(|| self.conversation_id())
        else {
            self.notice = Some("请先选择消息目标。".into());
            return;
        };
        let generation = self.snapshot.generation;
        let network = self.snapshot.network.clone();
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择附件".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = dialog.await {
                let _ = this.update(cx, |this, cx| {
                    if this.same_view_scope(generation, &network)
                        && this.attachment_scope.as_ref() == Some(&scope)
                    {
                        this.send(
                            Command::Attachments {
                                conversation_id: scope,
                                paths,
                            },
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }
}
