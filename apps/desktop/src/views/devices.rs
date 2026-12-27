//! Devices & Nodes remote control view for Vibeface Desktop (GPUI).
use crate::{theme::Palette, ui::DesktopState, views::backend::Command};
use gpui_kit::*;
use tokio::sync::mpsc;

pub fn render(
    state: &DesktopState,
    palette: Palette,
    tx: mpsc::UnboundedSender<Command>,
) -> impl IntoElement {
    let tx_refresh = tx.clone();
    let tx_invite = tx.clone();
    let tx_joins = tx.clone();

    let header = div()
        .flex()
        .flex_row()
        .justify_between()
        .items_center()
        .pb_3()
        .border_b_1()
        .border_color(palette.border)
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.foreground)
                .child("Devices & Nodes"),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(
                    div()
                        .id("devices-refresh")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.foreground)
                        .on_click(move |_, _, _| {
                            let _ = tx_refresh.send(Command::Refresh);
                        })
                        .child("Refresh"),
                )
                .child(
                    div()
                        .id("devices-invite")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.foreground)
                        .on_click(move |_, _, _| {
                            let _ = tx_invite.send(Command::CreateInvite);
                        })
                        .child("Create Invite"),
                )
                .child(
                    div()
                        .id("devices-joins")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.foreground)
                        .on_click(move |_, _, _| {
                            let _ = tx_joins.send(Command::RefreshJoins);
                        })
                        .child("Pending Joins"),
                ),
        );

    let mut rows = div().flex().flex_col().gap_2().py_3();
    for node in &state.nodes {
        let id_settings = node.device_id.clone();
        let id_probe = node.device_id.clone();
        let tx_s = tx.clone();
        let tx_p = tx.clone();
        let status_color = if node.online {
            palette.success
        } else {
            palette.text_muted
        };
        let mut card = div()
            .p_3()
            .rounded_md()
            .bg(palette.surface)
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
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.foreground)
                                    .child(if node.name.is_empty() {
                                        node.device_id.clone()
                                    } else {
                                        node.name.clone()
                                    }),
                            )
                            .child(div().text_xs().text_color(status_color).child(format!(
                                "{} · seq {} · {}",
                                if node.online { "online" } else { "offline" },
                                node.max_seq,
                                &node.device_id[..node.device_id.len().min(12)]
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "node-settings-{}",
                                        node.device_id
                                    )))
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(palette.border)
                                    .text_xs()
                                    .text_color(palette.foreground)
                                    .on_click(move |_, _, _| {
                                        let _ = tx_s.send(Command::LoadNodeSettings(Some(
                                            id_settings.clone(),
                                        )));
                                    })
                                    .child("Settings"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "node-probe-{}",
                                        node.device_id
                                    )))
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(palette.border)
                                    .text_xs()
                                    .text_color(palette.foreground)
                                    .on_click(move |_, _, _| {
                                        let _ = tx_p.send(Command::ProbeProviders {
                                            target_node: Some(id_probe.clone()),
                                            provider: None,
                                        });
                                    })
                                    .child("Probe"),
                            ),
                    ),
            );
        if let Some(json_str) = state.node_settings_json.get(&node.device_id) {
            card = card.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.sidebar)
                    .text_xs()
                    .text_color(palette.muted)
                    .child(json_str.clone()),
            );
        }
        if let Some(json_str) = state.probe_results_json.get(&node.device_id) {
            card = card.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(palette.sidebar)
                    .text_xs()
                    .text_color(palette.muted)
                    .child(json_str.clone()),
            );
        }
        rows = rows.child(card);
    }

    if let Some(link) = &state.last_invite_link {
        rows = rows.child(
            div()
                .p_3()
                .rounded_md()
                .bg(palette.selected)
                .border_1()
                .border_color(palette.border)
                .text_xs()
                .text_color(palette.foreground)
                .child(format!("Invite link: {link}")),
        );
    }

    div()
        .flex()
        .flex_col()
        .size_full()
        .p_4()
        .child(header)
        .child(rows)
}
