//! One signed append-only log per device. An event is stored once its predecessor and
//! dependencies are. The first chain stored per device is its main chain; an event that forks
//! it is stored beside it as evidence. Which stored events count (`effective`) follows from the
//! governance view and the fork evidence alone, so every replica holding the same evidence
//! agrees.
use super::{rank, reduce};
use crate::{
    crypto::{LocalIdentity, check_event, verify_event_signature},
    identity::{AuthorizationView, WriteBound},
    model::*,
};
use anyhow::{Context as _, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[cfg(test)]
pub(crate) mod test_metrics {
    use std::cell::{Cell, RefCell};
    #[derive(Clone, Debug, Default)]
    pub(crate) struct Metrics {
        pub recomputes: usize,
        pub rebuilds: usize,
        pub assistant_tail_skips: usize,
        pub ingest_ns: Vec<u128>,
        pub validation_ns: Vec<u128>,
        pub recompute_ns: Vec<u128>,
        pub rebuild_ns: Vec<u128>,
    }
    thread_local! {
        pub(super) static METRICS: RefCell<Metrics> = RefCell::new(Metrics::default());
        static LEGACY: Cell<bool> = const { Cell::new(false) };
        static FULL_WORKSPACE_AUTHORIZATION: Cell<bool> = const { Cell::new(false) };
    }
    pub(crate) fn reset() {
        METRICS.with(|metrics| *metrics.borrow_mut() = Metrics::default());
    }
    pub(crate) fn snapshot() -> Metrics {
        METRICS.with(|metrics| metrics.borrow().clone())
    }
    pub(crate) fn legacy() -> bool {
        LEGACY.with(Cell::get)
    }
    pub(crate) fn with_legacy<T>(enabled: bool, f: impl FnOnce() -> T) -> T {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                LEGACY.with(|value| value.set(self.0));
            }
        }
        let _restore = Restore(LEGACY.with(|value| value.replace(enabled)));
        f()
    }
    pub(crate) fn full_workspace_authorization() -> bool {
        FULL_WORKSPACE_AUTHORIZATION.with(Cell::get)
    }
    pub(crate) fn with_full_workspace_authorization<T>(f: impl FnOnce() -> T) -> T {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                FULL_WORKSPACE_AUTHORIZATION.with(|value| value.set(self.0));
            }
        }
        let _restore = Restore(FULL_WORKSPACE_AUTHORIZATION.with(|value| value.replace(true)));
        f()
    }
    pub(super) struct IngestTimer(std::time::Instant);
    impl IngestTimer {
        pub(super) fn start() -> Self {
            Self(std::time::Instant::now())
        }
    }
    impl Drop for IngestTimer {
        fn drop(&mut self) {
            METRICS.with(|metrics| {
                metrics
                    .borrow_mut()
                    .ingest_ns
                    .push(self.0.elapsed().as_nanos())
            });
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct CausalClock(BTreeMap<String, CausalPoint>);

#[derive(Serialize, Deserialize)]
struct CausalPoint {
    author: String,
    seq: u64,
}

impl CausalClock {
    fn merge(&mut self, other: Self) {
        for (chain, point) in other.0 {
            if self.0.get(&chain).is_none_or(|old| old.seq < point.seq) {
                self.0.insert(chain, point);
            }
        }
    }

    pub(super) fn before(connection: &Connection, network: &str, event: &Event) -> Result<Self> {
        let mut clock = Self::default();
        for hash in event.prev.iter().chain(&event.deps) {
            clock.include(connection, network, hash)?;
        }
        Ok(clock)
    }

    pub(super) fn stored(connection: &Connection, network: &str, hash: &str) -> Result<Self> {
        let mut statement = connection
            .prepare_cached("SELECT causal_clock FROM events WHERE network_id=? AND hash=?")?;
        let clock: String = statement.query_row(params![network, hash], |row| row.get(0))?;
        Ok(serde_json::from_str(&clock)?)
    }

    pub(super) fn include(
        &mut self,
        connection: &Connection,
        network: &str,
        hash: &str,
    ) -> Result<()> {
        let mut statement = connection.prepare_cached(
            "SELECT causal_chain,author,seq,causal_clock FROM events WHERE network_id=? AND hash=?",
        )?;
        let (chain, author, seq, clock): (String, String, u64, String) = statement
            .query_row(params![network, hash], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?
            .context("workspace dependency is missing")?;
        let mut parent: Self = serde_json::from_str(&clock)?;
        parent.0.insert(chain, CausalPoint { author, seq });
        self.merge(parent);
        Ok(())
    }

    fn covers(&self, chain: &str, seq: u64) -> bool {
        self.0.get(chain).is_some_and(|point| point.seq >= seq)
    }

    pub(super) fn covers_workspace_events(
        &self,
        connection: &Connection,
        network: &str,
    ) -> Result<bool> {
        let mut statement = connection.prepare_cached(
            "SELECT causal_chain, MAX(seq) FROM events \
             WHERE network_id=?1 AND effective=1 AND kind IN ('workspace_commanded','input_posted') \
             GROUP BY causal_chain",
        )?;
        let mut rows = statement.query([network])?;
        while let Some(row) = rows.next()? {
            let chain: String = row.get(0)?;
            let max_seq: u64 = row.get(1)?;
            if !self.covers(&chain, max_seq) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn contains(
        &self,
        connection: &Connection,
        network: &str,
        hash: &str,
    ) -> Result<bool> {
        let mut statement = connection
            .prepare_cached("SELECT causal_chain,seq FROM events WHERE network_id=? AND hash=?")?;
        let point: Option<(String, u64)> = statement
            .query_row(params![network, hash], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        Ok(point.is_some_and(|(chain, seq)| self.covers(&chain, seq)))
    }

    pub(super) fn event(
        &self,
        connection: &Connection,
        network: &str,
        hash: &str,
    ) -> Result<Option<Event>> {
        let row: Option<(String, u64, String)> = connection
            .query_row(
                "SELECT causal_chain,seq,envelope FROM events WHERE network_id=? AND hash=?",
                params![network, hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((_, _, envelope)) = row.filter(|(chain, seq, _)| self.covers(chain, *seq)) else {
            return Ok(None);
        };
        let envelope: SignedEvent = serde_json::from_str(&envelope)?;
        Ok(Some(serde_json::from_str(&envelope.canonical_body)?))
    }

    pub(super) fn version_vector(&self) -> VersionVector {
        self.0
            .values()
            .fold(VersionVector::new(), |mut vector, point| {
                let seq = vector.entry(point.author.clone()).or_default();
                *seq = (*seq).max(point.seq);
                vector
            })
    }
}

/// Shared hard limit; only verified authors with a write bound receive a fair share.
pub const MAX_PENDING_EVENTS: i64 = 10_000;

pub(crate) fn blob_path(dir: &Path, hash: &str) -> PathBuf {
    dir.join("sha256")
        .join(&hash[..2.min(hash.len())])
        .join(hash)
}

pub(crate) fn blob_file_matches(path: &Path, blob: &BlobRef) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == blob.size)
}

fn exists(connection: &Connection, table: &str, network: &str, hash: &str) -> Result<bool> {
    Ok(connection
        .query_row(
            &format!("SELECT 1 FROM {table} WHERE network_id=? AND hash=?"),
            params![network, hash],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// A stored event, by hash.
pub(crate) fn event_from(
    connection: &Connection,
    network: &str,
    hash: &str,
) -> Result<Option<Event>> {
    let mut statement =
        connection.prepare_cached("SELECT envelope FROM events WHERE network_id=? AND hash=?")?;
    let envelope: Option<String> = statement
        .query_row(params![network, hash], |r| r.get(0))
        .optional()?;
    envelope
        .map(|envelope| {
            let envelope: SignedEvent = serde_json::from_str(&envelope)?;
            Ok(serde_json::from_str(&envelope.canonical_body)?)
        })
        .transpose()
}

pub(crate) fn scope_has_events(
    connection: &Connection,
    network: &str,
    scope: &str,
) -> Result<bool> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM events WHERE network_id=? AND scope_id=? LIMIT 1",
            params![network, scope],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub(crate) fn version_vector_from(connection: &Connection, network: &str) -> Result<VersionVector> {
    let mut statement =
        connection.prepare("SELECT author,max_seq FROM log_heads WHERE network_id=?")?;
    let rows = statement.query_map([network], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn head(connection: &Connection, network: &str, author: &str) -> Result<Option<(u64, String)>> {
    Ok(connection
        .query_row(
            "SELECT max_seq,head_hash FROM log_heads WHERE network_id=? AND author=?",
            params![network, author],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// What placing a batch did besides each event's own status.
#[derive(Default)]
pub(crate) struct Placed {
    /// The effective set must be recomputed before the batch commits.
    pub stale: bool,
    /// Each event stored on its author's main chain, in order, including those that waited for
    /// an ancestor in this batch.
    pub stored: Vec<HashedEvent>,
}

fn attestation_authorized(view: &AuthorizationView, event: &Event) -> bool {
    event
        .body
        .attestation()
        .is_none_or(|attestation| view.attester(&attestation.device_id))
}

fn input_rejection(checked: Result<()>) -> Result<Option<String>> {
    match checked {
        Ok(()) => Ok(None),
        Err(error) if error.is::<rusqlite::Error>() || error.is::<serde_json::Error>() => {
            Err(error)
        }
        Err(error) => Ok(Some(error.to_string())),
    }
}

/// Verifies once, then places; events waiting on this one are placed without re-verifying.
pub(crate) fn ingest_from(
    connection: &Connection,
    view: &AuthorizationView,
    envelope: &SignedEvent,
    seen_at_ms: i64,
    placed: &mut Placed,
) -> Result<IngestStatus> {
    #[cfg(test)]
    let _timer = test_metrics::IngestTimer::start();
    #[cfg(test)]
    let validation_started = std::time::Instant::now();
    let network = view.network_id.as_str();
    let event = match check_event(network, envelope) {
        Ok(event) => event,
        Err(error) => return Ok(IngestStatus::Rejected(error.to_string())),
    };
    for table in ["events", "pending_events"] {
        if exists(connection, table, network, &envelope.hash)? {
            return Ok(IngestStatus::Duplicate);
        }
    }
    // Writes past a revocation bound are stored but never count; nothing else is admitted.
    if view.write_bound(&event.author).is_none() {
        return Ok(IngestStatus::Rejected("unknown author".into()));
    }
    if !attestation_authorized(view, &event) {
        return Ok(IngestStatus::Rejected(
            "attestation is not signed by a client of this network".into(),
        ));
    }
    if let Err(error) = verify_event_signature(envelope, &event.author) {
        return Ok(IngestStatus::Rejected(error.to_string()));
    }
    #[cfg(test)]
    test_metrics::METRICS.with(|metrics| {
        metrics
            .borrow_mut()
            .validation_ns
            .push(validation_started.elapsed().as_nanos())
    });
    let status = place(connection, view, envelope, &event, seen_at_ms, placed)?;
    if matches!(status, IngestStatus::Accepted | IngestStatus::Conflict) {
        cascade(connection, view, &envelope.hash, seen_at_ms, placed)?;
    }
    Ok(status)
}

fn cascade(
    connection: &Connection,
    view: &AuthorizationView,
    hash: &str,
    seen_at_ms: i64,
    placed: &mut Placed,
) -> Result<()> {
    let mut ready = vec![hash.to_owned()];
    while let Some(hash) = ready.pop() {
        let waiting: Vec<String> = connection
            .prepare("SELECT envelope FROM pending_events WHERE network_id=? AND missing=?")?
            .query_map(params![view.network_id, hash], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for envelope in waiting {
            let envelope: SignedEvent = serde_json::from_str(&envelope)?;
            let event: Event = serde_json::from_str(&envelope.canonical_body)?;
            let status = place(connection, view, &envelope, &event, seen_at_ms, placed)?;
            if status != IngestStatus::Pending {
                connection.execute(
                    "DELETE FROM pending_events WHERE network_id=? AND hash=?",
                    params![view.network_id, envelope.hash],
                )?;
            }
            if matches!(status, IngestStatus::Accepted | IngestStatus::Conflict) {
                ready.push(envelope.hash);
            }
        }
    }
    Ok(())
}

fn pending(
    connection: &Connection,
    view: &AuthorizationView,
    envelope: &SignedEvent,
    author: &str,
    missing: &str,
) -> Result<IngestStatus> {
    let network = view.network_id.as_str();
    if connection.execute(
        "UPDATE pending_events SET missing=? WHERE network_id=? AND hash=?",
        params![missing, network, envelope.hash],
    )? > 0
    {
        return Ok(IngestStatus::Pending);
    }
    let authors: BTreeSet<_> = view
        .members
        .iter()
        .map(|member| member.device_id.as_str())
        .chain(
            view.revoked
                .iter()
                .map(|revoked| revoked.device_id.as_str()),
        )
        .filter(|author| view.write_bound(author).is_some())
        .collect();
    let share = MAX_PENDING_EVENTS / authors.len().max(1) as i64;
    let (total, count): (i64, i64) = connection.query_row(
        "SELECT count(*),count(*) FILTER (WHERE author=?2) FROM pending_events WHERE network_id=?1",
        params![network, author],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // New members can shrink shares; keep existing waits intact even if they now fill the total.
    if total >= MAX_PENDING_EVENTS || count >= share {
        return Ok(IngestStatus::Rejected("too many pending events".into()));
    }
    connection.execute(
        "INSERT INTO pending_events(network_id,hash,envelope,author,missing) VALUES(?,?,?,?,?)",
        params![
            network,
            envelope.hash,
            serde_json::to_string(envelope)?,
            author,
            missing
        ],
    )?;
    Ok(IngestStatus::Pending)
}

fn place(
    connection: &Connection,
    view: &AuthorizationView,
    envelope: &SignedEvent,
    event: &Event,
    seen_at_ms: i64,
    placed: &mut Placed,
) -> Result<IngestStatus> {
    let network = view.network_id.as_str();
    let (max, head_hash) = head(connection, network, &event.author)?.unwrap_or((0, String::new()));
    if let Some(prev) = &event.prev {
        let stored: Option<(String, u64)> = connection
            .query_row(
                "SELECT author,seq FROM events WHERE network_id=? AND hash=?",
                params![network, prev],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match stored {
            None if event.seq <= max + 1
                || exists(connection, "pending_events", network, prev)? =>
            {
                return pending(connection, view, envelope, &event.author, prev);
            }
            None => {
                return Ok(IngestStatus::Rejected(format!(
                    "sequence gap: expected {} got {}",
                    max + 1,
                    event.seq
                )));
            }
            Some((author, seq)) if author != event.author || seq + 1 != event.seq => {
                return Ok(IngestStatus::Rejected(
                    "prev is not this log's previous event".into(),
                ));
            }
            Some(_) => {}
        }
    }
    for dep in &event.deps {
        if !exists(connection, "events", network, dep)? {
            return pending(connection, view, envelope, &event.author, dep);
        }
    }
    let main = match &event.prev {
        Some(prev) => *prev == head_hash,
        None => max == 0,
    };
    // Dependencies are present and signatures were checked at admission, including pending
    // events. Keep authorization failures inside input_rejection so one bad row cannot abort
    // an otherwise valid batch. SQL/decoding failures still propagate as storage failures.
    let authorization = (|| {
        let fresh_main_input = main
            && event.seq == max + 1
            && matches!(
                &event.body,
                EventBody::InputPosted {
                    target: crate::workspace::InputTarget::BotMain { .. },
                    ..
                }
            )
            && matches!(view.write_bound(&event.author), Some(WriteBound::Unlimited))
            && first_fork(connection, network, &event.author)?.is_none();
        #[cfg(test)]
        let fresh_main_input = fresh_main_input && !test_metrics::full_workspace_authorization();
        if fresh_main_input
            && super::workspace::authorize_fresh_bot_main(connection, network, event)?
        {
            Ok(())
        } else {
            super::workspace::authorize_event(connection, network, event)
        }
    })()
    .and_then(|()| authorize_memory(connection, network, event))
    .and_then(|()| authorize_cause(connection, view, event))
    .and_then(|()| authorize_owner(connection, view, event));
    if let Some(error) = input_rejection(authorization)? {
        tracing::warn!(event = "sync.event_rejected", author = event.author, seq = event.seq, scope = event.scope_id, %error, "rejected an unauthorized write");
        return Ok(IngestStatus::Rejected(error.to_string()));
    }
    placed.stale |= !insert_event(connection, view, envelope, event, seen_at_ms, main)?;
    if !main {
        return Ok(IngestStatus::Conflict);
    }
    placed.stored.push(HashedEvent {
        hash: envelope.hash.clone(),
        event: event.clone(),
    });
    Ok(IngestStatus::Accepted)
}

fn memory_base(body: &EventBody) -> Option<(&str, &MemoryBase, Option<&str>)> {
    match body {
        EventBody::MemoryControlled {
            memory_id, base, ..
        } => Some((memory_id, base, None)),
        EventBody::BotChanged {
            change:
                BotChange::Memory {
                    memory_id,
                    base,
                    before,
                    ..
                },
            ..
        } => Some((memory_id, base, before.as_deref())),
        _ => None,
    }
}

pub(crate) fn validate_memory_base(
    connection: &Connection,
    network: &str,
    scope: &str,
    body: &EventBody,
) -> Result<()> {
    let Some((memory_id, base, before)) = memory_base(body) else {
        return Ok(());
    };
    let Some(version) = &base.version else {
        return Ok(());
    };
    let parent = event_from(connection, network, &version.source_event_hash)?
        .context("memory base is not stored here")?;
    ensure!(
        parent.network_id == network && parent.scope_id == scope,
        "memory base belongs to another scope"
    );
    let operation =
        super::bot_settings::memory_operation(network, &version.source_event_hash, &parent)?
            .context("memory base is not a memory operation")?;
    ensure!(
        operation.memory_id == memory_id
            && operation.base.epoch == base.epoch
            && operation.version == *version,
        "memory base does not match its source event"
    );
    if matches!(body, EventBody::BotChanged { .. }) {
        ensure!(
            operation.after.as_deref() == before,
            "automatic memory before does not match its base"
        );
    }
    Ok(())
}

fn authorize_memory(connection: &Connection, network: &str, event: &Event) -> Result<()> {
    if let Some((_, base, _)) = memory_base(&event.body)
        && let Some(version) = &base.version
    {
        ensure!(
            event
                .prev
                .iter()
                .chain(&event.deps)
                .any(|hash| hash == &version.source_event_hash),
            "memory base must be a direct parent"
        );
    }
    validate_memory_base(connection, network, &event.scope_id, &event.body)
}

/// The user's device signature on `cause` is what authorizes a write a bot makes for the user:
/// a bot change, or a bot it creates or deletes. One of the event's stored parents must be that
/// signed user message. The one change without a cause is a new one-shot schedule: a reminder
/// the bot sets itself.
fn authorize_cause(connection: &Connection, view: &AuthorizationView, event: &Event) -> Result<()> {
    let network = view.network_id.as_str();
    let cause = match &event.body {
        EventBody::BotDeleted {
            cause: Some(cause), ..
        } => cause,
        EventBody::BotChanged {
            cause: None,
            change,
            ..
        } => {
            ensure!(
                matches!(
                    change,
                    BotChange::Schedule {
                        before: None,
                        after: Some(Schedule {
                            every_minutes: None,
                            depth: 1..,
                            ..
                        }),
                        ..
                    }
                ),
                "only a new one-time reminder may change a bot without the user's message"
            );
            return Ok(());
        }
        EventBody::BotChanged {
            cause: Some(cause), ..
        }
        | EventBody::BotCreated {
            cause: Some(cause), ..
        }
        | EventBody::ConversationOwner {
            cause: Some(cause), ..
        }
        | EventBody::WorkspaceCommanded {
            cause: Some(cause), ..
        } => cause,
        _ => return Ok(()),
    };
    // A cause makes only a conversation its author just created, never an existing one.
    if let EventBody::ConversationOwner { .. } = &event.body {
        let created = match &event.prev {
            Some(prev) => event_from(connection, network, prev)?,
            None => None,
        };
        ensure!(
            created.is_some_and(|created| created.scope_id == event.scope_id
                && matches!(created.body, EventBody::ConversationCreated { .. })),
            "a created bot's first owner follows its creation"
        );
    }
    for parent in event.prev.iter().chain(&event.deps) {
        let Some(parent) = event_from(connection, network, parent)? else {
            continue;
        };
        let signed_request = matches!(&parent.body, EventBody::InputPosted {
                message_id, target: crate::workspace::InputTarget::BotMain { .. },
                attestation: Some(_), ..
            } if *message_id == cause.message_id)
            || matches!(&event.body, EventBody::WorkspaceCommanded { .. })
                && matches!(&parent.body, EventBody::InputPosted {
                    message_id, attestation: Some(_), ..
                } if *message_id == cause.message_id);
        if parent.scope_id == cause.conversation_id
            && signed_request
            && attestation_authorized(view, &parent)
        {
            return Ok(());
        }
    }
    bail!("a bot's write for the user must follow the user's own signed message")
}

/// The conversation whose scheduling Node makes this write. A work target may also report its
/// own unknown result; `authorize_owner` checks that exception against its earlier dispatch.
fn owner_scope(event: &Event) -> Option<&str> {
    match &event.body {
        EventBody::ContextCheckpoint { .. }
        | EventBody::BotChanged { cause: None, .. }
        | EventBody::ScheduleRunClaimed { .. }
        | EventBody::WorkFinished {
            outcome: WorkOutcome::Unverified,
            attestation: None,
            ..
        } => Some(&event.scope_id),
        EventBody::BotMessaged { from, .. } => Some(&from.conversation_id),
        _ => None,
    }
}

/// An owner-only write must come from the owner its author knew when writing: of the owner
/// records the event's parents hold (its author's earlier events, and each dependency's log up
/// to that dependency), those of the highest epoch must name the author. An owner change the
/// author had not seen yet does not count against it. A schedule claim names that epoch. The
/// parents are stored before an event is placed, so every replica reads the same records.
fn authorize_owner(connection: &Connection, view: &AuthorizationView, event: &Event) -> Result<()> {
    let network = view.network_id.as_str();
    let Some(scope) = owner_scope(event) else {
        return Ok(());
    };
    if let EventBody::WorkFinished { work_id, .. } = &event.body
        && connection
            .query_row(
                "SELECT 1 FROM events WHERE network_id=? AND scope_id=? AND kind='work_dispatched' AND subject=? AND author=? AND seq<? LIMIT 1",
                params![network, scope, work_id, event.author, event.seq],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
    {
        // The target's own earlier dispatch authorizes its unknown result regardless of owner changes.
        return Ok(());
    }
    let mut seen = BTreeMap::from([(event.author.clone(), event.seq - 1)]);
    for dep in &event.deps {
        let (author, seq): (String, u64) = connection.query_row(
            "SELECT author,seq FROM events WHERE network_id=? AND hash=?",
            params![network, dep],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let known = seen.entry(author).or_default();
        *known = (*known).max(seq);
    }
    let mut statement = connection.prepare(
        "SELECT author,seq,envelope FROM events WHERE network_id=? AND scope_id=? AND kind='conversation_owner'",
    )?;
    let mut rows = statement.query(params![network, scope])?;
    let mut newest: Option<(u64, bool)> = None;
    while let Some(row) = rows.next()? {
        let (author, seq): (String, u64) = (row.get(0)?, row.get(1)?);
        if seen.get(&author).is_none_or(|known| seq > *known) {
            continue;
        }
        let envelope: SignedEvent = serde_json::from_str(&row.get::<_, String>(2)?)?;
        let owner: Event = serde_json::from_str(&envelope.canonical_body)?;
        if !attestation_authorized(view, &owner)
            || input_rejection(authorize_cause(connection, view, &owner))?.is_some()
        {
            continue;
        }
        let EventBody::ConversationOwner {
            scheduler_node,
            epoch,
            ..
        } = owner.body
        else {
            continue;
        };
        let named = scheduler_node == event.author;
        newest = match newest {
            Some((best, any)) if best == epoch => Some((best, any || named)),
            Some((best, _)) if best > epoch => newest,
            _ => Some((epoch, named)),
        };
    }
    let Some((epoch, true)) = newest else {
        bail!("only the conversation's scheduling Node makes this write");
    };
    if let EventBody::ScheduleRunClaimed { owner_epoch, .. } = &event.body {
        ensure!(
            *owner_epoch == epoch,
            "a schedule claim names its author's owner epoch"
        );
    }
    Ok(())
}

fn first_fork(connection: &Connection, network: &str, author: &str) -> Result<Option<u64>> {
    Ok(connection.query_row(
        "SELECT min(seq) FROM events WHERE network_id=? AND author=? AND main=0",
        params![network, author],
        |row| row.get(0),
    )?)
}

/// Stores the event and applies it when it plainly counts. Returns false when its effect
/// requires recomputation. A proven ineffective assistant tail needs no recomputation.
fn insert_event(
    connection: &Connection,
    view: &AuthorizationView,
    envelope: &SignedEvent,
    event: &Event,
    seen_at_ms: i64,
    main: bool,
) -> Result<bool> {
    let network = view.network_id.as_str();
    let fork = first_fork(connection, network, &event.author)?;
    let settled = main && fork.is_none();
    // An existing unlimited fork makes this exact tail ineffective. Assistant messages
    // supply neither owner nor dispatch evidence, and cannot move the earliest fork.
    let ineffective_assistant_tail =
        matches!(view.write_bound(&event.author), Some(WriteBound::Unlimited))
            && fork.is_some_and(|seq| event.seq >= seq)
            && matches!(
                &event.body,
                EventBody::MessagePosted {
                    role: Role::Assistant,
                    ..
                }
            );
    #[cfg(test)]
    let ineffective_assistant_tail = ineffective_assistant_tail && !test_metrics::legacy();
    #[cfg(test)]
    if ineffective_assistant_tail {
        test_metrics::METRICS.with(|metrics| metrics.borrow_mut().assistant_tail_skips += 1);
    }
    let effective = settled
        && attestation_authorized(view, event)
        && match view.write_bound(&event.author) {
            Some(WriteBound::Unlimited) => true,
            Some(WriteBound::Cutoff(revocation)) => event.seq <= revocation.cutoff_seq,
            None => false,
        };
    let mut lamport = 0u64;
    for parent in event.prev.iter().chain(&event.deps) {
        let parent: Option<u64> = connection
            .query_row(
                "SELECT lamport FROM events WHERE network_id=? AND hash=?",
                params![network, parent],
                |r| r.get(0),
            )
            .optional()?;
        lamport = lamport.max(parent.unwrap_or(0));
    }
    lamport += 1;
    debug_assert_eq!(
        serde_json::to_value(&event.body)
            .ok()
            .map(|body| body["type"].clone()),
        Some(serde_json::json!(event.body.kind())),
        "an event's stored kind is its type tag"
    );
    let skew_ms = event.created_at_ms.abs_diff(seen_at_ms);
    if skew_ms > 5 * 60_000 {
        tracing::warn!(
            event = "event.clock_skew",
            author = %event.author,
            hash = %envelope.hash,
            skew_ms,
            "event writer clock differs from this Node's first-seen clock"
        );
    }
    let clock = CausalClock::before(connection, network, event)?;
    // A chain only extends at its tail; a late fork starts a separate exact prefix.
    let chain = if let Some(prev) = &event.prev {
        connection.query_row(
            "SELECT causal_chain FROM events p WHERE network_id=?1 AND hash=?2 AND NOT EXISTS (SELECT 1 FROM events n WHERE n.network_id=p.network_id AND n.causal_chain=p.causal_chain AND n.seq>p.seq)",
            params![network, prev],
            |row| row.get::<_, String>(0),
        ).optional()?.unwrap_or_else(|| envelope.hash.clone())
    } else {
        envelope.hash.clone()
    };
    connection.prepare_cached(
        "INSERT INTO events(network_id,author,seq,hash,scope_id,lamport,created_at_ms,seen_at_ms,envelope,main,effective,kind,subject,causal_chain,causal_clock) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )?.execute(
        params![network, event.author, event.seq, envelope.hash, event.scope_id, lamport, event.created_at_ms, seen_at_ms, serde_json::to_string(envelope)?, main, effective, event.body.kind(), event.body.subject(), chain, serde_json::to_string(&clock)?],
    )?;
    for blob in &event.blobs {
        connection.execute(
            "INSERT INTO event_blobs(network_id,hash,blob,size) VALUES(?,?,?,?)",
            params![network, envelope.hash, blob.hash, blob.size],
        )?;
    }
    if main {
        connection.execute(
            "INSERT INTO log_heads(network_id,author,max_seq,head_hash) VALUES(?,?,?,?) ON CONFLICT(network_id,author) DO UPDATE SET max_seq=excluded.max_seq,head_hash=excluded.head_hash",
            params![network, event.author, event.seq, envelope.hash],
        )?;
    }
    if effective {
        reduce::apply(
            connection,
            network,
            &envelope.hash,
            event,
            seen_at_ms,
            &rank(lamport, event.created_at_ms, &envelope.hash),
            true,
        )?;
    }
    Ok(settled || ineffective_assistant_tail)
}

/// The events that count for one author: a current member's log up to its first fork; a former
/// Node's up to its bound, along the branch ending at the bound's hash when that is stored.
/// Depending on an event never makes another one count.
fn effective_set(
    connection: &Connection,
    view: &AuthorizationView,
    author: &str,
    rows: &[(u64, String, bool, bool)],
) -> Result<BTreeSet<String>> {
    let fork = rows
        .iter()
        .filter(|(_, _, main, _)| !main)
        .map(|(seq, ..)| *seq)
        .min()
        .unwrap_or(u64::MAX);
    let (limit, mut tip) = match view.write_bound(author) {
        None => return Ok(BTreeSet::new()),
        Some(WriteBound::Unlimited) => (fork - 1, None),
        Some(WriteBound::Cutoff(revocation)) => (
            revocation.cutoff_seq.min(fork - 1),
            revocation.cutoff_hash.clone().filter(|hash| {
                revocation.cutoff_seq >= fork
                    && rows
                        .iter()
                        .any(|(seq, row, ..)| row == hash && *seq == revocation.cutoff_seq)
            }),
        ),
    };
    let mut wanted: BTreeSet<String> = rows
        .iter()
        .filter(|(seq, _, main, _)| *main && *seq <= limit)
        .map(|(_, hash, ..)| hash.clone())
        .collect();
    while let Some(hash) = tip {
        let (seq, envelope): (u64, String) = connection.query_row(
            "SELECT seq,envelope FROM events WHERE network_id=? AND hash=?",
            params![view.network_id, hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if seq < fork {
            break;
        }
        let envelope: SignedEvent = serde_json::from_str(&envelope)?;
        tip = serde_json::from_str::<Event>(&envelope.canonical_body)?.prev;
        wanted.insert(hash);
    }
    Ok(wanted)
}

/// Brings every `effective` flag in line with `view`, its attesters and the fork evidence. When
/// one moves, projections are rebuilt in shared order; signed history and local ledgers remain.
/// Returns whether the projections were rebuilt.
pub(crate) fn recompute(connection: &Connection, view: &AuthorizationView) -> Result<bool> {
    #[cfg(test)]
    let recompute_started = std::time::Instant::now();
    #[cfg(test)]
    test_metrics::METRICS.with(|metrics| metrics.borrow_mut().recomputes += 1);
    let network = view.network_id.as_str();
    let mut logs: BTreeMap<String, Vec<(u64, String, bool, bool)>> = BTreeMap::new();
    let mut unauthorized = BTreeSet::new();
    {
        let mut statement = connection.prepare(
            "SELECT author,seq,hash,main,effective,envelope FROM events WHERE network_id=?",
        )?;
        let rows = statement.query_map([network], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?),
                r.get::<_, String>(5)?,
            ))
        })?;
        for row in rows {
            let (author, row, envelope) = row?;
            let envelope: SignedEvent = serde_json::from_str(&envelope)?;
            let event: Event = serde_json::from_str(&envelope.canonical_body)?;
            if !attestation_authorized(view, &event)
                || input_rejection(authorize_cause(connection, view, &event))?.is_some()
                || input_rejection(authorize_owner(connection, view, &event))?.is_some()
            {
                unauthorized.insert(envelope.hash);
            }
            logs.entry(author).or_default().push(row);
        }
    }
    let mut flips = Vec::new();
    for (author, rows) in &logs {
        let mut wanted = effective_set(connection, view, author, rows)?;
        wanted.retain(|hash| !unauthorized.contains(hash));
        for (_, hash, _, effective) in rows {
            if *effective != wanted.contains(hash) {
                flips.push((hash, !effective));
            }
        }
    }
    if flips.is_empty() {
        #[cfg(test)]
        test_metrics::METRICS.with(|metrics| {
            metrics
                .borrow_mut()
                .recompute_ns
                .push(recompute_started.elapsed().as_nanos())
        });
        return Ok(false);
    }
    #[cfg(test)]
    let rebuild_started = std::time::Instant::now();
    {
        let mut update = connection
            .prepare_cached("UPDATE events SET effective=? WHERE network_id=? AND hash=?")?;
        for (hash, effective) in flips {
            update.execute(params![effective, network, hash])?;
        }
    }
    reduce::clear(connection, network)?;
    let mut ws_batch = super::workspace::WorkspaceBatchGuard::begin(network);
    let mut statement = connection.prepare(
        "SELECT hash,lamport,created_at_ms,seen_at_ms,envelope FROM events WHERE network_id=? AND effective=1
         ORDER BY lamport,created_at_ms,hash",
    )?;
    let mut rows = statement.query([network])?;
    while let Some(row) = rows.next()? {
        let hash: String = row.get(0)?;
        let envelope: SignedEvent = serde_json::from_str(&row.get::<_, String>(4)?)?;
        let event: Event = serde_json::from_str(&envelope.canonical_body)?;
        reduce::apply(
            connection,
            network,
            &hash,
            &event,
            row.get(3)?,
            &rank(row.get(1)?, row.get(2)?, &hash),
            false,
        )?;
    }
    ws_batch.flush(connection)?;
    #[cfg(test)]
    test_metrics::METRICS.with(|metrics| {
        let mut metrics = metrics.borrow_mut();
        metrics.rebuilds += 1;
        metrics
            .rebuild_ns
            .push(rebuild_started.elapsed().as_nanos());
        metrics
            .recompute_ns
            .push(recompute_started.elapsed().as_nanos());
    });
    Ok(true)
}

/// Appends to this device's log. `deps` name every other author's latest event in the
/// conversation, so the new event follows everything this Node has seen there, and an
/// bot change also names the user message that caused it.
#[expect(clippy::too_many_arguments, reason = "an event's fields")]
pub(crate) fn append_from(
    connection: &Connection,
    blob_dir: &Path,
    identity: &LocalIdentity,
    network: &str,
    scope: &str,
    body: EventBody,
    blobs: Vec<BlobRef>,
    created_at_ms: i64,
) -> Result<SignedEvent> {
    let gate: String =
        connection.query_row("SELECT state FROM temp.write_gate", [], |r| r.get(0))?;
    match gate.parse::<super::WriteState>() {
        Ok(super::WriteState::Writable) => {}
        Ok(super::WriteState::Forked) => {
            bail!("this Node's log has forked and it no longer writes")
        }
        Ok(super::WriteState::ReadOnly) => {
            bail!("this Node is read-only until you confirm it was not restored from a backup")
        }
        Ok(super::WriteState::Aligning) | Err(_) => {
            bail!("this Node is aligning with other Nodes; try again shortly")
        }
    }
    let author = identity.device_id()?;
    let view = super::membership_from(connection, network)?;
    view.node(&author)?;
    if let Some(attestation) = body.attestation() {
        view.client(&attestation.device_id)?;
    }
    for blob in &blobs {
        ensure!(
            blob_file_matches(&blob_path(blob_dir, &blob.hash), blob),
            "attachment content is missing"
        );
    }
    let (max, head_hash) = head(connection, network, &author)?.unwrap_or((0, String::new()));
    let authors: Vec<String> = connection
        .prepare("SELECT author FROM log_heads WHERE network_id=? AND author<>?")?
        .query_map(params![network, author], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    // A bot's message also follows its own conversation, where its sender's ownership is.
    let sender = match &body {
        EventBody::BotMessaged { from, .. } => from.conversation_id.as_str(),
        _ => scope,
    };
    let mut deps = Vec::new();
    for other in authors {
        if let Some(hash) = connection
            .query_row(
                "SELECT hash FROM events WHERE network_id=? AND scope_id IN (?,?) AND author=? AND main=1 ORDER BY seq DESC LIMIT 1",
                params![network, scope, sender, other],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            deps.push(hash);
        }
    }
    let prev = (max > 0).then_some(head_hash);
    if let EventBody::BotChanged {
        cause: Some(cause), ..
    }
    | EventBody::BotCreated {
        cause: Some(cause), ..
    }
    | EventBody::BotDeleted {
        cause: Some(cause), ..
    }
    | EventBody::ConversationOwner {
        cause: Some(cause), ..
    } = &body
    {
        let message = super::message_from(
            connection,
            network,
            &cause.conversation_id,
            &cause.message_id,
        )?
        .context("the user's message is not stored on this device")?;
        if prev.as_ref() != Some(&message.event_hash) {
            deps.push(message.event_hash);
        }
    }
    if let Some((_, base, _)) = memory_base(&body)
        && let Some(version) = &base.version
        && prev.as_ref() != Some(&version.source_event_hash)
    {
        deps.push(version.source_event_hash.clone());
    }
    deps.extend(super::workspace::additional_dependencies(
        connection, network, &body,
    )?);
    deps.retain(|hash| prev.as_ref() != Some(hash));
    let envelope = identity.sign_event(Event {
        version: WIRE_VERSION,
        network_id: network.into(),
        author,
        seq: max + 1,
        prev,
        deps,
        scope_id: scope.into(),
        created_at_ms,
        body,
        blobs,
    })?;
    let event = check_event(network, &envelope).context("appended event is invalid")?;
    // This branch is only for this transaction's freshly signed local head extension.
    // Forked/cutoff authors retain causal authorization, as does full recomputation.
    let fresh_main_input =
        matches!(
            &event.body,
            EventBody::InputPosted {
                target: crate::workspace::InputTarget::BotMain { .. },
                ..
            }
        ) && matches!(view.write_bound(&event.author), Some(WriteBound::Unlimited))
            && first_fork(connection, network, &event.author)?.is_none();
    #[cfg(test)]
    let fresh_main_input = fresh_main_input && !test_metrics::full_workspace_authorization();
    let fresh_main_input = fresh_main_input
        && super::workspace::authorize_fresh_bot_main(connection, network, &event)?;
    if !fresh_main_input {
        super::workspace::authorize_event(connection, network, &event)?;
    }
    authorize_memory(connection, network, &event)?;
    authorize_cause(connection, &view, &event)?;
    authorize_owner(connection, &view, &event)?;
    ensure!(
        insert_event(connection, &view, &envelope, &event, created_at_ms, true)?,
        "this Node's log has forked and it no longer writes"
    );
    Ok(envelope)
}
