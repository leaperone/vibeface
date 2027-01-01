//! Typed client methods for persistent named bots and reviewable ticket proposals.
use crate::api::Client;
use anyhow::{Context as _, Result};
#[cfg(test)]
use serde_json::json;
pub use vibeface_protocol::bots::{
    ALLOWED_BOT_AGENTS, BotCreateRequest, BotDecideRequest, BotDecision, BotGetRequest,
    BotImportTurnRequest, BotImportTurnResponse, BotIntent, BotListRequest, BotListResponse,
    BotMessage, BotProfile, BotProposal, BotRole, BotSendRequest, BotThread, BotUpdateRequest,
    BotWork, DEFAULT_BOT_AGENT, ProposalState, TicketDraft, is_valid_bot_agent, validate_bot_agent,
};

impl Client {
    pub async fn bot_list(&self) -> Result<Vec<BotProfile>> {
        let mut request = BotListRequest::default();
        let mut bots = Vec::new();
        loop {
            let value = self
                .rpc("bot_list", serde_json::to_value(&request)?)
                .await?;
            let page: BotListResponse =
                serde_json::from_value(value).context("invalid bot_list response")?;
            if let Some(next) = &page.next_after {
                anyhow::ensure!(
                    page.bots.last().is_some_and(|bot| bot.bot_id == *next)
                        && request.after.as_ref().is_none_or(|old| next > old),
                    "invalid bot_list cursor"
                );
            }
            bots.extend(page.bots);
            request.after = page.next_after;
            if request.after.is_none() {
                break;
            }
            request.validate().map_err(anyhow::Error::msg)?;
        }
        bots.sort_by(|left, right| {
            right
                .updated_at_ms
                .cmp(&left.updated_at_ms)
                .then_with(|| left.bot_id.cmp(&right.bot_id))
        });
        Ok(bots)
    }

    pub async fn bot_get(
        &self,
        bot_id: &str,
        before: Option<&str>,
        limit: Option<usize>,
    ) -> Result<BotThread> {
        let req = BotGetRequest {
            bot_id: bot_id.to_owned(),
            before: before.map(str::to_owned),
            limit,
        };
        req.validate().map_err(anyhow::Error::msg)?;
        let params = serde_json::to_value(req)?;
        let value = self.rpc("bot_get", params).await?;
        serde_json::from_value(value).context("invalid bot_get response")
    }

    pub async fn bot_create(&self, req: BotCreateRequest) -> Result<BotProfile> {
        req.validate().map_err(anyhow::Error::msg)?;
        let params = serde_json::to_value(req)?;
        let value = self.rpc("bot_create", params).await?;
        serde_json::from_value(value).context(vibeface_protocol::OutcomeUnknown(
            "invalid bot_create response; check the original request".into(),
        ))
    }

    pub async fn bot_update(&self, req: BotUpdateRequest) -> Result<BotProfile> {
        req.validate().map_err(anyhow::Error::msg)?;
        let params = serde_json::to_value(req)?;
        let value = self.rpc("bot_update", params).await?;
        serde_json::from_value(value).context(vibeface_protocol::OutcomeUnknown(
            "invalid bot_update response; check the original request".into(),
        ))
    }

    pub async fn bot_send(&self, req: BotSendRequest) -> Result<BotThread> {
        req.validate().map_err(anyhow::Error::msg)?;
        let params = serde_json::to_value(req)?;
        let value = self.rpc("bot_send", params).await?;
        serde_json::from_value(value).context(vibeface_protocol::OutcomeUnknown(
            "invalid bot_send response; check the original request".into(),
        ))
    }

    pub async fn bot_import_turn(
        &self,
        req: &BotImportTurnRequest,
    ) -> Result<BotImportTurnResponse> {
        req.validate().map_err(anyhow::Error::msg)?;
        let value = self
            .rpc("bot_import_turn", serde_json::to_value(req)?)
            .await?;
        let ack: BotImportTurnResponse =
            serde_json::from_value(value).context(vibeface_protocol::OutcomeUnknown(
                "invalid import receipt; check bot import-status".into(),
            ))?;
        if !ack.stored || ack.bot_id != req.bot_id || ack.call_ref != req.call_ref {
            return Err(vibeface_protocol::OutcomeUnknown(
                "unconfirmed import; check bot import-status".into(),
            )
            .into());
        }
        Ok(ack)
    }

    pub async fn bot_import_status(
        &self,
        req: &BotImportTurnRequest,
    ) -> Result<BotImportTurnResponse> {
        req.validate().map_err(anyhow::Error::msg)?;
        let value = self
            .rpc("bot_import_status", serde_json::to_value(req)?)
            .await?;
        let ack: BotImportTurnResponse = serde_json::from_value(value)?;
        anyhow::ensure!(
            ack.bot_id == req.bot_id && ack.call_ref == req.call_ref,
            "import receipt mismatch"
        );
        Ok(ack)
    }

    pub async fn bot_decide(&self, req: BotDecideRequest) -> Result<BotThread> {
        req.validate().map_err(anyhow::Error::msg)?;
        let params = serde_json::to_value(req)?;
        let value = self.rpc("bot_decide", params).await?;
        serde_json::from_value(value).context(vibeface_protocol::OutcomeUnknown(
            "invalid bot_decide response; check the original request".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_reexports_protocol_bot_types_with_strict_wire_shapes() {
        let create = BotCreateRequest {
            call_ref: "ref-create-1".into(),
            name: "Triage".into(),
            instructions: "Summarize errors".into(),
            memory: String::new(),
            project: "vibeface".into(),
            agent: DEFAULT_BOT_AGENT.into(),
            model: None,
            target_node: None,
            cwd: "/workspace/repo".into(),
        };
        assert!(create.validate().is_ok());
        let encoded = serde_json::to_value(&create).unwrap();
        assert_eq!(encoded["call_ref"], json!("ref-create-1"));
        assert_eq!(encoded["agent"], json!("codex"));
        assert!(encoded.get("model").is_none());
        assert!(encoded.get("target_node").is_none());

        let get_req = BotGetRequest {
            bot_id: "bot-1".into(),
            before: Some("tok-1".into()),
            limit: Some(25),
        };
        assert!(get_req.validate().is_ok());
        let get_json = serde_json::to_value(&get_req).unwrap();
        assert_eq!(
            get_json,
            json!({ "bot_id": "bot-1", "before": "tok-1", "limit": 25 })
        );

        let list_res: BotListResponse = serde_json::from_value(json!({ "bots": [] })).unwrap();
        assert!(list_res.bots.is_empty());
        assert!(
            serde_json::from_value::<BotListResponse>(json!({ "bots": [], "secret": "nope" }))
                .is_err()
        );
    }
}
