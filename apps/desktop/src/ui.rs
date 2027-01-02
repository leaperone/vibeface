//! UI state types for Vibeface Desktop (GPUI).
use crate::host::HostSnapshot;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use vibeface_client::{
    BotCreateRequest, BotDecideRequest, BotDecision, BotIntent, BotProfile, BotSendRequest,
    BotThread, BotUpdateRequest, NodeInfo, TicketCreateRequest, TicketDetail, TicketLogsResponse,
    TicketState, TicketSummary,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Chat,
    Tickets,
    TicketDetail(String),
    Devices,
    Node,
}

impl Route {
    pub fn title(&self) -> &'static str {
        match self {
            Route::Chat => "对话",
            Route::Tickets => "工单",
            Route::TicketDetail(_) => "工单详情",
            Route::Devices => "设备与节点",
            Route::Node => "本机节点",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChatTarget {
    Bot(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectFallbackMode {
    /// Use Node normally; fall back to the authorized HTTPS endpoint when disconnected.
    #[default]
    WhenDisconnected,
    /// Always use the authorized endpoint for this Bot’s chat turns.
    PreferDirect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotDirectEndpoint {
    pub api_base_url: String,
    pub api_model: String,
}

impl Default for BotDirectEndpoint {
    fn default() -> Self {
        Self {
            api_base_url: "https://api.openai.com/v1".into(),
            api_model: "gpt-4.1-mini".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDirectTurn {
    pub call_ref: String,
    pub content: String,
    pub reply: String,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer_node_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BotDirectState {
    pub endpoint: Option<BotDirectEndpoint>,
    pub mode: DirectFallbackMode,
    pub key_loaded: bool,
    pub unsaved: bool,
    pub busy: bool,
    pub syncing: bool,
    pub error: Option<String>,
    pub sync_error: Option<String>,
    pub pending_turns: Vec<PendingDirectTurn>,
}

impl BotDirectState {
    pub fn is_authorized(&self) -> bool {
        self.key_loaded && self.endpoint.is_some()
    }

    pub fn should_use_direct(&self, connected: bool) -> bool {
        self.is_authorized() && (!connected || self.mode == DirectFallbackMode::PreferDirect)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WriteKey {
    BotCreate,
    BotUpdate(String),
    BotSend(String),
    BotDecide { bot_id: String, proposal_id: String },
    TicketCreate,
    TicketCancel(String),
    TicketRetry(String),
}

#[derive(Clone, Debug)]
pub enum FrozenWritePayload {
    BotCreate(BotCreateRequest),
    BotUpdate(BotUpdateRequest),
    BotSend(BotSendRequest),
    BotDecide(BotDecideRequest),
    TicketCreate(TicketCreateRequest),
    TicketRetry {
        source_ticket_id: String,
        req: TicketCreateRequest,
    },
    TicketCancel {
        ticket_id: String,
        reason: Option<String>,
    },
}

fn preview_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(max_chars).collect();
    if trimmed.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn short_node_or_ref(value: &str) -> &str {
    let mut end = 0;
    for (idx, _) in value.char_indices().take(12) {
        end = idx;
    }
    if value.chars().count() <= 12 {
        value
    } else {
        let next = value[end..].chars().next().map(char::len_utf8).unwrap_or(0);
        &value[..end + next]
    }
}

impl FrozenWritePayload {
    pub fn write_key(&self) -> WriteKey {
        match self {
            Self::BotCreate(_) => WriteKey::BotCreate,
            Self::BotUpdate(req) => WriteKey::BotUpdate(req.bot_id.clone()),
            Self::BotSend(req) => WriteKey::BotSend(req.bot_id.clone()),
            Self::BotDecide(req) => WriteKey::BotDecide {
                bot_id: req.bot_id.clone(),
                proposal_id: req.proposal_id.clone(),
            },
            Self::TicketCreate(_) => WriteKey::TicketCreate,
            Self::TicketRetry {
                source_ticket_id, ..
            } => WriteKey::TicketRetry(source_ticket_id.clone()),
            Self::TicketCancel { ticket_id, .. } => WriteKey::TicketCancel(ticket_id.clone()),
        }
    }

    pub fn call_ref(&self) -> Option<&str> {
        match self {
            Self::BotCreate(req) => Some(req.call_ref.as_str()),
            Self::BotUpdate(req) => Some(req.call_ref.as_str()),
            Self::BotSend(req) => Some(req.call_ref.as_str()),
            Self::BotDecide(req) => Some(req.call_ref.as_str()),
            Self::TicketCreate(req) | Self::TicketRetry { req, .. } => req.call_ref.as_deref(),
            Self::TicketCancel { .. } => None,
        }
    }

    pub fn target_node_id(&self) -> Option<&str> {
        match self {
            Self::BotCreate(req) => req.target_node.as_deref(),
            Self::BotUpdate(req) => req.target_node.as_deref(),
            Self::BotSend(_) => None,
            Self::BotDecide(req) => req.draft.as_ref().and_then(|d| d.target_node.as_deref()),
            Self::TicketCreate(req) | Self::TicketRetry { req, .. } => req.target_node.as_deref(),
            Self::TicketCancel { .. } => None,
        }
    }

    pub fn summary_lines(&self, accepting_node_id: &str) -> Vec<String> {
        let accepting = short_node_or_ref(accepting_node_id);
        match self {
            Self::BotCreate(req) => {
                let target = req
                    .target_node
                    .as_deref()
                    .map(short_node_or_ref)
                    .unwrap_or("默认节点");
                vec![
                    format!(
                        "冻结请求：新建 Bot「{}」 · 代理 {} · 默认节点 {}",
                        preview_text(&req.name, 40),
                        req.agent,
                        target
                    ),
                    format!(
                        "原受理节点：{} · call_ref：{}",
                        accepting,
                        short_node_or_ref(&req.call_ref)
                    ),
                ]
            }
            Self::BotUpdate(req) => {
                let target = req
                    .target_node
                    .as_deref()
                    .map(short_node_or_ref)
                    .unwrap_or("默认节点");
                vec![
                    format!(
                        "冻结请求：更新 Bot「{}」 · 代理 {} · 默认节点 {} · 基线版本 {}",
                        preview_text(&req.name, 40),
                        req.agent,
                        target,
                        short_node_or_ref(&req.revision)
                    ),
                    format!(
                        "原受理节点：{} · call_ref：{}",
                        accepting,
                        short_node_or_ref(&req.call_ref)
                    ),
                ]
            }
            Self::BotSend(req) => {
                let intent_label = match req.intent {
                    BotIntent::Chat => "普通对话（chat）",
                    BotIntent::Ticket => "生成工单草稿（ticket，由模型起草）",
                };
                vec![
                    format!(
                        "冻结请求：意图 {} · 内容「{}」",
                        intent_label,
                        preview_text(&req.content, 48)
                    ),
                    format!(
                        "原受理节点：{} · call_ref：{}",
                        accepting,
                        short_node_or_ref(&req.call_ref)
                    ),
                ]
            }
            Self::BotDecide(req) => {
                let first = match (req.decision, &req.draft) {
                    (BotDecision::Dispatch, Some(draft)) => format!(
                        "冻结请求：确认并派发「{}」 · 目标节点 {} · 代理 {} · 目录 {}",
                        preview_text(&draft.title, 36),
                        draft
                            .target_node
                            .as_deref()
                            .map(short_node_or_ref)
                            .unwrap_or("未知"),
                        draft.agent,
                        preview_text(&draft.cwd, 36)
                    ),
                    (BotDecision::Dispatch, None) => "冻结请求：确认并派发工单提案".into(),
                    (BotDecision::Dismiss, _) => {
                        format!("冻结请求：忽略提案 {}", short_node_or_ref(&req.proposal_id))
                    }
                };
                vec![
                    first,
                    format!(
                        "原受理节点：{} · call_ref：{}",
                        accepting,
                        short_node_or_ref(&req.call_ref)
                    ),
                ]
            }
            Self::TicketCreate(req) => vec![
                format!(
                    "冻结请求：新建工单「{}」 · 目标节点 {} · 代理 {} · 目录 {}",
                    preview_text(&req.title, 36),
                    req.target_node
                        .as_deref()
                        .map(short_node_or_ref)
                        .unwrap_or("未知"),
                    req.agent.as_deref().unwrap_or("默认"),
                    preview_text(&req.cwd, 36)
                ),
                format!(
                    "原受理节点：{} · call_ref：{}",
                    accepting,
                    req.call_ref
                        .as_deref()
                        .map(short_node_or_ref)
                        .unwrap_or("无")
                ),
            ],
            Self::TicketRetry {
                source_ticket_id,
                req,
            } => vec![
                format!(
                    "冻结请求：基于 {} 重试「{}」 · 目标节点 {} · 代理 {} · 目录 {}",
                    short_node_or_ref(source_ticket_id),
                    preview_text(&req.title, 32),
                    req.target_node
                        .as_deref()
                        .map(short_node_or_ref)
                        .unwrap_or("未知"),
                    req.agent.as_deref().unwrap_or("默认"),
                    preview_text(&req.cwd, 32)
                ),
                format!(
                    "原受理节点：{} · call_ref：{}",
                    accepting,
                    req.call_ref
                        .as_deref()
                        .map(short_node_or_ref)
                        .unwrap_or("无")
                ),
            ],
            Self::TicketCancel { ticket_id, .. } => vec![
                format!("冻结请求：取消工单 {}", short_node_or_ref(ticket_id)),
                format!("原受理节点：{accepting}"),
            ],
        }
    }
}

#[derive(Clone, Debug)]
pub struct FrozenWrite {
    pub payload: FrozenWritePayload,
    pub accepting_node_id: String,
    pub network_generation: u64,
}

#[derive(Clone, Debug)]
pub enum WriteStatus {
    InFlight {
        frozen: FrozenWrite,
    },
    Uncertain {
        frozen: FrozenWrite,
        message: String,
        reconciled: bool,
        reconciling: bool,
        reconcile_note: Option<String>,
    },
    Refused {
        message: String,
    },
}

impl WriteStatus {
    pub fn is_in_flight(&self) -> bool {
        matches!(self, Self::InFlight { .. })
    }

    pub fn is_uncertain(&self) -> bool {
        matches!(self, Self::Uncertain { .. })
    }

    pub fn is_locked(&self) -> bool {
        self.is_in_flight() || self.is_uncertain()
    }

    pub fn is_reconciling(&self) -> bool {
        matches!(
            self,
            Self::Uncertain {
                reconciling: true,
                ..
            }
        )
    }

    pub fn is_reconciled(&self) -> bool {
        matches!(
            self,
            Self::Uncertain {
                reconciled: true,
                ..
            }
        )
    }

    pub fn frozen(&self) -> Option<&FrozenWrite> {
        match self {
            Self::InFlight { frozen } | Self::Uncertain { frozen, .. } => Some(frozen),
            Self::Refused { .. } => None,
        }
    }

    pub fn call_ref(&self) -> Option<&str> {
        self.frozen().and_then(|f| f.payload.call_ref())
    }

    pub fn accepting_node_id(&self) -> Option<&str> {
        self.frozen().map(|f| f.accepting_node_id.as_str())
    }

    pub fn can_manual_retry(
        &self,
        connected: bool,
        connected_node_id: Option<&str>,
        current_generation: u64,
    ) -> bool {
        self.retry_block_reason(connected, connected_node_id, current_generation)
            .is_none()
    }

    pub fn can_discard(&self) -> bool {
        matches!(
            self,
            Self::Refused { .. }
                | Self::Uncertain {
                    reconciled: true,
                    reconciling: false,
                    ..
                }
        )
    }

    pub fn retry_block_reason(
        &self,
        connected: bool,
        connected_node_id: Option<&str>,
        current_generation: u64,
    ) -> Option<String> {
        match self {
            Self::InFlight { .. } => Some("该操作正在提交中，请等待结果。".into()),
            Self::Refused { .. } => Some("该请求已被节点明确拒绝，请修改后重新提交。".into()),
            Self::Uncertain {
                frozen,
                reconciled,
                reconciling,
                ..
            } => {
                if *reconciling {
                    return Some("正在向节点对账查询，请稍候…".into());
                }
                if !connected {
                    return Some("当前未连接到个人网络，暂无法重试。".into());
                }
                if frozen.network_generation != current_generation {
                    return Some("个人网络已切换，原冻结请求已失效。".into());
                }
                if connected_node_id != Some(frozen.accepting_node_id.as_str()) {
                    return Some(format!(
                        "仅允许向原受理节点 {} 重试，当前连接节点不同；请先连回原受理节点。",
                        short_node_or_ref(&frozen.accepting_node_id)
                    ));
                }
                if !*reconciled {
                    return Some(
                        "请先点击「刷新对账」在原受理节点核对是否已生效，确认未生效后才允许重试。"
                            .into(),
                    );
                }
                None
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct JoinReview {
    pub id: String,
    pub name: String,
    pub is_node: bool,
    pub pending: bool,
    pub code: Option<String>,
}

impl JoinReview {
    pub(crate) fn management_selected(&self, selection: Option<&(String, String)>) -> bool {
        !self.pending
            && !self.is_node
            && selection
                .is_some_and(|(id, code)| id == &self.id && self.code.as_ref() == Some(code))
    }
}

#[derive(Clone, Default)]
pub struct DesktopState {
    pub connected: bool,
    pub status_label: String,
    pub network_id: Option<String>,
    pub client_device_id: Option<String>,
    pub connected_node_id: Option<String>,
    pub network_generation: u64,
    pub refreshing: bool,
    pub last_error: Option<String>,
    pub host_snapshot: Option<HostSnapshot>,
    pub nodes: Vec<NodeInfo>,
    pub bots: Vec<BotProfile>,
    pub bots_loading: bool,
    pub bots_error: Option<String>,
    pub selected_bot_id: Option<String>,
    pub bot_threads: BTreeMap<String, BotThread>,
    pub bot_thread_loading: BTreeMap<String, bool>,
    pub bot_thread_error: BTreeMap<String, String>,
    /// Threads restored from local storage and not yet read from a node.
    pub cached_bot_threads: BTreeSet<String>,
    /// Proposals whose dispatch is most likely still syncing.
    pub settling_dispatches: BTreeSet<String>,
    /// A just-dispatched ticket the detail view is waiting for.
    pub syncing_ticket: Option<String>,
    pub tickets: Vec<TicketSummary>,
    pub tickets_loading: bool,
    pub ticket_filter: Option<TicketState>,
    pub selected_ticket: Option<TicketDetail>,
    pub ticket_details: BTreeMap<String, TicketDetail>,
    pub ticket_logs: Option<TicketLogsResponse>,
    pub ticket_logs_loading: bool,
    pub writes: BTreeMap<WriteKey, WriteStatus>,
    pub direct_defaults: BotDirectEndpoint,
    pub bot_direct: BTreeMap<String, BotDirectState>,
    pub node_settings_json: BTreeMap<String, String>,
    pub probe_results_json: BTreeMap<String, String>,
    pub last_invite_link: Option<String>,
    pub pending_joins: Vec<JoinReview>,
    pub governance: Option<crate::views::governance::Governance>,
}

impl DesktopState {
    pub fn direct_destination(&self, bot_id: &str) -> Option<&BotDirectEndpoint> {
        self.bot_direct
            .get(bot_id)
            .filter(|_| self.use_direct_for(bot_id))?
            .endpoint
            .as_ref()
    }

    pub fn use_direct_for(&self, bot_id: &str) -> bool {
        let failed = self
            .bot_threads
            .get(bot_id)
            .and_then(|thread| thread.messages.last())
            .is_some_and(|message| message.role == vibeface_client::BotRole::Error);
        let agent = self
            .bots
            .iter()
            .find(|b| b.bot_id == bot_id)
            .map(|b| b.agent.as_str());
        let mut online = self
            .nodes
            .iter()
            .filter(|n| !n.revoked && (n.local || n.online))
            .peekable();
        let available = online.peek().is_none()
            || agent.is_none_or(|name| {
                online.any(|node| {
                    node.capabilities
                        .as_ref()
                        .and_then(|caps| caps["execution"].as_array())
                        .is_none_or(|agents| agents.iter().any(|a| a == name))
                })
            });
        self.bot_direct.get(bot_id).is_some_and(|direct| {
            direct.should_use_direct(
                self.connected && available && !failed && direct.pending_turns.is_empty(),
            )
        })
    }

    /// Clears all network- and device-scoped state when switching personal networks or client
    /// identities so Bots, drafts, cached threads, and fallback states never leak across scopes.
    pub fn clear_network_scoped(
        &mut self,
        next_network_id: Option<String>,
        next_client_device_id: Option<String>,
        next_connected_node_id: Option<String>,
    ) {
        self.network_generation = self.network_generation.wrapping_add(1);
        self.network_id = next_network_id;
        self.client_device_id = next_client_device_id;
        self.connected_node_id = next_connected_node_id;
        self.nodes.clear();
        self.bots.clear();
        self.bots_loading = false;
        self.bots_error = None;
        self.selected_bot_id = None;
        self.bot_threads.clear();
        self.bot_thread_loading.clear();
        self.bot_thread_error.clear();
        self.cached_bot_threads.clear();
        self.settling_dispatches.clear();
        self.syncing_ticket = None;
        self.tickets.clear();
        self.tickets_loading = false;
        self.selected_ticket = None;
        self.ticket_details.clear();
        self.ticket_logs = None;
        self.ticket_logs_loading = false;
        self.writes.clear();
        self.bot_direct.clear();
        self.node_settings_json.clear();
        self.probe_results_json.clear();
        self.last_invite_link = None;
        self.pending_joins.clear();
        self.governance = None;
        self.last_error = None;
    }

    /// Only a thread read from the connected node can be acted on.
    pub fn live_bot_thread(&self, bot_id: &str) -> Option<&BotThread> {
        if !self.connected || self.cached_bot_threads.contains(bot_id) {
            return None;
        }
        self.bot_threads.get(bot_id)
    }

    pub fn network_scope_key(&self) -> String {
        let net = self.network_id.as_deref().unwrap_or("disconnected");
        let dev = self.client_device_id.as_deref().unwrap_or("unknown-device");
        format!("{net}::{dev}")
    }
}
