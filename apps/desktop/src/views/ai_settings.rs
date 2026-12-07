use crate::{
    app::Desktop,
    views::{backend::Command, forms::Editor},
};
use gpui_kit::{
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        input::{Input, InputState},
        switch::Switch,
    },
    prelude::FluentBuilder,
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

/// A provider change that only carries the fields a caller sets.
fn provider_change(provider: Provider) -> vibeface_client::ProviderSettings {
    vibeface_client::ProviderSettings {
        provider,
        bot: None,
        execution: None,
        execution_model: None,
        bin: None,
        app_server: None,
        opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
        connect_local: false,
        env: BTreeMap::new(),
    }
}

/// Mirrors `canSetProviderEnvironment` (`packages/client/src/lib/node.ts`): Cursor credentials are
/// managed by its own login, not by environment variables set here.
pub fn can_set_provider_environment(provider: &Provider, name: &str) -> bool {
    !matches!(provider, Provider::Cursor)
        || ![
            "CURSOR_API_KEY",
            "CURSOR_AUTH_TOKEN",
            "AGENT_CLI_CREDENTIAL_STORE",
        ]
        .contains(&name)
}

fn provider_from_name(name: &str) -> Option<Provider> {
    provider_ids()
        .into_iter()
        .find(|provider| provider_name(provider) == name)
}

pub(crate) fn provider_wire_id(provider: &Provider) -> &'static str {
    match provider {
        Provider::Codex => "codex",
        Provider::Cursor => "cursor",
        Provider::Claude => "claude",
        Provider::Pi => "pi",
        Provider::Opencode => "opencode",
        Provider::Antigravity => "antigravity",
    }
}

fn provider_status_label(status: &str) -> &'static str {
    match status {
        "ready" => "就绪",
        "starting" => "启动中",
        "needs_setup" => "需配置",
        "off" => "可用",
        "unverified" => "可用",
        "missing" => "未安装",
        _ => "可用",
    }
}

/// Mirrors `availability` (`packages/client/src/lib/node.ts`) for a provider that reports `off`:
/// an external App Server is unverified, a missing program is 未安装, a required key that is not
/// set or inherited needs setup, otherwise unverified.
pub fn provider_availability(state: &AiProviderState) -> &str {
    if state.status != "off" {
        return &state.status;
    }
    if state.app_server_mode.as_deref() == Some("system") {
        return "unverified";
    }
    if state.installed == Some(false) {
        return "missing";
    }
    if state
        .env
        .iter()
        .any(|row| row.required && !row.set && !row.inherited)
    {
        return "needs_setup";
    }
    "unverified"
}

fn provider_status_label_with_issue(status: &str, issue: Option<&str>) -> &'static str {
    match (status, issue) {
        ("needs_setup", Some("env_missing")) => "缺密钥",
        ("needs_setup", Some("sign_in_required")) => "需登录",
        _ => provider_status_label(status),
    }
}

fn parse_endpoint_protocol(value: &str) -> Option<vibeface_client::OpencodeProtocol> {
    Some(match value {
        "anthropic" => vibeface_client::OpencodeProtocol::Anthropic,
        "openai" => vibeface_client::OpencodeProtocol::Openai,
        "openai_compatible" => vibeface_client::OpencodeProtocol::OpenaiCompatible,
        _ => return None,
    })
}

fn endpoint_protocol_string(
    endpoint: Option<&AiEndpointState>,
    selected: Option<&vibeface_client::OpencodeProtocol>,
) -> String {
    selected
        .map(|protocol| match protocol {
            vibeface_client::OpencodeProtocol::Anthropic => "anthropic",
            vibeface_client::OpencodeProtocol::Openai => "openai",
            vibeface_client::OpencodeProtocol::OpenaiCompatible => "openai_compatible",
        })
        .or_else(|| endpoint.map(|endpoint| endpoint.protocol.as_str()))
        .unwrap_or("openai_compatible")
        .to_owned()
}

pub fn effort_label(effort: Option<&str>) -> String {
    match effort {
        None | Some("") => "自动".into(),
        Some("none") | Some("off") => "关闭".into(),
        Some("minimal") => "极简".into(),
        Some("low") => "低".into(),
        Some("medium") => "中".into(),
        Some("high") => "高".into(),
        Some("xhigh") => "很高".into(),
        Some("max") => "最高".into(),
        Some(value) => value.to_owned(),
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
        if candidate.model.trim().is_empty() {
            return Err("备用策略需要 1 至 5 个不同的模型。");
        }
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
    pub provider_controlled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiProviderState {
    pub provider: String,
    pub status: String,
    /// Whether the node found the provider program (`installed` on the status read).
    pub installed: Option<bool>,
    pub issue: Option<String>,
    pub authentication: Option<String>,
    pub agent: bool,
    pub execution: bool,
    pub execution_model: String,
    pub models: Vec<AiModelChoice>,
    pub setup_command: Option<String>,
    pub bin: String,
    pub workspace: String,
    pub app_server_mode: Option<String>,
    pub socket: Option<String>,
    pub home: Option<String>,
    pub sessions: Option<String>,
    pub env: Vec<AiEnvState>,
    pub endpoint: Option<AiEndpointState>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiEnvState {
    pub name: String,
    pub set: bool,
    pub inherited: bool,
    pub required: bool,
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
    pub manual_model: bool,
    pub manual_execution: bool,
    pub advanced_open: bool,
    pub endpoint_protocol: Option<vibeface_client::OpencodeProtocol>,
    pub backup_error: Option<String>,
    /// Unsaved Codex App Server mode picked in 高级设置 ("system" or "spawn").
    pub app_server_draft: Option<String>,
    pub backup_drafts: Vec<vibeface_client::BackupModel>,
    pub backup_draft_ids: Vec<u64>,
    pub next_backup_draft_id: u64,
}

impl AiSettingsState {
    pub fn reconcile(&mut self, settings: vibeface_client::NodeSettings) {
        self.roots = settings.roots.clone();
        let execution_providers = self.providers.iter().filter(|item| item.execution).count();
        self.multi_tool = settings.manager.as_ref().is_some_and(|manager| {
            !manager.backup.candidates.is_empty()
                || execution_providers > 1
                || self
                    .providers
                    .iter()
                    .any(|item| item.execution && item.provider != provider_name(&manager.provider))
        }) || settings.manager.is_none() && execution_providers > 0;
        self.backup_drafts.clear();
        self.backup_draft_ids.clear();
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
            state.installed = value.get("installed").and_then(serde_json::Value::as_bool);
            state.issue = value
                .get("issue")
                .and_then(|issue| issue.get("code"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            state.authentication = value
                .get("authentication")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            if let Some(roles) = value.get("roles").and_then(serde_json::Value::as_array) {
                state.agent = roles.iter().any(|role| role.as_str() == Some("agent"));
                state.execution = roles.iter().any(|role| role.as_str() == Some("execution"));
            }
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
            state.execution_model = value
                .get("execution_model")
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
            state.home = value
                .get("home")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            state.sessions = value
                .get("sessions")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            state.env = value
                .get("env")
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            Some(AiEnvState {
                                name: item.get("name")?.as_str()?.to_owned(),
                                set: item
                                    .get("set")
                                    .and_then(serde_json::Value::as_bool)
                                    .unwrap_or(false),
                                inherited: item
                                    .get("inherited")
                                    .and_then(serde_json::Value::as_bool)
                                    .unwrap_or(false),
                                required: item
                                    .get("required")
                                    .and_then(serde_json::Value::as_bool)
                                    .unwrap_or(false),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            state.endpoint = value
                .get("endpoint")
                .filter(|endpoint| endpoint.is_object())
                .map(|endpoint| AiEndpointState {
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
                        provider_controlled: model
                            .get("effort")
                            .and_then(|effort| effort.get("state"))
                            .and_then(serde_json::Value::as_str)
                            == Some("provider_controlled"),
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
    pub(crate) fn ai_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let multi_tool = self.ai_settings.multi_tool;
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
            .child(self.ai_header_primary(title, description, cx))
            .child(self.ai_default_model_effort(cx))
            .child(self.ai_effort(cx))
            .child(self.ai_multi_tool(multi_tool, cx));
        if multi_tool {
            page = page.child(self.ai_backup(multi_tool, cx));
        }
        page = page
            .child(self.ai_tool_list(multi_tool, cx))
            .child(self.ai_folders(cx));
        if self.ai_settings.selected_tool.is_some() {
            page = page.child(self.ai_detail_panel(cx));
        }
        page.into_any_element()
    }

    fn ai_header_primary(
        &self,
        title: &str,
        description: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (provider_choices, _) = self.ai_primary_choices(cx);
        self.row(title, description)
            .child(self.button(
                "ai-settings-refresh",
                "重新读取",
                Command::AiReadSettings,
                cx,
            ))
            .child(provider_choices)
            .into_any_element()
    }

    fn ai_default_model_effort(&self, cx: &mut Context<Self>) -> AnyElement {
        let (_, mut model_choices) = self.ai_primary_choices(cx);
        if let Some(current) = self.ai_settings.settings.as_ref()
            && let Some(manager) = current.manager.as_ref()
        {
            let manual = Button::new("ai-manager-manual")
                .label("手动输入…")
                .w_auto()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.ai_settings.manual_model = true;
                    let value = this
                        .ai_settings
                        .settings
                        .as_ref()
                        .and_then(|settings| settings.manager.as_ref())
                        .map(|manager| manager.model.clone())
                        .unwrap_or_default();
                    this.ai_model_input
                        .update(cx, |input, cx| input.set_value(value, window, cx));
                    cx.notify();
                }));
            model_choices = model_choices.child(manual);
            if self.ai_settings.manual_model {
                let provider = manager.provider.clone();
                let model = manager.model.clone();
                let roots = current.roots.clone();
                model_choices = model_choices.child(
                    div()
                        .flex()
                        .items_end()
                        .gap_2()
                        .child(Input::new(&self.ai_model_input).aria_label("默认模型"))
                        .child(
                            Button::new("ai-manager-manual-save")
                                .label("保存")
                                .w_auto()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let typed =
                                        this.ai_model_input.read(cx).value().trim().to_owned();
                                    if matches!(provider, Provider::Cursor) && typed.is_empty() {
                                        this.ai_settings.error = Some("选择模型".into());
                                        cx.notify();
                                        return;
                                    }
                                    let Some(manager) = this
                                        .ai_settings
                                        .settings
                                        .as_ref()
                                        .and_then(|s| s.manager.as_ref())
                                    else {
                                        return;
                                    };
                                    if typed == model {
                                        return;
                                    }
                                    let provider_controlled = this
                                        .ai_settings
                                        .providers
                                        .iter()
                                        .find(|state| {
                                            state.provider == provider_name(&manager.provider)
                                        })
                                        .and_then(|state| {
                                            state.models.iter().find(|model| model.id == typed)
                                        })
                                        .is_some_and(|model| model.provider_controlled);
                                    let Some(next) = manager_after_model_pick(
                                        manager,
                                        &typed,
                                        provider_controlled,
                                    ) else {
                                        return;
                                    };
                                    this.send(
                                        Command::AiNodeSettings(vibeface_client::NodeSettings {
                                            roots: roots.clone(),
                                            manager: Some(next),
                                        }),
                                        cx,
                                    );
                                    this.ai_settings.manual_model = false;
                                    this.ai_model_input
                                        .update(cx, |input, cx| input.set_value(typed, window, cx));
                                    cx.notify();
                                })),
                        ),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_sm().child("默认模型"))
            .child(model_choices)
            .into_any_element()
    }

    fn ai_effort(&self, cx: &mut Context<Self>) -> AnyElement {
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
            if let Some(current) = manager.reasoning_effort.as_deref()
                && !current.is_empty()
                && !options
                    .iter()
                    .any(|effort| effort.as_deref() == Some(current))
            {
                options.insert(1, Some(current.to_owned()));
            }
            for effort in options {
                let mut next = manager.clone();
                next.reasoning_effort = effort.clone();
                let unchanged = manager.reasoning_effort == effort;
                let cursor_without_model =
                    matches!(manager.provider, Provider::Cursor) && manager.model.trim().is_empty();
                effort_choices = effort_choices.child(
                    self.button(
                        format!("ai-effort-{}", effort.as_deref().unwrap_or("auto")),
                        effort_label(effort.as_deref()),
                        Command::AiNodeSettings(vibeface_client::NodeSettings {
                            roots: settings.roots.clone(),
                            manager: Some(next.clone()),
                        }),
                        cx,
                    )
                    .disabled(
                        self.pending_action
                            || !Command::AiNodeSettings(vibeface_client::NodeSettings {
                                roots: settings.roots.clone(),
                                manager: Some(next.clone()),
                            })
                            .available(&self.snapshot)
                            || unchanged
                            || cursor_without_model,
                    ),
                );
            }
        }
        effort_choices.into_any_element()
    }

    fn ai_multi_tool(&self, multi_tool: bool, cx: &mut Context<Self>) -> AnyElement {
        let collaboration = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                Switch::new("ai-multi-tool-switch")
                    .checked(multi_tool)
                    .label("多工具协作")
                    .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                        if !*checked && multi_tool {
                            this.confirmation = Some(Command::AiSimplify);
                        } else if *checked {
                            this.ai_settings.multi_tool = true;
                        }
                        cx.notify();
                    })),
            )
            .child(self.ask("ai-disable", "停用", Command::AiDisable, cx));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.row("多工具协作", "分开选对话与执行，或设备用模型"))
            .child(collaboration)
            .into_any_element()
    }

    fn ai_backup(&self, multi_tool: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut section = div().flex().flex_col().gap_2();
        if multi_tool
            && let Some(settings) = self.ai_settings.settings.as_ref()
            && let Some(manager) = settings.manager.as_ref()
        {
            let automatic = manager.backup.automatic;
            let toggle = Switch::new("ai-backup-toggle")
                .checked(automatic)
                .disabled(manager.backup.candidates.is_empty())
                .label("自动尝试备用模型")
                .on_change(cx.listener(move |this, checked, _, cx| {
                    let Some(settings) = this.ai_settings.settings.clone() else {
                        return;
                    };
                    let Some(mut manager) = settings.manager else {
                        return;
                    };
                    let mut policy = manager.backup.clone();
                    policy.automatic = *checked;
                    if let Err(error) = validate_backup_policy(&policy) {
                        this.ai_settings.backup_error = Some(error.into());
                        cx.notify();
                        return;
                    }
                    manager.backup = policy;
                    this.ai_settings.backup_error = None;
                    this.send(
                        Command::AiNodeSettings(vibeface_client::NodeSettings {
                            roots: settings.roots,
                            manager: Some(manager),
                        }),
                        cx,
                    );
                }));
            let mut backups = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(toggle)
                .child("原回合未执行时按顺序尝试一次");
            for (index, candidate) in manager.backup.candidates.iter().enumerate() {
                let provider = candidate.provider.clone();
                let model_value = candidate.model.clone();
                let row = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(format!("备用 AI {}", index + 1));
                let mut provider_buttons = div().flex().flex_wrap().gap_2();
                for option in provider_ids() {
                    let mut next = manager.clone();
                    next.backup.candidates[index].provider = option.clone();
                    next.backup.candidates[index].reasoning_effort = None;
                    let roots = settings.roots.clone();
                    let current_provider =
                        provider_name(&manager.backup.candidates[index].provider);
                    provider_buttons = provider_buttons.child(
                        Button::new(format!(
                            "ai-backup-provider-{index}-{}",
                            provider_name(&option)
                        ))
                        .label(provider_name(&option))
                        .w_auto()
                        .on_click(cx.listener(
                            move |this, _, _window, cx| {
                                if current_provider == provider_name(&option) {
                                    return;
                                }
                                let policy = next.backup.clone();
                                if let Err(error) = validate_backup_policy(&policy) {
                                    this.ai_settings.backup_error = Some(error.into());
                                    cx.notify();
                                    return;
                                }
                                this.ai_settings.backup_error = None;
                                this.send(
                                    Command::AiNodeSettings(vibeface_client::NodeSettings {
                                        roots: roots.clone(),
                                        manager: Some(next.clone()),
                                    }),
                                    cx,
                                );
                            },
                        )),
                    );
                }
                let mut effort_buttons = div().flex().flex_wrap().gap_2().child("思考深度");
                for effort in effort_options(&provider) {
                    let mut next = manager.clone();
                    next.backup.candidates[index].reasoning_effort = Some((*effort).to_owned());
                    let roots = settings.roots.clone();
                    let current_effort = manager.backup.candidates[index].reasoning_effort.clone();
                    effort_buttons = effort_buttons.child(
                        Button::new(format!("ai-backup-effort-{index}-{effort}"))
                            .label(effort_label(Some(effort)))
                            .w_auto()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if current_effort.as_deref() == Some(effort) {
                                    return;
                                }
                                if let Err(error) = validate_backup_policy(&next.backup) {
                                    this.ai_settings.backup_error = Some(error.into());
                                    cx.notify();
                                    return;
                                }
                                this.ai_settings.backup_error = None;
                                this.send(
                                    Command::AiNodeSettings(vibeface_client::NodeSettings {
                                        roots: roots.clone(),
                                        manager: Some(next.clone()),
                                    }),
                                    cx,
                                );
                            })),
                    );
                }
                let Some(input) = self.ai_backup_model_inputs.get(index) else {
                    continue;
                };
                let model_roots = settings.roots.clone();
                let model_manager = manager.clone();
                let model_input = input.clone();
                let mut row = row.child(provider_buttons).child(effort_buttons).child(
                    div()
                        .flex()
                        .items_end()
                        .gap_2()
                        .child(Input::new(input).aria_label(format!("备用模型 {}", index + 1)))
                        .child(
                            Button::new(format!("ai-backup-save-{index}"))
                                .label("保存")
                                .w_auto()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let value = model_input.read(cx).value().trim().to_owned();
                                    if model_manager.backup.candidates[index].model.trim() == value
                                    {
                                        return;
                                    }
                                    let mut next = model_manager.clone();
                                    if let Some(candidate) = next.backup.candidates.get_mut(index) {
                                        candidate.model = value;
                                    }
                                    if let Err(error) = validate_backup_policy(&next.backup) {
                                        this.ai_settings.backup_error = Some(error.into());
                                        cx.notify();
                                        return;
                                    }
                                    this.ai_settings.backup_error = None;
                                    this.send(
                                        Command::AiNodeSettings(vibeface_client::NodeSettings {
                                            roots: model_roots.clone(),
                                            manager: Some(next),
                                        }),
                                        cx,
                                    );
                                })),
                        ),
                );
                let mut next = manager.clone();
                next.backup.candidates.remove(index);
                let roots = settings.roots.clone();
                row = row.child(
                    Button::new(format!("ai-backup-remove-{index}"))
                        .label("移除")
                        .w_auto()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let mut next = next.clone();
                            if next.backup.candidates.is_empty() {
                                next.backup.automatic = false;
                            }
                            if let Err(error) = validate_backup_policy(&next.backup) {
                                this.ai_settings.backup_error = Some(error.into());
                                cx.notify();
                                return;
                            }
                            this.send(
                                Command::AiNodeSettings(vibeface_client::NodeSettings {
                                    roots: roots.clone(),
                                    manager: Some(next.clone()),
                                }),
                                cx,
                            );
                            for position in
                                index..this.ai_backup_model_inputs.len().saturating_sub(1)
                            {
                                let value = this
                                    .ai_backup_model_inputs
                                    .get(position + 1)
                                    .map(|input| input.read(cx).value().to_owned())
                                    .unwrap_or_default();
                                if let Some(input) = this.ai_backup_model_inputs.get(position) {
                                    input
                                        .update(cx, |input, cx| input.set_value(value, window, cx));
                                }
                            }
                        })),
                );
                let _ = (provider, model_value);
                backups = backups.child(row);
            }
            // New backup rows stay local until their explicit 保存 action.  Saving merges
            // the draft into the manager read from the device; discarding only removes the
            // local draft and never sends a settings command.
            for (draft_index, (draft_id, draft)) in self
                .ai_settings
                .backup_draft_ids
                .iter()
                .zip(self.ai_settings.backup_drafts.iter())
                .enumerate()
            {
                let Some(input) = self.ai_backup_draft_inputs.get(draft_id) else {
                    continue;
                };
                let draft_id = *draft_id;
                let draft_provider = draft.provider.clone();
                let draft_effort = draft.reasoning_effort.clone();
                let mut provider_buttons = div().flex().flex_wrap().gap_2();
                for option in provider_ids() {
                    let selected = provider_name(&option) == provider_name(&draft_provider);
                    let option_for_click = option.clone();
                    provider_buttons = provider_buttons.child(
                        Button::new(format!(
                            "ai-backup-draft-provider-{draft_index}-{}",
                            provider_name(&option)
                        ))
                        .label(provider_name(&option))
                        .w_auto()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let Some(position) = this
                                .ai_settings
                                .backup_draft_ids
                                .iter()
                                .position(|id| *id == draft_id)
                            else {
                                return;
                            };
                            if let Some(draft) = this.ai_settings.backup_drafts.get_mut(position) {
                                draft.provider = option_for_click.clone();
                                draft.reasoning_effort = None;
                                cx.notify();
                            }
                        }))
                        .when(selected, |button| button.primary()),
                    );
                }
                let mut effort_buttons = div().flex().flex_wrap().gap_2();
                for effort in effort_options(&draft_provider) {
                    let selected = draft_effort.as_deref() == Some(effort);
                    let effort_for_click = (*effort).to_owned();
                    effort_buttons = effort_buttons.child(
                        Button::new(format!("ai-backup-draft-effort-{draft_index}-{effort}"))
                            .label(effort_label(Some(effort)))
                            .w_auto()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Some(position) = this
                                    .ai_settings
                                    .backup_draft_ids
                                    .iter()
                                    .position(|id| *id == draft_id)
                                else {
                                    return;
                                };
                                if let Some(draft) =
                                    this.ai_settings.backup_drafts.get_mut(position)
                                {
                                    draft.reasoning_effort = Some(effort_for_click.clone());
                                    cx.notify();
                                }
                            }))
                            .when(selected, |button| button.primary()),
                    );
                }
                let model_input = input.clone();
                let manager_for_save = manager.clone();
                let draft_for_save = draft.clone();
                let save = Button::new(format!("ai-backup-draft-save-{draft_index}"))
                    .label("保存")
                    .w_auto()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let model = model_input.read(cx).value().trim().to_owned();
                        let mut candidate = draft_for_save.clone();
                        candidate.model = model;
                        let mut next = manager_for_save.clone();
                        next.backup.candidates.push(candidate.clone());
                        if let Err(error) = validate_backup_policy(&next.backup) {
                            this.ai_settings.backup_error = Some(error.into());
                            cx.notify();
                            return;
                        }
                        this.ai_settings.backup_error = None;
                        this.send(Command::AiBackupSave(candidate.clone()), cx);
                    }));
                let discard = Button::new(format!("ai-backup-draft-discard-{draft_index}"))
                    .label("移除")
                    .w_auto()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(position) = this
                            .ai_settings
                            .backup_draft_ids
                            .iter()
                            .position(|id| *id == draft_id)
                        {
                            this.ai_settings.backup_drafts.remove(position);
                            this.ai_settings.backup_draft_ids.remove(position);
                            this.ai_backup_draft_inputs.remove(&draft_id);
                            cx.notify();
                        }
                    }));
                backups = backups.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(format!("备用 AI {}", draft_index + 1))
                        .child(provider_buttons)
                        .child(effort_buttons)
                        .child(
                            div()
                                .flex()
                                .items_end()
                                .gap_2()
                                .child(
                                    Input::new(input)
                                        .aria_label(format!("备用模型 {}", draft_index + 1)),
                                )
                                .child(save)
                                .child(discard),
                        ),
                );
            }
            if let Some(error) = &self.ai_settings.backup_error {
                backups =
                    backups.child(div().text_color(self.palette().danger).child(error.clone()));
            }
            if manager.backup.candidates.len() < 5 {
                section = section.child(backups).child(
                    Button::new("ai-backup-add")
                        .label("添加")
                        .w_auto()
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.ai_settings.backup_drafts.len()
                                + this
                                    .ai_settings
                                    .settings
                                    .as_ref()
                                    .and_then(|s| s.manager.as_ref())
                                    .map_or(0, |m| m.backup.candidates.len())
                                >= 5
                            {
                                return;
                            }
                            let index = this.ai_settings.backup_drafts.len()
                                + this
                                    .ai_settings
                                    .settings
                                    .as_ref()
                                    .and_then(|s| s.manager.as_ref())
                                    .map_or(0, |m| m.backup.candidates.len());
                            let draft_id = this.ai_settings.next_backup_draft_id;
                            this.ai_settings.next_backup_draft_id += 1;
                            this.ai_settings.backup_draft_ids.push(draft_id);
                            this.ai_backup_draft_inputs.insert(
                                draft_id,
                                cx.new(|cx| InputState::new(window, cx).placeholder("模型名称")),
                            );
                            this.ai_settings
                                .backup_drafts
                                .push(vibeface_client::BackupModel {
                                    provider: Provider::Codex,
                                    model: String::new(),
                                    reasoning_effort: None,
                                });
                            if let Some(input) = this.ai_backup_model_inputs.get(index) {
                                input.update(cx, |input, cx| {
                                    input.set_value(String::new(), window, cx)
                                });
                            }
                            cx.notify();
                        })),
                );
            } else {
                section = section.child(backups);
            }
        }
        section.into_any_element()
    }

    fn ai_tool_list(&self, multi_tool: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut tools = div().flex().flex_col().gap_3().w_full();
        for provider in provider_ids() {
            let name = provider_name(&provider);
            let id = format!("ai-provider-{}", name.to_lowercase().replace(' ', "-"));
            let state = self
                .ai_settings
                .providers
                .iter()
                .find(|item| item.provider == name)
                .cloned()
                .unwrap_or_default();
            let status = if state.status.is_empty() {
                "尚未检查"
            } else {
                provider_status_label_with_issue(
                    provider_availability(&state),
                    state.issue.as_deref().or(state.authentication.as_deref()),
                )
            };
            let mut row = self.row(
                name,
                if multi_tool {
                    format!("{status} {}", "开启开关即可参与执行任务")
                } else {
                    format!("{status} {}", "点一项查看状态或配置")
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
            let actions = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    self.button(
                        format!("{id}-execution"),
                        "执行任务",
                        Command::AiProviderSettings(settings),
                        cx,
                    )
                    .primary(),
                )
                .child({
                    let detail_provider = provider.clone();
                    Button::new(format!("{id}-detail"))
                        .label("配置")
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
                        }))
                })
                .child(self.button(
                    format!("{id}-check"),
                    "检查",
                    Command::ProviderRead {
                        provider,
                        probe: true,
                    },
                    cx,
                ));
            row = row.child(actions);
            tools = tools.child(row);
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.row(
                "AI 工具",
                if multi_tool {
                    "开启开关即可参与执行任务"
                } else {
                    "点一项查看状态或配置"
                },
            ))
            .child(tools)
            .into_any_element()
    }

    fn ai_folders(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut roots = div().flex().flex_col().gap_2();
        for (index, root) in self.ai_settings.roots.iter().enumerate() {
            roots = roots.child(self.row("文件夹路径", root.display().to_string()).child(
                self.button(
                    format!("ai-root-remove-{index}"),
                    "移除",
                    Command::AiRootsRemove(index),
                    cx,
                ),
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.row("可用文件夹", "允许 AI 读写的项目目录"))
            .child(roots)
            .child(Input::new(&self.ai_root_input).aria_label("文件夹路径"))
            .child(
                Button::new("ai-root-add-path")
                    .label("添加")
                    .w_auto()
                    .on_click(cx.listener(|this, _, window, cx| {
                        let value = this.ai_root_input.read(cx).value().trim().to_owned();
                        if value.is_empty() {
                            return;
                        }
                        let path = PathBuf::from(value);
                        if this.ai_settings.roots.contains(&path) {
                            return;
                        }
                        if this.ai_settings.settings.is_none() {
                            return;
                        }
                        // Keep the read-modify-write on the backend.  Rebuilding
                        // NodeSettings from the UI snapshot can overwrite a newer
                        // manager value when another settings write races this one.
                        this.send(Command::AiRootAdd(path), cx);
                        this.ai_root_input
                            .update(cx, |state, cx| state.set_value(String::new(), window, cx));
                    })),
            )
            .into_any_element()
    }

    fn ai_detail_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut page = div().flex().flex_col().gap_3();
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
            let status = provider_status_label_with_issue(
                provider_availability(&state),
                state.issue.as_deref().or(state.authentication.as_deref()),
            );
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
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reset_ai_detail_inputs(window, cx);
                                    this.ai_settings.close_tool();
                                    cx.notify();
                                })),
                        ),
                )
                .child(self.row("模型可用性", status))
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
                            if let Some(mut manager) = settings.manager.clone() {
                                manager.provider = provider_id.clone();
                                manager.model.clear();
                                manager.reasoning_effort = None;
                                self.button(
                                    "ai-set-primary",
                                    "设为主力",
                                    Command::AiNodeSettings(vibeface_client::NodeSettings {
                                        roots: settings.roots.clone(),
                                        manager: Some(manager),
                                    }),
                                    cx,
                                ).primary().disabled(matches!(provider_id, Provider::Cursor) && state.models.is_empty())
                            } else {
                                self.button(
                                    "ai-set-primary",
                                    "设为主力",
                                    Command::AiProviderSettings(vibeface_client::ProviderSettings {
                                        provider: provider_id.clone(),
                                        bot: Some(true),
                                        execution: (!self.ai_settings.multi_tool).then_some(true),
                                        execution_model: None,
                                        bin: None,
                                        app_server: None,
                                        opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
                                        connect_local: false,
                                        env: BTreeMap::new(),
                                    }),
                                    cx,
                                ).primary().disabled(matches!(provider_id, Provider::Cursor) && state.models.is_empty())
                            }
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
                    if state.env.is_empty() { "" } else { "已保存" },
                ))
                .children(state.env.iter().enumerate().filter(|(_, row)| row.name != "CODEX_HOME" && can_set_provider_environment(&provider_id.clone().unwrap_or(Provider::Codex), &row.name)).map(|(index, row)| {
                    let provider = provider_id.clone().unwrap_or(Provider::Codex);
                    let key = row.name.clone();
                    let set = row.set;
                    let inherited = row.inherited;
                    let label = if set { "已保存" } else if inherited { "沿用本机" } else { "未填" };
                    let mut actions = div().flex().items_end().gap_2();
                    if let Some(input) = self.ai_secret_inputs.get(index) {
                        let save_key = key.clone();
                        let save_provider = provider.clone();
                        actions = actions
                            .child(Input::new(input).aria_label(format!("{key} 的值")))
                            .child(Button::new(format!("ai-secret-save-{index}")).label("保存").w_auto().on_click(cx.listener(move |this, _, window, cx| {
                                let value = this.ai_secret_inputs.get(index).map(|input| input.read(cx).value().to_owned()).unwrap_or_default();
                                if value.is_empty() { return; }
                                let mut env = BTreeMap::new();
                                env.insert(save_key.clone(), Some(value.to_string()));
                                    this.send(Command::AiProviderSettings(vibeface_client::ProviderSettings {
                                    provider: save_provider.clone(), bot: None, execution: None, execution_model: None, bin: None, app_server: None,
                                    opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep, connect_local: false, env,
                                }), cx);
                                if let Some(input) = this.ai_secret_inputs.get(index) {
                                    input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
                                }
                            })));
                        if set {
                            let remove_key = key.clone();
                            let remove_provider = provider.clone();
                            actions = actions.child(Button::new(format!("ai-secret-remove-{index}")).label("移除").w_auto().on_click(cx.listener(move |this, _, _, cx| {
                                let mut env = BTreeMap::new();
                                env.insert(remove_key.clone(), None);
                                this.confirmation = Some(Command::AiProviderSettings(vibeface_client::ProviderSettings {
                                    provider: remove_provider.clone(), bot: None, execution: None, execution_model: None, bin: None, app_server: None,
                                    opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep, connect_local: false, env,
                                }));
                                cx.notify();
                            })));
                        }
                    }
                    self.row(key, label).child(actions)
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
                        ).disabled(state.execution_model.is_empty()));
                        if !state.execution_model.is_empty()
                            && !state.models.iter().any(|model| model.id == state.execution_model)
                        {
                            let model_id = state.execution_model.clone();
                            let settings = vibeface_client::ProviderSettings {
                                provider: provider_id.clone(), bot: None, execution: None,
                                execution_model: Some(model_id.clone()), bin: None, app_server: None,
                                opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
                                connect_local: false, env: BTreeMap::new(),
                            };
                            models = models.child(self.button(
                                format!("ai-execution-model-{model_id}"),
                                model_id.clone(),
                                Command::AiProviderSettings(settings),
                                cx,
                            ).primary().disabled(state.execution_model == model_id));
                        }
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
                            ).disabled(state.execution_model == model.id));
                        }
                        models = models.child(
                            Button::new("ai-execution-manual")
                                .label("手动输入…")
                                .w_auto()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.ai_settings.manual_execution = true;
                                    let value = this
                                        .ai_settings
                                        .selected_tool
                                        .as_ref()
                                        .and_then(|tool| this.ai_settings.providers.iter().find(|state| state.provider == tool.provider))
                                        .map(|state| state.execution_model.clone())
                                        .unwrap_or_default();
                                    this.ai_execution_input.update(cx, |input, cx| input.set_value(value, window, cx));
                                    cx.notify();
                                })),
                        );
                        if self.ai_settings.manual_execution {
                            let execution_provider = provider_id.clone();
                            models = models.child(
                                div()
                                    .flex()
                                    .items_end()
                                    .gap_2()
                                    .child(Input::new(&self.ai_execution_input).aria_label("执行模型"))
                                    .child(Button::new("ai-execution-manual-save").label("保存").w_auto().on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            let typed = this.ai_execution_input.read(cx).value().trim().to_owned();
                                            if typed.is_empty() { return; }
                                            let current = this.ai_settings.providers.iter().find(|state| state.provider == provider_name(&execution_provider)).map(|state| state.execution_model.as_str()).unwrap_or_default();
                                            if typed == current { return; }
                                            let settings = vibeface_client::ProviderSettings {
                                                provider: execution_provider.clone(),
                                                bot: None,
                                                execution: None,
                                                execution_model: Some(typed.clone()),
                                                bin: None,
                                                app_server: None,
                                                opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
                                                connect_local: false,
                                                env: BTreeMap::new(),
                                            };
                                            this.send(Command::AiProviderSettings(settings), cx);
                                            this.ai_settings.manual_execution = false;
                                            this.ai_execution_input.update(cx, |input, cx| input.set_value(typed, window, cx));
                                            cx.notify();
                                        }),
                                    )),
                            );
                        }
                    }
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child("执行模型")
                        .child(models)
                })
                .children(provider_id.clone().filter(|provider| matches!(provider, Provider::Opencode)).map(|provider_id| {
                    let endpoint = state.endpoint.clone();
                    let save_provider = provider_id.clone();
                    let delete_provider = provider_id.clone();
                    let protocol = self.ai_settings.endpoint_protocol.as_ref().map(|protocol| match protocol {
                        vibeface_client::OpencodeProtocol::Anthropic => "anthropic",
                        vibeface_client::OpencodeProtocol::Openai => "openai",
                        vibeface_client::OpencodeProtocol::OpenaiCompatible => "openai_compatible",
                    }).map(str::to_owned).or_else(|| endpoint.as_ref().map(|endpoint| endpoint.protocol.clone())).unwrap_or_else(|| "openai_compatible".into());
                    let mut protocols = div().flex().flex_wrap().gap_2().child("协议");
                    for (value, label) in [("openai_compatible", "OpenAI 兼容"), ("anthropic", "Anthropic"), ("openai", "OpenAI")] {
                        let selected = protocol == value;
                        let input = value.to_owned();
                        protocols = protocols.child(Button::new(format!("ai-opencode-protocol-{value}")).label(label).w_auto().on_click(cx.listener(move |this, _, _, cx| {
                            this.ai_settings.endpoint_protocol = Some(match input.as_str() {
                                "anthropic" => vibeface_client::OpencodeProtocol::Anthropic,
                                "openai" => vibeface_client::OpencodeProtocol::Openai,
                                _ => vibeface_client::OpencodeProtocol::OpenaiCompatible,
                            });
                            cx.notify();
                        })).when(selected, |button| button.primary()));
                    }
                    div().flex().flex_col().gap_2()
                        .child(protocols)
                        .child(Input::new(&self.ai_endpoint_url_input).aria_label("Base URL"))
                        .child(Input::new(&self.ai_endpoint_key_input).aria_label("API 密钥"))
                        .child(Input::new(&self.ai_endpoint_models_input).aria_label("可用模型（每行或逗号分隔）"))
                        .child(format!("模型名填 custom/{}", "<模型名>"))
                        .child(div().flex().gap_2()
                            .child(Button::new("ai-opencode-save").label("保存").w_auto().on_click(cx.listener({ let endpoint = endpoint.clone(); move |this, _, window, cx| {
                                let base_url = this.ai_endpoint_url_input.read(cx).value().trim().to_owned();
                                let models = this.ai_endpoint_models_input.read(cx).value().split([',', '，', '\n']).map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned).collect::<Vec<_>>();
                                if base_url.is_empty() || models.is_empty() { return; }
                                let protocol = this.ai_settings.endpoint_protocol.clone().or_else(|| endpoint.as_ref().and_then(|value| parse_endpoint_protocol(&value.protocol))).unwrap_or(vibeface_client::OpencodeProtocol::OpenaiCompatible);
                                let api_key = this.ai_endpoint_key_input.read(cx).value().trim().to_owned();
                                let endpoint = vibeface_client::OpencodeEndpoint { protocol, base_url, models, api_key: if api_key.is_empty() { vibeface_client::SecretChange::Keep } else { vibeface_client::SecretChange::Set(api_key) } };
                                this.send(Command::AiProviderSettings(vibeface_client::ProviderSettings { provider: save_provider.clone(), bot: None, execution: None, execution_model: None, bin: None, app_server: None, opencode_endpoint: vibeface_client::OpencodeEndpointChange::Set(endpoint), connect_local: false, env: BTreeMap::new() }), cx);
                                this.ai_endpoint_key_input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
                            }})))
                            .children(endpoint.map(|_| Button::new("ai-opencode-delete").label("删除").w_auto().on_click(cx.listener(move |this, _, _, cx| {
                                this.send(Command::AiProviderSettings(vibeface_client::ProviderSettings { provider: delete_provider.clone(), bot: None, execution: None, execution_model: None, bin: None, app_server: None, opencode_endpoint: vibeface_client::OpencodeEndpointChange::Clear, connect_local: false, env: BTreeMap::new() }), cx);
                            }))))
                        )
                }))
                .children(provider_id.clone().map(|provider_id| {
                    self.open_editor(
                        "ai-provider-advanced-editor",
                        "高级 Provider 配置",
                        Editor::Provider,
                        BTreeMap::from([
                            (
                                "provider",
                                provider_wire_id(&provider_id).to_owned(),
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
                                BTreeMap::from([
                                    ("protocol", endpoint_protocol_string(state.endpoint.as_ref(), self.ai_settings.endpoint_protocol.as_ref())),
                                    ("base_url", state.endpoint.as_ref().map(|endpoint| endpoint.base_url.clone()).unwrap_or_default()),
                                    ("models", state.endpoint.as_ref().map(|endpoint| endpoint.models.join("\n")).unwrap_or_default()),
                                    ("_endpoint_configured", state.endpoint.is_some().to_string()),
                                    ("_endpoint_has_api_key", state.endpoint.as_ref().is_some_and(|endpoint| endpoint.has_api_key).to_string()),
                                ]),
                                cx,
                            )
                        }),
                )
                .child(Button::new("ai-advanced-toggle").label("高级设置").w_auto().on_click(cx.listener(|this, _, _, cx| {
                    this.ai_settings.advanced_open = !this.ai_settings.advanced_open;
                    cx.notify();
                })));
            if self.ai_settings.advanced_open
                && let Some(provider) = provider_id.clone()
            {
                page = page.child(self.ai_advanced_section(provider, &state, cx));
            }
            page = page.child(panel);
        }
        page.into_any_element()
    }

    /// Primary AI provider row and the default-model option row for the current primary. Split
    /// out of `ai_settings` so the element tree is boxed here (debug test-thread stack).
    fn ai_primary_choices(&self, cx: &mut Context<Self>) -> (AnyElement, Div) {
        // Primary AI: pick the provider only. The rest of the node settings (roots, Bot 运行目录,
        // backups) is carried over unchanged; a provider switch starts on its automatic model.
        let mut provider_choices = div().flex().flex_wrap().gap_2();
        let mut model_choices = div().flex().flex_wrap().gap_2();
        if let Some(current) = self.ai_settings.settings.as_ref() {
            let active = current
                .manager
                .as_ref()
                .map(|manager| manager.provider.clone());
            for provider in provider_ids() {
                let selected = active
                    .as_ref()
                    .is_some_and(|active| provider_name(active) == provider_name(&provider));
                let catalog_first = self
                    .ai_settings
                    .providers
                    .iter()
                    .find(|item| item.provider == provider_name(&provider))
                    .and_then(|state| state.models.first())
                    .map(|model| model.id.clone());
                let next = current.manager.clone().map(|mut manager| {
                    manager.provider = provider.clone();
                    manager.model = if matches!(provider, Provider::Cursor) {
                        catalog_first.clone().unwrap_or_default()
                    } else {
                        String::new()
                    };
                    manager.reasoning_effort = None;
                    manager
                });
                let roots = current.roots.clone();
                let can_select_cursor =
                    !matches!(provider, Provider::Cursor) || catalog_first.is_some();
                let button = Button::new(SharedString::from(format!(
                    "ai-primary-{}",
                    provider_name(&provider)
                )))
                .label(provider_name(&provider))
                .w_auto()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if selected {
                        return;
                    }
                    if !can_select_cursor {
                        this.ai_settings.error = Some("模型列表暂不可用，可手填模型名。".into());
                        cx.notify();
                        return;
                    }
                    if let Some(manager) = next.clone() {
                        this.send(
                            Command::AiNodeSettings(vibeface_client::NodeSettings {
                                roots: roots.clone(),
                                manager: Some(manager),
                            }),
                            cx,
                        );
                    } else {
                        this.send(
                            Command::AiProviderSettings(vibeface_client::ProviderSettings {
                                provider: provider.clone(),
                                bot: Some(true),
                                execution: Some(!this.ai_settings.multi_tool),
                                execution_model: None,
                                bin: None,
                                app_server: None,
                                opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
                                connect_local: false,
                                env: BTreeMap::new(),
                            }),
                            cx,
                        );
                    }
                }));
                provider_choices =
                    provider_choices.child(if selected { button.primary() } else { button });
            }
            if let Some(manager) = current.manager.as_ref() {
                let catalog = self
                    .ai_settings
                    .providers
                    .iter()
                    .find(|item| item.provider == provider_name(&manager.provider))
                    .map(|state| state.models.clone())
                    .unwrap_or_default();
                let mut options = vec![(String::new(), "自动".to_owned())];
                if !manager.model.is_empty()
                    && !catalog.iter().any(|model| model.id == manager.model)
                {
                    options.push((manager.model.clone(), manager.model.clone()));
                }
                options.extend(
                    catalog
                        .iter()
                        .map(|model| (model.id.clone(), model.name.clone())),
                );
                for (id, name) in options {
                    if id.is_empty() && matches!(manager.provider, Provider::Cursor) {
                        continue;
                    }
                    let selected = manager.model == id;
                    let provider_controlled = catalog
                        .iter()
                        .find(|model| {
                            if id.is_empty() {
                                model.default
                            } else {
                                model.id == id
                            }
                        })
                        .is_some_and(|model| model.provider_controlled);
                    let next = manager_after_model_pick(manager, &id, provider_controlled);
                    let roots = current.roots.clone();
                    let button = Button::new(SharedString::from(format!(
                        "ai-manager-model-{}",
                        if id.is_empty() { "auto" } else { id.as_str() }
                    )))
                    .label(name)
                    .w_auto()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let Some(next) = next.clone() else {
                            return;
                        };
                        if selected {
                            return;
                        }
                        this.send(
                            Command::AiNodeSettings(vibeface_client::NodeSettings {
                                roots: roots.clone(),
                                manager: Some(next.clone()),
                            }),
                            cx,
                        );
                    }));
                    model_choices =
                        model_choices.child(if selected { button.primary() } else { button });
                }
            }
        }
        (provider_choices.into_any_element(), model_choices)
    }

    /// 高级设置 for one provider. Kept out of `ai_settings` so the element tree is boxed at this
    /// boundary; inlining it overflowed the 2 MiB test-thread stack in debug builds.
    fn ai_advanced_section(
        &self,
        provider: Provider,
        state: &AiProviderState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bin_provider = provider.clone();
        let current_bin = state.bin.clone();
        let env_provider = provider.clone();
        let server_provider = provider.clone();
        let mut advanced = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(Input::new(&self.ai_bin_input).aria_label("程序路径"))
                    .child(Button::new("ai-bin-save").label("保存").w_auto().on_click(
                        cx.listener(move |this, _, _, cx| {
                            let value = this.ai_bin_input.read(cx).value().trim().to_owned();
                            if value.is_empty() {
                                return;
                            }
                            if value == current_bin {
                                return;
                            }
                            let mut change = provider_change(bin_provider.clone());
                            change.bin = Some(PathBuf::from(value));
                            this.send(Command::AiProviderSettings(change), cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(Input::new(&self.ai_workspace_input).aria_label("Bot 运行目录"))
                    .child(
                        Button::new("ai-workspace-save")
                            .label("保存")
                            .w_auto()
                            .on_click(cx.listener(|this, _, _, cx| {
                                let value =
                                    this.ai_workspace_input.read(cx).value().trim().to_owned();
                                let Some(settings) = this.ai_settings.settings.clone() else {
                                    return;
                                };
                                let Some(mut manager) = settings.manager.clone() else {
                                    return;
                                };
                                if value.is_empty()
                                    || manager.workspace.as_os_str() == value.as_str()
                                {
                                    return;
                                }
                                manager.workspace = PathBuf::from(value);
                                this.send(
                                    Command::AiNodeSettings(vibeface_client::NodeSettings {
                                        roots: settings.roots,
                                        manager: Some(manager),
                                    }),
                                    cx,
                                );
                            })),
                    ),
            )
            .child("环境变量")
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(Input::new(&self.ai_env_input).aria_label("变量名"))
                    .child(Input::new(&self.ai_env_value_input).aria_label("值"))
                    .child(Button::new("ai-env-save").label("保存").w_auto().on_click(
                        cx.listener(move |this, _, window, cx| {
                            let name = this
                                .ai_env_input
                                .read(cx)
                                .value()
                                .trim()
                                .to_ascii_uppercase();
                            let value = this.ai_env_value_input.read(cx).value().to_string();
                            if name.is_empty()
                                || value.is_empty()
                                || !can_set_provider_environment(&env_provider, &name)
                            {
                                return;
                            }
                            let mut change = provider_change(env_provider.clone());
                            change.env.insert(name, Some(value));
                            this.send(Command::AiProviderSettings(change), cx);
                            this.ai_env_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            this.ai_env_value_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        }),
                    )),
            );
        if state.app_server_mode.as_deref() == Some("system") {
            advanced = advanced.child("用已在运行的 Codex 时，这些变量不生效。");
        }
        if matches!(provider, Provider::Codex) {
            let mode = self
                .ai_settings
                .app_server_draft
                .clone()
                .or_else(|| state.app_server_mode.clone())
                .unwrap_or_else(|| "spawn".into());
            let system = mode == "system";
            let mut modes = div().flex().flex_wrap().gap_2();
            for (value, label) in [("system", "用已在运行的"), ("spawn", "由 Vibeface 启动")]
            {
                let button = Button::new(SharedString::from(format!("ai-app-server-{value}")))
                    .label(label)
                    .w_auto()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ai_settings.app_server_draft = Some(value.into());
                        cx.notify();
                    }));
                modes = modes.child(if mode == value {
                    button.primary()
                } else {
                    button
                });
            }
            advanced = advanced
                .child("Codex 连接方式")
                .child(modes)
                .child(if system {
                    "外部连接路径"
                } else {
                    "本地 Codex 路径（可选）"
                })
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap_2()
                        .child(Input::new(&self.ai_socket_input).aria_label(if system {
                            "外部连接路径"
                        } else {
                            "本地 Codex 路径（可选）"
                        }))
                        .child(
                            Button::new("ai-app-server-save")
                                .label("保存")
                                .w_auto()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let socket =
                                        this.ai_socket_input.read(cx).value().trim().to_owned();
                                    let system = mode == "system";
                                    if system
                                        && (socket.is_empty()
                                            || !PathBuf::from(&socket).is_absolute())
                                    {
                                        return;
                                    }
                                    let mut change = provider_change(server_provider.clone());
                                    change.app_server = Some(vibeface_client::AppServer {
                                        mode: if system {
                                            vibeface_client::AppServerMode::System
                                        } else {
                                            vibeface_client::AppServerMode::Spawn
                                        },
                                        socket: (!socket.is_empty()).then(|| PathBuf::from(socket)),
                                    });
                                    this.ai_settings.app_server_draft = None;
                                    this.send(Command::AiProviderSettings(change), cx);
                                })),
                        )
                        .child(self.button(
                            "ai-app-server-test",
                            "测试",
                            Command::AiTestCodexAppServer,
                            cx,
                        )),
                )
                .child(if system {
                    "填写节点电脑上的绝对路径。"
                } else {
                    "仅在同步回复到本地 Codex 会话时填写。"
                });
            if !system || state.sessions.is_some() {
                let paths = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_sm()
                    .text_color(self.palette().muted)
                    .children((!system).then(|| {
                        self.row(
                            "节点 Codex 目录",
                            state.home.as_deref().unwrap_or("由节点自动创建"),
                        )
                    }))
                    .children(
                        state
                            .sessions
                            .as_ref()
                            .map(|sessions| self.row("会话目录", sessions.clone())),
                    );
                advanced = advanced.child(paths);
            }
        }
        advanced.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AiSettingsState, manager_after_model_pick, provider_status_label,
        provider_status_label_with_issue, provider_wire_id, validate_backup_policy,
    };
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

    #[test]
    fn primary_switch_resets_model_and_effort() {
        let value = manager(Provider::Codex, "old");
        let next = manager_after_model_pick(&value, "new", true).unwrap();
        assert_eq!(next.reasoning_effort, None);
        assert_eq!(provider_wire_id(&Provider::Claude), "claude");
    }

    #[test]
    fn endpoint_null_is_not_configured() {
        let mut state = AiSettingsState::default();
        state.apply_provider_read(
            Provider::Opencode,
            true,
            &serde_json::json!({"endpoint": null}),
        );
        assert!(state.providers[0].endpoint.is_none());
    }

    #[test]
    fn backup_draft_ids_are_stable_across_removal() {
        let mut state = AiSettingsState {
            backup_draft_ids: vec![4, 9],
            backup_drafts: vec![
                BackupModel {
                    provider: Provider::Codex,
                    model: "a".into(),
                    reasoning_effort: None,
                },
                BackupModel {
                    provider: Provider::Codex,
                    model: "b".into(),
                    reasoning_effort: None,
                },
            ],
            ..Default::default()
        };
        state.backup_draft_ids.remove(0);
        state.backup_drafts.remove(0);
        assert_eq!(state.backup_draft_ids, vec![9]);
    }

    #[test]
    fn off_providers_follow_web_availability() {
        use super::{AiEnvState, AiProviderState, provider_availability};
        let mut state = AiProviderState {
            status: "off".into(),
            installed: Some(false),
            ..Default::default()
        };
        assert_eq!(provider_availability(&state), "missing");
        state.installed = Some(true);
        state.env = vec![AiEnvState {
            name: "CODEX_API_KEY".into(),
            required: true,
            ..Default::default()
        }];
        assert_eq!(provider_availability(&state), "needs_setup");
        state.env[0].inherited = true;
        assert_eq!(provider_availability(&state), "unverified");
        state.app_server_mode = Some("system".into());
        state.installed = Some(false);
        assert_eq!(provider_availability(&state), "unverified");
    }

    #[test]
    fn provider_status_labels_match_web() {
        assert_eq!(provider_status_label("ready"), "就绪");
        assert_eq!(provider_status_label("starting"), "启动中");
        assert_eq!(provider_status_label("missing"), "未安装");
        assert_eq!(provider_status_label("unverified"), "可用");
        assert_eq!(
            provider_status_label_with_issue("needs_setup", Some("env_missing")),
            "缺密钥"
        );
        assert_eq!(
            provider_status_label_with_issue("needs_setup", Some("sign_in_required")),
            "需登录"
        );
    }
}
