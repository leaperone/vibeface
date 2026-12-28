//! Standalone Tickets Studio view for Vibeface Desktop (GPUI).
//! Remains fully usable for direct ticket creation, inspection, logs, cancellation, and
//! explicit terminal retry confirmation even when no Bot exists.
use crate::{
    app::Desktop,
    theme::Palette,
    ui::{WriteKey, WriteStatus},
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
    *,
};
use vibeface_client::{TicketOutcome, TicketState};

impl Desktop {
    pub(crate) fn render_tickets_view(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let top_bar = div()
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
                            .child("工单台"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child("跨设备同步工单状态；即使不创建 Bot 也可直接派发任务。"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("tickets-refresh")
                            .label(if self.state.tickets_loading {
                                "刷新中…"
                            } else {
                                "刷新"
                            })
                            .ghost()
                            .small()
                            .w_auto()
                            .disabled(self.state.tickets_loading || !self.state.connected)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send(Command::Refresh, cx);
                            })),
                    )
                    .child(
                        Button::new("tickets-toggle-create")
                            .label(if self.ticket_create_open {
                                "收起新建工单"
                            } else {
                                "新建工单"
                            })
                            .primary()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ticket_create_open = !this.ticket_create_open;
                                this.ticket_form_error = None;
                                cx.notify();
                            })),
                    ),
            );

        let filters: [(&str, Option<TicketState>); 4] = [
            ("全部", None),
            ("进行中", Some(TicketState::Open)),
            ("已完成", Some(TicketState::Finished)),
            ("已取消", Some(TicketState::Cancelled)),
        ];

        let mut filter_row = div().flex().flex_wrap().gap_1().items_center();
        for (label, value) in filters {
            let active = self.state.ticket_filter == value;
            filter_row = filter_row.child(
                Button::new(SharedString::from(format!("ticket-filter-{label}")))
                    .label(label)
                    .ghost()
                    .small()
                    .w_auto()
                    .selected(active)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send(Command::SetTicketFilter(value), cx);
                    })),
            );
        }

        let mut rows = div().flex().flex_col().gap_2().py_2();
        if !self.state.connected && self.state.tickets.is_empty() {
            rows = rows.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("未连接到个人网络，暂无法获取工单列表。"),
            );
        } else if self.state.tickets_loading && self.state.tickets.is_empty() {
            rows = rows.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("正在加载工单…"),
            );
        } else if self.state.tickets.is_empty() {
            rows = rows.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child("当前筛选下暂无工单。可点击右上角「新建工单」直接派发，或通过 Bot 提案确认派发。"),
            );
        } else {
            for ticket in &self.state.tickets {
                let tid = ticket.ticket_id.clone();
                let selected = self
                    .state
                    .selected_ticket
                    .as_ref()
                    .is_some_and(|d| d.ticket_id == tid);
                let badge_text = ticket_badge_label(ticket.state, ticket.outcome);
                let badge_color = match (ticket.state, ticket.outcome) {
                    (TicketState::Open, _) => palette.accent,
                    (TicketState::Finished, Some(TicketOutcome::Completed)) => palette.success,
                    (TicketState::Finished, Some(TicketOutcome::Failed))
                    | (TicketState::Finished, Some(TicketOutcome::Rejected))
                    | (TicketState::Cancelled, _) => palette.danger,
                    (TicketState::Finished, None) => palette.muted,
                };
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!("ticket-row-{tid}")))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_3()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if selected {
                            palette.selected
                        } else {
                            palette.surface
                        })
                        .border_1()
                        .border_color(palette.border)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_ticket_detail(tid.clone(), cx);
                        }))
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
                                        .child(ticket.title.clone()),
                                )
                                .child(div().text_xs().text_color(badge_color).child(badge_text)),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(format!(
                                    "{} · {} · {}",
                                    ticket.agent,
                                    short_id(&ticket.target_node),
                                    ticket.cwd
                                )),
                        ),
                );
            }
        }

        let list_pane = div()
            .flex()
            .flex_col()
            .w(px(340.))
            .h_full()
            .border_r_1()
            .border_color(palette.border)
            .p_3()
            .gap_2()
            .child(filter_row)
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(rows));

        let mut detail_body = div().flex().flex_col().gap_3().p_4();

        if self.ticket_create_open {
            detail_body = detail_body.child(self.render_direct_ticket_create_panel(palette, cx));
        }

        if let Some(retry_panel) = self.render_retry_confirmation_panel(palette, cx) {
            detail_body = detail_body.child(retry_panel);
        }

        if let Some(d) = &self.state.selected_ticket {
            let tid = d.ticket_id.clone();
            let is_open = d.state == TicketState::Open;
            let badge_text = ticket_badge_label(d.state, d.outcome);
            let badge_color = match (d.state, d.outcome) {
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

            let tid_refresh = tid.clone();
            let tid_logs = tid.clone();
            let tid_cancel = tid.clone();
            let tid_retry = tid.clone();

            let mut actions = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("ticket-detail-refresh")
                        .label("刷新详情")
                        .ghost()
                        .small()
                        .w_auto()
                        .disabled(!self.state.connected)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.send(Command::SelectTicket(tid_refresh.clone()), cx);
                        })),
                )
                .child(
                    Button::new("load-ticket-logs")
                        .label(if self.state.ticket_logs_loading {
                            "拉取日志中…"
                        } else {
                            "拉取日志"
                        })
                        .small()
                        .w_auto()
                        .disabled(!self.state.connected || self.state.ticket_logs_loading)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.send(
                                Command::LoadTicketLogs {
                                    ticket_id: tid_logs.clone(),
                                    tail: true,
                                },
                                cx,
                            );
                        })),
                );
            if is_open {
                actions = actions.child(
                    Button::new("cancel-ticket")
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
            } else if can_retry_ticket(d.state) {
                actions = actions.child(
                    Button::new("retry-ticket")
                        .label("重试为新工单")
                        .primary()
                        .small()
                        .w_auto()
                        .disabled(!self.state.connected)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.request_ticket_retry(tid_retry.clone(), window, cx);
                        })),
                );
            }

            let mut meta = format!(
                "ID：{} · 代理：{} · 目标节点：{} · 工作目录：{}",
                tid, d.agent, d.target_node, d.cwd
            );
            if let Some(model) = &d.model {
                meta.push_str(&format!(" · 模型：{model}"));
            }

            detail_body = detail_body
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_lg()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.foreground)
                                        .child(d.title.clone()),
                                )
                                .child(div().text_xs().text_color(badge_color).child(badge_text)),
                        )
                        .child(actions),
                )
                .child(div().text_xs().text_color(palette.text_muted).child(meta))
                .child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_muted)
                                .child("任务提示词"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.foreground)
                                .child(d.prompt.clone()),
                        ),
                );

            if let Some(reason) = &d.failure_reason {
                detail_body = detail_body.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(palette.surface_muted)
                        .border_1()
                        .border_color(palette.danger)
                        .text_xs()
                        .text_color(palette.danger)
                        .child(format!("失败原因：{reason}")),
                );
            }
            if let Some(reason) = &d.cancel_reason {
                detail_body = detail_body.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(palette.surface_muted)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.muted)
                        .child(format!("取消原因：{reason}")),
                );
            }

            if !d.result_text.is_empty() {
                detail_body = detail_body.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.success)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.success)
                                .child("执行结果"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.foreground)
                                .child(d.result_text.clone()),
                        ),
                );
            }

            if let Some(logs) = &self.state.ticket_logs
                && logs.ticket_id == d.ticket_id
            {
                let header_label = format!(
                    "本地脱敏日志（{} 字节{}）",
                    logs.total_bytes,
                    if logs.truncated { "，已截断" } else { "" }
                );
                let text = if logs.lines.is_empty() {
                    "（暂无日志输出）".to_owned()
                } else {
                    logs.lines
                        .iter()
                        .map(|l| format!("[{}] {}", l.stream, l.text))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                detail_body = detail_body.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(palette.sidebar)
                        .border_1()
                        .border_color(palette.border)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.muted)
                                .child(header_label),
                        )
                        .child(div().text_xs().text_color(palette.foreground).child(text)),
                );
            }
        } else if !self.ticket_create_open {
            detail_body = detail_body.child(
                div()
                    .p_4()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child("从左侧选择一个工单以查看任务提示词、执行结果和脱敏日志，或点击「新建工单」直接派发新任务。"),
            );
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .child(top_bar)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(list_pane)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .child(detail_body),
                    ),
            )
            .into_any_element()
    }

    fn render_direct_ticket_create_panel(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let write_key = WriteKey::TicketCreate;
        let write_status = self.state.writes.get(&write_key);
        let in_flight = write_status.is_some_and(WriteStatus::is_in_flight);
        let is_uncertain = write_status.is_some_and(WriteStatus::is_uncertain);

        let target_val = self.ticket_target_node_input.read(cx).value().to_string();
        let resolved = resolve_ticket_target(
            (!target_val.trim().is_empty()).then_some(target_val.as_str()),
            &self.state.nodes,
            self.state.connected_node_id.as_deref(),
        );

        let mut agent_row = div().flex().flex_wrap().gap_1();
        for agent in ALLOWED_AGENTS {
            let active = self.ticket_agent_choice == agent;
            let choice = agent.to_owned();
            agent_row = agent_row.child(
                Button::new(SharedString::from(format!("direct-ticket-agent-{agent}")))
                    .label(agent)
                    .small()
                    .w_auto()
                    .selected(active)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ticket_agent_choice = choice.clone();
                        cx.notify();
                    })),
            );
        }

        let mut node_chips = div().flex().flex_wrap().gap_1();
        for node in &self.state.nodes {
            let nid = node.device_id.clone();
            let chip_label = format!(
                "{} · {}",
                display_node_name(node),
                if node.online { "在线" } else { "离线" }
            );
            node_chips = node_chips.child(
                Button::new(SharedString::from(format!(
                    "direct-ticket-node-{}",
                    node.device_id
                )))
                .label(chip_label)
                .ghost()
                .small()
                .w_auto()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ticket_target_node_input
                        .update(cx, |s, cx| s.set_value(nid.clone(), window, cx));
                    cx.notify();
                })),
            );
        }

        let mut card = div()
            .p_4()
            .rounded_md()
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.foreground)
                    .child("直接新建工单"),
            );

        if let Some(err) = &self.ticket_form_error {
            card = card.child(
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
            card = card.child(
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
                                "上次创建结果未确认（{message}）。请先刷新列表确认工单是否已生成；原 call_ref 已保留。"
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("direct-ticket-reconcile")
                                    .label("刷新确认")
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send(Command::Refresh, cx);
                                    })),
                            )
                            .child(
                                Button::new("direct-ticket-manual-retry")
                                    .label("使用原 call_ref 重试")
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected || in_flight || !resolved.can_dispatch())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_direct_ticket(true, cx);
                                    })),
                            )
                            .child(
                                Button::new("direct-ticket-clear-uncertain")
                                    .label("解除锁定")
                                    .ghost()
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ticket_create_call_ref = None;
                                        this.send(Command::ClearWriteState(WriteKey::TicketCreate), cx);
                                    })),
                            ),
                    ),
            );
        }

        card = card
            .child(
                self.labeled_field(
                    "工单标题",
                    Input::new(&self.ticket_title_input)
                        .aria_label("工单标题")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(self.labeled_field("执行代理", agent_row.into_any_element(), palette))
            .child(
                self.labeled_field(
                    "模型（可选）",
                    Input::new(&self.ticket_model_input)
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
                        .child(Input::new(&self.ticket_target_node_input).aria_label("目标节点"))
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
                    .bg(palette.surface_muted)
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
                    "工作目录（绝对路径）",
                    Input::new(&self.ticket_cwd_input)
                        .aria_label("工作目录")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(
                self.labeled_field(
                    "任务提示词",
                    Textarea::new(&self.ticket_prompt_input)
                        .h(px(104.))
                        .aria_label("任务提示词")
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
                        Button::new("direct-ticket-cancel")
                            .label("取消")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ticket_create_open = false;
                                this.ticket_form_error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("direct-ticket-submit")
                            .label(if in_flight {
                                "派发中…"
                            } else {
                                "创建并派发"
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.submit_direct_ticket(false, cx);
                            })),
                    ),
            );

        card.into_any_element()
    }

    /// Explicit inline retry confirmation shared by both Tickets Studio and linked Bot proposals.
    pub(crate) fn render_retry_confirmation_panel(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self.retry_confirmation.as_ref()?;
        let write_key = WriteKey::TicketRetry(confirm.source_ticket_id.clone());
        let write_status = self.state.writes.get(&write_key);
        let in_flight = write_status.is_some_and(WriteStatus::is_in_flight);
        let is_uncertain = write_status.is_some_and(WriteStatus::is_uncertain);

        let target_val = self.retry_target_node_input.read(cx).value().to_string();
        let resolved = resolve_ticket_target(
            (!target_val.trim().is_empty()).then_some(target_val.as_str()),
            &self.state.nodes,
            self.state.connected_node_id.as_deref(),
        );

        let mut agent_row = div().flex().flex_wrap().gap_1();
        for agent in ALLOWED_AGENTS {
            let active = confirm.agent == agent;
            let choice = agent.to_owned();
            agent_row = agent_row.child(
                Button::new(SharedString::from(format!("retry-ticket-agent-{agent}")))
                    .label(agent)
                    .small()
                    .w_auto()
                    .selected(active)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(c) = this.retry_confirmation.as_mut() {
                            c.agent = choice.clone();
                            cx.notify();
                        }
                    })),
            );
        }

        let mut node_chips = div().flex().flex_wrap().gap_1();
        for node in &self.state.nodes {
            let nid = node.device_id.clone();
            let chip_label = format!(
                "{} · {}",
                display_node_name(node),
                if node.online { "在线" } else { "离线" }
            );
            node_chips = node_chips.child(
                Button::new(SharedString::from(format!(
                    "retry-ticket-node-{}",
                    node.device_id
                )))
                .label(chip_label)
                .ghost()
                .small()
                .w_auto()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.retry_target_node_input
                        .update(cx, |s, cx| s.set_value(nid.clone(), window, cx));
                    cx.notify();
                })),
            );
        }

        let mut panel = div()
            .p_4()
            .rounded_md()
            .bg(palette.surface)
            .border_1()
            .border_color(palette.warning)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.foreground)
                    .child(format!(
                        "确认重试：基于终态工单 {} 创建新工单",
                        short_id(&confirm.source_ticket_id)
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(palette.muted)
                    .child("重试不会修改原工单，而是按下方参数派发一个全新工单。请核对目标节点、目录与提示词后显式确认。"),
            );

        if let Some(err) = &self.retry_form_error {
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

        if let Some(WriteStatus::Uncertain { message, .. }) = write_status {
            let clear_key = write_key.clone();
            panel = panel.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_muted)
                    .border_1()
                    .border_color(palette.warning)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_xs().text_color(palette.warning).child(format!(
                        "重试创建结果未确认（{message}）。请先刷新工单列表确认是否已生成新工单。"
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("retry-reconcile")
                                    .label("刷新确认")
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send(Command::Refresh, cx);
                                    })),
                            )
                            .child(
                                Button::new("retry-manual-resubmit")
                                    .label("使用原 call_ref 重试")
                                    .small()
                                    .w_auto()
                                    .disabled(
                                        !self.state.connected
                                            || in_flight
                                            || !resolved.can_dispatch(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_retry_confirmation(true, cx);
                                    })),
                            )
                            .child(
                                Button::new("retry-clear-uncertain")
                                    .label("关闭确认")
                                    .ghost()
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.retry_confirmation = None;
                                        this.send(Command::ClearWriteState(clear_key.clone()), cx);
                                    })),
                            ),
                    ),
            );
        }

        panel = panel
            .child(
                self.labeled_field(
                    "新工单标题",
                    Input::new(&self.retry_title_input)
                        .aria_label("新工单标题")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(self.labeled_field("执行代理", agent_row.into_any_element(), palette))
            .child(
                self.labeled_field(
                    "模型（可选）",
                    Input::new(&self.retry_model_input)
                        .aria_label("重试模型")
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
                        .child(Input::new(&self.retry_target_node_input).aria_label("重试目标节点"))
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
                    .bg(palette.surface_muted)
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
                    Input::new(&self.retry_cwd_input)
                        .aria_label("重试工作目录")
                        .into_any_element(),
                    palette,
                ),
            )
            .child(
                self.labeled_field(
                    "任务提示词",
                    Textarea::new(&self.retry_prompt_input)
                        .h(px(96.))
                        .aria_label("重试提示词")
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
                        Button::new("retry-confirm-cancel")
                            .label("取消")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.retry_confirmation = None;
                                this.retry_form_error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("retry-confirm-submit")
                            .label(if in_flight {
                                "创建中…"
                            } else {
                                "确认创建新工单"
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.submit_retry_confirmation(false, cx);
                            })),
                    ),
            );

        Some(panel.into_any_element())
    }
}
