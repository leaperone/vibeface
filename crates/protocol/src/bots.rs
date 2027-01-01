//! Shared wire types for persistent named bots and reviewable ticket proposals.
use crate::tickets::TicketSummary;
use serde::{Deserialize, Serialize};

pub const DEFAULT_BOT_AGENT: &str = "codex";
pub const ALLOWED_BOT_AGENTS: &[&str] = &["codex", "claude", "antigravity"];
pub const MAX_BOT_MESSAGE_BYTES: usize = 32 * 1024;

fn default_bot_agent() -> String {
    DEFAULT_BOT_AGENT.to_owned()
}

pub fn is_valid_bot_agent(agent: &str) -> bool {
    ALLOWED_BOT_AGENTS.contains(&agent)
}

pub fn validate_bot_agent(agent: &str) -> Result<(), String> {
    if is_valid_bot_agent(agent) {
        Ok(())
    } else {
        Err(format!(
            "agent must be one of {}",
            ALLOWED_BOT_AGENTS.join(", ")
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRole {
    User,
    Assistant,
    Error,
}

impl BotRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Error => "error",
        }
    }
}

impl std::str::FromStr for BotRole {
    type Err = serde::de::value::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::new(value))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalState {
    Pending,
    Dismissed,
    Dispatching,
    Linked,
}

impl ProposalState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Dismissed => "dismissed",
            Self::Dispatching => "dispatching",
            Self::Linked => "linked",
        }
    }
}

impl std::str::FromStr for ProposalState {
    type Err = serde::de::value::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::new(value))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotIntent {
    #[default]
    Chat,
    Ticket,
}

impl BotIntent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Ticket => "ticket",
        }
    }
}

impl std::str::FromStr for BotIntent {
    type Err = serde::de::value::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::new(value))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotDecision {
    Dispatch,
    Dismiss,
}

impl BotDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dispatch => "dispatch",
            Self::Dismiss => "dismiss",
        }
    }
}

impl std::str::FromStr for BotDecision {
    type Err = serde::de::value::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::new(value))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotProfile {
    pub call_ref: String,
    pub bot_id: String,
    pub name: String,
    pub instructions: String,
    pub memory: String,
    pub project: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    pub cwd: String,
    pub revision: String,
    /// Lexicographically sortable (logical version, signing Node), independent of device clocks.
    pub revision_order: String,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketDraft {
    /// One-based positions of earlier proposals in the same reply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<usize>,
    pub title: String,
    pub prompt: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl TicketDraft {
    pub fn validate(&self) -> Result<(), String> {
        if self.title.trim().is_empty() {
            return Err("draft title must not be empty".into());
        }
        if self.title.chars().count() > crate::tickets::MAX_TICKET_TITLE_CHARS {
            return Err(format!(
                "draft title must be at most {} characters",
                crate::tickets::MAX_TICKET_TITLE_CHARS
            ));
        }
        if self.prompt.trim().is_empty() {
            return Err("draft prompt must not be empty".into());
        }
        if self.cwd.trim().is_empty() {
            return Err("draft cwd must not be empty".into());
        }
        validate_bot_agent(&self.agent)?;
        if let Some(node) = &self.target_node
            && node.trim().is_empty()
        {
            return Err("draft target_node must not be empty; omit when unset".into());
        }
        if let Some(model) = &self.model
            && model.trim().is_empty()
        {
            return Err("draft model must not be empty; omit when unset".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotProposal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_ref: Option<String>,
    pub proposal_id: String,
    pub draft: TicketDraft,
    pub state: ProposalState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<TicketSummary>,
}

impl BotProposal {
    /// True when the proposal carries a linked ticket ID whose authoritative
    /// `TicketSummary` has not yet been reconciled on this Node.
    pub fn is_awaiting_reconciliation(&self) -> bool {
        self.ticket_id.is_some() && self.ticket.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_ref: Option<String>,
    pub message_id: String,
    pub role: BotRole,
    pub content: String,
    pub created_at_ms: i64,
    #[serde(default)]
    pub proposals: Vec<BotProposal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotThread {
    pub bot: BotProfile,
    pub messages: Vec<BotMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotListRequest {
    /// Exclusive stable ID cursor, independent of activity on other devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

impl BotListRequest {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(after) = &self.after {
            crate::validate_id(after)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotListResponse {
    pub bots: Vec<BotProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotGetRequest {
    pub bot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl BotGetRequest {
    pub fn validate(&self) -> Result<(), String> {
        crate::validate_id(&self.bot_id)?;
        if let Some(before) = &self.before
            && before.trim().is_empty()
        {
            return Err("before token must not be empty".into());
        }
        if self.limit == Some(0) {
            return Err("limit must be at least 1".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotCreateRequest {
    pub call_ref: String,
    pub name: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub memory: String,
    #[serde(default)]
    pub project: String,
    #[serde(default = "default_bot_agent")]
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(default)]
    pub cwd: String,
}

impl Default for BotCreateRequest {
    fn default() -> Self {
        Self {
            call_ref: String::new(),
            name: String::new(),
            instructions: String::new(),
            memory: String::new(),
            project: String::new(),
            agent: default_bot_agent(),
            model: None,
            target_node: None,
            cwd: String::new(),
        }
    }
}

impl BotCreateRequest {
    pub fn validate(&self) -> Result<(), String> {
        crate::validate_id(&self.call_ref)?;
        if self.name.trim().is_empty() {
            return Err("bot name must not be empty".into());
        }
        validate_bot_agent(&self.agent)?;
        if let Some(model) = &self.model
            && model.trim().is_empty()
        {
            return Err("model must not be empty; omit when unset".into());
        }
        if let Some(target_node) = &self.target_node
            && target_node.trim().is_empty()
        {
            return Err("target_node must not be empty; omit when unset".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotUpdateRequest {
    pub bot_id: String,
    pub revision: String,
    pub call_ref: String,
    pub name: String,
    pub instructions: String,
    pub memory: String,
    pub project: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    pub cwd: String,
}

impl BotUpdateRequest {
    pub fn validate(&self) -> Result<(), String> {
        crate::validate_id(&self.bot_id)?;
        if self.revision.trim().is_empty() {
            return Err("bot revision must not be empty".into());
        }
        crate::validate_id(&self.call_ref)?;
        if self.name.trim().is_empty() {
            return Err("bot name must not be empty".into());
        }
        validate_bot_agent(&self.agent)?;
        if let Some(model) = &self.model
            && model.trim().is_empty()
        {
            return Err("model must not be empty; omit when unset".into());
        }
        if let Some(target_node) = &self.target_node
            && target_node.trim().is_empty()
        {
            return Err("target_node must not be empty; omit when unset".into());
        }
        Ok(())
    }
}

/// Explicit user actions. Provider output and imported phone turns cannot carry one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BotWork {
    Confirm {
        proposal_id: String,
        revision: String,
    },
    Dismiss {
        proposal_id: String,
        revision: String,
    },
    Revise {
        proposal_id: String,
        revision: String,
    },
    Cancel {
        ticket_id: String,
        revision: String,
    },
    RunPlan {
        proposal_id: String,
        revision: String,
    },
    Automate {
        revision: String,
    },
}

impl BotWork {
    pub fn revision(&self) -> &str {
        match self {
            Self::Confirm { revision, .. }
            | Self::Dismiss { revision, .. }
            | Self::Revise { revision, .. }
            | Self::Cancel { revision, .. }
            | Self::RunPlan { revision, .. }
            | Self::Automate { revision } => revision,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotSendRequest {
    pub bot_id: String,
    pub content: String,
    pub call_ref: String,
    #[serde(default)]
    pub intent: BotIntent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<BotWork>,
}

impl BotSendRequest {
    pub fn validate(&self) -> Result<(), String> {
        crate::validate_id(&self.bot_id)?;
        if self.content.trim().is_empty() {
            return Err("bot message content must not be empty".into());
        }
        crate::validate_id(&self.call_ref)?;
        if let Some(action) = &self.work {
            crate::validate_id(action.revision())?;
            if matches!(action, BotWork::Automate { .. }) != (self.intent == BotIntent::Ticket) {
                return Err("invalid action for this message intent".into());
            }
            match action {
                BotWork::Confirm { proposal_id, .. }
                | BotWork::Dismiss { proposal_id, .. }
                | BotWork::Revise { proposal_id, .. }
                | BotWork::RunPlan { proposal_id, .. } => crate::validate_id(proposal_id)?,
                BotWork::Cancel { ticket_id, .. } => crate::validate_id(ticket_id)?,
                BotWork::Automate { .. } => {}
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotDecideRequest {
    pub bot_id: String,
    pub proposal_id: String,
    pub call_ref: String,
    pub decision: BotDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<TicketDraft>,
}

impl BotDecideRequest {
    pub fn validate(&self) -> Result<(), String> {
        crate::validate_id(&self.bot_id)?;
        crate::validate_id(&self.proposal_id)?;
        crate::validate_id(&self.call_ref)?;
        match self.decision {
            BotDecision::Dispatch => {
                let draft = self
                    .draft
                    .as_ref()
                    .ok_or_else(|| "dispatch decision requires draft".to_owned())?;
                draft.validate()?;
                if draft.target_node.is_none() {
                    return Err("dispatch decision requires a reviewed target_node".into());
                }
            }
            BotDecision::Dismiss => {
                if self.draft.is_some() {
                    return Err("dismiss decision must omit draft".into());
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotImportTurnRequest {
    pub bot_id: String,
    pub call_ref: String,
    pub content: String,
    pub reply: String,
}

impl BotImportTurnRequest {
    pub fn validate(&self) -> Result<(), String> {
        crate::validate_id(&self.bot_id)?;
        crate::validate_id(&self.call_ref)?;
        if self.content.trim().is_empty() {
            return Err("bot message content must not be empty".into());
        }
        if self.content.len() > MAX_BOT_MESSAGE_BYTES {
            return Err("bot message content is too long".into());
        }
        if self.reply.trim().is_empty() {
            return Err("bot reply must not be empty".into());
        }
        if self.reply.len() > MAX_BOT_MESSAGE_BYTES {
            return Err("bot reply is too long".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotImportTurnResponse {
    pub bot_id: String,
    pub call_ref: String,
    pub stored: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tickets::{TicketOutcome, TicketState};
    use serde_json::json;

    const SECRET_FIELDS: &[&str] = &[
        "api_key",
        "apiKey",
        "token",
        "secret",
        "credentials",
        "env",
        "password",
        "authorization",
    ];

    fn sample_profile() -> BotProfile {
        BotProfile {
            call_ref: "create".into(),
            bot_id: "bot-1".into(),
            name: "Ops Bot".into(),
            instructions: "Help triage builds".into(),
            memory: "Prefers cargo nextest".into(),
            project: "vibeface".into(),
            agent: "codex".into(),
            model: None,
            target_node: None,
            cwd: "/workspace/repo".into(),
            revision: "rev-1".into(),
            revision_order: "0000000000000001-a".into(),
            updated_at_ms: 1_700_000_000_000,
        }
    }

    fn sample_draft() -> TicketDraft {
        TicketDraft {
            depends_on: Vec::new(),
            title: "Fix unit test".into(),
            prompt: "Run targeted tests and fix the regression".into(),
            cwd: "/workspace/repo".into(),
            target_node: Some("node-1".into()),
            agent: "codex".into(),
            model: Some("gpt-5".into()),
        }
    }

    #[test]
    fn bot_enums_roundtrip_as_snake_case() {
        for (role, wire) in [
            (BotRole::User, "user"),
            (BotRole::Assistant, "assistant"),
            (BotRole::Error, "error"),
        ] {
            assert_eq!(role.as_str(), wire);
            assert_eq!(serde_json::to_value(role).unwrap(), json!(wire));
            assert_eq!(wire.parse::<BotRole>(), Ok(role));
        }
        for (state, wire) in [
            (ProposalState::Pending, "pending"),
            (ProposalState::Dismissed, "dismissed"),
            (ProposalState::Dispatching, "dispatching"),
            (ProposalState::Linked, "linked"),
        ] {
            assert_eq!(state.as_str(), wire);
            assert_eq!(serde_json::to_value(state).unwrap(), json!(wire));
            assert_eq!(wire.parse::<ProposalState>(), Ok(state));
        }
        for (intent, wire) in [(BotIntent::Chat, "chat"), (BotIntent::Ticket, "ticket")] {
            assert_eq!(intent.as_str(), wire);
            assert_eq!(serde_json::to_value(intent).unwrap(), json!(wire));
            assert_eq!(wire.parse::<BotIntent>(), Ok(intent));
        }
        for (decision, wire) in [
            (BotDecision::Dispatch, "dispatch"),
            (BotDecision::Dismiss, "dismiss"),
        ] {
            assert_eq!(decision.as_str(), wire);
            assert_eq!(serde_json::to_value(decision).unwrap(), json!(wire));
            assert_eq!(wire.parse::<BotDecision>(), Ok(decision));
        }
    }

    #[test]
    fn bot_profile_and_thread_omit_unset_optionals_and_preserve_no_secrets() {
        let profile = sample_profile();
        let value = serde_json::to_value(&profile).unwrap();
        let obj = value.as_object().unwrap();
        assert!(!obj.contains_key("model"));
        assert!(!obj.contains_key("target_node"));
        for secret in SECRET_FIELDS {
            assert!(!obj.contains_key(*secret), "unexpected secret key {secret}");
        }
        let roundtrip: BotProfile = serde_json::from_value(value).unwrap();
        assert_eq!(roundtrip, profile);

        let ticket_id = format!("tkt-{}", "a".repeat(64));
        let summary = TicketSummary {
            ticket_id: ticket_id.clone(),
            call_ref: "ref-ticket-1".into(),
            title: "Fix unit test".into(),
            target_node: "node-1".into(),
            dispatcher: "client-1".into(),
            agent: "codex".into(),
            model: Some("gpt-5".into()),
            cwd: "/workspace/repo".into(),
            state: TicketState::Finished,
            outcome: Some(TicketOutcome::Completed),
            failure_reason: None,
            cancel_reason: None,
            created_at_ms: 1_700_000_000_001,
            updated_at_ms: 1_700_000_000_002,
            finished_at_ms: Some(1_700_000_000_002),
        };
        let linked = BotProposal {
            decision_ref: Some("confirm".into()),
            proposal_id: "prop-1".into(),
            draft: sample_draft(),
            state: ProposalState::Linked,
            ticket_id: Some(ticket_id.clone()),
            ticket: Some(summary),
        };
        assert!(!linked.is_awaiting_reconciliation());

        let awaiting = BotProposal {
            decision_ref: Some("confirm".into()),
            proposal_id: "prop-2".into(),
            draft: sample_draft(),
            state: ProposalState::Dispatching,
            ticket_id: Some(ticket_id),
            ticket: None,
        };
        assert!(awaiting.is_awaiting_reconciliation());

        let thread = BotThread {
            bot: profile,
            messages: vec![BotMessage {
                call_ref: None,
                message_id: "msg-1".into(),
                role: BotRole::Assistant,
                content: "Draft ready".into(),
                created_at_ms: 1_700_000_000_003,
                proposals: vec![linked, awaiting],
            }],
            next_before: None,
            pending: Some("msg-0".into()),
        };
        let encoded = serde_json::to_value(&thread).unwrap();
        assert!(!encoded.as_object().unwrap().contains_key("next_before"));
        assert_eq!(encoded["pending"], json!("msg-0"));
        let decoded: BotThread = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, thread);
    }

    #[test]
    fn request_defaults_and_null_optionals_match_wire_contract() {
        let created: BotCreateRequest = serde_json::from_value(json!({
            "call_ref": "550e8400-e29b-41d4-a716-446655440000",
            "name": "Builder",
            "model": null,
            "target_node": null
        }))
        .unwrap();
        assert_eq!(created.instructions, "");
        assert_eq!(created.memory, "");
        assert_eq!(created.project, "");
        assert_eq!(created.cwd, "");
        assert_eq!(created.agent, "codex");
        assert_eq!(created.model, None);
        assert_eq!(created.target_node, None);
        assert!(created.validate().is_ok());

        let encoded = serde_json::to_value(&created).unwrap();
        assert!(!encoded.as_object().unwrap().contains_key("model"));
        assert!(!encoded.as_object().unwrap().contains_key("target_node"));

        let sent: BotSendRequest = serde_json::from_value(json!({
            "bot_id": "bot-1",
            "content": "Check CI",
            "call_ref": "ref-send-1"
        }))
        .unwrap();
        assert_eq!(sent.intent, BotIntent::Chat);
        assert!(sent.validate().is_ok());

        let dismiss: BotDecideRequest = serde_json::from_value(json!({
            "bot_id": "bot-1",
            "proposal_id": "prop-1",
            "call_ref": "ref-dismiss-1",
            "decision": "dismiss"
        }))
        .unwrap();
        assert_eq!(dismiss.draft, None);
        assert!(dismiss.validate().is_ok());
    }

    #[test]
    fn strict_serde_rejects_extraneous_and_secret_fields() {
        for extra in ["extra_field", "api_key", "token", "secret", "env"] {
            assert!(
                serde_json::from_value::<BotListRequest>(json!({ extra: "x" })).is_err(),
                "BotListRequest accepted {extra}"
            );
            assert!(
                serde_json::from_value::<BotCreateRequest>(json!({
                    "call_ref": "ref-1",
                    "name": "Bot",
                    extra: "x"
                }))
                .is_err(),
                "BotCreateRequest accepted {extra}"
            );
            assert!(
                serde_json::from_value::<BotUpdateRequest>(json!({
                    "bot_id": "bot-1",
                    "revision": "rev-1",
                    "call_ref": "ref-2",
                    "name": "Bot",
                    "instructions": "",
                    "memory": "",
                    "project": "",
                    "agent": "codex",
                    "cwd": "",
                    extra: "x"
                }))
                .is_err(),
                "BotUpdateRequest accepted {extra}"
            );
            assert!(
                serde_json::from_value::<BotGetRequest>(json!({
                    "bot_id": "bot-1",
                    extra: "x"
                }))
                .is_err(),
                "BotGetRequest accepted {extra}"
            );
            assert!(
                serde_json::from_value::<BotSendRequest>(json!({
                    "bot_id": "bot-1",
                    "content": "hi",
                    "call_ref": "ref-3",
                    extra: "x"
                }))
                .is_err(),
                "BotSendRequest accepted {extra}"
            );
            assert!(
                serde_json::from_value::<BotDecideRequest>(json!({
                    "bot_id": "bot-1",
                    "proposal_id": "prop-1",
                    "call_ref": "ref-4",
                    "decision": "dismiss",
                    extra: "x"
                }))
                .is_err(),
                "BotDecideRequest accepted {extra}"
            );
            assert!(
                serde_json::from_value::<TicketDraft>(json!({
                    "title": "t",
                    "prompt": "p",
                    "cwd": "/tmp",
                    "agent": "codex",
                    extra: "x"
                }))
                .is_err(),
                "TicketDraft accepted {extra}"
            );
            assert!(
                serde_json::from_value::<BotProfile>(json!({
                    "bot_id": "bot-1",
                    "name": "Bot",
                    "instructions": "",
                    "memory": "",
                    "project": "",
                    "agent": "codex",
                    "cwd": "",
                    "revision": "rev-1",
                    "revision_order": "0000000000000001-a",
                    "updated_at_ms": 1,
                    extra: "x"
                }))
                .is_err(),
                "BotProfile accepted {extra}"
            );
            assert!(
                serde_json::from_value::<BotThread>(json!({
                    "bot": sample_profile(),
                    "messages": [],
                    extra: "x"
                }))
                .is_err(),
                "BotThread accepted {extra}"
            );
            assert!(
                serde_json::from_value::<BotImportTurnRequest>(json!({
                    "bot_id": "bot-1",
                    "call_ref": "ref-5",
                    "content": "hi",
                    "reply": "hello",
                    extra: "x"
                }))
                .is_err(),
                "BotImportTurnRequest accepted {extra}"
            );
            assert!(
                serde_json::from_value::<BotImportTurnResponse>(json!({
                    "bot_id": "bot-1",
                    "call_ref": "ref-5",
                    "stored": true,
                    extra: "x"
                }))
                .is_err(),
                "BotImportTurnResponse accepted {extra}"
            );
        }
    }

    #[test]
    fn validation_enforces_call_ref_agent_and_decide_draft_rules() {
        let mut create = BotCreateRequest {
            call_ref: "bad/ref".into(),
            name: "Bot".into(),
            ..Default::default()
        };
        assert!(create.validate().is_err());

        create.call_ref = "valid-ref-1".into();
        create.agent = "cursor".into();
        assert!(create.validate().is_err());

        create.agent = "claude".into();
        create.name = "  ".into();
        assert!(create.validate().is_err());

        let dispatch_missing_draft = BotDecideRequest {
            bot_id: "bot-1".into(),
            proposal_id: "prop-1".into(),
            call_ref: "ref-1".into(),
            decision: BotDecision::Dispatch,
            draft: None,
        };
        assert!(dispatch_missing_draft.validate().is_err());

        let dismiss_with_draft = BotDecideRequest {
            bot_id: "bot-1".into(),
            proposal_id: "prop-1".into(),
            call_ref: "ref-2".into(),
            decision: BotDecision::Dismiss,
            draft: Some(sample_draft()),
        };
        assert!(dismiss_with_draft.validate().is_err());

        let dispatch_ok = BotDecideRequest {
            bot_id: "bot-1".into(),
            proposal_id: "prop-1".into(),
            call_ref: "ref-3".into(),
            decision: BotDecision::Dispatch,
            draft: Some(sample_draft()),
        };
        assert!(dispatch_ok.validate().is_ok());

        // BotUpdateRequest requires full replace fields (no implicit empty defaults on wire).
        assert!(
            serde_json::from_value::<BotUpdateRequest>(json!({
                "bot_id": "bot-1",
                "revision": "rev-1",
                "call_ref": "ref-4",
                "name": "Bot",
                "agent": "codex"
            }))
            .is_err()
        );
    }

    #[test]
    fn bot_import_turn_request_and_response_enforce_bounds_and_strict_fields() {
        let req = BotImportTurnRequest {
            bot_id: "bot-1".into(),
            call_ref: "import-1".into(),
            content: "a".repeat(MAX_BOT_MESSAGE_BYTES),
            reply: "b".repeat(MAX_BOT_MESSAGE_BYTES),
        };
        assert!(req.validate().is_ok());

        for bad in [
            BotImportTurnRequest {
                bot_id: "bad/id".into(),
                call_ref: "import-1".into(),
                content: "hi".into(),
                reply: "hello".into(),
            },
            BotImportTurnRequest {
                bot_id: "bot-1".into(),
                call_ref: "bad/ref".into(),
                content: "hi".into(),
                reply: "hello".into(),
            },
            BotImportTurnRequest {
                bot_id: "bot-1".into(),
                call_ref: "import-1".into(),
                content: "   \n\t ".into(),
                reply: "hello".into(),
            },
            BotImportTurnRequest {
                bot_id: "bot-1".into(),
                call_ref: "import-1".into(),
                content: "hi".into(),
                reply: "   \n\t ".into(),
            },
            BotImportTurnRequest {
                bot_id: "bot-1".into(),
                call_ref: "import-1".into(),
                content: "a".repeat(MAX_BOT_MESSAGE_BYTES + 1),
                reply: "hello".into(),
            },
            BotImportTurnRequest {
                bot_id: "bot-1".into(),
                call_ref: "import-1".into(),
                content: "hi".into(),
                reply: "b".repeat(MAX_BOT_MESSAGE_BYTES + 1),
            },
            BotImportTurnRequest {
                bot_id: "bot-1".into(),
                call_ref: "import-1".into(),
                content: "é".repeat(MAX_BOT_MESSAGE_BYTES / 2 + 1),
                reply: "hello".into(),
            },
        ] {
            assert!(
                bad.validate().is_err(),
                "expected validation failure: {bad:?}"
            );
        }

        for forged in ["proposals", "drafts", "failed", "reports", "intent"] {
            assert!(
                serde_json::from_value::<BotImportTurnRequest>(json!({
                    "bot_id": "bot-1",
                    "call_ref": "import-1",
                    "content": "hi",
                    "reply": "hello",
                    forged: []
                }))
                .is_err(),
                "BotImportTurnRequest accepted {forged}"
            );
        }

        let res = BotImportTurnResponse {
            bot_id: "bot-1".into(),
            call_ref: "import-1".into(),
            stored: true,
        };
        let encoded = serde_json::to_value(&res).unwrap();
        assert_eq!(
            encoded,
            json!({
                "bot_id": "bot-1",
                "call_ref": "import-1",
                "stored": true
            })
        );
        let decoded: BotImportTurnResponse = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, res);
    }
}
