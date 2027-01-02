//! Where ticket reports sit inside one page of chat. Reports stay on the page of the turn
//! that proposed them, so paging and per-page refreshes keep working.
use super::*;
use std::collections::HashMap;

pub(super) struct Turn {
    pub(super) messages: Vec<BotMessage>,
    pub(super) reports: Vec<BotMessage>,
}

impl Turn {
    fn id(&self) -> &str {
        &self.messages[0].message_id
    }

    fn proposals(&self) -> &[BotProposal] {
        self.messages.get(1).map_or(&[], |reply| &reply.proposals)
    }
}

/// A chat action and its place in its author's journal.
struct Action {
    turn: usize,
    author: String,
    seq: i64,
    work: BotWork,
}

/// Author and journal position of each proposal's decision.
type Decisions = HashMap<String, (String, i64)>;

fn journal_entry(envelope: &str) -> Result<JournalEntry> {
    let signed: SignedEntry = serde_json::from_str(envelope)?;
    Ok(serde_json::from_str(&signed.canonical_body)?)
}

impl Store {
    /// Places each report after the turns that started no later than the ticket ended, and
    /// never before the chat action that dispatched or cancelled it, whatever the clocks say.
    pub(super) fn order_reports(
        &self,
        network: &str,
        bot: &str,
        mut turns: Vec<Turn>,
    ) -> Result<Vec<BotMessage>> {
        let mut placed: Vec<(usize, BotMessage)> = Vec::new();
        if turns.iter().any(|turn| !turn.reports.is_empty()) {
            let index: HashMap<String, usize> = turns
                .iter()
                .enumerate()
                .map(|(i, turn)| (turn.id().to_owned(), i))
                .collect();
            let (actions, decisions) = self.page_actions(network, bot, &turns, &index)?;
            for (origin, turn) in turns.iter().enumerate() {
                for report in &turn.reports {
                    let Some(card) = turn.proposals().iter().find(|card| {
                        card.ticket_id.as_deref() == report.message_id.strip_prefix("report-")
                    }) else {
                        placed.push((origin, report.clone()));
                        continue;
                    };
                    let mut at = origin;
                    let reference = card.decision_ref.as_deref().unwrap_or_default();
                    if let Some(&i) = reference
                        .strip_prefix("review-")
                        .and_then(|id| index.get(id))
                    {
                        at = at.max(i);
                    }
                    let cancelled = card
                        .ticket
                        .as_ref()
                        .is_some_and(|t| t.state == TicketState::Cancelled);
                    let decision = reference
                        .strip_prefix("plan-")
                        .and_then(|_| decisions.get(&card.proposal_id));
                    let mut started = None;
                    for action in actions.iter().filter(|a| a.turn > origin) {
                        match &action.work {
                            BotWork::Cancel { ticket_id, .. }
                                if cancelled && card.ticket_id.as_ref() == Some(ticket_id) =>
                            {
                                at = at.max(action.turn);
                            }
                            BotWork::RunPlan { proposal_id, .. }
                                if decision.is_some_and(|(author, seq)| {
                                    *author == action.author && action.seq < *seq
                                }) && turn
                                    .proposals()
                                    .iter()
                                    .any(|c| &c.proposal_id == proposal_id) =>
                            {
                                started = started.max(Some(action.turn));
                            }
                            _ => {}
                        }
                    }
                    at = at.max(started.unwrap_or(origin));
                    while turns
                        .get(at + 1)
                        .is_some_and(|next| next.messages[0].created_at_ms <= report.created_at_ms)
                    {
                        at += 1;
                    }
                    placed.push((at, report.clone()));
                }
            }
        }
        placed.sort_by_key(|(at, report)| (*at, report.created_at_ms));
        for (at, report) in placed {
            turns[at].messages.push(report);
        }
        Ok(turns.into_iter().flat_map(|turn| turn.messages).collect())
    }

    /// The interrupted plan is the turn's own, or the one its `RunPlan` action named.
    pub(super) fn interrupted_plan_failed(
        &self,
        network: &str,
        bot: &str,
        turn: &str,
        own: &[BotProposal],
    ) -> Result<bool> {
        if !own.is_empty() {
            return Ok(prerequisite_failed(own));
        }
        let mut stmt = self.connection.prepare(
            "SELECT l.author,l.envelope FROM bot_turns t JOIN ticket_log l
             ON l.network_id=t.network_id AND l.ticket_id=t.bot_id AND l.author=t.author
             AND l.created_at_ms=t.created_at_ms AND l.kind='bot_question'
             WHERE t.network_id=? AND t.bot_id=? AND t.turn_id=?",
        )?;
        let mut rows = stmt.query(params![network, bot, turn])?;
        while let Some(row) = rows.next()? {
            let author: String = row.get(0)?;
            if let EntryBody::Bot(record) = journal_entry(&row.get::<_, String>(1)?)?.body
                && let BotRecord::Question { request, .. } = *record
                && turn_id_for(&author, bot, &request.call_ref) == turn
                && let Some(BotWork::RunPlan { proposal_id, .. }) = request.work
            {
                let plan: String = self.connection.query_row(
                    "SELECT turn_id FROM bot_proposals WHERE network_id=? AND bot_id=? AND proposal_id=?",
                    params![network, bot, proposal_id],
                    |r| r.get(0),
                )?;
                return Ok(prerequisite_failed(&self.bot_plan(network, bot, &plan)?));
            }
        }
        Ok(false)
    }

    fn page_actions(
        &self,
        network: &str,
        bot: &str,
        turns: &[Turn],
        index: &HashMap<String, usize>,
    ) -> Result<(Vec<Action>, Decisions)> {
        let mut actions = Vec::new();
        let mut decisions = HashMap::new();
        // Only turns after the first report's origin can matter.
        let first = turns
            .iter()
            .position(|turn| !turn.reports.is_empty())
            .unwrap_or(0);
        if first + 1 >= turns.len() {
            return Ok((actions, decisions));
        }
        let since = turns[first..]
            .iter()
            .map(|turn| turn.messages[0].created_at_ms)
            .min()
            .unwrap_or(0);
        let mut stmt = self.connection.prepare(
            "SELECT author,seq,envelope FROM ticket_log WHERE network_id=? AND ticket_id=?
             AND kind IN ('bot_question','bot_decision') AND created_at_ms>=?",
        )?;
        let mut rows = stmt.query(params![network, bot, since])?;
        while let Some(row) = rows.next()? {
            let author: String = row.get(0)?;
            let seq: i64 = row.get(1)?;
            let EntryBody::Bot(record) = journal_entry(&row.get::<_, String>(2)?)?.body else {
                continue;
            };
            match *record {
                BotRecord::Question {
                    request:
                        BotSendRequest {
                            work: Some(work),
                            call_ref,
                            ..
                        },
                    ..
                } => {
                    if let Some(&turn) = index.get(&turn_id_for(&author, bot, &call_ref)) {
                        actions.push(Action {
                            turn,
                            author,
                            seq,
                            work,
                        });
                    }
                }
                BotRecord::Decision { request } => {
                    decisions.insert(request.proposal_id, (author, seq));
                }
                _ => {}
            }
        }
        Ok((actions, decisions))
    }
}
