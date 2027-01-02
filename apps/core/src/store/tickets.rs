//! Strict per-author linear signed ticket log, monotonic ticket projection, local runs, and
//! local-only redacted JSONL execution logs (never synced).
use super::{Store, membership_view_from};
use crate::{
    clock::now_ms,
    crypto::{LocalIdentity, verify_entry},
    model::*,
};
use anyhow::{Context as _, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
};
use vibeface_bridge::platform::privatefs;

pub const MAX_PULL_ENTRIES: usize = 512;
pub const MAX_PULL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Default)]
pub(crate) struct TicketIngestOutcome {
    pub stored: Vec<VerifiedEntry>,
    pub duplicates: usize,
    pub rejected: usize,
}

pub fn ticket_log_path(data_dir: &Path, ticket_id: &str) -> Result<PathBuf> {
    validate_ticket_id(ticket_id).map_err(anyhow::Error::msg)?;
    Ok(data_dir
        .join("ticket-logs")
        .join(format!("{ticket_id}.jsonl")))
}

/// Appends one redacted JSONL line to the local-only ticket output log (`0600`, capped at 10 MiB).
pub fn append_ticket_log_line(
    data_dir: &Path,
    ticket_id: &str,
    stream: &str,
    text: &str,
    secrets: &[String],
) -> Result<u64> {
    let dir = data_dir.join("ticket-logs");
    if !dir.exists() {
        privatefs::create_dir(&dir)?;
    }
    let path = ticket_log_path(data_dir, ticket_id)?;
    let existing_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if existing_len >= MAX_TICKET_LOG_FILE_BYTES {
        return Ok(existing_len);
    }
    let mut sanitized = crate::logging::redact(text, secrets);
    let mut json_val = serde_json::json!({
        "ts_ms": now_ms(),
        "stream": stream,
        "text": sanitized,
    });
    crate::logging::blank_credentials_in(&mut json_val);
    if let Some(s) = json_val["text"].as_str() {
        sanitized = s.to_owned();
    }
    let mut line = serde_json::to_vec(&TicketLogLine {
        ts_ms: json_val["ts_ms"].as_i64().unwrap_or_else(now_ms),
        stream: stream.to_owned(),
        text: sanitized,
    })?;
    line.push(b'\n');
    let allowed = (MAX_TICKET_LOG_FILE_BYTES - existing_len) as usize;
    if line.len() > allowed {
        return Ok(existing_len);
    }
    let mut file = privatefs::append_or_create(&path)?;
    let _ = privatefs::restrict_file(&path);
    file.write_all(&line)?;
    Ok(existing_len + line.len() as u64)
}

/// Reads redacted local JSONL log lines with bounded byte window (`offset` / `limit` / `tail`).
pub fn read_ticket_log_lines(
    data_dir: &Path,
    ticket_id: &str,
    target_node: &str,
    offset: Option<u64>,
    limit: Option<usize>,
    tail: bool,
) -> Result<TicketLogsResponse> {
    let path = ticket_log_path(data_dir, ticket_id)?;
    let cap = limit
        .unwrap_or(MAX_TICKET_LOG_READ_BYTES)
        .clamp(1, MAX_TICKET_LOG_READ_BYTES);
    let mut file = match privatefs::open_no_follow(&path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TicketLogsResponse {
                ticket_id: ticket_id.to_owned(),
                target_node: target_node.to_owned(),
                lines: Vec::new(),
                next_offset: 0,
                total_bytes: 0,
                truncated: false,
            });
        }
        Err(err) => return Err(err.into()),
    };
    let meta = file.metadata()?;
    ensure!(
        privatefs::is_plain_file(&meta),
        "ticket log must be a regular file"
    );
    let total_bytes = meta.len();
    let start = if tail {
        total_bytes.saturating_sub(cap as u64)
    } else {
        offset.unwrap_or(0).min(total_bytes)
    };
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    (&mut file).take(cap as u64).read_to_end(&mut buf)?;
    let eof_reached = start + buf.len() as u64 >= total_bytes;
    if !tail
        && !eof_reached
        && let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n')
    {
        buf.truncate(last_nl + 1);
    }
    let raw = String::from_utf8_lossy(&buf);
    let mut lines = Vec::new();
    let mut skip_first_partial = tail && start > 0;
    for line in raw.lines() {
        if skip_first_partial {
            skip_first_partial = false;
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<TicketLogLine>(line) {
            lines.push(parsed);
        }
    }
    let next_offset = start + buf.len() as u64;
    Ok(TicketLogsResponse {
        ticket_id: ticket_id.to_owned(),
        target_node: target_node.to_owned(),
        lines,
        next_offset,
        total_bytes,
        truncated: next_offset < total_bytes || (tail && start > 0),
    })
}

fn ensure_entry_author(
    connection: &Connection,
    network: &str,
    author: &str,
    body: &EntryBody,
) -> Result<()> {
    match body {
        EntryBody::Bot(record) => super::bots::authorize(connection, network, author, record)?,
        EntryBody::TicketCreated { target_node, .. } => {
            ensure!(
                author == target_node,
                "ticket_created author must match target_node"
            );
        }
        EntryBody::TicketFinished { ticket_id, .. } => {
            let target: Option<String> = connection
                .query_row(
                    "SELECT target_node FROM tickets WHERE network_id=? AND ticket_id=?",
                    params![network, ticket_id],
                    |r| r.get(0),
                )
                .optional()?;
            let target = target.context("ticket_finished references unknown ticket")?;
            ensure!(
                author == target,
                "ticket_finished author must match target_node"
            );
        }
        EntryBody::TicketCancelled {
            ticket_id,
            cancelled_by,
            ..
        } => {
            let target: Option<String> = connection
                .query_row(
                    "SELECT target_node FROM tickets WHERE network_id=? AND ticket_id=?",
                    params![network, ticket_id],
                    |r| r.get(0),
                )
                .optional()?;
            let target = target.context("ticket_cancelled references unknown ticket")?;
            ensure!(
                author == target,
                "ticket_cancelled author must match target_node"
            );
            let view = membership_view_from(connection, network)?;
            ensure!(
                cancelled_by == author
                    || view.node(cancelled_by).is_ok()
                    || view.client(cancelled_by).is_ok(),
                "ticket_cancelled cancelled_by is not a network member"
            );
        }
    }
    Ok(())
}

fn project_entry(connection: &Connection, network: &str, entry: &JournalEntry) -> Result<()> {
    match &entry.body {
        EntryBody::Bot(record) => super::bots::project(connection, entry, record)?,
        EntryBody::TicketCreated {
            ticket_id,
            call_ref,
            title,
            prompt,
            target_node,
            dispatcher,
            agent,
            model,
            effort,
            cwd,
            isolation,
        } => {
            // Only insert if ticket does not yet exist (monotonic creation).
            connection.execute(
                "INSERT OR IGNORE INTO tickets(
                    network_id, ticket_id, call_ref, title, prompt, target_node, dispatcher,
                    agent, model, effort, cwd, isolation, state, result_text,
                    created_at_ms, updated_at_ms
                 ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?, '', ?, ?)",
                params![
                    network,
                    ticket_id,
                    call_ref,
                    title,
                    prompt,
                    target_node,
                    dispatcher,
                    agent,
                    model,
                    effort,
                    cwd,
                    isolation,
                    TicketState::Open.as_str(),
                    entry.created_at_ms,
                    entry.created_at_ms,
                ],
            )?;
        }
        EntryBody::TicketFinished {
            ticket_id,
            outcome,
            result_text,
            failure_reason,
            failure_kind,
            finished_at_ms,
        } => {
            apply_terminal(
                connection,
                network,
                ticket_id,
                TicketState::Finished,
                Some(*outcome),
                Some(result_text.as_str()),
                failure_reason.as_deref(),
                failure_kind.map(|k| format!("{k:?}")),
                None,
                None,
                *finished_at_ms,
                &entry.author,
                entry.seq,
            )?;
        }
        EntryBody::TicketCancelled {
            ticket_id,
            cancelled_by,
            reason,
            cancelled_at_ms,
        } => {
            apply_terminal(
                connection,
                network,
                ticket_id,
                TicketState::Cancelled,
                None,
                None,
                None,
                None,
                Some(cancelled_by.as_str()),
                reason.as_deref(),
                *cancelled_at_ms,
                &entry.author,
                entry.seq,
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_terminal(
    connection: &Connection,
    network: &str,
    ticket_id: &str,
    next_state: TicketState,
    outcome: Option<TicketOutcome>,
    result_text: Option<&str>,
    failure_reason: Option<&str>,
    failure_kind: Option<String>,
    cancelled_by: Option<&str>,
    cancel_reason: Option<&str>,
    finished_at_ms: i64,
    author: &str,
    seq: u64,
) -> Result<()> {
    type ExistingTerminal = (String, Option<i64>, Option<String>, Option<u64>);
    let existing: Option<ExistingTerminal> = connection
        .query_row(
            "SELECT state, finished_at_ms, terminal_author, terminal_seq
             FROM tickets WHERE network_id=? AND ticket_id=?",
            params![network, ticket_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((cur_state, cur_ts, cur_author, cur_seq)) = existing else {
        // Ignore orphan terminal if creation has not arrived yet; linear pull will sync creator first.
        return Ok(());
    };
    let should_replace = if cur_state == TicketState::Open.as_str() {
        true
    } else if cur_state == TicketState::Finished.as_str() && next_state == TicketState::Cancelled {
        // Finished strictly dominates Cancelled; a late/backdated cancel never flips a finished ticket.
        false
    } else if cur_state == TicketState::Cancelled.as_str() && next_state == TicketState::Finished {
        true
    } else {
        // Deterministic tie-break across same-state terminal entries: earlier (ts, author, seq) wins.
        let cur_key = (
            cur_ts.unwrap_or(i64::MAX),
            cur_author.as_deref().unwrap_or(""),
            cur_seq.unwrap_or(u64::MAX),
        );
        let next_key = (finished_at_ms, author, seq);
        next_key < cur_key
    };
    if !should_replace {
        return Ok(());
    }
    connection.execute(
        "UPDATE tickets SET
            state=?, outcome=?, result_text=COALESCE(?, ''), failure_reason=?, failure_kind=?,
            cancelled_by=?, cancel_reason=?, updated_at_ms=?, finished_at_ms=?,
            terminal_author=?, terminal_seq=?
         WHERE network_id=? AND ticket_id=?",
        params![
            next_state.as_str(),
            outcome.map(TicketOutcome::as_str),
            result_text,
            failure_reason,
            failure_kind,
            cancelled_by,
            cancel_reason,
            finished_at_ms,
            finished_at_ms,
            author,
            seq,
            network,
            ticket_id,
        ],
    )?;
    Ok(())
}

/// A receipt and its private request fingerprint are committed in one transaction.
/// A missing fingerprint must not turn an unrelated or replicated receipt into an acknowledgement.
fn submitted_ticket_in(
    connection: &Connection,
    data_dir: &Path,
    network: &str,
    ticket_id: &str,
    fingerprint: &str,
) -> Result<Option<TicketDetail>> {
    let Some(detail) = ticket_get_in(connection, data_dir, network, ticket_id)? else {
        return Ok(None);
    };
    let key = format!("ticket_request:{network}:{ticket_id}");
    let existing: Option<String> = connection
        .query_row(
            "SELECT value FROM identity_meta WHERE key=?",
            [&key],
            |row| row.get(0),
        )
        .optional()?;
    ensure!(
        existing
            .as_deref()
            .is_some_and(|stored| crate::net::same_token(stored, fingerprint)),
        "ticket reference already belongs to another request"
    );
    Ok(Some(detail))
}

impl Store {
    /// `{author: (max_seq, head_hash)}` for the strictly linear per-author ticket log.
    pub fn ticket_heads(&self, network: &str) -> Result<BTreeMap<String, (u64, String)>> {
        let mut stmt = self
            .connection
            .prepare("SELECT author, max_seq, head_hash FROM ticket_heads WHERE network_id=?")?;
        let rows = stmt.query_map([network], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Reads one author's ticket entries starting from `from_seq` within strict batch limits.
    pub fn ticket_entries_from(
        &self,
        network: &str,
        author: &str,
        from_seq: u64,
        limit: usize,
    ) -> Result<Vec<SignedEntry>> {
        let mut stmt = self.connection.prepare(
            "SELECT envelope FROM ticket_log
             WHERE network_id=? AND author=? AND seq>=?
             ORDER BY seq ASC LIMIT ?",
        )?;
        let rows = stmt.query_map(
            params![
                network,
                author,
                from_seq,
                limit.min(MAX_PULL_ENTRIES) as i64
            ],
            |r| r.get::<_, String>(0),
        )?;
        let mut out = Vec::new();
        let mut bytes = 0usize;
        for row in rows {
            let envelope = row?;
            bytes = bytes.saturating_add(envelope.len());
            if bytes > MAX_PULL_BYTES && !out.is_empty() {
                break;
            }
            out.push(serde_json::from_str(&envelope)?);
        }
        Ok(out)
    }

    pub fn has_ticket_entry_hash(&self, network: &str, hash: &str) -> Result<bool> {
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM ticket_log WHERE network_id=? AND hash=?",
                params![network, hash],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub(crate) fn submitted_ticket(
        &self,
        network: &str,
        ticket_id: &str,
        fingerprint: &str,
    ) -> Result<Option<TicketDetail>> {
        submitted_ticket_in(
            &self.connection,
            &self.data_dir,
            network,
            ticket_id,
            fingerprint,
        )
    }

    /// Atomically appends `TicketCreated` if `(network, ticket_id)` is not yet present.
    /// Returns `(detail, Some(verified))` only for the first caller so duplicate retries never
    /// spawn a second execution subprocess.
    pub fn append_ticket_created_if_absent(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        body: EntryBody,
        fingerprint: &str,
    ) -> Result<(TicketDetail, Option<VerifiedEntry>)> {
        let ticket_id = body.subject_id().to_owned();
        let author = identity.device_id()?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        membership_view_from(&tx, network)?.node(&author)?;
        if let Some(existing) =
            submitted_ticket_in(&tx, &self.data_dir, network, &ticket_id, fingerprint)?
        {
            return Ok((existing, None));
        }
        ensure_entry_author(&tx, network, &author, &body)?;
        let head: Option<(u64, String)> = tx
            .query_row(
                "SELECT max_seq, head_hash FROM ticket_heads WHERE network_id=? AND author=?",
                params![network, author],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (seq, prev) = match head {
            Some((max_seq, head_hash)) => (
                max_seq.checked_add(1).context("ticket seq overflow")?,
                Some(head_hash),
            ),
            None => (1, None),
        };
        let entry = JournalEntry {
            version: TICKET_ENTRY_VERSION,
            network_id: network.to_owned(),
            author: author.clone(),
            seq,
            prev,
            created_at_ms: now_ms(),
            body,
        };
        let signed = identity.sign_entry(entry)?;
        let verified_entry = verify_entry(network, &signed)?;
        let envelope = serde_json::to_string(&signed)?;
        tx.execute(
            "INSERT INTO ticket_log(network_id,author,seq,prev,hash,created_at_ms,kind,ticket_id,envelope)
             VALUES(?,?,?,?,?,?,?,?,?)",
            params![
                network,
                verified_entry.author,
                verified_entry.seq,
                verified_entry.prev,
                signed.hash,
                verified_entry.created_at_ms,
                verified_entry.body.kind(),
                verified_entry.body.subject_id(),
                envelope,
            ],
        )?;
        tx.execute(
            "INSERT INTO ticket_heads(network_id,author,max_seq,head_hash)
             VALUES(?,?,?,?)
             ON CONFLICT(network_id,author) DO UPDATE SET max_seq=excluded.max_seq, head_hash=excluded.head_hash",
            params![network, verified_entry.author, verified_entry.seq, signed.hash],
        )?;
        project_entry(&tx, network, &verified_entry)?;
        let detail = ticket_get_in(&tx, &self.data_dir, network, &ticket_id)?
            .context("created ticket missing after insert")?;
        tx.execute(
            "INSERT INTO identity_meta(key,value) VALUES(?,?)",
            params![format!("ticket_request:{network}:{ticket_id}"), fingerprint],
        )?;
        tx.commit()?;
        Ok((
            detail,
            Some(VerifiedEntry {
                hash: signed.hash,
                entry: verified_entry,
            }),
        ))
    }

    /// Appends one signed entry to this Node's strictly linear ticket log and projects it.
    pub fn append_entry(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        body: EntryBody,
    ) -> Result<VerifiedEntry> {
        let author = identity.device_id()?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        membership_view_from(&tx, network)?.node(&author)?;
        ensure_entry_author(&tx, network, &author, &body)?;
        let head: Option<(u64, String)> = tx
            .query_row(
                "SELECT max_seq, head_hash FROM ticket_heads WHERE network_id=? AND author=?",
                params![network, author],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (seq, prev) = match head {
            Some((max_seq, head_hash)) => (
                max_seq.checked_add(1).context("ticket seq overflow")?,
                Some(head_hash),
            ),
            None => (1, None),
        };
        let entry = JournalEntry {
            version: TICKET_ENTRY_VERSION,
            network_id: network.to_owned(),
            author: author.clone(),
            seq,
            prev,
            created_at_ms: now_ms(),
            body,
        };
        let signed = identity.sign_entry(entry)?;
        let verified_entry = verify_entry(network, &signed)?;
        let envelope = serde_json::to_string(&signed)?;
        tx.execute(
            "INSERT INTO ticket_log(network_id,author,seq,prev,hash,created_at_ms,kind,ticket_id,envelope)
             VALUES(?,?,?,?,?,?,?,?,?)",
            params![
                network,
                verified_entry.author,
                verified_entry.seq,
                verified_entry.prev,
                signed.hash,
                verified_entry.created_at_ms,
                verified_entry.body.kind(),
                verified_entry.body.subject_id(),
                envelope,
            ],
        )?;
        tx.execute(
            "INSERT INTO ticket_heads(network_id,author,max_seq,head_hash)
             VALUES(?,?,?,?)
             ON CONFLICT(network_id,author) DO UPDATE SET max_seq=excluded.max_seq, head_hash=excluded.head_hash",
            params![network, verified_entry.author, verified_entry.seq, signed.hash],
        )?;
        project_entry(&tx, network, &verified_entry)?;
        tx.commit()?;
        Ok(VerifiedEntry {
            hash: signed.hash,
            entry: verified_entry,
        })
    }

    /// Strictly linear ingest: verifies membership, signature, hash, `seq == head + 1` and
    /// `prev == head_hash`. Idempotent on identical `(author, seq, hash)`. Rejects equivocation
    /// and out-of-order entries without any `pending_events` table.
    pub(crate) fn ingest_ticket_entries(
        &mut self,
        network: &str,
        entries: &[SignedEntry],
    ) -> Result<TicketIngestOutcome> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let view = membership_view_from(&tx, network)?;
        let mut outcome = TicketIngestOutcome::default();
        for signed in entries {
            let Ok(entry) = verify_entry(network, signed) else {
                outcome.rejected += 1;
                continue;
            };
            if view.node(&entry.author).is_err() {
                outcome.rejected += 1;
                continue;
            }
            let existing: Option<String> = tx
                .query_row(
                    "SELECT hash FROM ticket_log WHERE network_id=? AND author=? AND seq=?",
                    params![network, entry.author, entry.seq],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(existing_hash) = existing {
                if existing_hash == signed.hash {
                    outcome.duplicates += 1;
                } else {
                    // Equivocation rejected; linear log keeps the first canonical chain.
                    outcome.rejected += 1;
                }
                continue;
            }
            if ensure_entry_author(&tx, network, &entry.author, &entry.body).is_err() {
                outcome.rejected += 1;
                continue;
            }
            let head: Option<(u64, String)> = tx
                .query_row(
                    "SELECT max_seq, head_hash FROM ticket_heads WHERE network_id=? AND author=?",
                    params![network, entry.author],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let expected = match head {
                Some((max_seq, head_hash)) => (max_seq + 1, Some(head_hash)),
                None => (1, None),
            };
            if (entry.seq, entry.prev.as_deref()) != (expected.0, expected.1.as_deref()) {
                // Out-of-order entry rejected cleanly; caller pulls sequentially from head + 1.
                outcome.rejected += 1;
                continue;
            }
            let envelope = serde_json::to_string(signed)?;
            tx.execute(
                "INSERT INTO ticket_log(network_id,author,seq,prev,hash,created_at_ms,kind,ticket_id,envelope)
                 VALUES(?,?,?,?,?,?,?,?,?)",
                params![
                    network,
                    entry.author,
                    entry.seq,
                    entry.prev,
                    signed.hash,
                    entry.created_at_ms,
                    entry.body.kind(),
                    entry.body.subject_id(),
                    envelope,
                ],
            )?;
            tx.execute(
                "INSERT INTO ticket_heads(network_id,author,max_seq,head_hash)
                 VALUES(?,?,?,?)
                 ON CONFLICT(network_id,author) DO UPDATE SET max_seq=excluded.max_seq, head_hash=excluded.head_hash",
                params![network, entry.author, entry.seq, signed.hash],
            )?;
            project_entry(&tx, network, &entry)?;
            outcome.stored.push(VerifiedEntry {
                hash: signed.hash.clone(),
                entry,
            });
        }
        tx.commit()?;
        Ok(outcome)
    }

    pub fn ticket_list(
        &self,
        network: &str,
        state: Option<TicketState>,
        target_node: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TicketSummary>> {
        let cap = limit.clamp(1, 500) as i64;
        let mut sql = String::from(
            "SELECT ticket_id, call_ref, title, target_node, dispatcher, agent, model, cwd,
                    state, outcome, failure_reason, cancel_reason, created_at_ms, updated_at_ms, finished_at_ms
             FROM tickets WHERE network_id=?1",
        );
        if state.is_some() {
            sql.push_str(" AND state=?2");
        }
        if target_node.is_some() {
            sql.push_str(if state.is_some() {
                " AND target_node=?3"
            } else {
                " AND target_node=?2"
            });
        }
        sql.push_str(" ORDER BY updated_at_ms DESC, created_at_ms DESC LIMIT ");
        sql.push_str(&cap.to_string());
        let mut stmt = self.connection.prepare(&sql)?;
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<TicketSummary> {
            let state_raw: String = r.get(8)?;
            let outcome_raw: Option<String> = r.get(9)?;
            Ok(TicketSummary {
                ticket_id: r.get(0)?,
                call_ref: r.get(1)?,
                title: r.get(2)?,
                target_node: r.get(3)?,
                dispatcher: r.get(4)?,
                agent: r.get(5)?,
                model: r.get(6)?,
                cwd: r.get(7)?,
                state: state_raw.parse().unwrap_or(TicketState::Open),
                outcome: outcome_raw.and_then(|s| s.parse().ok()),
                failure_reason: r.get(10)?,
                cancel_reason: r.get(11)?,
                created_at_ms: r.get(12)?,
                updated_at_ms: r.get(13)?,
                finished_at_ms: r.get(14)?,
            })
        };
        let rows = match (state, target_node) {
            (Some(s), Some(t)) => stmt.query_map(params![network, s.as_str(), t], map_row)?,
            (Some(s), None) => stmt.query_map(params![network, s.as_str()], map_row)?,
            (None, Some(t)) => stmt.query_map(params![network, t], map_row)?,
            (None, None) => stmt.query_map(params![network], map_row)?,
        };
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn ticket_get(&self, network: &str, ticket_id: &str) -> Result<Option<TicketDetail>> {
        ticket_get_in(&self.connection, &self.data_dir, network, ticket_id)
    }

    pub fn upsert_ticket_run(&mut self, run: &TicketRun) -> Result<()> {
        self.connection.execute(
            "INSERT INTO ticket_runs(ticket_id,state,pid,started_at_ms,updated_at_ms,finished_at_ms,log_bytes,error)
             VALUES(?,?,?,?,?,?,?,?)
             ON CONFLICT(ticket_id) DO UPDATE SET
                state=excluded.state,
                pid=excluded.pid,
                updated_at_ms=excluded.updated_at_ms,
                finished_at_ms=excluded.finished_at_ms,
                log_bytes=excluded.log_bytes,
                error=excluded.error",
            params![
                run.ticket_id,
                run.state,
                run.pid.map(|p| p as i64),
                run.started_at_ms,
                run.updated_at_ms,
                run.finished_at_ms,
                run.log_bytes as i64,
                run.error,
            ],
        )?;
        Ok(())
    }

    pub fn running_ticket_ids(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .connection
            .prepare("SELECT ticket_id FROM ticket_runs WHERE state='running'")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn reconcile_interrupted_runs(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
    ) -> Result<usize> {
        // A crash can occur either side of the local process marker. The signed creation
        // and terminal records, not the marker, determine whether the work is unsettled.
        let open = {
            let mut stmt = self.connection.prepare(
                "SELECT ticket_id FROM tickets WHERE network_id=? AND target_node=? AND state='open'",
            )?;
            stmt.query_map(params![network, identity.device_id()?], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let settled = open.len();
        for ticket_id in open {
            let now = now_ms();
            self.append_entry(
                identity,
                network,
                EntryBody::TicketFinished {
                    ticket_id: ticket_id.clone(),
                    outcome: TicketOutcome::Failed,
                    result_text: String::new(),
                    failure_reason: Some(RESTART_INTERRUPTED.into()),
                    failure_kind: Some(FailureKind::Restarted),
                    finished_at_ms: now,
                },
            )?;
            self.connection.execute(
                "UPDATE ticket_runs SET state='failed', finished_at_ms=?, updated_at_ms=?, error=? WHERE ticket_id=?",
                params![now, now, RESTART_INTERRUPTED, ticket_id],
            )?;
        }
        Ok(settled)
    }
}

pub(crate) const USER_CANCELLED: &str = "用户已取消工单。";
pub(crate) const SHUTDOWN_CANCELLED: &str = "执行节点停止运行，工单已中断，不会自动重跑。";
pub(crate) const RESTART_INTERRUPTED: &str =
    "执行节点在工单运行期间意外中断，结果未确认，不会自动重跑。";

fn ticket_get_in(
    connection: &Connection,
    data_dir: &Path,
    network: &str,
    ticket_id: &str,
) -> Result<Option<TicketDetail>> {
    let row = connection
        .query_row(
            "SELECT ticket_id, call_ref, title, prompt, target_node, dispatcher, agent,
                    model, effort, cwd, isolation, state, outcome, result_text,
                    failure_reason, failure_kind, cancelled_by, cancel_reason,
                    created_at_ms, updated_at_ms, finished_at_ms
             FROM tickets WHERE network_id=? AND ticket_id=?",
            params![network, ticket_id],
            |r| {
                let state_raw: String = r.get(11)?;
                let outcome_raw: Option<String> = r.get(12)?;
                Ok(TicketDetail {
                    ticket_id: r.get(0)?,
                    call_ref: r.get(1)?,
                    title: r.get(2)?,
                    prompt: r.get(3)?,
                    target_node: r.get(4)?,
                    dispatcher: r.get(5)?,
                    agent: r.get(6)?,
                    model: r.get(7)?,
                    effort: r.get(8)?,
                    cwd: r.get(9)?,
                    isolation: r.get(10)?,
                    state: state_raw.parse().unwrap_or(TicketState::Open),
                    outcome: outcome_raw.and_then(|s| s.parse().ok()),
                    result_text: r.get(13)?,
                    failure_reason: r.get(14)?,
                    failure_kind: r.get(15)?,
                    cancelled_by: r.get(16)?,
                    cancel_reason: r.get(17)?,
                    created_at_ms: r.get(18)?,
                    updated_at_ms: r.get(19)?,
                    finished_at_ms: r.get(20)?,
                    local_log_bytes: None,
                })
            },
        )
        .optional()?;
    let Some(mut detail) = row else {
        return Ok(None);
    };
    if let Ok(path) = ticket_log_path(data_dir, &detail.ticket_id)
        && let Ok(meta) = fs::metadata(path)
    {
        detail.local_log_bytes = Some(meta.len());
    }
    Ok(Some(detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::NetworkState;

    fn test_network(nodes: &[&LocalIdentity]) -> Result<(String, NetworkState)> {
        let state = nodes[0].sign_network_fixture(
            1,
            nodes
                .iter()
                .map(|n| n.device_id())
                .collect::<Result<Vec<_>>>()?,
        )?;
        Ok((state.genesis.network_id.clone(), state))
    }

    #[test]
    fn linear_ticket_log_rejects_equivocation_and_out_of_order_and_projects_monotonically()
    -> Result<()> {
        let node_a = LocalIdentity::generate();
        let node_b = LocalIdentity::generate();
        let (network_id, state) = test_network(&[&node_a, &node_b])?;
        let mut sa = Store::open(":memory:")?;
        let mut sb = Store::open(":memory:")?;
        sa.install_trust_bundle(&network_id, &state)?;
        sb.install_trust_bundle(&network_id, &state)?;

        let id_a = node_a.device_id()?;
        let id_b = node_b.device_id()?;
        let tid = ticket_id_for(&id_a, "call-1");
        let e1 = sa.append_entry(
            &node_a,
            &network_id,
            EntryBody::TicketCreated {
                ticket_id: tid.clone(),
                call_ref: "call-1".into(),
                title: "Run check".into(),
                prompt: "echo ok".into(),
                target_node: id_a.clone(),
                dispatcher: id_b,
                agent: "codex".into(),
                model: None,
                effort: None,
                cwd: "/tmp".into(),
                isolation: None,
            },
        )?;
        let e2 = sa.append_entry(
            &node_a,
            &network_id,
            EntryBody::TicketFinished {
                ticket_id: tid.clone(),
                outcome: TicketOutcome::Completed,
                result_text: "OK".into(),
                failure_reason: None,
                failure_kind: None,
                finished_at_ms: 2000,
            },
        )?;
        let pulled = sa.ticket_entries_from(&network_id, &id_a, 1, 10)?;
        assert_eq!(pulled.len(), 2);

        // Out-of-order (only seq=2) is rejected cleanly without pending_events.
        let ooo = sb.ingest_ticket_entries(&network_id, &[pulled[1].clone()])?;
        assert_eq!(ooo.stored.len(), 0);
        assert_eq!(ooo.rejected, 1);

        // Sequential ingest succeeds and idempotent duplicate is accepted.
        let ok = sb.ingest_ticket_entries(&network_id, &pulled)?;
        assert_eq!(ok.stored.len(), 2);
        let dup = sb.ingest_ticket_entries(&network_id, &pulled)?;
        assert_eq!(dup.duplicates, 2);

        // Equivocating entry at seq=2 is rejected.
        let evil = node_a.sign_entry(JournalEntry {
            version: TICKET_ENTRY_VERSION,
            network_id: network_id.clone(),
            author: id_a.clone(),
            seq: 2,
            prev: Some(e1.hash),
            created_at_ms: 2001,
            body: EntryBody::TicketCancelled {
                ticket_id: tid.clone(),
                cancelled_by: id_a.clone(),
                reason: Some("equivocate".into()),
                cancelled_at_ms: 2001,
            },
        })?;
        let eq = sb.ingest_ticket_entries(&network_id, &[evil])?;
        assert_eq!(eq.rejected, 1);

        // Projection stays finished with original result.
        let detail = sb
            .ticket_get(&network_id, &tid)?
            .context("missing ticket")?;
        assert_eq!(detail.state, TicketState::Finished);
        assert_eq!(detail.outcome, Some(TicketOutcome::Completed));
        assert_eq!(detail.result_text, "OK");
        assert_eq!(sb.ticket_heads(&network_id)?[&id_a].1, e2.hash);
        Ok(())
    }

    #[test]
    fn ticket_log_file_redacts_secrets_and_supports_tail_reading() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vf-tkt-log-{}", uuid::Uuid::new_v4()));
        privatefs::create_dir(&dir)?;
        let tid = ticket_id_for(&"a".repeat(64), "log-test");
        let secret = "sk-super-secret-value-1234567890".to_owned();
        append_ticket_log_line(&dir, &tid, "stdout", &format!("token={secret}"), &[secret])?;
        append_ticket_log_line(&dir, &tid, "stdout", "done", &[])?;
        let res = read_ticket_log_lines(&dir, &tid, &"a".repeat(64), None, None, false)?;
        assert_eq!(res.lines.len(), 2);
        assert!(!res.lines[0].text.contains("super-secret"));
        assert_eq!(res.lines[1].text, "done");
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn reconcile_interrupted_runs_marks_orphaned_running_ticket_failed() -> Result<()> {
        let node = LocalIdentity::generate();
        let (network_id, state) = test_network(&[&node])?;
        let mut store = Store::open(":memory:")?;
        store.install_trust_bundle(&network_id, &state)?;
        let id = node.device_id()?;
        let tid = ticket_id_for(&id, "crash-1");
        store.append_entry(
            &node,
            &network_id,
            EntryBody::TicketCreated {
                ticket_id: tid.clone(),
                call_ref: "crash-1".into(),
                title: "Crash test".into(),
                prompt: "sleep".into(),
                target_node: id.clone(),
                dispatcher: id,
                agent: "codex".into(),
                model: None,
                effort: None,
                cwd: "/tmp".into(),
                isolation: None,
            },
        )?;
        store.upsert_ticket_run(&TicketRun {
            ticket_id: tid.clone(),
            state: "running".into(),
            pid: Some(1234),
            started_at_ms: 1,
            updated_at_ms: 1,
            finished_at_ms: None,
            log_bytes: 0,
            error: None,
        })?;
        assert_eq!(store.reconcile_interrupted_runs(&node, &network_id)?, 1);
        let detail = store.ticket_get(&network_id, &tid)?.context("missing")?;
        assert_eq!(detail.state, TicketState::Finished);
        assert_eq!(detail.outcome, Some(TicketOutcome::Failed));
        assert_eq!(detail.failure_reason.as_deref(), Some(RESTART_INTERRUPTED));
        Ok(())
    }

    #[test]
    fn restart_settles_local_creation_before_process_marker_but_leaves_peer_work_alone()
    -> Result<()> {
        let a = LocalIdentity::generate();
        let b = LocalIdentity::generate();
        let (network, state) = test_network(&[&a, &b])?;
        let mut store = Store::open(":memory:")?;
        store.install_trust_bundle(&network, &state)?;
        for node in [&a, &b] {
            let id = node.device_id()?;
            store.append_entry(
                node,
                &network,
                EntryBody::TicketCreated {
                    ticket_id: ticket_id_for(&id, "interrupted"),
                    call_ref: "interrupted".into(),
                    title: "Compile".into(),
                    prompt: "build".into(),
                    target_node: id.clone(),
                    dispatcher: id,
                    agent: "codex".into(),
                    model: None,
                    effort: None,
                    cwd: "/project".into(),
                    isolation: None,
                },
            )?;
        }
        assert_eq!(store.reconcile_interrupted_runs(&a, &network)?, 1);
        assert_eq!(store.reconcile_interrupted_runs(&a, &network)?, 0);
        let peer_ticket = ticket_id_for(&b.device_id()?, "interrupted");
        assert_eq!(
            store.ticket_get(&network, &peer_ticket)?.unwrap().state,
            TicketState::Open
        );
        Ok(())
    }

    #[test]
    fn duplicate_create_if_absent_and_backdated_cancel_precedence_and_log_pagination() -> Result<()>
    {
        let node = LocalIdentity::generate();
        let (network_id, state) = test_network(&[&node])?;
        let mut store = Store::open(":memory:")?;
        store.install_trust_bundle(&network_id, &state)?;
        let id = node.device_id()?;
        let tid = ticket_id_for(&id, "dup-1");
        let body = EntryBody::TicketCreated {
            ticket_id: tid.clone(),
            call_ref: "dup-1".into(),
            title: "Once".into(),
            prompt: "echo once".into(),
            target_node: id.clone(),
            dispatcher: id.clone(),
            agent: "codex".into(),
            model: None,
            effort: None,
            cwd: "/tmp".into(),
            isolation: None,
        };
        let one = node.ticket_request_fingerprint(b"original")?;
        let other = node.ticket_request_fingerprint(b"changed")?;
        let (_, first) =
            store.append_ticket_created_if_absent(&node, &network_id, body.clone(), &one)?;
        let (_, second) =
            store.append_ticket_created_if_absent(&node, &network_id, body.clone(), &one)?;
        assert!(store.submitted_ticket(&network_id, &tid, &one)?.is_some());
        assert!(store.submitted_ticket(&network_id, &tid, &other).is_err());
        assert!(
            store
                .append_ticket_created_if_absent(&node, &network_id, body, &other)
                .is_err()
        );
        assert!(first.is_some());
        assert!(second.is_none());

        // Finished at ts=5000, then backdated cancel at ts=1000 must NOT flip Finished -> Cancelled.
        store.append_entry(
            &node,
            &network_id,
            EntryBody::TicketFinished {
                ticket_id: tid.clone(),
                outcome: TicketOutcome::Completed,
                result_text: "done".into(),
                failure_reason: None,
                failure_kind: None,
                finished_at_ms: 5000,
            },
        )?;
        store.append_entry(
            &node,
            &network_id,
            EntryBody::TicketCancelled {
                ticket_id: tid.clone(),
                cancelled_by: id.clone(),
                reason: Some("late backdated cancel".into()),
                cancelled_at_ms: 1000,
            },
        )?;
        let detail = store.ticket_get(&network_id, &tid)?.context("missing")?;
        assert_eq!(detail.state, TicketState::Finished);
        assert_eq!(detail.outcome, Some(TicketOutcome::Completed));

        // Pagination with small byte limit aligns on newline boundaries with zero dropped lines.
        let dir = std::env::temp_dir().join(format!("vf-tkt-page-{}", uuid::Uuid::new_v4()));
        privatefs::create_dir(&dir)?;
        for i in 0..5 {
            append_ticket_log_line(&dir, &tid, "stdout", &format!("line-{i}-payload"), &[])?;
        }
        let mut collected = Vec::new();
        let mut offset = 0u64;
        loop {
            let page = read_ticket_log_lines(&dir, &tid, &id, Some(offset), Some(90), false)?;
            for l in page.lines {
                collected.push(l.text);
            }
            if !page.truncated {
                break;
            }
            assert!(page.next_offset > offset);
            offset = page.next_offset;
        }
        assert_eq!(
            collected,
            vec![
                "line-0-payload",
                "line-1-payload",
                "line-2-payload",
                "line-3-payload",
                "line-4-payload",
            ]
        );
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
