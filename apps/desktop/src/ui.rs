//! UI state types for Vibeface Desktop (GPUI).
use crate::host::HostSnapshot;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use vibeface_client::{
    BotProfile, BotThread, ChatMessage, NodeInfo, TicketDetail, TicketLogsResponse, TicketState,
    TicketSummary,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Chat,
    Tickets,
    TicketDetail(String),
    Assistant,
    Devices,
    Node,
}

impl Route {
    pub fn title(&self) -> &'static str {
        match self {
            Route::Chat => "对话",
            Route::Tickets => "工单",
            Route::TicketDetail(_) => "工单详情",
            Route::Assistant => "本机私密助手",
            Route::Devices => "设备与节点",
            Route::Node => "本机节点",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChatTarget {
    Bot(String),
    LocalAssistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantProviderMode {
    /// Direct OpenAI-compatible HTTP request from this client using an in-memory API key only.
    LocalApiKey,
    /// Stateless forwarding through an online Node (`node_chat`, zero DB rows).
    NodeAgent,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalAssistantConfig {
    pub mode: AssistantProviderMode,
    pub api_base_url: String,
    #[serde(skip_serializing, default)]
    pub api_key: String,
    pub api_model: String,
    pub node_target: Option<String>,
    pub node_agent: Option<String>,
    pub node_model: Option<String>,
    pub include_recent_tickets: bool,
}

impl Default for LocalAssistantConfig {
    fn default() -> Self {
        Self {
            mode: AssistantProviderMode::LocalApiKey,
            api_base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
            api_model: "gpt-4.1-mini".into(),
            node_target: None,
            node_agent: None,
            node_model: None,
            include_recent_tickets: false,
        }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteStatus {
    InFlight { call_ref: String },
    Uncertain { call_ref: String, message: String },
    Refused { message: String },
}

impl WriteStatus {
    pub fn is_in_flight(&self) -> bool {
        matches!(self, Self::InFlight { .. })
    }

    pub fn is_uncertain(&self) -> bool {
        matches!(self, Self::Uncertain { .. })
    }

    pub fn call_ref(&self) -> Option<&str> {
        match self {
            Self::InFlight { call_ref } | Self::Uncertain { call_ref, .. } => Some(call_ref),
            Self::Refused { .. } => None,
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

#[derive(Clone, Default)]
pub struct DesktopState {
    pub connected: bool,
    pub status_label: String,
    pub network_id: Option<String>,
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
    pub tickets: Vec<TicketSummary>,
    pub tickets_loading: bool,
    pub ticket_filter: Option<TicketState>,
    pub selected_ticket: Option<TicketDetail>,
    pub ticket_details: BTreeMap<String, TicketDetail>,
    pub ticket_logs: Option<TicketLogsResponse>,
    pub ticket_logs_loading: bool,
    pub writes: BTreeMap<WriteKey, WriteStatus>,
    pub chat_messages: Vec<ChatMessage>,
    pub chat_busy: bool,
    pub chat_error: Option<String>,
    pub assistant_config: LocalAssistantConfig,
    pub node_settings_json: BTreeMap<String, String>,
    pub probe_results_json: BTreeMap<String, String>,
    pub last_invite_link: Option<String>,
    pub pending_joins: Vec<JoinReview>,
}

impl DesktopState {
    /// Clears all network-scoped state when switching personal networks while preserving
    /// device-local private assistant configuration and history.
    pub fn clear_network_scoped(
        &mut self,
        next_network_id: Option<String>,
        next_connected_node_id: Option<String>,
    ) {
        self.network_generation = self.network_generation.wrapping_add(1);
        self.network_id = next_network_id;
        self.connected_node_id = next_connected_node_id;
        self.nodes.clear();
        self.bots.clear();
        self.bots_loading = false;
        self.bots_error = None;
        self.selected_bot_id = None;
        self.bot_threads.clear();
        self.bot_thread_loading.clear();
        self.bot_thread_error.clear();
        self.tickets.clear();
        self.tickets_loading = false;
        self.selected_ticket = None;
        self.ticket_details.clear();
        self.ticket_logs = None;
        self.ticket_logs_loading = false;
        self.writes.clear();
        self.node_settings_json.clear();
        self.probe_results_json.clear();
        self.last_invite_link = None;
        self.pending_joins.clear();
        self.last_error = None;
    }

    pub fn network_scope_key(&self) -> String {
        self.network_id
            .clone()
            .unwrap_or_else(|| "disconnected".to_owned())
    }
}
