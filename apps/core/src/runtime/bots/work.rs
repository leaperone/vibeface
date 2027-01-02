//! Only a freshly accepted request can start a plan. Projection and recovery never call this module.
use super::*;
use crate::store::Store;
use tokio::sync::broadcast::error::RecvError;

pub(super) enum Claim {
    Chat(BotWork),
    Plan { revision: String },
}

impl Claim {
    pub(super) fn check(&self, store: &Store, network: &str, bot: &str) -> Result<()> {
        match self {
            Self::Chat(work) => {
                store.bot_action_target(network, bot, work)?;
            }
            Self::Plan { revision, .. } => {
                ensure!(
                    store.bot_profile(network, bot)?.0.revision == *revision,
                    "Bot settings changed"
                );
            }
        }
        Ok(())
    }
}

fn in_scope(bot: &BotProfile, draft: &TicketDraft) -> bool {
    bot.target_node.is_some()
        && !bot.cwd.is_empty()
        && draft.target_node == bot.target_node
        && draft.cwd == bot.cwd
        && draft.agent == bot.agent
        && draft.model == bot.model
}

enum Next {
    Dispatch(usize),
    Wait,
    Done,
    Blocked,
}

fn next_step(cards: &[BotProposal]) -> Next {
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
            match (&parent.state, &parent.ticket) {
                (ProposalState::Dismissed, _) => return Next::Blocked,
                (_, Some(t)) if t.state.is_terminal() => {
                    if t.state != TicketState::Finished
                        || t.outcome != Some(TicketOutcome::Completed)
                    {
                        return Next::Blocked;
                    }
                }
                _ => ready = false,
            }
        }
        if ready {
            return Next::Dispatch(i);
        }
        waiting = true;
    }
    if waiting { Next::Wait } else { Next::Done }
}

impl Runtime {
    pub(super) async fn process_turn(
        self: &Arc<Self>,
        network: &str,
        thread: BotThread,
        turn: String,
        intent: BotIntent,
        work: Option<BotWork>,
    ) {
        let bot = &thread.bot;
        let mut replaces = None;
        let mut authorized = None;
        let result = match work.as_ref() {
            None | Some(BotWork::Automate { .. }) => {
                let planning = intent == BotIntent::Ticket;
                let result = self.answer_bot(network, &thread, planning, None).await;
                match result {
                    Ok((_, drafts))
                        if matches!(work, Some(BotWork::Automate { ref revision }) if revision == &bot.revision)
                            && !drafts.is_empty() =>
                    {
                        if drafts.iter().all(|d| in_scope(bot, d)) {
                            authorized = Some(turn.clone());
                            Ok((
                                "按本次授权处理计划，派发进度以工单卡片为准。".into(),
                                drafts,
                            ))
                        } else {
                            Ok((
                                "草稿与授权项目或执行配置不一致，已暂停自动派发。请核对。".into(),
                                drafts,
                            ))
                        }
                    }
                    Ok((text, drafts)) if planning && drafts.is_empty() => {
                        Ok((format!("还没有生成工单。{text}"), vec![]))
                    }
                    other => other,
                }
            }
            Some(action) => {
                self.handle_work(
                    network,
                    &thread,
                    &turn,
                    action,
                    &mut replaces,
                    &mut authorized,
                )
                .await
            }
        };
        let (text, drafts, failed) = bot_reply_outcome(result);
        let record = BotRecord::Reply {
            bot_id: bot.bot_id.clone(),
            turn_id: turn.clone(),
            text,
            drafts,
            failed,
            replaces,
        };
        let mut recorded = Ok(());
        if let Some(plan) = authorized.clone() {
            let (net, id, key) = (network.to_owned(), bot.bot_id.clone(), turn.clone());
            // Marked before the reply, so an accepted plan cannot be lost silently.
            recorded = self
                .store
                .call("bot.mark_plan", move |s| {
                    s.mark_active_plan(&net, &id, &key, &plan)
                })
                .await;
        }
        if recorded.is_ok() {
            recorded = self.finish_bot_turn(network, record).await;
        }
        if recorded.is_err() {
            self.clear_active_plan(network, &turn).await;
            // A concurrent decision may have superseded an edit while inference was running.
            let _ = self
                .finish_bot_turn(
                    network,
                    BotRecord::Reply {
                        bot_id: bot.bot_id.clone(),
                        turn_id: turn,
                        replaces: None,
                        text: "草稿已变化，请刷新后核对。".into(),
                        failed: true,
                        drafts: vec![],
                    },
                )
                .await;
            return;
        }
        if let Some(plan) = authorized {
            let outcome = tokio::time::timeout(
                Duration::from_secs(3600),
                self.advance_plan(network, bot, &plan),
            )
            .await;
            // Shutdown cancels local tickets. Leave the marker for the restart notice.
            if self.ticket_drain.is_stopping() {
                return;
            }
            let reason = match outcome {
                Ok(Ok(None)) => return self.clear_active_plan(network, &turn).await,
                Ok(Ok(Some(reason))) => reason,
                Ok(Err(error))
                    if error
                        .downcast_ref::<vibeface_protocol::OutcomeUnknown>()
                        .is_some() =>
                {
                    PlanPause::Unknown
                }
                Ok(Err(_)) => PlanPause::Changed,
                Err(_) => PlanPause::TimedOut,
            };
            let notice = BotRecord::PlanPaused {
                bot_id: bot.bot_id.clone(),
                turn_id: turn.clone(),
                reason,
            };
            if self.finish_bot_turn(network, notice).await.is_err() {
                tracing::warn!(event = "bot.plan_pause_not_recorded");
            } else {
                self.clear_active_plan(network, &turn).await;
            }
        }
    }

    async fn clear_active_plan(&self, network: &str, turn: &str) {
        let (net, key) = (network.to_owned(), turn.to_owned());
        let _ = self
            .store
            .call("bot.clear_plan", move |s| s.clear_active_plan(&net, &key))
            .await;
    }

    async fn handle_work(
        self: &Arc<Self>,
        network: &str,
        thread: &BotThread,
        turn: &str,
        action: &BotWork,
        replaces: &mut Option<String>,
        authorized: &mut Option<String>,
    ) -> Result<(String, Vec<TicketDraft>)> {
        let bot = &thread.bot;
        let net = network.to_owned();
        let id = bot.bot_id.clone();
        let request = action.clone();
        let Ok(cards) = self
            .store
            .read("bot.review", move |s| {
                s.bot_action_target(&net, &id, &request)
            })
            .await
        else {
            return Ok((
                "找不到唯一匹配的待办，或设置已变化。请刷新并在对应卡片上操作。".into(),
                vec![],
            ));
        };
        let say = |text: &str| Ok((text.to_string(), vec![]));
        let proposal_id = match action {
            BotWork::Cancel { ticket_id, .. } => {
                return match self
                    .ticket_cancel(network, &self.identity.device_id()?, ticket_id, None)
                    .await
                {
                    Ok(detail) if detail.state == TicketState::Cancelled => say("工单已取消。"),
                    Ok(detail) if detail.state.is_terminal() => say("工单已经结束。"),
                    Ok(_) => say("已请求取消，请查看工单状态。"),
                    Err(_) => say("取消结果尚未确认，请刷新原工单。"),
                };
            }
            BotWork::RunPlan { proposal_id, .. } => {
                if !cards.iter().all(|c| in_scope(bot, &c.draft)) {
                    return say("请先将整个计划绑定到同一项目、代理和模型，或逐张确认。");
                }
                let net = network.to_owned();
                let id = bot.bot_id.clone();
                let key = proposal_id.clone();
                let issuer = self.identity.device_id()?;
                let Ok(plan) = self
                    .store
                    .read("bot.plan_turn", move |s| {
                        s.bot_plan_turn(&net, &id, &key, &issuer)
                    })
                    .await
                else {
                    return say("请连接提出计划的节点后再继续。");
                };
                if matches!(next_step(&cards), Next::Blocked) {
                    return say("前置工单未成功，无法继续执行计划。");
                }
                *authorized = Some(plan);
                return say("已确认计划。前置工单成功后才会派发后续步骤。");
            }
            BotWork::Confirm { proposal_id, .. }
            | BotWork::Dismiss { proposal_id, .. }
            | BotWork::Revise { proposal_id, .. } => proposal_id,
            BotWork::Automate { .. } => unreachable!(),
        };
        let card = cards
            .iter()
            .find(|c| &c.proposal_id == proposal_id)
            .context("missing selected draft")?;
        if matches!(action, BotWork::Revise { .. }) {
            let check = BotDecideRequest {
                bot_id: bot.bot_id.clone(),
                proposal_id: proposal_id.clone(),
                call_ref: turn.to_owned(),
                decision: BotDecision::Dismiss,
                draft: None,
            };
            if self.proposal_issuer(network, &check).await? != self.identity.device_id()? {
                return say("请连接提出这张草稿的节点后再修改，原草稿已保留。");
            }
            let (text, drafts) = self
                .answer_bot(network, thread, true, Some(&card.draft))
                .await?;
            if drafts.len() != 1 || !drafts[0].depends_on.is_empty() {
                return say("没有生成唯一的新草稿，原草稿已保留。请说明要修改的内容。");
            }
            *replaces = Some(proposal_id.clone());
            return Ok((text, drafts));
        }
        let dispatch = matches!(action, BotWork::Confirm { .. });
        let req = BotDecideRequest {
            bot_id: bot.bot_id.clone(),
            proposal_id: proposal_id.clone(),
            call_ref: format!("review-{turn}"),
            decision: if dispatch {
                BotDecision::Dispatch
            } else {
                BotDecision::Dismiss
            },
            draft: dispatch.then(|| card.draft.clone()),
        };
        if req.validate().is_err() {
            return say("请先补全目标、工作目录和代理，再确认派发。");
        }
        let answer = self.route_review(network, req, Some(action.clone())).await;
        match answer {
            Ok(_) if dispatch => say("已提交派发，请查看工单进度。"),
            Ok(_) => say("已忽略这张草稿。"),
            Err(error)
                if error
                    .downcast_ref::<vibeface_protocol::OutcomeUnknown>()
                    .is_some() =>
            {
                say("提交结果尚未确认，请核对原卡片，勿重复创建。")
            }
            Err(_) => say("未能确认操作，请检查草稿状态、前置工单、目录和执行代理。"),
        }
    }

    async fn advance_plan(
        self: &Arc<Self>,
        network: &str,
        bot: &BotProfile,
        turn: &str,
    ) -> Result<Option<PlanPause>> {
        let mut events = self.events.subscribe();
        loop {
            let (net, id, key) = (network.to_owned(), bot.bot_id.clone(), turn.to_owned());
            let cards = self
                .store
                .read("bot.plan", move |s| s.bot_plan(&net, &id, &key))
                .await?;
            ensure!(
                self.writable() && cards.iter().all(|c| in_scope(bot, &c.draft)),
                "plan scope changed"
            );
            match next_step(&cards) {
                Next::Done => return Ok(None),
                Next::Blocked => return Ok(Some(PlanPause::Blocked)),
                Next::Wait => loop {
                    match events.recv().await {
                        Ok(update) if update.network_id != network => continue,
                        Err(RecvError::Closed) => return Ok(None),
                        _ => break,
                    }
                },
                Next::Dispatch(i) => {
                    let card = &cards[i];
                    let req = BotDecideRequest {
                        bot_id: bot.bot_id.clone(),
                        proposal_id: card.proposal_id.clone(),
                        call_ref: format!("plan-{}", card.proposal_id),
                        decision: BotDecision::Dispatch,
                        draft: Some(card.draft.clone()),
                    };
                    let _work = self.maintenance.enter()?;
                    self.resolve_proposal(
                        network,
                        req,
                        Some(Claim::Plan {
                            revision: bot.revision.clone(),
                        }),
                    )
                    .await?;
                }
            }
        }
    }
}
