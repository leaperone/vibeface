use super::Store;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

const KEY_PREFIX: &str = "mailbox:";
const MAX_ACTIVE: usize = 200;
const RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_ATTEMPT_COUNT: u32 = 8;
const BACKOFF_MS: i64 = 1_000;
/// How long a delivery that no attempt got to its device stays queued. After it the entry is
/// dead: kept for `RETENTION_MS`, never sent again and no longer counted in `MAX_ACTIVE`.
const UNDELIVERED_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// What a dead delivery's trigger shows on the Node that could not send it.
pub(crate) const UNDELIVERED: &str = "一直没能送到负责这个对话的设备，已停止投递";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MailboxState {
    Queued,
    Sending,
    Unknown,
    Dead,
    Delivered,
}

impl MailboxState {
    fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Sending | Self::Unknown)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MailboxRecord {
    pub network_id: String,
    pub conversation_id: String,
    pub trigger: String,
    pub state: MailboxState,
    pub attempts: u32,
    pub queued_at_ms: i64,
    pub next_attempt_ms: i64,
    pub last_error: Option<String>,
}

fn key(network: &str, conversation: &str, trigger: &str) -> String {
    format!(
        "{KEY_PREFIX}{}",
        crate::crypto::digest(format!("{network}\0{conversation}\0{trigger}").as_bytes())
    )
}

fn mailbox_error(detail: &str) -> String {
    crate::logging::scrub(detail).chars().take(512).collect()
}

fn load_key(connection: &Connection, key: &str) -> Result<Option<MailboxRecord>> {
    let value = connection
        .query_row(
            "SELECT value FROM identity_meta WHERE key=?",
            [key],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    match value {
        Some(value) => Ok(Some(serde_json::from_str(&value)?)),
        None => Ok(None),
    }
}

fn save(connection: &Connection, record: &MailboxRecord) -> Result<()> {
    connection.execute(
        "INSERT INTO identity_meta(key,value) VALUES(?,?)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![
            key(&record.network_id, &record.conversation_id, &record.trigger),
            serde_json::to_string(record)?
        ],
    )?;
    Ok(())
}

fn records(connection: &Connection) -> Result<Vec<MailboxRecord>> {
    let mut statement = connection.prepare(
        "SELECT value FROM identity_meta WHERE key>='mailbox:' AND key<'mailbox;' ORDER BY key",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
}

fn delete(connection: &Connection, record: &MailboxRecord) -> Result<()> {
    connection.execute(
        "DELETE FROM identity_meta WHERE key=?",
        [key(
            &record.network_id,
            &record.conversation_id,
            &record.trigger,
        )],
    )?;
    Ok(())
}

fn reconcile(connection: &Connection, network: &str, now_ms: i64) -> Result<()> {
    let entries: Vec<_> = records(connection)?
        .into_iter()
        .filter(|record| record.network_id == network)
        .collect();
    for record in &entries {
        // A delivered or dead entry holds the time it ended in `next_attempt_ms`.
        if !record.state.active() && now_ms.saturating_sub(record.next_attempt_ms) >= RETENTION_MS {
            connection.execute(
                "DELETE FROM scheduler_outbox WHERE conversation_id=? AND trigger=?",
                params![record.conversation_id, record.trigger],
            )?;
            delete(connection, record)?;
        }
    }
    Ok(())
}

pub(crate) fn queue(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
    now_ms: i64,
) -> Result<MailboxRecord> {
    reconcile(connection, network, now_ms)?;
    let candidate = MailboxRecord {
        network_id: network.into(),
        conversation_id: conversation.into(),
        trigger: trigger.into(),
        state: MailboxState::Queued,
        attempts: 0,
        queued_at_ms: now_ms,
        next_attempt_ms: now_ms,
        last_error: None,
    };
    if let Some(existing) = load_key(connection, &key(network, conversation, trigger))? {
        if existing.state.active() {
            connection.execute(
                "INSERT OR IGNORE INTO scheduler_outbox(conversation_id,trigger) VALUES(?,?)",
                params![conversation, trigger],
            )?;
        }
        return Ok(existing);
    }
    let active = records(connection)?
        .into_iter()
        .filter(|record| record.network_id == network && record.state.active())
        .count();
    anyhow::ensure!(
        active < MAX_ACTIVE,
        "mailbox capacity reached; existing deliveries remain queued"
    );
    connection.execute(
        "INSERT OR IGNORE INTO scheduler_outbox(conversation_id,trigger) VALUES(?,?)",
        params![conversation, trigger],
    )?;
    save(connection, &candidate)?;
    Ok(load_key(connection, &key(network, conversation, trigger))?.unwrap_or(candidate))
}

impl Store {
    pub(crate) fn mailbox_before_attempt(
        &mut self,
        network: &str,
        conversation: &str,
        trigger: &str,
        now_ms: i64,
    ) -> Result<bool> {
        reconcile(&self.connection, network, now_ms)?;
        let candidate = MailboxRecord {
            network_id: network.into(),
            conversation_id: conversation.into(),
            trigger: trigger.into(),
            state: MailboxState::Queued,
            attempts: 0,
            queued_at_ms: now_ms,
            next_attempt_ms: now_ms,
            last_error: None,
        };
        let Some(mut record) = load_key(&self.connection, &key(network, conversation, trigger))?
        else {
            save(&self.connection, &candidate)?;
            return Ok(true);
        };
        if !record.state.active() {
            self.connection.execute(
                "DELETE FROM scheduler_outbox WHERE conversation_id=? AND trigger=?",
                params![conversation, trigger],
            )?;
            return Ok(false);
        }
        if record.next_attempt_ms > now_ms {
            return Ok(false);
        }
        record.attempts = record.attempts.saturating_add(1).min(MAX_ATTEMPT_COUNT);
        // An attempt that may have reached the device, or never reported back, keeps the entry
        // unknown through every retry; only an answer from the device settles it.
        record.state = match record.state {
            MailboxState::Sending | MailboxState::Unknown => MailboxState::Unknown,
            _ => MailboxState::Sending,
        };
        record.next_attempt_ms = now_ms;
        save(&self.connection, &record)?;
        Ok(true)
    }

    pub(crate) fn mailbox_failed(
        &mut self,
        network: &str,
        conversation: &str,
        trigger: &str,
        unknown: bool,
        detail: &str,
        now_ms: i64,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut record) = load_key(&tx, &key(network, conversation, trigger))? else {
            tx.commit()?;
            return Ok(());
        };
        record.state = if unknown || record.state == MailboxState::Unknown {
            MailboxState::Unknown
        } else {
            MailboxState::Queued
        };
        record.next_attempt_ms =
            now_ms + BACKOFF_MS * (1_i64 << record.attempts.saturating_sub(1).min(5));
        record.last_error = Some(mailbox_error(detail));
        save(&tx, &record)?;
        Ok(tx.commit()?)
    }

    pub(crate) fn mailbox_delivered(
        &mut self,
        network: &str,
        conversation: &str,
        trigger: &str,
        now_ms: i64,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(mut record) = load_key(&tx, &key(network, conversation, trigger))? {
            record.state = MailboxState::Delivered;
            record.next_attempt_ms = now_ms;
            save(&tx, &record)?;
        }
        tx.execute(
            "DELETE FROM scheduler_outbox WHERE conversation_id=? AND trigger=?",
            params![conversation, trigger],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn mailbox_rejected(
        &mut self,
        network: &str,
        conversation: &str,
        trigger: &str,
        detail: &str,
        now_ms: i64,
    ) -> Result<()> {
        let candidate = MailboxRecord {
            network_id: network.into(),
            conversation_id: conversation.into(),
            trigger: trigger.into(),
            state: MailboxState::Dead,
            attempts: 0,
            queued_at_ms: now_ms,
            next_attempt_ms: now_ms,
            last_error: None,
        };
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut record = load_key(&tx, &key(network, conversation, trigger))?.unwrap_or(candidate);
        record.state = MailboxState::Dead;
        record.next_attempt_ms = now_ms;
        record.last_error = Some(mailbox_error(detail));
        save(&tx, &record)?;
        tx.execute(
            "DELETE FROM scheduler_outbox WHERE conversation_id=? AND trigger=?",
            params![conversation, trigger],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Takes back the mark of an attempt that ended before anything was sent.
    pub(crate) fn mailbox_unsent(
        &mut self,
        network: &str,
        conversation: &str,
        trigger: &str,
    ) -> Result<()> {
        let key = key(network, conversation, trigger);
        if let Some(mut record) = load_key(&self.connection, &key)?
            && record.state == MailboxState::Sending
        {
            record.state = MailboxState::Queued;
            save(&self.connection, &record)?;
        }
        Ok(())
    }

    /// Ends a delivery that no attempt got to its device within `UNDELIVERED_MAX_AGE_MS`, and
    /// records its trigger here as ended so nothing shows it as still on its way. A delivery the
    /// device saved, or may have received, is left to its reconciliation.
    pub(crate) fn expire_undelivered(
        &mut self,
        network: &str,
        conversation: &str,
        trigger: &str,
        now_ms: i64,
    ) -> Result<Option<MailboxRecord>> {
        let key = key(network, conversation, trigger);
        let Some(mut record) = load_key(&self.connection, &key)? else {
            return Ok(None);
        };
        if record.state != MailboxState::Queued
            || now_ms.saturating_sub(record.queued_at_ms) < UNDELIVERED_MAX_AGE_MS
            || self.peer_delivery_saved(network, conversation, trigger)?
        {
            return Ok(None);
        }
        let mut tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            // The mailbox entry ends even when the trigger cannot be recorded as a job.
            let savepoint = tx.savepoint()?;
            match super::scheduler::record_undelivered_from(
                &savepoint,
                network,
                conversation,
                trigger,
                UNDELIVERED,
            ) {
                Ok(()) => savepoint.commit()?,
                Err(error) => {
                    tracing::debug!(%error, conversation_id = conversation, trigger, "dead delivery has no local job record")
                }
            }
        }
        record.state = MailboxState::Dead;
        record.next_attempt_ms = now_ms;
        save(&tx, &record)?;
        tx.execute(
            "DELETE FROM scheduler_outbox WHERE conversation_id=? AND trigger=?",
            params![conversation, trigger],
        )?;
        tx.commit()?;
        Ok(Some(record))
    }

    pub(crate) fn delivery_dead(
        &self,
        network: &str,
        conversation: &str,
        trigger: &str,
    ) -> Result<bool> {
        Ok(
            load_key(&self.connection, &key(network, conversation, trigger))?
                .is_some_and(|record| record.state == MailboxState::Dead),
        )
    }

    /// This network's dead deliveries, oldest first, for the diagnostics export.
    pub(crate) fn dead_deliveries(&self, network: &str) -> Result<Vec<MailboxRecord>> {
        let mut dead: Vec<_> = records(&self.connection)?
            .into_iter()
            .filter(|record| record.network_id == network && record.state == MailboxState::Dead)
            .collect();
        dead.sort_by_key(|record| record.queued_at_ms);
        Ok(dead)
    }

    #[cfg(test)]
    pub(crate) fn mailbox_for_test(
        &self,
        network: &str,
        conversation: &str,
        trigger: &str,
    ) -> Result<Option<MailboxRecord>> {
        load_key(&self.connection, &key(network, conversation, trigger))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_persisted_error(detail: &str, expected: &str) {
        let mut store = Store::open(":memory:").unwrap();
        for (trigger, unknown, state) in [
            ("message:failed", Some(false), MailboxState::Queued),
            ("message:unknown", Some(true), MailboxState::Unknown),
            ("message:rejected", None, MailboxState::Dead),
        ] {
            queue(&store.connection, "n", "c", trigger, 1).unwrap();
            match unknown {
                Some(unknown) => store
                    .mailbox_failed("n", "c", trigger, unknown, detail, 2)
                    .unwrap(),
                None => store
                    .mailbox_rejected("n", "c", trigger, detail, 2)
                    .unwrap(),
            }
            let record = store.mailbox_for_test("n", "c", trigger).unwrap().unwrap();
            assert_eq!(record.state, state);
            assert_eq!(record.last_error.as_deref(), Some(expected), "{trigger}");
        }
    }

    #[test]
    fn mailbox_errors_preserve_unicode_and_controls() {
        assert_persisted_error("投递失败🙂\n\t\0重试\r", "投递失败🙂\n\t\0重试\r");
    }

    #[test]
    fn mailbox_errors_limit_unicode_scalars() {
        let detail = format!("{}中🙂\n\t\0结束abcde尾部", "0123456789".repeat(50));
        assert_persisted_error(
            &detail,
            concat!(
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "中🙂\n\t\0结束abcde",
            ),
        );
    }

    #[test]
    fn mailbox_errors_scrub_bearer_credentials_before_truncation() {
        let detail = format!(
            "{}Bearer synthetic-mailbox-test-token-0123456789尾部",
            "0123456789".repeat(50)
        );
        assert_persisted_error(
            &detail,
            concat!(
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
                "Bearer [reda",
            ),
        );
    }

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE identity_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
                 CREATE TABLE scheduler_outbox(conversation_id TEXT NOT NULL,trigger TEXT NOT NULL,
                 PRIMARY KEY(conversation_id,trigger));",
            )
            .unwrap();
        connection
    }

    #[test]
    fn mailbox_state_survives_reload_and_marks_unknown_without_replaying_the_trigger() {
        let connection = connection();
        let queued = queue(&connection, "n", "c", "message:m", 1).unwrap();
        assert_eq!(queued.state, MailboxState::Queued);
        let mut record = load_key(&connection, &key("n", "c", "message:m"))
            .unwrap()
            .unwrap();
        record.state = MailboxState::Unknown;
        record.attempts = 1;
        save(&connection, &record).unwrap();
        let reopened = load_key(&connection, &key("n", "c", "message:m"))
            .unwrap()
            .unwrap();
        assert_eq!(reopened.state, MailboxState::Unknown);
        assert_eq!(reopened.attempts, 1);
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM scheduler_outbox WHERE conversation_id='c' AND trigger='message:m'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            1
        );
    }

    #[test]
    fn mailbox_reconcile_keeps_active_rows() {
        let connection = connection();
        queue(&connection, "n", "c", "message:m", 1).unwrap();
        reconcile(&connection, "n", RETENTION_MS + 1).unwrap();
        let record = records(&connection).unwrap().pop().unwrap();
        assert_eq!(record.state, MailboxState::Queued);
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM scheduler_outbox", [], |row| row
                    .get::<_, i64>(0),)
                .unwrap(),
            1
        );
    }

    #[test]
    fn mailbox_rejects_new_entries_at_capacity_without_evicting_existing() {
        let connection = connection();
        for index in 0..MAX_ACTIVE {
            queue(
                &connection,
                "n",
                "c",
                &format!("message:{index}"),
                index as i64 + 1,
            )
            .unwrap();
        }
        assert!(queue(&connection, "n", "c", "message:overflow", 999).is_err());
        assert_eq!(records(&connection).unwrap().len(), MAX_ACTIVE);
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM scheduler_outbox", [], |row| row
                    .get::<_, i64>(0),)
                .unwrap(),
            MAX_ACTIVE as i64
        );
    }

    #[test]
    fn terminal_mailbox_states_remove_outbox_without_treating_rejection_as_delivered() {
        let mut store = Store::open(":memory:").unwrap();
        queue(&store.connection, "n", "c", "message:m", 1).unwrap();
        store.mailbox_delivered("n", "c", "message:m", 2).unwrap();
        assert_eq!(
            store
                .connection
                .query_row("SELECT COUNT(*) FROM scheduler_outbox", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .mailbox_for_test("n", "c", "message:m")
                .unwrap()
                .map(|record| record.state),
            Some(MailboxState::Delivered)
        );
        queue(&store.connection, "n", "c", "message:refused", 3).unwrap();
        store
            .mailbox_rejected("n", "c", "message:refused", "stale owner epoch", 4)
            .unwrap();
        let rejected = store
            .mailbox_for_test("n", "c", "message:refused")
            .unwrap()
            .unwrap();
        assert_eq!(rejected.state, MailboxState::Dead);
        assert_eq!(rejected.last_error.as_deref(), Some("stale owner epoch"));
        assert!(store.scheduler_outbox().unwrap().is_empty());
        assert!(
            !store
                .mailbox_before_attempt("n", "c", "message:refused", 5)
                .unwrap()
        );
    }

    #[test]
    fn delivered_rows_left_by_an_older_crash_are_reconciled_before_attempt() {
        let mut store = Store::open(":memory:").unwrap();
        queue(&store.connection, "n", "c", "message:m", 1).unwrap();
        let mut delivered = load_key(&store.connection, &key("n", "c", "message:m"))
            .unwrap()
            .unwrap();
        delivered.state = MailboxState::Delivered;
        save(&store.connection, &delivered).unwrap();
        store
            .connection
            .execute(
                "INSERT OR IGNORE INTO scheduler_outbox(conversation_id,trigger) VALUES(?,?)",
                params!["c", "message:m"],
            )
            .unwrap();
        assert!(
            !store
                .mailbox_before_attempt("n", "c", "message:m", 2)
                .unwrap()
        );
        assert_eq!(
            store
                .connection
                .query_row("SELECT COUNT(*) FROM scheduler_outbox", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
    }

    #[test]
    fn a_delivery_that_never_reached_its_device_dies_at_its_maximum_age_and_frees_its_place() {
        let mut store = Store::open(":memory:").unwrap();
        for index in 0..MAX_ACTIVE {
            queue(&store.connection, "n", "c", &format!("message:{index}"), 1).unwrap();
        }
        // Tried and refused before anything was sent: still known not to have arrived.
        assert!(
            store
                .mailbox_before_attempt("n", "c", "message:0", 2)
                .unwrap()
        );
        store
            .mailbox_failed("n", "c", "message:0", false, "peer is unreachable", 3)
            .unwrap();
        assert!(
            store
                .expire_undelivered("n", "c", "message:0", UNDELIVERED_MAX_AGE_MS)
                .unwrap()
                .is_none(),
            "one millisecond short of its maximum age"
        );
        assert!(queue(&store.connection, "n", "c", "message:new", 4).is_err());
        let ended = UNDELIVERED_MAX_AGE_MS + 1;
        let dead = store
            .expire_undelivered("n", "c", "message:0", ended)
            .unwrap()
            .expect("dead");
        assert_eq!(dead.state, MailboxState::Dead);
        assert_eq!(dead.last_error.as_deref(), Some("peer is unreachable"));
        assert!(
            store
                .scheduler_outbox()
                .unwrap()
                .iter()
                .all(|entry| entry.trigger != "message:0")
        );
        assert!(
            !store
                .mailbox_before_attempt("n", "c", "message:0", ended + 1)
                .unwrap(),
            "a dead delivery is never sent again"
        );
        let job = store.scheduler_job("c", "message:0").unwrap().expect("job");
        assert_eq!(
            job.state,
            crate::scheduling::JobState::Cancelled {
                attempt: None,
                evidence: UNDELIVERED.into()
            },
            "what waited on it reads as ended"
        );
        assert_eq!(
            store
                .dead_deliveries("n")
                .unwrap()
                .iter()
                .map(|record| record.trigger.as_str())
                .collect::<Vec<_>>(),
            ["message:0"]
        );
        queue(&store.connection, "n", "c", "message:new", ended + 2).unwrap();
        // Kept for audit a full retention period after it ended, then removed.
        reconcile(&store.connection, "n", ended + RETENTION_MS - 1).unwrap();
        assert!(store.delivery_dead("n", "c", "message:0").unwrap());
        reconcile(&store.connection, "n", ended + RETENTION_MS).unwrap();
        assert!(!store.delivery_dead("n", "c", "message:0").unwrap());
    }

    #[test]
    fn a_delivery_that_may_have_been_received_is_never_given_up_and_keeps_being_retried() {
        let mut store = Store::open(":memory:").unwrap();
        let late = 10 * UNDELIVERED_MAX_AGE_MS;
        queue(&store.connection, "n", "c", "message:unknown", 1).unwrap();
        assert!(
            store
                .mailbox_before_attempt("n", "c", "message:unknown", 2)
                .unwrap()
        );
        store
            .mailbox_failed("n", "c", "message:unknown", true, "timed out", 3)
            .unwrap();
        // A later attempt that fails before sending does not make the first one known.
        assert!(
            store
                .mailbox_before_attempt("n", "c", "message:unknown", late)
                .unwrap()
        );
        store
            .mailbox_failed(
                "n",
                "c",
                "message:unknown",
                false,
                "peer is unreachable",
                late,
            )
            .unwrap();
        // An attempt interrupted in flight is unknown too once it is tried again.
        queue(&store.connection, "n", "c", "message:in-flight", 1).unwrap();
        for at in [2, 3] {
            assert!(
                store
                    .mailbox_before_attempt("n", "c", "message:in-flight", at)
                    .unwrap()
            );
        }
        store
            .mailbox_failed(
                "n",
                "c",
                "message:in-flight",
                false,
                "peer is unreachable",
                4,
            )
            .unwrap();
        for trigger in ["message:unknown", "message:in-flight"] {
            assert!(
                store
                    .expire_undelivered("n", "c", trigger, 2 * late)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                store
                    .mailbox_for_test("n", "c", trigger)
                    .unwrap()
                    .map(|record| record.state),
                Some(MailboxState::Unknown)
            );
            assert!(store.scheduler_job("c", trigger).unwrap().is_none());
            assert!(
                store
                    .mailbox_before_attempt("n", "c", trigger, 3 * late)
                    .unwrap(),
                "{trigger} is still reconciled with its device"
            );
        }
        assert_eq!(store.scheduler_outbox().unwrap().len(), 2);
        assert!(store.dead_deliveries("n").unwrap().is_empty());
    }

    #[test]
    fn an_attempt_that_ended_before_sending_leaves_the_delivery_queued() {
        let mut store = Store::open(":memory:").unwrap();
        queue(&store.connection, "n", "c", "message:m", 1).unwrap();
        assert!(
            store
                .mailbox_before_attempt("n", "c", "message:m", 2)
                .unwrap()
        );
        store.mailbox_unsent("n", "c", "message:m").unwrap();
        assert_eq!(
            store
                .mailbox_for_test("n", "c", "message:m")
                .unwrap()
                .map(|record| record.state),
            Some(MailboxState::Queued)
        );
    }

    #[test]
    fn retry_limit_keeps_the_scheduler_outbox_for_reconciliation() {
        let mut store = Store::open(":memory:").unwrap();
        queue(&store.connection, "n", "c", "message:m", 1).unwrap();
        let mut record = load_key(&store.connection, &key("n", "c", "message:m"))
            .unwrap()
            .unwrap();
        record.state = MailboxState::Sending;
        record.attempts = MAX_ATTEMPT_COUNT;
        save(&store.connection, &record).unwrap();

        store
            .mailbox_failed("n", "c", "message:m", false, "retry limit", 2)
            .unwrap();

        assert_eq!(
            store
                .mailbox_for_test("n", "c", "message:m")
                .unwrap()
                .map(|record| record.state),
            Some(MailboxState::Queued)
        );
        assert_eq!(store.scheduler_outbox().unwrap().len(), 1);
    }
}
