//! Projections of signed Bot records. Replication only changes queryable state.
use super::Store;
use crate::{
    crypto::LocalIdentity,
    model::{bots::*, *},
};
use anyhow::{Context as _, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use vibeface_protocol::bots::*;

pub(super) fn authorize(
    db: &Connection,
    network: &str,
    author: &str,
    record: &BotRecord,
) -> Result<()> {
    let bot = record.bot_id();
    if let Some((reference, _)) = record.receipt()? {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_receipts WHERE network_id=? AND bot_id=? AND call_ref=? AND author=?)",
            params![network, bot, reference, author], |r| r.get(0),
        )?;
        ensure!(!exists, "duplicate Bot request");
    }
    match record {
        BotRecord::PlanPaused { turn_id, .. } => {
            let answered:bool=db.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_turns WHERE network_id=? AND bot_id=? AND turn_id=? AND author=? AND reply IS NOT NULL)",
                params![network,bot,turn_id,author],|r|r.get(0))?;
            ensure!(answered, "only the accepting Node can report a paused plan");
        }
        BotRecord::Reply {
            turn_id, replaces, ..
        } => {
            if let Some(old) = replaces {
                let (issuer, pending) = proposal_issuer(db, network, bot, old)?;
                ensure!(
                    pending && issuer == author,
                    "only the issuer can replace a pending draft"
                );
            }
            let open: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_turns WHERE network_id=? AND bot_id=? AND turn_id=? AND author=? AND reply IS NULL)",
                params![network, bot, turn_id, author], |r| r.get(0),
            )?;
            ensure!(open, "only the accepting Node can answer an open turn");
        }
        BotRecord::Decision { request } => {
            let (issuer, pending) = proposal_issuer(db, network, bot, &request.proposal_id)?;
            ensure!(
                issuer == author,
                "only the proposing Node can resolve a proposal"
            );
            ensure!(pending, "this proposal already has a decision");
        }
        // The other Node's profile update or initial profile may not have been pulled yet.
        BotRecord::Question { .. } | BotRecord::Profile { .. } | BotRecord::ImportedTurn { .. } => {
        }
    }
    Ok(())
}

fn proposal_issuer(db: &Connection, network: &str, bot: &str, id: &str) -> Result<(String, bool)> {
    db.query_row(
        "SELECT t.author, p.decision IS NULL FROM bot_proposals p
         JOIN bot_turns t USING (network_id, bot_id, turn_id)
         WHERE p.network_id=? AND p.bot_id=? AND p.proposal_id=?",
        params![network, bot, id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?
    .context("unknown Bot proposal")
}

pub(super) fn project(db: &Connection, entry: &JournalEntry, record: &BotRecord) -> Result<()> {
    let net = &entry.network_id;
    let author = &entry.author;
    let bot = record.bot_id();
    let now = entry.created_at_ms;
    if let Some((reference, fingerprint)) = record.receipt()? {
        db.execute(
            "INSERT INTO bot_receipts(network_id,bot_id,call_ref,author,fingerprint) VALUES(?,?,?,?,?)",
            params![net, bot, reference, author, fingerprint],
        )?;
    }
    match record {
        BotRecord::PlanPaused {
            turn_id, reason, ..
        } => {
            db.execute(
                "UPDATE bot_turns SET reply=?,replied_at_ms=? WHERE network_id=? AND bot_id=? AND turn_id=? AND author=?",
                params![reason.message(),now,net,bot,turn_id,author])?;
        }
        BotRecord::Profile {
            version, config, ..
        } => {
            let profile = BotProfile {
                call_ref: config.call_ref.clone(),
                bot_id: bot.into(),
                name: config.name.clone(),
                instructions: config.instructions.clone(),
                project: config.project.clone(),
                memory: config.memory.clone(),
                agent: config.agent.clone(),
                model: config.model.clone(),
                cwd: config.cwd.clone(),
                target_node: config.target_node.clone(),
                revision: crate::crypto::digest(&serde_json::to_vec(entry)?),
                revision_order: format!("{version:016x}-{author}"),
                updated_at_ms: now,
            };
            // Offline edits converge by logical version and signing Node, never wall-clock order.
            db.execute(
                "INSERT INTO bot_profiles(network_id,bot_id,version,author,profile,updated_at_ms)
                 VALUES(?,?,?,?,?,?) ON CONFLICT(network_id,bot_id) DO UPDATE SET
                 version=excluded.version,author=excluded.author,profile=excluded.profile,updated_at_ms=excluded.updated_at_ms
                 WHERE (excluded.version,excluded.author) > (bot_profiles.version,bot_profiles.author)",
                params![net,bot,version,author,serde_json::to_string(&profile)?,now],
            )?;
        }
        BotRecord::Question { position, request } => {
            db.execute(
                "INSERT INTO bot_turns(network_id,bot_id,turn_id,author,call_ref,position,content,created_at_ms) VALUES(?,?,?,?,?,?,?,?)",
                params![net,bot,turn_id_for(author,&request.bot_id,&request.call_ref),author,request.call_ref,position,request.content,now],
            )?;
        }
        BotRecord::Reply {
            replaces,
            turn_id,
            text,
            failed,
            drafts,
            ..
        } => {
            let changed = db.execute(
                "UPDATE bot_turns SET reply=?,failed=?,replied_at_ms=?
                 WHERE network_id=? AND bot_id=? AND turn_id=? AND author=? AND reply IS NULL",
                params![text, failed, now, net, bot, turn_id, author],
            )?;
            ensure!(changed == 1, "missing Bot turn");
            if let Some(old) = replaces {
                let changed = db.execute(
                    "UPDATE bot_proposals SET decision='dismiss', decision_ref=? WHERE network_id=? AND bot_id=? AND proposal_id=? AND decision IS NULL",
                    params![turn_id,net,bot,old])?;
                ensure!(changed == 1, "draft was already handled");
            }
            for (ordinal, draft) in drafts.iter().enumerate() {
                db.execute(
                    "INSERT INTO bot_proposals(network_id,bot_id,proposal_id,turn_id,ordinal,draft)
                     VALUES(?,?,?,?,?,?)",
                    params![
                        net,
                        bot,
                        proposal_id_for(turn_id, ordinal),
                        turn_id,
                        ordinal,
                        serde_json::to_string(draft)?
                    ],
                )?;
            }
        }
        BotRecord::Decision { request } => {
            let ticket_id = request
                .draft
                .as_ref()
                .and_then(|d| d.target_node.as_ref())
                .map(|node| ticket_id_for(node, &dispatch_ref(&request.proposal_id)));
            let draft = request
                .draft
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let changed = db.execute(
                "UPDATE bot_proposals SET decision=?,decision_ref=?,ticket_id=?,draft=COALESCE(?,draft)
                 WHERE network_id=? AND bot_id=? AND proposal_id=? AND decision IS NULL",
                params![
                    request.decision.as_str(),
                    request.call_ref,
                    ticket_id,
                    draft,
                    net,
                    bot,
                    request.proposal_id
                ],
            )?;
            ensure!(changed == 1, "proposal is no longer pending");
        }
        BotRecord::ImportedTurn { position, request } => {
            db.execute(
                "INSERT INTO bot_turns(network_id,bot_id,turn_id,author,call_ref,position,content,created_at_ms,reply,failed,replied_at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                params![
                    net,
                    bot,
                    turn_id_for(author, &request.bot_id, &request.call_ref),
                    author,
                    request.call_ref,
                    position,
                    request.content,
                    now,
                    request.reply,
                    false,
                    now
                ],
            )?;
        }
    }
    Ok(())
}

impl Store {
    pub(crate) fn bot_profile(&self, network: &str, bot: &str) -> Result<(BotProfile, i64)> {
        let (raw, version): (String, i64) = self
            .connection
            .query_row(
                "SELECT profile,version FROM bot_profiles WHERE network_id=? AND bot_id=?",
                [network, bot],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .context("Bot not found on this Node")?;
        Ok((serde_json::from_str(&raw)?, version))
    }

    pub(crate) fn bot_list(&self, network: &str, after: Option<&str>) -> Result<BotListResponse> {
        // Bound both bytes and rows. Page by immutable IDs so a new reply cannot move a
        // profile across the cursor. Clients sort the collected profiles by activity.
        const MAX_PROFILES: usize = 128;
        const MAX_BYTES: usize = 640 * 1024;
        let mut stmt = self.connection.prepare(
            "SELECT b.profile, MAX(b.updated_at_ms, COALESCE((
                SELECT MAX(COALESCE(t.replied_at_ms,t.created_at_ms)) FROM bot_turns t
                WHERE t.network_id=b.network_id AND t.bot_id=b.bot_id),0)) AS activity
             FROM bot_profiles b WHERE b.network_id=? AND b.bot_id>? ORDER BY b.bot_id LIMIT ?",
        )?;
        let mut rows = stmt.query(params![
            network,
            after.unwrap_or_default(),
            MAX_PROFILES + 1
        ])?;
        let mut bots: Vec<BotProfile> = Vec::new();
        let mut bytes = 0;
        let mut next_after = None;
        while let Some(row) = rows.next()? {
            let mut profile: BotProfile = serde_json::from_str(&row.get::<_, String>(0)?)?;
            profile.updated_at_ms = row.get(1)?;
            bytes += serde_json::to_vec(&profile)?.len() + 1;
            if !bots.is_empty() && (bots.len() == MAX_PROFILES || bytes > MAX_BYTES) {
                next_after = bots.last().map(|bot| bot.bot_id.clone());
                break;
            }
            bots.push(profile);
        }
        Ok(BotListResponse { bots, next_after })
    }

    pub(crate) fn bot_proposal_issuer(
        &self,
        network: &str,
        request: &BotDecideRequest,
    ) -> Result<(String, bool)> {
        proposal_issuer(
            &self.connection,
            network,
            &request.bot_id,
            &request.proposal_id,
        )
    }

    // Check the full projection, not the current page. A chat action can only
    // target the same immutable proposal the user saw on their device.
    pub(crate) fn bot_action_target(
        &self,
        network: &str,
        bot: &str,
        work: &BotWork,
    ) -> Result<Vec<BotProposal>> {
        let (profile, _) = self.bot_profile(network, bot)?;
        ensure!(profile.revision == work.revision(), "Bot settings changed");
        if matches!(work, BotWork::Automate { .. }) {
            ensure!(
                profile.target_node.is_some() && !profile.cwd.trim().is_empty(),
                "bind a project first"
            );
            return Ok(vec![]);
        }
        let (key, open) = match work {
            BotWork::Cancel { ticket_id, .. } => (ticket_id, true),
            BotWork::Confirm { proposal_id, .. }
            | BotWork::Dismiss { proposal_id, .. }
            | BotWork::Revise { proposal_id, .. }
            | BotWork::RunPlan { proposal_id, .. } => (proposal_id, false),
            BotWork::Automate { .. } => unreachable!(),
        };
        let mut stmt = self.connection.prepare(
            "SELECT p.turn_id,p.proposal_id,p.ticket_id FROM bot_proposals p
             LEFT JOIN tickets t USING (network_id,ticket_id)
             WHERE p.network_id=? AND p.bot_id=? AND
             (CASE WHEN ? THEN p.decision='dispatch' AND t.state='open' ELSE p.decision IS NULL END)
             LIMIT 5",
        )?;
        let rows = stmt
            .query_map(params![network, bot, open], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let turn = &rows
            .iter()
            .find(|(_, id, ticket)| {
                if open {
                    ticket.as_ref() == Some(key)
                } else {
                    id == key
                }
            })
            .context("the selected work is no longer pending")?
            .0;
        if matches!(work, BotWork::RunPlan { .. }) {
            ensure!(
                rows.iter().all(|r| &r.0 == turn),
                "more than one pending plan"
            );
        } else {
            ensure!(rows.len() == 1, "ambiguous work");
        }
        let cards = self.bot_cards(network, bot, turn)?.0;
        if matches!(work, BotWork::Revise { .. }) {
            ensure!(
                cards.iter().all(|p| p.draft.depends_on.is_empty()),
                "cannot replace a step of a plan"
            );
        }
        Ok(cards)
    }

    pub(crate) fn bot_plan_turn(
        &self,
        network: &str,
        bot: &str,
        id: &str,
        issuer: &str,
    ) -> Result<String> {
        let (owner, pending) = proposal_issuer(&self.connection, network, bot, id)?;
        ensure!(owner == issuer && pending, "continue on the proposing Node");
        Ok(self.connection.query_row(
            "SELECT turn_id FROM bot_proposals WHERE network_id=? AND bot_id=? AND proposal_id=?",
            params![network, bot, id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn bot_plan(
        &self,
        network: &str,
        bot: &str,
        turn: &str,
    ) -> Result<Vec<BotProposal>> {
        Ok(self.bot_cards(network, bot, turn)?.0)
    }

    // Decisions from all clients use the original plan, including on receipt lookup.
    pub(crate) fn complete_bot_decision(
        &self,
        network: &str,
        mut request: BotDecideRequest,
    ) -> Result<BotDecideRequest> {
        if let Some(draft) = &mut request.draft {
            let saved: String = self.connection.query_row(
                "SELECT draft FROM bot_proposals WHERE network_id=? AND bot_id=? AND proposal_id=?",
                params![network, request.bot_id, request.proposal_id],
                |r| r.get(0),
            )?;
            draft.depends_on = serde_json::from_str::<TicketDraft>(&saved)?.depends_on;
        }
        Ok(request)
    }

    fn check_dependencies(&self, network: &str, request: &BotDecideRequest) -> Result<()> {
        let Some(draft) = request.draft.as_ref() else {
            return Ok(());
        };
        let (turn, saved): (String,String) = self.connection.query_row(
            "SELECT turn_id,draft FROM bot_proposals WHERE network_id=? AND bot_id=? AND proposal_id=?",
            params![network,request.bot_id,request.proposal_id],|r| Ok((r.get(0)?,r.get(1)?))
        )?;
        let original: TicketDraft = serde_json::from_str(&saved)?;
        ensure!(
            draft.depends_on == original.depends_on,
            "ticket dependencies changed"
        );
        if !original.depends_on.is_empty() {
            let cards = self.bot_plan(network, &request.bot_id, &turn)?;
            for step in original.depends_on {
                let ticket = step
                    .checked_sub(1)
                    .and_then(|i| cards.get(i))
                    .and_then(|card| card.ticket.as_ref());
                ensure!(
                    ticket.is_some_and(|t| t.state == TicketState::Finished
                        && t.outcome == Some(TicketOutcome::Completed)),
                    "wait for prior tickets to complete successfully"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn bot_seen(&self, network: &str, record: &BotRecord) -> Result<bool> {
        let Some((reference, fingerprint)) = record.receipt()? else {
            return Ok(false);
        };
        let mut stmt = self.connection.prepare(
            "SELECT fingerprint FROM bot_receipts WHERE network_id=? AND bot_id=? AND call_ref=?",
        )?;
        let mut rows = stmt.query(params![network, record.bot_id(), reference])?;
        let mut seen = false;
        while let Some(row) = rows.next()? {
            ensure!(
                row.get::<_, String>(0)? == fingerprint,
                "call_ref already used for another Bot request"
            );
            seen = true;
        }
        Ok(seen)
    }

    pub(crate) fn bot_import_status(
        &self,
        network: &str,
        req: &BotImportTurnRequest,
    ) -> Result<BotImportTurnResponse> {
        req.validate().map_err(anyhow::Error::msg)?;
        let mut record = BotRecord::ImportedTurn {
            position: 1,
            request: req.clone(),
        };
        let mut value = serde_json::to_value(&record)?;
        if crate::logging::blank_credentials_in(&mut value) {
            record = serde_json::from_value(value)?;
        }
        record.validate(network)?;
        let stored = self.bot_seen(network, &record)?;
        Ok(BotImportTurnResponse {
            bot_id: req.bot_id.clone(),
            call_ref: req.call_ref.clone(),
            stored,
        })
    }

    /// Runs on the single StoreActor writer. Admission, deduplication and append never await.
    pub(crate) fn append_bot(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        mut record: BotRecord,
    ) -> Result<Option<VerifiedEntry>> {
        let mut value = serde_json::to_value(&record)?;
        if crate::logging::blank_credentials_in(&mut value) {
            record = serde_json::from_value(value)?;
        }
        if self.bot_seen(network, &record)? {
            return Ok(None);
        }
        match &mut record {
            BotRecord::Profile {
                bot_id,
                version,
                previous,
                ..
            } => {
                if let Some(previous) = previous {
                    let (current, last) = self.bot_profile(network, bot_id)?;
                    ensure!(
                        current.revision == *previous,
                        "Bot settings changed. Reload before saving."
                    );
                    *version = last.checked_add(1).context("Bot revision limit reached")?;
                } else {
                    *version = 1;
                }
            }
            BotRecord::Question { position, request } => {
                if let Some(work) = &request.work {
                    self.bot_action_target(network, &request.bot_id, work)?;
                } else {
                    self.bot_profile(network, &request.bot_id)?;
                }
                let author = identity.device_id()?;
                let (last, busy): (i64, bool) = self.connection.query_row(
                    "SELECT COALESCE(MAX(position),0), EXISTS(SELECT 1 FROM bot_turns
                     WHERE network_id=?1 AND bot_id=?2 AND author=?3 AND reply IS NULL)
                     FROM bot_turns WHERE network_id=?1 AND bot_id=?2",
                    params![network, request.bot_id, author],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                ensure!(!busy, "this Bot is already answering on this Node");
                *position = last.checked_add(1).context("Bot turn limit reached")?;
            }
            BotRecord::ImportedTurn { position, request } => {
                self.bot_profile(network, &request.bot_id)?;
                let last: i64 = self.connection.query_row(
                    "SELECT COALESCE(MAX(position),0) FROM bot_turns
                     WHERE network_id=?1 AND bot_id=?2",
                    params![network, request.bot_id],
                    |r| r.get(0),
                )?;
                *position = last.checked_add(1).context("Bot turn limit reached")?;
            }
            BotRecord::Decision { request } => self.check_dependencies(network, request)?,
            BotRecord::Reply { .. } | BotRecord::PlanPaused { .. } => {}
        }
        Ok(Some(self.append_entry(
            identity,
            network,
            EntryBody::Bot(Box::new(record)),
        )?))
    }

    pub(crate) fn reconcile_bot_turns(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
    ) -> Result<usize> {
        let open = {
            let mut stmt=self.connection.prepare(
                "SELECT bot_id,turn_id FROM bot_turns WHERE network_id=? AND author=? AND reply IS NULL",
            )?;
            stmt.query_map(params![network, identity.device_id()?], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let count = open.len();
        for (bot_id, turn_id) in open {
            self.append_bot(
                identity,
                network,
                BotRecord::Reply {
                    replaces: None,
                    bot_id,
                    turn_id,
                    text: "节点重启中断了回复。请先核对原工单和草稿状态，不要重复派发。".into(),
                    failed: true,
                    drafts: Vec::new(),
                },
            )?;
        }
        self.reconcile_active_plans(identity, network)?;
        Ok(count)
    }

    /// Remembers locally that this Node is advancing a plan. The marker only lets the next
    /// start report an interruption; nothing is ever resumed from it.
    pub(crate) fn mark_active_plan(
        &self,
        network: &str,
        bot: &str,
        turn: &str,
        plan: &str,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT OR REPLACE INTO identity_meta(key,value) VALUES(?,?)",
            params![
                format!("{ACTIVE_PLAN}{network}:{turn}"),
                serde_json::to_string(&(bot, turn, plan))?
            ],
        )?;
        Ok(())
    }

    pub(crate) fn clear_active_plan(&self, network: &str, turn: &str) -> Result<()> {
        self.connection.execute(
            "DELETE FROM identity_meta WHERE key=?",
            [format!("{ACTIVE_PLAN}{network}:{turn}")],
        )?;
        Ok(())
    }

    /// Runs once at startup, after `reconcile_bot_turns`.
    fn reconcile_active_plans(&mut self, identity: &LocalIdentity, network: &str) -> Result<()> {
        let prefix = format!("{ACTIVE_PLAN}{network}:");
        let marked = {
            let mut stmt = self
                .connection
                .prepare("SELECT value FROM identity_meta WHERE substr(key,1,length(?1))=?1")?;
            stmt.query_map([&prefix], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let author = identity.device_id()?;
        for value in marked {
            let (bot_id, turn_id, plan): (String, String, String) = serde_json::from_str(&value)?;
            let reply: Option<String> = self
                .connection
                .query_row(
                    "SELECT reply FROM bot_turns WHERE network_id=? AND bot_id=? AND turn_id=? AND author=? AND failed=0",
                    params![network, bot_id, turn_id, author],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let cards = self.bot_plan(network, &bot_id, &plan)?;
            let next = next_step(&cards);
            let reason = if matches!(next, Next::Blocked) {
                // Restarting cancels steps that ran here, and nothing after them can run.
                PlanPause::Blocked
            } else if cards.iter().any(|c| c.state == ProposalState::Dispatching) {
                PlanPause::Unknown
            } else {
                PlanPause::Interrupted
            };
            if !matches!(next, Next::Done) && reply.is_some_and(|text| text != reason.message()) {
                self.append_bot(
                    identity,
                    network,
                    BotRecord::PlanPaused {
                        bot_id,
                        turn_id: turn_id.clone(),
                        reason,
                    },
                )?;
            }
            self.clear_active_plan(network, &turn_id)?;
        }
        Ok(())
    }
}

const ACTIVE_PLAN: &str = "active_plan:";

impl Store {
    pub(crate) fn bot_thread(&self, network: &str, req: &BotGetRequest) -> Result<BotThread> {
        req.validate().map_err(anyhow::Error::msg)?;
        let bot = &req.bot_id;
        let (profile, _) = self.bot_profile(network, bot)?;
        let limit = req.limit.unwrap_or(32).min(64);
        let (before, cursor) = match &req.before {
            Some(id) => (
                self.connection.query_row(
                    "SELECT position FROM bot_turns WHERE network_id=? AND bot_id=? AND turn_id=?",
                    params![network,bot,id], |r| r.get::<_,i64>(0),
                ).optional()?.context("unknown history cursor")?,
                id.as_str(),
            ),
            None => (i64::MAX, ""),
        };
        let mut stmt = self.connection.prepare(
            "SELECT turn_id,content,created_at_ms,reply,failed,replied_at_ms,call_ref FROM bot_turns
             WHERE network_id=? AND bot_id=? AND (position,turn_id) < (?,?)
             ORDER BY position DESC,turn_id DESC LIMIT ?",
        )?;
        let mut rows = stmt.query(params![network, bot, before, cursor, limit + 1])?;
        let mut groups = Vec::new();
        let mut next_before = None;
        let mut consumed = 0;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let mut messages = vec![BotMessage {
                call_ref: row.get(6)?,
                message_id: id.clone(),
                role: BotRole::User,
                content: row.get(1)?,
                created_at_ms: row.get(2)?,
                proposals: vec![],
            }];
            let mut reports = Vec::new();
            if let Some(mut text) = row.get::<_, Option<String>>(3)? {
                let proposals;
                (proposals, reports) = self.bot_cards(network, bot, &id)?;
                // A remote step may fail after the interruption was recorded.
                if text == PlanPause::Interrupted.message()
                    && self.interrupted_plan_failed(network, bot, &id, &proposals)?
                {
                    text = PlanPause::Blocked.message().into();
                }
                messages.push(BotMessage {
                    call_ref: None,
                    message_id: format!("reply-{id}"),
                    role: if row.get::<_, bool>(4)? {
                        BotRole::Error
                    } else {
                        BotRole::Assistant
                    },
                    content: text,
                    created_at_ms: row.get(5)?,
                    proposals,
                });
            }
            consumed += serde_json::to_vec(&messages)?.len() + serde_json::to_vec(&reports)?.len();
            if !groups.is_empty() && (groups.len() == limit || consumed > 640 * 1024) {
                next_before = groups
                    .last()
                    .map(|turn: &order::Turn| turn.messages[0].message_id.clone());
                break;
            }
            groups.push(order::Turn { messages, reports });
        }
        groups.reverse();
        let pending = self
            .connection
            .query_row(
                "SELECT turn_id FROM bot_turns WHERE network_id=? AND bot_id=? AND reply IS NULL
             ORDER BY position DESC,turn_id DESC LIMIT 1",
                params![network, bot],
                |r| r.get(0),
            )
            .optional()?;
        Ok(BotThread {
            bot: profile,
            messages: self.order_reports(network, bot, groups)?,
            next_before,
            pending,
        })
    }

    /// Recent completions can belong to proposals much older than the latest page of chat.
    pub(crate) fn bot_results(&self, network: &str, bot: &str) -> Result<Vec<BotMessage>> {
        let mut stmt = self.connection.prepare(
            "SELECT t.ticket_id FROM bot_proposals p JOIN tickets t USING (network_id,ticket_id)
             WHERE p.network_id=? AND p.bot_id=? AND p.decision='dispatch' AND t.state IN ('finished','cancelled')
             ORDER BY t.updated_at_ms DESC, t.ticket_id DESC LIMIT 12",
        )?;
        let ids = stmt.query_map(params![network, bot], |r| r.get::<_, String>(0))?;
        let mut reports = Vec::new();
        for id in ids {
            if let Some(detail) = self.ticket_get(network, &id?)? {
                reports.push(ticket_report(&detail));
            }
        }
        Ok(reports)
    }

    // Read both signed facts at display time. Either can arrive first, and a restart or
    // reconnect never has to issue a second model call to deliver a completion report.
    fn bot_cards(
        &self,
        network: &str,
        bot: &str,
        turn: &str,
    ) -> Result<(Vec<BotProposal>, Vec<BotMessage>)> {
        let mut stmt = self.connection.prepare(
            "SELECT proposal_id,draft,decision,ticket_id,decision_ref FROM bot_proposals
             WHERE network_id=? AND bot_id=? AND turn_id=? ORDER BY ordinal",
        )?;
        let mut rows = stmt.query(params![network, bot, turn])?;
        let mut proposals = Vec::new();
        let mut reports = Vec::new();
        while let Some(row) = rows.next()? {
            let proposal_id: String = row.get(0)?;
            let draft: TicketDraft = serde_json::from_str(&row.get::<_, String>(1)?)?;
            let decision: Option<String> = row.get(2)?;
            let ticket_id: Option<String> = row.get(3)?;
            let ticket = match &ticket_id {
                Some(id) => self.ticket_get(network, id)?,
                None => None,
            };
            let state = match (decision.as_deref(), &ticket) {
                (None, _) => ProposalState::Pending,
                (Some("dismiss"), _) => ProposalState::Dismissed,
                (Some("dispatch"), None) => ProposalState::Dispatching,
                (Some("dispatch"), Some(_)) => ProposalState::Linked,
                _ => bail!("invalid Bot proposal state"),
            };
            if let Some(detail) = ticket.as_ref().filter(|ticket| ticket.state.is_terminal()) {
                reports.push(ticket_report(detail));
            }
            proposals.push(BotProposal {
                decision_ref: row.get(4)?,
                proposal_id,
                draft,
                state,
                ticket_id,
                ticket: ticket.map(TicketSummary::from),
            });
        }
        Ok((proposals, reports))
    }
}

fn ticket_report(detail: &TicketDetail) -> BotMessage {
    let status = match (detail.state, detail.outcome) {
        (TicketState::Cancelled, _) => "已取消",
        (_, Some(TicketOutcome::Completed)) => "已完成",
        (_, Some(TicketOutcome::Rejected)) => "已拒绝",
        _ => "执行失败",
    };
    let result = detail
        .failure_reason
        .as_deref()
        .or(detail.cancel_reason.as_deref())
        .unwrap_or(&detail.result_text);
    let excerpt: String = result.chars().take(1500).collect();
    let more = if excerpt.len() < result.len() {
        "…（完整内容见工单）"
    } else {
        ""
    };
    BotMessage {
        call_ref: None,
        message_id: format!("report-{}", detail.ticket_id),
        role: BotRole::Assistant,
        content: format!("工单「{}」{status}\n{excerpt}{more}", detail.title),
        created_at_ms: detail.finished_at_ms.unwrap_or(detail.updated_at_ms),
        proposals: vec![],
    }
}

mod order;

#[cfg(test)]
mod tests;
