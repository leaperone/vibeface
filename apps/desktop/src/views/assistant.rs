//! Chat surface for Vibeface Desktop (GPUI):
//! - Persistent shared Bots per personal network (multi-Bot picker, create/update profile,
//!   paginated conversation thread, editable ticket proposals with explicit confirmation/dismissal,
//!   reconciliation-safe linked ticket cards, real composer with Chat & Ticket Draft intents).
//! - Distinct Local Private Assistant mode (in-memory API key only, never synced or persisted).
use crate::{
    app::{BotEditorMode, Desktop},
    theme::Palette,
    ui::{ChatTarget, Route, WriteKey, WriteStatus},
    views::{
        backend::Command,
        bots_state::{
            ALLOWED_AGENTS, can_retry_ticket, display_node_name, resolve_ticket_target, short_id,
            ticket_badge_label,
        },
    },
};
use gpui_kit::{
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        input::{Input, Textarea},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder,
    *,
};
use vibeface_client::{
    BotDecideRequest, BotDecision, BotIntent, BotMessage, BotProfile, BotProposal, BotRole,
    BotThread, ProposalState, TicketOutcome, TicketState,
};

impl Desktop {
    pub(crate) fn render_chat_view(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let rail = self.render_chat_rail(palette, cx);
        let main = match (&self.bot_editor_mode, self.effective_chat_target()) {
            (BotEditorMode::Create { .. }, _) => self.render_bot_editor_panel(None, palette, cx),
            (_, Some(ChatTarget::LocalAssistant)) => self.render_local_assistant_pane(palette, cx),
            (_, Some(ChatTarget::Bot(bot_id))) => self.render_bot_thread_pane(&bot_id, palette, cx),
            (_, None) => self.render_no_bot_empty_pane(palette, cx),
        };

        div()
            .flex()
            .flex_row()
            .size_full()
            .min_w_0()
            .child(rail)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(main),
            )
            .into_any_element()
    }

    fn render_chat_rail(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let active_target = self.effective_chat_target();
        let is_creating = matches!(self.bot_editor_mode, BotEditorMode::Create { .. });
        let is_local_active = !is_creating && active_target == Some(ChatTarget::LocalAssistant);

        let header = div()
            .flex()
            .flex_row()
            .justify_between()
            .items_center()
            .gap_2()
            .pb_3()
            .border_b_1()
            .border_color(palette.border)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.foreground)
                    .child("对话列表"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .child(
                        Button::new("chat-refresh-bots")
                            .label("刷新")
                            .ghost()
                            .small()
                            .w_auto()
                            .disabled(self.state.bots_loading)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send(Command::RefreshBots, cx);
                            })),
                    )
                    .child(
                        Button::new("chat-new-bot")
                            .label("新建 Bot")
                            .primary()
                            .small()
                            .w_auto()
                            .disabled(!self.state.connected)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_create_bot_form(window, cx);
                            })),
                    ),
            );

        let mut bot_list = div().flex().flex_col().gap_1().py_2();
        bot_list = bot_list.child(
            div()
                .px_2()
                .py_1()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_muted)
                .child("个人网络 Bot"),
        );

        if !self.state.connected {
            bot_list = bot_list.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.border)
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("未连接个人网络，暂无法读取共享 Bot。你仍可使用下方本机私密助手。"),
            );
        } else if self.state.bots_loading && self.state.bots.is_empty() {
            bot_list = bot_list.child(
                div()
                    .px_2()
                    .py_2()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("正在加载个人网络 Bot…"),
            );
        } else if let Some(err) = &self.state.bots_error
            && self.state.bots.is_empty()
        {
            bot_list = bot_list.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.danger)
                    .text_xs()
                    .text_color(palette.danger)
                    .child(format!("Bot 列表加载失败：{err}")),
            );
        } else if self.state.bots.is_empty() {
            bot_list = bot_list.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_xs().text_color(palette.muted).child(
                        "当前个人网络还没有 Bot。可先创建一个 Bot，或直接前往工单台派发任务。",
                    ))
                    .child(
                        Button::new("rail-empty-direct-ticket")
                            .label("直接新建工单")
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_direct_ticket_creator(cx);
                            })),
                    ),
            );
        } else {
            for bot in &self.state.bots {
                let bot_id = bot.bot_id.clone();
                let selected = !is_creating
                    && active_target
                        .as_ref()
                        .is_some_and(|t| t == &ChatTarget::Bot(bot.bot_id.clone()));
                let has_pending_reply = self
                    .state
                    .bot_threads
                    .get(&bot.bot_id)
                    .is_some_and(|t| t.pending.is_some());
                let has_uncertain = self
                    .state
                    .writes
                    .get(&WriteKey::BotSend(bot.bot_id.clone()))
                    .is_some_and(WriteStatus::is_uncertain);
                let subtitle = if !bot.project.trim().is_empty() {
                    format!("{} · {}", bot.agent, bot.project)
                } else if let Some(model) = &bot.model {
                    format!("{} · {}", bot.agent, model)
                } else {
                    bot.agent.clone()
                };
                let status_tag = if has_uncertain {
                    Some(("未确认", palette.warning))
                } else if has_pending_reply {
                    Some(("回复中", palette.accent))
                } else {
                    None
                };

                let mut row_top = div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child(bot.name.clone()),
                    );
                if let Some((tag, color)) = status_tag {
                    row_top = row_top.child(div().text_xs().text_color(color).child(tag));
                }

                bot_list = bot_list.child(
                    div()
                        .id(SharedString::from(format!("bot-item-{}", bot.bot_id)))
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if selected {
                            palette.selected
                        } else {
                            palette.sidebar
                        })
                        .border_1()
                        .border_color(if selected {
                            palette.border
                        } else {
                            palette.sidebar
                        })
                        .flex()
                        .flex_col()
                        .gap_1()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.switch_chat_target(ChatTarget::Bot(bot_id.clone()), window, cx);
                        }))
                        .child(row_top)
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(subtitle),
                        ),
                );
            }
        }

        let local_section = div()
            .pt_2()
            .border_t_1()
            .border_color(palette.border)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_muted)
                    .child("仅本机客户端"),
            )
            .child(
                div()
                    .id("chat-target-local-assistant")
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if is_local_active {
                        palette.selected
                    } else {
                        palette.surface
                    })
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.switch_chat_target(ChatTarget::LocalAssistant, window, cx);
                    }))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child("本机私密助手"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child("直连 API Key · 仅存当前内存 · 不同步"),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .w(px(252.))
            .h_full()
            .bg(palette.sidebar)
            .border_r_1()
            .border_color(palette.border)
            .p_3()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(bot_list),
            )
            .child(local_section)
            .into_any_element()
    }

    fn render_no_bot_empty_pane(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .justify_center()
            .items_center()
            .p_6()
            .child(
                div()
                    .max_w(px(460.))
                    .p_5()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child("开始共享 Bot 对话或直接派发工单"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child("个人网络 Bot 的对话、记忆与工单提案会在你的设备间同步。你也可以随时直接新建工单，或切换到仅本机的私密助手。"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("empty-create-bot")
                                    .label("创建 Bot")
                                    .primary()
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_create_bot_form(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("empty-direct-ticket")
                                    .label("直接新建工单")
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_direct_ticket_creator(cx);
                                    })),
                            )
                            .child(
                                Button::new("empty-open-local")
                                    .label("打开本机私密助手")
                                    .ghost()
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.switch_chat_target(
                                            ChatTarget::LocalAssistant,
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_bot_editor_panel(
        &self,
        editing_bot: Option<&BotProfile>,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_edit = editing_bot.is_some();
        let write_key = match &self.bot_editor_mode {
            BotEditorMode::Edit { bot_id, .. } => WriteKey::BotUpdate(bot_id.clone()),
            _ => WriteKey::BotCreate,
        };
        let write_status = self.state.writes.get(&write_key);
        let in_flight = write_status.is_some_and(WriteStatus::is_in_flight);
        let is_uncertain = write_status.is_some_and(WriteStatus::is_uncertain);

        let revision_drifted = match (&self.bot_editor_mode, editing_bot) {
            (BotEditorMode::Edit { base_revision, .. }, Some(bot)) => {
                bot.revision != *base_revision
            }
            _ => false,
        };

        let mut agent_row = div().flex().flex_wrap().gap_2().items_center();
        for agent in ALLOWED_AGENTS {
            let active = self.bot_agent_choice == agent;
            let choice = agent.to_owned();
            agent_row = agent_row.child(
                Button::new(SharedString::from(format!("bot-agent-{agent}")))
                    .label(agent)
                    .small()
                    .w_auto()
                    .selected(active)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.bot_agent_choice = choice.clone();
                        cx.notify();
                    })),
            );
        }

        let mut node_chips = div().flex().flex_wrap().gap_1().items_center().child(
            Button::new("bot-node-clear")
                .label("留空（默认当前连接节点）")
                .ghost()
                .small()
                .w_auto()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.bot_target_node_input
                        .update(cx, |s, cx| s.set_value("", window, cx));
                    cx.notify();
                })),
        );
        for node in &self.state.nodes {
            let nid = node.device_id.clone();
            let chip_label = format!(
                "{} · {}",
                display_node_name(node),
                if node.online { "在线" } else { "离线" }
            );
            node_chips = node_chips.child(
                Button::new(SharedString::from(format!(
                    "bot-node-pick-{}",
                    node.device_id
                )))
                .label(chip_label)
                .ghost()
                .small()
                .w_auto()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.bot_target_node_input
                        .update(cx, |s, cx| s.set_value(nid.clone(), window, cx));
                    cx.notify();
                })),
            );
        }

        let mut form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_md()
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child(if is_edit {
                                "编辑 Bot 设置"
                            } else {
                                "新建个人网络 Bot"
                            }),
                    )
                    .child(
                        Button::new("bot-editor-cancel-top")
                            .label("取消")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.bot_editor_mode = BotEditorMode::Closed;
                                this.bot_form_error = None;
                                cx.notify();
                            })),
                    ),
            );

        if revision_drifted && let Some(latest) = editing_bot.cloned() {
            form = form.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.warning)
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(div().text_xs().text_color(palette.warning).child(
                        "该 Bot 已在其他设备更新，当前编辑内容未被覆盖；保存可能会触发版本冲突。",
                    ))
                    .child(
                        Button::new("bot-editor-reload-latest")
                            .label("载入最新版本")
                            .small()
                            .w_auto()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_edit_bot_form(&latest, window, cx);
                            })),
                    ),
            );
        }

        if let Some(err) = &self.bot_form_error {
            form = form.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.danger)
                    .text_xs()
                    .text_color(palette.danger)
                    .child(err.clone()),
            );
        }

        if let Some(WriteStatus::Uncertain { message, .. }) = write_status {
            let clear_key = write_key.clone();
            form = form.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.warning)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.warning)
                            .child(format!(
                                "上次保存结果未确认（{message}）。请先刷新确认是否已生效；表单内容与原 call_ref 已保留。"
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("bot-form-reconcile")
                                    .label("刷新确认")
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send(Command::RefreshBots, cx);
                                    })),
                            )
                            .child(
                                Button::new("bot-form-manual-retry")
                                    .label("使用原 call_ref 重试")
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected || in_flight)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_bot_form(true, cx);
                                    })),
                            )
                            .child(
                                Button::new("bot-form-clear-uncertain")
                                    .label("重置状态")
                                    .ghost()
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send(Command::ClearWriteState(clear_key.clone()), cx);
                                    })),
                            ),
                    ),
            );
        } else if let Some(WriteStatus::Refused { message }) = write_status {
            form = form.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.danger)
                    .text_xs()
                    .text_color(palette.danger)
                    .child(format!("保存被拒绝：{message}")),
            );
        }

        form = form
            .child(
                self.labeled_field(
                    "名称（必填）",
                    Input::new(&self.bot_name_input)
                        .aria_label("Bot 名称")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(
                self.labeled_field(
                    "项目背景（可选）",
                    Input::new(&self.bot_project_input)
                        .aria_label("项目背景")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(
                self.labeled_field(
                    "角色与指令（可选）",
                    Textarea::new(&self.bot_instructions_input)
                        .h(px(84.))
                        .aria_label("角色与指令")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(
                self.labeled_field(
                    "长期记忆（不含密钥，可选）",
                    Textarea::new(&self.bot_memory_input)
                        .h(px(76.))
                        .aria_label("长期记忆")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(self.labeled_field(
                "对话与默认任务代理（必填）",
                agent_row.into_any_element(),
                palette,
            ))
            .child(
                self.labeled_field(
                    "默认模型（留空省略）",
                    Input::new(&self.bot_model_input)
                        .aria_label("默认模型")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(
                self.labeled_field(
                    "默认工作目录（可选）",
                    Input::new(&self.bot_cwd_input)
                        .aria_label("默认工作目录")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(
                self.labeled_field(
                    "默认执行节点（留空省略）",
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(Input::new(&self.bot_target_node_input).aria_label("默认执行节点"))
                        .child(node_chips)
                        .into_any_element(),
                    palette,
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("bot-editor-cancel")
                            .label("取消")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.bot_editor_mode = BotEditorMode::Closed;
                                this.bot_form_error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("bot-editor-submit")
                            .label(if in_flight {
                                "保存中…"
                            } else if is_edit {
                                "保存修改"
                            } else {
                                "创建 Bot"
                            })
                            .primary()
                            .small()
                            .w_auto()
                            .disabled(!self.state.connected || in_flight || is_uncertain)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.submit_bot_form(false, cx);
                            })),
                    ),
            );

        if is_edit {
            form.into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(div().p_4().child(form))
                .into_any_element()
        }
    }

    fn render_bot_thread_pane(
        &self,
        bot_id: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bot_opt = self
            .state
            .bot_threads
            .get(bot_id)
            .map(|t| &t.bot)
            .or_else(|| self.state.bots.iter().find(|b| b.bot_id == bot_id));

        let Some(bot) = bot_opt.cloned() else {
            return self.render_no_bot_empty_pane(palette, cx);
        };
        let thread = self.state.bot_threads.get(bot_id).cloned();
        let thread_loading = self
            .state
            .bot_thread_loading
            .get(bot_id)
            .copied()
            .unwrap_or(false);
        let thread_error = self.state.bot_thread_error.get(bot_id).cloned();
        let is_editing_this_bot = matches!(
            &self.bot_editor_mode,
            BotEditorMode::Edit { bot_id: editing, .. } if editing == bot_id
        );

        let bot_for_edit = bot.clone();
        let refresh_bot_id = bot.bot_id.clone();

        let mut meta_parts = vec![format!("代理：{}", bot.agent)];
        if let Some(model) = &bot.model {
            meta_parts.push(format!("模型：{model}"));
        }
        if !bot.project.trim().is_empty() {
            meta_parts.push(format!("项目：{}", bot.project));
        }
        if !bot.cwd.trim().is_empty() {
            meta_parts.push(format!("目录：{}", bot.cwd));
        }
        if let Some(target) = &bot.target_node {
            meta_parts.push(format!("默认节点：{}", short_id(target)));
        }

        let header = div()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .flex()
            .flex_row()
            .justify_between()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .truncate()
                            .child(bot.name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(meta_parts.join(" · ")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("bot-header-edit")
                            .label(if is_editing_this_bot { "收起设置" } else { "编辑设置" })
                            .small()
                            .w_auto()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if matches!(&this.bot_editor_mode, BotEditorMode::Edit { bot_id: e, .. } if e == &bot_for_edit.bot_id)
                                {
                                    this.bot_editor_mode = BotEditorMode::Closed;
                                    this.bot_form_error = None;
                                    cx.notify();
                                } else {
                                    this.open_edit_bot_form(&bot_for_edit, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("bot-header-refresh")
                            .label(if thread_loading { "刷新中…" } else { "刷新" })
                            .ghost()
                            .small()
                            .w_auto()
                            .disabled(thread_loading || !self.state.connected)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send(
                                    Command::LoadBotThread {
                                        bot_id: refresh_bot_id.clone(),
                                        before: None,
                                        limit: Some(50),
                                    },
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("bot-header-tickets")
                            .label("工单台")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.navigate(Route::Tickets, cx);
                            })),
                    ),
            );

        let mut body = div().flex().flex_col().gap_3().p_4();

        if !self.state.connected {
            body = body.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.warning)
                    .text_xs()
                    .text_color(palette.warning)
                    .child("当前处于离线状态：仅展示上次同步的内容，无法发送新消息或确认提案。"),
            );
        }

        if is_editing_this_bot {
            body = body.child(self.render_bot_editor_panel(Some(&bot), palette, cx));
        }

        if let Some(retry_panel) = self.render_retry_confirmation_panel(palette, cx) {
            body = body.child(retry_panel);
        }

        if let Some(err) = thread_error {
            body = body.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.danger)
                    .text_xs()
                    .text_color(palette.danger)
                    .child(format!("读取对话失败：{err}")),
            );
        }

        if let Some(thread) = &thread {
            if let Some(next_before) = thread.next_before.clone() {
                let older_bot_id = bot.bot_id.clone();
                body = body.child(
                    div().flex().justify_center().child(
                        Button::new("bot-load-earlier")
                            .label(if thread_loading {
                                "加载中…"
                            } else {
                                "加载更早消息"
                            })
                            .ghost()
                            .small()
                            .w_auto()
                            .disabled(thread_loading || !self.state.connected)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send(
                                    Command::LoadBotThread {
                                        bot_id: older_bot_id.clone(),
                                        before: Some(next_before.clone()),
                                        limit: Some(50),
                                    },
                                    cx,
                                );
                            })),
                    ),
                );
            }

            if thread.messages.is_empty() {
                body = body.child(
                    div()
                        .p_4()
                        .rounded_md()
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .text_sm()
                        .text_color(palette.text_muted)
                        .child("暂无对话记录。在下方输入消息即可开始对话，或点击「生成工单草稿」直接生成可审核的任务提案。"),
                );
            } else {
                for msg in &thread.messages {
                    body = body.child(self.render_bot_message(&bot.bot_id, msg, palette, cx));
                }
            }

            if thread.pending.is_some() {
                let poll_bot_id = bot.bot_id.clone();
                body = body.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(palette.surface_muted)
                        .border_1()
                        .border_color(palette.border)
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.muted)
                                .child("Bot 正在处理上一条消息，结果到达后将自动刷新…"),
                        )
                        .child(
                            Button::new("bot-pending-refresh")
                                .label("立即刷新")
                                .ghost()
                                .small()
                                .w_auto()
                                .disabled(!self.state.connected)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.send(
                                        Command::LoadBotThread {
                                            bot_id: poll_bot_id.clone(),
                                            before: None,
                                            limit: Some(50),
                                        },
                                        cx,
                                    );
                                })),
                        ),
                );
            }
        } else if thread_loading {
            body = body.child(
                div()
                    .p_4()
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child("正在加载 Bot 对话记录…"),
            );
        }

        let composer_dock = self.render_bot_composer(&bot.bot_id, thread.as_ref(), palette, cx);

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(body))
            .child(composer_dock)
            .into_any_element()
    }

    fn render_bot_message(
        &self,
        bot_id: &str,
        msg: &BotMessage,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (role_label, bg, border_color, text_color) = match msg.role {
            BotRole::User => ("你", palette.selected, palette.border, palette.foreground),
            BotRole::Assistant => ("Bot", palette.surface, palette.border, palette.foreground),
            BotRole::Error => (
                "错误",
                palette.surface_muted,
                palette.danger,
                palette.danger,
            ),
        };

        let content_el: AnyElement = match msg.role {
            BotRole::Assistant => self
                .render_markdown_or_text(&format!("bot:{bot_id}:{}", msg.message_id), &msg.content),
            BotRole::User | BotRole::Error => div()
                .text_sm()
                .text_color(text_color)
                .child(msg.content.clone())
                .into_any_element(),
        };

        let mut card = div()
            .p_3()
            .rounded_md()
            .bg(bg)
            .border_1()
            .border_color(border_color)
            .flex()
            .flex_col()
            .min_w_0()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if msg.role == BotRole::Error {
                        palette.danger
                    } else {
                        palette.text_muted
                    })
                    .child(role_label),
            )
            .child(div().min_w_0().child(content_el));

        for proposal in &msg.proposals {
            card = card.child(self.render_proposal_card(bot_id, proposal, palette, cx));
        }

        card.into_any_element()
    }

    fn render_proposal_card(
        &self,
        bot_id: &str,
        proposal: &BotProposal,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pid = proposal.proposal_id.clone();
        let write_key = WriteKey::BotDecide {
            bot_id: bot_id.to_owned(),
            proposal_id: pid.clone(),
        };
        let write_status = self.state.writes.get(&write_key);

        match proposal.state {
            ProposalState::Pending => {
                let in_flight = write_status.is_some_and(WriteStatus::is_in_flight);
                let is_uncertain = write_status.is_some_and(WriteStatus::is_uncertain);

                let Some(inputs) = self.proposal_inputs.get(&pid) else {
                    return div()
                        .p_3()
                        .rounded_md()
                        .bg(palette.surface_muted)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.text_muted)
                        .child("正在初始化工单提案编辑区…")
                        .into_any_element();
                };

                let target_val = inputs.target_node.read(cx).value().to_string();
                let resolved = resolve_ticket_target(
                    (!target_val.trim().is_empty()).then_some(target_val.as_str()),
                    &self.state.nodes,
                    self.state.connected_node_id.as_deref(),
                );

                let mut agent_row = div().flex().flex_wrap().gap_1();
                for agent in ALLOWED_AGENTS {
                    let pid_agent = pid.clone();
                    let choice = agent.to_owned();
                    let active = inputs.agent == agent;
                    agent_row = agent_row.child(
                        Button::new(SharedString::from(format!("prop-agent-{pid}-{agent}")))
                            .label(agent)
                            .small()
                            .w_auto()
                            .selected(active)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(entry) = this.proposal_inputs.get_mut(&pid_agent) {
                                    entry.agent = choice.clone();
                                    cx.notify();
                                }
                            })),
                    );
                }

                let mut node_chips = div().flex().flex_wrap().gap_1();
                for node in &self.state.nodes {
                    let pid_node = pid.clone();
                    let nid = node.device_id.clone();
                    let chip_label = format!(
                        "{} · {}",
                        display_node_name(node),
                        if node.online { "在线" } else { "离线" }
                    );
                    node_chips = node_chips.child(
                        Button::new(SharedString::from(format!(
                            "prop-node-{pid}-{}",
                            node.device_id
                        )))
                        .label(chip_label)
                        .ghost()
                        .small()
                        .w_auto()
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if let Some(entry) = this.proposal_inputs.get(&pid_node) {
                                    entry
                                        .target_node
                                        .update(cx, |s, cx| s.set_value(nid.clone(), window, cx));
                                    cx.notify();
                                }
                            },
                        )),
                    );
                }

                let mut box_el = div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.foreground)
                                    .child("待确认工单提案（派发前可编辑）"),
                            )
                            .child(div().text_xs().text_color(palette.accent).child("未派发")),
                    )
                    .child(
                        self.labeled_field(
                            "工单标题",
                            Input::new(&inputs.title)
                                .aria_label("工单标题")
                                .into_any_element(),
                            palette,
                        ),
                    )
                    .child(self.labeled_field("执行代理", agent_row.into_any_element(), palette))
                    .child(
                        self.labeled_field(
                            "模型（可选）",
                            Input::new(&inputs.model)
                                .aria_label("模型")
                                .into_any_element(),
                            palette,
                        ),
                    )
                    .child(
                        self.labeled_field(
                            "目标节点",
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(Input::new(&inputs.target_node).aria_label("目标节点"))
                                .child(node_chips)
                                .into_any_element(),
                            palette,
                        ),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(palette.surface)
                            .border_1()
                            .border_color(if resolved.is_warning() {
                                palette.warning
                            } else {
                                palette.border
                            })
                            .text_xs()
                            .text_color(if resolved.is_warning() {
                                palette.warning
                            } else {
                                palette.success
                            })
                            .child(resolved.label()),
                    )
                    .child(
                        self.labeled_field(
                            "工作目录",
                            Input::new(&inputs.cwd)
                                .aria_label("工作目录")
                                .into_any_element(),
                            palette,
                        ),
                    )
                    .child(
                        self.labeled_field(
                            "任务提示词",
                            Textarea::new(&inputs.prompt)
                                .h(px(96.))
                                .aria_label("任务提示词")
                                .into_any_element(),
                            palette,
                        ),
                    );

                if let Some(err) = self.proposal_errors.get(&pid) {
                    box_el = box_el.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(palette.surface)
                            .border_1()
                            .border_color(palette.danger)
                            .text_xs()
                            .text_color(palette.danger)
                            .child(err.clone()),
                    );
                }

                if let Some(WriteStatus::Uncertain { message, .. }) = write_status {
                    let bot_reconcile = bot_id.to_owned();
                    box_el = box_el.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(palette.surface)
                            .border_1()
                            .border_color(palette.warning)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.warning)
                                    .child(format!(
                                        "提案操作结果未确认（{message}）。切勿盲目重复派发，请先刷新对账确认当前状态。"
                                    )),
                            )
                            .child(
                                Button::new(SharedString::from(format!("prop-reconcile-{pid}")))
                                    .label("刷新对账")
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send(
                                            Command::LoadBotThread {
                                                bot_id: bot_reconcile.clone(),
                                                before: None,
                                                limit: Some(50),
                                            },
                                            cx,
                                        );
                                    })),
                            ),
                    );
                } else if let Some(WriteStatus::Refused { message }) = write_status {
                    box_el = box_el.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(palette.surface)
                            .border_1()
                            .border_color(palette.danger)
                            .text_xs()
                            .text_color(palette.danger)
                            .child(format!("操作被节点拒绝：{message}")),
                    );
                }

                let bot_dispatch = bot_id.to_owned();
                let pid_dispatch = pid.clone();
                let bot_dismiss = bot_id.to_owned();
                let pid_dismiss = pid.clone();

                box_el
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new(SharedString::from(format!("prop-dismiss-{pid}")))
                                    .label("忽略提案")
                                    .ghost()
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected || in_flight || is_uncertain)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.decide_proposal(
                                            bot_dismiss.clone(),
                                            pid_dismiss.clone(),
                                            BotDecision::Dismiss,
                                            false,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("prop-dispatch-{pid}")))
                                    .label(if in_flight {
                                        "提交中…"
                                    } else {
                                        "确认并派发工单"
                                    })
                                    .primary()
                                    .small()
                                    .w_auto()
                                    .disabled(
                                        !self.state.connected
                                            || in_flight
                                            || is_uncertain
                                            || !resolved.can_dispatch(),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.decide_proposal(
                                            bot_dispatch.clone(),
                                            pid_dispatch.clone(),
                                            BotDecision::Dispatch,
                                            false,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            ProposalState::Dismissed => div()
                .p_3()
                .rounded_md()
                .bg(palette.surface_muted)
                .border_1()
                .border_color(palette.border)
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.muted)
                                .child(proposal.draft.title.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child("已忽略"),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.text_muted)
                        .child(format!("{} · {}", proposal.draft.agent, proposal.draft.cwd)),
                )
                .into_any_element(),
            ProposalState::Dispatching => {
                let bot_refresh = bot_id.to_owned();
                let tid_opt = proposal.ticket_id.clone();
                let resume = proposal
                    .decision_ref
                    .as_ref()
                    .map(|reference| BotDecideRequest {
                        bot_id: bot_id.to_owned(),
                        proposal_id: proposal.proposal_id.clone(),
                        call_ref: reference.clone(),
                        decision: BotDecision::Dispatch,
                        draft: Some(proposal.draft.clone()),
                    });
                let subtitle = match &tid_opt {
                    Some(tid) => format!(
                        "工单 {} 正在等待确认。继续派发会先检查目标设备，只在它未收到工单时补发。",
                        short_id(tid)
                    ),
                    None => "正在向目标节点派发工单，请勿重复提交。".into(),
                };
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.warning)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.foreground)
                                    .child(proposal.draft.title.clone()),
                            )
                            .child(div().text_xs().text_color(palette.warning).child(
                                if tid_opt.is_some() {
                                    "等待确认"
                                } else {
                                    "派发中"
                                },
                            )),
                    )
                    .child(div().text_xs().text_color(palette.warning).child(subtitle))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new(SharedString::from(format!(
                                    "prop-dispatching-sync-{pid}"
                                )))
                                .label("刷新状态")
                                .small()
                                .w_auto()
                                .disabled(!self.state.connected)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.send(
                                            Command::LoadBotThread {
                                                bot_id: bot_refresh.clone(),
                                                before: None,
                                                limit: Some(50),
                                            },
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .when_some(resume, |row, req| {
                                row.child(
                                    Button::new(SharedString::from(format!("prop-resume-{pid}")))
                                        .label("检查并继续派发")
                                        .small()
                                        .w_auto()
                                        .disabled(!self.state.connected)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.send(
                                                Command::DecideBotProposal {
                                                    req: req.clone(),
                                                    is_manual_retry: true,
                                                },
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    )
                    .into_any_element()
            }
            ProposalState::Linked => {
                if let Some(summary) = &proposal.ticket {
                    let tid = summary.ticket_id.clone();
                    let badge = ticket_badge_label(summary.state, summary.outcome);
                    let badge_color = match (summary.state, summary.outcome) {
                        (TicketState::Open, _) => palette.accent,
                        (TicketState::Finished, Some(TicketOutcome::Completed)) => palette.success,
                        (TicketState::Finished, Some(TicketOutcome::Failed))
                        | (TicketState::Finished, Some(TicketOutcome::Rejected))
                        | (TicketState::Cancelled, _) => palette.danger,
                        (TicketState::Finished, None) => palette.muted,
                    };
                    let cancel_busy = self
                        .state
                        .writes
                        .get(&WriteKey::TicketCancel(tid.clone()))
                        .is_some_and(WriteStatus::is_in_flight);

                    let mut card = div()
                        .p_3()
                        .rounded_md()
                        .bg(palette.surface_muted)
                        .border_1()
                        .border_color(palette.border)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.foreground)
                                        .child(summary.title.clone()),
                                )
                                .child(div().text_xs().text_color(badge_color).child(badge)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(format!(
                                    "工单 {} · {} · 节点 {} · {}",
                                    short_id(&tid),
                                    summary.agent,
                                    short_id(&summary.target_node),
                                    summary.cwd
                                )),
                        );

                    if let Some(reason) = &summary.failure_reason {
                        card = card.child(
                            div()
                                .text_xs()
                                .text_color(palette.danger)
                                .child(format!("失败原因：{reason}")),
                        );
                    }
                    if let Some(reason) = &summary.cancel_reason {
                        card = card.child(
                            div()
                                .text_xs()
                                .text_color(palette.muted)
                                .child(format!("取消原因：{reason}")),
                        );
                    }
                    if let Some(detail) = self.state.ticket_details.get(&tid)
                        && !detail.result_text.trim().is_empty()
                    {
                        let snippet: String = detail.result_text.chars().take(280).collect();
                        card = card.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(palette.surface)
                                .border_1()
                                .border_color(palette.border)
                                .text_xs()
                                .text_color(palette.foreground)
                                .child(snippet),
                        );
                    }

                    let tid_detail = tid.clone();
                    let tid_logs = tid.clone();
                    let tid_cancel = tid.clone();
                    let tid_retry = tid.clone();

                    let mut actions = div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new(SharedString::from(format!("linked-detail-{pid}")))
                                .label("查看详情")
                                .small()
                                .w_auto()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_ticket_detail(tid_detail.clone(), cx);
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("linked-logs-{pid}")))
                                .label("拉取日志")
                                .ghost()
                                .small()
                                .w_auto()
                                .disabled(!self.state.connected)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_ticket_logs(tid_logs.clone(), cx);
                                })),
                        );

                    if summary.state == TicketState::Open {
                        actions = actions.child(
                            Button::new(SharedString::from(format!("linked-cancel-{pid}")))
                                .label(if cancel_busy {
                                    "取消中…"
                                } else {
                                    "取消工单"
                                })
                                .danger()
                                .small()
                                .w_auto()
                                .disabled(!self.state.connected || cancel_busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.send(
                                        Command::CancelTicket {
                                            ticket_id: tid_cancel.clone(),
                                            reason: Some("cancelled from desktop".into()),
                                        },
                                        cx,
                                    );
                                })),
                        );
                    } else if can_retry_ticket(summary.state) {
                        actions = actions.child(
                            Button::new(SharedString::from(format!("linked-retry-{pid}")))
                                .label("重试为新工单")
                                .small()
                                .w_auto()
                                .disabled(!self.state.connected)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.request_ticket_retry(tid_retry.clone(), window, cx);
                                })),
                        );
                    }

                    card.child(actions).into_any_element()
                } else {
                    // ticket_id present without authoritative TicketSummary: awaiting reconciliation!
                    let bot_refresh = bot_id.to_owned();
                    let tid = proposal.ticket_id.clone().unwrap_or_default();
                    let tid_open = tid.clone();
                    let tid_sync = tid.clone();
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(palette.surface_muted)
                        .border_1()
                        .border_color(palette.warning)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.foreground)
                                        .child(proposal.draft.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.warning)
                                        .child("等待对账"),
                                ),
                        )
                        .child(div().text_xs().text_color(palette.warning).child(format!(
                            "已关联工单 {}，但目标节点尚未同步权威状态摘要。请勿盲目重复派发。",
                            short_id(&tid)
                        )))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "reconcile-linked-{pid}"
                                    )))
                                    .label("刷新对账")
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send(
                                            Command::LoadBotThread {
                                                bot_id: bot_refresh.clone(),
                                                before: None,
                                                limit: Some(50),
                                            },
                                            cx,
                                        );
                                        if !tid_sync.is_empty() {
                                            this.send(Command::SelectTicket(tid_sync.clone()), cx);
                                        }
                                    })),
                                )
                                .children((!tid_open.is_empty()).then(|| {
                                    Button::new(SharedString::from(format!(
                                        "open-unreconciled-{pid}"
                                    )))
                                    .label("查看工单详情")
                                    .ghost()
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_ticket_detail(tid_open.clone(), cx);
                                    }))
                                })),
                        )
                        .into_any_element()
                }
            }
        }
    }

    fn render_bot_composer(
        &self,
        bot_id: &str,
        thread: Option<&BotThread>,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let write_key = WriteKey::BotSend(bot_id.to_owned());
        let write_status = self.state.writes.get(&write_key);
        let in_flight = write_status.is_some_and(WriteStatus::is_in_flight);
        let is_uncertain = write_status.is_some_and(WriteStatus::is_uncertain);
        let empty = self.composer.read(cx).value().trim().is_empty();
        let reply_pending = thread.is_some_and(|t| t.pending.is_some());

        let mut dock = div()
            .p_3()
            .border_t_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .flex()
            .flex_col()
            .gap_2();

        if let Some(WriteStatus::Uncertain { message, .. }) = write_status {
            let bot_refresh = bot_id.to_owned();
            let bot_discard = bot_id.to_owned();
            let clear_key = write_key.clone();
            dock = dock.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.warning)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.warning)
                            .child(format!(
                                "上次发送结果未确认（{message}）。草稿与原 call_ref 已保留，系统不会自动重发；请先刷新确认消息是否已送达。"
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("bot-send-reconcile")
                                    .label("刷新确认")
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send(
                                            Command::LoadBotThread {
                                                bot_id: bot_refresh.clone(),
                                                before: None,
                                                limit: Some(50),
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("bot-send-manual-retry")
                                    .label("使用原 call_ref 重发")
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected || in_flight || empty)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_composer(BotIntent::Chat, true, cx);
                                    })),
                            )
                            .child(
                                Button::new("bot-send-discard-uncertain")
                                    .label("解除锁定（保留草稿）")
                                    .ghost()
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let scope = this.state.network_scope_key();
                                        this.drafts.mark_refused(
                                            &scope,
                                            &ChatTarget::Bot(bot_discard.clone()),
                                        );
                                        this.send(Command::ClearWriteState(clear_key.clone()), cx);
                                    })),
                            ),
                    ),
            );
        } else if let Some(WriteStatus::Refused { message }) = write_status {
            dock = dock.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.danger)
                    .text_xs()
                    .text_color(palette.danger)
                    .child(format!("发送失败（草稿已保留）：{message}")),
            );
        }

        dock = dock
            .child(
                Textarea::new(&self.composer)
                    .min_h(px(76.))
                    .aria_label("输入对话消息"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(if in_flight {
                                "正在提交消息…"
                            } else if reply_pending {
                                "等待 Bot 回复中"
                            } else if !self.state.connected {
                                "离线（草稿仅暂存于本机）"
                            } else {
                                "Enter 发送对话 · Shift+Enter 换行"
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("composer-send-ticket-draft")
                                    .label("生成工单草稿")
                                    .small()
                                    .w_auto()
                                    .disabled(
                                        !self.state.connected || in_flight || is_uncertain || empty,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_composer(BotIntent::Ticket, false, cx);
                                    })),
                            )
                            .child(
                                Button::new("composer-send-chat")
                                    .label(if in_flight { "发送中…" } else { "发送" })
                                    .primary()
                                    .small()
                                    .w_auto()
                                    .disabled(
                                        !self.state.connected || in_flight || is_uncertain || empty,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_composer(BotIntent::Chat, false, cx);
                                    })),
                            ),
                    ),
            );

        dock.into_any_element()
    }

    fn render_local_assistant_pane(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let has_key = !self.state.assistant_config.api_key.trim().is_empty();
        let empty = self.composer.read(cx).value().trim().is_empty();

        let header = div()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .flex()
            .flex_row()
            .justify_between()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child("本机私密助手（仅当前客户端）"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(format!(
                                "直连自定义 API · 模型 {} · API Key {}",
                                self.state.assistant_config.api_model,
                                if has_key {
                                    "已载入当前内存"
                                } else {
                                    "未填写"
                                }
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("local-toggle-config")
                            .label(if self.local_config_open {
                                "收起接口配置"
                            } else {
                                "接口与密钥"
                            })
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.local_config_open = !this.local_config_open;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("local-clear-chat")
                            .label("清空本机记录")
                            .ghost()
                            .small()
                            .w_auto()
                            .disabled(self.state.chat_busy || self.state.chat_messages.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send(Command::ClearLocalChat, cx);
                            })),
                    ),
            );

        let mut body = div().flex().flex_col().gap_3().p_4().child(
            div()
                .p_3()
                .rounded_md()
                .bg(palette.surface_muted)
                .border_1()
                .border_color(palette.border)
                .text_xs()
                .text_color(palette.muted)
                .child("隐私边界：本模式独立于个人网络 Bot。对话记录仅存于本机客户端目录，API Key 仅保存在当前进程内存，退出即清除，绝不落盘或同步到任何节点。"),
        );

        if self.local_config_open || !has_key {
            body = body.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        self.labeled_field(
                            "Base URL",
                            Input::new(&self.local_base_url_input)
                                .aria_label("Base URL")
                                .into_any_element(),
                            palette,
                        ),
                    )
                    .child(
                        self.labeled_field(
                            "模型",
                            Input::new(&self.local_model_input)
                                .aria_label("本机助手模型")
                                .into_any_element(),
                            palette,
                        ),
                    )
                    .child(
                        self.labeled_field(
                            "API Key（仅当前内存，不落盘不同步）",
                            Input::new(&self.local_api_key_input)
                                .aria_label("API Key")
                                .into_any_element(),
                            palette,
                        ),
                    )
                    .child(
                        div().flex().justify_end().child(
                            Button::new("local-save-config")
                                .label("应用配置")
                                .primary()
                                .small()
                                .w_auto()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_local_assistant_config(cx);
                                    this.local_config_open = false;
                                })),
                        ),
                    ),
            );
        }

        if let Some(err) = &self.state.chat_error {
            body = body.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.danger)
                    .text_xs()
                    .text_color(palette.danger)
                    .child(format!("发送失败（输入草稿已保留）：{err}")),
            );
        }

        if self.state.chat_messages.is_empty() {
            body = body.child(
                div()
                    .p_4()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child("暂无本机私密对话。填写上方 API Key 并应用后即可直接对话。"),
            );
        } else {
            for (index, msg) in self.state.chat_messages.iter().enumerate() {
                let is_user = msg.role == "user";
                let content_el: AnyElement = if is_user {
                    div()
                        .text_sm()
                        .text_color(palette.foreground)
                        .child(msg.content.clone())
                        .into_any_element()
                } else {
                    self.render_markdown_or_text(&format!("local:{index}"), &msg.content)
                };
                body = body.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(if is_user {
                            palette.selected
                        } else {
                            palette.surface
                        })
                        .border_1()
                        .border_color(palette.border)
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(if is_user { "你" } else { "本机助手" }),
                        )
                        .child(div().min_w_0().child(content_el)),
                );
            }
        }

        let footer = div()
            .p_3()
            .border_t_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Textarea::new(&self.composer)
                    .min_h(px(76.))
                    .aria_label("输入本机私密助手消息"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().text_color(palette.text_muted).child(
                        if self.state.chat_busy {
                            "正在请求本机直连 API…"
                        } else {
                            "仅本机生效 · Enter 发送 · Shift+Enter 换行"
                        },
                    ))
                    .child(
                        Button::new("local-send-btn")
                            .label(if self.state.chat_busy {
                                "等待回复…"
                            } else {
                                "发送"
                            })
                            .primary()
                            .small()
                            .w_auto()
                            .disabled(self.state.chat_busy || empty)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.submit_composer(BotIntent::Chat, false, cx);
                            })),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(body))
            .child(footer)
            .into_any_element()
    }

    pub(crate) fn labeled_field(
        &self,
        label: &'static str,
        control: AnyElement,
        palette: Palette,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.muted)
                    .child(label),
            )
            .child(control)
            .into_any_element()
    }
}
