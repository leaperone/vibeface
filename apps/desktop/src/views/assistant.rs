//! Chat surface for Vibeface Desktop (GPUI):
//! - Persistent shared Bots per personal network (multi-Bot picker, create/update profile,
//!   paginated conversation thread, editable ticket proposals with explicit confirmation/dismissal,
//!   reconciliation-safe linked ticket cards, real composer with Chat & Ticket Draft intents).
//! - Per-Bot opt-in local HTTPS OpenAI API fallback when disconnected/unavailable (in-memory API
//!   key scoped by network/device/bot, chat-only with no tools, once-only reconnect import via
//!   `bot_import_turn` / `bot_import_status`).
use crate::{
    app::{BotEditorMode, Desktop},
    theme::Palette,
    ui::{
        BotDirectState, ChatTarget, DirectFallbackMode, PendingDirectTurn, Route, WriteKey,
        WriteStatus,
    },
    views::{
        backend::Command,
        bots_state::{
            ALLOWED_AGENTS, ProposalDependencyInfo, automate_eligibility, can_retry_ticket,
            collect_bot_work_candidates, display_node_name, execution_target_capabilities,
            format_proposal_dependencies, latest_bot_profile, normalize_optional,
            proposal_dependencies_info, proposal_has_unsubmitted_edits, resolve_ticket_target,
            short_id, ticket_badge_label, visible_pending_direct_turns,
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
    BotThread, BotWork, ProposalState, TicketOutcome, TicketState,
};

impl Desktop {
    pub(crate) fn render_chat_view(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let rail = self.render_chat_rail(palette, cx);
        let main = match (&self.bot_editor_mode, self.effective_chat_target()) {
            (BotEditorMode::Create, _) => self.render_bot_editor_panel(None, palette, cx),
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
        let is_creating = matches!(self.bot_editor_mode, BotEditorMode::Create);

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
                            .label(
                                if self
                                    .state
                                    .writes
                                    .get(&WriteKey::BotCreate)
                                    .is_some_and(WriteStatus::is_uncertain)
                                {
                                    "新建未确认"
                                } else {
                                    "新建 Bot"
                                },
                            )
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
                    .child(if self.state.bots.is_empty() {
                        "未连接个人网络，暂无法读取 Bot。"
                    } else {
                        "离线模式：展示上次同步的 Bot，可在对应 Bot 内启用本机 API。"
                    }),
            );
        }

        if self.state.connected && self.state.bots_loading && self.state.bots.is_empty() {
            bot_list = bot_list.child(
                div()
                    .px_2()
                    .py_2()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("正在加载个人网络 Bot…"),
            );
        } else if self.state.connected
            && let Some(err) = &self.state.bots_error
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
        } else if self.state.connected && self.state.bots.is_empty() {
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
                let direct_state = self.state.bot_direct.get(&bot.bot_id);
                let has_pending_import = direct_state.is_some_and(|d| !d.pending_turns.is_empty());
                let using_direct = self.state.use_direct_for(&bot.bot_id);
                let has_uncertain = self.state.writes.iter().any(|(key, status)| {
                    status.is_uncertain()
                        && match key {
                            WriteKey::BotSend(id)
                            | WriteKey::BotUpdate(id)
                            | WriteKey::BotDecide { bot_id: id, .. } => id == &bot.bot_id,
                            _ => false,
                        }
                });
                let subtitle = if !bot.project.trim().is_empty() {
                    format!("{} · {}", bot.agent, bot.project)
                } else if let Some(model) = &bot.model {
                    format!("{} · {}", bot.agent, model)
                } else {
                    bot.agent.clone()
                };
                let status_tag = if has_uncertain {
                    Some(("未确认", palette.warning))
                } else if has_pending_import {
                    Some(("待同步", palette.warning))
                } else if using_direct {
                    Some(("本机 API", palette.accent))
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
                            .child("每个 Bot 在个人网络内保持一条持续对话线程；离线或节点不可用时，可在对应 Bot 内授权本机 HTTPS API Key 继续聊天并在重连后同步。"),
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
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_bot_agent(choice.clone(), window, cx);
                    })),
            );
        }

        let bot_target_val = self.bot_target_node_input.read(cx).value().to_string();
        let bot_cwd_val = self.bot_cwd_input.read(cx).value().to_string();
        let bot_projects = execution_target_capabilities(
            &self.state.nodes,
            normalize_optional(&bot_target_val).as_deref(),
        )
        .projects;

        let mut node_chips = div().flex().flex_wrap().gap_1().items_center().child(
            Button::new("bot-node-clear")
                .label("留空（默认当前连接节点）")
                .ghost()
                .small()
                .w_auto()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.select_bot_target_node(None, window, cx);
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
                .selected(bot_target_val.trim() == node.device_id.as_str())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_bot_target_node(Some(nid.clone()), window, cx);
                })),
            );
        }

        let mut bot_project_chips = div().flex().flex_wrap().gap_1().items_center();
        if !bot_projects.is_empty() {
            bot_project_chips = bot_project_chips.child(
                div()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("节点项目："),
            );
            for (idx, path) in bot_projects.iter().enumerate() {
                let picked = path.clone();
                bot_project_chips = bot_project_chips.child(
                    Button::new(SharedString::from(format!("bot-project-pick-{idx}")))
                        .label(path.clone())
                        .ghost()
                        .small()
                        .w_auto()
                        .selected(bot_cwd_val.trim() == path.as_str())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.bot_cwd_input
                                .update(cx, |s, cx| s.set_value(picked.clone(), window, cx));
                            cx.notify();
                        })),
                );
            }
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

        if let Some(status) = write_status
            && let Some(banner) = self.render_uncertain_write_banner(
                "bot-form",
                write_key.clone(),
                status,
                palette,
                cx,
            )
        {
            form = form.child(banner);
        }

        if !is_uncertain {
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
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(Input::new(&self.bot_cwd_input).aria_label("默认工作目录"))
                            .when(!bot_projects.is_empty(), |col| col.child(bot_project_chips))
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
                            .child(
                                Input::new(&self.bot_target_node_input).aria_label("默认执行节点"),
                            )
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
                                    this.submit_bot_form(cx);
                                })),
                        ),
                );
        }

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
        let direct_state = self.state.bot_direct.get(bot_id);
        let is_direct_panel_open =
            self.local_config_open && self.local_config_bot_id.as_deref() == Some(bot_id);
        let use_direct = self.state.use_direct_for(bot_id);

        let bot_for_edit = bot.clone();
        let direct_bot_id = bot.bot_id.clone();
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
                        Button::new("bot-header-direct")
                            .label(if is_direct_panel_open {
                                "收起直连"
                            } else if direct_state.is_some_and(BotDirectState::is_authorized) {
                                "本机 API（已授权）"
                            } else {
                                "本机 API"
                            })
                            .small()
                            .w_auto()
                            .selected(is_direct_panel_open || use_direct)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.toggle_bot_direct_panel(&direct_bot_id, window, cx);
                            })),
                    )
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
                    .child(if use_direct {
                        "当前由本机 API 回复，重连后同步聊天。"
                    } else {
                        "节点离线，可在右上角配置本机 API 继续聊。"
                    }),
            );
        }

        if is_direct_panel_open {
            body = body.child(self.render_bot_direct_panel(&bot, direct_state, palette, cx));
        }

        if let Some(err) = direct_state.and_then(|d| d.error.as_ref()) {
            body = body.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.danger)
                    .text_xs()
                    .text_color(palette.danger)
                    .child(format!("本机 API 发送失败（草稿已保留）：{err}")),
            );
        }

        if let Some(direct) = direct_state
            && (!direct.pending_turns.is_empty() || direct.sync_error.is_some())
        {
            let sync_bot_id = bot.bot_id.clone();
            let summary = if direct.unsaved {
                "回复尚未保存，请检查本机存储空间。".to_owned()
            } else if direct.pending_turns.is_empty() {
                "本机同步状态".to_owned()
            } else {
                format!("有 {} 轮对话待同步", direct.pending_turns.len())
            };
            let mut sync_card = div()
                .p_3()
                .rounded_md()
                .bg(palette.surface_muted)
                .border_1()
                .border_color(if direct.sync_error.is_some() {
                    palette.danger
                } else {
                    palette.warning
                })
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if direct.sync_error.is_some() {
                                    palette.danger
                                } else {
                                    palette.warning
                                })
                                .child(summary),
                        )
                        .when_some(direct.sync_error.clone(), |col, err| {
                            col.child(div().text_xs().text_color(palette.danger).child(err))
                        }),
                );
            if direct.unsaved || (self.state.connected && !direct.pending_turns.is_empty()) {
                sync_card = sync_card.child(
                    Button::new("bot-direct-sync-now")
                        .label(if direct.unsaved {
                            "重试保存"
                        } else if direct.syncing {
                            "同步中…"
                        } else {
                            "立即同步"
                        })
                        .small()
                        .w_auto()
                        .disabled(direct.syncing)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.send(
                                Command::SyncBotDirectTurns {
                                    bot_id: sync_bot_id.clone(),
                                },
                                cx,
                            );
                        })),
                );
            }
            body = body.child(sync_card);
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

            let pending_turns = direct_state
                .map(|d| d.pending_turns.as_slice())
                .unwrap_or(&[]);
            let visible_pending = visible_pending_direct_turns(&thread.messages, pending_turns);

            if thread.messages.is_empty() && visible_pending.is_empty() {
                body = body.child(
                    div()
                        .p_4()
                        .rounded_md()
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .text_sm()
                        .text_color(palette.text_muted)
                        .child("暂无对话记录。在下方输入消息即可开始对话，或点击「生成工单草稿」，由模型结合对话起草可审核的任务提案。"),
                );
            } else {
                for msg in &thread.messages {
                    body = body.child(self.render_bot_message(&bot.bot_id, msg, palette, cx));
                }
                for turn in visible_pending {
                    body = body.child(self.render_pending_direct_turn(&bot.bot_id, turn, palette));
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
        } else if let Some(direct) = direct_state
            && !direct.pending_turns.is_empty()
        {
            for turn in &direct.pending_turns {
                body = body.child(self.render_pending_direct_turn(&bot.bot_id, turn, palette));
            }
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

        let total_proposals = msg.proposals.len();
        for (idx, proposal) in msg.proposals.iter().enumerate() {
            let deps = proposal_dependencies_info(&msg.proposals, idx);
            card = card.child(self.render_proposal_card(
                bot_id,
                proposal,
                idx,
                total_proposals,
                &deps,
                palette,
                cx,
            ));
        }

        card.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_proposal_card(
        &self,
        bot_id: &str,
        proposal: &BotProposal,
        proposal_index: usize,
        total_proposals: usize,
        deps: &[ProposalDependencyInfo],
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pid = proposal.proposal_id.clone();
        let write_key = WriteKey::BotDecide {
            bot_id: bot_id.to_owned(),
            proposal_id: pid.clone(),
        };
        let write_status = self.state.writes.get(&write_key);
        let step_prefix = if total_proposals > 1 {
            format!(
                "第 {} 步 / 共 {} 步 · ",
                proposal_index + 1,
                total_proposals
            )
        } else {
            String::new()
        };
        let dep_banner = format_proposal_dependencies(deps);
        let deps_satisfied = deps.iter().all(|d| d.satisfied);
        let live = self.state.live_bot_thread(bot_id).is_some();
        let or = |value: &str, fallback: &'static str| {
            if value.trim().is_empty() {
                fallback.to_owned()
            } else {
                value.to_owned()
            }
        };
        let quiet_card = |title: String, badge: &'static str, lines: Vec<String>| {
            div()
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
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.foreground)
                                .child(title),
                        )
                        .child(div().text_xs().text_color(palette.accent).child(badge)),
                )
                .children(
                    lines
                        .into_iter()
                        .map(|line| div().text_xs().text_color(palette.text_muted).child(line)),
                )
                .into_any_element()
        };

        if live && self.state.settling_dispatches.contains(&pid) {
            return quiet_card(
                format!("{step_prefix}{}", or(&proposal.draft.title, "任务工单")),
                "派发中…",
                vec!["正在派发并同步工单，稍后会自动更新。".into()],
            );
        }
        if !live
            && proposal.state == ProposalState::Pending
            && !write_status.is_some_and(WriteStatus::is_uncertain)
        {
            let draft = &proposal.draft;
            let mut lines = vec![
                or(&draft.title, "未填写标题"),
                or(&draft.prompt, "未填写任务说明"),
                format!(
                    "代理：{} · 模型：{} · 目录：{}",
                    or(&draft.agent, "未选择"),
                    or(draft.model.as_deref().unwrap_or_default(), "节点默认"),
                    or(&draft.cwd, "未填写"),
                ),
            ];
            lines.extend(dep_banner);
            lines.push("重新连接后可以处理这张草稿。".into());
            return quiet_card(format!("{step_prefix}待确认工单草稿"), "待确认", lines);
        }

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

                let title_val = inputs.title.read(cx).value().to_string();
                let prompt_val = inputs.prompt.read(cx).value().to_string();
                let cwd_val = inputs.cwd.read(cx).value().to_string();
                let target_val = inputs.target_node.read(cx).value().to_string();
                let model_val = inputs.model.read(cx).value().to_string();
                let is_edited = proposal_has_unsubmitted_edits(
                    &proposal.draft,
                    &title_val,
                    &prompt_val,
                    &cwd_val,
                    &target_val,
                    &inputs.agent,
                    &model_val,
                );
                let resolved = resolve_ticket_target(
                    (!target_val.trim().is_empty()).then_some(target_val.as_str()),
                    &self.state.nodes,
                    self.state.connected_node_id.as_deref(),
                );
                let prop_projects =
                    execution_target_capabilities(&self.state.nodes, resolved.node_id()).projects;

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
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_proposal_agent(&pid_agent, choice.clone(), window, cx);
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
                        .selected(target_val.trim() == node.device_id.as_str())
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.select_proposal_target_node(
                                    &pid_node,
                                    Some(nid.clone()),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    );
                }

                let mut prop_project_chips = div().flex().flex_wrap().gap_1().items_center();
                if !prop_projects.is_empty() {
                    prop_project_chips = prop_project_chips.child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child("节点项目："),
                    );
                    for (idx, path) in prop_projects.iter().enumerate() {
                        let pid_proj = pid.clone();
                        let picked = path.clone();
                        prop_project_chips = prop_project_chips.child(
                            Button::new(SharedString::from(format!("prop-project-{pid}-{idx}")))
                                .label(path.clone())
                                .ghost()
                                .small()
                                .w_auto()
                                .selected(cwd_val.trim() == path.as_str())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if let Some(entry) = this.proposal_inputs.get(&pid_proj) {
                                        entry.cwd.update(cx, |s, cx| {
                                            s.set_value(picked.clone(), window, cx)
                                        });
                                        cx.notify();
                                    }
                                })),
                        );
                    }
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
                                    .child(if is_uncertain {
                                        format!("{step_prefix}待确认工单提案（已冻结，等待对账）")
                                    } else {
                                        format!("{step_prefix}待确认工单提案（派发前可编辑）")
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if is_uncertain || is_edited {
                                        palette.warning
                                    } else {
                                        palette.accent
                                    })
                                    .child(if is_uncertain {
                                        "结果未确认"
                                    } else if is_edited {
                                        "有未提交修改"
                                    } else {
                                        "未派发"
                                    }),
                            ),
                    );

                if let Some(dep_text) = &dep_banner {
                    box_el = box_el.child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(palette.surface)
                            .border_1()
                            .border_color(if deps_satisfied {
                                palette.border
                            } else {
                                palette.warning
                            })
                            .text_xs()
                            .text_color(if deps_satisfied {
                                palette.success
                            } else {
                                palette.warning
                            })
                            .child(dep_text.clone()),
                    );
                }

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

                if let Some(status) = write_status
                    && let Some(banner) = self.render_uncertain_write_banner(
                        &format!("prop-{pid}"),
                        write_key.clone(),
                        status,
                        palette,
                        cx,
                    )
                {
                    box_el = box_el.child(banner);
                }

                if is_uncertain {
                    return box_el.into_any_element();
                }

                box_el = box_el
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
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(Input::new(&inputs.cwd).aria_label("工作目录"))
                                .when(!prop_projects.is_empty(), |col| {
                                    col.child(prop_project_chips)
                                })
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

                let bot_dispatch = bot_id.to_owned();
                let pid_dispatch = pid.clone();
                let bot_dismiss = bot_id.to_owned();
                let pid_dismiss = pid.clone();
                let pid_revert = pid.clone();
                let draft_revert = proposal.draft.clone();

                let mut pending_actions = div().flex().flex_wrap().justify_end().gap_2();
                if is_edited && !in_flight && !is_uncertain {
                    pending_actions = pending_actions.child(
                        Button::new(SharedString::from(format!("prop-revert-{pid}")))
                            .label("还原修改")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.revert_proposal_edits(&pid_revert, &draft_revert, window, cx);
                            })),
                    );
                }

                box_el
                    .child(
                        pending_actions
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
                                .child(format!("{step_prefix}{}", proposal.draft.title)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child("已忽略"),
                        ),
                )
                .when_some(dep_banner, |col, dep_text| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(dep_text),
                    )
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.text_muted)
                        .child(format!("{} · {}", proposal.draft.agent, proposal.draft.cwd)),
                )
                .into_any_element(),
            ProposalState::Dispatching => {
                let in_flight = write_status.is_some_and(WriteStatus::is_in_flight);
                let is_uncertain = write_status.is_some_and(WriteStatus::is_uncertain);
                let bot_refresh = bot_id.to_owned();
                let tid_opt = proposal.ticket_id.clone();
                let resume = (!is_uncertain)
                    .then(|| {
                        proposal
                            .decision_ref
                            .as_ref()
                            .map(|reference| BotDecideRequest {
                                bot_id: bot_id.to_owned(),
                                proposal_id: proposal.proposal_id.clone(),
                                call_ref: reference.clone(),
                                decision: BotDecision::Dispatch,
                                draft: Some(proposal.draft.clone()),
                            })
                    })
                    .flatten();
                let subtitle = match &tid_opt {
                    Some(tid) => format!(
                        "工单 {} 正在等待确认。继续派发会先检查目标设备，只在它未收到工单时补发。",
                        short_id(tid)
                    ),
                    None => "正在向目标节点派发工单，请勿重复提交。".into(),
                };
                let mut card = div()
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
                                    .child(format!("{step_prefix}{}", proposal.draft.title)),
                            )
                            .child(div().text_xs().text_color(palette.warning).child(
                                if tid_opt.is_some() {
                                    "等待确认"
                                } else {
                                    "派发中"
                                },
                            )),
                    )
                    .when_some(dep_banner, |col, dep_text| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(dep_text),
                        )
                    })
                    .child(div().text_xs().text_color(palette.warning).child(subtitle));

                if let Some(status) = write_status
                    && let Some(banner) = self.render_uncertain_write_banner(
                        &format!("prop-dispatching-{pid}"),
                        write_key.clone(),
                        status,
                        palette,
                        cx,
                    )
                {
                    card = card.child(banner);
                }

                card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new(SharedString::from(format!("prop-dispatching-sync-{pid}")))
                                .label("刷新状态")
                                .small()
                                .w_auto()
                                .disabled(!live)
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
                        .when_some(resume, |row, req| {
                            row.child(
                                Button::new(SharedString::from(format!("prop-resume-{pid}")))
                                    .label(if in_flight {
                                        "检查中…"
                                    } else {
                                        "检查并继续派发"
                                    })
                                    .small()
                                    .w_auto()
                                    .disabled(!live || in_flight)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.resume_dispatching_proposal(req.clone(), cx);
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
                                        .child(format!("{step_prefix}{}", summary.title)),
                                )
                                .child(div().text_xs().text_color(badge_color).child(badge)),
                        )
                        .when_some(dep_banner.clone(), |col, dep_text| {
                            col.child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_muted)
                                    .child(dep_text),
                            )
                        })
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
                                .disabled(!live)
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
                                .disabled(!live)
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
                                .disabled(!live || cancel_busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.cancel_ticket(
                                        tid_cancel.clone(),
                                        Some("cancelled from desktop".into()),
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
                                .disabled(!live)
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
                                        .child(format!("{step_prefix}{}", proposal.draft.title)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.warning)
                                        .child("等待对账"),
                                ),
                        )
                        .when_some(dep_banner, |col, dep_text| {
                            col.child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_muted)
                                    .child(dep_text),
                            )
                        })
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
                                    .disabled(!live)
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
                                    .disabled(!live)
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

    fn render_pending_direct_turn(
        &self,
        bot_id: &str,
        turn: &PendingDirectTurn,
        palette: Palette,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.selected)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_muted)
                            .child("你（本机 API · 待同步）"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.foreground)
                            .child(turn.content.clone()),
                    ),
            )
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent)
                            .child("Bot（本机 API · 待同步）"),
                    )
                    .child(div().min_w_0().child(self.render_markdown_or_text(
                        &format!("direct:{bot_id}:{}", turn.call_ref),
                        &turn.reply,
                    ))),
            )
            .into_any_element()
    }

    fn render_bot_direct_panel(
        &self,
        bot: &BotProfile,
        direct: Option<&BotDirectState>,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_authorized = direct.is_some_and(BotDirectState::is_authorized);
        let bot_id_mode_offline = bot.bot_id.clone();
        let bot_id_mode_now = bot.bot_id.clone();
        let bot_id_clear = bot.bot_id.clone();
        let bot_id_auth = bot.bot_id.clone();

        let mut panel = div()
            .p_4()
            .rounded_md()
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .flex()
            .flex_col()
            .gap_3()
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
                            .child("回复方式"),
                    )
                    .child(
                        Button::new("bot-direct-close")
                            .label("收起")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.local_config_open = false;
                                this.local_config_error = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.border)
                    .text_xs()
                    .text_color(palette.muted)
                    .child("授权后，此 Bot 可将名称、指令、记忆、项目背景与最近对话发给所填服务。问答在重连后同步。密钥只留在内存，退出后清除。"),
            );

        if let Some(endpoint) = direct.and_then(|d| d.endpoint.as_ref())
            && is_authorized
        {
            panel = panel.child(div().text_xs().text_color(palette.success).child(format!(
                "已授权内存密钥 · {} · 模型 {}",
                endpoint.api_base_url, endpoint.api_model
            )));
        }

        if let Some(err) = &self.local_config_error {
            panel = panel.child(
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

        let mode_row = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("bot-direct-mode-disconnected")
                    .label("自动")
                    .small()
                    .w_auto()
                    .selected(self.local_fallback_mode == DirectFallbackMode::WhenDisconnected)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_bot_direct_mode(
                            bot_id_mode_offline.clone(),
                            DirectFallbackMode::WhenDisconnected,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new("bot-direct-mode-prefer")
                    .label("始终直连")
                    .small()
                    .w_auto()
                    .selected(self.local_fallback_mode == DirectFallbackMode::PreferDirect)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_bot_direct_mode(
                            bot_id_mode_now.clone(),
                            DirectFallbackMode::PreferDirect,
                            cx,
                        );
                    })),
            );

        let mut actions = div().flex().flex_wrap().justify_end().gap_2();
        if is_authorized {
            actions = actions.child(
                Button::new("bot-direct-clear-key")
                    .label("清除密钥并停用")
                    .danger()
                    .small()
                    .w_auto()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.clear_bot_direct_key(bot_id_clear.clone(), cx);
                    })),
            );
        }
        actions = actions.child(
            Button::new("bot-direct-authorize")
                .label(if is_authorized {
                    "更新授权"
                } else {
                    "授权并启用"
                })
                .primary()
                .small()
                .w_auto()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.authorize_bot_direct(bot_id_auth.clone(), cx);
                })),
        );

        panel
            .child(
                self.labeled_field(
                    "HTTPS Base URL（仅允许 https://）",
                    Input::new(&self.local_base_url_input)
                        .aria_label("HTTPS Base URL")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(
                self.labeled_field(
                    "模型",
                    Input::new(&self.local_model_input)
                        .aria_label("直连模型")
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
            .child(self.labeled_field("触发时机", mode_row.into_any_element(), palette))
            .child(actions)
            .into_any_element()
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
        let direct_state = self.state.bot_direct.get(bot_id);
        let use_direct = self.state.use_direct_for(bot_id);
        let direct_busy = direct_state.is_some_and(|d| d.busy);

        let mut dock = div()
            .p_3()
            .border_t_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .flex()
            .flex_col()
            .gap_2();

        if let Some(status) = write_status
            && let Some(banner) = self.render_uncertain_write_banner(
                &format!("bot-send-{bot_id}"),
                write_key.clone(),
                status,
                palette,
                cx,
            )
        {
            dock = dock.child(banner);
        }

        let changed = self.drafts.destination_changed(&self.state, bot_id);
        if changed && !is_uncertain && !in_flight && !direct_busy {
            let id = bot_id.to_owned();
            let destination = self.state.direct_destination(bot_id).map_or_else(
                || "节点".to_owned(),
                |d| format!("{} · {}", d.api_base_url, d.api_model),
            );
            dock = dock.child(
                Button::new("confirm-chat-destination")
                    .label(format!("确认草稿改发至 {destination}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.drafts.set_destination(
                            &this.state.network_scope_key(),
                            &id,
                            this.state.direct_destination(&id).cloned(),
                        );
                        cx.notify();
                    })),
            );
        }
        if !is_uncertain {
            let latest_profile = latest_bot_profile(&self.state, bot_id);
            let direct_unsaved = direct_state.is_some_and(|d| d.unsaved);
            let bot_dirty = self.bot_editor_has_unsubmitted_edits(bot_id, cx);
            let edited_ids = self.edited_pending_proposal_ids(bot_id, cx);
            let locked_props = self.locked_proposal_ids(bot_id);
            let locked_cancels = self.locked_cancel_ticket_ids();

            if self.state.connected
                && !use_direct
                && !direct_unsaved
                && !changed
                && let (Some(t), Some(profile)) =
                    (self.state.live_bot_thread(bot_id), latest_profile)
            {
                let candidates = collect_bot_work_candidates(t, profile);
                let has_any_action = candidates.single_pending.is_some()
                    || candidates.pending_plan_group.is_some()
                    || candidates.single_open_ticket.is_some();
                if has_any_action {
                    let action_busy = in_flight || reply_pending;
                    let mut guard_note: Option<&'static str> = None;
                    let mut actions_row = div().flex().flex_wrap().items_center().gap_2();

                    if let Some(single) = &candidates.single_pending {
                        let single_edited = edited_ids.contains(&single.proposal_id);
                        let single_locked = locked_props.contains(&single.proposal_id);
                        let single_blocked =
                            action_busy || bot_dirty || single_edited || single_locked;
                        if single_edited {
                            guard_note = Some(
                                "待确认工单有未提交修改，请在提案卡片提交或还原后再使用对话快捷操作。",
                            );
                        } else if bot_dirty {
                            guard_note =
                                Some("Bot 设置有未保存修改，请先保存或取消后再使用对话快捷操作。");
                        }

                        let confirm_bot = bot_id.to_owned();
                        let confirm_work = BotWork::Confirm {
                            proposal_id: single.proposal_id.clone(),
                            revision: candidates.revision.clone(),
                        };
                        actions_row = actions_row.child(
                            Button::new("chat-work-confirm")
                                .label("确认派发")
                                .primary()
                                .small()
                                .w_auto()
                                .disabled(single_blocked)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.submit_visible_chat_action(
                                        confirm_bot.clone(),
                                        "确认派发",
                                        confirm_work.clone(),
                                        cx,
                                    );
                                })),
                        );

                        let dismiss_bot = bot_id.to_owned();
                        let dismiss_work = BotWork::Dismiss {
                            proposal_id: single.proposal_id.clone(),
                            revision: candidates.revision.clone(),
                        };
                        actions_row = actions_row.child(
                            Button::new("chat-work-dismiss")
                                .label("忽略工单")
                                .ghost()
                                .small()
                                .w_auto()
                                .disabled(single_blocked)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.submit_visible_chat_action(
                                        dismiss_bot.clone(),
                                        "忽略工单",
                                        dismiss_work.clone(),
                                        cx,
                                    );
                                })),
                        );

                        if single.can_revise {
                            let revise_bot = bot_id.to_owned();
                            actions_row = actions_row.child(
                                Button::new("chat-work-revise")
                                    .label("修改工单…")
                                    .ghost()
                                    .small()
                                    .w_auto()
                                    .disabled(single_blocked)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.prefill_revise_composer(&revise_bot, window, cx);
                                    })),
                            );
                        }
                    }

                    if let Some(plan) = &candidates.pending_plan_group {
                        let plan_edited = plan
                            .pending_proposal_ids
                            .iter()
                            .any(|id| edited_ids.contains(id));
                        let plan_locked = plan
                            .pending_proposal_ids
                            .iter()
                            .any(|id| locked_props.contains(id));
                        let plan_blocked = action_busy || bot_dirty || plan_edited || plan_locked;
                        if plan_edited {
                            guard_note =
                                Some("待执行计划中有未提交修改，请先在对应卡片提交或还原修改。");
                        } else if bot_dirty {
                            guard_note = Some("Bot 设置有未保存修改，请先保存或取消后再执行计划。");
                        }
                        let label = if plan.is_resuming {
                            "继续执行计划"
                        } else {
                            "确认执行计划"
                        };
                        let plan_bot = bot_id.to_owned();
                        let plan_work = BotWork::RunPlan {
                            proposal_id: plan.first_pending_proposal_id.clone(),
                            revision: candidates.revision.clone(),
                        };
                        actions_row = actions_row.child(
                            Button::new("chat-work-run-plan")
                                .label(label)
                                .primary()
                                .small()
                                .w_auto()
                                .disabled(plan_blocked)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.submit_visible_chat_action(
                                        plan_bot.clone(),
                                        label,
                                        plan_work.clone(),
                                        cx,
                                    );
                                })),
                        );
                    }

                    if let Some(open) = &candidates.single_open_ticket {
                        let cancel_locked = locked_cancels.contains(&open.ticket_id);
                        let cancel_blocked = action_busy || bot_dirty || cancel_locked;
                        if bot_dirty && guard_note.is_none() {
                            guard_note = Some("Bot 设置有未保存修改，请先保存或取消后再取消工单。");
                        }
                        let cancel_bot = bot_id.to_owned();
                        let cancel_work = BotWork::Cancel {
                            ticket_id: open.ticket_id.clone(),
                            revision: candidates.revision.clone(),
                        };
                        actions_row = actions_row.child(
                            Button::new("chat-work-cancel")
                                .label("取消工单")
                                .danger()
                                .small()
                                .w_auto()
                                .disabled(cancel_blocked)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.submit_visible_chat_action(
                                        cancel_bot.clone(),
                                        "取消工单",
                                        cancel_work.clone(),
                                        cx,
                                    );
                                })),
                        );
                    }

                    dock = dock.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(palette.surface_muted)
                            .border_1()
                            .border_color(if guard_note.is_some() {
                                palette.warning
                            } else {
                                palette.border
                            })
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(actions_row)
                            .when_some(guard_note, |col, note| {
                                col.child(div().text_xs().text_color(palette.warning).child(note))
                            }),
                    );
                }
            }

            let automate_check = latest_profile
                .map(|profile| automate_eligibility(profile, &self.state.nodes, bot_dirty));
            let is_automate_armed = match (&self.automate_authorized, latest_profile) {
                (Some((auth_bot, auth_rev)), Some(profile)) => {
                    auth_bot == &profile.bot_id && auth_rev == &profile.revision
                }
                _ => false,
            };

            if is_automate_armed
                && self.state.connected
                && !use_direct
                && let Some(Ok(target)) = &automate_check
            {
                let summary = format!(
                    "项目目录：{} · 目标节点：{} ({}){} · 代理：{} · 模型：{} · 配置版本：{}",
                    target.cwd,
                    target.node_name,
                    short_id(&target.node_id),
                    if target.node_online {
                        ""
                    } else {
                        "（离线）"
                    },
                    target.agent,
                    target.model.as_deref().unwrap_or("节点默认"),
                    short_id(&target.revision),
                );
                dock = dock.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(palette.surface_muted)
                        .border_1()
                        .border_color(palette.warning)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.warning)
                                .child("已显式授权本次自动执行（Ticket 意图，跳过草稿确认；发送后自动关闭）"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.foreground)
                                .child(summary),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("composer-automate-revoke")
                                        .label("撤销授权")
                                        .ghost()
                                        .small()
                                        .w_auto()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.automate_authorized = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("composer-automate-submit")
                                        .label("按以上配置自动派发")
                                        .primary()
                                        .small()
                                        .w_auto()
                                        .disabled(
                                            !self.state.connected
                                                || use_direct
                                                || direct_unsaved
                                                || changed
                                                || in_flight
                                                || is_uncertain
                                                || empty,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.submit_authorized_automate(cx);
                                        })),
                                ),
                        ),
                );
            }

            let status_hint = if use_direct && direct_busy {
                "正在回复…"
            } else if use_direct {
                "本机 API · 仅聊天 · Enter 发送"
            } else if in_flight {
                "正在提交消息…"
            } else if reply_pending {
                "等待 Bot 回复中"
            } else if !self.state.connected {
                "离线（草稿暂存本机，可在上方开启本机 API）"
            } else {
                "Enter 发送对话 · Shift+Enter 换行"
            };
            let send_disabled = changed
                || direct_unsaved
                || if use_direct {
                    direct_busy || in_flight || empty
                } else {
                    !self.state.connected || in_flight || is_uncertain || empty
                };
            let send_label = if use_direct && direct_busy {
                "回复中…"
            } else if use_direct {
                "直连发送"
            } else if in_flight {
                "发送中…"
            } else {
                "发送"
            };

            let automate_toggle_target = match (&automate_check, latest_profile) {
                (Some(Ok(target)), Some(profile)) => {
                    Some((profile.bot_id.clone(), target.revision.clone()))
                }
                _ => None,
            };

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
                                .text_color(if use_direct {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                })
                                .child(status_hint),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .when_some(automate_toggle_target, |row, (auto_bot, auto_rev)| {
                                    row.child(
                                        Button::new("composer-toggle-automate")
                                            .label(if is_automate_armed {
                                                "自动执行（已授权）"
                                            } else {
                                                "自动执行"
                                            })
                                            .ghost()
                                            .small()
                                            .w_auto()
                                            .selected(is_automate_armed)
                                            .disabled(
                                                !self.state.connected
                                                    || use_direct
                                                    || direct_unsaved
                                                    || changed
                                                    || in_flight
                                                    || is_uncertain,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.toggle_automate_authorization(
                                                    auto_bot.clone(),
                                                    auto_rev.clone(),
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("composer-send-ticket-draft")
                                        .label("生成工单草稿")
                                        .small()
                                        .w_auto()
                                        .disabled(
                                            !self.state.connected
                                                || use_direct
                                                || in_flight
                                                || is_uncertain
                                                || empty,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.submit_composer(BotIntent::Ticket, cx);
                                        })),
                                )
                                .child(
                                    Button::new("composer-send-chat")
                                        .label(send_label)
                                        .primary()
                                        .small()
                                        .w_auto()
                                        .disabled(send_disabled)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.submit_composer(BotIntent::Chat, cx);
                                        })),
                                ),
                        ),
                );
        }

        dock.into_any_element()
    }

    pub(crate) fn render_uncertain_write_banner(
        &self,
        id_prefix: &str,
        write_key: WriteKey,
        status: &WriteStatus,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match status {
            WriteStatus::InFlight { .. } => None,
            WriteStatus::Refused { message } => Some(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.danger)
                    .text_xs()
                    .text_color(palette.danger)
                    .child(format!("操作被节点拒绝：{message}"))
                    .into_any_element(),
            ),
            WriteStatus::Uncertain {
                frozen,
                message,
                reconciling,
                reconcile_note,
                ..
            } => {
                let can_retry = status.can_manual_retry(
                    self.state.connected,
                    self.state.connected_node_id.as_deref(),
                    self.state.network_generation,
                );
                let block_reason = status.retry_block_reason(
                    self.state.connected,
                    self.state.connected_node_id.as_deref(),
                    self.state.network_generation,
                );
                let guidance = reconcile_note.clone().or(block_reason);
                let key_reconcile = write_key.clone();
                let key_retry = write_key.clone();
                let key_discard = write_key;

                let mut box_el = div()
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
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.warning)
                            .child(format!("上次提交结果未确认：{message}")),
                    );

                for line in frozen.payload.summary_lines(&frozen.accepting_node_id) {
                    box_el =
                        box_el.child(div().text_xs().text_color(palette.foreground).child(line));
                }

                if let Some(note) = guidance {
                    box_el = box_el.child(div().text_xs().text_color(palette.muted).child(note));
                }

                let mut actions = div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!("{id_prefix}-reconcile")))
                            .label(if *reconciling {
                                "对账中…"
                            } else {
                                "刷新对账"
                            })
                            .small()
                            .w_auto()
                            .disabled(!self.state.connected || *reconciling)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send(Command::ReconcileWrite(key_reconcile.clone()), cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("{id_prefix}-manual-retry")))
                            .label("使用原参数重试")
                            .primary()
                            .small()
                            .w_auto()
                            .disabled(!can_retry)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send(Command::RetryWrite(key_retry.clone()), cx);
                            })),
                    );

                if status.can_discard() {
                    actions = actions.child(
                        Button::new(SharedString::from(format!("{id_prefix}-discard")))
                            .label("放弃原请求")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send(Command::DiscardWrite(key_discard.clone()), cx);
                            })),
                    );
                }

                Some(box_el.child(actions).into_any_element())
            }
        }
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
