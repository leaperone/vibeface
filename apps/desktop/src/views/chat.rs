use crate::{
    app::Desktop,
    ui::Route,
    views::{backend::Command, forms::Editor, presence},
};
use gpui_kit::{
    component::{
        Disableable,
        button::{Button, ButtonVariants},
        input::Textarea,
    },
    *,
};
use std::collections::BTreeMap;
use std::collections::HashSet;
use vibeface_protocol::workspace::{InputControl, InputIntent, InputTarget, WorkspaceCommand};

impl Desktop {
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
            .child(self.nav("bot-settings", "Bot 设置", Route::Bot, cx))
            .child(self.nav(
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
        .w_full();
        let mut targets = div().flex().flex_wrap().gap_2();
        for (index, label) in [
            "Bot 主对话",
            "任务",
            "工作补充",
            "例行计划",
            "频道成员",
            "频道任务",
        ]
        .iter()
        .enumerate()
        {
            targets = targets.child(
                Button::new(SharedString::from(format!("target-{index}")))
                    .label(*label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.target_kind = index;
                        this.selected_target = None;
                        this.target_revision = None;
                        this.restore_loaded_draft(window, cx);
                        cx.notify();
                    })),
            );
        }
        let mut intents = div().flex().gap_2();
        for (label, intent) in [
            ("继续", InputIntent::Continue),
            ("新任务", InputIntent::NewTask),
            ("延后", InputIntent::Defer),
        ] {
            intents = intents.child(Button::new(label).label(label).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.intent = intent;
                    cx.notify();
                },
            )));
        }
        let composer = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .border_t_1()
            .border_color(self.palette().border)
            .child(targets)
            .child(self.target_picker(cx))
            .child(intents)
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
                            .h(px(110.))
                            .aria_label("消息内容"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("attach")
                            .label("添加附件")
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
                            .disabled(
                                self.sending
                                    || !self.snapshot.can_stage_input()
                                    || !self.selected_conversation_loaded(),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.send_message(cx))),
                    ),
            )
            .child(div().text_xs().child(format!(
                "目标：{} · 意图：{:?} · {} 个附件",
                [
                    "Bot 主对话",
                    "任务",
                    "工作补充",
                    "例行计划",
                    "频道成员",
                    "频道任务"
                ][self.target_kind],
                self.intent,
                self.attachments.len()
            )));
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(header)
            .child(self.history_coverage(vibeface_protocol::history::HistorySection::Messages, cx))
            .child(timeline)
            .children(
                self.detail
                    .iter()
                    .map(|(name, value)| self.row(name.clone(), value.clone())),
            )
            .child(self.queued_inputs(cx))
            .child(self.deferred_input_status(cx))
            .child(self.handoff_strip(vibeface_protocol::now_ms() as i64, cx))
            .child(self.presence_line(vibeface_protocol::now_ms() as i64, cx))
            .child(composer)
            .into_any_element()
    }
    pub(crate) fn timeline_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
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

    pub(crate) fn target_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut choices: Vec<(String, InputTarget, Option<u64>)> = vec![];
        match self.target_kind {
            1 => {
                for task in &self.snapshot.tasks {
                    choices.push((
                        task.title.clone(),
                        InputTarget::Task {
                            task_id: task.task_id.clone(),
                        },
                        Some(task.revision),
                    ));
                }
            }
            2 => {
                for work in &self.snapshot.conversation.works {
                    choices.push((
                        work.title.clone(),
                        InputTarget::Work {
                            work_id: work.work_id.clone(),
                        },
                        None,
                    ));
                }
            }
            3 => {
                if let Some(bot) = self.selected_bot() {
                    for job in self.snapshot.conversation.scheduler.effective_scope_jobs() {
                        if let crate::ui::Scope::Routine { trigger } = &job.scope {
                            choices.push((
                                format!("例行任务 {trigger}"),
                                InputTarget::Routine {
                                    bot_id: bot.bot_id.clone(),
                                    trigger: trigger.clone(),
                                },
                                None,
                            ));
                        }
                    }
                }
            }
            4 => {
                for channel in &self.snapshot.channels {
                    for member in &channel.members {
                        let name = self
                            .snapshot
                            .bots
                            .iter()
                            .find(|b| &b.bot_id == member)
                            .map(|b| b.name.as_str())
                            .unwrap_or(member);
                        choices.push((
                            format!("{} / {}", channel.title, name),
                            InputTarget::ChannelMember {
                                channel_id: channel.channel_id.clone(),
                                bot_id: member.clone(),
                            },
                            None,
                        ));
                    }
                }
            }
            5 => {
                for channel in &self.snapshot.channels {
                    for task in &self.snapshot.tasks {
                        if task.channel_id.as_ref() == Some(&channel.channel_id)
                            && channel.members.contains(&task.owner_bot)
                        {
                            choices.push((
                                format!("{} / {}", channel.title, task.title),
                                InputTarget::ChannelTask {
                                    channel_id: channel.channel_id.clone(),
                                    task_id: task.task_id.clone(),
                                    bot_id: task.owner_bot.clone(),
                                },
                                Some(task.revision),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
        let mut picker = div().flex().flex_wrap().gap_2();
        for (index, (label, target, revision)) in choices.into_iter().enumerate() {
            let selected = self.selected_target.as_ref() == Some(&target);
            picker = picker.child(
                Button::new(SharedString::from(format!("target-choice-{index}")))
                    .label(if selected {
                        format!("已选：{label}")
                    } else {
                        label
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.selected_target = Some(target.clone());
                        this.target_revision = revision;
                        this.restore_loaded_draft(window, cx);
                        cx.notify();
                    })),
            );
        }
        picker.into_any_element()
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
