//! Private durable operations. An unknown outcome blocks its lane until reconciled.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use vibeface_bridge::platform::privatefs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    Prepared,
    Sending,
    Unknown,
    Accepted,
    Rejected,
    ClosedByUser,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationSnapshot {
    pub id: String,
    pub network_id: String,
    pub client_id: String,
    pub target_node: String,
    pub state: OperationState,
    pub sequence: Option<u64>,
    pub result: Option<Value>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Operation {
    pub snapshot: OperationSnapshot,
    pub lane: String,
    pub expected_revision: Option<u64>,
    pub bytes: Vec<u8>,
    pub reconciliation: Reconciliation,
    #[serde(default)]
    pub prerequisites: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum Reconciliation {
    Ticket { ticket_id: String },
    Settings { kind: crate::SettingsKind },
    Delivery { operation: String },
    Manual,
}

pub struct Outbox {
    db: Connection,
}

impl Outbox {
    pub fn open(dir: &Path, network_id: &str, client_id: &str) -> Result<Self> {
        privatefs::create_dir(dir)?;
        let path = dir.join("outbox.sqlite3");
        let db = Connection::open(&path)?;
        privatefs::restrict_file(&path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS operations (
               id TEXT PRIMARY KEY,
               lane TEXT NOT NULL,
               state TEXT NOT NULL,
               payload BLOB NOT NULL
             );",
        )?;
        for (key, value) in [("network_id", network_id), ("client_id", client_id)] {
            let existing: Option<String> = db
                .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
                .optional()?;
            if let Some(existing) = existing {
                ensure!(existing == value, "outbox belongs to another {key}");
            } else {
                db.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                    params![key, value],
                )?;
            }
        }
        // Any in-flight send interrupted by a crash becomes Unknown so it is never resent blindly.
        let sending: Vec<(String, Vec<u8>)> = db
            .prepare("SELECT id, payload FROM operations WHERE state='sending'")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, payload) in sending {
            let mut op: Operation = serde_json::from_slice(&payload)?;
            op.snapshot.state = OperationState::Unknown;
            db.execute(
                "UPDATE operations SET state='unknown', payload=?2 WHERE id=?1",
                params![id, serde_json::to_vec(&op)?],
            )?;
        }
        Ok(Self { db })
    }

    pub(crate) fn prepare(&mut self, operation: &Operation) -> Result<()> {
        let blocked: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM operations WHERE lane=?1 AND state IN ('sending','unknown'))",
            [&operation.lane],
            |r| r.get(0),
        )?;
        ensure!(
            !blocked,
            "lane '{}' has an unresolved operation",
            operation.lane
        );
        let state = state_str(operation.snapshot.state);
        self.db.execute(
            "INSERT INTO operations (id, lane, state, payload) VALUES (?1, ?2, ?3, ?4)",
            params![
                operation.snapshot.id,
                operation.lane,
                state,
                serde_json::to_vec(operation)?
            ],
        )?;
        Ok(())
    }

    pub(crate) fn get(&self, id: &str) -> Result<Operation> {
        let payload: Vec<u8> = self
            .db
            .query_row("SELECT payload FROM operations WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .with_context(|| format!("unknown outbox operation '{id}'"))?;
        Ok(serde_json::from_slice(&payload)?)
    }

    pub(crate) fn begin(&mut self, id: &str) -> Result<()> {
        let mut op = self.get(id)?;
        ensure!(
            op.snapshot.state == OperationState::Prepared,
            "operation '{id}' cannot begin from {:?}",
            op.snapshot.state
        );
        op.snapshot.state = OperationState::Sending;
        self.db.execute(
            "UPDATE operations SET state='sending', payload=?2 WHERE id=?1",
            params![id, serde_json::to_vec(&op)?],
        )?;
        Ok(())
    }

    pub(crate) fn finish(
        &mut self,
        id: &str,
        state: OperationState,
        result: Option<Value>,
    ) -> Result<()> {
        let mut op = self.get(id)?;
        op.snapshot.state = state;
        op.snapshot.result = result;
        self.db.execute(
            "UPDATE operations SET state=?2, payload=?3 WHERE id=?1",
            params![id, state_str(state), serde_json::to_vec(&op)?],
        )?;
        Ok(())
    }

    pub(crate) fn operations(&self) -> Result<Vec<Operation>> {
        let rows = self
            .db
            .prepare("SELECT payload FROM operations ORDER BY rowid ASC")?
            .query_map([], |r| r.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|b| Ok(serde_json::from_slice(&b)?))
            .collect()
    }

    pub fn snapshots(&self) -> Result<Vec<OperationSnapshot>> {
        Ok(self.operations()?.into_iter().map(|o| o.snapshot).collect())
    }
}

fn state_str(state: OperationState) -> &'static str {
    match state {
        OperationState::Prepared => "prepared",
        OperationState::Sending => "sending",
        OperationState::Unknown => "unknown",
        OperationState::Accepted => "accepted",
        OperationState::Rejected => "rejected",
        OperationState::ClosedByUser => "closed_by_user",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_marks_sending_as_unknown_and_blocks_lane() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vf-outbox-{}", uuid::Uuid::new_v4()));
        let mut db = Outbox::open(&dir, "net-1", "cli-1")?;
        let op = Operation {
            snapshot: OperationSnapshot {
                id: "op-1".into(),
                network_id: "net-1".into(),
                client_id: "cli-1".into(),
                target_node: "node-1".into(),
                state: OperationState::Prepared,
                sequence: Some(1),
                result: None,
            },
            lane: "tickets".into(),
            expected_revision: None,
            bytes: br#"{"method":"ticket_create"}"#.to_vec(),
            reconciliation: Reconciliation::Ticket {
                ticket_id: "tkt-1".into(),
            },
            prerequisites: vec![],
        };
        db.prepare(&op)?;
        db.begin("op-1")?;
        drop(db);

        assert!(Outbox::open(&dir, "net-2", "cli-1").is_err());
        let mut reopened = Outbox::open(&dir, "net-1", "cli-1")?;
        assert_eq!(
            reopened.get("op-1")?.snapshot.state,
            OperationState::Unknown
        );
        let mut op2 = op.clone();
        op2.snapshot.id = "op-2".into();
        assert!(reopened.prepare(&op2).is_err());
        reopened.finish("op-1", OperationState::Accepted, None)?;
        reopened.prepare(&op2)?;
        drop(reopened);
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }
}
