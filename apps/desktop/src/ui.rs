//! Slim UI state types for Vibeface Desktop (GPUI).
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use vibeface_client::{
    ChatMessage, NodeInfo, TicketDetail, TicketLogsResponse, TicketState, TicketSummary,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Tickets,
    TicketDetail(String),
    Assistant,
    Devices,
    Node,
}

impl Route {
    pub fn title(&self) -> &'static str {
        match self {
            Route::Tickets => "Tickets",
            Route::TicketDetail(_) => "Ticket Detail",
            Route::Assistant => "Assistant",
            Route::Devices => "Devices",
            Route::Node => "Node Settings",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantProviderMode {
    /// Direct OpenAI-compatible HTTP request from the client using a local-only API key.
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
            mode: AssistantProviderMode::NodeAgent,
            api_base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
            api_model: "gpt-4.1-mini".into(),
            node_target: None,
            node_agent: None,
            node_model: None,
            include_recent_tickets: true,
        }
    }
}

#[derive(Clone, Default)]
pub struct DesktopState {
    pub connected: bool,
    pub status_label: String,
    pub nodes: Vec<NodeInfo>,
    pub tickets: Vec<TicketSummary>,
    pub ticket_filter: Option<TicketState>,
    pub selected_ticket: Option<TicketDetail>,
    pub ticket_logs: Option<TicketLogsResponse>,
    pub chat_messages: Vec<ChatMessage>,
    pub chat_busy: bool,
    pub assistant_config: LocalAssistantConfig,
    pub node_settings_json: BTreeMap<String, String>,
    pub probe_results_json: BTreeMap<String, String>,
    pub last_invite_link: Option<String>,
    pub pending_joins_json: String,
}
