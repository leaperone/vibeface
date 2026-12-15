//! One SQLite store per Node. Business events form one signed log per device; projections are
//! updated incrementally as each effective event is stored, and rebuilt from the effective
//! events when governance or fork evidence changes which events count.
use crate::{
    crypto::{LocalIdentity, digest},
    identity::{AuthorizationView, Member, NetworkState},
    model::*,
};
use anyhow::{Context as _, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use vibeface_bridge::platform::privatefs;

pub(crate) mod actor;
pub use actor::StoreActor;
pub(crate) mod admission;
mod attachment_scope;
pub(crate) mod bot_settings;
pub(crate) mod bots;
mod client_receipts;
pub(crate) mod conversation_history;
pub(crate) mod conversation_sections;
pub(crate) mod conversation_settings_history;
mod conversation_settings_projection;
mod history_page_collector;
mod log;
pub(crate) mod mailbox;
mod notification_visibility;
pub(crate) mod questions;
mod reduce;
pub(crate) mod scheduler;
pub(crate) mod scheduler_history;
pub(crate) mod scope_projection;
pub(crate) mod session_digests;
mod sync;
pub(crate) mod triage;
pub(crate) mod work_journal;
pub use sync::{MAX_PULL_BYTES, MAX_PULL_EVENTS};
mod schema_guard;
#[cfg(test)]
mod test_metrics;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
pub(crate) mod work;
pub(crate) mod work_question;
pub(crate) mod workspace;

const INITIAL_SCHEMA: &str = include_str!("../migrations/1_initial.sql");
pub const SCHEMA_VERSION: u32 = crate::config::DATA_EPOCH;

pub use vibeface_protocol::WriteState;

/// One ingested batch: each envelope's status, the events it stored on their authors' main
/// chains (an event that waited for an ancestor is stored with that ancestor), and whether it
/// changed which events count and so rebuilt the projections.
pub struct Ingested {
    pub statuses: Vec<IngestStatus>,
    pub stored: Vec<HashedEvent>,
    pub rebuilt: bool,
}

static NEXT_STORE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct Store {
    pub(crate) connection: Connection,
    pub(crate) store_id: u64,
    dispatch_changes: Option<Arc<std::sync::atomic::AtomicI64>>,
    synced_dispatches: std::cell::RefCell<Option<work::SyncedDispatches>>,
    blob_dir: PathBuf,
    process_lock: Option<Arc<std::fs::File>>,
}

impl Store {
    pub(crate) fn snapshot_stamp(&self) -> Result<Option<(u64, i64, i64, i64)>> {
        if !self.connection.is_autocommit() {
            return Ok(None);
        }
        let data_version: i64 =
            self.connection
                .pragma_query_value(None, "data_version", |row| row.get(0))?;
        let schema_version: i64 =
            self.connection
                .pragma_query_value(None, "schema_version", |row| row.get(0))?;
        Ok(Some((
            self.store_id,
            data_version,
            schema_version,
            self.connection.total_changes() as i64,
        )))
    }
}

pub(crate) struct HistoryFilter<'a> {
    pub kinds: &'a [String],
    pub author: Option<&'a str>,
    pub keyword: Option<&'a str>,
}

pub(crate) fn network_from(connection: &Connection) -> Result<Option<NetworkId>> {
    let mut statement = connection.prepare("SELECT network_id FROM networks LIMIT 2")?;
    let mut rows = statement.query([])?;
    let network = rows.next()?.map(|row| row.get(0)).transpose()?;
    ensure!(
        rows.next()?.is_none(),
        "Node has more than one personal network"
    );
    Ok(network)
}

/// Merges `state` into the stored history. Returns whether the projections were rebuilt.
///
/// A recovery takes effect with time alone, and a late veto can put the earlier directory back, so
/// this also rebuilds whenever the same history now has another recovery key in effect; that voids
/// every invite and join request. Nothing here is refused for undoing a recovery: the directory in
/// effect is a function of the signed history and the wall clock, and the rebuild follows it.
pub(crate) fn install_trust_bundle_in(
    connection: &Connection,
    network_id: &str,
    state: &NetworkState,
) -> Result<bool> {
    ensure!(
        state.genesis.network_id == network_id,
        "membership belongs to another personal network"
    );
    ensure!(
        network_from(connection)?.is_none_or(|installed| installed == network_id),
        "Node already belongs to another personal network"
    );
    state.project()?;
    let previous: Option<String> = connection
        .query_row(
            "SELECT bundle FROM networks WHERE network_id=?",
            [network_id],
            |r| r.get(0),
        )
        .optional()?;
    let merged = match &previous {
        Some(previous) => serde_json::from_str::<NetworkState>(previous)?.merge(state)?,
        None => state.clone(),
    };
    let encoded = serde_json::to_string(&merged)?;
    let view = merged.project()?;
    let changed = previous.as_ref() != Some(&encoded);
    let flipped = recovery_since_ms(connection, &view.recovery_key)?.is_none();
    if !changed && !flipped {
        return Ok(false);
    }
    if changed {
        connection.execute("INSERT INTO networks(network_id,bundle) VALUES(?,?) ON CONFLICT(network_id) DO UPDATE SET bundle=excluded.bundle",params![network_id,encoded])?;
    }
    if flipped {
        connection.execute(
            "INSERT INTO identity_meta(key,value) VALUES('recovery_since',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [format!("{}:{}", view.recovery_key, crate::clock::now_ms())],
        )?;
        connection.execute("DELETE FROM invites", [])?;
    }
    log::recompute(connection, &view)
}

/// The recovery key this Node last saw in effect, and since when. Shown only, never a reason to
/// refuse a history.
fn recovery_since(connection: &Connection) -> Result<Option<(String, i64)>> {
    let value: Option<String> = connection
        .query_row(
            "SELECT value FROM identity_meta WHERE key='recovery_since'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(value
        .as_deref()
        .and_then(|value| value.split_once(':'))
        .and_then(|(key, ms)| Some((key.to_owned(), ms.parse().ok()?))))
}

/// When this Node first saw `recovery_key`; signed records carry no time of their own.
pub(crate) fn recovery_since_ms(
    connection: &Connection,
    recovery_key: &str,
) -> Result<Option<i64>> {
    Ok(recovery_since(connection)?
        .filter(|(key, _)| key == recovery_key)
        .map(|(_, ms)| ms))
}

/// Total order shared by prompts and UI: a Kahn sort of the DAG with ties broken by
/// `(created_at_ms, hash)`. Lamport clocks make it a plain string comparison.
pub(crate) fn rank(lamport: u64, created_at_ms: i64, hash: &str) -> String {
    format!("{lamport:020}:{created_at_ms:020}:{hash}")
}

/// The author's `created_at_ms` inside a `rank`.
fn rank_time(rank: &str) -> Option<i64> {
    rank.split(':').nth(1)?.parse().ok()
}

/// When a work's target took it and when that target reported its result, both by the target's clock.
/// A result it did not report, the user's settlement or another Node's unknown, gives no end.
pub(crate) fn work_times(
    dispatch_rank: &str,
    finish_rank: Option<&str>,
    reported: bool,
) -> (Option<i64>, Option<i64>) {
    let finished = finish_rank
        .filter(|_| reported)
        // `finish_rank` leads with its precedence.
        .and_then(|rank| rank.split_once(':'))
        .and_then(|(_, rank)| rank_time(rank));
    (rank_time(dispatch_rank), finished)
}

/// What a client names to change a projected row: the start of the hash of the event that last
/// set it, which ends the row's rank (or is the event's hash). Any change gives a new version.
pub(crate) fn version(rank: &str) -> String {
    rank.rsplit(':')
        .next()
        .unwrap_or(rank)
        .chars()
        .take(16)
        .collect()
}

pub(crate) fn private_file_connection(path: &Path) -> Result<Connection> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("database requires a private directory")?;
    if !parent.exists() {
        crate::config::private_dir(parent)?;
    }
    let metadata = std::fs::symlink_metadata(parent)?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "database directory must not be a link"
    );
    privatefs::ensure_private(parent, "the database directory")?;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            privatefs::is_plain_file(&metadata),
            "database must be a regular file"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            privatefs::create_new(path)?;
        }
        Err(error) => return Err(error.into()),
    }
    privatefs::restrict_file(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let name = PathBuf::from(name);
        match std::fs::symlink_metadata(&name) {
            Ok(metadata) => {
                ensure!(
                    privatefs::is_plain_file(&metadata),
                    "database sidecar must be a regular file"
                );
                privatefs::restrict_file(&name)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Connection::open_with_flags(
        path.canonicalize()?,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

fn blob_dir_for(path: &Path) -> PathBuf {
    if path == Path::new(":memory:") {
        std::env::temp_dir().join(format!("vibeface-blobs-{}", uuid::Uuid::new_v4()))
    } else {
        path.parent().unwrap_or(Path::new(".")).join("blobs")
    }
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut connection = if path == Path::new(":memory:") {
            Connection::open_in_memory()?
        } else {
            private_file_connection(path)?
        };
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: u32 = connection.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 => {
                let objects: i64 = connection.query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                    [],
                    |r| r.get(0),
                )?;
                ensure!(objects == 0, "unversioned database is not supported");
                connection.execute_batch(&format!(
                    "BEGIN IMMEDIATE;{INITIAL_SCHEMA}PRAGMA user_version = {SCHEMA_VERSION};COMMIT;"
                ))?;
            }
            SCHEMA_VERSION => {
                // A database from an older build gets the whitelisted additive objects (see
                // `schema_guard::repair_additive_drift`); everything else is validated as before.
                let repaired = if path == Path::new(":memory:") {
                    None
                } else {
                    schema_guard::repair_additive_drift(&mut connection, path)?
                };
                let installed = schema_guard::install_derived_objects(&connection);
                if let Some(backup) = &repaired {
                    // The repair is committed already; say where the way back is.
                    installed.with_context(|| {
                        format!(
                            "the additive schema repair was committed but installing derived objects failed; the pre-repair backup is {}",
                            backup.display()
                        )
                    })?;
                } else {
                    installed?;
                }
                if let Some(backup) = repaired {
                    schema_guard::validate_application_schema(&connection).with_context(|| {
                        format!(
                            "schema is invalid after the additive repair; restore {} to roll back",
                            backup.display()
                        )
                    })?;
                    tracing::info!(
                        event = "store.schema_repair.validated",
                        backup = %backup.display(),
                        "schema fully revalidated after the additive repair"
                    );
                }
            }
            _ => bail!(
                "unsupported database schema version {version}; initialize a fresh Node data directory"
            ),
        }
        let store = Self {
            connection,
            store_id: NEXT_STORE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            dispatch_changes: None,
            synced_dispatches: Default::default(),
            blob_dir: blob_dir_for(path),
            process_lock: None,
        };
        if let Some(network) = store.network()? {
            membership_view_from(&store.connection, &network)?;
        }
        store.connection.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;
            CREATE TEMP TABLE write_gate(state TEXT NOT NULL); INSERT INTO write_gate VALUES('writable');",
        )?;
        Ok(store)
    }
    #[cfg(test)]
    pub fn install_trust_bundle(&mut self, network_id: &str, state: &NetworkState) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = install_trust_bundle_in(&tx, network_id, state)?;
        tx.commit()?;
        Ok(changed)
    }
    pub fn open_readonly(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let metadata = std::fs::symlink_metadata(path)?;
        ensure!(
            privatefs::is_plain_file(&metadata),
            "database must be a regular file"
        );
        let connection = Connection::open_with_flags(
            path.canonicalize()?,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure!(
            version == SCHEMA_VERSION,
            "unsupported database schema version {version}"
        );
        schema_guard::validate_readonly_schema(&connection)?;
        network_from(&connection)?;
        Ok(Self {
            connection,
            store_id: NEXT_STORE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            dispatch_changes: None,
            synced_dispatches: Default::default(),
            blob_dir: blob_dir_for(path),
            process_lock: None,
        })
    }
    pub fn trust_bundle(&self, network_id: &str) -> Result<Option<NetworkState>> {
        optional_json(
            self.connection
                .query_row(
                    "SELECT bundle FROM networks WHERE network_id=?",
                    [network_id],
                    |r| r.get(0),
                )
                .optional()?,
        )
    }
    /// The member record of a current, unrevoked Node.
    pub fn authorize_node(&self, network_id: &str, device_id: &str) -> Result<Member> {
        authorize_node_from(&self.connection, network_id, device_id)
    }
    /// Stores each event or rejects invalid input; database and internal errors roll back the batch.
    /// Signatures are verified here, once; stored events are trusted afterwards.
    pub fn ingest_events(
        &mut self,
        network_id: &str,
        envelopes: &[SignedEvent],
    ) -> Result<Ingested> {
        self.ingest_events_with_seen_at(network_id, envelopes, crate::clock::now_ms())
    }

    #[cfg(test)]
    pub(crate) fn ingest_events_at(
        &mut self,
        network_id: &str,
        envelopes: &[SignedEvent],
        seen_at_ms: i64,
    ) -> Result<Ingested> {
        self.ingest_events_with_seen_at(network_id, envelopes, seen_at_ms)
    }

    fn ingest_events_with_seen_at(
        &mut self,
        network_id: &str,
        envelopes: &[SignedEvent],
        seen_at_ms: i64,
    ) -> Result<Ingested> {
        ensure!(envelopes.len() <= 1024, "event batch is too large");
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let view = membership_from(&tx, network_id)?;
        let mut placed = log::Placed::default();
        let mut ws_batch = workspace::WorkspaceBatchGuard::begin(network_id);
        let statuses = envelopes
            .iter()
            .map(|envelope| log::ingest_from(&tx, &view, envelope, seen_at_ms, &mut placed))
            .collect::<Result<Vec<_>>>()?;
        ws_batch.flush(&tx)?;
        drop(ws_batch);
        let rebuilt = placed.stale && log::recompute(&tx, &view)?;
        tx.commit()?;
        Ok(Ingested {
            statuses,
            stored: placed.stored,
            rebuilt,
        })
    }

    pub fn append_event(
        &mut self,
        identity: &LocalIdentity,
        network_id: &str,
        scope_id: &str,
        body: EventBody,
        blobs: Vec<BlobRef>,
        created_at_ms: i64,
    ) -> Result<SignedEvent> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let envelope = log::append_from(
            &tx,
            &self.blob_dir,
            identity,
            network_id,
            scope_id,
            body,
            blobs,
            created_at_ms,
        )?;
        tx.commit()?;
        Ok(envelope)
    }

    /// Creates a conversation scheduled by the Node the user signed for.
    pub fn create_conversation(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        scope: &str,
        title: &str,
        owner: FirstOwner,
        created_at_ms: i64,
    ) -> Result<Conversation> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(existing) = conversation_from(&tx, network, scope)? {
            ensure!(existing.title == title, "conversation ID already exists");
            return Ok(existing);
        }
        ensure!(
            !log::scope_has_events(&tx, network, scope)?,
            "conversation ID already exists"
        );
        create_conversation_from(
            &tx,
            &self.blob_dir,
            identity,
            network,
            scope,
            title,
            owner,
            created_at_ms,
        )?;
        let conversation =
            conversation_from(&tx, network, scope)?.context("conversation missing")?;
        tx.commit()?;
        Ok(conversation)
    }

    pub fn event(&self, network_id: &str, hash: &str) -> Result<Option<SignedEvent>> {
        optional_json(
            self.connection
                .query_row(
                    "SELECT envelope FROM events WHERE network_id=? AND hash=?",
                    params![network_id, hash],
                    |r| r.get(0),
                )
                .optional()?,
        )
    }

    /// `{author: max_seq}` of stored events: every stored event's dependencies are stored too.
    pub fn version_vector(&self, network_id: &str) -> Result<VersionVector> {
        log::version_vector_from(&self.connection, network_id)
    }

    /// What a turn's prompt reads at the job's basis: the events after the newest checkpoint, or
    /// after what the resumed session `resumed` has seen, plus the trigger and the question it
    /// answers wherever they sit. Covered history stays on disk.
    pub(crate) fn turn_history(
        &self,
        network_id: &str,
        scope_id: &str,
        job: &crate::scheduling::SchedulerJob,
        resumed: Option<(&VersionVector, &str)>,
    ) -> Result<crate::scheduler::TurnHistory> {
        let basis = Some(&job.basis);
        let connection = &self.connection;
        let (checkpoint, since) = match resumed {
            Some((covers, _)) => (None, covers.clone()),
            None if job.scope == crate::scheduling::SessionScope::Main => {
                match latest_checkpoint_from(connection, network_id, scope_id, basis)? {
                    Some((covers, body)) => (Some(body), covers),
                    None => (None, VersionVector::new()),
                }
            }
            None => (None, VersionVector::new()),
        };
        let mut recent = context_after(connection, network_id, scope_id, basis, &since)?;
        recent.events = recent
            .events
            .into_iter()
            .filter_map(|event| {
                match scheduler::event_in_session_scope_from(
                    connection,
                    network_id,
                    scope_id,
                    &job.scope,
                    &event.event,
                ) {
                    Ok(true) => Some(Ok(event)),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                }
            })
            .collect::<Result<_>>()?;
        let trigger = if crate::scheduling::Trigger::tag_of(&job.trigger)
            == Some(crate::scheduling::TriggerTag::Assignment)
        {
            match crate::scheduling::Trigger::decode(&job.trigger) {
                Ok(crate::scheduling::Trigger::Assignment(assignment_id)) => {
                    self.workspace_assignment(network_id, assignment_id)?
                }
                _ => None,
            }
            .map(|assignment| {
                Ok::<HashedEvent, anyhow::Error>(HashedEvent {
                    hash: assignment.event_hash.clone(),
                    event: log::event_from(connection, network_id, &assignment.event_hash)?
                        .context("assignment event missing")?,
                })
            })
            .transpose()?
        } else if let Ok(crate::scheduling::Trigger::Message(message_id)) =
            crate::scheduling::Trigger::decode(&job.trigger)
        {
            message_from(connection, network_id, scope_id, message_id)?
                .map(|message| {
                    Ok::<HashedEvent, anyhow::Error>(HashedEvent {
                        hash: message.event_hash.clone(),
                        event: log::event_from(connection, network_id, &message.event_hash)?
                            .context("input event missing")?,
                    })
                })
                .transpose()?
        } else {
            match crate::scheduler::trigger_event_key(&job.trigger) {
                Some((kind, subject)) => event_about_from(
                    connection, network_id, scope_id, kind, subject,
                )?
                .filter(|event| {
                    !matches!(
                        event.event.body,
                        EventBody::MessagePosted {
                            role: Role::Assistant,
                            ..
                        }
                    )
                }),
                None => None,
            }
        };
        let question = match trigger.as_ref().map(|event| &event.event.body) {
            Some(EventBody::MessagePosted {
                answers: Some(question),
                ..
            }) => event_about_from(connection, network_id, scope_id, "question_asked", question)?
                .map(|event| event.event.body),
            // A reply to a message this bot sent: that message is stored in the replying bot's
            // conversation, and only one this bot wrote there is shown as its own.
            Some(EventBody::BotMessaged {
                from,
                reply_to: Some(original),
                ..
            }) => message_from(connection, network_id, &from.conversation_id, original)?
                .filter(|message| {
                    message.role == Role::Bot
                        && message
                            .sender
                            .as_ref()
                            .is_some_and(|sender| sender.conversation_id == scope_id)
                })
                .map(|message| log::event_from(connection, network_id, &message.event_hash))
                .transpose()?
                .flatten()
                .map(|event| event.body),
            _ => None,
        };
        let task_context =
            if let crate::scheduling::SessionScope::WorkspaceTask { task_id } = &job.scope {
                let task = self
                    .workspace_task(network_id, task_id)?
                    .context("task not found")?;
                let assignment = if crate::scheduling::Trigger::tag_of(&job.trigger)
                    == Some(crate::scheduling::TriggerTag::Assignment)
                {
                    match crate::scheduling::Trigger::decode(&job.trigger) {
                        Ok(crate::scheduling::Trigger::Assignment(id)) => {
                            self.workspace_assignment(network_id, id)?
                        }
                        _ => None,
                    }
                } else {
                    task.current_assignment
                        .as_ref()
                        .map(|id| self.workspace_assignment(network_id, id))
                        .transpose()?
                        .flatten()
                };
                Some(serde_json::json!({"task":task,"assignment":assignment}))
            } else {
                None
            };
        let mut quoted = std::collections::BTreeMap::new();
        for event in recent.events.iter().chain(&trigger) {
            if let EventBody::InputPosted {
                quotes: Some(quotes),
                ..
            } = &event.event.body
                && !quoted.contains_key(quotes)
                && let Some(row) = quoted_for_turn(connection, network_id, scope_id, quotes)?
            {
                quoted.insert(quotes.clone(), row);
            }
        }
        Ok(crate::scheduler::TurnHistory {
            task_context,
            effective_input: self.queued_workspace_input(network_id, &job.reply_to)?,
            recent,
            since,
            checkpoint,
            trigger,
            question,
            resumed_by: resumed.map(|(_, node)| node.to_owned()),
            parked_at: None,
            pending_blobs: Default::default(),
            quoted,
        })
    }

    /// The effective event at `author`/`seq` in this conversation.
    pub(crate) fn scope_event(
        &self,
        network_id: &str,
        scope_id: &str,
        author: &str,
        seq: u64,
    ) -> Result<Option<HashedEvent>> {
        self.connection
            .query_row(
                "SELECT hash,envelope FROM events WHERE network_id=? AND scope_id=? AND author=? AND seq=? AND effective=1 LIMIT 1",
                params![network_id, scope_id, author, seq],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
            .map(|(hash, envelope)| {
                let envelope: SignedEvent = serde_json::from_str(&envelope)?;
                Ok(HashedEvent {
                    hash,
                    event: serde_json::from_str(&envelope.canonical_body)?,
                })
            })
            .transpose()
    }

    /// Up to `limit` effective events of the conversation within `basis`, of `kinds` when any are
    /// given, next to the event `at` names by author and seq: before it newest first, or after it
    /// oldest first. Without `at`, the newest. The flag says more follow in that direction.
    #[cfg(test)]
    pub(crate) fn history_page(
        &self,
        network_id: &str,
        scope_id: &str,
        basis: &VersionVector,
        at: Option<(&str, u64, bool)>,
        kinds: &[String],
        limit: usize,
    ) -> Result<(Vec<HashedEvent>, bool)> {
        self.search_history_page(
            network_id,
            scope_id,
            basis,
            at,
            HistoryFilter {
                kinds,
                author: None,
                keyword: None,
            },
            limit,
        )
    }

    pub(crate) fn search_history_page(
        &self,
        network_id: &str,
        scope_id: &str,
        basis: &VersionVector,
        at: Option<(&str, u64, bool)>,
        filter: HistoryFilter<'_>,
        limit: usize,
    ) -> Result<(Vec<HashedEvent>, bool)> {
        use rusqlite::types::Value as Sql;
        ensure!((1..=100).contains(&limit), "history limit must be 1-100");
        ensure!(
            filter
                .keyword
                .is_none_or(|keyword| !keyword.is_empty() && keyword.len() <= 256),
            "keyword must contain 1-256 bytes"
        );
        let mut sql = String::from(
            "SELECT author,seq,hash,envelope FROM events WHERE network_id=? AND scope_id=? AND effective=1
             AND seq<=COALESCE((SELECT value FROM json_each(?) WHERE key=events.author),0)",
        );
        let mut values = vec![
            Sql::from(network_id.to_owned()),
            Sql::from(scope_id.to_owned()),
            Sql::from(serde_json::to_string(basis)?),
        ];
        let after = at.is_some_and(|(_, _, after)| after);
        if let Some((author, seq, _)) = at {
            let (lamport, created, hash): (i64, i64, String) = self
                .connection
                .query_row(
                    "SELECT lamport,created_at_ms,hash FROM events WHERE network_id=? AND scope_id=? AND author=? AND seq=? AND effective=1 LIMIT 1",
                    params![network_id, scope_id, author, seq],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .context("no event with this author and seq in this conversation")?;
            sql.push_str(if after {
                " AND (lamport,created_at_ms,hash)>(?,?,?)"
            } else {
                " AND (lamport,created_at_ms,hash)<(?,?,?)"
            });
            values.extend([Sql::from(lamport), Sql::from(created), Sql::from(hash)]);
        }
        if !filter.kinds.is_empty() {
            sql.push_str(&format!(
                " AND kind IN ({})",
                vec!["?"; filter.kinds.len()].join(",")
            ));
            values.extend(filter.kinds.iter().cloned().map(Sql::from));
        }
        if let Some(author) = filter.author {
            sql.push_str(" AND author=?");
            values.push(Sql::from(author.to_owned()));
        }
        if let Some(keyword) = filter.keyword {
            let body = "json_extract(json_extract(events.envelope,'$.canonical_body'),'$.body')";
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM json_tree(CASE events.kind
                    WHEN 'bot_created' THEN json_object('type','bot_configuration',
                        'name',json_extract({body},'$.name'),
                        'instructions',json_extract({body},'$.instructions'),
                        'project',json_extract({body},'$.project'))
                    ELSE json_remove({body},'$.attestation') END) AS visible
                    WHERE visible.type='text' AND instr(lower(visible.atom),lower(?))>0)"
            ));
            values.push(Sql::from(keyword.to_owned()));
        }
        sql.push_str(if after {
            " ORDER BY lamport,created_at_ms,hash"
        } else {
            " ORDER BY lamport DESC,created_at_ms DESC,hash DESC"
        });
        sql.push_str(" LIMIT ?");
        values.push(Sql::from((limit + 1) as i64));
        let mut statement = self.connection.prepare(&sql)?;
        let mut rows = statement.query(rusqlite::params_from_iter(values))?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            if events.len() == limit {
                return Ok((events, true));
            }
            let envelope: SignedEvent = serde_json::from_str(&row.get::<_, String>(3)?)?;
            events.push(HashedEvent {
                hash: row.get(2)?,
                event: serde_json::from_str(&envelope.canonical_body)?,
            });
        }
        Ok((events, false))
    }

    fn blob_path(&self, hash: &str) -> Result<PathBuf> {
        ensure!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid blob hash"
        );
        Ok(self.blob_dir.join("sha256").join(&hash[..2]).join(hash))
    }

    pub fn has_blob(&self, blob: &BlobRef) -> Result<bool> {
        Ok(log::blob_file_matches(&self.blob_path(&blob.hash)?, blob))
    }

    pub(crate) fn verified_blob_path(
        &self,
        network: &str,
        scope: &str,
        attachment: &Attachment,
    ) -> Result<(PathBuf, Vec<u8>)> {
        let (blob, bytes) = self.read_blob(network, scope, &attachment.hash)?;
        ensure!(blob == attachment.blob(), "attachment metadata mismatch");
        Ok((self.blob_path(&attachment.hash)?.canonicalize()?, bytes))
    }

    pub(crate) fn verified_input_attachment(
        &self,
        network: &str,
        conversation: &str,
        message_id: &str,
        attachment: &Attachment,
    ) -> Result<(PathBuf, Vec<u8>)> {
        let source = self
            .input_attachment_source(network, message_id)?
            .context("signed input missing")?;
        ensure!(
            source.input.conversation_id == conversation
                && source.input.input.attachments.contains(attachment),
            "attachment is outside the signed input"
        );
        self.verified_blob_path(network, conversation, attachment)
    }

    /// Test fixture that stores a whole attachment at once; production writes go through
    /// `partial_blob_file` and `blob_file`.
    #[cfg(test)]
    pub fn put_blob(&mut self, expected: &BlobRef, content: &[u8]) -> Result<()> {
        ensure!(
            content.len() <= MAX_BLOB_BYTES && content.len() as u64 == expected.size,
            "blob size mismatch or limit exceeded"
        );
        ensure!(digest(content) == expected.hash, "blob hash mismatch");
        let path = self.blob_path(&expected.hash)?;
        if log::blob_file_matches(&path, expected) {
            return Ok(());
        }
        let parent = path.parent().context("blob path")?;
        std::fs::create_dir_all(parent)?;
        let temporary = parent.join(format!(".{}.{}", expected.hash, uuid::Uuid::new_v4()));
        privatefs::create_durable(&temporary, content)?;
        privatefs::durable_rename(&temporary, &path)?;
        Ok(())
    }

    /// Reads an attachment referenced by a stored event of this conversation.
    pub(crate) fn referenced_size(&self, network: &str, scope: &str, hash: &str) -> Result<u64> {
        self.attachment_reference_size(network, scope, hash)
    }

    /// Up to `len` bytes of an attachment from `offset`, and its size. The file was verified
    /// when stored; the reader checks the assembled download against the hash.
    pub fn read_blob_range(
        &self,
        network: &str,
        scope: &str,
        hash: &str,
        offset: u64,
        len: usize,
    ) -> Result<(u64, Vec<u8>)> {
        use std::io::{Read, Seek};
        let size = self.referenced_size(network, scope, hash)?;
        let mut file = std::fs::File::open(self.blob_path(hash)?)
            .context("attachment content is not on this device")?;
        ensure!(
            file.metadata()?.len() == size,
            "stored attachment failed content verification"
        );
        let start = offset.min(size);
        let mut bytes = vec![0; len.min((size - start) as usize)];
        file.seek(std::io::SeekFrom::Start(start))?;
        file.read_exact(&mut bytes)?;
        Ok((size, bytes))
    }

    pub fn read_blob(&self, network: &str, scope: &str, hash: &str) -> Result<(BlobRef, Vec<u8>)> {
        let size = self.referenced_size(network, scope, hash)?;
        let bytes = std::fs::read(self.blob_path(hash)?)
            .context("attachment content is not on this device")?;
        ensure!(
            bytes.len() as u64 == size && digest(&bytes) == hash,
            "stored attachment failed content verification"
        );
        Ok((
            BlobRef {
                hash: hash.into(),
                size,
            },
            bytes,
        ))
    }

    pub(crate) fn attach_process_lock(&mut self, lock: Arc<std::fs::File>) {
        self.process_lock = Some(lock);
    }

    pub fn conversations(&self, network_id: &str) -> Result<Vec<Conversation>> {
        conversations_from(&self.connection, network_id)
    }
    pub fn conversation(&self, network_id: &str, scope_id: &str) -> Result<Option<Conversation>> {
        conversation_from(&self.connection, network_id, scope_id)
    }
    pub(crate) fn has_conversation(&self, network_id: &str, scope_id: &str) -> Result<bool> {
        Ok(self.conversation(network_id, scope_id)?.is_some())
    }
    pub fn messages(&self, network_id: &str, scope_id: &str) -> Result<Vec<Message>> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM {MESSAGES_FROM} WHERE m.network_id=? AND m.conversation_id=? ORDER BY m.rank"
        ))?;
        statement
            .query_map(params![network_id, scope_id], message_row)?
            .map(|row| row?)
            .collect()
    }
    pub fn main_messages(&self, network_id: &str, scope_id: &str) -> Result<Vec<Message>> {
        let all = self.messages(network_id, scope_id)?;
        let mut messages = Vec::with_capacity(all.len());
        for message in all {
            let is_main = match &message.target {
                Some(crate::workspace::InputTarget::BotMain { .. }) => true,
                Some(_) => false,
                None => scope_projection::message_is_main_from(
                    &self.connection,
                    network_id,
                    scope_id,
                    &message.message_id,
                )?,
            };
            if is_main {
                messages.push(message);
            }
        }
        Ok(messages)
    }
    pub(crate) fn message_rank_exists(
        &self,
        network_id: &str,
        scope_id: &str,
        rank: &str,
    ) -> Result<bool> {
        let mut statement = self.connection.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE network_id=?1 AND conversation_id=?2 AND rank=?3)",
        )?;
        Ok(statement.query_row(params![network_id, scope_id, rank], |row| row.get(0))?)
    }
    pub(crate) fn messages_desc_before(
        &self,
        network_id: &str,
        scope_id: &str,
        before_rank: Option<&str>,
        ascii_like_pattern: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        if let Some(pattern) = ascii_like_pattern {
            let mut statement = self.connection.prepare_cached(&format!(
                "SELECT {MESSAGE_COLUMNS} FROM {MESSAGES_FROM} \
                 WHERE m.network_id=?1 AND m.conversation_id=?2 AND (?3 IS NULL OR m.rank<?3) \
                 AND (m.text LIKE ?4 ESCAPE '\\' OR m.text GLOB '*[^ -~]*') \
                 ORDER BY m.rank DESC LIMIT ?5"
            ))?;
            return statement
                .query_map(
                    params![network_id, scope_id, before_rank, pattern, limit],
                    message_row,
                )?
                .map(|row| row?)
                .collect();
        }
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM {MESSAGES_FROM} WHERE m.network_id=?1 AND m.conversation_id=?2 AND (?3 IS NULL OR m.rank<?3) ORDER BY m.rank DESC LIMIT ?4"
        ))?;
        statement
            .query_map(
                params![network_id, scope_id, before_rank, limit],
                message_row,
            )?
            .map(|row| row?)
            .collect()
    }

    pub(crate) fn message_is_main(
        &self,
        network_id: &str,
        scope_id: &str,
        message_id: &str,
    ) -> Result<bool> {
        scope_projection::message_is_main_from(&self.connection, network_id, scope_id, message_id)
    }
    pub fn message(&self, network: &str, scope: &str, message_id: &str) -> Result<Option<Message>> {
        message_from(&self.connection, network, scope, message_id)
    }
    pub fn works(&self, network: &str, scope: &str) -> Result<Vec<WorkProjection>> {
        reduce::works_from(&self.connection, network, scope)
    }
    pub(crate) fn work_ids(&self, network: &str, scope: &str) -> Result<Vec<String>> {
        reduce::work_ids_from(&self.connection, network, scope)
    }
    pub(crate) fn work_outcome(&self, network: &str, work_id: &str) -> Result<Option<WorkOutcome>> {
        reduce::work_outcome_from(&self.connection, network, work_id)
    }
    pub fn work(&self, network: &str, work_id: &str) -> Result<Option<WorkProjection>> {
        reduce::work_from(&self.connection, network, work_id)
    }
    /// Works in `scope`, or every conversation, that want the user: see
    /// [`reduce::open_works_from`].
    pub fn open_works(&self, network: &str, scope: Option<&str>) -> Result<Vec<WorkProjection>> {
        reduce::open_works_from(&self.connection, network, scope)
    }
    /// This database file as the filesystem knows it: inode and creation time. Copying the data
    /// directory or restoring it from a backup writes a new file, so the values change.
    fn file_identity(&self) -> Option<String> {
        let path = self.connection.path().filter(|path| !path.is_empty())?;
        let born = std::fs::metadata(path)
            .ok()?
            .created()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |at| at.as_nanos());
        Some(format!(
            "{}:{born}",
            privatefs::file_identity(Path::new(path)).ok()?
        ))
    }
    /// Whether this Node last wrote from this very file, so it holds everything it wrote.
    pub fn wrote_from_this_file(&self) -> Result<bool> {
        let Some(identity) = self.file_identity() else {
            return Ok(false);
        };
        let recorded: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM identity_meta WHERE key='write-file'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(recorded == Some(identity))
    }
    /// Notes that this Node writes from this file; a later start from the same file needs no
    /// alignment.
    pub fn record_write_file(&self) -> Result<()> {
        if let Some(identity) = self.file_identity() {
            self.connection.execute(
                "INSERT INTO identity_meta(key,value) VALUES('write-file',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [identity],
            )?;
        }
        Ok(())
    }
    /// Every local append checks this gate; it lives only as long as this connection.
    pub fn set_write_state(&mut self, state: WriteState) -> Result<()> {
        self.connection
            .execute("UPDATE temp.write_gate SET state=?", [state.as_str()])?;
        Ok(())
    }
    pub fn pending_notifications(
        &self,
        network_id: &str,
        client_id: &str,
    ) -> Result<Vec<Notification>> {
        Ok(self
            .pending_notifications_ranked(network_id, client_id)?
            .into_iter()
            .map(|(_, notification)| notification)
            .collect())
    }

    pub(crate) fn pending_notifications_ranked(
        &self,
        network_id: &str,
        client_id: &str,
    ) -> Result<Vec<(String, Notification)>> {
        let mut statement = self.connection.prepare("SELECT n.rank,n.notification_id,n.conversation_id,n.kind,n.text FROM notifications n WHERE n.network_id=? AND NOT EXISTS(SELECT 1 FROM notification_acks a WHERE a.network_id=n.network_id AND a.notification_id=n.notification_id AND a.client_id=?) ORDER BY n.rank")?;
        let rows = statement
            .query_map(params![network_id, client_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|(rank, row)| Ok((rank, self.notification_record(network_id, row)?)))
            .collect()
    }

    fn notification_record(
        &self,
        network: &str,
        (notification_id, conversation_id, kind, text): (String, String, String, String),
    ) -> Result<Notification> {
        let event = log::event_from(&self.connection, network, &notification_id)?;
        Ok(Notification {
            focus: event.as_ref().and_then(|event| match &event.body {
                EventBody::MessagePosted { message_id, .. }
                | EventBody::BotMessaged { message_id, .. } => Some(message_id.clone()),
                EventBody::QuestionAsked { question_id, .. } => {
                    Some(format!("question:{question_id}"))
                }
                _ => None,
            }),
            target: event
                .as_ref()
                .map(|event| {
                    scope_projection::notification_target_from(&self.connection, network, event)
                })
                .transpose()?
                .flatten(),
            notification_id,
            conversation_id,
            kind,
            text,
        })
    }

    /// A late notification click still resolves its authenticated original target after an answer or read receipt.
    pub fn notification_by_id(&self, network: &str, id: &str) -> Result<Option<Notification>> {
        let row = self.connection.query_row("SELECT notification_id,conversation_id,kind,text FROM notifications WHERE network_id=? AND notification_id=?", params![network, id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).optional()?;
        row.map(|row| self.notification_record(network, row))
            .transpose()
    }

    /// Exact routine content is separate from Main's deliberately filtered history.
    pub(crate) fn routine_notification_record(
        &self,
        network: &str,
        notification: &Notification,
    ) -> Result<Value> {
        let Some(target @ crate::workspace::InputTarget::Routine { .. }) = &notification.target
        else {
            return Ok(Value::Null);
        };
        let Some(event) =
            log::event_from(&self.connection, network, &notification.notification_id)?
        else {
            return Ok(Value::Null);
        };
        ensure!(
            event.scope_id == notification.conversation_id,
            "notification conversation mismatch"
        );
        match event.body {
            EventBody::QuestionAsked { question_id, .. } => {
                let question = self
                    .question(network, &question_id)?
                    .context("original question unavailable")?;
                ensure!(
                    question["conversation_id"] == notification.conversation_id
                        && question["target"] == serde_json::to_value(target)?,
                    "original question target changed"
                );
                Ok(serde_json::json!({"kind":"question", "question":question}))
            }
            EventBody::MessagePosted { message_id, .. }
            | EventBody::BotMessaged { message_id, .. } => {
                let message = self
                    .message(network, &notification.conversation_id, &message_id)?
                    .context("original message unavailable")?;
                ensure!(
                    scope_projection::trigger_input_target_from(
                        &self.connection,
                        network,
                        &notification.conversation_id,
                        &crate::scheduling::message_trigger(&message_id)
                    )?
                    .as_ref()
                        == Some(target),
                    "original message target changed"
                );
                Ok(serde_json::json!({"kind":"message", "message":message, "target":target}))
            }
            _ => Ok(Value::Null),
        }
    }

    pub fn notification_acked(
        &self,
        network_id: &str,
        notification_id: &str,
        client_id: &str,
    ) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM notification_acks WHERE network_id=? AND notification_id=? AND client_id=?)",
            params![network_id, notification_id, client_id],
            |row| row.get(0),
        )?)
    }
    /// A Node belongs to at most one network.
    pub fn network(&self) -> Result<Option<NetworkId>> {
        network_from(&self.connection)
    }
    /// A member Node's last `capabilities` answer, kept only here to show while it is offline.
    pub fn peer_capabilities(&self, peer: &str) -> Result<Option<Value>> {
        let stored: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM identity_meta WHERE key=?",
                [format!("capabilities:{peer}")],
                |r| r.get(0),
            )
            .optional()?;
        Ok(stored
            .map(|value| serde_json::from_str(&value))
            .transpose()?)
    }
    pub fn keep_peer_capabilities(&self, peer: &str, capabilities: &Value) -> Result<()> {
        self.connection.execute(
            "INSERT INTO identity_meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [format!("capabilities:{peer}"), capabilities.to_string()],
        )?;
        Ok(())
    }
    /// A host-wide counter, so request IDs of a restarted App Server never repeat.
    pub fn next_codex_epoch(&mut self) -> Result<u64> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: u64 = tx
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM identity_meta WHERE key='codex_epoch'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let next = current + 1;
        tx.execute(
            "INSERT INTO identity_meta(key,value) VALUES('codex_epoch',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [next.to_string()],
        )?;
        tx.commit()?;
        Ok(next)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the conversation and its signed first owner"
)]
pub(crate) fn create_conversation_from(
    connection: &Connection,
    blob_dir: &Path,
    identity: &LocalIdentity,
    network: &str,
    scope: &str,
    title: &str,
    owner: FirstOwner,
    created_at_ms: i64,
) -> Result<()> {
    authorize_node_from(connection, network, &owner.scheduler_node)?;
    log::append_from(
        connection,
        blob_dir,
        identity,
        network,
        scope,
        EventBody::ConversationCreated {
            title: title.into(),
        },
        vec![],
        created_at_ms,
    )?;
    log::append_from(
        connection,
        blob_dir,
        identity,
        network,
        scope,
        EventBody::ConversationOwner {
            scheduler_node: owner.scheduler_node,
            epoch: 1,
            attestation: Some(owner.attestation),
            cause: None,
        },
        vec![],
        created_at_ms,
    )?;
    Ok(())
}

fn conversation_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Conversation> {
    Ok(Conversation {
        conversation_id: r.get(0)?,
        title: r.get(1)?,
        owner: r.get(2)?,
        owner_epoch: r.get(3)?,
    })
}

pub(crate) fn conversations_from(
    connection: &Connection,
    network_id: &str,
) -> Result<Vec<Conversation>> {
    let mut statement = connection.prepare("SELECT conversation_id,title,owner,owner_epoch FROM conversations WHERE network_id=? AND title IS NOT NULL ORDER BY conversation_id")?;
    statement
        .query_map([network_id], conversation_row)?
        .map(|row| Ok(row?))
        .collect()
}

pub(crate) fn conversation_from(
    connection: &Connection,
    network: &str,
    scope: &str,
) -> Result<Option<Conversation>> {
    Ok(connection
        .query_row(
            "SELECT conversation_id,title,owner,owner_epoch FROM conversations WHERE network_id=? AND conversation_id=? AND title IS NOT NULL",
            params![network, scope],
            conversation_row,
        )
        .optional()?)
}

const MESSAGE_COLUMNS: &str = "m.message_id,m.role,m.text,m.event_hash,m.author,m.created_at_ms,m.in_reply_to,m.status,m.report_results,m.attachments,m.answers,m.rank,m.sender,m.failure,m.target,m.quotes,q.role,substr(q.text,1,200)";
/// Messages as `m`, each joined to the message it quotes as `q` when this device has it.
const MESSAGES_FROM: &str = "messages m LEFT JOIN messages q ON q.network_id=m.network_id AND q.conversation_id=m.conversation_id AND q.message_id=m.quotes";

fn parse_role_fast(role: String) -> Result<Role> {
    match role.as_str() {
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        "bot" => Ok(Role::Bot),
        _ => Ok(serde_json::from_value(Value::String(role))?),
    }
}

fn parse_reply_status_fast(status: String) -> Result<ReplyStatus> {
    match status.as_str() {
        "completed" => Ok(ReplyStatus::Completed),
        "stopped" => Ok(ReplyStatus::Stopped),
        "interrupted" => Ok(ReplyStatus::Interrupted),
        "failed" => Ok(ReplyStatus::Failed),
        _ => Ok(serde_json::from_value(Value::String(status))?),
    }
}

fn message_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Message>> {
    let role: String = r.get(1)?;
    let status: Option<String> = r.get(7)?;
    let attachments: String = r.get(9)?;
    let message_id: String = r.get(0)?;
    let text: String = r.get(2)?;
    let event_hash: String = r.get(3)?;
    let author: String = r.get(4)?;
    let created_at_ms: i64 = r.get(5)?;
    let in_reply_to: Option<String> = r.get(6)?;
    let report_results: Option<bool> = r.get(8)?;
    let answers: Option<String> = r.get(10)?;
    let rank: String = r.get(11)?;
    let sender: Option<String> = r.get(12)?;
    let failure: Option<String> = r.get(13)?;
    let target: Option<String> = r.get(14)?;
    let quotes: Option<String> = r.get(15)?;
    let quoted_role: Option<String> = r.get(16)?;
    let quoted_text: Option<String> = r.get(17)?;
    Ok((|| {
        Ok(Message {
            message_id,
            target: optional_json(target)?,
            role: parse_role_fast(role)?,
            text,
            event_hash,
            author,
            created_at_ms,
            in_reply_to,
            status: status.map(parse_reply_status_fast).transpose()?,
            failure: failure
                .map(|failure| serde_json::from_value(Value::String(failure)))
                .transpose()?,
            report_results,
            answers,
            sender: optional_json(sender)?,
            attachments: if attachments == "[]" {
                Vec::new()
            } else {
                serde_json::from_str(&attachments)?
            },
            rank,
            quotes,
            quoted: match (quoted_role, quoted_text) {
                (Some(role), Some(text)) => Some(QuotedMessage {
                    role: parse_role_fast(role)?,
                    text,
                }),
                _ => None,
            },
        })
    })())
}

/// A quoted message as a turn's prompt shows it: where it sits in the log and its start.
fn quoted_for_turn(
    connection: &Connection,
    network: &str,
    scope: &str,
    message_id: &str,
) -> Result<Option<Value>> {
    Ok(connection
        .query_row(
            "SELECT e.author,e.seq,q.role,q.text FROM messages q
             JOIN events e ON e.network_id=q.network_id AND e.hash=q.event_hash
             WHERE q.network_id=? AND q.conversation_id=? AND q.message_id=?",
            params![network, scope, message_id],
            |r| {
                let author: String = r.get(0)?;
                let seq: i64 = r.get(1)?;
                let role: String = r.get(2)?;
                let text: String = r.get(3)?;
                Ok(serde_json::json!({"author":author,"seq":seq,"role":role,
                    "text":crate::scheduler::prefix(&text,1_000)}))
            },
        )
        .optional()?)
}

pub(crate) fn message_from(
    connection: &Connection,
    network: &str,
    scope: &str,
    message_id: &str,
) -> Result<Option<Message>> {
    connection
        .query_row(
            &format!("SELECT {MESSAGE_COLUMNS} FROM {MESSAGES_FROM} WHERE m.network_id=? AND m.conversation_id=? AND m.message_id=?"),
            params![network, scope, message_id],
            message_row,
        )
        .optional()?
        .transpose()
}

struct CachedMembershipBundle {
    network_id: String,
    encoded: String,
    valid_from_ms: u64,
    valid_until_ms: Option<u64>,
    view: Arc<AuthorizationView>,
}

const MEMBERSHIP_CACHE_CAP: usize = 16;

thread_local! {
    static MEMBERSHIP_BUNDLE_CACHE: std::cell::RefCell<Vec<CachedMembershipBundle>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

struct CachedArcMembership {
    state: Arc<NetworkState>,
    valid_from_ms: u64,
    valid_until_ms: Option<u64>,
    view: Arc<AuthorizationView>,
}

static ARC_MEMBERSHIP_CACHE: std::sync::OnceLock<std::sync::Mutex<Vec<CachedArcMembership>>> =
    std::sync::OnceLock::new();

pub(crate) fn project_arc_cached(state: &Arc<NetworkState>) -> Result<Arc<AuthorizationView>> {
    let now = vibeface_secure::membership::now_ms();
    let cache = ARC_MEMBERSHIP_CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.iter().find(|entry| {
            Arc::ptr_eq(&entry.state, state)
                && now >= entry.valid_from_ms
                && entry.valid_until_ms.is_none_or(|until| now < until)
        })
    {
        return Ok(Arc::clone(&entry.view));
    }
    let (view, valid_from_ms, valid_until_ms) = state.project_at_with_validity(now)?;
    let view = Arc::new(view);
    if let Ok(mut guard) = cache.lock() {
        if let Some(pos) = guard
            .iter()
            .position(|entry| Arc::ptr_eq(&entry.state, state))
        {
            guard.remove(pos);
        } else if guard.len() >= 8 {
            guard.remove(0);
        }
        guard.push(CachedArcMembership {
            state: Arc::clone(state),
            valid_from_ms,
            valid_until_ms,
            view: Arc::clone(&view),
        });
    }
    Ok(view)
}

pub(crate) fn membership_view_from(
    connection: &Connection,
    network_id: &str,
) -> Result<Arc<AuthorizationView>> {
    let mut statement =
        connection.prepare_cached("SELECT bundle FROM networks WHERE network_id=?")?;
    let encoded: String = statement
        .query_row([network_id], |r| r.get(0))
        .optional()?
        .context("unknown network")?;
    let now = vibeface_secure::membership::now_ms();
    let hit = MEMBERSHIP_BUNDLE_CACHE.with(|cache| {
        let mut entries = cache.borrow_mut();
        if let Some(pos) = entries.iter().position(|entry| {
            entry.network_id == network_id
                && entry.encoded == encoded
                && now >= entry.valid_from_ms
                && entry.valid_until_ms.is_none_or(|until| now < until)
        }) {
            let view = Arc::clone(&entries[pos].view);
            if pos + 1 != entries.len() {
                let entry = entries.remove(pos);
                entries.push(entry);
            }
            return Some(view);
        }
        None
    });
    if let Some(view) = hit {
        return Ok(view);
    }
    let (view, valid_from_ms, valid_until_ms) =
        serde_json::from_str::<NetworkState>(&encoded)?.project_at_with_validity(now)?;
    ensure!(
        view.network_id == network_id,
        "stored membership network mismatch"
    );
    let view = Arc::new(view);
    MEMBERSHIP_BUNDLE_CACHE.with(|cache| {
        let mut entries = cache.borrow_mut();
        if let Some(pos) = entries
            .iter()
            .position(|entry| entry.network_id == network_id)
        {
            entries.remove(pos);
        } else if entries.len() >= MEMBERSHIP_CACHE_CAP {
            entries.remove(0);
        }
        entries.push(CachedMembershipBundle {
            network_id: network_id.to_owned(),
            encoded,
            valid_from_ms,
            valid_until_ms,
            view: Arc::clone(&view),
        });
    });
    Ok(view)
}

pub(crate) fn membership_from(
    connection: &Connection,
    network_id: &str,
) -> Result<AuthorizationView> {
    Ok((*membership_view_from(connection, network_id)?).clone())
}

pub(crate) fn authorize_node_from(
    connection: &Connection,
    network_id: &str,
    device_id: &str,
) -> Result<Member> {
    membership_view_from(connection, network_id)?.node(device_id)
}

/// A unit enum's serde name, for a text column.
pub(crate) fn enum_text<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => text,
        _ => unreachable!("a unit enum serializes to a string"),
    }
}

pub(crate) fn enum_from<T: DeserializeOwned>(text: &str) -> Result<T> {
    Ok(serde_json::from_value(Value::String(text.into()))?)
}

fn optional_json<T: DeserializeOwned>(value: Option<String>) -> Result<Option<T>> {
    value.map(|v| Ok(serde_json::from_str(&v)?)).transpose()
}

/// The newest effective checkpoint of the conversation within `basis` (default: all), and the
/// vector it covers. Read through the kind index, so its cost does not grow with the history.
pub(crate) fn latest_checkpoint_from(
    connection: &Connection,
    network_id: &str,
    scope_id: &str,
    basis: Option<&VersionVector>,
) -> Result<Option<(VersionVector, EventBody)>> {
    let mut statement = connection.prepare(
        "SELECT author,seq,envelope FROM events WHERE network_id=? AND scope_id=? AND kind='context_checkpoint' AND effective=1 ORDER BY lamport DESC,created_at_ms DESC,hash DESC",
    )?;
    let mut rows = statement.query(params![network_id, scope_id])?;
    while let Some(row) = rows.next()? {
        let (author, seq): (String, u64) = (row.get(0)?, row.get(1)?);
        if basis.is_some_and(|basis| seq > basis.get(&author).copied().unwrap_or(0)) {
            continue;
        }
        let envelope: SignedEvent = serde_json::from_str(&row.get::<_, String>(2)?)?;
        let event: Event = serde_json::from_str(&envelope.canonical_body)?;
        if let EventBody::ContextCheckpoint { covers, .. } = &event.body {
            return Ok(Some((covers.clone(), event.body)));
        }
    }
    Ok(None)
}

/// The newest checkpoint and the events it does not cover, in shared order. The next checkpoint
/// needs only these, so a long conversation does not reload its whole history every turn.
pub(crate) fn since_checkpoint_from(
    connection: &Connection,
    network_id: &str,
    scope_id: &str,
) -> Result<Context> {
    let covers = latest_checkpoint_from(connection, network_id, scope_id, None)?
        .map(|(covers, _)| covers)
        .unwrap_or_default();
    context_after(connection, network_id, scope_id, None, &covers)
}

/// The first effective event in shared order of `kind` about `subject`, wherever it sits in the
/// conversation's history.
pub(crate) fn event_about_from(
    connection: &Connection,
    network_id: &str,
    scope_id: &str,
    kind: &str,
    subject: &str,
) -> Result<Option<HashedEvent>> {
    let found: Option<(String, String)> = connection
        .query_row(
            "SELECT hash,envelope FROM events WHERE network_id=? AND scope_id=? AND kind=? AND subject=? AND effective=1 ORDER BY lamport,created_at_ms,hash LIMIT 1",
            params![network_id, scope_id, kind, subject],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    found
        .map(|(hash, envelope)| {
            let envelope: SignedEvent = serde_json::from_str(&envelope)?;
            Ok(HashedEvent {
                hash,
                event: serde_json::from_str(&envelope.canonical_body)?,
            })
        })
        .transpose()
}

pub(crate) fn context_after(
    connection: &Connection,
    network_id: &str,
    scope_id: &str,
    basis: Option<&VersionVector>,
    covers: &VersionVector,
) -> Result<Context> {
    // A former Node's counted branch can run past the main chain, so only an explicit basis cuts.
    let limit = basis;
    let basis = match basis {
        Some(basis) => basis.clone(),
        None => log::version_vector_from(connection, network_id)?,
    };
    let mut statement = connection.prepare(
        "SELECT author,seq,hash,envelope FROM events WHERE network_id=? AND scope_id=? AND effective=1
         AND seq>COALESCE((SELECT value FROM json_each(?) WHERE key=events.author),0)
         ORDER BY lamport,created_at_ms,hash",
    )?;
    let rows = statement.query_map(
        params![network_id, scope_id, serde_json::to_string(covers)?],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        },
    )?;
    let mut events = Vec::new();
    for row in rows {
        let (author, seq, hash, envelope) = row?;
        if let Some(limit) = &limit
            && seq > limit.get(&author).copied().unwrap_or(0)
        {
            continue;
        }
        let envelope: SignedEvent = serde_json::from_str(&envelope)?;
        events.push(HashedEvent {
            hash,
            event: serde_json::from_str(&envelope.canonical_body)?,
        });
    }
    Ok(Context {
        network_id: network_id.into(),
        scope_id: scope_id.into(),
        basis,
        events,
    })
}
