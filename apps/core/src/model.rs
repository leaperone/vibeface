//! Signed per-Node journal of Bot conversations and ticket execution.
pub mod bots;
pub use bots::BotRecord;
use serde::{Deserialize, Serialize};

pub use vibeface_bridge::failure::FailureKind;
pub use vibeface_bridge::looks_secret;
pub use vibeface_protocol::WriteState;
pub use vibeface_protocol::tickets::{
    MAX_CHAT_MESSAGES, MAX_TICKET_LOG_FILE_BYTES, MAX_TICKET_LOG_READ_BYTES,
    MAX_TICKET_PROMPT_BYTES, MAX_TICKET_RESULT_BYTES, MAX_TICKET_TITLE_CHARS, TicketDetail,
    TicketLogLine, TicketLogsResponse, TicketOutcome, TicketState, TicketSummary,
    validate_ticket_id,
};

pub const TICKET_ENTRY_VERSION: u32 = 1;
pub const MAX_TICKET_ENTRY_BYTES: usize = 1024 * 1024;
pub const MAX_TICKET_FAILURE_BYTES: usize = 4096;
pub const MAX_TICKET_CANCEL_BYTES: usize = 1024;
pub const MAX_MODEL_CHARS: usize = 256;

pub type NetworkId = String;
pub type DeviceId = String;
pub type EntryHash = String;

/// Empty means the device's default model.
pub fn validate_model(model: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !model.starts_with('-') && !looks_secret(model) && !model.contains("://"),
        "invalid model identifier"
    );
    anyhow::ensure!(
        model.trim() == model
            && model.chars().count() <= MAX_MODEL_CHARS
            && !model.chars().any(char::is_control),
        "a model is one line of at most {MAX_MODEL_CHARS} characters, or empty for the device's default"
    );
    Ok(())
}

/// Deterministic ticket ID scoped to the target node and caller's idempotency reference.
pub fn ticket_id_for(target_node: &str, call_ref: &str) -> String {
    format!(
        "tkt-{}",
        crate::crypto::digest(format!("ticket:{target_node}:{call_ref}").as_bytes())
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EntryBody {
    Bot(Box<BotRecord>),
    TicketCreated {
        ticket_id: String,
        call_ref: String,
        title: String,
        prompt: String,
        target_node: DeviceId,
        dispatcher: DeviceId,
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        isolation: Option<String>,
    },
    TicketFinished {
        ticket_id: String,
        outcome: TicketOutcome,
        result_text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure_kind: Option<FailureKind>,
        finished_at_ms: i64,
    },
    TicketCancelled {
        ticket_id: String,
        cancelled_by: DeviceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        cancelled_at_ms: i64,
    },
}

impl EntryBody {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Bot(record) => record.kind(),
            Self::TicketCreated { .. } => "ticket_created",
            Self::TicketFinished { .. } => "ticket_finished",
            Self::TicketCancelled { .. } => "ticket_cancelled",
        }
    }

    pub fn subject_id(&self) -> &str {
        match self {
            Self::Bot(record) => record.bot_id(),
            Self::TicketCreated { ticket_id, .. }
            | Self::TicketFinished { ticket_id, .. }
            | Self::TicketCancelled { ticket_id, .. } => ticket_id,
        }
    }

    /// Blanks any known credential before signing so keys never enter the shared log.
    pub fn without_credentials(self) -> anyhow::Result<Self> {
        let mut value = serde_json::to_value(&self)?;
        if !crate::logging::blank_credentials_in(&mut value) {
            return Ok(self);
        }
        Ok(serde_json::from_value(value)?)
    }
}

/// One entry in an author's strictly linear, signed append-only ticket log (`seq = 1, 2, ...`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct JournalEntry {
    pub version: u32,
    pub network_id: NetworkId,
    pub author: DeviceId,
    pub seq: u64,
    pub prev: Option<EntryHash>,
    pub created_at_ms: i64,
    pub body: EntryBody,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignedEntry {
    pub hash: EntryHash,
    pub canonical_body: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedEntry {
    pub hash: EntryHash,
    pub entry: JournalEntry,
}

/// Record emitted by the local Node into `data_dir/node.sqlite3` `ticket_runs` (never synced).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TicketRun {
    pub ticket_id: String,
    pub state: String,
    pub pid: Option<u32>,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub log_bytes: u64,
    pub error: Option<String>,
}
