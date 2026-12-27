//! Tickets Studio view for Vibeface Desktop (GPUI).
use crate::{theme::Palette, ui::DesktopState, views::backend::Command};
use gpui_kit::*;
use tokio::sync::mpsc;
use vibeface_client::{TicketOutcome, TicketState};

pub fn render(
    state: &DesktopState,
    palette: Palette,
    tx: mpsc::UnboundedSender<Command>,
) -> impl IntoElement {
    let filters: [(&str, Option<TicketState>); 4] = [
        ("All", None),
        ("Open", Some(TicketState::Open)),
        ("Finished", Some(TicketState::Finished)),
        ("Cancelled", Some(TicketState::Cancelled)),
    ];

    let mut filter_row = div().flex().flex_row().gap_2().items_center();
    for (label, value) in filters {
        let active = state.ticket_filter == value;
        let tx_click = tx.clone();
        filter_row = filter_row.child(
            div()
                .id(SharedString::from(format!("ticket-filter-{label}")))
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .bg(if active {
                    palette.selected
                } else {
                    palette.surface
                })
                .border_1()
                .border_color(palette.border)
                .text_sm()
                .text_color(if active {
                    palette.foreground
                } else {
                    palette.muted
                })
                .on_click(move |_, _, _| {
                    let _ = tx_click.send(Command::SetTicketFilter(value));
                })
                .child(label),
        );
    }

    let mut list = div()
        .flex()
        .flex_col()
        .w(px(340.))
        .h_full()
        .border_r_1()
        .border_color(palette.border)
        .p_3()
        .gap_2()
        .overflow_hidden()
        .child(filter_row);

    if state.tickets.is_empty() {
        list = list.child(
            div()
                .p_4()
                .text_sm()
                .text_color(palette.text_muted)
                .child("No tickets yet. Dispatch a ticket via MCP, CLI, or Assistant."),
        );
    } else {
        for ticket in &state.tickets {
            let tid = ticket.ticket_id.clone();
            let tx_sel = tx.clone();
            let selected = state
                .selected_ticket
                .as_ref()
                .is_some_and(|d| d.ticket_id == tid);
            let (badge_text, badge_color) = match (ticket.state, ticket.outcome) {
                (TicketState::Open, _) => ("open", palette.accent),
                (TicketState::Finished, Some(TicketOutcome::Completed)) => {
                    ("completed", palette.success)
                }
                (TicketState::Finished, Some(TicketOutcome::Failed)) => ("failed", palette.danger),
                (TicketState::Finished, Some(TicketOutcome::Rejected)) => {
                    ("rejected", palette.danger)
                }
                (TicketState::Finished, None) => ("finished", palette.muted),
                (TicketState::Cancelled, _) => ("cancelled", palette.danger),
            };
            list = list.child(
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
                    .on_click(move |_, _, _| {
                        let _ = tx_sel.send(Command::SelectTicket(tid.clone()));
                    })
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
                                    .child(ticket.title.clone()),
                            )
                            .child(div().text_xs().text_color(badge_color).child(badge_text)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(format!(
                                "{} · {}",
                                ticket.agent,
                                &ticket.target_node[..ticket.target_node.len().min(8)]
                            )),
                    ),
            );
        }
    }

    let mut detail = div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .p_4()
        .gap_3()
        .overflow_hidden();

    if let Some(d) = &state.selected_ticket {
        let tid = d.ticket_id.clone();
        let tx_logs = tx.clone();
        let tx_cancel = tx.clone();
        let is_open = d.state == TicketState::Open;
        let tid_logs = tid.clone();
        let tid_cancel = tid.clone();

        let mut actions = div().flex().flex_row().gap_2().child(
            div()
                .id("load-ticket-logs")
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .text_sm()
                .text_color(palette.foreground)
                .on_click(move |_, _, _| {
                    let _ = tx_logs.send(Command::LoadTicketLogs {
                        ticket_id: tid_logs.clone(),
                        tail: true,
                    });
                })
                .child("Load logs"),
        );
        if is_open {
            actions = actions.child(
                div()
                    .id("cancel-ticket")
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.danger)
                    .text_sm()
                    .text_color(palette.danger)
                    .on_click(move |_, _, _| {
                        let _ = tx_cancel.send(Command::CancelTicket {
                            ticket_id: tid_cancel.clone(),
                            reason: Some("cancelled from desktop".into()),
                        });
                    })
                    .child("Cancel"),
            );
        }

        detail = detail
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child(d.title.clone()),
                    )
                    .child(actions),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child(format!(
                        "ID: {} · Agent: {} · Node: {} · CWD: {}",
                        tid, d.agent, d.target_node, d.cwd
                    )),
            )
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .text_sm()
                    .text_color(palette.foreground)
                    .child(d.prompt.clone()),
            );

        if !d.result_text.is_empty() {
            detail = detail.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.success)
                    .text_sm()
                    .text_color(palette.foreground)
                    .child(d.result_text.clone()),
            );
        }

        if let Some(logs) = &state.ticket_logs {
            let text = if logs.lines.is_empty() {
                "(no local log output)".to_owned()
            } else {
                logs.lines
                    .iter()
                    .map(|l| format!("[{}] {}", l.stream, l.text))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            detail = detail.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.sidebar)
                    .border_1()
                    .border_color(palette.border)
                    .text_xs()
                    .text_color(palette.muted)
                    .child(text),
            );
        }
    } else {
        detail =
            detail.child(div().text_sm().text_color(palette.text_muted).child(
                "Select a ticket to inspect its prompt, status, result, and redacted logs.",
            ));
    }

    div()
        .flex()
        .flex_row()
        .size_full()
        .child(list)
        .child(detail)
}
