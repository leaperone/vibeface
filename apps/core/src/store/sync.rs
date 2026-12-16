//! Reads and local records for Node-to-Node sync: log ranges, heads, the signed address book,
//! scheduler deliveries and resumable attachment downloads.
use super::{
    Store,
    admission::{AdmissionRejected, authorize_peer_node_from},
    log, message_from,
    scheduler::{admit_from, admit_work_result_from},
};
use crate::{
    model::*,
    net::{AddressRecord, SignedAddress},
    scheduling::{AdmissionReceipt, Trigger, TriggerKind},
};
use anyhow::{Context as _, Result, ensure};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sha2::{Digest as _, Sha256};
use std::{collections::BTreeMap, ops::ControlFlow, path::PathBuf};

pub const MAX_PULL_EVENTS: usize = 1024;
pub const MAX_PULL_BYTES: usize = 8 * 1024 * 1024;

impl Store {
    /// `{author: (max_seq, head_hash)}`.
    pub fn heads(&self, network: &str) -> Result<BTreeMap<String, (u64, String)>> {
        let mut statement = self
            .connection
            .prepare("SELECT author,max_seq,head_hash FROM log_heads WHERE network_id=?")?;
        let rows = statement.query_map([network], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn hash_at(&self, network: &str, author: &str, seq: u64) -> Result<Option<String>> {
        Ok(self
            .connection
            .query_row(
                "SELECT hash FROM events WHERE network_id=? AND author=? AND seq=? AND main=1",
                params![network, author, seq],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn has_conflicts_by(&self, network: &str, author: &str) -> Result<bool> {
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM events WHERE network_id=? AND author=? AND main=0 LIMIT 1",
                params![network, author],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The first fork events, each beside the main-chain event at the same place. A removed
    /// device's fork is settled by its revocation cutoff, so it is left out.
    pub fn conflicts(&self, network: &str) -> Result<Vec<serde_json::Value>> {
        let view = super::membership_from(&self.connection, network)?;
        let mut statement = self.connection.prepare(
            "SELECT c.author,c.seq,c.envelope,e.envelope FROM events c LEFT JOIN events e
             ON e.network_id=c.network_id AND e.author=c.author AND e.seq=c.seq AND e.main=1
             WHERE c.network_id=? AND c.main=0 ORDER BY c.author,c.seq,c.hash",
        )?;
        let rows = statement.query_map([network], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        let version = |envelope: &str| -> Result<serde_json::Value> {
            let envelope: SignedEvent = serde_json::from_str(envelope)?;
            let event: Event = serde_json::from_str(&envelope.canonical_body)?;
            Ok(
                serde_json::json!({"hash":envelope.hash,"scope_id":event.scope_id,
                "created_at_ms":event.created_at_ms,"body":event.body}),
            )
        };
        let mut conflicts = Vec::new();
        for row in rows {
            let (author, seq, other, kept) = row?;
            if view.revocation(&author).is_some() {
                continue;
            }
            if conflicts.len() == 20 {
                break;
            }
            conflicts.push(serde_json::json!({"author":author,"seq":seq,
                "kept":kept.as_deref().map(version).transpose()?,"other":version(&other)?}));
        }
        Ok(conflicts)
    }

    /// One author's main-chain events from `from_seq` on, within the batch limits.
    pub fn events_from(
        &self,
        network: &str,
        author: &str,
        from_seq: u64,
        limit: usize,
    ) -> Result<Vec<SignedEvent>> {
        let mut statement = self.connection.prepare(
            "SELECT envelope FROM events WHERE network_id=? AND author=? AND seq>=? AND main=1 ORDER BY seq LIMIT ?",
        )?;
        let rows = statement.query_map(
            params![network, author, from_seq, limit.min(MAX_PULL_EVENTS) as i64],
            |r| r.get::<_, String>(0),
        )?;
        let mut events = Vec::new();
        let mut bytes = 0;
        for row in rows {
            let row = row?;
            bytes += row.len();
            if bytes > MAX_PULL_BYTES && !events.is_empty() {
                break;
            }
            events.push(serde_json::from_str(&row)?);
        }
        Ok(events)
    }

    /// Merge all branches from each author's first fork, regardless of which is main here.
    fn visit_fork_hashes(
        &self,
        network: &str,
        after: Option<&(String, u64, String)>,
        mut visit: impl FnMut(&str) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        // Unary + on bound parameters keeps SQLite STAT4 from recompiling cached range scans.
        let mut first = self.connection.prepare_cached(
            "SELECT author,seq FROM events WHERE network_id = +?1 AND main=0 AND author >= +?2 \
             ORDER BY author,seq LIMIT 1",
        )?;
        let read_author =
            |row: &rusqlite::Row<'_>| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?));
        let mut next = first
            .query_row(
                params![network, after.map_or("", |k| k.0.as_str())],
                read_author,
            )
            .optional()?;
        if next.is_none() {
            return Ok(());
        }
        let mut following = self.connection.prepare_cached(
            "SELECT author,seq FROM events WHERE network_id = +?1 AND main=0 AND author > +?2 \
             ORDER BY author,seq LIMIT 1",
        )?;
        let mut keys = self.connection.prepare_cached(
            "SELECT seq,hash FROM events WHERE network_id = +?1 AND author = +?2 AND main=1 \
               AND (seq,hash) > (+?3,+?4) \
             UNION ALL \
             SELECT seq,hash FROM events WHERE network_id = +?1 AND author = +?2 AND main=0 \
               AND (seq,hash) > (+?3,+?4) \
             ORDER BY seq,hash",
        )?;
        while let Some((author, fork)) = next {
            let cursor = after.filter(|k| k.0 == author);
            let start = cursor.map_or(fork, |k| fork.max(k.1));
            // A peer's unsigned cursor can exceed SQLite's largest integer.
            if let Ok(start) = i64::try_from(start) {
                // Valid event hashes are non-empty lowercase SHA-256 hex, so "" starts at `start`.
                let after_hash = cursor.filter(|k| k.1 >= fork).map_or("", |k| k.2.as_str());
                let mut rows = keys.query(params![network, author, start, after_hash])?;
                while let Some(row) = rows.next()? {
                    let hash = row.get_ref(1)?.as_str()?;
                    if visit(hash)?.is_break() {
                        return Ok(());
                    }
                }
            }
            next = following
                .query_row(params![network, author], read_author)
                .optional()?;
        }
        Ok(())
    }

    /// Empty without forks; otherwise differs whenever two Nodes hold different fork evidence.
    pub fn fork_digest(&self, network: &str) -> Result<String> {
        let mut hasher = Sha256::new();
        let mut any = false;
        self.visit_fork_hashes(network, None, |hash| {
            if any {
                hasher.update(b",");
            }
            hasher.update(hash.as_bytes());
            any = true;
            Ok(ControlFlow::Continue(()))
        })?;
        if !any {
            return Ok(String::new());
        }
        Ok(hex::encode(hasher.finalize()))
    }

    /// The fork evidence after `after` in `(author, seq, hash)` order, within the batch limits.
    pub fn fork_events(
        &self,
        network: &str,
        after: Option<&(String, u64, String)>,
    ) -> Result<Vec<SignedEvent>> {
        let mut events = Vec::new();
        let mut bytes = 0usize;
        let mut stmt = self
            .connection
            .prepare_cached("SELECT envelope FROM events WHERE network_id=? AND hash=?")?;
        self.visit_fork_hashes(network, after, |hash| {
            let mut rows = stmt.query(params![network, hash])?;
            let row = rows.next()?.context("missing fork event envelope")?;
            let envelope = row.get_ref(0)?.as_str()?;
            bytes = bytes.saturating_add(envelope.len());
            if bytes > MAX_PULL_BYTES && !events.is_empty() {
                return Ok(ControlFlow::Break(()));
            }
            events.push(serde_json::from_str(envelope)?);
            if events.len() == MAX_PULL_EVENTS || bytes > MAX_PULL_BYTES {
                return Ok(ControlFlow::Break(()));
            }
            Ok(ControlFlow::Continue(()))
        })?;
        Ok(events)
    }

    pub fn address_book(&self) -> Result<Vec<SignedAddress>> {
        let mut statement = self
            .connection
            .prepare("SELECT record FROM addresses ORDER BY device_id")?;
        let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    /// Keeps the higher `seq` per device. Returns whether the stored record changed.
    pub fn save_address(
        &mut self,
        network: &str,
        record: &AddressRecord,
        signed: &SignedAddress,
    ) -> Result<bool> {
        let existing: Option<String> = self
            .connection
            .query_row(
                "SELECT record FROM addresses WHERE device_id=?",
                [&record.device_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(existing) = existing
            && serde_json::from_str::<SignedAddress>(&existing)?
                .open(network)?
                .seq
                >= record.seq
        {
            return Ok(false);
        }
        self.connection.execute(
            "INSERT INTO addresses(device_id,record) VALUES(?,?) ON CONFLICT(device_id) DO UPDATE SET record=excluded.record",
            params![record.device_id, serde_json::to_string(signed)?],
        )?;
        Ok(true)
    }

    pub fn forget_address(&mut self, device_id: &str) -> Result<()> {
        self.connection
            .execute("DELETE FROM addresses WHERE device_id=?", [device_id])?;
        Ok(())
    }

    /// Whether `token` belongs to an invite registered here that can still be used.
    pub fn relay_token_open(&self, token: &str) -> Result<bool> {
        let mut statement = self.connection.prepare(
            "SELECT invite_hash FROM invites WHERE expires_at_ms>? AND (status IS NULL OR status IN ('pending','confirming'))",
        )?;
        let hashes = statement.query_map([crate::clock::now_ms()], |r| r.get::<_, String>(0))?;
        for hash in hashes {
            if crate::net::relay_token(&hash?) == token {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The target Node admits a message, assignment or result another Node holds. Idempotent by
    /// trigger, so a second delivery gets the original receipt. `None` means the triggering
    /// event has not been synced here yet.
    pub fn admit_delivery(
        &mut self,
        local: &str,
        network: &str,
        conversation: &str,
        trigger: &str,
    ) -> Result<Option<AdmissionReceipt>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let conversation_owner = super::conversation_from(&tx, network, conversation)?
            .context("conversation not found")?
            .owner;
        let assignment = if let Ok(Trigger::Assignment(assignment_id)) = Trigger::decode(trigger) {
            let Some(assignment) =
                super::workspace::workspace_assignment_from(&tx, network, assignment_id)?
            else {
                return Ok(None);
            };
            ensure!(
                super::bot_settings::find_bot(&tx, network, &assignment.bot_id)?.conversation_id
                    == conversation,
                AdmissionRejected::new("assignment belongs to another Bot conversation")
            );
            Some(assignment)
        } else {
            None
        };
        let typed_input = if let Ok(Trigger::Message(message_id)) = Trigger::decode(trigger) {
            if message_from(&tx, network, conversation, message_id)?.is_none() {
                return Ok(None);
            }
            super::workspace::input_route_from(&tx, network, conversation, message_id)?
        } else {
            None
        };
        let held_input = if let Ok(Trigger::Message(message_id)) = Trigger::decode(trigger) {
            super::admission::held_answer_subject_from(&tx, network, conversation, message_id)?
        } else {
            None
        };
        let owner = if let Some(subject) = &held_input {
            Some(subject.node.clone())
        } else if let Some(assignment) = &assignment {
            Some(assignment.execution_node.clone())
        } else if let Some(route) = &typed_input {
            let resolved =
                super::workspace::resolve_input_target_from(&tx, network, &route.target)?;
            ensure!(
                resolved.conversation_id == conversation,
                AdmissionRejected::new("input belongs to another Bot conversation")
            );
            Some(resolved.owner_node)
        } else {
            conversation_owner
        };
        authorize_peer_node_from(&tx, network, local)?;
        ensure!(
            owner.as_deref() == Some(local),
            AdmissionRejected::new("this Node does not schedule the conversation")
        );
        let receipt = match Trigger::decode(trigger) {
            Ok(Trigger::Assignment(_)) => {
                let assignment = assignment.as_ref().expect("assignment trigger parsed");
                ensure!(
                    super::workspace::assignment_admission_allowed_from(&tx, network, assignment)?,
                    AdmissionRejected::new("assignment authorization or revision is stale")
                );
                super::scheduler::admit_assignment_from(&tx, network, local, assignment)?
            }
            Ok(Trigger::Message(message_id)) => {
                let Some(message) = message_from(&tx, network, conversation, message_id)? else {
                    return Ok(None);
                };
                ensure!(
                    message.role == Role::User,
                    AdmissionRejected::new("only user messages are delivered")
                );
                if held_input.is_some() {
                    let Some(receipt) = super::triage::held_answer_receipt_from(
                        &tx,
                        network,
                        conversation,
                        message_id,
                    )?
                    else {
                        return Ok(None);
                    };
                    receipt
                } else if typed_input.is_some() {
                    super::scheduler::admit_workspace_input_from(&tx, network, local, message_id)?
                } else {
                    let question = message
                        .answers
                        .as_deref()
                        .context("delivery is not a typed input or question answer")?;
                    let question = super::questions::question_from(&tx, network, question)?
                        .context("answer question has not arrived")?;
                    ensure!(
                        question["conversation_id"] == conversation,
                        AdmissionRejected::new("answer belongs to another conversation")
                    );
                    admit_from(
                        &tx,
                        network,
                        conversation,
                        trigger,
                        TriggerKind::Answer,
                        message_id,
                    )?
                }
            }
            Ok(Trigger::Work(work_id)) => {
                let outcome = super::reduce::work_from(&tx, network, work_id)?
                    .filter(|work| work.conversation_id == conversation)
                    .and_then(|work| work.outcome);
                let Some(outcome) = outcome.filter(|o| *o != WorkOutcome::Unverified) else {
                    return Ok(None);
                };
                // A result the user asked not to report is delivered all the same.
                admit_work_result_from(&tx, network, local, conversation, work_id, outcome)?
                    .unwrap_or(AdmissionReceipt {
                        network_id: network.into(),
                        conversation_id: conversation.into(),
                        trigger: trigger.into(),
                        state: "not_reported".into(),
                    })
            }
            Ok(Trigger::BotMessage(message_id)) => {
                let Some(message) = message_from(&tx, network, conversation, message_id)? else {
                    return Ok(None);
                };
                ensure!(
                    message.role == Role::Bot,
                    AdmissionRejected::new("only bot messages are delivered as bot message turns")
                );
                admit_from(
                    &tx,
                    network,
                    conversation,
                    trigger,
                    TriggerKind::BotMessage,
                    message_id,
                )?
            }
            Ok(Trigger::WorkQuestion(question_id)) => {
                if super::work_question::asked_work_from(&tx, network, conversation, question_id)?
                    .is_none()
                {
                    return Ok(None);
                }
                super::scheduler::admit_work_question_from(
                    &tx,
                    network,
                    local,
                    conversation,
                    question_id,
                )?
            }
            _ => anyhow::bail!(AdmissionRejected::new(
                "only user and bot messages, assignments, work results and work questions are delivered"
            )),
        };
        tx.commit()?;
        Ok(Some(receipt))
    }

    /// Size of an attachment some stored event references; a source serves nothing else.
    pub fn referenced_blob(&self, network: &str, hash: &str) -> Result<Option<u64>> {
        Ok(self
            .connection
            .query_row(
                "SELECT size FROM event_blobs WHERE network_id=? AND blob=? LIMIT 1",
                params![network, hash],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Attachments referenced by stored events whose file is not here yet.
    pub fn missing_blobs(&self, network: &str) -> Result<Vec<BlobRef>> {
        let mut statement = self
            .connection
            .prepare("SELECT DISTINCT blob,size FROM event_blobs WHERE network_id=?")?;
        let rows = statement.query_map([network], |r| {
            Ok(BlobRef {
                hash: r.get(0)?,
                size: r.get(1)?,
            })
        })?;
        let mut missing = Vec::new();
        for blob in rows {
            let blob = blob?;
            if !log::blob_file_matches(&self.blob_file(&blob.hash)?, &blob) {
                missing.push(blob);
            }
        }
        Ok(missing)
    }

    pub fn blob_file(&self, hash: &str) -> Result<PathBuf> {
        self.blob_path(hash)
    }

    pub fn partial_blob_file(&self, hash: &str) -> Result<PathBuf> {
        self.blob_path(hash)?;
        Ok(self.blob_dir.join("partial").join(format!("{hash}.part")))
    }

    /// Bytes of a download that were synced to disk; anything after this is discarded.
    pub fn committed_offset(&self, hash: &str) -> Result<u64> {
        Ok(self
            .connection
            .query_row(
                "SELECT committed FROM blob_offsets WHERE hash=?",
                [hash],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    pub fn commit_offset(&mut self, hash: &str, offset: Option<u64>) -> Result<()> {
        match offset {
            Some(offset) => self.connection.execute(
                "INSERT INTO blob_offsets(hash,committed) VALUES(?,?) ON CONFLICT(hash) DO UPDATE SET committed=excluded.committed",
                params![hash, offset],
            )?,
            None => self
                .connection
                .execute("DELETE FROM blob_offsets WHERE hash=?", [hash])?,
        };
        Ok(())
    }
}
