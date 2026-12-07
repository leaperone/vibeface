use crate::{
    app::Desktop,
    views::{backend::Command, forms::Editor},
};
use gpui_kit::{
    component::{
        Sizable,
        button::{Button, ButtonVariants},
        input::Input,
    },
    *,
};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use vibeface_client::{BackupPolicy, ManagerSettings, Provider};

/// Labels shared with the Web and Mobile node settings screens.
pub fn provider_name(provider: &Provider) -> &'static str {
    match provider {
        Provider::Codex => "Codex",
        Provider::Cursor => "Cursor",
        Provider::Claude => "Claude Code",
        Provider::Pi => "pi",
        Provider::Opencode => "opencode",
        Provider::Antigravity => "Antigravity",
    }
}

pub fn provider_ids() -> [Provider; 6] {
    [
        Provider::Codex,
        Provider::Cursor,
        Provider::Claude,
        Provider::Pi,
        Provider::Opencode,
        Provider::Antigravity,
    ]
}

fn provider_from_name(name: &str) -> Option<Provider> {
    provider_ids()
        .into_iter()
        .find(|provider| provider_name(provider) == name)
}

fn provider_status_label(status: &str) -> &'static str {
    match status {
        "ready" => "就绪",
        "starting" => "启动中",
        "needs_setup" => "需配置",
        "off" => "未启用",
        "unverified" => "未验证",
        "missing" => "未安装",
        _ => "未验证",
    }
}

pub fn effort_label(effort: Option<&str>) -> &'static str {
    match effort {
        None | Some("") => "自动",
        Some("none") | Some("off") => "关闭",
        Some("minimal") => "极简",
        Some("low") => "低",
        Some("medium") => "中",
        Some("high") => "高",
        Some("xhigh") => "很高",
        Some("max") => "最高",
        Some(_) => "自定义",
    }
}

pub fn effort_options(provider: &Provider) -> &'static [&'static str] {
    match provider {
        Provider::Codex => &["none", "minimal", "low", "medium", "high", "xhigh"],
        Provider::Claude => &["low", "medium", "high", "max"],
        Provider::Pi => &["off", "minimal", "low", "medium", "high", "xhigh"],
        Provider::Antigravity => &["low", "medium", "high", "xhigh", "max"],
        Provider::Cursor | Provider::Opencode => &[],
    }
}

/// Mirrors `packages/client/src/lib/node.ts:460-477`.
pub fn validate_backup_policy(policy: &BackupPolicy) -> Result<(), &'static str> {
    if policy.candidates.len() > 5 {
        return Err("备用策略需要 1 至 5 个不同的模型。");
    }
    let mut seen = HashSet::new();
    for candidate in &policy.candidates {
        let key = format!("{}:{}", provider_name(&candidate.provider), candidate.model);
        if !seen.insert(key) {
            return Err("备用策略需要 1 至 5 个不同的模型。");
        }
    }
    if policy.automatic && policy.candidates.is_empty() {
        return Err("备用策略需要 1 至 5 个不同的模型。");
    }
    Ok(())
}

/// Applies a model pick to the manager, preserving the Web cursor invariant.
pub fn manager_after_model_pick(
    manager: &ManagerSettings,
    next_model: &str,
    provider_controlled: bool,
) -> Option<ManagerSettings> {
    if next_model == manager.model {
        return None;
    }
    if matches!(manager.provider, Provider::Cursor) && next_model.trim().is_empty() {
        return None;
    }
    let mut next = manager.clone();
    next.model = next_model.to_owned();
    if provider_controlled {
        next.reasoning_effort = None;
    }
    Some(next)
}

pub fn role_label(simple: bool, agent: bool, execution: bool) -> &'static str {
    if simple && agent {
        "主力"
    } else if agent {
        "对话"
    } else if execution {
        "执行"
    } else {
        "未启用"
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiModelChoice {
    pub id: String,
    pub name: String,
    pub effort_options: Vec<String>,
    pub default: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiProviderState {
    pub provider: String,
    pub status: String,
    pub issue: Option<String>,
    pub agent: bool,
    pub execution: bool,
    pub execution_model: String,
    pub models: Vec<AiModelChoice>,
    pub setup_command: Option<String>,
    pub bin: String,
    pub workspace: String,
    pub app_server_mode: Option<String>,
    pub socket: Option<String>,
    pub env: Vec<(String, bool)>,
    pub endpoint: Option<AiEndpointState>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiEndpointState {
    pub protocol: String,
    pub base_url: String,
    pub models: Vec<String>,
    pub has_api_key: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiToolDetail {
    pub provider: String,
    pub advanced: bool,
}

#[derive(Clone, Debug, Default)]
pub struct AiSettingsState {
    pub settings: Option<vibeface_client::NodeSettings>,
    pub providers: Vec<AiProviderState>,
    pub roots: Vec<PathBuf>,
    pub selected_tool: Option<AiToolDetail>,
    pub multi_tool: bool,
    pub busy: Option<String>,
    pub needs_read: bool,
    pub error: Option<String>,
}

impl AiSettingsState {
    pub fn reconcile(&mut self, settings: vibeface_client::NodeSettings) {
        self.roots = settings.roots.clone();
        self.multi_tool = settings
            .manager
            .as_ref()
            .is_some_and(|manager| !manager.backup.candidates.is_empty());
        self.settings = Some(settings);
        self.needs_read = false;
        self.error = None;
    }

    pub fn set_error(&mut self, message: impl Into<String>) {
        self.busy = None;
        self.needs_read = true;
        self.error = Some(message.into());
    }

    pub fn apply_provider_read(
        &mut self,
        provider: Provider,
        probe: bool,
        value: &serde_json::Value,
    ) {
        let key = provider_name(&provider).to_owned();
        let index = self.providers.iter().position(|item| item.provider == key);
        let index = index.unwrap_or_else(|| {
            self.providers.push(AiProviderState {
                provider: key.clone(),
                ..Default::default()
            });
            self.providers.len() - 1
        });
        let state = &mut self.providers[index];
        if probe {
            state.status = value
                .get("state")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unverified")
                .to_owned();
            state.issue = value
                .get("issue")
                .and_then(|issue| issue.get("code"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            state.setup_command = value
                .get("setup")
                .and_then(|setup| setup.get("command"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            state.bin = value
                .get("bin")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            state.workspace = value
                .get("workspace")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            state.app_server_mode = value
                .get("app_server")
                .and_then(|item| item.get("mode"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            state.socket = value
                .get("app_server")
                .and_then(|item| item.get("socket"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            state.env = value
                .get("env")
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            Some((
                                item.get("name")?.as_str()?.to_owned(),
                                item.get("set")
                                    .and_then(serde_json::Value::as_bool)
                                    .unwrap_or(false),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            state.endpoint = value.get("endpoint").map(|endpoint| AiEndpointState {
                protocol: endpoint
                    .get("protocol")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                base_url: endpoint
                    .get("base_url")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                models: endpoint
                    .get("models")
                    .and_then(serde_json::Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                has_api_key: endpoint
                    .get("has_api_key")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            });
        } else if let Some(models) = value.get("models").and_then(serde_json::Value::as_array) {
            state.models = models
                .iter()
                .filter_map(|model| {
                    Some(AiModelChoice {
                        id: model.get("id")?.as_str()?.to_owned(),
                        name: model
                            .get("name")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        effort_options: model
                            .get("effort")
                            .and_then(|effort| effort.get("options"))
                            .and_then(serde_json::Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(serde_json::Value::as_str)
                                    .map(str::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default(),
                        default: model
                            .get("default")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect();
        }
    }

    pub fn select_tool(&mut self, provider: Provider, advanced: bool) {
        self.selected_tool = Some(AiToolDetail {
            provider: provider_name(&provider).into(),
            advanced,
        });
    }

    pub fn close_tool(&mut self) {
        self.selected_tool = None;
    }

    pub fn manager_model_pick(&mut self, model: &str, provider_controlled: bool) -> bool {
        let Some(manager) = self
            .settings
            .as_ref()
            .and_then(|settings| settings.manager.as_ref())
        else {
            return false;
        };
        let Some(next) = manager_after_model_pick(manager, model, provider_controlled) else {
            return false;
        };
        if let Some(settings) = self.settings.as_mut() {
            settings.manager = Some(next);
        }
        true
    }
}

impl Desktop {
    /// Native Arc-style entry point for Node AI settings.
    ///
    /// The live settings are owned by the Node operator and are read through the
    /// existing settings commands. This view keeps all providers in one place and
    /// exposes the same labels and actions as the Web screen.
    #[allow(dead_code)]
    pub(crate) fn ai_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let multi_tool = self.snapshot.nodes.iter().any(|node| node.online);
        let title = if multi_tool {
            "对话协调"
        } else {
            "主力 AI"
        };
        let description = if multi_tool {
            "选 1 个 AI 负责回复与派活"
        } else {
            "选 1 个 AI 负责回复与执行"
        };
        let mut page = self
            .page()
            .child(self.row(title, description))
            .child(self.button(
                "ai-settings-refresh",
                "读取当前设置",
                Command::AiReadSettings,
                cx,
            ))
            .child(
                Button::new("ai-root-add")
                    .label("添加")
                    .w_auto()
                    .on_click(cx.listener(|this, _, _, cx| {
                        let mut roots = this.ai_settings.roots.clone();
                        roots.push(PathBuf::from("."));
                        let settings = vibeface_client::NodeSettings {
                            roots,
                            manager: this
                                .ai_settings
                                .settings
                                .as_ref()
                                .and_then(|s| s.manager.clone()),
                        };
                        this.send(Command::AiNodeSettings(settings), cx);
                    })),
            )
            .child(self.ask("ai-simplify", "关闭多工具协作", Command::AiSimplify, cx))
            .child(self.row(
                "默认模型",
                "选择模型后立即保存；手动输入…支持自定义模型名。",
            ));

        let mut model_choices = div().flex().flex_wrap().gap_2();
        for provider in provider_ids() {
            let label = format!("{} · 自动", provider_name(&provider));
            let settings = vibeface_client::NodeSettings {
                roots: vec![],
                manager: Some(ManagerSettings {
                    provider: provider.clone(),
                    workspace: PathBuf::from("."),
                    model: String::new(),
                    reasoning_effort: None,
                    backup: BackupPolicy::default(),
                }),
            };
            model_choices = model_choices.child(
                self.button(
                    format!("ai-model-{}", provider_name(&provider)),
                    label,
                    Command::AiNodeSettings(settings),
                    cx,
                )
                .primary(),
            );
            if let Some(state) = self
                .ai_settings
                .providers
                .iter()
                .find(|item| item.provider == provider_name(&provider))
                && let Some(current) = self.ai_settings.settings.as_ref()
            {
                for model in &state.models {
                    let manager = current.manager.clone().unwrap_or(ManagerSettings {
                        provider: provider.clone(),
                        workspace: PathBuf::from("."),
                        model: String::new(),
                        reasoning_effort: None,
                        backup: BackupPolicy::default(),
                    });
                    let mut next = manager.clone();
                    next.provider = provider.clone();
                    next.model = model.id.clone();
                    model_choices = model_choices.child(self.button(
                        format!("ai-manager-model-{}-{}", provider_name(&provider), model.id),
                        model.name.clone(),
                        Command::AiNodeSettings(vibeface_client::NodeSettings {
                            roots: current.roots.clone(),
                            manager: Some(next),
                        }),
                        cx,
                    ));
                }
            }
            if let Some(state) = self
                .ai_settings
                .providers
                .iter()
                .find(|item| item.provider == provider_name(&provider))
            {
                for model in &state.models {
                    let settings = vibeface_client::ProviderSettings {
                        provider: provider.clone(),
                        bot: None,
                        execution: None,
                        execution_model: Some(model.id.clone()),
                        bin: None,
                        app_server: None,
                        opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
                        connect_local: false,
                        env: BTreeMap::new(),
                    };
                    model_choices = model_choices.child(self.button(
                        format!("ai-execution-model-{}", model.id),
                        model.name.clone(),
                        Command::AiProviderSettings(settings),
                        cx,
                    ));
                }
            }
        }
        let mut effort_choices = div().flex().flex_wrap().gap_2().child("思考深度");
        if let Some(settings) = self.ai_settings.settings.as_ref()
            && let Some(manager) = settings.manager.as_ref()
        {
            let provider = manager.provider.clone();
            let mut options: Vec<Option<String>> = vec![None];
            if let Some(state) = self
                .ai_settings
                .providers
                .iter()
                .find(|item| item.provider == provider_name(&provider))
            {
                for model in &state.models {
                    for effort in &model.effort_options {
                        if !options
                            .iter()
                            .any(|current| current.as_deref() == Some(effort))
                        {
                            options.push(Some(effort.clone()));
                        }
                    }
                }
            }
            if options.len() == 1 {
                options.extend(
                    effort_options(&provider)
                        .iter()
                        .map(|effort| Some((*effort).to_owned())),
                );
            }
            for effort in options {
                let mut next = manager.clone();
                next.reasoning_effort = effort.clone();
                effort_choices = effort_choices.child(self.button(
                    format!("ai-effort-{}", effort.as_deref().unwrap_or("auto")),
                    effort_label(effort.as_deref()),
                    Command::AiNodeSettings(vibeface_client::NodeSettings {
                        roots: settings.roots.clone(),
                        manager: Some(next),
                    }),
                    cx,
                ));
            }
        }
        page = page.child(model_choices).child(effort_choices);

        if multi_tool
            && let Some(settings) = self.ai_settings.settings.as_ref()
            && let Some(manager) = settings.manager.as_ref()
        {
            let automatic = manager.backup.automatic;
            let toggle = {
                let mut next = manager.clone();
                next.backup.automatic = !automatic;
                self.button(
                    "ai-backup-toggle",
                    "自动尝试备用模型",
                    Command::AiNodeSettings(vibeface_client::NodeSettings {
                        roots: settings.roots.clone(),
                        manager: Some(next),
                    }),
                    cx,
                )
            };
            let mut backups = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(toggle)
                .child("原回合未执行时按顺序尝试一次");
            for (index, candidate) in manager.backup.candidates.iter().enumerate() {
                let mut next = manager.clone();
                next.backup.candidates.remove(index);
                backups = backups.child(
                    self.row(
                        format!("备用 AI {}", index + 1),
                        format!(
                            "{} · {} · {}",
                            provider_name(&candidate.provider),
                            candidate.model,
                            effort_label(candidate.reasoning_effort.as_deref())
                        ),
                    )
                    .child(self.button(
                        format!("ai-backup-remove-{index}"),
                        "移除",
                        Command::AiNodeSettings(vibeface_client::NodeSettings {
                            roots: settings.roots.clone(),
                            manager: Some(next),
                        }),
                        cx,
                    )),
                );
            }
            if manager.backup.candidates.len() < 5 {
                page = page.child(backups).child(self.button(
                    "ai-backup-add",
                    "添加",
                    Command::AiReadSettings,
                    cx,
                ));
            } else {
                page = page.child(backups);
            }
        }

        let mut tools = div().flex().flex_col().gap_3().w_full();
        for provider in provider_ids() {
            let name = provider_name(&provider);
            let id = format!("ai-provider-{}", name.to_lowercase().replace(' ', "-"));
            let status = self
                .ai_settings
                .providers
                .iter()
                .find(|item| item.provider == name)
                .map(|item| item.status.as_str())
                .filter(|status| !status.is_empty())
                .unwrap_or("尚未检查");
            let mut row = self.row(
                name,
                if multi_tool {
                    format!("{status} · 开启开关即可参与执行任务")
                } else {
                    format!("{status} · 点一项查看状态或配置")
                },
            );
            let execution_enabled = self
                .ai_settings
                .providers
                .iter()
                .find(|item| item.provider == name)
                .is_some_and(|item| item.execution);
            let settings = vibeface_client::ProviderSettings {
                provider: provider.clone(),
                bot: None,
                execution: Some(!execution_enabled),
                execution_model: None,
                bin: None,
                app_server: None,
                opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
                connect_local: false,
                env: std::collections::BTreeMap::new(),
            };
            row = row.child(
                self.button(
                    format!("{id}-execution"),
                    if multi_tool {
                        if execution_enabled {
                            "关闭执行"
                        } else {
                            "开启执行"
                        }
                    } else {
                        "配置"
                    },
                    Command::AiProviderSettings(settings),
                    cx,
                )
                .primary(),
            );
            let detail_provider = provider.clone();
            row = row.child(
                Button::new(format!("{id}-detail"))
                    .label("打开详情")
                    .w_auto()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ai_settings.select_tool(detail_provider.clone(), false);
                        this.send(
                            Command::AiOpenTool {
                                provider: detail_provider.clone(),
                                advanced: false,
                            },
                            cx,
                        );
                        cx.notify();
                    })),
            );
            row = row.child(self.button(
                format!("{id}-check"),
                "检查",
                Command::ProviderRead {
                    provider,
                    probe: true,
                },
                cx,
            ));
            tools = tools.child(row);
        }
        page = page
            .child(self.row(
                "AI 工具",
                if multi_tool {
                    "开启开关即可参与执行任务"
                } else {
                    "点一项查看状态或配置"
                },
            ))
            .child(tools);
        let mut roots = div().flex().flex_col().gap_2();
        for (index, root) in self.ai_settings.roots.iter().enumerate() {
            roots = roots.child(
                self.row(format!("文件夹 {}", index + 1), root.display().to_string())
                    .child(self.button(
                        format!("ai-root-remove-{index}"),
                        "移除",
                        Command::AiRootsRemove(index),
                        cx,
                    )),
            );
        }
        page = page
            .child(self.row("可用文件夹", "允许 AI 读写的项目目录"))
            .child(roots)
            .child(Input::new(&self.history_query).aria_label("文件夹路径"))
            .child(
                Button::new("ai-root-add-path")
                    .label("添加")
                    .w_auto()
                    .on_click(cx.listener(|this, _, window, cx| {
                        let value = this.history_query.read(cx).value().trim().to_owned();
                        if value.is_empty() {
                            return;
                        }
                        let mut roots = this.ai_settings.roots.clone();
                        roots.push(PathBuf::from(value));
                        let settings = vibeface_client::NodeSettings {
                            roots,
                            manager: this
                                .ai_settings
                                .settings
                                .as_ref()
                                .and_then(|s| s.manager.clone()),
                        };
                        this.send(Command::AiNodeSettings(settings), cx);
                        this.history_query
                            .update(cx, |state, cx| state.set_value(String::new(), window, cx));
                    })),
            );
        let mut collaboration = div().flex().flex_wrap().gap_2();
        let multi_switch_label = if multi_tool {
            "多工具协作：开"
        } else {
            "多工具协作：关"
        };
        collaboration = collaboration
            .child(
                Button::new("ai-multi-tool-switch")
                    .label(multi_switch_label)
                    .w_auto()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if multi_tool {
                            this.confirmation = Some(Command::AiSimplify);
                        } else {
                            this.send(Command::AiReadSettings, cx);
                        }
                        cx.notify();
                    })),
            )
            .child(self.ask("ai-disable", "停用", Command::AiDisable, cx));
        page = page.child(self.row("多工具协作", "分开选对话与执行，或设备用模型"));
        page = page.child(collaboration);
        if let Some(detail) = &self.ai_settings.selected_tool {
            let provider = detail.provider.clone();
            let provider_id = provider_from_name(&provider);
            let state = self
                .ai_settings
                .providers
                .iter()
                .find(|item| item.provider == provider)
                .cloned()
                .unwrap_or_default();
            let status = provider_status_label(&state.status);
            let panel = div()
                .w(px(400.))
                .border_l_1()
                .bg(self.palette().surface)
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(provider.clone())
                        .child(
                            Button::new("ai-detail-close")
                                .label("关闭")
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ai_settings.close_tool();
                                    cx.notify();
                                })),
                        ),
                )
                .child(self.row("状态", state.issue.clone().unwrap_or_else(|| status.into())))
                .children(provider_id.clone().and_then(|provider_id| {
                    let manager_provider = self
                        .ai_settings
                        .settings
                        .as_ref()
                        .and_then(|settings| settings.manager.as_ref())
                        .map(|manager| &manager.provider);
                    if manager_provider.is_some_and(|current| {
                        provider_name(current) == provider_name(&provider_id)
                    }) {
                        None
                    } else {
                        self.ai_settings.settings.as_ref().map(|settings| {
                            let mut manager = settings.manager.clone().unwrap_or(ManagerSettings {
                                provider: provider_id.clone(),
                                workspace: PathBuf::from("."),
                                model: String::new(),
                                reasoning_effort: None,
                                backup: BackupPolicy::default(),
                            });
                            manager.provider = provider_id.clone();
                            self.button(
                                "ai-set-primary",
                                "设为主力",
                                Command::AiNodeSettings(vibeface_client::NodeSettings {
                                    roots: settings.roots.clone(),
                                    manager: Some(manager),
                                }),
                                cx,
                            )
                            .primary()
                        })
                    }
                }))
                .child(self.button(
                    "ai-provider-check",
                    "检查",
                    Command::ProviderRead {
                        provider: provider_id.clone().unwrap_or(Provider::Codex),
                        probe: true,
                    },
                    cx,
                ))
                .children(state.setup_command.clone().map(|command| {
                    let copy = command.clone();
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(self.row("登录", format!("登录 {provider}")))
                        .child(self.row("在节点终端运行登录命令", command))
                        .child(Button::new("ai-login-copy").label("复制").on_click(
                            move |_, _, cx| crate::host::platform::copy_text(cx, copy.clone()),
                        ))
                        .child(self.row("完成后刷新状态", "检查"))
                }))
                .child(self.row(
                    "密钥",
                    if state.env.is_empty() {
                        "节点未返回可配置密钥"
                    } else {
                        "密钥值不会显示"
                    },
                ))
                .children(state.env.iter().map(|(name, set)| {
                    self.row(name.clone(), if *set { "已配置" } else { "未配置" })
                }))
                .child({
                    let mut models = div().flex().flex_wrap().gap_2();
                    if let Some(provider_id) = provider_id.clone() {
                        let auto = vibeface_client::ProviderSettings {
                            provider: provider_id.clone(),
                            bot: None,
                            execution: None,
                            execution_model: Some(String::new()),
                            bin: None,
                            app_server: None,
                            opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
                            connect_local: false,
                            env: BTreeMap::new(),
                        };
                        models = models.child(self.button(
                            "ai-execution-auto",
                            "自动",
                            Command::AiProviderSettings(auto),
                            cx,
                        ));
                        for model in &state.models {
                            let settings = vibeface_client::ProviderSettings {
                                provider: provider_id.clone(),
                                bot: None,
                                execution: None,
                                execution_model: Some(model.id.clone()),
                                bin: None,
                                app_server: None,
                                opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
                                connect_local: false,
                                env: BTreeMap::new(),
                            };
                            models = models.child(self.button(
                                format!("ai-execution-model-{}", model.id),
                                model.name.clone(),
                                Command::AiProviderSettings(settings),
                                cx,
                            ));
                        }
                    }
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child("执行模型")
                        .child(models)
                })
                .children(provider_id.clone().map(|provider_id| {
                    self.open_editor(
                        "ai-provider-advanced-editor",
                        "高级 Provider 配置",
                        Editor::Provider,
                        BTreeMap::from([
                            (
                                "provider",
                                serde_json::to_string(&provider_id).unwrap_or_default(),
                            ),
                            ("bin", state.bin.clone()),
                            ("model", state.execution_model.clone()),
                            ("bot", state.agent.to_string()),
                            ("execution", state.execution.to_string()),
                            (
                                "app_server_mode",
                                state.app_server_mode.clone().unwrap_or_default(),
                            ),
                            ("socket", state.socket.clone().unwrap_or_default()),
                            ("env", String::new()),
                        ]),
                        cx,
                    )
                }))
                .children(
                    provider_id
                        .as_ref()
                        .is_some_and(|provider| matches!(provider, Provider::Opencode))
                        .then(|| {
                            self.open_editor(
                                "ai-opencode-endpoint-editor",
                                "自定义模型服务",
                                Editor::OpencodeEndpoint,
                                BTreeMap::new(),
                                cx,
                            )
                        }),
                )
                .child(self.row(
                    "高级设置",
                    format!(
                        "程序路径：{} · Bot 运行目录：{}",
                        state.bin, state.workspace
                    ),
                ));
            page = page.child(panel);
        }
        page.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{manager_after_model_pick, validate_backup_policy};
    use std::path::PathBuf;
    use vibeface_client::{BackupModel, BackupPolicy, ManagerSettings, Provider};

    fn manager(provider: Provider, model: &str) -> ManagerSettings {
        ManagerSettings {
            provider,
            workspace: PathBuf::from("/tmp"),
            model: model.into(),
            reasoning_effort: Some("high".into()),
            backup: BackupPolicy::default(),
        }
    }

    #[test]
    fn backup_validation_matches_web_rules() {
        let mut policy = BackupPolicy {
            automatic: true,
            candidates: vec![],
        };
        assert_eq!(
            validate_backup_policy(&policy),
            Err("备用策略需要 1 至 5 个不同的模型。")
        );
        policy.automatic = false;
        assert!(validate_backup_policy(&policy).is_ok());
        policy.candidates = vec![
            BackupModel {
                provider: Provider::Codex,
                model: "a".into(),
                reasoning_effort: None
            };
            2
        ];
        assert_eq!(
            validate_backup_policy(&policy),
            Err("备用策略需要 1 至 5 个不同的模型。")
        );
    }

    #[test]
    fn cursor_cannot_pick_empty_model() {
        let value = manager(Provider::Cursor, "cursor-default");
        assert!(manager_after_model_pick(&value, "", false).is_none());
        assert_eq!(
            manager_after_model_pick(&value, "gpt-5", false)
                .unwrap()
                .model,
            "gpt-5"
        );
    }

    #[test]
    fn provider_controlled_effort_is_cleared() {
        let value = manager(Provider::Codex, "old");
        assert_eq!(
            manager_after_model_pick(&value, "new", true)
                .unwrap()
                .reasoning_effort,
            None
        );
    }
}
