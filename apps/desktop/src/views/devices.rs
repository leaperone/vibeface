//! Devices & Nodes remote control and Local Node Settings views for Vibeface Desktop (GPUI).
use crate::{
    app::Desktop,
    theme::Palette,
    ui::Route,
    views::{
        backend::Command,
        bots_state::{display_node_name, short_id},
        governance::{MANAGE, MANAGE_HINT},
    },
};
use gpui_kit::{
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        input::Input,
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder,
    *,
};
use std::path::PathBuf;

impl Desktop {
    pub(crate) fn render_devices_view(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
                            .child("设备与节点"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child("管理个人网络节点、根目录权限、模型探测与设备加入邀请。"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("devices-refresh")
                            .label("刷新")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send(Command::Refresh, cx);
                            })),
                    )
                    .child(
                        Button::new("devices-invite")
                            .label("生成邀请链接")
                            .small()
                            .w_auto()
                            .disabled(!self.state.connected)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send(Command::CreateInvite, cx);
                            })),
                    )
                    .child(
                        Button::new("devices-joins")
                            .label("待处理加入")
                            .small()
                            .w_auto()
                            .disabled(!self.state.connected)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send(Command::RefreshJoins, cx);
                            })),
                    ),
            );

        let mut rows = div().flex().flex_col().gap_3().p_4();

        if self.state.nodes.is_empty() {
            rows = rows.child(
                div()
                    .p_4()
                    .rounded_md()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child(if self.state.connected {
                        "当前未发现已同步的节点记录。"
                    } else {
                        "未连接到个人网络。请先完成设备配对或检查本机节点状态。"
                    }),
            );
        }

        let revoked = |id: &String| {
            self.state
                .governance
                .as_ref()
                .is_some_and(|governance| governance.revoked.contains(id))
        };
        for node in self.state.nodes.iter().filter(|n| !revoked(&n.device_id)) {
            let id_settings = node.device_id.clone();
            let id_probe = node.device_id.clone();
            let id_roots = node.device_id.clone();
            let is_editing_roots =
                self.node_roots_target.as_deref() == Some(node.device_id.as_str());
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
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.foreground)
                                        .child(display_node_name(node)),
                                )
                                .child(div().text_xs().text_color(status_color).child(format!(
                                    "{}{} · seq {} · {}",
                                    if node.online { "在线" } else { "离线" },
                                    if node.local { " · 本机" } else { "" },
                                    node.max_seq,
                                    short_id(&node.device_id)
                                ))),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "node-settings-{}",
                                        node.device_id
                                    )))
                                    .label("查看设置")
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send(
                                            Command::LoadNodeSettings(Some(id_settings.clone())),
                                            cx,
                                        );
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "node-probe-{}",
                                        node.device_id
                                    )))
                                    .label("探测代理")
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send(
                                            Command::ProbeProviders {
                                                target_node: Some(id_probe.clone()),
                                                provider: None,
                                            },
                                            cx,
                                        );
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "node-roots-{}",
                                        node.device_id
                                    )))
                                    .label(if is_editing_roots {
                                        "收起目录"
                                    } else {
                                        "配置目录"
                                    })
                                    .ghost()
                                    .small()
                                    .w_auto()
                                    .disabled(!self.state.connected)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.node_roots_target.as_deref()
                                            == Some(id_roots.as_str())
                                        {
                                            this.node_roots_target = None;
                                        } else {
                                            this.node_roots_target = Some(id_roots.clone());
                                        }
                                        cx.notify();
                                    })),
                                ),
                        ),
                );

            if is_editing_roots {
                let save_target = node.device_id.clone();
                card =
                    card.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(palette.surface_muted)
                            .border_1()
                            .border_color(palette.border)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                self.labeled_field(
                                    "允许执行根目录（逗号或换行分隔绝对路径）",
                                    Input::new(&self.node_roots_input)
                                        .aria_label("允许执行根目录")
                                        .into_any_element(),
                                    palette,
                                ),
                            )
                            .child(
                                div().flex().justify_end().child(
                                    Button::new(SharedString::from(format!(
                                        "save-roots-{}",
                                        node.device_id
                                    )))
                                    .label("保存目录")
                                    .primary()
                                    .small()
                                    .w_auto()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let raw =
                                            this.node_roots_input.read(cx).value().to_string();
                                        let roots = parse_roots(&raw);
                                        this.send(
                                            Command::ConfigureNodeRoots {
                                                target_node: Some(save_target.clone()),
                                                roots,
                                            },
                                            cx,
                                        );
                                        this.node_roots_target = None;
                                        cx.notify();
                                    })),
                                ),
                            ),
                    );
            }

            if let Some(json_str) = self.state.node_settings_json.get(&node.device_id) {
                card = card.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(palette.sidebar)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.muted)
                        .child(json_str.clone()),
                );
            }
            if let Some(json_str) = self.state.probe_results_json.get(&node.device_id) {
                card = card.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(palette.sidebar)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.muted)
                        .child(json_str.clone()),
                );
            }
            rows = rows.child(card);
        }

        if let Some(link) = &self.state.last_invite_link {
            let link_copy = link.clone();
            rows = rows.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(palette.selected)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(palette.foreground)
                            .child("一次性邀请链接已生成。只发给要加入的设备。"),
                    )
                    .child(
                        Button::new("copy-invite-link")
                            .label("复制链接")
                            .small()
                            .w_auto()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                crate::host::platform::copy_text(cx, link_copy.clone());
                                this.notice = Some("已复制邀请链接到剪贴板。".into());
                                this.notice_is_error = false;
                                cx.notify();
                            })),
                    ),
            );
        }

        for request in &self.state.pending_joins {
            let id = request.id.clone();
            let reject_id = id.clone();
            let mut actions = div().flex().flex_row().flex_wrap().gap_2().child(
                Button::new(SharedString::from(format!("reject-{id}")))
                    .label("拒绝")
                    .ghost()
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send(Command::RejectJoin(reject_id.clone()), cx)
                    })),
            );
            let mut offers_management = false;
            let description = if request.pending {
                actions = actions.child(
                    Button::new(SharedString::from(format!("compare-{id}")))
                        .label("显示安全码")
                        .small()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.send(Command::CompareJoin(id.clone()), cx)
                        })),
                );
                "先确认这是你的设备，再比对安全码。".to_string()
            } else if let Some(code) = request.code.clone() {
                let text = format!("请在新设备上核对安全码  {code}");
                let manage = request.management_selected(self.manage_join.as_ref());
                if !request.is_node {
                    offers_management = true;
                    let selection = (id.clone(), code.clone());
                    actions = actions.child(
                        Button::new(SharedString::from(format!("manage-{id}")))
                            .label(if manage {
                                "已选择设为管理设备"
                            } else {
                                MANAGE
                            })
                            .small()
                            .ghost()
                            .selected(manage)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.manage_join = (!manage).then(|| selection.clone());
                                cx.notify();
                            })),
                    );
                }
                actions = actions.child(
                    Button::new(SharedString::from(format!("allow-{id}")))
                        .label(if manage {
                            "一致，允许加入并管理"
                        } else {
                            "一致，允许加入"
                        })
                        .small()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.manage_join = None;
                            this.send(
                                Command::ApproveJoin {
                                    id: id.clone(),
                                    code: code.clone(),
                                    manage,
                                },
                                cx,
                            )
                        })),
                );
                text
            } else {
                "等待对端显示安全码。请在发起比对的管理设备上刷新。".to_string()
            };
            let kind = if request.is_node {
                "节点"
            } else {
                "客户端"
            };
            rows = rows.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(palette.border)
                    .child(format!("{}（{kind}）申请加入", request.name))
                    .child(div().text_sm().child(description))
                    .when(offers_management, |card| {
                        card.child(
                            div()
                                .text_xs()
                                .text_color(palette.muted)
                                .child(format!("{MANAGE}：{MANAGE_HINT}")),
                        )
                    })
                    .child(actions),
            );
        }
        rows = rows.children(self.render_members(palette, cx));

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(rows))
            .into_any_element()
    }

    pub(crate) fn render_node_settings_view(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
                            .child("本机节点与设置"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child("查看本机桌面宿主状态、已连接节点设置与执行代理探测结果。"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("node-settings-load-local")
                            .label("读取当前节点设置")
                            .small()
                            .w_auto()
                            .disabled(!self.state.connected)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send(Command::LoadNodeSettings(None), cx);
                            })),
                    )
                    .child(
                        Button::new("node-settings-probe-local")
                            .label("探测当前节点代理")
                            .small()
                            .w_auto()
                            .disabled(!self.state.connected)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send(
                                    Command::ProbeProviders {
                                        target_node: None,
                                        provider: None,
                                    },
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("node-settings-to-devices")
                            .label("查看全部设备与节点")
                            .ghost()
                            .small()
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.navigate(Route::Devices, cx);
                            })),
                    ),
            );

        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .children(self.render_security(palette, cx));

        if let Some(host) = &self.state.host_snapshot {
            let mode_label = match host.node_mode {
                crate::host::NodeMode::Undecided => "未选择",
                crate::host::NodeMode::Controller => "远程控制模式",
                crate::host::NodeMode::Local => "本机节点模式",
            };
            let selected_label = host
                .selected
                .as_ref()
                .map(|n| format!("{} ({})", short_id(&n.device_id), n.data_dir.display()))
                .unwrap_or_else(|| "未选择本机节点".into());
            body = body.child(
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
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child("桌面宿主与运行时"),
                    )
                    .child(div().text_xs().text_color(palette.muted).child(format!(
                        "节点模式：{mode_label} · 已选本机节点：{selected_label}"
                    )))
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(format!(
                                "连接状态：{} · 网络：{}",
                                self.state.status_label,
                                self.state
                                    .network_id
                                    .as_deref()
                                    .map(short_id)
                                    .unwrap_or("未加入")
                            )),
                    ),
            );
        }

        if let Some(json_str) = self.state.node_settings_json.get("local") {
            body = body.child(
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
                            .text_color(palette.muted)
                            .child("当前节点设置"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.foreground)
                            .child(json_str.clone()),
                    ),
            );
        }

        if let Some(json_str) = self.state.probe_results_json.get("local") {
            body = body.child(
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
                            .text_color(palette.muted)
                            .child("当前节点代理探测"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.foreground)
                            .child(json_str.clone()),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(body))
            .into_any_element()
    }
}

pub(crate) fn parse_roots(raw: &str) -> Vec<PathBuf> {
    raw.split([',', '，', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::parse_roots;
    use std::path::PathBuf;

    #[test]
    fn only_the_explicitly_selected_client_and_challenge_can_grant_management() {
        let mut client = crate::ui::JoinReview {
            id: "request".into(),
            name: "client".into(),
            pending: false,
            is_node: false,
            code: Some("123456".into()),
        };
        assert!(!client.management_selected(None));
        let choice = ("request".to_owned(), "123456".to_owned());
        assert!(client.management_selected(Some(&choice)));
        client.is_node = true;
        assert!(!client.management_selected(Some(&choice)));
        client.is_node = false;
        client.code = Some("234567".into());
        assert!(!client.management_selected(Some(&choice)));
        client.code = Some("123456".into());
        client.id = "different".into();
        assert!(!client.management_selected(Some(&choice)));
    }

    #[test]
    fn parses_comma_and_newline_roots() {
        let parsed = parse_roots("/a/b, /c/d\n/e/f，/g/h\n  ");
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/a/b"),
                PathBuf::from("/c/d"),
                PathBuf::from("/e/f"),
                PathBuf::from("/g/h"),
            ]
        );
    }
}
