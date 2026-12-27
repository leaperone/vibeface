//! Local-only Assistant Chat view for Vibeface Desktop (GPUI).
//! History is persisted locally in the desktop profile directory and never synced.
use crate::{
    theme::Palette,
    ui::{AssistantProviderMode, DesktopState},
    views::backend::Command,
};
use gpui_kit::*;
use tokio::sync::mpsc;

pub fn render(
    state: &DesktopState,
    palette: Palette,
    tx: mpsc::UnboundedSender<Command>,
) -> impl IntoElement {
    let is_local = state.assistant_config.mode == AssistantProviderMode::LocalApiKey;
    let tx_local = tx.clone();
    let tx_node = tx.clone();
    let tx_clear = tx.clone();
    let cfg_local = state.assistant_config.clone();
    let cfg_node = state.assistant_config.clone();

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
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.foreground)
                        .child("Assistant Chat (Local History Only)"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.text_muted)
                        .child("Messages stay on this device and never enter node.sqlite3"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(
                    div()
                        .id("assistant-mode-node")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if !is_local {
                            palette.selected
                        } else {
                            palette.surface
                        })
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.foreground)
                        .on_click(move |_, _, _| {
                            let mut next = cfg_node.clone();
                            next.mode = AssistantProviderMode::NodeAgent;
                            let _ = tx_node.send(Command::SaveAssistantConfig(next));
                        })
                        .child("Node Agent (Stateless)"),
                )
                .child(
                    div()
                        .id("assistant-mode-local")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if is_local {
                            palette.selected
                        } else {
                            palette.surface
                        })
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.foreground)
                        .on_click(move |_, _, _| {
                            let mut next = cfg_local.clone();
                            next.mode = AssistantProviderMode::LocalApiKey;
                            let _ = tx_local.send(Command::SaveAssistantConfig(next));
                        })
                        .child("Local API Key"),
                )
                .child(
                    div()
                        .id("assistant-clear")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.muted)
                        .on_click(move |_, _, _| {
                            let _ = tx_clear.send(Command::ClearChat);
                        })
                        .child("Clear"),
                ),
        );

    let mut transcript = div().flex().flex_col().flex_1().gap_2().py_3();
    if state.chat_messages.is_empty() {
        transcript = transcript.child(div().text_sm().text_color(palette.text_muted).child(
            "No local messages yet. Configure your local API key or pick an online Node agent.",
        ));
    } else {
        for msg in &state.chat_messages {
            let is_user = msg.role == "user";
            transcript = transcript.child(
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
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(msg.role.clone()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.foreground)
                            .child(msg.content.clone()),
                    ),
            );
        }
    }

    let status = if state.chat_busy {
        "Thinking..."
    } else if is_local {
        "Provider: Direct Local API Key"
    } else {
        "Provider: Stateless Node Agent (node_chat)"
    };

    let tx_summary = tx.clone();
    let footer = div()
        .pt_2()
        .border_t_1()
        .border_color(palette.border)
        .flex()
        .flex_row()
        .justify_between()
        .items_center()
        .child(div().text_xs().text_color(palette.text_muted).child(status))
        .child(
            div()
                .id("assistant-ask-summary")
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
                    let _ = tx_summary.send(Command::SendChat(
                        "Summarize recent tickets and their current statuses.".into(),
                    ));
                })
                .child("Summarize tickets"),
        );

    div()
        .flex()
        .flex_col()
        .size_full()
        .p_4()
        .child(header)
        .child(transcript)
        .child(footer)
}
