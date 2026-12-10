//! Private durable operations. A committed unknown outcome blocks its original write lane.
use crate::{wire::Attachment, write_gate::WriteGate};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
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
    pub attachments: Vec<Attachment>,
    pub upload_scope: Option<String>,
    pub prerequisites: Vec<String>,
    #[serde(default)]
    pub input: Option<InputExtras>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct InputExtras {
    #[serde(default)]
    pub entry_device_id: Option<String>,
    #[serde(default)]
    pub receipt: Option<Value>,
    #[serde(default)]
    pub rejected: Option<String>,
    #[serde(default)]
    pub rejection_code: Option<String>,
    #[serde(default)]
    pub release_expected_event: Option<String>,
    #[serde(default)]
    pub release_command_id: Option<String>,
    #[serde(default)]
    pub submitting: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum Reconciliation {
    Input {
        conversation_id: String,
        message_id: String,
        target: crate::wire::InputTarget,
    },
    Memory {
        conversation_id: String,
        memory_id: String,
    },
    /// The server currently exposes no authoritative receipt lookup for this command.
    Workspace,
    Signed {
        scope_id: String,
        body: Value,
        attestation: Value,
    },
    Delivery {
        intent_id: Option<String>,
        order_id: Option<String>,
        operation: String,
    },
    DeliveryBatch {
        kind: DeliveryBatchKind,
        ids: [String; 2],
        binding: Option<DeliveryBatchBinding>,
    },
    DeliveryFlush {
        budget_id: String,
        batch_id: String,
        binding: Option<crate::DeliveryBudgetBatch>,
    },
    Unanswered {
        conversation_id: String,
        message_ids: Vec<String>,
        action: crate::UnansweredAction,
    },
    StopReply {
        conversation_id: String,
        trigger: String,
    },
    StopWork {
        conversation_id: String,
        work_id: String,
    },
    Settings {
        kind: crate::SettingsKind,
    },
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum DeliveryBatchKind {
    Confirm,
    Accept,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeliveryBatchBinding {
    pub budget_id: String,
    pub provider_peer: String,
    pub payer: String,
    pub payee: String,
    pub asset: String,
    pub chain_id: String,
    pub orders: [Value; 2],
}

pub struct Outbox {
    db: Connection,
    // Fields drop in order: close SQLite before another client can obtain its lease.
    _lock: std::fs::File,
    dir: PathBuf,
    network: String,
    client: String,
}
impl Outbox {
    pub(crate) fn stored_network(dir: &Path, client: &str) -> Result<String> {
        privatefs::ensure_private(dir, "client outbox directory")?;
        let lock = privatefs::open_or_create(&dir.join("outbox.lock"))?;
        lock.try_lock()
            .context("outbox is already open in another client")?;
        let path = dir.join("outbox.sqlite3");
        privatefs::ensure_private(&path, "client outbox")?;
        drop(privatefs::open_no_follow(&path)?);
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let (network, owner): (String, String) =
            db.query_row("SELECT network,client FROM identity", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        ensure!(
            owner == client,
            "private pending data belongs to another client"
        );
        vibeface_secure::membership::validate_hash(&network)?;
        Ok(network)
    }
    pub fn open(dir: &Path, network: &str, client: &str) -> Result<Self> {
        privatefs::create_dir(dir)?;
        privatefs::ensure_private(dir, "client outbox")?;
        privatefs::create_dir(&dir.join("attachments"))?;
        let lock = privatefs::open_or_create(&dir.join("outbox.lock"))?;
        lock.try_lock()
            .context("outbox is already open in another client")?;
        let path = dir.join("outbox.sqlite3");
        if !path.exists() {
            privatefs::create_durable(&path, &[])?;
        }
        privatefs::ensure_private(&path, "client outbox database")?;
        // Open the checked file without following symlinks, before SQLite opens it.
        drop(privatefs::open_no_follow(&path)?);
        let db = Connection::open(&path)?;
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;
          CREATE TABLE IF NOT EXISTS identity(network TEXT NOT NULL, client TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS operations(id TEXT PRIMARY KEY, lane TEXT NOT NULL, state TEXT NOT NULL, payload BLOB NOT NULL);
          CREATE INDEX IF NOT EXISTS operations_lane ON operations(lane, state);
          CREATE TABLE IF NOT EXISTS lane_sequences(lane TEXT PRIMARY KEY, sequence INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS reserved_sequences(lane TEXT PRIMARY KEY, sequence INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS attachment_leases(owner TEXT NOT NULL,hash TEXT NOT NULL,PRIMARY KEY(owner,hash));
          CREATE TABLE IF NOT EXISTS verified_profiles(target TEXT PRIMARY KEY,payload BLOB NOT NULL);")?;
        let identity: Option<(String, String)> = db
            .query_row("SELECT network,client FROM identity", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        match identity {
            Some((n, c)) => ensure!(
                n == network && c == client,
                "outbox belongs to another network or client"
            ),
            None => {
                db.execute(
                    "INSERT INTO identity VALUES(?1,?2)",
                    params![network, client],
                )?;
            }
        }
        privatefs::sync_dir(dir)?;
        let outbox = Self {
            db,
            _lock: lock,
            dir: dir.to_owned(),
            network: network.into(),
            client: client.into(),
        };
        outbox.release_interrupted_claims()?;
        Ok(outbox)
    }
    /// A claim only covers local preparation: `begin` durably records `unknown` before any
    /// network I/O, and the file lock keeps other processes out. A `sending` row found at
    /// open therefore never left this device, so it returns to `prepared` instead of
    /// blocking its lane forever.
    fn release_interrupted_claims(&self) -> Result<()> {
        let ids = self
            .db
            .prepare("SELECT id FROM operations WHERE state='sending'")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            let mut op = self.get(&id)?;
            op.snapshot.state = OperationState::Prepared;
            self.save(&op, "prepared")?;
        }
        Ok(())
    }
    pub(crate) fn cache_profile(
        &self,
        profile: &crate::profile::CachedProfile,
    ) -> Result<WriteGate> {
        let mut profile = profile.clone();
        ensure!(
            profile.network_id == self.network
                && profile.client_id == self.client
                && profile.state.genesis.network_id == self.network,
            "profile cache identity mismatch"
        );
        let existing: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT payload FROM verified_profiles WHERE target=?1",
                [&profile.target_node],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing) = existing {
            let known = self.decode_profile(&profile.target_node, &existing)?;
            if known.revoked && !profile.revoked {
                let prior = known.state.project_at(known.observed_at_ms)?;
                let fresh = profile.state.project_at(profile.observed_at_ms)?;
                ensure!(
                    fresh.epoch > prior.epoch,
                    "known revocation needs an explicit newer root recovery"
                );
                fresh.client(&profile.client_id)?;
                fresh.node(&profile.target_node)?;
            }
            profile.write_gate = known.write_gate.merge(profile.write_gate);
        }
        let bytes = serde_json::to_vec(&profile)?;
        ensure!(
            bytes.len() <= 4 * 1024 * 1024,
            "profile proof exceeds cache limit"
        );
        let count: u64 =
            self.db
                .query_row("SELECT count(*) FROM verified_profiles", [], |row| {
                    row.get(0)
                })?;
        let exists: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM verified_profiles WHERE target=?1)",
            [&profile.target_node],
            |row| row.get(0),
        )?;
        ensure!(count < 64 || exists, "too many cached Node profiles");
        self.db.execute("INSERT INTO verified_profiles VALUES(?1,?2) ON CONFLICT(target) DO UPDATE SET payload=excluded.payload",params![profile.target_node,bytes])?;
        Ok(profile.write_gate)
    }
    pub(crate) fn cached_profile(&self, target: &str) -> Result<crate::profile::CachedProfile> {
        let bytes: Vec<u8> = self.db.query_row(
            "SELECT payload FROM verified_profiles WHERE target=?1",
            [target],
            |row| row.get(0),
        )?;
        self.decode_profile(target, &bytes)
    }
    fn decode_profile(&self, target: &str, bytes: &[u8]) -> Result<crate::profile::CachedProfile> {
        ensure!(
            bytes.len() <= 4 * 1024 * 1024,
            "profile cache exceeds limit"
        );
        let profile: crate::profile::CachedProfile = serde_json::from_slice(bytes)?;
        ensure!(
            profile.target_node == target
                && profile.network_id == self.network
                && profile.client_id == self.client
                && profile.state.genesis.network_id == self.network,
            "profile cache binding mismatch"
        );
        Ok(profile)
    }
    pub(crate) fn cache_write_gate(&self, target: &str, gate: WriteGate) -> Result<WriteGate> {
        let mut profile = self.cached_profile(target)?;
        profile.write_gate = profile.write_gate.merge(gate);
        self.cache_profile(&profile)
    }
    pub(crate) fn invalidate_profile(&self, target: &str) -> Result<()> {
        let mut profile = match self.cached_profile(target) {
            Ok(profile) => profile,
            Err(error)
                if error
                    .downcast_ref::<rusqlite::Error>()
                    .is_some_and(|error| matches!(error, rusqlite::Error::QueryReturnedNoRows)) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        profile.revoked = true;
        self.cache_profile(&profile).map(|_| ())
    }
    pub(crate) fn reserve_sequence(&mut self, lane: &str) -> Result<u64> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let previous:u64=tx.query_row("SELECT MAX(sequence) FROM (SELECT sequence FROM lane_sequences WHERE lane=?1 UNION ALL SELECT sequence FROM reserved_sequences WHERE lane=?1 UNION ALL SELECT 0)",[lane],|r|r.get(0))?;
        let next = previous
            .checked_add(1)
            .context("input sequence exhausted")?;
        ensure!(next <= 9_007_199_254_740_991, "input sequence exhausted");
        tx.execute("INSERT INTO reserved_sequences VALUES(?1,?2) ON CONFLICT(lane) DO UPDATE SET sequence=excluded.sequence",params![lane,next])?;
        tx.commit()?;
        Ok(next)
    }
    pub fn snapshots(&self) -> Result<Vec<OperationSnapshot>> {
        Ok(self.operations()?.into_iter().map(|o| o.snapshot).collect())
    }
    pub(crate) fn operations(&self) -> Result<Vec<Operation>> {
        let mut query = self
            .db
            .prepare("SELECT payload FROM operations ORDER BY rowid")?;
        let rows = query.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
        rows.map(|r| Ok(serde_json::from_slice(&r?)?)).collect()
    }
    pub(crate) fn find(&self, id: &str) -> Result<Option<Operation>> {
        let bytes: Option<Vec<u8>> = self
            .db
            .query_row("SELECT payload FROM operations WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        bytes
            .map(|bytes| Ok(serde_json::from_slice(&bytes)?))
            .transpose()
    }
    pub(crate) fn can_begin(&self, id: &str) -> Result<bool> {
        let operation = self.get(id)?;
        if operation.snapshot.state != OperationState::Prepared {
            return Ok(false);
        }
        let blocked:bool=self.db.query_row("SELECT EXISTS(SELECT 1 FROM operations WHERE lane=?1 AND state IN ('prepared','sending','unknown') AND rowid<(SELECT rowid FROM operations WHERE id=?2))",params![operation.lane,id],|row|row.get(0))?;
        if blocked {
            return Ok(false);
        }
        for id in &operation.prerequisites {
            if self.get(id)?.snapshot.state != OperationState::Accepted {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub(crate) fn get(&self, id: &str) -> Result<Operation> {
        let bytes: Vec<u8> =
            self.db
                .query_row("SELECT payload FROM operations WHERE id=?1", [id], |r| {
                    r.get(0)
                })?;
        Ok(serde_json::from_slice(&bytes)?)
    }
    pub(crate) fn prepare(&mut self, operation: &Operation) -> Result<OperationSnapshot> {
        ensure!(
            operation.snapshot.network_id == self.network
                && operation.snapshot.client_id == self.client,
            "operation identity mismatch"
        );
        ensure!(
            operation.bytes.len() <= 1024 * 1024,
            "operation exceeds limit"
        );
        for attachment in &operation.attachments {
            self.read_attachment(attachment)?;
        }
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing: Option<Vec<u8>> = tx
            .query_row(
                "SELECT payload FROM operations WHERE id=?1",
                [&operation.snapshot.id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(bytes) = existing {
            let old: Operation = serde_json::from_slice(&bytes)?;
            ensure!(
                old.bytes == operation.bytes
                    && old.snapshot.target_node == operation.snapshot.target_node
                    && old.prerequisites == operation.prerequisites,
                "business ID already has different request bytes, target or prerequisites"
            );
            return Ok(old.snapshot);
        }
        tx.execute("DELETE FROM operations WHERE state IN ('accepted','closed_by_user') AND rowid NOT IN (SELECT rowid FROM operations WHERE state IN ('accepted','closed_by_user') ORDER BY rowid DESC LIMIT 64) AND NOT EXISTS(SELECT 1 FROM operations pending,json_each(CAST(pending.payload AS TEXT),'$.prerequisites') dependency WHERE pending.state!='accepted' AND dependency.value=operations.id)", [])?;
        let count: u64 = tx.query_row("SELECT count(*) FROM operations", [], |r| r.get(0))?;
        ensure!(
            count < 256,
            "outbox is full; reconcile outstanding operations"
        );
        ensure!(
            operation.prerequisites.len() <= 16,
            "too many operation prerequisites"
        );
        for prerequisite in &operation.prerequisites {
            let bytes: Vec<u8> = tx.query_row(
                "SELECT payload FROM operations WHERE id=?1",
                [prerequisite],
                |row| row.get(0),
            )?;
            let prior: Operation = serde_json::from_slice(&bytes)?;
            ensure!(
                prior.snapshot.target_node == operation.snapshot.target_node,
                "prerequisite belongs to another target"
            );
        }
        if let Some(sequence) = operation.snapshot.sequence {
            ensure!(
                sequence <= 9_007_199_254_740_991,
                "sequence exceeds wire integer range"
            );
            let last: Option<u64> = tx
                .query_row(
                    "SELECT sequence FROM lane_sequences WHERE lane=?1",
                    [&operation.lane],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(
                last.is_none_or(|last| sequence > last),
                "input sequence must advance monotonically"
            );
            tx.execute("INSERT INTO lane_sequences VALUES(?1,?2) ON CONFLICT(lane) DO UPDATE SET sequence=excluded.sequence",params![operation.lane,sequence])?;
        }
        tx.execute(
            "INSERT INTO operations VALUES(?1,?2,'prepared',?3)",
            params![
                operation.snapshot.id,
                operation.lane,
                serde_json::to_vec(operation)?
            ],
        )?;
        tx.commit()?;
        Ok(operation.snapshot.clone())
    }
    /// Add verified financial binding before admission without changing a single request byte.
    pub(crate) fn bind_delivery(
        &mut self,
        id: &str,
        reconciliation: Reconciliation,
    ) -> Result<Operation> {
        let mut operation = self.get(id)?;
        ensure!(
            matches!(
                operation.snapshot.state,
                OperationState::Prepared | OperationState::Sending
            ),
            "delivery binding is immutable after admission"
        );
        match (&operation.reconciliation, &reconciliation) {
            (
                Reconciliation::DeliveryBatch {
                    kind: old_kind,
                    ids: old_ids,
                    binding: old,
                },
                Reconciliation::DeliveryBatch {
                    kind,
                    ids,
                    binding: Some(binding),
                },
            ) => {
                ensure!(
                    old_kind == kind
                        && old_ids == ids
                        && old.as_ref().is_none_or(|old| old == binding),
                    "original delivery batch identity or terms changed"
                );
            }
            (
                Reconciliation::DeliveryFlush {
                    budget_id: old_budget,
                    batch_id: old_batch,
                    binding: old,
                },
                Reconciliation::DeliveryFlush {
                    budget_id,
                    batch_id,
                    binding: Some(binding),
                },
            ) => {
                ensure!(
                    old_budget == budget_id
                        && old_batch == batch_id
                        && old.as_ref().is_none_or(|old| old == binding),
                    "original flush batch identity or terms changed"
                );
            }
            _ => anyhow::bail!("not a prepared protected delivery binding"),
        }
        operation.reconciliation = reconciliation;
        ensure!(
            self.db.execute(
                "UPDATE operations SET payload=?2 WHERE id=?1 AND state IN ('prepared','sending')",
                params![id, serde_json::to_vec(&operation)?]
            )? == 1,
            "delivery changed before binding was committed"
        );
        Ok(operation)
    }
    pub(crate) fn dismiss_rejected(&mut self, id: &str) -> Result<()> {
        let operation = self.get(id)?;
        ensure!(
            operation.snapshot.state == OperationState::Rejected,
            "only an explicitly rejected operation may be discarded"
        );
        self.db.execute(
            "DELETE FROM operations WHERE id=?1 AND state='rejected'",
            [id],
        )?;
        Ok(())
    }
    /// Persists uncertainty BEFORE crossing the network boundary. Process death cannot create a retryable write.
    pub(crate) fn begin(&mut self, id: &str) -> Result<Operation> {
        let mut op = self.get(id)?;
        if op.snapshot.state == OperationState::Prepared {
            ensure!(
                self.can_begin(id)?,
                "an earlier operation or prerequisite still needs confirmation"
            );
        }
        ensure!(
            matches!(
                op.snapshot.state,
                OperationState::Prepared | OperationState::Sending
            ),
            "operation must be reconciled before retry"
        );
        op.snapshot.state = OperationState::Unknown;
        self.save(&op, "unknown")?;
        Ok(op)
    }
    pub(crate) fn claim(&mut self, id: &str) -> Result<Operation> {
        ensure!(
            self.can_begin(id)?,
            "an earlier operation or prerequisite still needs confirmation"
        );
        let mut op = self.get(id)?;
        ensure!(
            op.snapshot.state == OperationState::Prepared,
            "operation is already claimed or needs reconciliation"
        );
        op.snapshot.state = OperationState::Sending;
        self.save(&op, "sending")?;
        Ok(op)
    }
    pub(crate) fn release_claim(&mut self, id: &str) -> Result<bool> {
        let mut op = self.get(id)?;
        if op.snapshot.state != OperationState::Sending {
            return Ok(false);
        }
        op.snapshot.state = OperationState::Prepared;
        self.save(&op, "prepared")?;
        Ok(true)
    }
    pub(crate) fn retry_saved_input(&mut self, id: &str) -> Result<Operation> {
        let mut op = self.get(id)?;
        let extras = op.input.as_ref().context("input has no durable state")?;
        ensure!(
            matches!(
                op.snapshot.state,
                OperationState::Prepared | OperationState::Rejected
            ) && extras.rejection_code.as_deref() == Some("input_not_saved")
                && extras.receipt.is_none(),
            "输入已被占用或结果已改变，不能重试"
        );
        let extras = op.input.as_mut().expect("checked above");
        extras.rejected = None;
        extras.rejection_code = None;
        extras.receipt = None;
        extras.submitting = false;
        op.snapshot.state = OperationState::Prepared;
        op.snapshot.result = None;
        self.save(&op, "prepared")?;
        Ok(op)
    }
    pub(crate) fn delete_unsubmitted_input(&mut self, id: &str) -> Result<bool> {
        let op = self.get(id)?;
        let unsubmitted = op.snapshot.state == OperationState::Prepared
            && op
                .input
                .as_ref()
                .is_none_or(|extras| extras.receipt.is_none());
        if !unsubmitted {
            return Ok(false);
        }
        Ok(self.db.execute(
            "DELETE FROM operations WHERE id=?1 AND state='prepared'",
            [id],
        )? == 1)
    }
    fn affected_prepared(&self, id: &str) -> Result<Vec<Operation>> {
        let all = self.operations()?;
        let root = all
            .iter()
            .position(|op| op.snapshot.id == id)
            .context("operation missing")?;
        let mut affected = std::collections::HashSet::from([id.to_owned()]);
        let mut lanes = std::collections::HashMap::from([(all[root].lane.clone(), root)]);
        let mut changed = true;
        while changed {
            changed = false;
            for (index, op) in all.iter().enumerate() {
                if op.snapshot.state != OperationState::Prepared
                    || affected.contains(&op.snapshot.id)
                {
                    continue;
                }
                if op
                    .prerequisites
                    .iter()
                    .any(|dependency| affected.contains(dependency))
                    || lanes.get(&op.lane).is_some_and(|prior| index > *prior)
                {
                    affected.insert(op.snapshot.id.clone());
                    lanes.entry(op.lane.clone()).or_insert(index);
                    changed = true;
                }
            }
        }
        Ok(all
            .into_iter()
            .filter(|op| affected.contains(&op.snapshot.id))
            .collect())
    }
    pub(crate) fn review_settings(&self, id: &str) -> Result<crate::SettingsReview> {
        let operation = self.get(id)?;
        let dependent_ids = self
            .affected_prepared(id)?
            .into_iter()
            .filter(|op| op.snapshot.id != id)
            .map(|op| op.snapshot.id)
            .collect();
        crate::settings::review(&operation, dependent_ids)
    }
    pub(crate) fn close_unknown_settings(
        &mut self,
        review: &crate::SettingsReview,
        note: &str,
    ) -> Result<Vec<OperationSnapshot>> {
        ensure!(
            !note.trim().is_empty() && note.len() <= 2048,
            "record what was reviewed on the original Node"
        );
        let fresh = self.review_settings(&review.operation_id)?;
        ensure!(
            fresh.fingerprint == review.fingerprint
                && fresh.kind == review.kind
                && fresh.fields == review.fields
                && fresh.has_secret_changes == review.has_secret_changes
                && fresh.network_id == review.network_id
                && fresh.client_id == review.client_id
                && fresh.target_node == review.target_node
                && fresh.dependent_ids == review.dependent_ids,
            "settings or dependent drafts changed; review the original group again"
        );
        let operations = self.affected_prepared(&review.operation_id)?;
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut closed = vec![];
        for mut operation in operations {
            operation.snapshot.state = OperationState::ClosedByUser;
            operation.snapshot.result = Some(
                serde_json::json!({"local_resolution":"closed_by_user","server_outcome":if operation.snapshot.id==review.operation_id {"unknown"}else{"not_sent"},"note":note,"reviewed_at_ms":vibeface_protocol::now_ms(),"parent_operation":review.operation_id}),
            );
            tx.execute(
                "UPDATE operations SET state='closed_by_user',payload=?2 WHERE id=?1",
                params![operation.snapshot.id, serde_json::to_vec(&operation)?],
            )?;
            closed.push(operation.snapshot);
        }
        tx.commit()?;
        Ok(closed)
    }
    pub(crate) fn observe_unknown(&mut self, id: &str, result: Value) -> Result<OperationSnapshot> {
        let mut op = self.get(id)?;
        if op.snapshot.state == OperationState::Unknown {
            op.snapshot.result = Some(result);
            self.save(&op, "unknown")?;
        }
        Ok(op.snapshot)
    }
    pub(crate) fn settle(
        &mut self,
        id: &str,
        state: OperationState,
        result: Value,
    ) -> Result<OperationSnapshot> {
        ensure!(
            matches!(state, OperationState::Accepted | OperationState::Rejected),
            "invalid settlement"
        );
        let mut op = self.get(id)?;
        if matches!(
            op.snapshot.state,
            OperationState::ClosedByUser | OperationState::Accepted | OperationState::Rejected
        ) {
            return Ok(op.snapshot);
        }
        op.snapshot.state = state;
        op.snapshot.result = Some(result);
        self.save(
            &op,
            if state == OperationState::Accepted {
                "accepted"
            } else {
                "rejected"
            },
        )?;
        Ok(op.snapshot)
    }
    fn save(&self, op: &Operation, state: &str) -> Result<()> {
        self.db.execute(
            "UPDATE operations SET state=?2,payload=?3 WHERE id=?1",
            params![op.snapshot.id, state, serde_json::to_vec(op)?],
        )?;
        Ok(())
    }
    pub(crate) fn persist(&self, op: &Operation) -> Result<()> {
        let state = match op.snapshot.state {
            OperationState::Prepared => "prepared",
            OperationState::Sending => "sending",
            OperationState::Unknown => "unknown",
            OperationState::Accepted => "accepted",
            OperationState::Rejected => "rejected",
            OperationState::ClosedByUser => "closed_by_user",
        };
        self.save(op, state)
    }
    pub(crate) fn delete_operation(&mut self, id: &str) -> Result<()> {
        ensure!(
            self.db
                .execute("DELETE FROM operations WHERE id=?1", [id])?
                == 1,
            "operation missing"
        );
        Ok(())
    }
    pub(crate) fn retain_attachments(
        &mut self,
        owner: &str,
        references: &[Attachment],
    ) -> Result<()> {
        ensure!(
            !owner.is_empty() && owner.len() <= 256,
            "invalid attachment owner"
        );
        ensure!(references.len() <= 128, "too many attachments in a draft");
        for attachment in references {
            self.read_attachment(attachment)?;
        }
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let owners: u64 = tx.query_row(
            "SELECT count(DISTINCT owner) FROM attachment_leases",
            [],
            |row| row.get(0),
        )?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM attachment_leases WHERE owner=?1)",
            [owner],
            |row| row.get(0),
        )?;
        ensure!(
            owners < 256 || exists,
            "too many retained attachment drafts"
        );
        for attachment in references {
            tx.execute(
                "INSERT OR IGNORE INTO attachment_leases VALUES(?1,?2)",
                params![owner, attachment.hash],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn release_attachments(&self, owner: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM attachment_leases WHERE owner=?1", [owner])?;
        Ok(())
    }
    pub(crate) fn attachment_owners(&self) -> Result<Vec<String>> {
        Ok(self
            .db
            .prepare("SELECT DISTINCT owner FROM attachment_leases ORDER BY owner")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Content is synced before a SQLite row may reference it. Names never become paths.
    pub fn store_attachment(&self, name: &str, data: &[u8]) -> Result<Attachment> {
        ensure!(
            !name.is_empty()
                && name.len() <= 255
                && !name
                    .chars()
                    .any(|c| c == '/' || c == '\\' || c.is_control()),
            "invalid attachment name"
        );
        ensure!(
            !data.is_empty() && data.len() <= 64 * 1024 * 1024,
            "attachment must be 1 byte to 64 MiB"
        );
        let used = std::fs::read_dir(self.dir.join("attachments"))?
            .try_fold(0u64, |sum, entry| -> Result<u64> {
                Ok(sum + entry?.metadata()?.len())
            })?;
        ensure!(
            used.saturating_add(data.len() as u64) <= 256 * 1024 * 1024,
            "outbox attachment budget exceeded"
        );
        let hash = hex::encode(Sha256::digest(data));
        let path = self.dir.join("attachments").join(&hash);
        if !path.exists() {
            privatefs::write_atomic(&path, data)?;
        }
        let attachment = Attachment {
            hash,
            size: data.len() as u64,
            name: name.into(),
        };
        self.read_attachment(&attachment)?;
        Ok(attachment)
    }
    pub fn read_attachment(&self, attachment: &Attachment) -> Result<Vec<u8>> {
        ensure!(
            attachment.hash.len() == 64 && attachment.hash.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid attachment hash"
        );
        let data = privatefs::read_private_bounded(
            &self.dir.join("attachments").join(&attachment.hash),
            64 * 1024 * 1024,
            "outbox attachment",
        )?;
        ensure!(
            data.len() as u64 == attachment.size
                && hex::encode(Sha256::digest(&data)) == attachment.hash,
            "attachment content mismatch"
        );
        Ok(data)
    }
    /// Explicit cleanup runs with the application's outbox lock held. Referenced bytes survive restart.
    pub fn collect_unreferenced(&self) -> Result<()> {
        self.collect_attachments(&[])
    }
    pub fn collect_attachments(&self, keep: &[Attachment]) -> Result<()> {
        let mut hashes: std::collections::HashSet<_> = self
            .operations()?
            .into_iter()
            .filter(|op| op.snapshot.state != OperationState::Accepted)
            .flat_map(|op| op.attachments.into_iter().map(|a| a.hash))
            .collect();
        for attachment in keep {
            self.read_attachment(attachment)?;
            hashes.insert(attachment.hash.clone());
        }
        let mut leases = self
            .db
            .prepare("SELECT DISTINCT hash FROM attachment_leases")?;
        for hash in leases.query_map([], |row| row.get::<_, String>(0))? {
            hashes.insert(hash?);
        }
        for entry in std::fs::read_dir(self.dir.join("attachments"))? {
            let entry = entry?;
            if !hashes.contains(&entry.file_name().to_string_lossy().to_string())
                && entry.file_type()?.is_file()
            {
                std::fs::remove_file(entry.path())?;
            }
        }
        privatefs::sync_dir(&self.dir.join("attachments"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cached_proof() -> Result<crate::profile::CachedProfile> {
        use vibeface_secure::{
            Identity,
            membership::{Genesis, Member, NetworkState},
        };
        let client = Identity::generate()?;
        let node = Identity::generate()?;
        let state = NetworkState::new(Genesis::create(
            &Identity::generate()?,
            Member::client(&client, "client", true)?,
            Member::node(&node, "node")?,
        )?)?;
        Ok(crate::profile::CachedProfile {
            network_id: state.genesis.network_id.clone(),
            client_id: client.device_id(),
            target_node: node.device_id(),
            state,
            observed_at_ms: vibeface_protocol::now_ms(),
            write_gate: WriteGate::Writable,
            revoked: false,
        })
    }

    #[test]
    fn cache_refreshes_and_reopen_cannot_erase_a_confirmed_fork() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-gate-cache-{}", uuid::Uuid::new_v4()));
        let proof = cached_proof()?;
        let db = Outbox::open(&dir, &proof.network_id, &proof.client_id)?;
        assert_eq!(db.cache_profile(&proof)?, WriteGate::Writable);
        assert_eq!(
            db.cache_write_gate(&proof.target_node, WriteGate::Forked)?,
            WriteGate::Forked
        );
        for stale in [
            WriteGate::Unknown,
            WriteGate::Writable,
            WriteGate::Restricted,
        ] {
            assert_eq!(
                db.cache_write_gate(&proof.target_node, stale)?,
                WriteGate::Forked
            );
            let mut refreshed = proof.clone();
            refreshed.write_gate = stale;
            assert_eq!(db.cache_profile(&refreshed)?, WriteGate::Forked);
            assert_eq!(
                db.cached_profile(&proof.target_node)?.write_gate,
                WriteGate::Forked
            );
        }
        drop(db);
        let reopened = Outbox::open(&dir, &proof.network_id, &proof.client_id)?;
        assert_eq!(
            reopened.cached_profile(&proof.target_node)?.write_gate,
            WriteGate::Forked
        );
        drop(reopened);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn corrupt_or_misbound_cached_gates_are_rejected_before_read_or_refresh() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("native-gate-corrupt-{}", uuid::Uuid::new_v4()));
        let proof = cached_proof()?;
        let db = Outbox::open(&dir, &proof.network_id, &proof.client_id)?;
        db.cache_profile(&proof)?;
        let valid = serde_json::to_value(&proof)?;
        let mut invalid = vec![b"not JSON".to_vec()];
        for value in [
            serde_json::json!(4),
            serde_json::json!(255),
            serde_json::json!(-1),
            serde_json::json!("forked"),
            Value::Null,
        ] {
            let mut bad = valid.clone();
            bad["write_gate"] = value;
            invalid.push(serde_json::to_vec(&bad)?);
        }
        for field in ["network_id", "client_id", "target_node"] {
            let mut bad = valid.clone();
            bad[field] = serde_json::json!("another identity");
            invalid.push(serde_json::to_vec(&bad)?);
        }
        let mut missing = valid.clone();
        missing.as_object_mut().unwrap().remove("write_gate");
        invalid.push(serde_json::to_vec(&missing)?);
        for bytes in invalid {
            db.db.execute(
                "UPDATE verified_profiles SET payload=?1 WHERE target=?2",
                params![bytes, proof.target_node],
            )?;
            assert!(db.cached_profile(&proof.target_node).is_err());
            assert!(
                db.cache_write_gate(&proof.target_node, WriteGate::Writable)
                    .is_err()
            );
            assert!(
                db.cache_profile(&proof).is_err(),
                "refresh must not hide damaged evidence"
            );
        }
        drop(db);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn stored_network_requires_the_outbox_lease_before_reading_sqlite() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("native-network-lease-{}", uuid::Uuid::new_v4()));
        let network = "11".repeat(32);
        let writer = Outbox::open(&dir, &network, "client-a")?;
        assert_eq!(
            Outbox::stored_network(&dir, "client-a")
                .unwrap_err()
                .to_string(),
            "outbox is already open in another client"
        );
        drop(writer);
        assert_eq!(Outbox::stored_network(&dir, "client-a")?, network);
        assert_eq!(
            Outbox::stored_network(&dir, "client-b")
                .unwrap_err()
                .to_string(),
            "private pending data belongs to another client"
        );
        let reopened = Outbox::open(&dir, &network, "client-a")?;
        assert!(reopened.snapshots()?.is_empty());
        drop(reopened);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    fn operation(id: &str) -> Operation {
        Operation {
            snapshot:OperationSnapshot {id:id.into(),network_id:"network-a".into(),client_id:"client-a".into(),target_node:"node-a".into(),state:OperationState::Prepared,sequence:Some(1),result:None},
            lane:"chat-a".into(),expected_revision:Some(7),bytes:br#"{"id":"business-1","method":"rpc","params":{"attestation":{"signature":"exact-original"}}}"#.to_vec(),
            reconciliation:Reconciliation::Manual,attachments:vec![],upload_scope:None,prerequisites:vec![],input:None,
        }
    }
    #[test]
    fn crash_keeps_original_bytes_and_blocks_the_lane_and_other_identity() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-outbox-{}", uuid::Uuid::new_v4()));
        let mut db = Outbox::open(&dir, "network-a", "client-a")?;
        let mut original = operation("business-1");
        let attachment = db.store_attachment("note.txt", b"durable attachment")?;
        original.attachments.push(attachment.clone());
        db.prepare(&original)?;
        db.begin("business-1")?;
        drop(db);
        assert!(Outbox::open(&dir, "network-b", "client-a").is_err());
        assert!(Outbox::open(&dir, "network-a", "client-b").is_err());
        let mut recovered = Outbox::open(&dir, "network-a", "client-a")?;
        assert_eq!(recovered.get("business-1")?.bytes, original.bytes);
        assert_eq!(
            recovered.get("business-1")?.snapshot.state,
            OperationState::Unknown
        );
        assert!(recovered.begin("business-1").is_err());
        assert!(recovered.prepare(&operation("business-2")).is_err());
        assert_eq!(
            recovered.read_attachment(&attachment)?,
            b"durable attachment"
        );
        let mut switched = original.clone();
        switched.snapshot.target_node = "node-b".into();
        assert!(recovered.prepare(&switched).is_err());
        recovered.collect_unreferenced()?;
        assert_eq!(
            recovered.read_attachment(&attachment)?,
            b"durable attachment"
        );
        drop(recovered);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn revise_task_operation_remains_a_durable_gate_after_reopen() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "native-revise-task-reopen-{}",
            uuid::Uuid::new_v4()
        ));
        let mut db = Outbox::open(&dir, "network-a", "client-a")?;
        let command = crate::wire::WorkspaceCommand::ReviseTask {
            task_id: "task-a".into(),
            expected_revision: 4,
            request: "修订".into(),
            expected_result: "结果".into(),
            dependencies: vec![],
        };
        let mut original = operation("revise-task-a");
        original.bytes = serde_json::to_vec(&serde_json::json!({
            "method": "rpc",
            "params": {"method": "workspace_command", "command": command}
        }))?;
        db.prepare(&original)?;
        drop(db);
        let reopened = Outbox::open(&dir, "network-a", "client-a")?;
        let stored = reopened.get("revise-task-a")?;
        let request: Value = serde_json::from_slice(&stored.bytes)?;
        let parsed: crate::wire::WorkspaceCommand =
            serde_json::from_value(request["params"]["command"].clone())?;
        assert!(
            matches!(parsed, crate::wire::WorkspaceCommand::ReviseTask { task_id, .. } if task_id == "task-a")
        );
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn memory_operation_gate_survives_outbox_reopen() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "native-memory-gate-reopen-{}",
            uuid::Uuid::new_v4()
        ));
        let mut db = Outbox::open(&dir, "network-a", "client-a")?;
        let mut original = operation("memory-op-a");
        original.reconciliation = Reconciliation::Memory {
            conversation_id: "chat-a".into(),
            memory_id: "memory-a".into(),
        };
        original.snapshot.state = OperationState::Unknown;
        db.prepare(&original)?;
        drop(db);
        let reopened = Outbox::open(&dir, "network-a", "client-a")?;
        let pending = reopened
            .operations()?
            .into_iter()
            .find(|operation| matches!(operation.reconciliation, Reconciliation::Memory { ref conversation_id, .. } if conversation_id == "chat-a"))
            .expect("memory gate survives restart");
        assert_ne!(pending.snapshot.state, OperationState::Accepted);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn concurrent_retry_claim_has_one_sender() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-claim-retry-{}", uuid::Uuid::new_v4()));
        let mut db = Outbox::open(&dir, "network-a", "client-a")?;
        let mut op = operation("retry");
        op.snapshot.state = OperationState::Rejected;
        op.input = Some(crate::outbox::InputExtras {
            rejection_code: Some("input_not_saved".into()),
            ..Default::default()
        });
        db.prepare(&op)?;
        db.retry_saved_input("retry")?;
        let claimed = db.claim("retry")?;
        assert_eq!(claimed.snapshot.state, OperationState::Sending);
        assert!(db.claim("retry").is_err());
        Ok(())
    }

    #[test]
    fn a_claim_interrupted_before_begin_is_released_on_reopen() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("native-claim-reopen-{}", uuid::Uuid::new_v4()));
        let mut db = Outbox::open(&dir, "network-a", "client-a")?;
        db.prepare(&operation("interrupted"))?;
        db.claim("interrupted")?;
        drop(db);
        let mut reopened = Outbox::open(&dir, "network-a", "client-a")?;
        assert_eq!(
            reopened.get("interrupted")?.snapshot.state,
            OperationState::Prepared
        );
        assert_eq!(
            reopened.claim("interrupted")?.snapshot.state,
            OperationState::Sending
        );
        drop(reopened);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn release_racing_with_flush_keeps_a_claimed_record() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("native-claim-release-{}", uuid::Uuid::new_v4()));
        let mut db = Outbox::open(&dir, "network-a", "client-a")?;
        db.prepare(&operation("release-race"))?;
        db.claim("release-race")?;
        assert!(!db.delete_unsubmitted_input("release-race")?);
        assert_eq!(
            db.get("release-race")?.snapshot.state,
            OperationState::Sending
        );
        Ok(())
    }

    #[test]
    fn flush_never_resends_claimed_or_unknown_operations() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-claim-flush-{}", uuid::Uuid::new_v4()));
        let mut db = Outbox::open(&dir, "network-a", "client-a")?;
        db.prepare(&operation("flush-race"))?;
        db.claim("flush-race")?;
        assert!(!db.can_begin("flush-race")?);
        db.begin("flush-race")?;
        assert!(!db.can_begin("flush-race")?);
        Ok(())
    }
    #[test]
    fn content_commits_before_reference_and_unreferenced_files_are_collected() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-attachments-{}", uuid::Uuid::new_v4()));
        let mut db = Outbox::open(&dir, "network-a", "client-a")?;
        assert!(db.store_attachment("../escape", b"x").is_err());
        let lost = db.store_attachment("orphan.txt", b"orphan")?;
        db.collect_unreferenced()?;
        assert!(db.read_attachment(&lost).is_err());
        let mut op = operation("missing-bytes");
        op.attachments.push(lost);
        assert!(db.prepare(&op).is_err());
        assert!(db.snapshots()?.is_empty());
        assert!(Outbox::open(&dir, "network-a", "client-a").is_err());
        drop(db);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}

#[cfg(test)]
mod lease_tests {
    use super::*;
    #[test]
    fn draft_lease_survives_a_crash_before_the_ui_sidecar_or_outbox_reference() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("native-draft-lease-{}", uuid::Uuid::new_v4()));
        let mut db = Outbox::open(&dir, "network", "client")?;
        let file = db.store_attachment("draft.txt", b"must survive")?;
        let orphan = db.store_attachment("orphan.txt", b"not referenced")?;
        db.retain_attachments("message-draft", std::slice::from_ref(&file))?;
        drop(db);
        let db = Outbox::open(&dir, "network", "client")?;
        db.collect_attachments(&[])?;
        assert_eq!(db.read_attachment(&file)?, b"must survive");
        assert!(db.read_attachment(&orphan).is_err());
        assert_eq!(db.attachment_owners()?, vec!["message-draft"]);
        db.release_attachments("message-draft")?;
        db.collect_attachments(&[])?;
        assert!(db.read_attachment(&file).is_err());
        drop(db);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
