//! A connection submits an intent. The Node finishes the accepted turn even if the caller leaves.
mod prompt;
mod work;

use super::{Runtime, tickets::TicketCreateParams};
use crate::model::{bots::*, *};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use vibeface_protocol::{
    bots::*,
    tickets::{NodeChatRequest, NodeChatResponse},
};

// Only a definite provider refusal may move an unanswered chat to another route.
// A broken stream or timeout can still have completed remotely.
fn route_failure(error: &anyhow::Error) -> Option<FailureKind> {
    let kind = error
        .downcast_ref::<vibeface_bridge::failure::ExecFailure>()?
        .kind;
    matches!(
        kind,
        FailureKind::NoModel
            | FailureKind::ExecutionDisabled
            | FailureKind::MissingBinary
            | FailureKind::MissingKey
            | FailureKind::AuthFailed
            | FailureKind::Quota
    )
    .then_some(kind)
}

fn alternate_chat_node<'a>(nodes: &'a [Value], local: &str, agent: &str) -> Option<&'a str> {
    nodes.iter().find_map(|node| {
        let id = node["device_id"].as_str()?;
        (id != local
            && node["online"] == true
            && node["agents"].as_array()?.iter().any(|a| a == agent))
        .then_some(id)
    })
}

impl Runtime {
    pub(super) async fn bot_rpc(
        self: &Arc<Self>,
        network: &str,
        method: &str,
        mut args: Value,
    ) -> Result<Value> {
        crate::logging::blank_credentials_in(&mut args);
        match method {
            "bot_list" => {
                let request = serde_json::from_value::<BotListRequest>(args)?;
                request.validate().map_err(anyhow::Error::msg)?;
                let net = network.to_owned();
                let page = self
                    .store
                    .read("bot.list", move |s| {
                        s.bot_list(&net, request.after.as_deref())
                    })
                    .await?;
                Ok(serde_json::to_value(page)?)
            }
            "bot_get" => {
                let req: BotGetRequest = serde_json::from_value(args)?;
                let net = network.to_owned();
                let thread = self
                    .store
                    .read("bot.get", move |s| s.bot_thread(&net, &req))
                    .await?;
                Ok(serde_json::to_value(thread)?)
            }
            "bot_create" => {
                let config: BotCreateRequest = serde_json::from_value(args)?;
                config.validate().map_err(anyhow::Error::msg)?;
                let id = bot_id_for(network, &config.call_ref);
                self.save_bot_profile(network, id, None, config).await
            }
            "bot_update" => {
                let req: BotUpdateRequest = serde_json::from_value(args)?;
                req.validate().map_err(anyhow::Error::msg)?;
                let config = BotCreateRequest {
                    name: req.name,
                    instructions: req.instructions,
                    memory: req.memory,
                    project: req.project,
                    agent: req.agent,
                    model: req.model,
                    target_node: req.target_node,
                    cwd: req.cwd,
                    call_ref: req.call_ref,
                };
                self.save_bot_profile(network, req.bot_id, Some(req.revision), config)
                    .await
            }
            "bot_send" => {
                let req: BotSendRequest = serde_json::from_value(args)?;
                req.validate().map_err(anyhow::Error::msg)?;
                let n = self.clone();
                let net = network.to_owned();
                self.own_bot_write(async move { n.accept_bot_message(&net, req).await })
                    .await
            }
            "bot_decide" => {
                let req: BotDecideRequest = serde_json::from_value(args)?;
                req.validate().map_err(anyhow::Error::msg)?;
                self.route_review(network, req, None).await
            }
            "bot_import_turn" => {
                let req: BotImportTurnRequest = serde_json::from_value(args)?;
                req.validate().map_err(anyhow::Error::msg)?;
                let n = self.clone();
                let net = network.to_owned();
                self.own_bot_write(async move { n.import_bot_turn(&net, req).await })
                    .await
            }
            "bot_import_status" => {
                let req: BotImportTurnRequest = serde_json::from_value(args)?;
                req.validate().map_err(anyhow::Error::msg)?;
                let net = network.to_owned();
                let status = self
                    .store
                    .read("bot.import_status", move |s| {
                        s.bot_import_status(&net, &req)
                    })
                    .await?;
                Ok(serde_json::to_value(status)?)
            }
            _ => bail!("unknown Bot method"),
        }
    }

    async fn route_review(
        self: &Arc<Self>,
        network: &str,
        req: BotDecideRequest,
        review: Option<BotWork>,
    ) -> Result<Value> {
        let issuer = self.proposal_issuer(network, &req).await?;
        if issuer == self.identity.device_id()? {
            self.own_decision(network, req, review).await
        } else {
            self.membership_state().await?.project()?.node(&issuer)?;
            let payload =
                json!({"type":"bot_decide","network_id":network,"request":req,"review":review});
            let (value, _) = self
                .peer_transport_request(
                    &issuer,
                    crate::net::RPC,
                    &payload,
                    Duration::from_secs(60),
                    |err| {
                        err.context(vibeface_protocol::OutcomeUnknown(
                            "decision outcome unknown; check the original proposal before retrying"
                                .into(),
                        ))
                    },
                )
                .await
                .map_err(|err| {
                    if req.decision == BotDecision::Dispatch {
                        self.explain_unreachable(network, &issuer, err)
                    } else {
                        err
                    }
                })?;
            Ok(value)
        }
    }

    async fn own_bot_write(
        self: &Arc<Self>,
        write: impl Future<Output = Result<Value>> + Send + 'static,
    ) -> Result<Value> {
        ensure!(self.writable(), "Node is not writable");
        let work = self.maintenance.enter()?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.spawn_background(async move {
            let _work = work;
            let _ = tx.send(write.await);
        })?;
        rx.await.context(vibeface_protocol::OutcomeUnknown(
            "Bot write outcome unknown; check the original request".into(),
        ))?
    }

    async fn save_bot_profile(
        self: &Arc<Self>,
        network: &str,
        bot_id: String,
        previous: Option<String>,
        config: BotCreateRequest,
    ) -> Result<Value> {
        ensure!(self.writable(), "Node is not writable");
        let net = network.to_owned();
        let local = self.identity.clone();
        let (profile, entry) = self
            .store
            .call("bot.save", move |s| {
                let record = BotRecord::Profile {
                    bot_id: bot_id.clone(),
                    version: 1,
                    previous,
                    config,
                };
                let entry = s.append_bot(&local, &net, record)?;
                let (profile, _) =
                    s.bot_profile(&net, &bot_id)
                        .context(vibeface_protocol::OutcomeUnknown(
                            "check the saved Bot profile".into(),
                        ))?;
                Ok((profile, entry))
            })
            .await?;
        self.announce_bot_change(network, entry);
        Ok(serde_json::to_value(profile)?)
    }

    fn announce_bot_change(self: &Arc<Self>, network: &str, entry: Option<VerifiedEntry>) {
        let Some(entry) = entry else { return };
        let net = network.to_owned();
        let n = self.clone();
        let _ = self.spawn_background(async move {
            n.notify_ticket_have(&net, &entry.entry.author, entry.entry.seq)
                .await;
        });
    }

    async fn import_bot_turn(
        self: &Arc<Self>,
        network: &str,
        req: BotImportTurnRequest,
    ) -> Result<Value> {
        let net = network.to_owned();
        let identity = self.identity.clone();
        let bot_id = req.bot_id.clone();
        let call_ref = req.call_ref.clone();
        let entry = self
            .store
            .call("bot.import_turn", move |s| {
                s.append_bot(
                    &identity,
                    &net,
                    BotRecord::ImportedTurn {
                        position: 0,
                        request: req,
                    },
                )
            })
            .await?;
        self.announce_bot_change(network, entry);
        Ok(serde_json::to_value(BotImportTurnResponse {
            bot_id,
            call_ref,
            stored: true,
        })?)
    }

    async fn accept_bot_message(
        self: &Arc<Self>,
        network: &str,
        req: BotSendRequest,
    ) -> Result<Value> {
        let net = network.to_owned();
        let identity = self.identity.clone();
        let local = identity.device_id()?;
        let turn_id = turn_id_for(&local, &req.bot_id, &req.call_ref);
        let id = req.bot_id.clone();
        let intent = req.intent;
        let work = req.work.clone();
        let (thread, entry) =
            self.store
                .call("bot.accept", move |s| {
                    let entry = s.append_bot(
                        &identity,
                        &net,
                        BotRecord::Question {
                            position: 0,
                            request: req,
                        },
                    )?;
                    let thread = s.bot_thread(&net, &latest(&id)).context(
                        vibeface_protocol::OutcomeUnknown("check the submitted Bot message".into()),
                    )?;
                    Ok((thread, entry))
                })
                .await?;
        if entry.is_some() {
            self.announce_bot_change(network, entry);
            let n = self.clone();
            let net = network.to_owned();
            let thread = thread.clone();
            let bot_id = thread.bot.bot_id.clone();
            let pending = turn_id.clone();
            if self
                .spawn_background(async move {
                    n.process_turn(&net, thread, pending, intent, work).await;
                })
                .is_err()
            {
                self.finish_bot_turn(
                    network,
                    BotRecord::Reply {
                        replaces: None,
                        bot_id,
                        turn_id,
                        text: "节点繁忙，未能开始回复。请稍后重新发送。".into(),
                        failed: true,
                        drafts: Vec::new(),
                    },
                )
                .await
                .context(vibeface_protocol::OutcomeUnknown(
                    "message recorded; check the original turn".into(),
                ))?;
            }
        }
        Ok(serde_json::to_value(thread)?)
    }

    async fn finish_bot_turn(self: &Arc<Self>, network: &str, mut record: BotRecord) -> Result<()> {
        if record.validate(network).is_err()
            && let BotRecord::Reply {
                replaces,
                text,
                drafts,
                failed,
                ..
            } = &mut record
        {
            *replaces = None;
            *text = "回复格式或长度超出限制，请缩短请求后再试。".into();
            drafts.clear();
            *failed = true;
        }
        let identity = self.identity.clone();
        let net = network.to_owned();
        let entry = self
            .store
            .call("bot.reply", move |s| s.append_bot(&identity, &net, record))
            .await?;
        self.announce_bot_change(network, entry);
        Ok(())
    }

    async fn answer_bot(
        &self,
        network: &str,
        thread: &BotThread,
        planning: bool,
        revise: Option<&TicketDraft>,
    ) -> Result<(String, Vec<TicketDraft>)> {
        let _slot = self.bot_slots.acquire().await?;
        let _work = self.maintenance.enter()?;
        let local = self.identity.device_id()?;
        let nodes = self.nodes_list(network).await?;
        let nodes: Vec<_> = nodes["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .take(64)
            .map(|n| {
                json!({"device_id":n["device_id"],"name":n["name"],"online":n["online"],
                "agents":n["capabilities"]["execution"],
                    "projects":n["capabilities"]["projects"],
                    "execution_models":n["capabilities"]["execution_models"],
                    "available_models":n["capabilities"]["available_models"],
                    "unavailable_agents":n["capabilities"]["unavailable_agents"]})
            })
            .collect();
        let net = network.to_owned();
        let bot = thread.bot.bot_id.clone();
        let results: Vec<_> = self
            .store
            .read("bot.results", move |s| s.bot_results(&net, &bot))
            .await?
            .into_iter()
            .map(|m| json!({"ticket":m.message_id,"result":m.content}))
            .collect();
        let instruction = if planning {
            prompt::planning_instruction(revise)
        } else {
            String::new()
        };
        let (system, messages) = prompt::context(thread, &nodes, &results, &instruction);
        ensure!(
            !messages.is_empty(),
            "planning context exceeds the message budget"
        );
        let reply = self
            .answer_with_fallback(
                network,
                &local,
                &nodes,
                NodeChatRequest {
                    target_node: None,
                    agent: Some(thread.bot.agent.clone()),
                    model: thread.bot.model.clone(),
                    cwd: None,
                    system_prompt: Some(system),
                    messages,
                    include_recent_tickets: false,
                },
            )
            .await?;
        let defaults = revise.map(|draft| prompt::revision_defaults(&thread.bot, draft));
        Ok(prompt::parse_reply(
            defaults.as_ref().unwrap_or(&thread.bot),
            &local,
            &reply.text,
            &nodes,
        ))
    }

    async fn answer_with_fallback(
        &self,
        network: &str,
        local: &str,
        nodes: &[Value],
        mut request: NodeChatRequest,
    ) -> Result<NodeChatResponse> {
        let mut result = self.infer_chat(network, request.clone()).await;
        if request.model.is_some()
            && result.as_ref().err().and_then(route_failure) == Some(FailureKind::NoModel)
        {
            let agent = request.agent.as_deref().unwrap_or_default();
            let same_default =
                self.providers()
                    .switches
                    .execution_models
                    .iter()
                    .any(|(provider, model)| {
                        provider.name() == agent && Some(model) == request.model.as_ref()
                    });
            if !same_default {
                request.model = None;
                result = self.infer_chat(network, request.clone()).await;
            }
        }
        let Err(error) = result else { return result };
        let Some(kind) = route_failure(&error) else {
            return Err(error);
        };
        let agent = request.agent.as_deref().unwrap_or_default();
        let mut peer = alternate_chat_node(nodes, local, agent);
        if peer.is_none() {
            // The directory can predate a provider change. Probe capabilities without sending
            // any conversation content before selecting a peer for the single inference.
            peer = tokio::time::timeout(Duration::from_secs(3), async {
                for node in nodes {
                    let Some(id) = node["device_id"].as_str() else {
                        continue;
                    };
                    if id == local || node["online"] != true {
                        continue;
                    }
                    let mut probe = json!({"type": "capabilities"});
                    if let Ok(caps) = self.peer_rpc_readonly(network, id, &mut probe).await
                        && caps["execution"]
                            .as_array()
                            .is_some_and(|agents| agents.iter().any(|a| a == agent))
                    {
                        return Some(id);
                    }
                }
                None
            })
            .await
            .unwrap_or_default();
        }
        let Some(peer) = peer else { return Err(error) };
        if kind == FailureKind::NoModel {
            request.model = None;
        }
        request.target_node = Some(peer.to_owned());
        self.node_chat(network, request).await
    }

    async fn proposal_issuer(&self, network: &str, req: &BotDecideRequest) -> Result<String> {
        let net = network.to_owned();
        let req = req.clone();
        self.store
            .read("bot.issuer", move |s| {
                Ok(s.bot_proposal_issuer(&net, &req)?.0)
            })
            .await
    }

    pub(super) async fn forwarded_bot_decision(
        self: &Arc<Self>,
        network: &str,
        mut args: Value,
        review: Option<BotWork>,
    ) -> Result<Value> {
        crate::logging::blank_credentials_in(&mut args);
        let req: BotDecideRequest = serde_json::from_value(args)?;
        req.validate().map_err(anyhow::Error::msg)?;
        ensure!(
            self.proposal_issuer(network, &req).await? == self.identity.device_id()?,
            "wrong Node for this proposal"
        );
        self.own_decision(network, req, review).await
    }

    async fn own_decision(
        self: &Arc<Self>,
        network: &str,
        req: BotDecideRequest,
        review: Option<BotWork>,
    ) -> Result<Value> {
        let n = self.clone();
        let net = network.to_owned();
        self.own_bot_write(async move {
            n.resolve_proposal(&net, req, review.map(work::Claim::Chat))
                .await
        })
        .await
    }

    async fn resolve_proposal(
        self: &Arc<Self>,
        network: &str,
        req: BotDecideRequest,
        guard: Option<work::Claim>,
    ) -> Result<Value> {
        let net = network.to_owned();
        let req = self
            .store
            .read("bot.review_dependencies", move |s| {
                s.complete_bot_decision(&net, req)
            })
            .await?;
        let record = BotRecord::Decision {
            request: req.clone(),
        };
        record.validate(network)?;
        let net = network.to_owned();
        let check = record.clone();
        let seen = self
            .store
            .call("bot.check_decision", move |s| s.bot_seen(&net, &check))
            .await?;
        let local = self.identity.device_id()?;
        let reference = dispatch_ref(&req.proposal_id);
        let mut deliver = req.draft.is_some();
        if let Some(draft) = &req.draft {
            let target = draft
                .target_node
                .as_deref()
                .context("select an execution node")?;
            self.membership_state().await?.project()?.node(target)?;
            if guard.is_some() && seen {
                bail!("already claimed");
            }
            let bound = Some(draft.cwd.as_str());
            if seen {
                // Only an explicit replay of the same confirmed request can complete an
                // interrupted handoff. A lagging local projection is not proof of absence.
                deliver = self
                    .ticket_receipt(network, target, &reference)
                    .await?
                    .is_none();
            } else if target == local {
                self.check_bot_target(&draft.cwd, &draft.agent, draft.model.as_deref(), bound)
                    .await?;
            } else {
                let mut payload = json!({"type":"check_draft_target","cwd":draft.cwd,"agent":draft.agent,"model":draft.model,"bound_cwd":bound});
                let response = self
                    .peer_rpc_readonly(network, target, &mut payload)
                    .await
                    .map_err(|error| self.explain_unreachable(network, target, error))?;
                ensure!(response["ready"] == true, "target Node is not ready");
            }
        }
        if !seen {
            let net = network.to_owned();
            let id = self.identity.clone();
            let entry = self
                .store
                .call("bot.claim_proposal", move |s| {
                    if let Some(guard) = guard {
                        guard.check(s, &net, record.bot_id())?;
                    }
                    s.append_bot(&id, &net, record)
                })
                .await?;
            deliver &= entry.is_some();
            self.announce_bot_change(network, entry);
        }
        if deliver && let Some(draft) = req.draft {
            let params = TicketCreateParams {
                title: draft.title,
                prompt: draft.prompt,
                cwd: draft.cwd,
                target_node: draft.target_node,
                agent: Some(draft.agent),
                model: draft.model,
                effort: None,
                isolation: None,
                call_ref: Some(reference),
            };
            self.ticket_create(network, &local, params).await.context(
                vibeface_protocol::OutcomeUnknown(
                    "dispatch outcome unknown; check the linked ticket before retrying".into(),
                ),
            )?;
        }
        let net = network.to_owned();
        let view = self
            .store
            .read("bot.decision_result", move |s| {
                s.bot_thread(&net, &latest(&req.bot_id))
            })
            .await
            .context(vibeface_protocol::OutcomeUnknown(
                "decision recorded; check the original proposal".into(),
            ))?;
        Ok(serde_json::to_value(view)?)
    }
}

fn bot_failure_message(error: &anyhow::Error) -> &'static str {
    let kind = error
        .downcast_ref::<vibeface_bridge::failure::ExecFailure>()
        .map(|failure| failure.kind)
        .unwrap_or(FailureKind::Unknown);
    match kind {
        FailureKind::MissingKey => "节点没有配置这个模型服务的密钥。",
        FailureKind::AuthFailed => "模型服务拒绝了验证。请检查节点的登录状态或密钥。",
        FailureKind::Quota => "模型服务的额度已用完或请求过于频繁。",
        FailureKind::MissingBinary => "节点找不到所选的执行程序。请检查安装位置。",
        FailureKind::ExecutionDisabled => "节点没有启用所选的执行程序。",
        FailureKind::NoModel => "所选模型不可用。请检查模型设置。",
        FailureKind::NoBot => "目标节点没有启用 Bot 服务。",
        FailureKind::WriterBusy => "另一个进程正在使用这个会话。",
        FailureKind::Rejected => "这次请求被拒绝了。",
        FailureKind::TimedOut => "等待模型回复超时，暂时无法确认结果。请先查看对话状态。",
        FailureKind::Transport | FailureKind::Restarted | FailureKind::Lost => {
            "回复中断，暂时无法确认结果。请先查看对话状态。"
        }
        FailureKind::Unknown => "没有收到回复，原因尚未确认。请检查节点和模型服务的状态。",
    }
}

fn bot_reply_outcome(
    result: Result<(String, Vec<TicketDraft>)>,
) -> (String, Vec<TicketDraft>, bool) {
    match result {
        Ok((text, drafts)) if !text.trim().is_empty() => {
            (truncate(text, MAX_MESSAGE_BYTES), drafts, false)
        }
        Ok(_) => ("模型返回了空回复。".into(), Vec::new(), true),
        Err(error) => (bot_failure_message(&error).into(), Vec::new(), true),
    }
}

fn latest(bot_id: &str) -> BotGetRequest {
    BotGetRequest {
        bot_id: bot_id.into(),
        before: None,
        limit: None,
    }
}

fn truncate(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        let mut cut = limit;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    text
}

#[cfg(test)]
mod routing_tests {
    use super::*;
    use vibeface_bridge::failure::ExecFailure;

    #[test]
    fn bot_alternate_is_online_and_uses_the_same_provider() {
        let nodes = [
            json!({"device_id":"local","online":true,"agents":["codex"]}),
            json!({"device_id":"down","online":false,"agents":["codex"]}),
            json!({"device_id":"other","online":true,"agents":["claude"]}),
            json!({"device_id":"peer","online":true,"agents":["codex"]}),
        ];
        assert_eq!(alternate_chat_node(&nodes, "local", "codex"), Some("peer"));
        assert_eq!(alternate_chat_node(&nodes[..3], "local", "codex"), None);
    }

    #[test]
    fn bot_never_retries_ambiguous_or_tool_failures() {
        for kind in [
            FailureKind::TimedOut,
            FailureKind::Transport,
            FailureKind::Lost,
            FailureKind::Rejected,
            FailureKind::Unknown,
        ] {
            assert_eq!(
                route_failure(&ExecFailure::new(kind, "not logged in").into()),
                None
            );
        }
        assert_eq!(
            route_failure(&ExecFailure::upstream("unknown model", FailureKind::Unknown).into()),
            Some(FailureKind::NoModel)
        );
        assert_eq!(route_failure(&anyhow::anyhow!("unknown model")), None);
    }

    #[test]
    fn reply_failure_uses_only_the_typed_reason() {
        for (kind, expected) in [
            (FailureKind::MissingKey, "密钥"),
            (FailureKind::AuthFailed, "登录"),
            (FailureKind::NoModel, "模型不可用"),
            (FailureKind::Quota, "额度"),
            (FailureKind::TimedOut, "超时"),
            (FailureKind::Transport, "中断"),
            (FailureKind::Lost, "中断"),
            (FailureKind::Unknown, "尚未确认"),
        ] {
            let error = anyhow::Error::new(ExecFailure::new(kind, "private diagnostic"))
                .context("private context");
            let (text, drafts, failed) = bot_reply_outcome(Err(error));
            assert!(failed && drafts.is_empty());
            assert!(text.contains(expected) && !text.contains("private"));
            assert_eq!(text.contains("登录"), kind == FailureKind::AuthFailed);
        }
        let (text, _, failed) = bot_reply_outcome(Err(anyhow::anyhow!("not logged in")));
        assert!(failed && text.contains("尚未确认"));
        assert!(!text.contains("登录") && !text.contains("重新发送"));
        let (text, _, failed) = bot_reply_outcome(Ok(("   ".into(), vec![])));
        assert!(failed && text.contains("空回复"));
    }
}
