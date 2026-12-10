//! Deterministic host-maintained journal of terminal work, task, and assignment outcomes.
//!
//! Derived strictly from signed DAG events (`WorkFinished` and terminal `WorkspaceCommanded`
//! records). Bots can read this bounded factual index through `DynamicContext::work_journal` but
//! cannot edit or delete it, keeping volatile work logs out of mutable `memories`.

use crate::model::{Event, SignedEvent, WorkIsolation, WorkOutcome, looks_secret};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use vibeface_protocol::workspace::{AssignmentState, TaskState};

const MAX_SUMMARY_CHARS: usize = 240;
const MAX_REFERENCES: usize = 8;
const MAX_REFERENCE_CHARS: usize = 160;
pub(crate) const DEFAULT_JOURNAL_LIMIT: usize = 32;

/// One immutable factual outcome recorded by the Node when a work, assignment, or task finishes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkJournalEntry {
    pub entry_id: String,
    pub kind: String,
    pub ref_id: String,
    pub outcome: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
    pub recorded_at_ms: i64,
}

fn sanitize_summary(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if looks_secret(trimmed) {
        return "[redacted]".to_owned();
    }
    let first_line = trimmed
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(trimmed);
    let mut out = String::new();
    for ch in first_line.chars().take(MAX_SUMMARY_CHARS) {
        out.push(ch);
    }
    if first_line.chars().count() > MAX_SUMMARY_CHARS {
        out.push_str("...");
    }
    out
}

/// Extracts deterministic PR URLs, `#<number>` references, and worktree branches from work output.
pub(crate) fn extract_references(text: &str, branch: Option<&str>) -> Vec<String> {
    let mut refs = BTreeSet::new();
    if let Some(branch) = branch.map(str::trim).filter(|b| !b.is_empty())
        && branch.len() <= MAX_REFERENCE_CHARS
        && !looks_secret(branch)
    {
        refs.insert(format!("branch:{branch}"));
    }
    if !looks_secret(text) {
        for raw_token in text.split_whitespace() {
            let token = raw_token.trim_matches(|c: char| {
                matches!(
                    c,
                    '(' | ')' | '[' | ']' | '<' | '>' | ',' | '.' | ';' | ':' | '"' | '\'' | '`'
                )
            });
            if token.is_empty() || token.len() > MAX_REFERENCE_CHARS {
                continue;
            }
            if (token.starts_with("https://github.com/") || token.starts_with("http://github.com/"))
                && (token.contains("/pull/")
                    || token.contains("/issues/")
                    || token.contains("/commit/"))
                && !looks_secret(token)
            {
                refs.insert(token.to_owned());
            } else if let Some(digits) = token.strip_prefix('#')
                && !digits.is_empty()
                && digits.len() <= 7
                && digits.bytes().all(|b| b.is_ascii_digit())
            {
                refs.insert(format!("#{digits}"));
            }
            if refs.len() >= MAX_REFERENCES {
                break;
            }
        }
    }
    refs.into_iter().take(MAX_REFERENCES).collect()
}

fn work_branch(connection: &Connection, network: &str, work_id: &str) -> Result<Option<String>> {
    let dispatch: Option<String> = connection
        .query_row(
            "SELECT dispatch FROM works WHERE network_id=? AND work_id=?",
            params![network, work_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(dispatch_json) = dispatch else {
        return Ok(None);
    };
    let Ok(body) = serde_json::from_str::<crate::model::EventBody>(&dispatch_json) else {
        return Ok(None);
    };
    match body {
        crate::model::EventBody::WorkDispatched {
            isolation: Some(WorkIsolation::Worktree { branch, .. }),
            ..
        } => Ok(Some(branch)),
        _ => Ok(None),
    }
}

pub(crate) struct WorkFinishedJournal<'a> {
    pub network: &'a str,
    pub conversation_id: &'a str,
    pub work_id: &'a str,
    pub outcome: WorkOutcome,
    pub result_text: &'a str,
    pub finish_rank: &'a str,
    pub recorded_at_ms: i64,
}

pub(crate) fn record_work_finished(
    connection: &Connection,
    entry: WorkFinishedJournal<'_>,
) -> Result<()> {
    let entry_id = format!("work:{}", entry.work_id);
    let outcome_text = super::enum_text(&entry.outcome);
    let summary = sanitize_summary(entry.result_text);
    let branch = work_branch(connection, entry.network, entry.work_id)?;
    let references = extract_references(entry.result_text, branch.as_deref());
    let references_json = serde_json::to_string(&references)?;
    // Lower finish_rank wins, matching `works` precedence (concrete/settled 0:<rank> beats Unverified 1:<rank>).
    connection.execute(
        "INSERT INTO work_journal(network_id,conversation_id,entry_id,kind,ref_id,outcome,summary,references_json,rank,recorded_at_ms)
         VALUES(?,?,?,'work',?,?,?,?,?,?)
         ON CONFLICT(network_id,conversation_id,entry_id) DO UPDATE SET
           outcome=excluded.outcome,
           summary=excluded.summary,
           references_json=excluded.references_json,
           rank=excluded.rank,
           recorded_at_ms=excluded.recorded_at_ms
         WHERE excluded.rank < rank",
        params![
            entry.network,
            entry.conversation_id,
            entry_id,
            entry.work_id,
            outcome_text,
            summary,
            references_json,
            entry.finish_rank,
            entry.recorded_at_ms,
        ],
    )?;
    Ok(())
}

/// Attaches a worktree branch reference when `WorkDispatched` arrives after `WorkFinished` in
/// out-of-order DAG replication so `work_journal.references_json` remains order-independent.
pub(crate) fn attach_work_branch(
    connection: &Connection,
    network: &str,
    conversation_id: &str,
    work_id: &str,
    branch: &str,
) -> Result<()> {
    let branch = branch.trim();
    if branch.is_empty() || branch.len() > MAX_REFERENCE_CHARS || looks_secret(branch) {
        return Ok(());
    }
    let entry_id = format!("work:{work_id}");
    let existing: Option<String> = connection
        .query_row(
            "SELECT references_json FROM work_journal WHERE network_id=? AND conversation_id=? AND entry_id=?",
            params![network, conversation_id, entry_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(refs_json) = existing else {
        return Ok(());
    };
    let mut refs: BTreeSet<String> = serde_json::from_str::<Vec<String>>(&refs_json)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let tag = format!("branch:{branch}");
    if refs.insert(tag) {
        let updated: Vec<String> = refs.into_iter().take(MAX_REFERENCES).collect();
        connection.execute(
            "UPDATE work_journal SET references_json=? WHERE network_id=? AND conversation_id=? AND entry_id=?",
            params![serde_json::to_string(&updated)?, network, conversation_id, entry_id],
        )?;
    }
    Ok(())
}

fn bot_conversation_id(
    connection: &Connection,
    network: &str,
    bot_id: &str,
) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT conversation_id FROM bots WHERE network_id=? AND bot_id=?",
            params![network, bot_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Synchronizes authoritative terminal workspace tasks and assignments into each owning Bot's
/// `work_journal`. Called after `workspace_projection` updates so rejected/stale commands are
/// never journaled and entries land in the Bot's real `conversation_id` instead of `"workspace"`.
pub(crate) fn sync_workspace_terminal_entries(
    connection: &Connection,
    network: &str,
    tasks: &std::collections::BTreeMap<String, vibeface_protocol::workspace::WorkspaceTask>,
    assignments: &std::collections::BTreeMap<String, vibeface_protocol::workspace::Assignment>,
    last_rank: &str,
) -> Result<()> {
    sync_workspace_terminal_entries_dirty(
        connection,
        network,
        tasks,
        assignments,
        None,
        None,
        last_rank,
    )
}

pub(crate) fn sync_workspace_terminal_entries_dirty(
    connection: &Connection,
    network: &str,
    tasks: &std::collections::BTreeMap<String, vibeface_protocol::workspace::WorkspaceTask>,
    assignments: &std::collections::BTreeMap<String, vibeface_protocol::workspace::Assignment>,
    dirty_tasks: Option<&std::collections::BTreeSet<String>>,
    dirty_assignments: Option<&std::collections::BTreeSet<String>>,
    last_rank: &str,
) -> Result<()> {
    let replace_all = dirty_tasks.is_none() || dirty_assignments.is_none();
    if !replace_all
        && dirty_tasks.is_none_or(std::collections::BTreeSet::is_empty)
        && dirty_assignments.is_none_or(std::collections::BTreeSet::is_empty)
    {
        return Ok(());
    }
    if replace_all {
        connection.execute(
            "DELETE FROM work_journal WHERE network_id=? AND kind IN ('task', 'assignment')",
            [network],
        )?;
    }
    let mut bot_conversations: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    let mut insert = connection.prepare_cached(
        "INSERT INTO work_journal(network_id,conversation_id,entry_id,kind,ref_id,outcome,summary,references_json,rank,recorded_at_ms)
         VALUES(?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(network_id,conversation_id,entry_id) DO UPDATE SET
           outcome=excluded.outcome,
           summary=excluded.summary,
           references_json=excluded.references_json,
           rank=excluded.rank,
           recorded_at_ms=excluded.recorded_at_ms",
    )?;
    let mut delete_one = connection
        .prepare_cached("DELETE FROM work_journal WHERE network_id=? AND kind=? AND entry_id=?")?;
    let task_ids: Vec<&str> = match dirty_tasks {
        Some(ids) if !replace_all => ids.iter().map(String::as_str).collect(),
        _ => tasks.keys().map(String::as_str).collect(),
    };
    for task_id in task_ids {
        let entry_id = format!("task:{task_id}");
        let Some(task) = tasks.get(task_id) else {
            if !replace_all {
                delete_one.execute(params![network, "task", entry_id])?;
            }
            continue;
        };
        let outcome = match task.state {
            TaskState::Completed => "completed",
            TaskState::Cancelled => "cancelled",
            _ => {
                if !replace_all {
                    delete_one.execute(params![network, "task", entry_id])?;
                }
                continue;
            }
        };
        let conversation_id = if let Some(cached) = bot_conversations.get(task.owner_bot.as_str()) {
            cached.clone()
        } else {
            let found = bot_conversation_id(connection, network, &task.owner_bot)?;
            bot_conversations.insert(task.owner_bot.as_str(), found.clone());
            found
        };
        let Some(conversation_id) = conversation_id else {
            continue;
        };
        let summary_src = if !task.title.trim().is_empty() {
            task.title.as_str()
        } else {
            task.request.as_str()
        };
        let summary = sanitize_summary(summary_src);
        let references = extract_references(summary_src, None);
        insert.execute(params![
            network,
            conversation_id,
            entry_id,
            "task",
            task.task_id,
            outcome,
            summary,
            serde_json::to_string(&references)?,
            last_rank,
            task.updated_at_ms,
        ])?;
    }
    let assignment_ids: Vec<&str> = match dirty_assignments {
        Some(ids) if !replace_all => ids.iter().map(String::as_str).collect(),
        _ => assignments.keys().map(String::as_str).collect(),
    };
    for assignment_id in assignment_ids {
        let entry_id = format!("assignment:{assignment_id}");
        let Some(assignment) = assignments.get(assignment_id) else {
            if !replace_all {
                delete_one.execute(params![network, "assignment", entry_id])?;
            }
            continue;
        };
        let outcome = match assignment.state {
            AssignmentState::Completed => "completed",
            AssignmentState::Stopped => "stopped",
            AssignmentState::Unknown => "unknown",
            AssignmentState::Proposed | AssignmentState::Accepted | AssignmentState::Adopted => {
                if !replace_all {
                    delete_one.execute(params![network, "assignment", entry_id])?;
                }
                continue;
            }
        };
        let conversation_id =
            if let Some(cached) = bot_conversations.get(assignment.bot_id.as_str()) {
                cached.clone()
            } else {
                let found = bot_conversation_id(connection, network, &assignment.bot_id)?;
                bot_conversations.insert(assignment.bot_id.as_str(), found.clone());
                found
            };
        let Some(conversation_id) = conversation_id else {
            continue;
        };
        let summary_src = assignment.result.as_deref().unwrap_or("");
        let summary = sanitize_summary(summary_src);
        let branch = assignment
            .work_id
            .as_deref()
            .and_then(|wid| work_branch(connection, network, wid).ok().flatten());
        let references = extract_references(summary_src, branch.as_deref());
        insert.execute(params![
            network,
            conversation_id,
            entry_id,
            "assignment",
            assignment.assignment_id,
            outcome,
            summary,
            serde_json::to_string(&references)?,
            last_rank,
            assignment.created_at_ms,
        ])?;
    }
    Ok(())
}

/// Rebuilds the derived `work_journal` table for a network from existing effective DAG events
/// and the authoritative `workspace_projection` snapshot.
pub(crate) fn rebuild_projection(connection: &Connection, network: &str) -> Result<()> {
    connection.execute("DELETE FROM work_journal WHERE network_id=?", [network])?;
    let mut statement = connection.prepare(
        "SELECT hash, envelope, lamport, created_at_ms FROM events
         WHERE network_id=? AND effective=1 AND kind='work_finished'
         ORDER BY lamport, created_at_ms, hash",
    )?;
    let mut rows = statement.query([network])?;
    while let Some(row) = rows.next()? {
        let hash: String = row.get(0)?;
        let envelope: String = row.get(1)?;
        let lamport: u64 = row.get(2)?;
        let created_at_ms: i64 = row.get(3)?;
        let signed: SignedEvent = serde_json::from_str(&envelope)?;
        let event: Event = serde_json::from_str(&signed.canonical_body)?;
        let rank = super::rank(lamport, created_at_ms, &hash);
        if let crate::model::EventBody::WorkFinished {
            work_id,
            outcome,
            result_text,
            attestation,
            ..
        } = &event.body
        {
            let target: Option<String> = connection
                .query_row(
                    "SELECT target_node FROM works WHERE network_id=? AND work_id=?",
                    params![network, work_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if target.as_deref() != Some(event.author.as_str())
                && attestation.is_none()
                && *outcome != WorkOutcome::Unverified
            {
                continue;
            }
            let precedence = match outcome {
                WorkOutcome::Unverified => 1,
                _ => 0,
            };
            let finish_rank = format!("{precedence}:{rank}");
            record_work_finished(
                connection,
                WorkFinishedJournal {
                    network,
                    conversation_id: &event.scope_id,
                    work_id,
                    outcome: *outcome,
                    result_text,
                    finish_rank: &finish_rank,
                    recorded_at_ms: event.created_at_ms,
                },
            )?;
        }
    }
    super::workspace::sync_work_journal_from_projection(connection, network)?;
    Ok(())
}

impl super::Store {
    /// Returns the newest host-recorded journal entries for a conversation.
    pub fn work_journal(
        &self,
        network: &str,
        conversation_id: &str,
        limit: usize,
    ) -> Result<Vec<WorkJournalEntry>> {
        let mut statement = self.connection.prepare(
            "SELECT entry_id, kind, ref_id, outcome, summary, references_json, recorded_at_ms
             FROM work_journal
             WHERE network_id=?1 AND conversation_id=?2
             ORDER BY recorded_at_ms DESC, entry_id DESC
             LIMIT ?3",
        )?;
        let rows = statement.query_map(params![network, conversation_id, limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (entry_id, kind, ref_id, outcome, summary, references_json, recorded_at_ms) = row?;
            let references = serde_json::from_str(&references_json).unwrap_or_default();
            out.push(WorkJournalEntry {
                entry_id,
                kind,
                ref_id,
                outcome,
                summary,
                references,
                recorded_at_ms,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn extract_references_captures_prs_branches_and_redacts_secrets() {
        let refs = extract_references(
            "Merged https://github.com/leaperone/vibeface/pull/928 and closed #779.",
            Some("vibeface/work-123"),
        );
        assert!(refs.contains(&"branch:vibeface/work-123".to_owned()));
        assert!(refs.contains(&"https://github.com/leaperone/vibeface/pull/928".to_owned()));
        assert!(refs.contains(&"#779".to_owned()));

        let secret_text = "token sk-1234567890abcdef1234567890abcdef for #999";
        assert!(extract_references(secret_text, None).is_empty());
        assert_eq!(sanitize_summary(secret_text), "[redacted]");
    }

    #[test]
    fn work_journal_records_and_upgrades_precedence_deterministically() -> Result<()> {
        let store = Store::open(":memory:")?;
        record_work_finished(
            &store.connection,
            WorkFinishedJournal {
                network: "net",
                conversation_id: "conv",
                work_id: "w1",
                outcome: WorkOutcome::Unverified,
                result_text: "lost contact on #42",
                finish_rank: "1:00001",
                recorded_at_ms: 1_000,
            },
        )?;
        let initial = store.work_journal("net", "conv", 10)?;
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].outcome, "unverified");
        assert_eq!(initial[0].references, vec!["#42".to_owned()]);

        // Settled / concrete outcome (precedence 0) deterministically upgrades Unverified (precedence 1).
        record_work_finished(
            &store.connection,
            WorkFinishedJournal {
                network: "net",
                conversation_id: "conv",
                work_id: "w1",
                outcome: WorkOutcome::Completed,
                result_text: "Merged https://github.com/leaperone/vibeface/pull/929",
                finish_rank: "0:00002",
                recorded_at_ms: 2_000,
            },
        )?;
        let upgraded = store.work_journal("net", "conv", 10)?;
        assert_eq!(upgraded.len(), 1);
        assert_eq!(upgraded[0].outcome, "completed");
        assert_eq!(
            upgraded[0].references,
            vec!["https://github.com/leaperone/vibeface/pull/929".to_owned()]
        );

        // Lower-precedence late Unverified arrival cannot downgrade Completed.
        record_work_finished(
            &store.connection,
            WorkFinishedJournal {
                network: "net",
                conversation_id: "conv",
                work_id: "w1",
                outcome: WorkOutcome::Unverified,
                result_text: "late unverified",
                finish_rank: "1:00003",
                recorded_at_ms: 3_000,
            },
        )?;
        let final_entries = store.work_journal("net", "conv", 10)?;
        assert_eq!(final_entries[0].outcome, "completed");

        // Out-of-order WorkDispatched branch backfill merges deterministically.
        attach_work_branch(&store.connection, "net", "conv", "w1", "vibeface/w1")?;
        let with_branch = store.work_journal("net", "conv", 10)?;
        assert!(
            with_branch[0]
                .references
                .contains(&"branch:vibeface/w1".to_owned())
        );
        Ok(())
    }

    #[test]
    fn rebuild_projection_recovers_from_missing_derived_table_using_effective_events() -> Result<()>
    {
        let store = Store::open(":memory:")?;
        let identity = crate::crypto::LocalIdentity::generate();
        let network = identity.fixture_network_id()?;
        let device = identity.device_id()?;
        store.connection.execute(
            "INSERT INTO networks(network_id, bundle) VALUES(?, '{}')",
            params![&network],
        )?;
        let finish_event = Event {
            version: crate::model::WIRE_VERSION,
            network_id: network.clone(),
            scope_id: "conv-1".into(),
            author: device.clone(),
            seq: 1,
            prev: None,
            deps: vec![],
            created_at_ms: 5_000,
            body: crate::model::EventBody::WorkFinished {
                work_id: "w-rebuild".into(),
                outcome: WorkOutcome::Completed,
                result_text: "Shipped #929".into(),
                failure_reason: None,
                failure: None,
                attestation: None,
            },
            blobs: vec![],
        };
        let signed = identity.sign_event(finish_event)?;
        let hash = crate::crypto::digest(signed.canonical_body.as_bytes());
        store.connection.execute(
            "INSERT INTO works(network_id, work_id, conversation_id, target_node) VALUES(?, 'w-rebuild', 'conv-1', ?)",
            params![&network, &device],
        )?;
        store.connection.execute(
            "INSERT INTO events(network_id, author, seq, hash, scope_id, lamport, created_at_ms, seen_at_ms, envelope, main, effective, kind, subject, causal_chain, causal_clock)
             VALUES(?, ?, 1, ?, 'conv-1', 1, 5000, 5000, ?, 1, 1, 'work_finished', 'w-rebuild', ?, '{}')",
            params![&network, &device, &hash, serde_json::to_string(&signed)?, &device],
        )?;

        // Simulate upgrading an existing DATA_EPOCH=1 database that lacks work_journal.
        store.connection.execute_batch("DROP TABLE work_journal;")?;
        crate::store::schema_guard::install_derived_objects(&store.connection)?;

        let entries = store.work_journal(&network, "conv-1", 10)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].entry_id, "work:w-rebuild");
        assert_eq!(entries[0].outcome, "completed");
        assert_eq!(entries[0].references, vec!["#929".to_owned()]);
        Ok(())
    }
}
