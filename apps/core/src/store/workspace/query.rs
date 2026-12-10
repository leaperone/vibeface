//! SQLite projections and causal history reads for the workspace DAG.
#[cfg(test)]
use super::PROJECTION_ANCESTORS;
use super::{
    graph::Graph,
    input::{queued_input_from_control, queued_inputs_filtered, target_task},
};
use crate::{
    crypto::request_key,
    model::{Event, EventBody, Role, SignedEvent, VersionVector},
    store::{Store, log},
    workspace::{
        Assignment, AssignmentState, InputTarget, WorkspaceCommand, WorkspaceCoverage,
        WorkspaceHistoryItem, WorkspaceSpeaker, WorkspaceState, WorkspaceTask,
    },
};
use anyhow::{Context as _, Result, ensure};
use rusqlite::{Connection, OptionalExtension as _, params};
#[cfg(test)]
use std::collections::BTreeMap;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

struct IndexedWorkspaceGraph {
    graph: Graph,
    inputs_by_task: HashMap<String, Vec<usize>>,
    unscoped_inputs: Vec<usize>,
}

impl IndexedWorkspaceGraph {
    fn from_graph(mut graph: Graph) -> Self {
        // Transient dirty markers are #[serde(skip)] and never persist across loads.
        graph.dirty_tasks.clear();
        graph.dirty_assignments.clear();
        graph.replace_lookups = false;
        let mut inputs_by_task: HashMap<String, Vec<usize>> = HashMap::new();
        let mut unscoped_inputs = Vec::new();
        for (index, message_id) in graph.queue_order.iter().enumerate() {
            if let Some(control) = graph.inputs.get(message_id) {
                if let Some(tid) = target_task(&control.target) {
                    inputs_by_task
                        .entry(tid.to_owned())
                        .or_default()
                        .push(index);
                } else {
                    unscoped_inputs.push(index);
                }
            }
        }
        Self {
            graph,
            inputs_by_task,
            unscoped_inputs,
        }
    }
}

struct CachedWorkspaceGraph {
    network: String,
    encoded: String,
    stamp: Option<(u64, i64, i64, i64)>,
    indexed: Arc<IndexedWorkspaceGraph>,
}

struct ActiveWorkspaceBatch {
    network: String,
    graph: Option<Graph>,
    dirty: bool,
    pending_journal_tasks: BTreeSet<String>,
    pending_journal_assignments: BTreeSet<String>,
    replace_journal: bool,
}

thread_local! {
    static WORKSPACE_GRAPH_CACHE: std::cell::RefCell<Vec<CachedWorkspaceGraph>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static ACTIVE_WORKSPACE_BATCH: std::cell::RefCell<Option<ActiveWorkspaceBatch>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) struct WorkspaceBatchGuard {
    active: bool,
}

impl WorkspaceBatchGuard {
    pub(crate) fn begin(network: &str) -> Self {
        let started = ACTIVE_WORKSPACE_BATCH.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_some() {
                return false;
            }
            *slot = Some(ActiveWorkspaceBatch {
                network: network.to_owned(),
                graph: None,
                dirty: false,
                pending_journal_tasks: BTreeSet::new(),
                pending_journal_assignments: BTreeSet::new(),
                replace_journal: false,
            });
            true
        });
        Self { active: started }
    }

    pub(crate) fn flush(&mut self, connection: &Connection) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        let batch = ACTIVE_WORKSPACE_BATCH.with(|slot| slot.borrow_mut().take());
        self.active = false;
        let Some(batch) = batch else {
            return Ok(());
        };
        if !batch.dirty {
            return Ok(());
        }
        let Some(graph) = batch.graph else {
            return Ok(());
        };
        let state = serde_json::to_string(&graph)?;
        connection.execute_batch("SAVEPOINT workspace_batch_save")?;
        let saved = (|| {
            let mut stmt = connection.prepare_cached(
                "INSERT INTO workspace_projection(network_id,state) VALUES(?,?) \
                 ON CONFLICT(network_id) DO UPDATE SET state=excluded.state",
            )?;
            stmt.execute(params![&batch.network, &state])?;
            let (dt, da) = if batch.replace_journal {
                (None, None)
            } else {
                (
                    Some(&batch.pending_journal_tasks),
                    Some(&batch.pending_journal_assignments),
                )
            };
            crate::store::work_journal::sync_workspace_terminal_entries_dirty(
                connection,
                &batch.network,
                &graph.tasks,
                &graph.assignments,
                dt,
                da,
                &graph.last_rank,
            )
        })();
        match saved {
            Ok(()) => {
                connection.execute_batch("RELEASE workspace_batch_save")?;
                cache_workspace_graph(
                    &batch.network,
                    state,
                    None,
                    Arc::new(IndexedWorkspaceGraph::from_graph(graph)),
                );
                Ok(())
            }
            Err(error) => {
                connection.execute_batch(
                    "ROLLBACK TO workspace_batch_save; RELEASE workspace_batch_save",
                )?;
                Err(error)
            }
        }
    }
}

impl Drop for WorkspaceBatchGuard {
    fn drop(&mut self) {
        if self.active {
            ACTIVE_WORKSPACE_BATCH.with(|slot| {
                let _ = slot.borrow_mut().take();
            });
            self.active = false;
        }
    }
}

fn cache_workspace_graph(
    network: &str,
    encoded: String,
    stamp: Option<(u64, i64, i64, i64)>,
    indexed: Arc<IndexedWorkspaceGraph>,
) {
    WORKSPACE_GRAPH_CACHE.with(|cache| {
        let mut entries = cache.borrow_mut();
        if let Some(pos) = entries.iter().position(|entry| entry.network == network) {
            entries.remove(pos);
        } else if entries.len() >= 4 {
            entries.remove(0);
        }
        entries.push(CachedWorkspaceGraph {
            network: network.to_owned(),
            encoded,
            stamp,
            indexed,
        });
    });
}

fn read_indexed_graph_from_db(
    connection: &Connection,
    network: &str,
    stamp: Option<(u64, i64, i64, i64)>,
) -> Result<Arc<IndexedWorkspaceGraph>> {
    if let Some(stamp) = stamp {
        let fast_hit = WORKSPACE_GRAPH_CACHE.with(|cache| {
            let mut entries = cache.borrow_mut();
            if let Some(pos) = entries
                .iter()
                .position(|entry| entry.network == network && entry.stamp == Some(stamp))
            {
                let indexed = Arc::clone(&entries[pos].indexed);
                if pos + 1 != entries.len() {
                    let entry = entries.remove(pos);
                    entries.push(entry);
                }
                return Some(indexed);
            }
            None
        });
        if let Some(indexed) = fast_hit {
            return Ok(indexed);
        }
    }
    let mut statement =
        connection.prepare_cached("SELECT state FROM workspace_projection WHERE network_id=?")?;
    let encoded: Option<String> = statement
        .query_row([network], |row| row.get(0))
        .optional()?;
    let Some(encoded) = encoded else {
        return Ok(Arc::new(
            IndexedWorkspaceGraph::from_graph(Graph::default()),
        ));
    };
    let hit = WORKSPACE_GRAPH_CACHE.with(|cache| {
        let mut entries = cache.borrow_mut();
        if let Some(pos) = entries
            .iter()
            .position(|entry| entry.network == network && entry.encoded == encoded)
        {
            if stamp.is_some() {
                entries[pos].stamp = stamp;
            }
            let indexed = Arc::clone(&entries[pos].indexed);
            if pos + 1 != entries.len() {
                let entry = entries.remove(pos);
                entries.push(entry);
            }
            return Some(indexed);
        }
        None
    });
    if let Some(indexed) = hit {
        return Ok(indexed);
    }
    let graph = serde_json::from_str::<Graph>(&encoded)?;
    let indexed = Arc::new(IndexedWorkspaceGraph::from_graph(graph));
    cache_workspace_graph(network, encoded, stamp, Arc::clone(&indexed));
    Ok(indexed)
}

fn read_graph_from_db_arc(
    connection: &Connection,
    network: &str,
) -> Result<Arc<IndexedWorkspaceGraph>> {
    read_indexed_graph_from_db(connection, network, None)
}

pub(super) fn with_projected_graph<R>(
    connection: &Connection,
    network: &str,
    f: impl FnOnce(&Graph) -> Result<R>,
) -> Result<R> {
    let batch_graph = ACTIVE_WORKSPACE_BATCH.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(batch) = slot.as_mut() else {
            return Ok(None);
        };
        if batch.network != network {
            return Ok(None);
        }
        if batch.graph.is_none() {
            let loaded = read_graph_from_db_arc(connection, network)?.graph.clone();
            batch.graph = Some(loaded);
        }
        Ok::<_, anyhow::Error>(batch.graph.take())
    })?;
    if let Some(graph) = batch_graph {
        let result = f(&graph);
        ACTIVE_WORKSPACE_BATCH.with(|slot| {
            if let Some(batch) = slot.borrow_mut().as_mut()
                && batch.network == network
            {
                batch.graph = Some(graph);
            }
        });
        return result;
    }
    let indexed = read_graph_from_db_arc(connection, network)?;
    f(&indexed.graph)
}

pub(super) fn read_graph(connection: &Connection, network: &str) -> Result<Graph> {
    with_projected_graph(connection, network, |graph| Ok(graph.clone()))
}

pub(super) fn save_graph(graph: &Graph, connection: &Connection, network: &str) -> Result<()> {
    let state = serde_json::to_string(graph)?;
    connection.execute_batch("SAVEPOINT workspace_lookup_save")?;
    let saved = (|| {
        let mut stmt = connection.prepare_cached(
            "INSERT INTO workspace_projection(network_id,state) VALUES(?,?) \
             ON CONFLICT(network_id) DO UPDATE SET state=excluded.state",
        )?;
        stmt.execute(params![network, &state])?;
        save_lookups(graph, connection, network)?;
        let (dt, da) = if graph.replace_lookups {
            (None, None)
        } else {
            (Some(&graph.dirty_tasks), Some(&graph.dirty_assignments))
        };
        crate::store::work_journal::sync_workspace_terminal_entries_dirty(
            connection,
            network,
            &graph.tasks,
            &graph.assignments,
            dt,
            da,
            &graph.last_rank,
        )
    })();
    match saved {
        Ok(()) => {
            connection.execute_batch("RELEASE workspace_lookup_save")?;
            cache_workspace_graph(
                network,
                state,
                None,
                Arc::new(IndexedWorkspaceGraph::from_graph(graph.clone())),
            );
            Ok(())
        }
        Err(error) => {
            connection.execute_batch(
                "ROLLBACK TO workspace_lookup_save; RELEASE workspace_lookup_save",
            )?;
            Err(error)
        }
    }
}

fn save_lookups(graph: &Graph, connection: &Connection, network: &str) -> Result<()> {
    if graph.replace_lookups {
        connection.execute(
            "DELETE FROM workspace_tasks_lookup WHERE network_id=?",
            [network],
        )?;
        connection.execute(
            "DELETE FROM workspace_assignments_lookup WHERE network_id=?",
            [network],
        )?;
    }
    let task_ids: Box<dyn Iterator<Item = &String> + '_> = if graph.replace_lookups {
        Box::new(graph.tasks.keys())
    } else {
        Box::new(graph.dirty_tasks.iter())
    };
    let mut task_insert = connection.prepare_cached(
        "INSERT INTO workspace_tasks_lookup(network_id,task_id,record) VALUES(?,?,?)
            ON CONFLICT(network_id,task_id) DO UPDATE SET record=excluded.record",
    )?;
    for id in task_ids {
        if let Some(task) = graph.tasks.get(id) {
            task_insert.execute(params![network, id, serde_json::to_string(task)?])?;
        } else {
            connection.execute(
                "DELETE FROM workspace_tasks_lookup WHERE network_id=? AND task_id=?",
                params![network, id],
            )?;
        }
    }
    let assignment_ids: Box<dyn Iterator<Item = &String> + '_> = if graph.replace_lookups {
        Box::new(graph.assignments.keys())
    } else {
        Box::new(graph.dirty_assignments.iter())
    };
    let mut assignment_insert = connection.prepare_cached("INSERT INTO workspace_assignments_lookup(network_id,assignment_id,work_id,created_at_ms,record) VALUES(?,?,?,?,?)
            ON CONFLICT(network_id,assignment_id) DO UPDATE SET work_id=excluded.work_id,created_at_ms=excluded.created_at_ms,record=excluded.record")?;
    for id in assignment_ids {
        if let Some(assignment) = graph.assignments.get(id) {
            assignment_insert.execute(params![
                network,
                id,
                assignment.work_id,
                assignment.created_at_ms,
                serde_json::to_string(assignment)?
            ])?;
        } else {
            connection.execute(
                "DELETE FROM workspace_assignments_lookup WHERE network_id=? AND assignment_id=?",
                params![network, id],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn sync_work_journal_from_projection(
    connection: &Connection,
    network: &str,
) -> Result<()> {
    let graph = read_graph(connection, network)?;
    crate::store::work_journal::sync_workspace_terminal_entries(
        connection,
        network,
        &graph.tasks,
        &graph.assignments,
        &graph.last_rank,
    )
}

#[cfg(test)]
fn ancestors(
    connection: &Connection,
    network: &str,
    event: &Event,
) -> Result<BTreeMap<String, Event>> {
    let mut pending: Vec<_> = event.prev.iter().chain(&event.deps).cloned().collect();
    let mut result = BTreeMap::new();
    while let Some(hash) = pending.pop() {
        if result.contains_key(&hash) {
            continue;
        }
        let ancestor = log::event_from(connection, network, &hash)?
            .context("workspace dependency is missing")?;
        pending.extend(ancestor.prev.iter().chain(&ancestor.deps).cloned());
        result.insert(hash, ancestor);
    }
    Ok(result)
}
const WORKSPACE_CAUSAL_QUERY: &str = "SELECT e.hash,e.envelope,e.lamport,e.created_at_ms,e.causal_clock FROM json_each(?2) AS known CROSS JOIN events e WHERE e.network_id=?1 AND e.causal_chain=known.key AND e.seq<=json_extract(known.value,'$.seq') AND e.effective=1 AND e.kind IN ('workspace_commanded','input_posted') ORDER BY e.lamport,e.created_at_ms,e.hash";
const WORKSPACE_ORDER_QUERY: &str = "SELECT hash,envelope,lamport,created_at_ms,causal_clock FROM events WHERE network_id=? AND effective=1 AND kind IN ('workspace_commanded','input_posted') ORDER BY lamport,created_at_ms,hash";
const OWNER_CAUSAL_QUERY: &str = "SELECT e.envelope FROM json_each(?2) AS known CROSS JOIN events e WHERE e.network_id=?1 AND e.scope_id=?3 AND e.kind='conversation_owner' AND e.causal_chain=known.key AND e.seq<=json_extract(known.value,'$.seq')";

pub(super) fn graph_at(
    connection: &Connection,
    network: &str,
    known: Option<&log::CausalClock>,
) -> Result<Graph> {
    let mut graph = Graph {
        replace_lookups: true,
        ..Default::default()
    };
    let mut statement = connection.prepare(if known.is_some() {
        WORKSPACE_CAUSAL_QUERY
    } else {
        WORKSPACE_ORDER_QUERY
    })?;
    let clock = known.map(serde_json::to_string).transpose()?;
    let mut rows = match &clock {
        Some(clock) => statement.query(params![network, clock])?,
        None => statement.query([network])?,
    };
    while let Some(row) = rows.next()? {
        let hash: String = row.get(0)?;
        let envelope: SignedEvent = serde_json::from_str(&row.get::<_, String>(1)?)?;
        let event: Event = serde_json::from_str(&envelope.canonical_body)?;
        let basis = projection_basis(connection, network, &event, || {
            let basis: log::CausalClock = serde_json::from_str(&row.get::<_, String>(4)?)?;
            Ok(basis.version_vector())
        })?;
        graph.record(
            &hash,
            &event,
            &crate::store::rank(row.get(2)?, row.get(3)?, &hash),
            basis,
        )?;
    }
    Ok(graph)
}

pub(super) fn projection_basis(
    connection: &Connection,
    network: &str,
    event: &Event,
    cached: impl FnOnce() -> Result<VersionVector>,
) -> Result<VersionVector> {
    #[cfg(test)]
    if log::test_metrics::legacy() {
        PROJECTION_ANCESTORS.with(|count| count.set(count.get() + 1));
        return Ok(ancestors(connection, network, event)?.values().fold(
            VersionVector::new(),
            |mut vector, event| {
                let seq = vector.entry(event.author.clone()).or_default();
                *seq = (*seq).max(event.seq);
                vector
            },
        ));
    }
    #[cfg(not(test))]
    let _ = (connection, network);
    if matches!(
        &event.body,
        EventBody::WorkspaceCommanded {
            command: WorkspaceCommand::AssignTask { .. },
            ..
        }
    ) {
        cached()
    } else {
        Ok(VersionVector::new())
    }
}
pub(crate) fn apply_projection(
    connection: &Connection,
    network: &str,
    hash: &str,
    event: &Event,
    rank: &str,
) -> Result<()> {
    let in_batch = ACTIVE_WORKSPACE_BATCH.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|batch| batch.network == network)
    });
    if in_batch {
        let mut graph = ACTIVE_WORKSPACE_BATCH.with(|slot| {
            let mut slot = slot.borrow_mut();
            let batch = slot.as_mut().expect("active batch");
            if let Some(graph) = batch.graph.take() {
                Ok::<_, anyhow::Error>(graph)
            } else {
                Ok(read_graph_from_db_arc(connection, network)?.graph.clone())
            }
        })?;
        let apply_result = (|| -> Result<Option<String>> {
            if rank < graph.last_rank.as_str() {
                graph = graph_at(connection, network, None)?;
            } else {
                let basis = projection_basis(connection, network, event, || {
                    Ok(log::CausalClock::stored(connection, network, hash)?.version_vector())
                })?;
                graph.record(hash, event, rank, basis)?;
            }
            if graph.replace_lookups
                || !graph.dirty_tasks.is_empty()
                || !graph.dirty_assignments.is_empty()
            {
                save_lookups(&graph, connection, network)?;
            }
            let assign_bot = if let EventBody::WorkspaceCommanded {
                command: WorkspaceCommand::AssignTask { assignment_id, .. },
                ..
            } = &event.body
            {
                graph
                    .assignments
                    .get(assignment_id)
                    .map(|assignment| assignment.bot_id.clone())
            } else {
                None
            };
            Ok(assign_bot)
        })();
        let assign_bot = match apply_result {
            Ok(bot) => bot,
            Err(error) => {
                ACTIVE_WORKSPACE_BATCH.with(|slot| {
                    if let Some(batch) = slot.borrow_mut().as_mut()
                        && batch.network == network
                    {
                        batch.graph = Some(graph);
                    }
                });
                return Err(error);
            }
        };
        ACTIVE_WORKSPACE_BATCH.with(|slot| {
            if let Some(batch) = slot.borrow_mut().as_mut()
                && batch.network == network
            {
                if graph.replace_lookups {
                    batch.replace_journal = true;
                } else {
                    batch
                        .pending_journal_tasks
                        .extend(graph.dirty_tasks.iter().cloned());
                    batch
                        .pending_journal_assignments
                        .extend(graph.dirty_assignments.iter().cloned());
                }
                graph.dirty_tasks.clear();
                graph.dirty_assignments.clear();
                graph.replace_lookups = false;
                batch.dirty = true;
                batch.graph = Some(graph);
            }
        });
        if let (
            Some(bot_id),
            EventBody::WorkspaceCommanded {
                command: WorkspaceCommand::AssignTask { assignment_id, .. },
                ..
            },
        ) = (assign_bot, &event.body)
        {
            let scope = bot_scope(connection, network, &bot_id)?;
            refresh_reply_targets(connection, network, &scope, assignment_id)?;
        }
        return Ok(());
    }
    let mut graph = read_graph(connection, network)?;
    if rank < graph.last_rank.as_str() {
        graph = graph_at(connection, network, None)?;
    } else {
        let basis = projection_basis(connection, network, event, || {
            Ok(log::CausalClock::stored(connection, network, hash)?.version_vector())
        })?;
        graph.record(hash, event, rank, basis)?;
    }
    save_graph(&graph, connection, network)?;
    if let EventBody::WorkspaceCommanded {
        command: WorkspaceCommand::AssignTask { assignment_id, .. },
        ..
    } = &event.body
        && let Some(assignment) = graph.assignments.get(assignment_id)
    {
        let scope = bot_scope(connection, network, &assignment.bot_id)?;
        refresh_reply_targets(connection, network, &scope, assignment_id)?;
    }
    Ok(())
}

pub(super) fn bot_scope(connection: &Connection, network: &str, bot_id: &str) -> Result<String> {
    connection
        .query_row(
            "SELECT conversation_id FROM bots WHERE network_id=? AND bot_id=?",
            params![network, bot_id],
            |row| row.get(0),
        )
        .optional()?
        .context("Bot not found in this personal network")
}
pub(super) fn owner_at(
    connection: &Connection,
    network: &str,
    known: &log::CausalClock,
    scope: &str,
) -> Result<(String, u64)> {
    let mut owners = Vec::new();
    let mut statement = connection.prepare(OWNER_CAUSAL_QUERY)?;
    let mut rows = statement.query(params![network, serde_json::to_string(known)?, scope])?;
    while let Some(row) = rows.next()? {
        let envelope: SignedEvent = serde_json::from_str(&row.get::<_, String>(0)?)?;
        let event: Event = serde_json::from_str(&envelope.canonical_body)?;
        if let EventBody::ConversationOwner {
            scheduler_node,
            epoch,
            ..
        } = &event.body
        {
            owners.push((
                *epoch,
                request_key(&event.network_id, scope, &event.body, &event.author)?,
                scheduler_node.clone(),
            ));
        }
    }
    owners.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    owners
        .first()
        .map(|(epoch, _, node)| (node.clone(), *epoch))
        .context("Bot has no causally known owner")
}
#[cfg(test)]
pub(in crate::store) fn assert_causal_reads_match_recursive_history(
    connection: &Connection,
    network: &str,
    event: &Event,
) -> Result<()> {
    fn ancestors(
        connection: &Connection,
        network: &str,
        event: &Event,
    ) -> Result<BTreeMap<String, Event>> {
        let mut pending: Vec<_> = event.prev.iter().chain(&event.deps).cloned().collect();
        let mut result = BTreeMap::new();
        while let Some(hash) = pending.pop() {
            if result.contains_key(&hash) {
                continue;
            }
            let parent =
                log::event_from(connection, network, &hash)?.context("oracle parent missing")?;
            pending.extend(parent.prev.iter().chain(&parent.deps).cloned());
            result.insert(hash, parent);
        }
        Ok(result)
    }
    fn vector(events: &BTreeMap<String, Event>) -> VersionVector {
        events
            .values()
            .fold(VersionVector::new(), |mut vector, event| {
                let seq = vector.entry(event.author.clone()).or_default();
                *seq = (*seq).max(event.seq);
                vector
            })
    }
    let known = ancestors(connection, network, event)?;
    let clock = log::CausalClock::before(connection, network, event)?;
    assert_eq!(clock.version_vector(), vector(&known));
    for (query, index, causal) in [
        (WORKSPACE_CAUSAL_QUERY, "events_workspace_causal", true),
        (WORKSPACE_ORDER_QUERY, "events_workspace_order", false),
        (OWNER_CAUSAL_QUERY, "events_owner_causal", true),
    ] {
        let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {query}"))?;
        let clock = serde_json::to_string(&clock)?;
        let mut rows = if query == OWNER_CAUSAL_QUERY {
            statement.query(params![network, clock, event.scope_id])?
        } else if causal {
            statement.query(params![network, clock])?
        } else {
            statement.query([network])?
        };
        let mut plan = Vec::new();
        while let Some(row) = rows.next()? {
            plan.push(row.get::<_, String>(3)?);
        }
        assert!(plan.iter().any(|step| step.contains(index)), "{plan:?}");
        if causal {
            assert!(
                plan.iter()
                    .any(|step| step.contains("causal_chain=? AND seq<?")),
                "{plan:?}"
            );
        }
    }
    let mut statement = connection.prepare("SELECT hash FROM events WHERE network_id=?")?;
    for hash in statement.query_map([network], |row| row.get::<_, String>(0))? {
        let hash = hash?;
        assert_eq!(
            clock.contains(connection, network, &hash)?,
            known.contains_key(&hash),
            "{hash}"
        );
        assert_eq!(
            clock.event(connection, network, &hash)?,
            known.get(&hash).cloned()
        );
    }
    if let Some(hash) = known.keys().next() {
        assert!(!clock.contains(connection, "other-network", hash)?);
        assert!(clock.event(connection, "other-network", hash)?.is_none());
    }
    for causal_only in [false, true] {
        let mut expected = Graph::default();
        let mut statement = connection.prepare("SELECT hash,envelope,lamport,created_at_ms FROM events WHERE network_id=? AND effective=1 AND kind IN ('workspace_commanded','input_posted') ORDER BY lamport,created_at_ms,hash")?;
        let mut rows = statement.query([network])?;
        while let Some(row) = rows.next()? {
            let hash: String = row.get(0)?;
            if causal_only && !known.contains_key(&hash) {
                continue;
            }
            let envelope: SignedEvent = serde_json::from_str(&row.get::<_, String>(1)?)?;
            let event: Event = serde_json::from_str(&envelope.canonical_body)?;
            let basis = vector(&ancestors(connection, network, &event)?);
            expected.record(
                &hash,
                &event,
                &crate::store::rank(row.get(2)?, row.get(3)?, &hash),
                basis,
            )?;
        }
        assert_eq!(
            serde_json::to_value(graph_at(
                connection,
                network,
                causal_only.then_some(&clock)
            )?)?,
            serde_json::to_value(expected)?,
        );
    }
    let scopes: BTreeSet<_> = known
        .values()
        .map(|event| event.scope_id.as_str())
        .collect();
    for scope in scopes {
        let mut owners = Vec::new();
        for event in known.values().filter(|event| event.scope_id == scope) {
            if let EventBody::ConversationOwner {
                scheduler_node,
                epoch,
                ..
            } = &event.body
            {
                owners.push((
                    *epoch,
                    request_key(network, scope, &event.body, &event.author)?,
                    scheduler_node.clone(),
                ));
            }
        }
        owners.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let expected = owners
            .first()
            .map(|(epoch, _, node)| (node.clone(), *epoch));
        assert_eq!(owner_at(connection, network, &clock, scope).ok(), expected);
    }
    Ok(())
}

pub(crate) fn workspace_assignment_from(
    connection: &Connection,
    network: &str,
    assignment_id: &str,
) -> Result<Option<Assignment>> {
    let encoded: Option<String> = connection.query_row(
        "SELECT record FROM workspace_assignments_lookup WHERE network_id=?1 AND assignment_id=?2",
        params![network, assignment_id], |row| row.get(0),
    ).optional()?;
    encoded
        .map(|encoded| serde_json::from_str(&encoded).map_err(Into::into))
        .transpose()
}

/// Reconstruct disposable lookup rows during schema initialization, in its transaction.
pub(crate) fn rebuild_lookup_projection(connection: &Connection, network: &str) -> Result<()> {
    let mut graph = read_graph(connection, network)?;
    graph.replace_lookups = true;
    save_graph(&graph, connection, network)
}

pub(crate) fn workspace_task_from(
    connection: &Connection,
    network: &str,
    task_id: &str,
) -> Result<Option<WorkspaceTask>> {
    let encoded: Option<String> = connection
        .query_row(
            "SELECT record FROM workspace_tasks_lookup WHERE network_id=?1 AND task_id=?2",
            params![network, task_id],
            |row| row.get(0),
        )
        .optional()?;
    encoded
        .map(|encoded| serde_json::from_str(&encoded).map_err(Into::into))
        .transpose()
}
pub(crate) fn workspace_assignment_for_work_from(
    connection: &Connection,
    network: &str,
    work_id: &str,
) -> Result<Option<Assignment>> {
    let encoded: Option<String> = connection
        .query_row(
            "SELECT record FROM workspace_assignments_lookup WHERE network_id=?1 AND work_id=?2
            ORDER BY created_at_ms DESC,assignment_id DESC LIMIT 1",
            params![network, work_id],
            |row| row.get(0),
        )
        .optional()?;
    encoded
        .map(|encoded| serde_json::from_str(&encoded).map_err(Into::into))
        .transpose()
}

pub(crate) fn message_target_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    message_id: &str,
) -> Result<Option<InputTarget>> {
    let target: Option<String> = connection
        .query_row(
            "SELECT target FROM messages WHERE network_id=? AND conversation_id=? AND message_id=?",
            params![network, conversation, message_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    target
        .map(|target| serde_json::from_str(&target).map_err(Into::into))
        .transpose()
}
pub(crate) fn refresh_reply_targets(
    connection: &Connection,
    network: &str,
    conversation: &str,
    message_id: &str,
) -> Result<()> {
    connection.execute(
        "UPDATE messages AS answer SET target=(SELECT json_extract(question.body,'$.target') FROM questions AS question WHERE question.network_id=answer.network_id AND question.conversation_id=answer.conversation_id AND question.question_id=answer.answers AND json_type(question.body,'$.target')='object') WHERE answer.network_id=? AND answer.conversation_id=? AND answer.message_id=? AND answer.role='user' AND answer.answers IS NOT NULL",
        params![network, conversation, message_id],
    )?;
    let mut changed = BTreeSet::from([message_id.to_owned()]);
    while let Some(message_id) = changed.pop_first() {
        // Deduplicate here so SQLite can use the reply index without sorting the union.
        let replies: BTreeSet<String> = connection.prepare(
            "SELECT message_id FROM messages WHERE network_id=?1 AND conversation_id=?2 AND in_reply_to=?3 AND role='assistant' UNION ALL SELECT message_id FROM messages WHERE network_id=?1 AND conversation_id=?2 AND message_id=?3 AND role='assistant' UNION ALL SELECT steered_into FROM messages WHERE network_id=?1 AND conversation_id=?2 AND message_id=?3 AND steered_into IS NOT NULL",
        )?.query_map(params![network, conversation, message_id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        for reply in replies {
            if refresh_reply_target(connection, network, conversation, &reply)? {
                changed.insert(reply);
            }
        }
    }
    Ok(())
}

fn refresh_reply_target(
    connection: &Connection,
    network: &str,
    conversation: &str,
    message_id: &str,
) -> Result<bool> {
    let Some((author, in_reply_to, previous)) = connection.query_row(
        "SELECT author,in_reply_to,target FROM messages WHERE network_id=? AND conversation_id=? AND message_id=? AND role='assistant'",
        params![network, conversation, message_id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?)),
    ).optional()? else { return Ok(false) };
    let mut target: Option<String> = connection.query_row(
        "SELECT COALESCE((SELECT target FROM messages WHERE network_id=?1 AND conversation_id=?2 AND message_id=?4),(SELECT target FROM messages WHERE network_id=?1 AND conversation_id=?2 AND steered_into=?3 AND role='user' AND target IS NOT NULL ORDER BY rank LIMIT 1))",
        params![network, conversation, message_id, in_reply_to],
        |row| row.get(0),
    )?;
    if let Some(in_reply_to) = in_reply_to
        && let Some(assignment) = workspace_assignment_from(connection, network, &in_reply_to)?
        && assignment.execution_node == author
        && bot_scope(connection, network, &assignment.bot_id)? == conversation
    {
        target = Some(serde_json::to_string(&InputTarget::Task {
            task_id: assignment.task_id,
        })?);
    }
    if target == previous {
        return Ok(false);
    }
    connection.execute(
        "UPDATE messages SET target=? WHERE network_id=? AND conversation_id=? AND message_id=?",
        params![target, network, conversation, message_id],
    )?;
    Ok(true)
}

pub(crate) fn refresh_question_targets(
    connection: &Connection,
    network: &str,
    question_id: &str,
) -> Result<()> {
    let answers: Vec<(String, String)> = connection.prepare(
        "SELECT conversation_id,message_id FROM messages WHERE network_id=? AND answers=? AND role='user'",
    )?.query_map(params![network, question_id], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    for (conversation, message_id) in answers {
        refresh_reply_targets(connection, network, &conversation, &message_id)?;
    }
    Ok(())
}

impl Store {
    pub fn workspace_task(&self, network: &str, task_id: &str) -> Result<Option<WorkspaceTask>> {
        workspace_task_from(&self.connection, network, task_id)
    }
    pub fn workspace_assignment(
        &self,
        network: &str,
        assignment_id: &str,
    ) -> Result<Option<Assignment>> {
        workspace_assignment_from(&self.connection, network, assignment_id)
    }
    pub fn workspace_state(
        &self,
        network: &str,
        channel_id: Option<&str>,
        task_id: Option<&str>,
        limit: usize,
    ) -> Result<WorkspaceState> {
        let stamp = self.snapshot_stamp()?;
        let indexed = read_indexed_graph_from_db(&self.connection, network, stamp)?;
        let graph = &indexed.graph;
        if let Some(channel_id) = channel_id {
            graph.channel(channel_id)?;
        }
        if let Some(task_id) = task_id {
            ensure!(graph.tasks.contains_key(task_id), "task not found");
        }
        let mut tasks: Vec<_> = if let Some(tid) = task_id {
            graph
                .tasks
                .get(tid)
                .filter(|task| channel_id.is_none_or(|id| task.channel_id.as_deref() == Some(id)))
                .cloned()
                .into_iter()
                .collect()
        } else {
            graph
                .tasks
                .values()
                .filter(|task| channel_id.is_none_or(|id| task.channel_id.as_deref() == Some(id)))
                .cloned()
                .collect()
        };
        tasks.sort_by(|left, right| {
            right
                .updated_at_ms
                .cmp(&left.updated_at_ms)
                .then(left.task_id.cmp(&right.task_id))
        });
        let truncated = tasks.len() > limit;
        tasks.truncate(limit);
        let ids: BTreeSet<&str> = tasks.iter().map(|task| task.task_id.as_str()).collect();
        let mut channels: Vec<_> = graph
            .channels
            .values()
            .filter(|channel| {
                channel_id.is_none_or(|id| channel.channel_id == id)
                    && task_id.is_none_or(|_| {
                        tasks.iter().any(|task| {
                            task.channel_id.as_deref() == Some(channel.channel_id.as_str())
                        })
                    })
            })
            .cloned()
            .collect();
        let mut assignments: Vec<_> = graph
            .assignments
            .values()
            .filter(|assignment| ids.contains(assignment.task_id.as_str()))
            .cloned()
            .collect();
        channels.truncate(limit);
        assignments.sort_by(|left, right| {
            left.created_at_ms
                .cmp(&right.created_at_ms)
                .then(left.assignment_id.cmp(&right.assignment_id))
        });
        let inputs = if task_id.is_some() || channel_id.is_some() {
            let mut indices = Vec::new();
            for tid in &ids {
                if let Some(list) = indexed.inputs_by_task.get(*tid) {
                    indices.extend_from_slice(list);
                }
            }
            if ids.len() > 1 {
                indices.sort_unstable();
            }
            let mut out = Vec::with_capacity(indices.len());
            for index in indices {
                let message_id = &graph.queue_order[index];
                let control = graph
                    .inputs
                    .get(message_id)
                    .context("queue input projection is missing")?;
                out.push(queued_input_from_control(
                    &self.connection,
                    network,
                    index,
                    control,
                )?);
            }
            out
        } else if !indexed.unscoped_inputs.is_empty() || !ids.is_empty() {
            let mut indices = indexed.unscoped_inputs.clone();
            for tid in &ids {
                if let Some(list) = indexed.inputs_by_task.get(*tid) {
                    indices.extend_from_slice(list);
                }
            }
            indices.sort_unstable();
            let mut out = Vec::with_capacity(indices.len());
            for index in indices {
                let message_id = &graph.queue_order[index];
                let control = graph
                    .inputs
                    .get(message_id)
                    .context("queue input projection is missing")?;
                out.push(queued_input_from_control(
                    &self.connection,
                    network,
                    index,
                    control,
                )?);
            }
            out
        } else {
            queued_inputs_filtered(&self.connection, network, graph, |_| false)?
        };
        Ok(WorkspaceState {
            inputs,
            channels,
            tasks,
            assignments,
            coverage: WorkspaceCoverage { limit, truncated },
        })
    }
    /// Whether `reply` answers a user input, steered into it, that targets a task in scope.
    /// `role='user' AND target IS NOT NULL` is the predicate of the partial index
    /// `messages_steered`, so only those inputs are read.
    fn reply_to_input_in_scope(
        &self,
        network: &str,
        conversation: &str,
        reply: &str,
        task_matches: impl Fn(&str) -> bool,
    ) -> Result<bool> {
        let mut statement = self.connection.prepare_cached(
            "SELECT target FROM messages WHERE network_id=? AND conversation_id=? AND steered_into=? AND role='user' AND target IS NOT NULL",
        )?;
        let mut rows = statement.query(params![network, conversation, reply])?;
        while let Some(row) = rows.next()? {
            let target: InputTarget = serde_json::from_str(&row.get::<_, String>(0)?)?;
            if target_task(&target).is_some_and(&task_matches) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(super) fn workspace_history_events_limited(
        &self,
        network: &str,
        channel_id: Option<&str>,
        task_id: Option<&str>,
        before: Option<&str>,
        max_items: usize,
        query: Option<&str>,
    ) -> Result<Vec<(String, WorkspaceHistoryItem)>> {
        const BATCH: usize = 128;
        let graph = read_graph(&self.connection, network)?;
        if let Some(channel_id) = channel_id {
            graph.channel(channel_id)?;
        }
        if let Some(task_id) = task_id {
            let task = graph.tasks.get(task_id).context("task not found")?;
            ensure!(
                channel_id.is_none_or(|id| task.channel_id.as_deref() == Some(id)),
                "task is outside the channel"
            );
        }
        let task_matches = |id: &str| {
            graph.tasks.get(id).is_some_and(|task| {
                task_id.is_none_or(|wanted| id == wanted)
                    && channel_id.is_none_or(|wanted| task.channel_id.as_deref() == Some(wanted))
            })
        };
        let work_ids: BTreeSet<_> = graph
            .assignments
            .values()
            .filter(|assignment| task_matches(&assignment.task_id))
            .filter_map(|assignment| assignment.work_id.as_deref())
            .collect();
        let mut statement = self.connection.prepare("SELECT hash,envelope,lamport FROM events WHERE network_id=?1 AND effective=1 AND kind IN ('workspace_commanded','input_posted','message_posted','work_dispatched','work_progress','work_finished') ORDER BY lamport DESC,created_at_ms DESC,hash DESC LIMIT ?2 OFFSET ?3")?;
        let mut offset = 0usize;
        let mut events = Vec::new();
        let mut boundary_seen = before.is_none();
        'batches: loop {
            let mut rows =
                statement.query(rusqlite::params![network, BATCH as u64, offset as u64])?;
            let mut count = 0usize;
            while let Some(row) = rows.next()? {
                count += 1;
                let hash: String = row.get(0)?;
                let envelope: String = row.get(1)?;
                let lamport: u64 = row.get(2)?;
                let envelope: SignedEvent = serde_json::from_str(&envelope)?;
                let event: Event = serde_json::from_str(&envelope.canonical_body)?;
                let rank = crate::store::rank(lamport, event.created_at_ms, &hash);
                if let Some(before) = before {
                    if rank == before {
                        boundary_seen = true;
                        continue;
                    }
                    if !boundary_seen {
                        continue;
                    }
                }
                let matches = match &event.body {
                    EventBody::InputPosted { target, .. } => {
                        target_task(target).is_some_and(task_matches)
                    }
                    EventBody::MessagePosted { message_id, .. } => {
                        message_target_from(&self.connection, network, &event.scope_id, message_id)?
                            .as_ref()
                            .and_then(target_task)
                            .is_some_and(task_matches)
                            || self.reply_to_input_in_scope(
                                network,
                                &event.scope_id,
                                message_id,
                                task_matches,
                            )?
                    }
                    EventBody::WorkspaceCommanded {
                        command,
                        command_id,
                        ..
                    } => {
                        let effective = graph.commands.get(command_id).is_some_and(|result| {
                            result.event_hash == hash && result.error.is_none()
                        });
                        effective
                            && match command {
                                WorkspaceCommand::ControlInput { message_id, .. } => {
                                    graph.inputs.get(message_id).is_some_and(|input| {
                                        target_task(&input.target).is_some_and(task_matches)
                                    })
                                }
                                WorkspaceCommand::AssignmentProgress { assignment_id, .. } => graph
                                    .assignments
                                    .get(assignment_id)
                                    .is_some_and(|assignment| task_matches(&assignment.task_id)),
                                _ => {
                                    if let Some(task) = command.task_id() {
                                        task_matches(task)
                                    } else {
                                        task_id.is_none()
                                            && channel_id
                                                .is_none_or(|id| command.channel_id() == Some(id))
                                    }
                                }
                            }
                    }
                    body => {
                        if let Some(id) = body.work_id() {
                            let conversation: Option<String> = self
                            .connection
                            .query_row(
                                "SELECT conversation_id FROM works WHERE network_id=? AND work_id=?",
                                params![network, id],
                                |row| row.get(0),
                            )
                            .optional()?;
                            if conversation.as_deref() != Some(event.scope_id.as_str()) {
                                false
                            } else {
                                work_ids.contains(id)
                                    || self
                                        .work_input_target(network, &event.scope_id, id)?
                                        .as_ref()
                                        .and_then(target_task)
                                        .is_some_and(task_matches)
                            }
                        } else {
                            false
                        }
                    }
                };
                if matches {
                    let speaker = history_speaker(&self.connection, network, &graph, &event)?;
                    let item = WorkspaceHistoryItem {
                        speaker,
                        event_hash: hash,
                        created_at_ms: event.created_at_ms,
                        scope_id: event.scope_id,
                        kind: event.body.kind().into(),
                        body: event.body,
                    };
                    let visible = match &item.body {
                        EventBody::InputPosted { message_id, .. }
                        | EventBody::MessagePosted { message_id, .. } => self
                            .message(network, &item.scope_id, message_id)?
                            .is_some_and(|message| message.event_hash == item.event_hash),
                        _ => true,
                    };
                    let matches_query = query.is_none_or(|query| {
                        let text = match &item.body {
                            EventBody::InputPosted { text, .. }
                            | EventBody::MessagePosted { text, .. }
                            | EventBody::WorkspaceCommanded {
                                command: WorkspaceCommand::PostChannelMessage { text, .. },
                                ..
                            } => text,
                            _ => return false,
                        };
                        text.to_lowercase().contains(query)
                    });
                    if visible && matches_query {
                        events.push((rank, item));
                        if events.len() >= max_items {
                            break 'batches;
                        }
                    }
                }
            }
            if count < BATCH {
                break;
            }
            offset += count;
        }
        ensure!(boundary_seen, "history changed; refresh history");
        events.reverse();
        Ok(events)
    }
}

impl Store {
    pub fn workspace_active_assignments(&self, network: &str) -> Result<Vec<Assignment>> {
        Ok(read_graph(&self.connection, network)?
            .assignments
            .into_values()
            .filter(|assignment| {
                !matches!(
                    assignment.state,
                    AssignmentState::Completed | AssignmentState::Stopped
                )
            })
            .collect())
    }
}

impl Store {
    pub fn workspace_command_recorded(&self, network: &str, command_id: &str) -> Result<bool> {
        Ok(read_graph(&self.connection, network)?
            .commands
            .contains_key(command_id))
    }
}

pub(super) fn history_speaker(
    connection: &Connection,
    network: &str,
    graph: &Graph,
    event: &Event,
) -> Result<WorkspaceSpeaker> {
    if let Some(attestation) = event.body.attestation() {
        return Ok(WorkspaceSpeaker::Human {
            device_id: attestation.device_id.clone(),
        });
    }
    let bot = match &event.body {
        EventBody::WorkspaceCommanded {
            command: WorkspaceCommand::AssignmentProgress { assignment_id, .. },
            ..
        } => graph
            .assignments
            .get(assignment_id)
            .filter(|assignment| assignment.execution_node == event.author)
            .map(|assignment| assignment.bot_id.clone()),
        EventBody::WorkspaceCommanded {
            acting_assignment: Some(id),
            ..
        } => graph
            .assignments
            .get(id)
            .filter(|assignment| assignment.execution_node == event.author)
            .map(|assignment| assignment.bot_id.clone()),
        EventBody::WorkspaceCommanded {
            cause: Some(cause), ..
        } => connection
            .query_row(
                "SELECT bot_id FROM bots WHERE network_id=? AND conversation_id=?",
                params![network, cause.conversation_id],
                |row| row.get(0),
            )
            .optional()?,
        EventBody::MessagePosted {
            role: Role::Assistant,
            ..
        } => {
            let known = log::CausalClock::before(connection, network, event)?;
            if owner_at(connection, network, &known, &event.scope_id)
                .is_ok_and(|(owner, _)| owner == event.author)
            {
                connection
                    .query_row(
                        "SELECT bot_id FROM bots WHERE network_id=? AND conversation_id=?",
                        params![network, event.scope_id],
                        |row| row.get(0),
                    )
                    .optional()?
            } else {
                None
            }
        }
        body => body
            .work_id()
            .and_then(|work| {
                graph.assignments.values().find(|assignment| {
                    assignment.work_id.as_deref() == Some(work)
                        && assignment.execution_node == event.author
                })
            })
            .map(|assignment| assignment.bot_id.clone()),
    };
    Ok(bot.map_or_else(
        || WorkspaceSpeaker::Node {
            device_id: event.author.clone(),
        },
        |bot_id| WorkspaceSpeaker::Bot { bot_id },
    ))
}

#[cfg(test)]
mod steered_scope_tests {
    use super::*;
    use crate::store::Store;
    use vibeface_protocol::workspace::InputTarget;

    fn input(
        store: &Store,
        id: &str,
        steered_into: &str,
        target: Option<InputTarget>,
    ) -> Result<()> {
        store.connection.execute(
            "INSERT INTO messages(network_id,conversation_id,message_id,event_hash,rank,author,role,text,created_at_ms,attachments,steered_into,target)
             VALUES('net','conv',?1,?1,?1,'author','user','text',1,'[]',?2,?3)",
            params![id, steered_into, target.map(|t| serde_json::to_string(&t).unwrap())],
        )?;
        Ok(())
    }

    #[test]
    fn a_steered_reply_belongs_only_to_the_scope_of_the_input_steered_into_it() -> Result<()> {
        let store = Store::open(":memory:")?;
        input(
            &store,
            "in-one",
            "reply-one",
            Some(InputTarget::Task {
                task_id: "task-one".into(),
            }),
        )?;
        input(
            &store,
            "in-two",
            "reply-two",
            Some(InputTarget::Task {
                task_id: "task-two".into(),
            }),
        )?;
        input(
            &store,
            "in-main",
            "reply-main",
            Some(InputTarget::BotMain {
                bot_id: "bot".into(),
            }),
        )?;
        input(&store, "in-none", "reply-none", None)?;
        let in_task_one = |id: &str| id == "task-one";
        let reply = |reply: &str| store.reply_to_input_in_scope("net", "conv", reply, in_task_one);
        assert!(reply("reply-one")?);
        assert!(
            !reply("reply-two")?,
            "another task's steered reply must not leak in"
        );
        assert!(
            !reply("reply-main")?,
            "a reply to a bot-main input is not a task reply"
        );
        assert!(
            !reply("reply-none")?,
            "an input without a target has no scope"
        );
        assert!(!reply("reply-unknown")?);
        assert!(
            !store.reply_to_input_in_scope(
                "net",
                "other-conversation",
                "reply-one",
                in_task_one
            )?,
            "the conversation is part of the key"
        );
        Ok(())
    }
}
