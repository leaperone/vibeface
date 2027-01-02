//! Bot records share the Node's signed sequence with tickets. A turn and all decisions
//! on its proposals belong to the Node that accepted the question.
use super::{TicketOutcome, TicketState, validate_model};
use crate::crypto::{digest, is_hex64};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use vibeface_protocol::bots::{
    BotCreateRequest, BotDecideRequest, BotImportTurnRequest, BotProposal, BotSendRequest,
    ProposalState, TicketDraft,
};

pub use vibeface_protocol::bots::MAX_BOT_MESSAGE_BYTES as MAX_MESSAGE_BYTES;
pub const MAX_PROPOSALS: usize = 4;

pub fn bot_id_for(network: &str, call_ref: &str) -> String {
    format!(
        "bot-{}",
        digest(format!("bot:{network}:{call_ref}").as_bytes())
    )
}

pub fn turn_id_for(author: &str, bot_id: &str, call_ref: &str) -> String {
    format!(
        "turn-{}",
        digest(format!("turn:{author}:{bot_id}:{call_ref}").as_bytes())
    )
}

pub fn proposal_id_for(turn_id: &str, ordinal: usize) -> String {
    format!(
        "proposal-{}",
        digest(format!("proposal:{turn_id}:{ordinal}").as_bytes())
    )
}

pub fn dispatch_ref(proposal_id: &str) -> String {
    format!("dispatch-{proposal_id}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanPause {
    Blocked,
    Changed,
    Unknown,
    TimedOut,
    Interrupted,
}

impl PlanPause {
    pub fn message(self) -> &'static str {
        match self {
            Self::Blocked => "前置步骤未成功，计划已停止。请检查前置工单。",
            Self::Changed => {
                "计划已暂停。请检查目标、执行设置和待确认的草稿，再发送“继续执行计划”。"
            }
            Self::Unknown => "派发结果尚未确认。请先在原卡片核对工单，再继续计划。",
            Self::TimedOut => "等待工单结果超时。请先核对已有工单，再发送“继续执行计划”。",
            Self::Interrupted => {
                "节点重启中断了计划，后续步骤不会自动派发。请先核对已有工单，再发送“继续执行计划”。"
            }
        }
    }
}

pub(crate) enum Next {
    Dispatch(usize),
    Wait,
    Done,
    Blocked,
}

/// What advancing this plan does next. `Blocked` means it cannot continue.
pub(crate) fn next_step(cards: &[BotProposal]) -> Next {
    let mut waiting = false;
    for (i, card) in cards.iter().enumerate() {
        if card.state != ProposalState::Pending {
            continue;
        }
        let mut ready = true;
        for &step in &card.draft.depends_on {
            let Some(parent) = step
                .checked_sub(1)
                .and_then(|index| cards.get(..i)?.get(index))
            else {
                return Next::Blocked;
            };
            if step_failed(parent) {
                return Next::Blocked;
            }
            ready &= parent
                .ticket
                .as_ref()
                .is_some_and(|t| t.state.is_terminal());
        }
        if ready {
            return Next::Dispatch(i);
        }
        waiting = true;
    }
    if waiting { Next::Wait } else { Next::Done }
}

fn step_failed(card: &BotProposal) -> bool {
    card.state == ProposalState::Dismissed
        || card.ticket.as_ref().is_some_and(|t| {
            t.state.is_terminal()
                && (t.state != TicketState::Finished || t.outcome != Some(TicketOutcome::Completed))
        })
}

/// Whether a prerequisite did not succeed. Unlike `Next::Blocked`, this stays true after the
/// remaining steps are dismissed.
pub(crate) fn prerequisite_failed(cards: &[BotProposal]) -> bool {
    cards.iter().enumerate().any(|(i, card)| {
        card.draft.depends_on.iter().any(|step| {
            step.checked_sub(1)
                .and_then(|index| cards[..i].get(index))
                .is_some_and(step_failed)
        })
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case", deny_unknown_fields)]
pub enum BotRecord {
    Profile {
        bot_id: String,
        version: i64,
        previous: Option<String>,
        config: BotCreateRequest,
    },
    Question {
        position: i64,
        request: BotSendRequest,
    },
    Reply {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<String>,
        bot_id: String,
        turn_id: String,
        text: String,
        failed: bool,
        drafts: Vec<TicketDraft>,
    },
    PlanPaused {
        bot_id: String,
        turn_id: String,
        reason: PlanPause,
    },
    Decision {
        request: BotDecideRequest,
    },
    ImportedTurn {
        position: i64,
        request: BotImportTurnRequest,
    },
}

impl BotRecord {
    pub fn bot_id(&self) -> &str {
        match self {
            Self::Profile { bot_id, .. }
            | Self::Reply { bot_id, .. }
            | Self::PlanPaused { bot_id, .. } => bot_id,
            Self::Question { request, .. } => &request.bot_id,
            Self::Decision { request } => &request.bot_id,
            Self::ImportedTurn { request, .. } => &request.bot_id,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Profile { .. } => "bot_profile",
            Self::Question { .. } => "bot_question",
            Self::Reply { .. } => "bot_reply",
            Self::PlanPaused { .. } => "bot_plan_paused",
            Self::Decision { .. } => "bot_decision",
            Self::ImportedTurn { .. } => "bot_imported_turn",
        }
    }

    // Only client intent participates in deduplication. Local ordering can change on retry.
    pub fn receipt(&self) -> Result<Option<(&str, String)>> {
        let (call_ref, input) = match self {
            Self::Profile {
                config, previous, ..
            } => (
                &config.call_ref,
                serde_json::to_vec(&(self.kind(), config, previous))?,
            ),
            Self::Question { request, .. } => (
                &request.call_ref,
                serde_json::to_vec(&(self.kind(), request))?,
            ),
            Self::Decision { request } => (
                &request.call_ref,
                serde_json::to_vec(&(self.kind(), request))?,
            ),
            Self::ImportedTurn { request, .. } => (
                &request.call_ref,
                serde_json::to_vec(&(self.kind(), request))?,
            ),
            Self::Reply { .. } | Self::PlanPaused { .. } => return Ok(None),
        };
        Ok(Some((call_ref, digest(&input))))
    }

    pub fn validate(&self, network: &str) -> Result<()> {
        ensure!(
            self.bot_id().strip_prefix("bot-").is_some_and(is_hex64),
            "invalid bot ID"
        );
        // Cap serialized size as well as text bytes so escaped controls cannot overflow a frame.
        ensure!(
            serde_json::to_vec(self)?.len() <= 192 * 1024,
            "Bot record too large"
        );
        match self {
            Self::Profile {
                bot_id,
                version,
                previous,
                config,
            } => {
                config.validate().map_err(anyhow::Error::msg)?;
                ensure!(
                    (*version == 1
                        && previous.is_none()
                        && *bot_id == bot_id_for(network, &config.call_ref))
                        || ((2..i64::MAX).contains(version)
                            && previous.as_deref().is_some_and(is_hex64)),
                    "invalid Bot profile revision"
                );
                ensure!(
                    config.name.chars().count() <= 80 && !config.name.chars().any(char::is_control),
                    "Bot name must be a single line of up to 80 characters"
                );
                ensure!(
                    config.instructions.len() <= 8192
                        && config.memory.len() <= 16 * 1024
                        && config.project.len() <= 4096,
                    "Bot context is too large"
                );
                validate_settings(
                    &config.cwd,
                    config.target_node.as_deref(),
                    config.model.as_deref(),
                )?;
            }
            Self::Question { position, request } => {
                request.validate().map_err(anyhow::Error::msg)?;
                ensure!(
                    (1..i64::MAX).contains(position),
                    "invalid Bot turn position"
                );
                ensure!(
                    request.content.len() <= MAX_MESSAGE_BYTES,
                    "Bot message is too long"
                );
            }
            Self::PlanPaused { turn_id, .. } => {
                ensure!(
                    turn_id.strip_prefix("turn-").is_some_and(is_hex64),
                    "invalid plan turn"
                );
            }
            Self::Reply {
                replaces,
                turn_id,
                text,
                failed,
                drafts,
                ..
            } => {
                ensure!(
                    turn_id.strip_prefix("turn-").is_some_and(is_hex64),
                    "invalid Bot turn"
                );
                ensure!(
                    !text.trim().is_empty() && text.len() <= MAX_MESSAGE_BYTES,
                    "invalid Bot reply"
                );
                ensure!(
                    drafts.len() <= MAX_PROPOSALS && (!failed || drafts.is_empty()),
                    "invalid Bot proposals"
                );
                if let Some(id) = replaces {
                    ensure!(
                        id.strip_prefix("proposal-").is_some_and(is_hex64) && drafts.len() == 1,
                        "invalid draft replacement"
                    );
                }
                for (index, draft) in drafts.iter().enumerate() {
                    validate_draft(draft)?;
                    ensure!(
                        draft
                            .depends_on
                            .iter()
                            .enumerate()
                            .all(|(i, &step)| step > 0
                                && step <= index
                                && !draft.depends_on[..i].contains(&step)),
                        "invalid ticket prerequisites"
                    );
                }
            }
            Self::Decision { request } => {
                request.validate().map_err(anyhow::Error::msg)?;
                ensure!(
                    request
                        .proposal_id
                        .strip_prefix("proposal-")
                        .is_some_and(is_hex64),
                    "invalid proposal ID"
                );
                if let Some(draft) = &request.draft {
                    validate_draft(draft)?;
                    ensure!(
                        draft.target_node.is_some(),
                        "confirm the execution node first"
                    );
                }
            }
            Self::ImportedTurn { position, request } => {
                request.validate().map_err(anyhow::Error::msg)?;
                ensure!(
                    (1..i64::MAX).contains(position),
                    "invalid Bot turn position"
                );
            }
        }
        Ok(())
    }
}

fn validate_settings(cwd: &str, target: Option<&str>, model: Option<&str>) -> Result<()> {
    ensure!(
        cwd.len() <= 4096 && !cwd.chars().any(char::is_control),
        "invalid directory"
    );
    ensure!(target.is_none_or(is_hex64), "invalid execution node");
    if let Some(model) = model {
        validate_model(model)?;
    }
    Ok(())
}

fn validate_draft(draft: &TicketDraft) -> Result<()> {
    ensure!(
        !draft.title.trim().is_empty()
            && draft.title.chars().count() <= super::MAX_TICKET_TITLE_CHARS
            && !draft.title.chars().any(char::is_control),
        "invalid ticket title"
    );
    ensure!(
        !draft.prompt.trim().is_empty() && draft.prompt.len() <= MAX_MESSAGE_BYTES,
        "invalid ticket prompt"
    );
    vibeface_protocol::bots::validate_bot_agent(&draft.agent).map_err(anyhow::Error::msg)?;
    validate_settings(
        &draft.cwd,
        draft.target_node.as_deref(),
        draft.model.as_deref(),
    )
}
