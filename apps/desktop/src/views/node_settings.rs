//! One Node's allowed folders and execution agents, worded as on the web and the phone
//! (`packages/client/src/node-settings.ts`).
use crate::{app::Desktop, theme::Palette, views::backend::Command};
use anyhow::{Context as _, Result};
use gpui_kit::{
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        input::Input,
    },
    *,
};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug)]
pub enum SettingsAction {
    Load,
    SaveRoots(Vec<PathBuf>),
    SetProvider { provider: String, enabled: bool },
    Probe,
}

impl SettingsAction {
    pub fn is_write(&self) -> bool {
        matches!(self, Self::SaveRoots(_) | Self::SetProvider { .. })
    }

    fn progress(&self) -> &'static str {
        match self {
            Self::Load => "正在读取节点设置…",
            Self::Probe => "正在检查…",
            _ => "正在保存…",
        }
    }

    fn done(&self) -> Option<&'static str> {
        match self {
            Self::Load => None,
            Self::Probe => Some("已重新检查执行代理。"),
            _ => Some("已保存。"),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
struct Roots {
    roots: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct NodeSettings {
    settings: Roots,
    providers: Vec<Provider>,
    suggested_roots: Vec<String>,
    #[serde(default)]
    display_paths: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Provider {
    provider: String,
    label: String,
    execution: bool,
    execution_model: Option<String>,
    readiness: Readiness,
}

#[derive(Clone, Debug, Deserialize)]
struct Readiness {
    state: String,
    issue: Option<Issue>,
}

#[derive(Clone, Debug, Deserialize)]
struct Issue {
    code: String,
}

impl Readiness {
    fn status(&self) -> (&'static str, Option<&'static str>) {
        let code = self.issue.as_ref().map_or("", |issue| issue.code.as_str());
        match (self.state.as_str(), code) {
            ("ready", _) => ("就绪", None),
            ("starting", _) => ("启动中", None),
            ("needs_setup", "not_installed") => ("未安装", Some("在这个节点上找不到程序。")),
            ("needs_setup", "config_invalid") => {
                ("需配置", Some("读不了配置，请在这个节点上检查。"))
            }
            ("needs_setup", "missing_credential") => {
                ("缺密钥", Some("请在这个节点上设置认证信息。"))
            }
            ("needs_setup", "launch_failed") => {
                ("启动失败", Some("程序没能启动，请在这个节点上检查。"))
            }
            ("needs_setup", "sign_in_required") => {
                ("需登录", Some("请在这个节点上登录或设置 API 密钥。"))
            }
            ("needs_setup", "model_unavailable") => {
                ("模型不可用", Some("所选模型不可用，请检查模型设置。"))
            }
            ("needs_setup", _) => ("需配置", None),
            (_, "launch_unverified") => ("未检查", None),
            _ => ("可用", None),
        }
    }
}

impl NodeSettings {
    fn parse(value: Value) -> Result<Self> {
        serde_json::from_value(value).context("节点返回的设置格式不对。")
    }

    fn shown<'a>(&'a self, path: &'a str) -> &'a str {
        self.display_paths.get(path).map_or(path, String::as_str)
    }

    fn roots_with(&self, path: &str) -> Vec<PathBuf> {
        self.settings
            .roots
            .iter()
            .map(PathBuf::from)
            .chain([PathBuf::from(path.trim())])
            .collect()
    }

    fn roots_without(&self, path: &str) -> Vec<PathBuf> {
        self.settings
            .roots
            .iter()
            .filter(|root| *root != path)
            .map(PathBuf::from)
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
struct Outcome {
    error: Option<String>,
    notice: Option<&'static str>,
}

/// The settings panel open for one Node.
#[derive(Clone, Debug, Default)]
pub struct NodeSettingsPanel {
    pub node: String,
    settings: Option<NodeSettings>,
    busy: Option<&'static str>,
    /// Each section keeps its own outcome, so acting in one never moves the other's controls.
    roots: Outcome,
    providers: Outcome,
    /// Whether the latest action was about folders.
    in_roots: bool,
}

impl NodeSettingsPanel {
    pub fn begin(&mut self, node: &str, action: &SettingsAction) {
        if self.node != node {
            *self = Self {
                node: node.to_owned(),
                ..Self::default()
            };
        }
        self.busy = Some(action.progress());
        self.in_roots = matches!(action, SettingsAction::SaveRoots(_));
        if matches!(action, SettingsAction::Load) {
            self.roots = Outcome::default();
        }
        *self.outcome() = Outcome::default();
    }

    fn outcome(&mut self) -> &mut Outcome {
        if self.in_roots {
            &mut self.roots
        } else {
            &mut self.providers
        }
    }

    pub fn finish(&mut self, action: &SettingsAction, result: Result<Value>) {
        #[derive(Deserialize)]
        struct Probed {
            providers: Vec<Provider>,
        }
        self.busy = None;
        let applied = result.and_then(|value| {
            match (action, self.settings.as_mut()) {
                (SettingsAction::Probe, Some(settings)) => {
                    settings.providers = serde_json::from_value::<Probed>(value)
                        .context("节点返回的设置格式不对。")?
                        .providers;
                }
                _ => self.settings = Some(NodeSettings::parse(value)?),
            }
            Ok(())
        });
        match applied {
            Ok(()) => self.outcome().notice = action.done(),
            Err(err) => self.outcome().error = Some(error_text(action, &format!("{err:#}"))),
        }
    }

    /// A write that may have landed shows what the Node holds now and is never sent again.
    pub fn unconfirmed(&mut self, current: Option<Value>) {
        self.busy = None;
        self.settings = current.and_then(|value| NodeSettings::parse(value).ok());
        self.outcome().error =
            Some("这次修改的结果还没确认。请看刷新后的设置，再决定是否重试。".into());
    }
}

fn error_text(action: &SettingsAction, raw: &str) -> String {
    if raw.starts_with("节点返回的设置格式不对") {
        "节点返回的设置格式不对。".into()
    } else if raw.contains("project root") {
        "文件夹不存在，或不是这个节点上的绝对路径。".into()
    } else if raw.contains("management permission") || raw.contains("management client") {
        "只有管理设备能做这个操作。".into()
    } else {
        let what = match action {
            SettingsAction::Load => "读取节点设置",
            SettingsAction::Probe => "检查执行代理",
            _ => "保存设置",
        };
        format!("{what}没有成功：{raw}")
    }
}

fn command(node: &str, action: SettingsAction) -> Command {
    Command::NodeSettings {
        node: node.to_owned(),
        action,
    }
}

impl Desktop {
    pub(crate) fn render_node_settings_panel(
        &self,
        panel: &NodeSettingsPanel,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locked = panel.busy.is_some() || !self.state.connected;
        let button = |id: String, label: String, action: SettingsAction| {
            let node = panel.node.clone();
            Button::new(SharedString::from(id))
                .label(label)
                .small()
                .w_auto()
                .disabled(locked)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.send(command(&node, action.clone()), cx);
                }))
        };
        let hint = |text: String| div().text_xs().text_color(palette.text_muted).child(text);
        let heading = |text: &'static str| {
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.foreground)
                .child(text)
        };
        let row = || {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
        };

        let mut body = div()
            .p_3()
            .rounded_md()
            .bg(palette.surface_muted)
            .border_1()
            .border_color(palette.border)
            .flex()
            .flex_col()
            .gap_2();
        // Shown below the controls it answers, so they stay put under the pointer.
        let outcome = |in_roots: bool| {
            let outcome = if in_roots {
                &panel.roots
            } else {
                &panel.providers
            };
            if let Some(progress) = panel.busy.filter(|_| panel.in_roots == in_roots) {
                Some(hint(progress.into()))
            } else if let Some(error) = &outcome.error {
                Some(
                    div()
                        .text_sm()
                        .text_color(palette.danger)
                        .child(error.clone()),
                )
            } else {
                outcome.notice.map(|notice| hint(notice.into()))
            }
        };
        let Some(settings) = &panel.settings else {
            body = body.children(outcome(panel.in_roots));
            if panel.busy.is_none() {
                body = body.child(div().flex().child(button(
                    "node-settings-retry".into(),
                    "刷新".into(),
                    SettingsAction::Load,
                )));
            }
            return body.into_any_element();
        };

        body = body
            .child(heading("允许的工作目录"))
            .child(hint("执行代理只能在这些目录里工作。".into()));
        let node = panel.node.clone();
        let current = settings.clone();
        // Above the list, so a folder added or removed never moves 移除 to where 添加 was.
        body = body
            .child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.node_roots_input).aria_label("添加目录")),
                    )
                    .child(
                        Button::new("node-root-add")
                            .label("添加")
                            .primary()
                            .small()
                            .w_auto()
                            .disabled(locked)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let path = this.node_roots_input.read(cx).value().to_string();
                                if !path.trim().is_empty() {
                                    this.send(
                                        command(
                                            &node,
                                            SettingsAction::SaveRoots(current.roots_with(&path)),
                                        ),
                                        cx,
                                    );
                                }
                            })),
                    ),
            )
            .children(outcome(true));
        if settings.settings.roots.is_empty() {
            body = body.child(hint("还没有允许的工作目录。".into()));
        }
        for (index, root) in settings.settings.roots.iter().enumerate() {
            body = body.child(
                row()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_sm()
                            .child(settings.shown(root).to_owned()),
                    )
                    .child(
                        button(
                            format!("node-root-remove-{index}"),
                            "移除".into(),
                            SettingsAction::SaveRoots(settings.roots_without(root)),
                        )
                        .ghost(),
                    ),
            );
        }
        if !settings.suggested_roots.is_empty() {
            let mut suggested = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(hint("建议添加".into()));
            for (index, root) in settings.suggested_roots.iter().enumerate() {
                suggested = suggested.child(button(
                    format!("node-root-suggest-{index}"),
                    settings.shown(root).to_owned(),
                    SettingsAction::SaveRoots(settings.roots_with(root)),
                ));
            }
            body = body.child(suggested);
        }

        body = body
            .child(row().pt_2().child(heading("执行代理")).child(button(
                "node-settings-probe".into(),
                "检查可用性".into(),
                SettingsAction::Probe,
            )))
            .child(hint("启用后，这个节点可以用它执行工单。".into()));
        for provider in &settings.providers {
            let (status, detail) = provider.readiness.status();
            let color = match provider.readiness.state.as_str() {
                "ready" => palette.success,
                "needs_setup" => palette.warning,
                _ => palette.text_muted,
            };
            let mut info = div().flex().flex_col().min_w_0().flex_1().child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().child(provider.label.clone()))
                    .child(hint(
                        if provider.execution {
                            "已启用"
                        } else {
                            "未启用"
                        }
                        .into(),
                    ))
                    .child(div().text_xs().text_color(color).child(status)),
            );
            if let Some(detail) = detail {
                info = info.child(hint(detail.into()));
            }
            if let Some(model) = &provider.execution_model {
                info = info.child(hint(format!("模型：{model}")));
            }
            body = body.child(
                row().child(info).child(button(
                    format!("node-provider-{}", provider.provider),
                    if provider.execution {
                        "停用"
                    } else {
                        "启用"
                    }
                    .into(),
                    SettingsAction::SetProvider {
                        provider: provider.provider.clone(),
                        enabled: !provider.execution,
                    },
                )),
            );
        }
        body.children(outcome(false)).into_any_element()
    }

    pub(crate) fn open_node_settings(
        &mut self,
        node: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.node_roots_target.as_deref() != Some(node.as_str()) {
            self.node_roots_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.node_roots_target = Some(node.clone());
        self.send(command(&node, SettingsAction::Load), cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{NodeSettingsPanel, SettingsAction};
    use serde_json::{Value, json};
    use std::path::PathBuf;

    fn provider(execution: bool, readiness: Value) -> Value {
        json!({
            "provider": "codex", "label": "Codex", "execution": execution,
            "execution_model": null, "bin": "codex", "env_keys": [],
            "readiness": readiness, "probe": {},
        })
    }

    fn reply() -> Value {
        json!({
            "settings": {"roots": ["/home/me/a,b"]},
            "providers": [provider(false, json!({"state": "needs_setup", "issue": {"stage": "install", "code": "not_installed"}}))],
            "suggested_roots": ["/srv"],
            "display_paths": {"/home/me/a,b": "~/a,b"},
        })
    }

    #[test]
    fn panel_shows_progress_then_readable_settings() {
        let mut panel = NodeSettingsPanel::default();
        panel.begin("n1", &SettingsAction::Load);
        assert!(panel.busy.is_some() && panel.settings.is_none());
        panel.finish(&SettingsAction::Load, Ok(reply()));
        assert!(panel.busy.is_none());
        let settings = panel.settings.as_ref().unwrap();
        assert_eq!(settings.shown("/home/me/a,b"), "~/a,b");
        assert_eq!(settings.providers[0].readiness.status().0, "未安装");
        assert_eq!(
            settings.roots_with(" /srv "),
            vec![PathBuf::from("/home/me/a,b"), PathBuf::from("/srv")]
        );
        assert!(settings.roots_without("/home/me/a,b").is_empty());

        panel.begin("n1", &SettingsAction::Probe);
        panel.finish(
            &SettingsAction::Probe,
            Ok(json!({"providers": [provider(true, json!({"state": "ready"}))]})),
        );
        let settings = panel.settings.as_ref().unwrap();
        assert!(settings.providers[0].execution);
        assert_eq!(settings.providers[0].readiness.status(), ("就绪", None));
        assert_eq!(settings.settings.roots.len(), 1);
        assert!(panel.providers.notice.is_some());
    }

    #[test]
    fn failures_stay_readable_and_another_node_starts_clean() {
        let mut panel = NodeSettingsPanel::default();
        panel.begin("n1", &SettingsAction::Load);
        panel.finish(&SettingsAction::Load, Ok(reply()));
        let save = SettingsAction::SaveRoots(vec![]);
        panel.begin("n1", &save);
        panel.finish(&save, Err(anyhow::anyhow!("project root does not exist")));
        assert_eq!(
            panel.roots.error.as_deref(),
            Some("文件夹不存在，或不是这个节点上的绝对路径。")
        );
        assert!(panel.settings.is_some());

        panel.begin("n1", &SettingsAction::Probe);
        panel.finish(&SettingsAction::Probe, Ok(json!({"providers": []})));
        assert!(panel.roots.error.is_some() && panel.providers.notice.is_some());

        panel.begin("n1", &save);
        assert!(panel.providers.notice.is_some());
        panel.unconfirmed(None);
        assert!(panel.settings.is_none() && panel.busy.is_none());
        assert!(panel.roots.error.as_deref().unwrap().contains("还没确认"));

        panel.begin("n1", &SettingsAction::Load);
        assert!(panel.roots.error.is_none() && panel.providers.notice.is_none());
        panel.begin("n2", &SettingsAction::Load);
        panel.finish(&SettingsAction::Load, Ok(json!({})));
        assert_eq!(
            panel.providers.error.as_deref(),
            Some("节点返回的设置格式不对。")
        );
    }
}

#[cfg(all(test, feature = "native-ui-tests"))]
mod layout_tests {
    use super::{NodeSettingsPanel, SettingsAction};
    use crate::{
        app::Desktop,
        ui::{DesktopState, Route},
        views::backend::Command,
    };
    use gpui_kit::{
        AppContext, Bounds, Pixels, SharedString, TestAppContext, WindowOptions, px, size,
        test::TestWindowExt,
    };
    use serde_json::json;
    use std::{path::PathBuf, sync::Arc};
    use tokio::sync::{mpsc, watch};

    #[gpui_kit::test]
    fn outcomes_leave_the_add_and_provider_buttons_in_place(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (tx, mut commands) = mpsc::unbounded_channel();
        let (_events, event_rx) = mpsc::unbounded_channel();
        let reply = |roots: &[&str]| {
            json!({
                "settings": {"roots": roots}, "suggested_roots": [],
                "providers": [{"provider": "codex", "label": "Codex", "execution": false,
                    "execution_model": null, "readiness": {"state": "ready", "issue": null}}],
            })
        };
        let mut panel = NodeSettingsPanel::default();
        panel.begin("n1", &SettingsAction::Load);
        panel.finish(&SettingsAction::Load, Ok(reply(&["/srv"])));
        let state = |panel: &NodeSettingsPanel| {
            Arc::new(DesktopState {
                connected: true,
                connected_node_id: Some("n1".into()),
                node_settings: panel.clone(),
                ..Default::default()
            })
        };
        let (_snapshots, snapshot_rx) = watch::channel(state(&panel));
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| Desktop::new(tx, event_rx, snapshot_rx, window, cx))
            })
            .unwrap()
        });
        cx.simulate_window_resize(window, size(px(1200.), px(1600.)));
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.navigate(Route::Node, cx);
                    view.open_node_settings("n1".into(), window, cx);
                    view.node_roots_input
                        .update(cx, |input, cx| input.set_value("/missing", window, cx));
                });
            })
            .unwrap();
        let show = |cx: &mut TestAppContext, panel: &NodeSettingsPanel| -> Vec<Bounds<Pixels>> {
            view.update(cx, |view, _| view.state = state(panel));
            window
                .update(cx, |_, window, cx| {
                    window.render_frame(cx);
                    ["node-root-add", "node-root-remove-0", "node-provider-codex"]
                        .map(|id| window.find(SharedString::from(id)).bounds())
                        .to_vec()
                })
                .unwrap()
        };

        let before = show(cx, &panel);
        let save = SettingsAction::SaveRoots(vec![]);
        panel.begin("n1", &SettingsAction::Probe);
        assert_eq!(show(cx, &panel), before);
        panel.finish(&SettingsAction::Probe, Err(anyhow::anyhow!("down")));
        assert_eq!(show(cx, &panel), before);

        panel.begin("n1", &save);
        assert_eq!(show(cx, &panel)[0], before[0]);
        panel.finish(&save, Err(anyhow::anyhow!("project root does not exist")));
        let failed = show(cx, &panel);
        assert_eq!(failed[0], before[0]);
        assert!(failed[1].origin.y > before[1].origin.y);

        while commands.try_recv().is_ok() {}
        window
            .update(cx, |_, window, cx| window.click("node-root-add", cx))
            .unwrap();
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::NodeSettings { action: SettingsAction::SaveRoots(roots), .. })
                if roots == [PathBuf::from("/srv"), PathBuf::from("/missing")]
        ));

        panel.begin("n1", &SettingsAction::Probe);
        assert_eq!(show(cx, &panel), failed);
        panel.finish(&SettingsAction::Probe, Err(anyhow::anyhow!("down")));
        assert_eq!(show(cx, &panel), failed);

        panel.begin("n1", &save);
        panel.finish(&save, Ok(reply(&["/srv", "/more"])));
        assert_eq!(show(cx, &panel)[0], before[0]);
    }
}
