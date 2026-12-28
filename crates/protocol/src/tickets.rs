//! Shared wire types for the DAG-free linear ticket engine and stateless node chat.
use serde::{Deserialize, Serialize};

pub const MAX_TICKET_TITLE_CHARS: usize = 160;
pub const MAX_TICKET_PROMPT_BYTES: usize = 256 * 1024;
pub const MAX_TICKET_RESULT_BYTES: usize = 512 * 1024;
pub const MAX_TICKET_LOG_READ_BYTES: usize = 256 * 1024;
pub const MAX_TICKET_LOG_FILE_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_CHAT_MESSAGES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketState {
    Open,
    Finished,
    Cancelled,
}

impl TicketState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Finished => "finished",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Finished | Self::Cancelled)
    }
}

impl std::str::FromStr for TicketState {
    type Err = serde::de::value::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::new(value))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketOutcome {
    Completed,
    Failed,
    Rejected,
}

impl TicketOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Rejected => "rejected",
        }
    }
}

impl std::str::FromStr for TicketOutcome {
    type Err = serde::de::value::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::new(value))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketSummary {
    pub ticket_id: String,
    pub call_ref: String,
    pub title: String,
    pub target_node: String,
    pub dispatcher: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub cwd: String,
    pub state: TicketState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TicketOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketDetail {
    pub ticket_id: String,
    pub call_ref: String,
    pub title: String,
    pub prompt: String,
    pub target_node: String,
    pub dispatcher: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
    pub state: TicketState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TicketOutcome>,
    pub result_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_log_bytes: Option<u64>,
}

impl From<TicketDetail> for TicketSummary {
    fn from(detail: TicketDetail) -> Self {
        Self {
            ticket_id: detail.ticket_id,
            call_ref: detail.call_ref,
            title: detail.title,
            target_node: detail.target_node,
            dispatcher: detail.dispatcher,
            agent: detail.agent,
            model: detail.model,
            cwd: detail.cwd,
            state: detail.state,
            outcome: detail.outcome,
            failure_reason: detail.failure_reason,
            cancel_reason: detail.cancel_reason,
            created_at_ms: detail.created_at_ms,
            updated_at_ms: detail.updated_at_ms,
            finished_at_ms: detail.finished_at_ms,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketLogLine {
    pub ts_ms: i64,
    pub stream: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketLogsResponse {
    pub ticket_id: String,
    pub target_node: String,
    pub lines: Vec<TicketLogLine>,
    pub next_offset: u64,
    pub total_bytes: u64,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeChatRequest {
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub target_node: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub include_recent_tickets: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeChatResponse {
    pub text: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub target_node: String,
}

/// Validates a deterministic ticket ID (`tkt-` + 64 lowercase hex characters).
pub fn validate_ticket_id(id: &str) -> Result<(), String> {
    let Some(hex_part) = id.strip_prefix("tkt-") else {
        return Err("ticket_id must start with 'tkt-'".into());
    };
    if hex_part.len() != 64
        || !hex_part
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("ticket_id must be 'tkt-' followed by 64 lowercase hex characters".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_state_and_outcome_roundtrip() {
        for (state, raw) in [
            (TicketState::Open, "open"),
            (TicketState::Finished, "finished"),
            (TicketState::Cancelled, "cancelled"),
        ] {
            assert_eq!(state.as_str(), raw);
            assert_eq!(raw.parse::<TicketState>(), Ok(state));
        }
        for (outcome, raw) in [
            (TicketOutcome::Completed, "completed"),
            (TicketOutcome::Failed, "failed"),
            (TicketOutcome::Rejected, "rejected"),
        ] {
            assert_eq!(outcome.as_str(), raw);
            assert_eq!(raw.parse::<TicketOutcome>(), Ok(outcome));
        }
        assert!(TicketState::Finished.is_terminal());
        assert!(TicketState::Cancelled.is_terminal());
        assert!(!TicketState::Open.is_terminal());
    }

    #[test]
    fn validate_ticket_id_blocks_path_traversal() {
        let valid = format!("tkt-{}", "a".repeat(64));
        assert!(validate_ticket_id(&valid).is_ok());
        assert!(validate_ticket_id("../etc/passwd").is_err());
        assert!(validate_ticket_id("tkt-../abc").is_err());
        assert!(validate_ticket_id(&format!("tkt-{}", "A".repeat(64))).is_err());
        assert!(validate_ticket_id("tkt-1234").is_err());
    }
}
