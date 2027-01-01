//! Native personal-network client. Network and durable writes run off the render thread.
mod api;
pub mod bots;
pub mod connection;
mod identity;
pub mod local;
#[allow(dead_code)]
pub mod outbox;
#[allow(dead_code)]
mod profile;
#[allow(dead_code)]
pub mod replay;
#[allow(dead_code)]
mod settings;
#[cfg(test)]
mod test_support;
#[allow(dead_code)]
mod write_gate;

pub use api::*;
pub use connection::{Connection, Endpoint, ProbeOutcome, Refused};
pub use identity::{
    ClientKey, Directory, Enrollment, EnrollmentEnded, Entry, IdentityOperationState, IdentityPlan,
    IdentityPlanInfo, IdentityPlanKind, Progress, RecoveryOptions, RecoveryReview, Session,
    invitation_request_id, prepare_create, prepare_key_rotation, prepare_recovery, review_recovery,
};
pub use local::{LocalGrant, LocalTarget};
pub use outbox::{OperationSnapshot, OperationState};
pub use settings::{SettingsField, SettingsKind, SettingsReview};
pub use vibeface_protocol::bots::{
    ALLOWED_BOT_AGENTS, BotCreateRequest, BotDecideRequest, BotDecision, BotGetRequest,
    BotImportTurnRequest, BotImportTurnResponse, BotIntent, BotListRequest, BotListResponse,
    BotMessage, BotProfile, BotProposal, BotRole, BotSendRequest, BotThread, BotUpdateRequest,
    BotWork, DEFAULT_BOT_AGENT, ProposalState, TicketDraft, is_valid_bot_agent, validate_bot_agent,
};
pub use vibeface_protocol::delivery::{
    DeliveryAcceptance, DeliveryAction, DeliveryBudgetFlush, DeliveryFlushIntent, DeliveryMode,
    DeliveryPrepare, DeliveryRead,
};
pub use vibeface_protocol::tickets::{
    ChatMessage, NodeChatRequest, NodeChatResponse, TicketDetail, TicketLogLine,
    TicketLogsResponse, TicketOutcome, TicketState, TicketSummary, validate_ticket_id,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OfflineBlockReason {
    Revoked,
    WriteBlocked,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ClientAuthority {
    pub network_id: String,
    pub client_id: String,
    pub target_node: String,
    pub can_manage: bool,
    pub observed_at_ms: u64,
    pub offline_block: Option<OfflineBlockReason>,
}

use std::time::Duration;

/// Reconnect schedule shared by native clients.
pub fn reconnect_delay(attempt: u32, immediate: bool, jitter: f64) -> Duration {
    let exponent = attempt.saturating_sub(1).min(5);
    let base_ms = 500u64.saturating_mul(1u64 << exponent).min(10_000);
    let factor = if immediate {
        1.0
    } else {
        jitter.clamp(0.7, 1.3)
    };
    Duration::from_secs_f64((base_ms as f64 / 1000.0) * factor)
}

#[cfg(test)]
mod reconnect_delay_tests {
    use super::reconnect_delay;
    use std::time::Duration;

    #[test]
    fn follows_schedule_and_caps() {
        assert_eq!(reconnect_delay(0, true, 1.3), Duration::from_millis(500));
        assert_eq!(reconnect_delay(1, true, 0.7), Duration::from_millis(500));
        assert_eq!(reconnect_delay(2, true, 0.7), Duration::from_secs(1));
        assert_eq!(reconnect_delay(6, true, 0.7), Duration::from_secs(10));
        assert_eq!(reconnect_delay(2, false, 1.3), Duration::from_millis(1300));
    }
}
