//! SQLite projection storage for rolling `SessionDigest` records.

use super::Store;
use crate::{
    providers::Provider,
    session_digest::{SessionDigest, SessionDigestStatus, SessionDigestUpdate, merge},
};
use anyhow::{Context as _, Result};
use rusqlite::{OptionalExtension as _, params};

const MAX_DIGESTS_PER_NETWORK: usize = 256;

fn decode_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<SessionDigest>> {
    let network_id: String = row.get("network_id")?;
    let node: String = row.get("node")?;
    let provider_raw: String = row.get("provider")?;
    let session_id: String = row.get("session_id")?;
    let conversation_id: Option<String> = row.get("conversation_id")?;
    let work_id: Option<String> = row.get("work_id")?;
    let status_raw: String = row.get("status")?;
    let goal: String = row.get("goal")?;
    let phase: String = row.get("phase")?;
    let progress_raw: String = row.get("progress")?;
    let blockers: String = row.get("blockers")?;
    let workspace_label: String = row.get("workspace_label")?;
    let source_cursor: String = row.get("source_cursor")?;
    let revision: i64 = row.get("revision")?;
    let updated_at_ms: i64 = row.get("updated_at_ms")?;

    let Ok(provider) = serde_json::from_value::<Provider>(serde_json::Value::String(provider_raw))
    else {
        return Ok(None);
    };
    let Some(status) = SessionDigestStatus::parse(&status_raw) else {
        return Ok(None);
    };
    let progress: Vec<String> = serde_json::from_str(&progress_raw).unwrap_or_default();
    Ok(Some(SessionDigest {
        network_id,
        node,
        provider,
        session_id,
        conversation_id,
        work_id,
        status,
        goal,
        phase,
        progress,
        blockers,
        workspace_label,
        source_cursor,
        revision: revision.max(1) as u64,
        updated_at_ms,
    }))
}

impl Store {
    pub(crate) fn get_session_digest(
        &self,
        network: &str,
        node: &str,
        provider: Provider,
        session_id: &str,
    ) -> Result<Option<SessionDigest>> {
        let row = self
            .connection
            .query_row(
                "SELECT network_id,node,provider,session_id,conversation_id,work_id,status,goal,phase,progress,blockers,workspace_label,source_cursor,revision,updated_at_ms
                 FROM session_digests
                 WHERE network_id=? AND node=? AND provider=? AND session_id=?",
                params![network, node, provider.name(), session_id],
                decode_row,
            )
            .optional()?
            .flatten();
        Ok(row)
    }

    pub(crate) fn upsert_session_digest(
        &self,
        network: &str,
        mut update: SessionDigestUpdate,
    ) -> Result<(SessionDigest, bool)> {
        if update.conversation_id.is_none() {
            update.conversation_id = self
                .connection
                .query_row(
                    "SELECT conversation_id FROM session_owners WHERE network_id=? AND node=? AND session_id=? AND muted=0",
                    params![network, &update.node, &update.session_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
        }
        let existing =
            self.get_session_digest(network, &update.node, update.provider, &update.session_id)?;
        let (digest, changed) = merge(existing.as_ref(), network, update);
        if existing.is_none()
            || changed
            || existing
                .as_ref()
                .is_some_and(|old| old.source_cursor != digest.source_cursor)
        {
            self.write_session_digest(&digest)?;
            self.prune_session_digests(network)?;
        }
        Ok((digest, changed))
    }

    /// Idempotently merges a peer-published digest snapshot (read-only projection; never replays
    /// side effects or downgrades a newer local revision).
    pub(crate) fn merge_remote_session_digest(&self, incoming: &SessionDigest) -> Result<bool> {
        let Some(sanitized) = incoming.clone().sanitize_remote() else {
            return Ok(false);
        };
        let existing = self.get_session_digest(
            &sanitized.network_id,
            &sanitized.node,
            sanitized.provider,
            &sanitized.session_id,
        )?;
        if let Some(current) = &existing
            && (sanitized.revision < current.revision
                || (sanitized.revision == current.revision
                    && sanitized.updated_at_ms <= current.updated_at_ms))
        {
            return Ok(false);
        }
        let mut merged = sanitized;
        if merged.conversation_id.is_none() {
            merged.conversation_id = existing
                .as_ref()
                .and_then(|item| item.conversation_id.clone())
                .or_else(|| {
                    self.connection
                        .query_row(
                            "SELECT conversation_id FROM session_owners WHERE network_id=? AND node=? AND session_id=? AND muted=0",
                            params![&merged.network_id, &merged.node, &merged.session_id],
                            |row| row.get::<_, String>(0),
                        )
                        .optional()
                        .ok()
                        .flatten()
                });
        }
        self.write_session_digest(&merged)?;
        self.prune_session_digests(&merged.network_id)?;
        Ok(true)
    }

    pub(crate) fn list_session_digests(
        &self,
        network: &str,
        conversation_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SessionDigest>> {
        let limit = limit.clamp(1, MAX_DIGESTS_PER_NETWORK) as i64;
        let mut digests = if let Some(conversation) = conversation_id {
            let mut stmt = self.connection.prepare(
                "SELECT network_id,node,provider,session_id,conversation_id,work_id,status,goal,phase,progress,blockers,workspace_label,source_cursor,revision,updated_at_ms
                 FROM session_digests
                 WHERE network_id=? AND (conversation_id=? OR conversation_id IS NULL)
                 ORDER BY updated_at_ms DESC
                 LIMIT ?",
            )?;
            let rows = stmt.query_map(params![network, conversation, limit], decode_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
        } else {
            let mut stmt = self.connection.prepare(
                "SELECT network_id,node,provider,session_id,conversation_id,work_id,status,goal,phase,progress,blockers,workspace_label,source_cursor,revision,updated_at_ms
                 FROM session_digests
                 WHERE network_id=?
                 ORDER BY updated_at_ms DESC
                 LIMIT ?",
            )?;
            let rows = stmt.query_map(params![network, limit], decode_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
        };
        digests.sort_by(|left, right| {
            left.status
                .sort_rank()
                .cmp(&right.status.sort_rank())
                .then_with(|| right.updated_at_ms.cmp(&left.updated_at_ms))
                .then_with(|| left.session_id.cmp(&right.session_id))
        });
        Ok(digests)
    }

    fn write_session_digest(&self, digest: &SessionDigest) -> Result<()> {
        let progress =
            serde_json::to_string(&digest.progress).context("encode session digest progress")?;
        self.connection.execute(
            "INSERT INTO session_digests(network_id,node,provider,session_id,conversation_id,work_id,status,goal,phase,progress,blockers,workspace_label,source_cursor,revision,updated_at_ms)
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(network_id,node,provider,session_id) DO UPDATE SET
                conversation_id=excluded.conversation_id,
                work_id=excluded.work_id,
                status=excluded.status,
                goal=excluded.goal,
                phase=excluded.phase,
                progress=excluded.progress,
                blockers=excluded.blockers,
                workspace_label=excluded.workspace_label,
                source_cursor=excluded.source_cursor,
                revision=excluded.revision,
                updated_at_ms=excluded.updated_at_ms",
            params![
                &digest.network_id,
                &digest.node,
                digest.provider.name(),
                &digest.session_id,
                &digest.conversation_id,
                &digest.work_id,
                digest.status.as_str(),
                &digest.goal,
                &digest.phase,
                progress,
                &digest.blockers,
                &digest.workspace_label,
                &digest.source_cursor,
                digest.revision as i64,
                digest.updated_at_ms,
            ],
        )?;
        Ok(())
    }

    fn prune_session_digests(&self, network: &str) -> Result<()> {
        self.connection.execute(
            "DELETE FROM session_digests
             WHERE network_id=?
               AND rowid NOT IN (
                   SELECT rowid FROM session_digests
                   WHERE network_id=?
                   ORDER BY updated_at_ms DESC
                   LIMIT ?
               )",
            params![network, network, MAX_DIGESTS_PER_NETWORK as i64],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_digest::{SessionDigestStatus, SessionDigestUpdate};

    #[test]
    fn upsert_and_remote_merge_respect_revisions_and_scope_ordering() -> Result<()> {
        let store = Store::open(":memory:")?;
        let (first, changed) = store.upsert_session_digest(
            "net-1",
            SessionDigestUpdate {
                node: "node-a".into(),
                provider: Provider::Codex,
                session_id: "sess-1".into(),
                conversation_id: Some("conv-1".into()),
                status: Some(SessionDigestStatus::Running),
                goal: Some("Implement digest".into()),
                phase: Some("Writing store".into()),
                append_progress: vec!["Created schema".into()],
                workspace_label: Some("vibeface".into()),
                updated_at_ms: 100,
                ..Default::default()
            },
        )?;
        assert!(changed);
        assert_eq!(first.revision, 1);

        let (second, changed) = store.upsert_session_digest(
            "net-1",
            SessionDigestUpdate {
                node: "node-b".into(),
                provider: Provider::Claude,
                session_id: "sess-2".into(),
                conversation_id: Some("conv-1".into()),
                status: Some(SessionDigestStatus::WaitingDecision),
                goal: Some("Run deploy check".into()),
                blockers: Some("Needs approval".into()),
                updated_at_ms: 90,
                ..Default::default()
            },
        )?;
        assert!(changed);
        assert_eq!(second.revision, 1);

        // WaitingDecision ranks ahead of Running regardless of timestamp.
        let listed = store.list_session_digests("net-1", Some("conv-1"), 10)?;
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].session_id, "sess-2");
        assert_eq!(listed[1].session_id, "sess-1");

        // Stale remote digest cannot overwrite newer local revision.
        let mut stale = first.clone();
        stale.phase = "Old phase".into();
        stale.updated_at_ms = 50;
        assert!(!store.merge_remote_session_digest(&stale)?);

        // Newer remote revision merges cleanly.
        let mut newer = first.clone();
        newer.revision = 2;
        newer.phase = "All tests green".into();
        newer.status = SessionDigestStatus::Completed;
        newer.updated_at_ms = 200;
        assert!(store.merge_remote_session_digest(&newer)?);
        let reloaded = store
            .get_session_digest("net-1", "node-a", Provider::Codex, "sess-1")?
            .expect("reloaded digest");
        assert_eq!(reloaded.revision, 2);
        assert_eq!(reloaded.status, SessionDigestStatus::Completed);
        assert_eq!(reloaded.phase, "All tests green");
        Ok(())
    }
}
