//! Deterministic host-maintained journal of terminal work, task, and assignment outcomes.
//!
//! Derived strictly from signed DAG events (`WorkFinished` and terminal `WorkspaceCommanded`
//! records). Bots can read this bounded factual index through `DynamicContext::work_journal` but
//! cannot edit or delete it, keeping volatile work logs out of mutable `memories`.

use crate::model::{WorkIsolation, WorkOutcome, looks_secret};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use vibeface_protocol::workspace::{AssignmentState, TaskAction, WorkspaceCommand};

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

pub(crate) fn record_work_finished(
    connection: &Connection,
    network: &str,
    conversation_id: &str,
    work_id: &str,
    outcome: WorkOutcome,
    result_text: &str,
    finish_rank: &str,
    recorded_at_ms: i64,
) -> Result<()> {
    let entry_id = format!("work:{work_id}");
    let outcome_text = super::enum_text(&outcome);
    let summary = sanitize_summary(result_text);
    let branch = work_branch(connection, network, work_id)?;
    let references = extract_references(result_text, branch.as_deref());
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
            network,
            conversation_id,
            entry_id,
            work_id,
            outcome_text,
            summary,
            references_json,
            finish_rank,
            recorded_at_ms,
        ],
    )?;
    Ok(())
}

pub(crate) fn record_workspace_command(
    connection: &Connection,
    network: &str,
    conversation_id: &str,
    command: &WorkspaceCommand,
    rank: &str,
    recorded_at_ms: i64,
) -> Result<()> {
    let (entry_id, kind, ref_id, outcome, summary_text) = match command {
        WorkspaceCommand::AssignmentProgress {
            assignment_id,
            state,
            result,
            ..
        } => match state {
            AssignmentState::Completed => (
                format!("assignment:{assignment_id}"),
                "assignment",
                assignment_id.as_str(),
                "completed",
                result.as_deref().unwrap_or(""),
            ),
            AssignmentState::Stopped => (
                format!("assignment:{assignment_id}"),
                "assignment",
                assignment_id.as_str(),
                "stopped",
                result.as_deref().unwrap_or(""),
            ),
            AssignmentState::Unknown => (
                format!("assignment:{assignment_id}"),
                "assignment",
                assignment_id.as_str(),
                "unknown",
                result.as_deref().unwrap_or(""),
            ),
            AssignmentState::Proposed | AssignmentState::Accepted | AssignmentState::Adopted => {
                return Ok(());
            }
        },
        WorkspaceCommand::ControlTask {
            task_id, action, ..
        } => match action {
            TaskAction::Stop => (
                format!("task:{task_id}"),
                "task",
                task_id.as_str(),
                "stopped",
                "",
            ),
            TaskAction::Cancel => (
                format!("task:{task_id}"),
                "task",
                task_id.as_str(),
                "cancelled",
                "",
            ),
            TaskAction::Continue | TaskAction::Defer => {
                return Ok(());
            }
        },
        _ => return Ok(()),
    };
    let summary = sanitize_summary(summary_text);
    let references = extract_references(summary_text, None);
    let references_json = serde_json::to_string(&references)?;
    // For task/assignment progress, higher causal rank reflects the latest terminal update.
    connection.execute(
        "INSERT INTO work_journal(network_id,conversation_id,entry_id,kind,ref_id,outcome,summary,references_json,rank,recorded_at_ms)
         VALUES(?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(network_id,conversation_id,entry_id) DO UPDATE SET
           outcome=excluded.outcome,
           summary=excluded.summary,
           references_json=excluded.references_json,
           rank=excluded.rank,
           recorded_at_ms=excluded.recorded_at_ms
         WHERE excluded.rank >= rank",
        params![
            network,
            conversation_id,
            entry_id,
            kind,
            ref_id,
            outcome,
            summary,
            references_json,
            rank,
            recorded_at_ms,
        ],
    )?;
    Ok(())
}

/// Rebuilds the derived `work_journal` table for a network from existing effective DAG events.
pub(crate) fn rebuild_projection(connection: &Connection, network: &str) -> Result<()> {
    connection.execute("DELETE FROM work_journal WHERE network_id=?", [network])?;
    let mut statement = connection.prepare(
        "SELECT scope, rank, created_at_ms, body FROM events
         WHERE network_id=? AND main=1 AND kind IN ('work_finished', 'workspace_commanded')
         ORDER BY rank, hash",
    )?;
    let rows = statement.query_map([network], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (scope, rank, created_at_ms, body_json) = row?;
        let Ok(body) = serde_json::from_str::<crate::model::EventBody>(&body_json) else {
            continue;
        };
        match body {
            crate::model::EventBody::WorkFinished {
                work_id,
                outcome,
                result_text,
                ..
            } => {
                let precedence = match outcome {
                    WorkOutcome::Unverified => 1,
                    _ => 0,
                };
                let finish_rank = format!("{precedence}:{rank}");
                record_work_finished(
                    connection,
                    network,
                    &scope,
                    &work_id,
                    outcome,
                    &result_text,
                    &finish_rank,
                    created_at_ms,
                )?;
            }
            crate::model::EventBody::WorkspaceCommanded { command, .. } => {
                record_workspace_command(
                    connection,
                    network,
                    &scope,
                    &command,
                    &rank,
                    created_at_ms,
                )?;
            }
            _ => {}
        }
    }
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
            "net",
            "conv",
            "w1",
            WorkOutcome::Unverified,
            "lost contact on #42",
            "1:00001",
            1_000,
        )?;
        let initial = store.work_journal("net", "conv", 10)?;
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].outcome, "unverified");
        assert_eq!(initial[0].references, vec!["#42".to_owned()]);

        // Settled / concrete outcome (precedence 0) deterministically upgrades Unverified (precedence 1).
        record_work_finished(
            &store.connection,
            "net",
            "conv",
            "w1",
            WorkOutcome::Completed,
            "Merged https://github.com/leaperone/vibeface/pull/929",
            "0:00002",
            2_000,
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
            "net",
            "conv",
            "w1",
            WorkOutcome::Unverified,
            "late unverified",
            "1:00003",
            3_000,
        )?;
        let final_entries = store.work_journal("net", "conv", 10)?;
        assert_eq!(final_entries[0].outcome, "completed");
        Ok(())
    }
}
