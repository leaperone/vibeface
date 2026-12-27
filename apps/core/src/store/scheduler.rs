//! The owner's local scheduling state. A job is keyed by its trigger, and its reply is written
//! in the same transaction that ends it, so nothing is published twice or lost.
use super::{Store, authorize_node_from, conversation_from, log, message_from};
use crate::{crypto::LocalIdentity, model::*, providers::Provider, scheduling::*};
use anyhow::{Context as _, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};
use vibeface_bridge::failure::{ExecFailure, ProviderStage};

const JOB_COLUMNS: &str = "conversation_id,trigger,kind,sequence,basis,reply_to,message_id,state,attempt_id,attempt_boot,attempt_permission,detail,failure,runtime,tool_calls,scope,accepted_at_ms";

/// Kept only by the live consumer; a restarted process cannot refund an old attempt.
pub(crate) struct SchedulerBudgetReservation {
    network: String,
    conversation: String,
    trigger: String,
    attempt: ManagerAttempt,
    day: String,
    units: u64,
}

/// The day's automatic turns ran out before this turn could take one; its job is queued again.
#[derive(Debug)]
pub(crate) struct BudgetExhausted;

impl std::fmt::Display for BudgetExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("daily model budget exhausted")
    }
}

impl std::error::Error for BudgetExhausted {}

/// The UTC day a reservation found used up, at the limit it was held to. Jobs that need the
/// budget stay queued while it stands: until the day ends, a refund makes room, or this process
/// (which may come back with another limit) is gone.
#[derive(serde::Serialize, serde::Deserialize)]
struct BudgetHold {
    day: String,
    limit: u64,
    boot: String,
}

fn budget_hold_key(network: &str) -> String {
    format!("scheduler-budget-hold:{network}")
}

fn budget_exhausted_from(connection: &Connection, network: &str) -> Result<bool> {
    let hold: Option<String> = connection
        .query_row(
            "SELECT value FROM identity_meta WHERE key=?",
            [budget_hold_key(network)],
            |row| row.get(0),
        )
        .optional()?;
    let Some(hold) = hold else {
        return Ok(false);
    };
    let hold: BudgetHold = serde_json::from_str(&hold)?;
    if hold.boot != crate::scheduler::boot_id() {
        return Ok(false);
    }
    Ok(connection.query_row(
        "SELECT ?2=date(?3/1000,'unixepoch') AND COALESCE(
            (SELECT used FROM budget_days WHERE network_id=?1 AND day=?2),0)>=?4",
        params![network, hold.day, crate::clock::now_ms(), hold.limit],
        |row| row.get(0),
    )?)
}

struct DbJobRow {
    conversation_id: String,
    trigger: String,
    kind: String,
    sequence: u64,
    basis: String,
    reply_to: String,
    message_id: String,
    state: String,
    attempt_id: Option<String>,
    attempt_boot: Option<String>,
    attempt_permission: Option<u64>,
    detail: Option<String>,
    failure: Option<String>,
    runtime: Option<String>,
    tool_calls: bool,
    scope: String,
    accepted_at_ms: i64,
    pending_check: bool,
}

impl DbJobRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            conversation_id: row.get("conversation_id")?,
            trigger: row.get("trigger")?,
            kind: row.get("kind")?,
            sequence: row.get("sequence")?,
            basis: row.get("basis")?,
            reply_to: row.get("reply_to")?,
            message_id: row.get("message_id")?,
            state: row.get("state")?,
            attempt_id: row.get("attempt_id")?,
            attempt_boot: row.get("attempt_boot")?,
            attempt_permission: row.get("attempt_permission")?,
            detail: row.get("detail")?,
            failure: row.get("failure")?,
            runtime: row.get("runtime")?,
            tool_calls: row.get("tool_calls")?,
            scope: row.get("scope")?,
            accepted_at_ms: row.get("accepted_at_ms")?,
            pending_check: row.get("pending_check")?,
        })
    }
}

impl TryFrom<DbJobRow> for SchedulerJob {
    type Error = anyhow::Error;

    fn try_from(row: DbJobRow) -> Result<Self> {
        let DbJobRow {
            conversation_id,
            trigger,
            kind,
            sequence,
            basis,
            reply_to,
            message_id,
            state,
            attempt_id: id,
            attempt_boot: boot,
            attempt_permission: permission,
            detail,
            failure,
            runtime,
            tool_calls,
            scope,
            accepted_at_ms,
            pending_check,
        } = row;
        let attempt = match (id, boot, permission) {
            (Some(id), Some(boot), Some(permission_version)) => Some(ManagerAttempt {
                id,
                boot,
                permission_version,
            }),
            _ => None,
        };
        let attempt_or = || attempt.clone().context("scheduler job attempt missing");
        let detail = detail.unwrap_or_default();
        let failure = || -> Result<ExecFailure> {
            Ok(ExecFailure {
                kind: super::enum_from(
                    failure
                        .as_deref()
                        .context("scheduler job failure missing")?,
                )?,
                detail: detail.clone(),
            })
        };
        let state = match state.as_str() {
            "queued" => JobState::Queued,
            "claimed" => JobState::Claimed {
                attempt: attempt_or()?,
            },
            "running" => JobState::Running {
                attempt: attempt_or()?,
            },
            "cancelling" => JobState::Cancelling {
                attempt: attempt_or()?,
            },
            "reconciling" => JobState::Reconciling {
                attempt: attempt_or()?,
                failure: failure()?,
            },
            "completed" => JobState::Completed {
                attempt: attempt_or()?,
            },
            "failed" => JobState::Failed {
                attempt: attempt_or()?,
                failure: failure()?,
            },
            "cancelled" => JobState::Cancelled {
                attempt,
                evidence: detail,
            },
            "interrupted" => JobState::Interrupted {
                attempt: attempt_or()?,
                failure: failure()?,
            },
            "steering" | "steered" => {
                let steer: JobState = serde_json::from_str(&detail)?;
                ensure!(steer.name() == state, "scheduler job steer state mismatch");
                steer
            }
            other => bail!("unknown scheduler job state {other}"),
        };
        Ok(SchedulerJob {
            conversation_id,
            scope: SessionScope::from_storage_key(&scope)?,
            trigger,
            kind: super::enum_from(&kind)?,
            sequence,
            basis: serde_json::from_str(&basis)?,
            reply_to,
            message_id,
            runtime: runtime
                .map(|value| serde_json::from_str(&value))
                .transpose()?,
            tool_calls,
            pending_check,
            accepted_at_ms,
            state,
        })
    }
}

fn query_jobs(
    connection: &Connection,
    filter: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<SchedulerJob>> {
    query_jobs_ordered(connection, filter, params, "sequence")
}
fn query_jobs_ordered(
    connection: &Connection,
    filter: &str,
    params: impl rusqlite::Params,
    order: &str,
) -> Result<Vec<SchedulerJob>> {
    let mut statement = connection.prepare(&format!(
        "SELECT {JOB_COLUMNS},EXISTS(SELECT 1 FROM pending_checks p WHERE p.attempt_id=scheduler_jobs.attempt_id) AS pending_check FROM scheduler_jobs WHERE {filter} ORDER BY {order}"
    ))?;
    let rows = statement
        .query_map(params, DbJobRow::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter().map(SchedulerJob::try_from).collect()
}

fn accepted_steering_jobs(
    connection: &Connection,
    job: &SchedulerJob,
) -> Result<Vec<SchedulerJob>> {
    let Some(attempt) = job.state.attempt() else {
        return Ok(vec![]);
    };
    let mut inputs = query_jobs(
        connection,
        "conversation_id=? AND state IN ('steering','steered')",
        [&job.conversation_id],
    )?;
    inputs.retain(|input| {
        matches!(&input.state,
            JobState::Steering { into, receipt: Some(_), .. }
            | JobState::Steered { into, receipt: Some(_), .. }
            if into.attempt_id == attempt.id)
    });
    Ok(inputs)
}

fn load_job(
    connection: &Connection,
    conversation: &str,
    trigger: &str,
) -> Result<Option<SchedulerJob>> {
    Ok(query_jobs(
        connection,
        "conversation_id=? AND trigger=?",
        params![conversation, trigger],
    )?
    .pop())
}

fn attachment_sources_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    hash: &str,
) -> Result<Vec<HashedEvent>> {
    let mut statement=connection.prepare("SELECT e.hash,e.envelope FROM events e JOIN event_blobs b ON b.network_id=e.network_id AND b.hash=e.hash WHERE e.network_id=? AND e.scope_id=? AND b.blob=? AND e.effective=1")?;
    let rows = statement
        .query_map(params![network, conversation, hash], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(hash, envelope)| {
            let signed: SignedEvent = serde_json::from_str(&envelope)?;
            Ok(HashedEvent {
                hash,
                event: serde_json::from_str(&signed.canonical_body)?,
            })
        })
        .collect()
}

fn queued_jobs(connection: &Connection, conversation: &str) -> Result<Vec<SchedulerJob>> {
    query_jobs(
        connection,
        "conversation_id=? AND state='queued'",
        [conversation],
    )
}

pub(crate) fn workspace_input_editable_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    message_id: &str,
) -> Result<bool> {
    let Some(input) =
        super::workspace::queued_workspace_input_from(connection, network, message_id)?
    else {
        return Ok(false);
    };
    if input.conversation_id != conversation || input.cancelled {
        return Ok(false);
    }
    let unresolved:bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM scheduler_outbox WHERE conversation_id=?1 AND trigger=?2) OR EXISTS(SELECT 1 FROM pending_checks WHERE conversation_id=?1 AND trigger=?2)",
        params![conversation,message_trigger(message_id)], |row| row.get(0),
    )?;
    if unresolved {
        return Ok(false);
    }
    match load_job(connection, conversation, &message_trigger(message_id))? {
        Some(job) => Ok(job.state == JobState::Queued && job.runtime.is_none() && !job.tool_calls),
        None => {
            let steered:bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE network_id=? AND conversation_id=? AND message_id=? AND steered_into IS NOT NULL)",params![network,conversation,message_id],|row|row.get(0))?;
            Ok(!steered)
        }
    }
}

pub(crate) fn workspace_input_releasable_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    message_id: &str,
) -> Result<bool> {
    if workspace_input_editable_from(connection, network, conversation, message_id)? {
        return Ok(true);
    }
    let Some(input) =
        super::workspace::queued_workspace_input_from(connection, network, message_id)?
    else {
        return Ok(false);
    };
    if input.conversation_id != conversation || input.cancelled {
        return Ok(false);
    }
    let blocked: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM scheduler_outbox WHERE conversation_id=?1 AND trigger=?2) OR EXISTS(SELECT 1 FROM pending_checks WHERE conversation_id=?1 AND trigger=?2) OR EXISTS(SELECT 1 FROM messages WHERE network_id=?3 AND conversation_id=?1 AND message_id=?4 AND steered_into IS NOT NULL)",
        params![conversation, message_trigger(message_id), network, message_id],
        |row| row.get(0),
    )?;
    if blocked
        || !load_job(connection, conversation, &message_trigger(message_id))?
            .is_some_and(|job| job.retryable())
    {
        return Ok(false);
    }
    let resolved = super::workspace::resolve_input_target_from(
        connection,
        network,
        &input.input.route.target,
    )?;
    super::workspace::workspace_input_release_allowed_from(
        connection,
        network,
        &resolved.owner_node,
        message_id,
    )
}

pub(crate) fn apply_workspace_input_control_from(
    connection: &Connection,
    network: &str,
    local: &str,
    message_id: &str,
) -> Result<()> {
    let input = super::workspace::queued_workspace_input_from(connection, network, message_id)?
        .context("input not found")?;
    let resolved = super::workspace::resolve_input_target_from(
        connection,
        network,
        &input.input.route.target,
    )?;
    ensure!(
        resolved.owner_node == local,
        "only the input owner applies queue controls"
    );
    let release =
        log::event_from(connection, network, &input.control_event)?.is_some_and(|event| {
            matches!(event.body, EventBody::WorkspaceCommanded {
            command: crate::workspace::WorkspaceCommand::ControlInput {
                message_id: controlled,
                action: crate::workspace::InputControl::Release,
                ..
            }, ..
        } if controlled == message_id)
        });
    let release_key = format!("workspace-input-release:{}", input.control_event);
    if release {
        let applied: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_meta WHERE key=?)",
            [&release_key],
            |row| row.get(0),
        )?;
        if applied {
            return Ok(());
        }
    }
    if let Some(mut job) = load_job(
        connection,
        &input.conversation_id,
        &message_trigger(message_id),
    )? {
        if release && job.retryable() {
            ensure!(
                workspace_input_releasable_from(
                    connection,
                    network,
                    &input.conversation_id,
                    message_id,
                )?,
                "input is not safe to release"
            );
            job.state = JobState::Queued;
            job.runtime = None;
            job.pending_check = false;
            // A retried input queues behind what waits now, not at its first place.
            job.accepted_at_ms = accept_time_from(connection)?;
            job.basis = log::version_vector_from(connection, network)?;
            job.message_id = format!(
                "reply-{}",
                crate::crypto::digest(&serde_json::to_vec(&(
                    &input.conversation_id,
                    &input.control_event,
                ))?)
            );
        } else {
            ensure!(
                job.state == JobState::Queued && job.runtime.is_none() && !job.tool_calls,
                "input has already started"
            );
        }
        if input.cancelled {
            job.state = JobState::Cancelled {
                attempt: None,
                evidence: "cancelled_before_delivery".into(),
            };
        }
        job.sequence = input.effective_order;
        save_job(connection, &job)?;
    } else if !input.cancelled && !input.deferred {
        admit_from(
            connection,
            network,
            &input.conversation_id,
            &message_trigger(message_id),
            TriggerKind::Human,
            message_id,
        )?;
    }
    for mut job in queued_jobs(connection, &input.conversation_id)? {
        if let Some(effective) =
            super::workspace::queued_workspace_input_from(connection, network, &job.reply_to)?
        {
            job.sequence = effective.effective_order;
            save_job(connection, &job)?;
        }
    }
    if release {
        connection.execute(
            "INSERT INTO identity_meta(key,value) VALUES(?,?)",
            params![release_key, message_id],
        )?;
    }
    Ok(())
}

fn steer_host_may_still_consume(state: &JobState) -> bool {
    matches!(
        state,
        JobState::Claimed { .. } | JobState::Running { .. } | JobState::Cancelling { .. }
    )
}

fn save_job(connection: &Connection, job: &SchedulerJob) -> Result<()> {
    let attempt = job.state.attempt();
    let failure = match &job.state {
        JobState::Failed { failure, .. }
        | JobState::Interrupted { failure, .. }
        | JobState::Reconciling { failure, .. } => Some(failure),
        _ => None,
    };
    let detail = match &job.state {
        JobState::Failed { failure, .. }
        | JobState::Interrupted { failure, .. }
        | JobState::Reconciling { failure, .. } => Some(failure.detail.clone()),
        JobState::Cancelled { evidence, .. } => Some(evidence.clone()),
        JobState::Steering { .. } | JobState::Steered { .. } => {
            Some(serde_json::to_string(&job.state)?)
        }
        _ => None,
    };
    connection.execute(
        &format!(
            "INSERT INTO scheduler_jobs({JOB_COLUMNS}) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(conversation_id,trigger) DO UPDATE SET
             kind=excluded.kind,sequence=excluded.sequence,basis=excluded.basis,
             reply_to=excluded.reply_to,message_id=excluded.message_id,state=excluded.state,
             attempt_id=excluded.attempt_id,attempt_boot=excluded.attempt_boot,
             attempt_permission=excluded.attempt_permission,detail=excluded.detail,
             failure=excluded.failure,runtime=excluded.runtime,tool_calls=excluded.tool_calls,scope=excluded.scope,
             accepted_at_ms=excluded.accepted_at_ms"
        ),
        params![
            job.conversation_id,
            job.trigger,
            super::enum_text(&job.kind),
            job.sequence,
            serde_json::to_string(&job.basis)?,
            job.reply_to,
            job.message_id,
            job.state.name(),
            attempt.map(|a| &a.id),
            attempt.map(|a| &a.boot),
            attempt.map(|a| a.permission_version),
            detail,
            failure.map(|f| super::enum_text(&f.kind)),
            job.runtime
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            job.tool_calls,
            job.scope.storage_key(),
            job.accepted_at_ms,
        ],
    )?;
    Ok(())
}

/// The acceptance time of a job admitted now: later than every job still waiting, even when the
/// clock stepped back.
fn accept_time_from(connection: &Connection) -> Result<i64> {
    let waiting: Option<i64> = connection.query_row(
        "SELECT MAX(accepted_at_ms) FROM scheduler_jobs WHERE state='queued'",
        [],
        |row| row.get(0),
    )?;
    Ok(crate::clock::now_ms().max(waiting.map_or(0, |waiting| waiting.saturating_add(1))))
}

const SESSION_COLUMNS: &str = "conversation_id,next_sequence,active,native_id,covers,owner_epoch,stable_fingerprint,permission_version,native_token,shown,scope,runtime_fingerprint,provider,sdk_config,session_generation,handoff_revision,handoff_source,parked_at";

fn query_sessions(
    connection: &Connection,
    filter: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<SchedulerSession>> {
    let mut statement = connection.prepare(&format!(
        "SELECT {SESSION_COLUMNS} FROM scheduler_sessions WHERE {filter} ORDER BY conversation_id,scope"
    ))?;
    let rows = statement
        .query_map(params, |r| {
            Ok((
                SchedulerSession {
                    conversation_id: r.get(0)?,
                    next_sequence: r.get(1)?,
                    active: r.get(2)?,
                    native_id: r.get(3)?,
                    native_token: r.get(8)?,
                    covers: VersionVector::new(),
                    owner_epoch: r.get(5)?,
                    stable_fingerprint: r.get(6)?,
                    permission_version: r.get(7)?,
                    shown: Default::default(),
                    parked_at: None,
                    scope: SessionScope::Main,
                    runtime_fingerprint: r.get(11)?,
                    provider: None,
                    sdk_config: None,
                    session_generation: r.get(14)?,
                    handoff_revision: r.get(15)?,
                    handoff_source: VersionVector::new(),
                },
                r.get::<_, String>(4)?,
                r.get::<_, String>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, Option<String>>(12)?,
                r.get::<_, Option<String>>(13)?,
                r.get::<_, String>(16)?,
                r.get::<_, Option<String>>(17)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(
            |(session, covers, shown, scope, provider, sdk_config, handoff_source, parked_at)| {
                Ok(SchedulerSession {
                    covers: serde_json::from_str(&covers)?,
                    shown: serde_json::from_str(&shown)?,
                    parked_at: parked_at.as_deref().map(serde_json::from_str).transpose()?,
                    scope: SessionScope::from_storage_key(&scope)?,
                    provider: provider.as_deref().map(super::enum_from).transpose()?,
                    sdk_config,
                    handoff_source: serde_json::from_str(&handoff_source)?,
                    ..session
                })
            },
        )
        .collect()
}

fn load_scoped_session(connection: &Connection, key: &SessionKey) -> Result<SchedulerSession> {
    Ok(query_sessions(
        connection,
        "conversation_id=? AND scope=?",
        params![key.conversation_id, key.scope.storage_key()],
    )?
    .pop()
    .unwrap_or_else(|| SchedulerSession::in_scope(&key.conversation_id, key.scope.clone())))
}

#[cfg(test)]
fn load_session(connection: &Connection, conversation: &str) -> Result<SchedulerSession> {
    load_scoped_session(
        connection,
        &SessionKey {
            conversation_id: conversation.into(),
            scope: SessionScope::Main,
        },
    )
}

fn load_job_session(connection: &Connection, job: &SchedulerJob) -> Result<SchedulerSession> {
    load_scoped_session(connection, &job.session_key())
}

fn save_session(connection: &Connection, session: &SchedulerSession) -> Result<()> {
    connection.execute(
        &format!(
            "INSERT INTO scheduler_sessions({SESSION_COLUMNS}) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(conversation_id,scope) DO UPDATE SET
               next_sequence=MAX(scheduler_sessions.next_sequence,excluded.next_sequence), active=excluded.active,
               native_id=excluded.native_id, covers=excluded.covers, owner_epoch=excluded.owner_epoch,
               stable_fingerprint=excluded.stable_fingerprint, permission_version=excluded.permission_version,
               native_token=excluded.native_token, shown=excluded.shown, runtime_fingerprint=excluded.runtime_fingerprint,
               provider=excluded.provider, sdk_config=excluded.sdk_config, session_generation=excluded.session_generation,
               handoff_revision=excluded.handoff_revision, handoff_source=excluded.handoff_source,
               parked_at=excluded.parked_at"
        ),
        params![
            session.conversation_id,
            session.next_sequence,
            session.active,
            session.native_id,
            serde_json::to_string(&session.covers)?,
            session.owner_epoch,
            session.stable_fingerprint,
            session.permission_version,
            session.native_token,
            serde_json::to_string(&session.shown)?,
            session.scope.storage_key(),
            session.runtime_fingerprint,
            session.provider.map(|provider| super::enum_text(&provider)),
            session.sdk_config,
            session.session_generation,
            session.handoff_revision,
            serde_json::to_string(&session.handoff_source)?,
            session
                .parked_at
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        ],
    )?;
    Ok(())
}

fn context_projection_from(
    connection: &Connection,
    session: &SchedulerSession,
) -> Result<Option<ContextProjection>> {
    let Some(mut context) = session.shown.context.clone() else {
        return Ok(None);
    };
    let pending_generation = context
        .session_status
        .as_ref()
        .is_some_and(|status| status.pending_generation);
    context.session_status = Some(SessionStatusProjection {
        resumable: !matches!(session.scope, SessionScope::Routine { .. })
            && session.native_id.is_some()
            && !session.covers.is_empty(),
        pending_generation,
    });
    context.scope = session.scope.clone();
    context.inputs.clear();
    let total: usize = connection.query_row(
        "SELECT count(*) FROM scheduler_jobs WHERE conversation_id=?1
            AND state IN ('steering','steered') AND json_extract(detail,'$.into.attempt_id')=?2",
        params![session.conversation_id, context.attempt_id],
        |row| row.get(0),
    )?;
    let mut statement = connection.prepare(
        "SELECT j.reply_to,j.state,j.detail,m.event_hash FROM scheduler_jobs j
         JOIN messages m ON m.network_id=?1 AND m.conversation_id=j.conversation_id AND m.message_id=j.reply_to
         WHERE j.conversation_id=?2 AND j.state IN ('steering','steered')
            AND json_extract(j.detail,'$.into.attempt_id')=?3
         ORDER BY j.sequence,j.rowid LIMIT 64",
    )?;
    let rows = statement.query_map(
        params![
            context.network_id,
            session.conversation_id,
            context.attempt_id
        ],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        },
    )?;
    for row in rows {
        let (message_id, stored_state, detail, source) = row?;
        if let Some(value) = context_input(message_id, stored_state, detail, source)? {
            context.inputs.push(value);
        }
    }
    context.inputs_omitted = total.saturating_sub(context.inputs.len());
    Ok(Some(context))
}

fn context_input(
    message_id: String,
    stored_state: String,
    detail: String,
    source: String,
) -> Result<Option<Value>> {
    let state: JobState = serde_json::from_str(&detail)?;
    ensure!(
        state.name() == stored_state,
        "scheduler job steer state mismatch"
    );
    let (into, receipt, stage) = match &state {
        JobState::Steering {
            into,
            receipt,
            uncertain,
            ..
        } => (
            into,
            receipt,
            if receipt.is_some() {
                "provider_accepted"
            } else if *uncertain {
                "unknown"
            } else {
                "submitting"
            },
        ),
        JobState::Steered {
            into,
            receipt,
            outcome,
        } => (
            into,
            receipt,
            if *outcome == SteerOutcome::Unknown
                || receipt
                    .as_ref()
                    .and_then(|receipt| receipt.actual_turn_id.as_ref())
                    .is_none()
            {
                "unknown"
            } else {
                "associated"
            },
        ),
        _ => return Ok(None),
    };
    let mut value = json!({"message_id":message_id,"source_event":source,"stage":stage,
        "expected_turn_id":into.turn_id,"actual_turn_id":receipt.as_ref().and_then(|receipt| receipt.actual_turn_id.clone())});
    if let Some(receipt) = receipt {
        value["accepted_at_ms"] = json!(receipt.accepted_at_ms);
    }
    Ok(Some(value))
}

fn context_history_complete(context: Option<&ContextProjection>) -> bool {
    context.is_none_or(|context| {
        let coverage = &context.coverage;
        coverage.messages_omitted == 0
            && coverage.works_omitted == 0
            && coverage.dispatches_omitted == 0
            && coverage.questions_omitted == 0
            && coverage.attachments_omitted == 0
            && coverage.checkpoint_omitted == 0
            && coverage.handoff_omitted == 0
            && coverage.pending_checks_omitted == 0
    })
}

const EARLIER_INPUTS: &str = "SELECT j.trigger FROM scheduler_jobs j
    JOIN workspace_projection p ON p.network_id=?1
    JOIN events e ON e.network_id=?1 AND e.hash=json_extract(p.state,'$.inputs.'||json_quote(j.reply_to)||'.source_event')
    WHERE j.conversation_id=?2 AND j.scope=?3 AND j.state='queued' AND j.sequence<?4
        AND json_extract(p.state,'$.inputs.'||json_quote(j.reply_to)||'.deferred')=0
        AND json_extract(p.state,'$.inputs.'||json_quote(j.reply_to)||'.cancelled')=0
        AND json_extract(json_extract(e.envelope,'$.canonical_body'),'$.body.type')='input_posted'
        AND json_extract(json_extract(e.envelope,'$.canonical_body'),'$.body.intent') IN ('continue','defer')
        AND json_extract(json_extract(e.envelope,'$.canonical_body'),'$.body.report_results') IS NOT 0";

fn earlier_input_holds(
    connection: &Connection,
    network: &str,
    local: &str,
    job: &SchedulerJob,
    fixed_assignment: Option<&crate::workspace::Assignment>,
) -> Result<bool> {
    let scope = job.scope.storage_key();
    let parameters = params![network, job.conversation_id, scope, job.sequence];
    if fixed_assignment.is_none() {
        return Ok(connection.query_row(
            &format!("SELECT EXISTS({EARLIER_INPUTS})"),
            parameters,
            |row| row.get(0),
        )?);
    }
    let mut statement =
        connection.prepare(&format!("{EARLIER_INPUTS} ORDER BY j.sequence,j.rowid"))?;
    let mut rows = statement.query(parameters)?;
    while let Some(row) = rows.next()? {
        let trigger: String = row.get(0)?;
        let earlier = load_job(connection, &job.conversation_id, &trigger)?
            .context("earlier scheduler input missing")?;
        if super::workspace::workspace_assignment_for_job_from(
            connection, network, local, &earlier,
        )?
        .as_ref()
        .map(|assignment| assignment.assignment_id.as_str())
            == fixed_assignment.map(|assignment| assignment.assignment_id.as_str())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn job_hold_from(
    connection: &Connection,
    blob_dir: &Path,
    network: &str,
    local: &str,
    job: &SchedulerJob,
    provider: Provider,
    limits: &crate::config::SchedulingLimits,
) -> Result<Option<QueueHoldReason>> {
    if !matches!(job.state, JobState::Queued) {
        return Ok(None);
    }
    if job.kind.budgeted() && budget_exhausted_from(connection, network)? {
        return Ok(Some(QueueHoldReason::BudgetExhausted));
    }
    let key = job.session_key();
    // Preparation is per session, so every job of a session waits out its retry together.
    let retrying: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM scheduler_jobs
            WHERE conversation_id=?1 AND scope=?2 AND state='queued' AND retry_at_ms>?3)",
        params![
            key.conversation_id,
            key.scope.storage_key(),
            crate::clock::now_ms()
        ],
        |row| row.get(0),
    )?;
    if retrying {
        return Ok(Some(QueueHoldReason::StartRetry));
    }
    let fixed_assignment =
        super::workspace::workspace_assignment_for_job_from(connection, network, local, job)?;
    if earlier_input_holds(connection, network, local, job, fixed_assignment.as_ref())? {
        return Ok(Some(QueueHoldReason::EarlierInput));
    }
    if let SessionScope::WorkspaceTask { task_id } = &job.scope {
        if !super::workspace::task_execution_allowed_from(connection, network, task_id)? {
            return Ok(Some(QueueHoldReason::PendingCheck));
        }
        let Some(assignment) = fixed_assignment else {
            return Ok(Some(
                if super::workspace::workspace_input_resources_blocked_from(
                    connection, network, local, job,
                )? {
                    QueueHoldReason::ResourceConflict
                } else {
                    QueueHoldReason::PendingCheck
                },
            ));
        };
        if super::workspace::workspace_task_from(connection, network, task_id)?
            .and_then(|task| task.current_assignment)
            .as_deref()
            != Some(assignment.assignment_id.as_str())
        {
            return Ok(Some(QueueHoldReason::PendingCheck));
        }
        if !super::workspace::assignment_resources_available_from(connection, network, &assignment)?
        {
            return Ok(Some(QueueHoldReason::ResourceConflict));
        }
    }
    if let Some(input) =
        super::workspace::queued_workspace_input_from(connection, network, &job.reply_to)?
    {
        if input.deferred || input.cancelled {
            return Ok(Some(QueueHoldReason::SteeringSettlement));
        }
        if matches!(
            input.input.route.target,
            crate::workspace::InputTarget::Work { .. }
                | crate::workspace::InputTarget::Routine { .. }
        ) {
            return Ok(Some(QueueHoldReason::ActiveTurn));
        }
        for attachment in &input.input.attachments {
            if !log::blob_file_matches(
                &log::blob_path(blob_dir, &attachment.hash),
                &attachment.blob(),
            ) {
                return Ok(Some(QueueHoldReason::AttachmentPreparation));
            }
        }
        if let SessionScope::WorkspaceTask { .. } = &job.scope {
            let resolved = super::workspace::resolve_input_target_from(
                connection,
                network,
                &input.input.route.target,
            )?;
            if let Some(id) = resolved.assignment_id
                && let Some(assignment) =
                    super::workspace::workspace_assignment_from(connection, network, &id)?
                && input.input.route.expected_revision != Some(assignment.started_revision)
                && input.input.route.expected_revision != assignment.adopted_revision
            {
                return Ok(Some(QueueHoldReason::PendingCheck));
            }
        }
    }
    let scope = key.scope.storage_key();
    let pending_in_scope: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pending_checks c JOIN scheduler_jobs j
            ON j.conversation_id=c.conversation_id AND j.trigger=c.trigger
         WHERE c.conversation_id=?1 AND j.scope=?2)",
        params![key.conversation_id, scope],
        |row| row.get(0),
    )?;
    if pending_in_scope {
        return Ok(Some(QueueHoldReason::PendingCheck));
    }
    let active_in_scope: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM scheduler_sessions
            WHERE conversation_id=?1 AND scope=?2 AND active IS NOT NULL)",
        params![key.conversation_id, scope],
        |row| row.get(0),
    )?;
    if active_in_scope {
        return Ok(Some(QueueHoldReason::ActiveTurn));
    }
    if conversation_from(connection, network, &job.conversation_id)?
        .is_some_and(|conversation| conversation.owner.as_deref() == Some(local))
    {
        let steering: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduler_jobs
                WHERE conversation_id=?1 AND scope=?2 AND state='steering')",
            params![key.conversation_id, scope],
            |row| row.get(0),
        )?;
        if steering {
            return Ok(Some(QueueHoldReason::SteeringSettlement));
        }
    }
    if crate::providers::ProviderDescriptor::for_provider(provider).concurrency
        == crate::providers::ConcurrencyMode::Serial
    {
        let instance_busy: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduler_sessions
                WHERE conversation_id=?1 AND provider=?2 AND active IS NOT NULL)
             OR EXISTS(SELECT 1 FROM pending_checks c
                JOIN scheduler_jobs j ON j.conversation_id=c.conversation_id AND j.trigger=c.trigger
                JOIN scheduler_sessions s ON s.conversation_id=j.conversation_id AND s.scope=j.scope
                WHERE c.conversation_id=?1 AND s.provider=?2)",
            params![key.conversation_id, super::enum_text(&provider)],
            |row| row.get(0),
        )?;
        if instance_busy {
            return Ok(Some(QueueHoldReason::ProviderSerial));
        }
    }
    if job.kind == TriggerKind::AgentTask || matches!(job.scope, SessionScope::WorkspaceTask { .. })
    {
        // As for the machine, a task's check whose turn still holds its session is that same task.
        let task_limit = i64::try_from(limits.task_limit).unwrap_or(i64::MAX);
        let task_full: bool = connection.query_row(
            "SELECT (SELECT count(*) FROM (SELECT 1 FROM scheduler_sessions
                WHERE conversation_id=?1 AND active IS NOT NULL
                    AND (scope GLOB 'task:*' OR scope GLOB 'workspace_task:*') LIMIT ?2))
             + (SELECT count(*) FROM (SELECT 1 FROM pending_checks c
                JOIN scheduler_jobs j ON j.conversation_id=c.conversation_id AND j.trigger=c.trigger
                WHERE c.conversation_id=?1 AND (j.kind='agent_task' OR j.scope GLOB 'workspace_task:*')
                    AND NOT EXISTS(SELECT 1 FROM scheduler_sessions s
                        WHERE s.conversation_id=c.conversation_id AND s.active=c.trigger) LIMIT ?2)) >= ?2",
            params![key.conversation_id, task_limit], |row| row.get(0),
        )?;
        if task_full {
            return Ok(Some(QueueHoldReason::TaskLimit));
        }
    }
    // A turn awaiting reconciliation keeps its session active, so its check is that same slot;
    // only a check without such a session adds one.
    let machine_slots = i64::try_from(limits.machine_slots).unwrap_or(i64::MAX);
    let machine_full: bool = connection.query_row(
        "SELECT (SELECT count(*) FROM (SELECT 1 FROM scheduler_sessions WHERE active IS NOT NULL LIMIT ?1))
            + (SELECT count(*) FROM (SELECT 1 FROM pending_checks c WHERE NOT EXISTS(
                SELECT 1 FROM scheduler_sessions s
                WHERE s.conversation_id=c.conversation_id AND s.active=c.trigger) LIMIT ?1)) >= ?1",
        [machine_slots], |row| row.get(0),
    )?;
    if machine_full {
        return Ok(Some(QueueHoldReason::MachineSlot));
    }
    Ok(None)
}

/// The queued job that may start next on this machine, whichever session it belongs to. One
/// order for all sessions keeps people's messages ahead of background work while the machine
/// and task slots are shared, and gives every concurrent consumer the same answer. Queued jobs
/// that can no longer run here are settled on the way.
fn next_startable_from(
    tx: &Connection,
    blob_dir: &Path,
    identity: &LocalIdentity,
    network: &str,
    boot: &str,
    provider: Provider,
    limits: &crate::config::SchedulingLimits,
) -> Result<Option<SchedulerJob>> {
    let local = identity.device_id()?;
    for mut session in query_sessions(tx, "active IS NOT NULL", [])? {
        recover_session(tx, blob_dir, identity, network, &mut session, boot)?;
        save_session(tx, &session)?;
    }
    let mut queued = query_jobs(tx, "state='queued'", [])?;
    order_queue(&mut queued);
    let mut owners = BTreeMap::<String, Option<String>>::new();
    let mut deleted_cache = BTreeMap::<String, bool>::new();
    let mut selected = None;
    for mut job in queued {
        let owner = if let Some(owner) = owners.get(&job.conversation_id) {
            owner.clone()
        } else {
            let owner = conversation_from(tx, network, &job.conversation_id)?
                .and_then(|conversation| conversation.owner);
            owners.insert(job.conversation_id.clone(), owner.clone());
            owner
        };
        let owned = owner.as_deref() == Some(local.as_str());
        if !owned && job.kind != TriggerKind::AgentTask {
            hand_off_from(tx, network, &job.conversation_id)?;
            continue;
        }
        let deleted = if let Some(deleted) = deleted_cache.get(&job.conversation_id) {
            *deleted
        } else {
            let deleted = super::bots::bot_deleted_from(tx, network, &job.conversation_id)?;
            deleted_cache.insert(job.conversation_id.clone(), deleted);
            deleted
        };
        if deleted {
            let outcome = JobOutcome::Cancelled(BOT_DELETED.into());
            let change = TaskJobChange::Ended {
                outcome: &outcome,
                text: "",
            };
            if let Some((work_id, signal)) = task_work_signal(&job.trigger, change) {
                super::work::apply_signal_from(
                    tx,
                    blob_dir,
                    identity,
                    network,
                    work_id,
                    signal,
                    crate::clock::now_ms(),
                )?;
            }
        }
        let scope_refusal = if matches!(job.scope, SessionScope::WorkspaceTask { .. }) {
            if let Some(route) = super::workspace::input_route_from(
                tx,
                network,
                &job.conversation_id,
                &job.reply_to,
            )? {
                let resolved =
                    super::workspace::resolve_input_target_from(tx, network, &route.target)?;
                (route.expected_revision != resolved.task_revision)
                    .then_some("task_input_revision_changed_before_start")
            } else if let Ok(Trigger::Assignment(id)) = Trigger::decode(&job.trigger) {
                match super::workspace::workspace_assignment_from(tx, network, id)? {
                    Some(assignment)
                        if super::workspace::assignment_admission_allowed_from(
                            tx,
                            network,
                            &assignment,
                        )? =>
                    {
                        None
                    }
                    _ => Some("assignment_changed_before_start"),
                }
            } else {
                None
            }
        } else {
            None
        };
        let evidence = match job.kind {
            _ if scope_refusal.is_some() => scope_refusal,
            _ if deleted => Some(BOT_DELETED),
            TriggerKind::Schedule if live_schedule(tx, network, &job)?.is_none() => {
                Some("定时任务已暂停或删除")
            }
            TriggerKind::Schedule if !holds_schedule_claim(tx, network, &local, &job)? => {
                Some("这次定时已由另一台设备领取")
            }
            TriggerKind::AgentTask
                if super::reduce::work_from(tx, network, &job.reply_to)?
                    .is_none_or(|work| work.target_node != local) =>
            {
                Some("任务不属于这台设备")
            }
            TriggerKind::AgentTask if super::work::run_finished(tx, &job.reply_to)? => {
                Some("任务结果已由你确认")
            }
            // A restored backup, or a new owner retrying a delivery, may queue a trigger
            // some device already answered: its turn's effects happened once already.
            TriggerKind::Human
            | TriggerKind::Answer
            | TriggerKind::BotMessage
            | TriggerKind::Schedule
                if replied_from(tx, network, &job.conversation_id, &job.reply_to)? =>
            {
                Some("已在别处回复")
            }
            _ => None,
        };
        if let Some(evidence) = evidence {
            if scope_refusal.is_some() {
                post_reply_from(
                    tx,
                    blob_dir,
                    identity,
                    network,
                    &job,
                    (ReplyStatus::Stopped, None),
                    evidence.to_owned(),
                    crate::clock::now_ms(),
                )?;
            }
            job.state = JobState::Cancelled {
                attempt: None,
                evidence: evidence.into(),
            };
            save_job(tx, &job)?;
            continue;
        }
        if job_hold_from(tx, blob_dir, network, &local, &job, provider, limits)?.is_some() {
            continue;
        }
        selected = Some(job);
        break;
    }
    Ok(selected)
}

/// Whether a queued job carries signs that an earlier attempt may have started.
fn started_evidence(job: &SchedulerJob) -> bool {
    job.pending_check
        || job.tool_calls
        || job
            .runtime
            .as_ref()
            .is_some_and(|runtime| runtime.execution != TurnExecution::NotStarted)
}

/// Ends a queued job as failed before any attempt ran, through the same reply and work ending
/// as a turn that failed to start.
#[expect(
    clippy::too_many_arguments,
    reason = "the job, the runtime it never reached and its failure end together"
)]
fn fail_unstarted_from(
    tx: &Connection,
    blob_dir: &Path,
    identity: &LocalIdentity,
    network: &str,
    mut job: SchedulerJob,
    boot: &str,
    (provider, model, generation): (Provider, Option<String>, String),
    failure: ExecFailure,
    at: i64,
) -> Result<SchedulerJob> {
    let mut session = load_job_session(tx, &job)?;
    let attempt = ManagerAttempt {
        id: uuid::Uuid::new_v4().to_string(),
        boot: boot.into(),
        permission_version: session.permission_version,
    };
    job.runtime = Some(TurnRuntime {
        provider,
        model,
        reasoning_effort: None,
        generation,
        session_generation: session.session_generation,
        delivery_id: attempt.id.clone(),
        stage: ProviderStage::Validate,
        execution: TurnExecution::NotStarted,
        attempted_at_ms: at,
        switched_from: None,
        switch_reason: None,
    });
    job.state = JobState::Claimed { attempt };
    tx.execute(
        "UPDATE scheduler_jobs SET start_failures=0,retry_at_ms=0 WHERE conversation_id=? AND trigger=?",
        params![job.conversation_id, job.trigger],
    )?;
    end_job_from(
        tx,
        blob_dir,
        identity,
        network,
        &mut session,
        job,
        JobOutcome::Failed(failure),
        "",
        at,
    )
}

/// What `settle_failed_start` did with the job that could not be prepared.
pub(crate) enum StartSettlement {
    Ended(Box<SchedulerJob>),
    Retrying { trigger: String, retry_at_ms: i64 },
}

pub(crate) fn pending_checks_from(connection: &Connection) -> Result<Vec<PendingCheck>> {
    let mut statement = connection.prepare(
        "SELECT c.attempt_id,c.conversation_id,c.trigger,c.detail,c.created_at_ms,
            (SELECT json_group_array(process_group) FROM manager_processes p WHERE p.attempt_id=c.attempt_id),
            t.server,t.thread_id,t.turn_id
         FROM pending_checks c LEFT JOIN manager_turns t ON t.attempt_id=c.attempt_id
         ORDER BY c.created_at_ms",
    )?;
    let rows = statement
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(
            |(
                attempt_id,
                conversation_id,
                trigger,
                detail,
                created_at_ms,
                groups,
                server,
                thread,
                turn,
            )| {
                Ok(PendingCheck {
                    check_id: PendingCheck::id(&attempt_id),
                    conversation_id,
                    trigger,
                    attempt_id,
                    detail,
                    process_groups: serde_json::from_str(&groups)?,
                    codex_turn: server.zip(thread).map(|(server, thread)| ReplyTurn {
                        server,
                        thread,
                        turn,
                    }),
                    created_at_ms,
                })
            },
        )
        .collect()
}

/// The attempt's process groups stay recorded until its check is resolved.
fn save_pending_check(
    connection: &Connection,
    job: &SchedulerJob,
    attempt: &ManagerAttempt,
    detail: &str,
    at: i64,
) -> Result<()> {
    connection.execute(
        "INSERT OR REPLACE INTO pending_checks(attempt_id,conversation_id,trigger,detail,created_at_ms) VALUES(?,?,?,?,?)",
        params![attempt.id, job.conversation_id, job.trigger, detail, at],
    )?;
    Ok(())
}

fn forget_process(connection: &Connection, attempt_id: &str) -> Result<()> {
    connection.execute(
        "DELETE FROM manager_processes WHERE attempt_id=?",
        [attempt_id],
    )?;
    connection.execute("DELETE FROM manager_turns WHERE attempt_id=?", [attempt_id])?;
    Ok(())
}

fn manager_turn(connection: &Connection, attempt_id: &str) -> Result<Option<(String, String)>> {
    Ok(connection
        .query_row(
            "SELECT thread_id,turn_id FROM manager_turns WHERE attempt_id=? AND turn_id IS NOT NULL",
            [attempt_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// Ends the tool permission of the attempt the session runs now.
fn revoke_attempt(session: &mut SchedulerSession) -> Result<()> {
    session.permission_version = session
        .permission_version
        .checked_add(1)
        .context("scheduler permission version overflow")?;
    Ok(())
}

fn fence(session: &mut SchedulerSession) -> Result<()> {
    session.native_id = None;
    session.native_token = None;
    revoke_attempt(session)
}

/// Whether `covers` holds every event `basis` names.
fn includes(covers: &VersionVector, basis: &VersionVector) -> bool {
    basis
        .iter()
        .all(|(author, seq)| covers.get(author).is_some_and(|have| have >= seq))
}

/// A provider's native session set aside while its conversation goes on under another provider
/// or configuration, with the cursor and the shown digests it had.
struct ParkedSession {
    native_id: String,
    native_token: Option<String>,
    covers: VersionVector,
    shown: Shown,
    parked_at: VersionVector,
}

/// Sets the session's native session aside under its provider, as of `at`, and takes out the one
/// parked for `config`. One built under other fingerprints is dropped instead: it holds
/// instructions, tools or grants the configuration no longer gives.
fn swap_parked_session(
    connection: &Connection,
    session: &SchedulerSession,
    config: &SessionConfig,
    at: &VersionVector,
) -> Result<Option<ParkedSession>> {
    let scope = session.scope.storage_key();
    let target = super::enum_text(&config.provider);
    let parked = connection
        .query_row(
            "SELECT native_id,native_token,covers,shown,parked_at FROM scheduler_native_sessions
             WHERE conversation_id=? AND scope=? AND provider=? AND stable_fingerprint=? AND runtime_fingerprint=?",
            params![
                session.conversation_id,
                scope,
                target,
                config.stable_fingerprint,
                config.runtime_fingerprint
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?
        .map(|(native_id, native_token, covers, shown, parked_at)| {
            Ok::<_, anyhow::Error>(ParkedSession {
                native_id,
                native_token,
                covers: serde_json::from_str(&covers)?,
                shown: serde_json::from_str(&shown)?,
                parked_at: serde_json::from_str(&parked_at)?,
            })
        })
        .transpose()?;
    connection.execute(
        "DELETE FROM scheduler_native_sessions WHERE conversation_id=? AND scope=? AND provider=?",
        params![session.conversation_id, scope, target],
    )?;
    // A session with no cursor has nothing a later turn could resume from, and a routine
    // never resumes.
    if let (Some(native_id), Some(provider), Some(stable_fingerprint), Some(runtime_fingerprint)) = (
        &session.native_id,
        session.provider,
        &session.stable_fingerprint,
        &session.runtime_fingerprint,
    ) && !session.covers.is_empty()
        && !matches!(session.scope, SessionScope::Routine { .. })
    {
        // Parked again before it caught up, it still misses the replies written while it was away.
        let parked_at = session
            .parked_at
            .as_ref()
            .filter(|parked_at| !includes(&session.covers, parked_at))
            .unwrap_or(at);
        let shown = Shown {
            bot: session.shown.bot.clone(),
            works: session.shown.works.clone(),
            memory: session.shown.memory.clone(),
            dynamic: session.shown.dynamic.clone(),
            ..Shown::default()
        };
        connection.execute(
            "INSERT OR REPLACE INTO scheduler_native_sessions(conversation_id,scope,provider,native_id,native_token,covers,shown,stable_fingerprint,runtime_fingerprint,parked_at)
             VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![
                session.conversation_id,
                scope,
                super::enum_text(&provider),
                native_id,
                session.native_token,
                serde_json::to_string(&session.covers)?,
                serde_json::to_string(&shown)?,
                stable_fingerprint,
                runtime_fingerprint,
                serde_json::to_string(parked_at)?,
            ],
        )?;
    }
    Ok(parked)
}

/// Makes a parked native session the session's own again, after `invalidate_session`.
fn resume_parked_session(session: &mut SchedulerSession, parked: ParkedSession) {
    session.native_id = Some(parked.native_id);
    session.native_token = parked.native_token;
    session.covers = parked.covers;
    session.shown.bot = parked.shown.bot;
    session.shown.works = parked.shown.works;
    session.shown.memory = parked.shown.memory;
    session.shown.dynamic = parked.shown.dynamic;
    session.parked_at = Some(parked.parked_at);
}

/// Ends every native session kept for the conversation's scope: a new owner epoch, or a turn
/// this Node no longer holds, leaves none of them resumable here.
fn drop_parked_sessions(connection: &Connection, session: &SchedulerSession) -> Result<()> {
    connection.execute(
        "DELETE FROM scheduler_native_sessions WHERE conversation_id=? AND scope=?",
        params![session.conversation_id, session.scope.storage_key()],
    )?;
    Ok(())
}

/// What a turn resumes of the session's native session at `basis`.
struct Resumed {
    native_id: Option<String>,
    token: Option<String>,
    covers: Option<VersionVector>,
    shown: Shown,
    parked_at: Option<VersionVector>,
}

fn resumed_at(session: &SchedulerSession, basis: &VersionVector) -> Resumed {
    let resumable = !matches!(session.scope, SessionScope::Routine { .. })
        && session.native_id.is_some()
        && includes(basis, &session.covers);
    let covers = resumable
        .then(|| session.covers.clone())
        .filter(|covers| !covers.is_empty());
    Resumed {
        native_id: resumable.then(|| session.native_id.clone()).flatten(),
        token: resumable.then(|| session.native_token.clone()).flatten(),
        parked_at: covers.as_ref().and_then(|covers| {
            session
                .parked_at
                .clone()
                .filter(|parked_at| !includes(covers, parked_at))
        }),
        shown: if covers.is_some() {
            session.shown.clone()
        } else {
            Shown {
                session_generation: session.shown.session_generation,
                session_lineage: session.shown.session_lineage.clone(),
                ..Shown::default()
            }
        },
        covers,
    }
}

fn invalidate_session(
    session: &mut SchedulerSession,
    basis: &VersionVector,
    config: &SessionConfig,
    reason: &str,
) -> Result<SessionInvalidation> {
    let generation = session
        .shown
        .session_generation
        .checked_add(1)
        .context("scheduler session generation overflow")?;
    let handoff_revision = crate::crypto::digest(&serde_json::to_vec(&(
        session.stable_fingerprint.as_deref(),
        &config.stable_fingerprint,
        session.runtime_fingerprint.as_deref(),
        &config.runtime_fingerprint,
        generation,
        basis,
    ))?);
    let invalidation = SessionInvalidation {
        source_basis: session.covers.clone(),
        old_stable_fingerprint: session.stable_fingerprint.clone(),
        new_stable_fingerprint: config.stable_fingerprint.clone(),
        old_runtime_fingerprint: session.runtime_fingerprint.clone(),
        new_runtime_fingerprint: config.runtime_fingerprint.clone(),
        source_provider: session.provider,
        target_provider: config.provider,
        reason: reason.into(),
        generation,
        handoff_revision,
    };
    fence(session)?;
    session.covers.clear();
    session.parked_at = None;
    let mut lineage = std::mem::take(&mut session.shown.session_lineage);
    if let (Some(stable_fingerprint), Some(runtime_fingerprint), Some(provider)) = (
        session.stable_fingerprint.clone(),
        session.runtime_fingerprint.clone(),
        session.provider,
    ) {
        lineage.push(SessionLineage {
            source_basis: invalidation.source_basis.clone(),
            generation: session.shown.session_generation,
            stable_fingerprint,
            runtime_fingerprint,
            provider,
            reason: reason.into(),
            handoff_revision: invalidation.handoff_revision.clone(),
        });
    }
    if lineage.len() > 8 {
        lineage.drain(..lineage.len() - 8);
    }
    session.shown = Shown {
        session_generation: generation,
        session_lineage: lineage,
        ..Shown::default()
    };
    session.session_generation = generation;
    session.handoff_revision = session
        .handoff_revision
        .checked_add(1)
        .context("scheduler handoff revision overflow")?;
    session.handoff_source = basis.clone();
    session.stable_fingerprint = Some(config.stable_fingerprint.clone());
    session.runtime_fingerprint = Some(config.runtime_fingerprint.clone());
    session.provider = Some(config.provider);
    Ok(invalidation)
}

fn attempt_not_started_from(connection: &Connection, job: &SchedulerJob) -> Result<bool> {
    let Some(attempt) = job.state.attempt() else {
        return Ok(false);
    };
    if job.tool_calls
        || job.pending_check
        || job
            .runtime
            .as_ref()
            .map_or(!matches!(job.state, JobState::Claimed { .. }), |runtime| {
                runtime.delivery_id != attempt.id || runtime.execution != TurnExecution::NotStarted
            })
    {
        return Ok(false);
    }
    let recorded: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM manager_processes WHERE attempt_id=?1)
            OR EXISTS(SELECT 1 FROM manager_turns WHERE attempt_id=?1)",
        [&attempt.id],
        |row| row.get(0),
    )?;
    Ok(!recorded)
}

fn requeue_unstarted_claim_from(
    connection: &Connection,
    session: &mut SchedulerSession,
    job: &mut SchedulerJob,
) -> Result<bool> {
    if !matches!(job.state, JobState::Claimed { .. }) || !attempt_not_started_from(connection, job)?
    {
        return Ok(false);
    }
    ensure!(
        session.active.as_deref() == Some(job.trigger.as_str()),
        "scheduler claim is no longer active"
    );
    fence(session)?;
    session.active = None;
    session.shown.staged_memories.clear();
    session.shown.context = None;
    job.state = JobState::Queued;
    job.runtime = None;
    save_job(connection, job)?;
    Ok(true)
}

const BOT_DELETED: &str = "bot 已删除";
const DECLINED: &str = "用户选择不回复";

/// A turn runs only under the ownership it was claimed in: this Node at the session's owner
/// epoch. A move away and back raises the epoch, so the old turn stays fenced. An agent task
/// runs on its work's device, whoever owns the conversation.
fn holds_turn(
    connection: &Connection,
    network: &str,
    local: &str,
    session: &SchedulerSession,
    job: &SchedulerJob,
) -> Result<bool> {
    if let SessionScope::WorkspaceTask { task_id } = &job.scope {
        let Some(assignment) =
            super::workspace::workspace_assignment_for_job_from(connection, network, local, job)?
        else {
            return Ok(false);
        };
        if super::workspace::workspace_task_from(connection, network, task_id)?
            .and_then(|task| task.current_assignment)
            .as_deref()
            != Some(assignment.assignment_id.as_str())
            || !super::workspace::task_input_allowed_from(connection, network, task_id)?
            || !super::workspace::assignment_resources_available_from(
                connection,
                network,
                &assignment,
            )?
        {
            return Ok(false);
        }
    }
    if job.kind == TriggerKind::AgentTask {
        return Ok(
            super::reduce::work_from(connection, network, &job.reply_to)?
                .is_some_and(|work| work.target_node == local && work.outcome.is_none()),
        );
    }
    Ok(
        conversation_from(connection, network, &session.conversation_id)?.is_some_and(|c| {
            c.owner.as_deref() == Some(local) && c.owner_epoch == session.owner_epoch
        }),
    )
}

fn steer_target(
    connection: &Connection,
    network: &str,
    local: &str,
    boot: &str,
    session: &SchedulerSession,
) -> Result<Option<SteerTarget>> {
    let Some(trigger) = &session.active else {
        return Ok(None);
    };
    // A message continuing a health reminder's routine waits for a full turn instead of being
    // answered inside the read-only health turn.
    if crate::scheduling::health_turn(trigger) {
        return Ok(None);
    }
    let Some(job) = load_job(connection, &session.conversation_id, trigger)? else {
        return Ok(None);
    };
    let JobState::Running { attempt } = &job.state else {
        return Ok(None);
    };
    if attempt.boot != boot
        || attempt.permission_version != session.permission_version
        || !holds_turn(connection, network, local, session, &job)?
    {
        return Ok(None);
    }
    let Some(provider) = job
        .runtime
        .as_ref()
        .map(|runtime| runtime.provider)
        .or(session.provider)
    else {
        return Ok(None);
    };
    if !provider.supports_steer() {
        return Ok(None);
    }
    Ok(
        manager_turn(connection, &attempt.id)?.map(|(thread_id, turn_id)| SteerTarget {
            provider,
            attempt_id: attempt.id.clone(),
            thread_id,
            turn_id,
        }),
    )
}

fn native_reservation_from(
    connection: &Connection,
    network: &str,
    work: &WorkProjection,
) -> Result<Option<Value>> {
    let encoded: Option<String> = connection
        .query_row(
            "SELECT value FROM identity_meta WHERE key=?",
            [format!("work-native-submission:{}", work.work_id)],
            |row| row.get(0),
        )
        .optional()?;
    let Some(encoded) = encoded else {
        return Ok(None);
    };
    let reservation: Value = serde_json::from_str(&encoded)?;
    ensure!(
        reservation["network_id"] == network
            && reservation["work_id"] == work.work_id
            && reservation["conversation_id"] == work.conversation_id,
        "native reservation belongs to another work scope"
    );
    Ok(Some(reservation))
}

fn reserved_execution(reservation: &Value) -> Result<Option<crate::work::NativeExecution>> {
    reservation
        .get("native_execution")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(Into::into)
}

pub(super) fn work_shares_native_execution_from(
    connection: &Connection,
    network: &str,
    left: &WorkProjection,
    right: &WorkProjection,
) -> Result<bool> {
    if left.kind != WorkKind::Agent(Provider::Codex)
        || right.kind != left.kind
        || left.target_node != right.target_node
        || left.dispatcher != right.dispatcher
        || left.conversation_id != right.conversation_id
        || left.parent != right.parent
    {
        return Ok(false);
    }
    if Trigger::tag_of(&left.trigger) == Some(TriggerTag::Assignment)
        || Trigger::tag_of(&right.trigger) == Some(TriggerTag::Assignment)
    {
        if left.trigger != right.trigger {
            return Ok(false);
        }
    } else if trigger_scope_from(connection, network, &left.conversation_id, &left.trigger)?
        != trigger_scope_from(connection, network, &right.conversation_id, &right.trigger)?
    {
        return Ok(false);
    }
    for work in [left, right] {
        if matches!(work.state, WorkStatus::Finished | WorkStatus::Interrupting | WorkStatus::Unverified)
            || !connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_runs WHERE work_id=?1 AND conversation_id=?2 AND state IN ('accepted','starting','running'))",
                params![work.work_id, work.conversation_id], |row| row.get::<_, bool>(0))?
            || !work_native_authority_allowed_from(connection, network, work)?
            || connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_stops WHERE work_id=?)",
                [&work.work_id],
                |row| row.get::<_, bool>(0),
            )?
            || super::admission::peer_cancelled_from(
                connection,
                network,
                &work.conversation_id,
                &work.work_id,
            )?
        {
            return Ok(false);
        }
    }
    let (Some(left_reservation), Some(right_reservation)) = (
        native_reservation_from(connection, network, left)?,
        native_reservation_from(connection, network, right)?,
    ) else {
        return Ok(false);
    };
    if left_reservation["native_cwd"] != right_reservation["native_cwd"] {
        return Ok(false);
    }
    let left_execution = reserved_execution(&left_reservation)?;
    let right_execution = reserved_execution(&right_reservation)?;
    let Some(execution) = left_execution.as_ref().or(right_execution.as_ref()) else {
        return Ok(false);
    };
    let member = |work: &WorkProjection,
                  reserved: Option<&crate::work::NativeExecution>|
     -> Result<bool> {
        match reserved {
            Some(reserved) => Ok(reserved.thread_id == execution.thread_id && reserved.turn_id == execution.turn_id),
            None => Ok(execution.work_ids.contains(&work.work_id)
                && connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM work_runs WHERE work_id=?1 AND conversation_id=?2 AND state='running' AND thread_id=?3 AND turn_id=?4)",
                    params![work.work_id, work.conversation_id, execution.thread_id, execution.turn_id], |row| row.get::<_, bool>(0))?),
        }
    };
    Ok(member(left, left_execution.as_ref())? && member(right, right_execution.as_ref())?)
}

fn work_native_write_allowed_from(
    connection: &Connection,
    network: &str,
    work: &WorkProjection,
) -> Result<bool> {
    let mut resources = work.clone();
    let reservation: Option<String> = connection
        .query_row(
            "SELECT value FROM identity_meta WHERE key=?",
            [format!("work-native-submission:{}", work.work_id)],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(reservation) = reservation {
        let reservation: Value = serde_json::from_str(&reservation)?;
        if let Some(cwd) = reservation["native_cwd"].as_str() {
            resources.cwd = cwd.to_owned();
        }
    }
    if !super::workspace::work_resources_available_from(connection, network, &resources)? {
        return Ok(false);
    }
    work_native_authority_allowed_from(connection, network, work)
}

fn work_native_authority_allowed_from(
    connection: &Connection,
    network: &str,
    work: &WorkProjection,
) -> Result<bool> {
    let trigger = match Trigger::decode(&work.trigger) {
        Ok(trigger) => Some(trigger),
        Err(TriggerError::UnknownTag) => None,
        Err(_) => return Ok(false),
    };
    if let Some(Trigger::Assignment(assignment)) = trigger {
        return super::workspace::assignment_work_allowed_from(
            connection,
            network,
            assignment,
            &work.dispatcher,
            &work.conversation_id,
        );
    }
    if matches!(
        trigger_scope_from(connection, network, &work.conversation_id, &work.trigger)?,
        SessionScope::WorkspaceTask { .. }
    ) {
        return Ok(false);
    }
    if let Some(Trigger::Task(parent)) = trigger {
        let active: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_runs WHERE work_id=?1 AND conversation_id=?2 AND kind='task' AND state IN ('accepted','starting','running') AND NOT EXISTS(SELECT 1 FROM work_stops WHERE work_id=?1))",
            params![parent, work.conversation_id],
            |row| row.get(0),
        )?;
        return Ok(active
            && !super::admission::peer_cancelled_from(
                connection,
                network,
                &work.conversation_id,
                parent,
            )?);
    }
    Ok(true)
}

#[cfg(test)]
mod trigger_boundary_tests {
    use super::*;

    #[test]
    fn malformed_triggers_do_not_grant_native_work_authority() -> Result<()> {
        let store = Store::open(":memory:")?;
        let mut work = WorkProjection {
            work_id: "work".into(),
            conversation_id: "conversation".into(),
            target_node: "target".into(),
            trigger: String::new(),
            dispatcher: "dispatcher".into(),
            kind: WorkKind::Agent(Provider::Codex),
            cwd: String::new(),
            title: String::new(),
            prompt: String::new(),
            call_ref: "call".into(),
            model: None,
            resolved: ResolvedModel {
                provider: Provider::Codex,
                model: None,
            },
            continues: None,
            parent: None,
            thread: None,
            isolation: None,
            phase: None,
            summary: String::new(),
            thread_id: None,
            turn_id: None,
            outcome: None,
            result_text: String::new(),
            failure_reason: None,
            failure: None,
            state: WorkStatus::Accepted,
            dispatched_at_ms: None,
            finished_at_ms: None,
        };
        for key in [
            "assignment:a:b",
            "task:",
            "schedule:s:-1",
            "work:",
            "client:",
            "client:a:b",
        ] {
            work.trigger = key.into();
            assert!(
                !work_native_authority_allowed_from(&store.connection, "network", &work)?,
                "{key}"
            );
        }
        Ok(())
    }

    #[test]
    fn client_trigger_maps_to_main_only_for_existing_conversation() -> Result<()> {
        let net = crate::store::test_support::net()?;
        let mut store = crate::store::test_support::store(&net)?;
        crate::store::test_support::conversation(&mut store, &net)?;
        let trigger = crate::scheduling::client_trigger("mcp-call-1");
        let work = WorkProjection {
            work_id: "work-client".into(),
            conversation_id: "c".into(),
            target_node: net.a.device_id()?,
            trigger: trigger.clone(),
            dispatcher: net.a.device_id()?,
            kind: WorkKind::Agent(Provider::Codex),
            cwd: String::new(),
            title: String::new(),
            prompt: String::new(),
            call_ref: "mcp-call-1".into(),
            model: None,
            resolved: ResolvedModel {
                provider: Provider::Codex,
                model: None,
            },
            continues: None,
            parent: None,
            thread: None,
            isolation: None,
            phase: None,
            summary: String::new(),
            thread_id: None,
            turn_id: None,
            outcome: None,
            result_text: String::new(),
            failure_reason: None,
            failure: None,
            state: WorkStatus::Accepted,
            dispatched_at_ms: None,
            finished_at_ms: None,
        };
        assert_eq!(
            trigger_scope_from(&store.connection, &net.network, "c", &trigger)?,
            SessionScope::Main
        );
        assert!(work_native_authority_allowed_from(
            &store.connection,
            &net.network,
            &work
        )?);
        assert_eq!(
            known_trigger_scope_from(&store.connection, &net.network, "missing-conv", &trigger)?,
            None
        );
        let err = trigger_scope_from(&store.connection, &net.network, "missing-conv", &trigger)
            .expect_err("missing conversation must not resolve a client trigger scope");
        assert!(
            err.to_string().contains("trigger target is unknown"),
            "{err}"
        );
        Ok(())
    }
}

fn raw_work_steer_target_from(
    connection: &Connection,
    network: &str,
    local: &str,
    conversation: &str,
    work_id: &str,
) -> Result<Option<SteerTarget>> {
    let Some(work) = super::reduce::work_from(connection, network, work_id)? else {
        return Ok(None);
    };
    if work.conversation_id != conversation
        || work.target_node != local
        || work.kind == WorkKind::Task
        || work.outcome.is_some()
        || !work.resolved.provider.supports_steer()
        || !work_native_write_allowed_from(connection, network, &work)?
    {
        return Ok(None);
    }
    if super::admission::peer_cancelled_from(connection, network, conversation, work_id)? {
        return Ok(None);
    }
    let turn: Option<(String, String)> = connection.query_row(
        "SELECT thread_id,turn_id FROM work_runs WHERE work_id=? AND conversation_id=? AND state='running' AND NOT EXISTS(SELECT 1 FROM work_stops WHERE work_id=work_runs.work_id)",
        params![work_id, conversation],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    Ok(turn.map(|(thread_id, turn_id)| SteerTarget {
        provider: work.resolved.provider,
        attempt_id: format!("work:{work_id}"),
        thread_id,
        turn_id,
    }))
}

fn target_scope(target: &crate::workspace::InputTarget) -> SessionScope {
    use crate::workspace::InputTarget;
    match target {
        InputTarget::Task { task_id } | InputTarget::ChannelTask { task_id, .. } => {
            SessionScope::WorkspaceTask {
                task_id: task_id.clone(),
            }
        }
        InputTarget::Work { work_id } => SessionScope::Task {
            work_id: work_id.clone(),
        },
        InputTarget::Routine { trigger, .. } => SessionScope::Routine {
            trigger: trigger.clone(),
        },
        InputTarget::BotMain { .. } | InputTarget::ChannelMember { .. } => SessionScope::Main,
    }
}

pub(super) fn trigger_scope_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
) -> Result<SessionScope> {
    known_trigger_scope_from(connection, network, conversation, trigger)?
        .context("trigger target is unknown")
}

/// A trigger whose destination the projection cannot prove belongs to no session.
fn known_trigger_scope_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
) -> Result<Option<SessionScope>> {
    if let Some(target) = super::scope_projection::trigger_input_target_from(
        connection,
        network,
        conversation,
        trigger,
    )? {
        return Ok(Some(target_scope(&target)));
    }
    Ok(
        super::scope_projection::trigger_is_main_from(connection, network, conversation, trigger)?
            .then_some(SessionScope::Main),
    )
}

pub(super) fn event_in_session_scope_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    scope: &SessionScope,
    event: &Event,
) -> Result<bool> {
    let event_scope = match &event.body {
        EventBody::InputPosted { target, .. } => target_scope(target),
        EventBody::MessagePosted { message_id, .. }
        | EventBody::BotMessaged { message_id, .. }
        | EventBody::MessageSteered { message_id, .. } => {
            if let Some(target) = super::scope_projection::trigger_input_target_from(
                connection,
                network,
                conversation,
                &message_trigger(message_id),
            )? {
                target_scope(&target)
            } else {
                if !super::scope_projection::message_is_main_from(
                    connection,
                    network,
                    conversation,
                    message_id,
                )? {
                    return Ok(false);
                }
                SessionScope::Main
            }
        }
        EventBody::WorkDispatched {
            work_id, trigger, ..
        } => {
            if matches!(scope, SessionScope::Task { work_id: own } if own == work_id) {
                return Ok(true);
            }
            match known_trigger_scope_from(connection, network, conversation, trigger)? {
                Some(scope) => scope,
                None => return Ok(false),
            }
        }
        EventBody::WorkProgress { work_id, .. } | EventBody::WorkFinished { work_id, .. } => {
            if matches!(scope, SessionScope::Task { work_id: own } if own == work_id) {
                return Ok(true);
            }
            let Some(work) = super::reduce::work_from(connection, network, work_id)? else {
                return Ok(false);
            };
            match known_trigger_scope_from(connection, network, conversation, &work.trigger)? {
                Some(scope) => scope,
                None => return Ok(false),
            }
        }
        EventBody::ScheduleRunClaimed {
            schedule_id,
            slot_ms,
            ..
        } => SessionScope::Routine {
            trigger: schedule_trigger(schedule_id, *slot_ms),
        },
        EventBody::QuestionAsked { .. } => {
            match super::scope_projection::question_event_input_target_from(
                connection, network, event,
            )? {
                Some(target) => target_scope(&target),
                None => return Ok(false),
            }
        }
        EventBody::QuestionClosed { question_id, .. } => {
            return match super::event_about_from(
                connection,
                network,
                conversation,
                "question_asked",
                question_id,
            )? {
                Some(question) => event_in_session_scope_from(
                    connection,
                    network,
                    conversation,
                    scope,
                    &question.event,
                ),
                None => Ok(false),
            };
        }
        EventBody::WorkspaceCommanded { .. } => return Ok(false),
        _ => SessionScope::Main,
    };
    Ok(&event_scope == scope)
}

/// The quoted message as a steered input carries it, so the active turn sees what a later history would.
fn steer_quoted(
    connection: &Connection,
    network: &str,
    conversation: &str,
    message: &Message,
) -> Result<Option<serde_json::Value>> {
    let Some(quotes) = &message.quotes else {
        return Ok(None);
    };
    Ok(Some(
        super::quoted_for_turn(connection, network, conversation, quotes)?
            .unwrap_or_else(|| serde_json::json!({"unavailable":true})),
    ))
}

fn steerable_message(
    connection: &Connection,
    network: &str,
    job: &SchedulerJob,
) -> Result<Option<(Message, HashedEvent)>> {
    if job.kind != TriggerKind::Human {
        return Ok(None);
    }
    let effective =
        super::workspace::queued_workspace_input_from(connection, network, &job.reply_to)?;
    if let Some(effective) = &effective {
        let route = &effective.input.route;
        if route.intent != crate::workspace::InputIntent::Continue
            || effective.deferred
            || effective.cancelled
        {
            return Ok(None);
        }
        let Ok(resolved) =
            super::workspace::resolve_input_target_from(connection, network, &route.target)
        else {
            return Ok(None);
        };
        if let SessionScope::WorkspaceTask { task_id } = &job.scope
            && !super::workspace::task_input_allowed_from(connection, network, task_id)?
        {
            return Ok(None);
        }
        if route.expected_revision.is_some() && route.expected_revision != resolved.task_revision {
            return Ok(None);
        }
        if resolved.scope != job.scope || resolved.conversation_id != job.conversation_id {
            return Ok(None);
        }
    }
    let Some(mut message) = message_from(connection, network, &job.conversation_id, &job.reply_to)?
        .filter(|message| message.report_results != Some(false))
    else {
        return Ok(None);
    };
    let mut source_hash = message.event_hash.clone();
    if let Some(effective) = effective {
        message.text = effective.input.text;
        message.attachments = effective.input.attachments;
        message.quotes = effective.input.quotes;
        source_hash = effective.control_event;
    }
    let event =
        log::event_from(connection, network, &source_hash)?.context("input event missing")?;
    let source = HashedEvent {
        hash: source_hash,
        event,
    };
    Ok(Some((message, source)))
}

fn pending_conversations_from(connection: &Connection) -> Result<Vec<String>> {
    let mut statement = connection.prepare(
        "SELECT DISTINCT conversation_id FROM scheduler_jobs WHERE state='queued' ORDER BY conversation_id",
    )?;
    Ok(statement
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The user moved the conversation: what never started here goes to the new owner, which runs
/// schedules by its own clock. An agent task stays with its work's device.
fn hand_off_from(connection: &Connection, network: &str, conversation: &str) -> Result<()> {
    for job in queued_jobs(connection, conversation)? {
        if job.kind == TriggerKind::AgentTask {
            continue;
        }
        connection.execute(
            "DELETE FROM scheduler_jobs WHERE conversation_id=? AND trigger=?",
            params![conversation, job.trigger],
        )?;
        if job.kind != TriggerKind::Schedule {
            queue_delivery_from(connection, network, conversation, &job.trigger)?;
        }
    }
    Ok(())
}

/// A new owner answering a message the old one left unanswered writes its own reply, beside any
/// status reply the old owner already wrote.
pub(super) fn reply_message_id(conversation: &str, trigger: &str, owner_epoch: u64) -> String {
    format!(
        "reply-{}",
        crate::crypto::digest(
            &serde_json::to_vec(&(conversation, trigger, owner_epoch)).expect("strings")
        )
    )
}

/// Queues a trigger on the local owner. The caller has checked that this Node owns the conversation.
pub(crate) fn admit_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
    kind: TriggerKind,
    reply_to: &str,
) -> Result<AdmissionReceipt> {
    admit_ended_from(
        connection,
        network,
        conversation,
        trigger,
        kind,
        reply_to,
        None,
    )
}

pub(super) fn queue_workspace_input_admission_from(
    connection: &Connection,
    network: &str,
    message_id: &str,
) -> Result<()> {
    connection.execute(
        "INSERT OR IGNORE INTO identity_meta(key,value) VALUES(?,?)",
        params![
            format!("workspace-input-admission:{network}:{message_id}"),
            message_id
        ],
    )?;
    Ok(())
}

fn finish_workspace_input_admission_from(
    connection: &Connection,
    network: &str,
    message_id: &str,
) -> Result<()> {
    connection.execute(
        "DELETE FROM identity_meta WHERE key=?",
        [format!("workspace-input-admission:{network}:{message_id}")],
    )?;
    Ok(())
}

pub(crate) fn admit_workspace_input_from(
    connection: &Connection,
    network: &str,
    local: &str,
    message_id: &str,
) -> Result<AdmissionReceipt> {
    let receipt = workspace_input_admission_from(connection, network, local, message_id)?;
    finish_workspace_input_admission_from(connection, network, message_id)?;
    Ok(receipt)
}

fn workspace_input_admission_from(
    connection: &Connection,
    network: &str,
    local: &str,
    message_id: &str,
) -> Result<AdmissionReceipt> {
    authorize_node_from(connection, network, local)?;
    let input = super::workspace::queued_workspace_input_from(connection, network, message_id)?
        .context("input not found")?;
    let resolved = super::workspace::resolve_input_target_from(
        connection,
        network,
        &input.input.route.target,
    )?;
    ensure!(
        resolved.conversation_id == input.conversation_id,
        "input conversation mismatch"
    );
    let trigger = message_trigger(message_id);
    if resolved.owner_node == local {
        if let Some(job) = load_job(connection, &input.conversation_id, &trigger)? {
            return Ok(job.receipt(network));
        }
        if resolved.task_revision != input.input.route.expected_revision {
            return admit_ended_from(
                connection,
                network,
                &input.conversation_id,
                &trigger,
                TriggerKind::Human,
                message_id,
                Some("input task revision changed"),
            );
        }
    }
    if input.deferred || input.cancelled {
        return Ok(AdmissionReceipt {
            network_id: network.into(),
            conversation_id: input.conversation_id,
            trigger,
            state: if input.cancelled {
                "cancelled"
            } else {
                "deferred"
            }
            .into(),
        });
    }
    if resolved.owner_node == local {
        let refusal = match &input.input.route.target {
            crate::workspace::InputTarget::Routine { .. } => {
                let session = load_scoped_session(
                    connection,
                    &SessionKey {
                        conversation_id: input.conversation_id.clone(),
                        scope: resolved.scope.clone(),
                    },
                )?;
                session
                    .active
                    .is_none()
                    .then_some("routine_has_no_active_turn")
            }
            crate::workspace::InputTarget::Work { work_id } => {
                let work = super::reduce::work_from(connection, network, work_id)?
                    .context("work not found")?;
                if work.outcome.is_some() {
                    Some("work_has_no_active_turn")
                } else if !work.resolved.provider.supports_steer() {
                    Some("provider_has_no_native_input")
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(reason) = refusal {
            return admit_ended_from(
                connection,
                network,
                &input.conversation_id,
                &trigger,
                TriggerKind::Human,
                message_id,
                Some(reason),
            );
        }
    }
    if resolved.owner_node == local {
        admit_from(
            connection,
            network,
            &input.conversation_id,
            &trigger,
            TriggerKind::Human,
            message_id,
        )
    } else {
        queue_delivery_from(connection, network, &input.conversation_id, &trigger)
    }
}

pub(crate) fn admit_assignment_from(
    connection: &Connection,
    network: &str,
    local: &str,
    assignment: &crate::workspace::Assignment,
) -> Result<AdmissionReceipt> {
    ensure!(
        super::workspace::assignment_admission_allowed_from(connection, network, assignment)?,
        "assignment admission is stale or revoked"
    );
    let bot = super::bot_settings::find_bot(connection, network, &assignment.bot_id)?;
    let conversation = &bot.conversation_id;
    let trigger = assignment_trigger(&assignment.assignment_id);
    if assignment.execution_node != local {
        return queue_delivery_from(connection, network, conversation, &trigger);
    }
    let owner = conversation_from(connection, network, conversation)?
        .context("assignment Bot conversation missing")?;
    if let Some(work_id) = &assignment.work_id {
        let work = super::reduce::work_from(connection, network, work_id)?
            .context("assignment work missing")?;
        ensure!(
            work.target_node == local && work.conversation_id == *conversation,
            "assignment work belongs to another target"
        );
        return Ok(AdmissionReceipt {
            network_id: network.into(),
            conversation_id: conversation.clone(),
            trigger,
            state: "attached".into(),
        });
    }
    ensure!(
        owner.owner.as_deref() == Some(local) && owner.owner_epoch == assignment.bot_owner_epoch,
        "assignment owner permission is stale"
    );
    super::workspace::bind_waiting_workspace_inputs_from(connection, network, assignment)?;
    if let Some(source) = &assignment.trigger_message_id
        && let Some(route) =
            super::workspace::input_route_from(connection, network, conversation, source)?
        && route.expected_revision == Some(assignment.started_revision)
        && target_scope(&route.target)
            == (SessionScope::WorkspaceTask {
                task_id: assignment.task_id.clone(),
            })
    {
        return admit_from(
            connection,
            network,
            conversation,
            &message_trigger(source),
            TriggerKind::Human,
            source,
        );
    }
    if let Some(job) = load_job(connection, conversation, &trigger)? {
        return Ok(job.receipt(network));
    }
    let scope = SessionScope::WorkspaceTask {
        task_id: assignment.task_id.clone(),
    };
    let mut session = load_scoped_session(
        connection,
        &SessionKey {
            conversation_id: conversation.clone(),
            scope: scope.clone(),
        },
    )?;
    ensure!(
        queued_jobs(connection, conversation)?.len() < MAX_PENDING_JOBS,
        "scheduler inbox is full"
    );
    let job = SchedulerJob {
        conversation_id: conversation.clone(),
        scope,
        trigger: trigger.clone(),
        kind: TriggerKind::WorkspaceTask,
        sequence: session.next_sequence,
        basis: log::version_vector_from(connection, network)?,
        reply_to: assignment.assignment_id.clone(),
        message_id: reply_message_id(conversation, &trigger, assignment.bot_owner_epoch),
        runtime: None,
        pending_check: false,
        tool_calls: false,
        accepted_at_ms: accept_time_from(connection)?,
        state: JobState::Queued,
    };
    session.next_sequence = session
        .next_sequence
        .checked_add(1)
        .context("scheduler queue sequence overflow")?;
    save_job(connection, &job)?;
    save_session(connection, &session)?;
    Ok(job.receipt(network))
}

/// `declined` records the trigger as already cancelled with that evidence, so it never runs here.
fn admit_ended_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
    kind: TriggerKind,
    reply_to: &str,
    declined: Option<&str>,
) -> Result<AdmissionReceipt> {
    if let Some(job) = load_job(connection, conversation, trigger)? {
        return Ok(job.receipt(network));
    }
    let scope = if let Some(route) =
        super::workspace::input_route_from(connection, network, conversation, reply_to)?
    {
        super::workspace::resolve_input_target_from(connection, network, &route.target)?.scope
    } else {
        match kind {
            TriggerKind::AgentTask => SessionScope::Task {
                work_id: reply_to.into(),
            },
            TriggerKind::Schedule => SessionScope::Routine {
                trigger: trigger.into(),
            },
            TriggerKind::WorkResult | TriggerKind::Answer | TriggerKind::WorkQuestion => {
                trigger_scope_from(connection, network, conversation, trigger)?
            }
            _ => SessionScope::Main,
        }
    };
    let mut session = load_scoped_session(
        connection,
        &SessionKey {
            conversation_id: conversation.into(),
            scope: scope.clone(),
        },
    )?;
    // What reaches a deleted bot is recorded as cancelled, so a sender's retry reads it back.
    // An agent task waits for `claim_next_in_session`, which also ends its work.
    let deleted = kind != TriggerKind::AgentTask
        && super::bots::bot_deleted_from(connection, network, conversation)?;
    let ended = declined.or(deleted.then_some(BOT_DELETED));
    ensure!(
        ended.is_some() || queued_jobs(connection, conversation)?.len() < MAX_PENDING_JOBS,
        "scheduler inbox is full; trigger was not admitted"
    );
    if kind == TriggerKind::Human && ended.is_none() {
        super::workspace::freeze_workspace_input_assignment_from(
            connection,
            network,
            conversation,
            reply_to,
            None,
        )?;
    }
    let job = SchedulerJob {
        conversation_id: conversation.into(),
        scope,
        trigger: trigger.into(),
        kind,
        sequence: super::workspace::queued_workspace_input_from(connection, network, reply_to)?
            .map_or(session.next_sequence, |input| input.effective_order),
        basis: log::version_vector_from(connection, network)?,
        reply_to: reply_to.into(),
        message_id: reply_message_id(
            conversation,
            trigger,
            conversation_from(connection, network, conversation)?.map_or(0, |c| c.owner_epoch),
        ),
        runtime: None,
        pending_check: false,
        tool_calls: false,
        accepted_at_ms: accept_time_from(connection)?,
        state: match ended {
            Some(evidence) => JobState::Cancelled {
                attempt: None,
                evidence: evidence.into(),
            },
            None => JobState::Queued,
        },
    };
    session.next_sequence = session
        .next_sequence
        .checked_add(1)
        .context("scheduler queue sequence overflow")?;
    save_job(connection, &job)?;
    save_session(connection, &session)?;
    Ok(job.receipt(network))
}

/// A delivery that never reached the conversation's owner ends its trigger on this Node,
/// cancelled with `evidence`, so the sender reads it as ended instead of still on its way. A
/// trigger with no turn of its own to show (an assignment) is reported by the mailbox alone.
pub(crate) fn record_undelivered_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
    evidence: &str,
) -> Result<()> {
    let (kind, reply_to) = match Trigger::decode(trigger) {
        Ok(Trigger::Message(message_id)) => {
            let answer = message_from(connection, network, conversation, message_id)?
                .is_some_and(|message| message.answers.is_some());
            let kind = if answer {
                TriggerKind::Answer
            } else {
                TriggerKind::Human
            };
            (kind, message_id.to_owned())
        }
        Ok(Trigger::BotMessage(message_id)) => (TriggerKind::BotMessage, message_id.to_owned()),
        Ok(Trigger::Work(work_id)) => (
            TriggerKind::WorkResult,
            report_origin_from(connection, network, conversation, trigger)?
                .map_or_else(|| work_id.to_owned(), |origin| origin.reply_to),
        ),
        _ => return Ok(()),
    };
    admit_ended_from(
        connection,
        network,
        conversation,
        trigger,
        kind,
        &reply_to,
        Some(evidence),
    )?;
    Ok(())
}

fn staged_memory_result(staged: &StagedMemory) -> Value {
    json!({
        "state":"staged",
        "memory_id":staged.memory_id,
        "before":staged.before,
        "after":staged.after,
        "base":staged.base,
        "commit":"turn_completed"
    })
}

fn stage_memory_from(
    connection: &Connection,
    session: &mut SchedulerSession,
    network: &str,
    trigger: &str,
    call_ref: &str,
    request: super::bot_settings::ChangeRequest,
) -> Result<crate::tools::ToolOutcome> {
    use super::bot_settings::ChangeRequest;
    use crate::tools::Execution;
    vibeface_protocol::validate_id(call_ref).map_err(anyhow::Error::msg)?;
    let conversation = &session.conversation_id;
    let change_id = super::bot_settings::change_id(conversation, trigger, call_ref);
    if let Some(record) = super::bot_settings::change_from(connection, network, &change_id)? {
        ensure!(
            matches!(&record.change, BotChange::Memory { memory_id, after, .. }
                if request.matches_memory(memory_id, after.as_deref())),
            "call_ref {call_ref} already made a different memory mutation"
        );
        return Ok(Execution::Applied.result(json!({"state":"committed","record":record})));
    }
    ensure!(
        session.active.as_deref() == Some(trigger),
        "scheduler attempt is no longer active"
    );
    ensure!(
        super::bot_settings::user_cause(connection, network, conversation, trigger)?.is_some(),
        super::bot_settings::NOT_FROM_USER
    );
    let staged = &session.shown.staged_memories;
    if let Some(previous) = staged.get(call_ref) {
        ensure!(
            request.matches_memory(&previous.memory_id, previous.after.as_deref()),
            "call_ref {call_ref} already staged a different memory mutation"
        );
        return Ok(Execution::Pending.result(staged_memory_result(previous)));
    }
    let committed = super::bot_settings::memory_records_from(connection, network, conversation)?;
    let (memory_id, before, after, base, essential) = match request {
        ChangeRequest::Remember { memory_id, text } => {
            validate_memory(&text)?;
            let memory_id = memory_id.unwrap_or_else(|| {
                format!(
                    "memory-{}",
                    super::bot_settings::change_digest(conversation, trigger, call_ref),
                )
            });
            vibeface_protocol::validate_id(&memory_id).map_err(anyhow::Error::msg)?;
            let record = super::bot_settings::memory_state_from(
                connection,
                network,
                conversation,
                &memory_id,
            )?;
            let before = record.as_ref().and_then(|record| record.text.clone());
            if let Some(record) = &record {
                ensure!(
                    !record.metadata.user_controlled,
                    "this note is user-controlled; change it directly"
                );
            }
            ensure!(
                !committed.iter().any(|entry| entry.entry.text == text),
                "this note is already kept"
            );
            if before.is_none() {
                let staged_adds = staged
                    .values()
                    .filter(|entry| entry.before.is_none() && entry.after.is_some())
                    .count();
                ensure!(
                    committed.len() + staged_adds < MAX_MEMORIES,
                    "this bot already keeps {MAX_MEMORIES} notes; forget one first"
                );
            }
            (
                memory_id,
                before,
                Some(text),
                record
                    .as_ref()
                    .map_or_else(MemoryBase::absent, |record| record.metadata.base()),
                record
                    .as_ref()
                    .is_none_or(|record| record.metadata.essential),
            )
        }
        ChangeRequest::Forget {
            memory_id,
            expected_revision,
        } => {
            let record = super::bot_settings::memory_state_from(
                connection,
                network,
                conversation,
                &memory_id,
            )?
            .context("note not found for this bot")?;
            ensure!(
                !record.metadata.user_controlled,
                "this note is user-controlled; change it directly"
            );
            if let Some(expected) = expected_revision.as_deref() {
                ensure!(
                    record.metadata.revision == expected,
                    "note revision changed (expected {expected}, current {}); recall before forgetting",
                    record.metadata.revision
                );
            }
            (
                memory_id,
                Some(record.text.context("note not found for this bot")?),
                None,
                record.metadata.base(),
                record.metadata.essential,
            )
        }
        _ => bail!("only remember and forget use turn memory staging"),
    };
    ensure!(
        !staged.values().any(|entry| entry.memory_id == memory_id),
        "memory {memory_id} already has a staged mutation in this turn"
    );
    let mutation = StagedMemory {
        call_ref: call_ref.into(),
        memory_id,
        before,
        after,
        base,
        origin: AutomaticMemoryOrigin::Agent,
        essential,
    };
    let result = staged_memory_result(&mutation);
    session
        .shown
        .staged_memories
        .insert(call_ref.to_owned(), mutation);
    Ok(Execution::Pending.result(result))
}

/// Another writer holds the directory. A work refused with it at its first reservation has
/// reserved nothing.
pub(crate) const RESOURCE_CONFLICT: &str =
    "resource_conflict: work resources are reserved by another active execution";

impl Store {
    pub(crate) fn work_native_execution(
        &self,
        network: &str,
        work_id: &str,
    ) -> Result<Option<crate::work::NativeExecution>> {
        let work = super::reduce::work_from(&self.connection, network, work_id)?
            .context("accepted work scope missing")?;
        native_reservation_from(&self.connection, network, &work)?
            .as_ref()
            .map(reserved_execution)
            .transpose()
            .map(Option::flatten)
    }

    pub(crate) fn work_shares_native_execution(
        &self,
        network: &str,
        left: &WorkProjection,
        right: &WorkProjection,
    ) -> Result<bool> {
        work_shares_native_execution_from(&self.connection, network, left, right)
    }

    pub(crate) fn work_native_submission_reserved(&self, work_id: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_meta WHERE key=?)",
            [format!("work-native-submission:{work_id}")],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn work_native_directory_matches_reservation(
        &self,
        network: &str,
        work: &WorkProjection,
        actual_cwd: &str,
    ) -> Result<bool> {
        let encoded: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM identity_meta WHERE key=?",
                [format!("work-native-submission:{}", work.work_id)],
                |row| row.get(0),
            )
            .optional()?;
        let Some(encoded) = encoded else {
            return Ok(false);
        };
        let reservation: Value = serde_json::from_str(&encoded)?;
        Ok(reservation["network_id"] == network
            && reservation["work_id"] == work.work_id
            && reservation["conversation_id"] == work.conversation_id
            && reservation["native_cwd"] == actual_cwd)
    }

    pub(crate) fn reserve_work_native_submission(
        &mut self,
        network: &str,
        work: &crate::work::WorkSpec,
        actual_cwd: &str,
        execution: Option<&crate::work::NativeExecution>,
    ) -> Result<bool> {
        if let Some(execution) = execution {
            ensure!(
                work.kind == WorkKind::Agent(Provider::Codex)
                    && work.thread.as_deref() == Some(execution.thread_id.as_str())
                    && !execution.turn_id.is_empty(),
                "native execution permit differs from the work"
            );
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = format!("work-native-submission:{}", work.work_id);
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_meta WHERE key=?)",
            [&key],
            |row| row.get(0),
        )?;
        if existing {
            return Ok(false);
        }
        let mut registered = super::reduce::work_from(&tx, network, &work.work_id)?
            .context("accepted work scope missing")?;
        registered.cwd = actual_cwd.to_owned();
        ensure!(
            work_native_authority_allowed_from(&tx, network, &registered)?,
            "work has no active authority for native submission"
        );
        let allowed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM work_runs WHERE work_id=?1 AND conversation_id=?2 AND (state='accepted' OR (state='starting' AND ?3 IS NOT NULL AND thread_id=?3 AND turn_id IS NULL)) AND NOT EXISTS(SELECT 1 FROM work_stops WHERE work_id=?1))",params![work.work_id,work.conversation,work.thread],|row|row.get(0))?;
        ensure!(
            allowed
                && !super::admission::peer_cancelled_from(
                    &tx,
                    network,
                    &work.conversation,
                    &work.work_id
                )?,
            "work no longer permits its first native submission"
        );
        let value = json!({"network_id":network,"work_id":work.work_id,"conversation_id":work.conversation,"spec_digest":crate::crypto::digest(&serde_json::to_vec(work)?),"native_cwd":actual_cwd,"reserved_at_ms":crate::clock::now_ms()});
        let mut value = value;
        if let Some(execution) = execution {
            value["native_execution"] = serde_json::to_value(execution)?;
        }
        tx.execute(
            "INSERT INTO identity_meta(key,value) VALUES(?,?)",
            params![key, serde_json::to_string(&value)?],
        )?;
        if !super::workspace::work_resources_available_from(&tx, network, &registered)? {
            return Err(ExecFailure::new(FailureKind::WriterBusy, RESOURCE_CONFLICT).into());
        }
        // A work that waited for this directory gets its send window from now.
        if tx.execute(
            "DELETE FROM identity_meta WHERE key=?",
            [super::work::wait_key(&work.work_id)],
        )? > 0
        {
            tx.execute(
                "UPDATE work_runs SET send_by_ms=?2 WHERE work_id=?1",
                params![
                    work.work_id,
                    crate::clock::now_ms() + crate::work::SEND_WINDOW_MS
                ],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn begin_reserved_work_native_input(
        &mut self,
        network: &str,
        work: &crate::work::WorkSpec,
        thread: &str,
        actual_cwd: &str,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = format!("work-native-submission:{}", work.work_id);
        let encoded: String = tx
            .query_row(
                "SELECT value FROM identity_meta WHERE key=?",
                [&key],
                |row| row.get(0),
            )
            .context("work native submission has not been reserved")?;
        let mut reservation: Value = serde_json::from_str(&encoded)?;
        ensure!(
            reservation["network_id"] == network
                && reservation["spec_digest"] == crate::crypto::digest(&serde_json::to_vec(work)?)
                && reservation["native_cwd"] == actual_cwd,
            "native input differs from the reserved work"
        );
        ensure!(
            reservation.get("first_input_started_at_ms").is_none(),
            "native input may already have been submitted; query the original work"
        );
        let allowed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_runs WHERE work_id=?1 AND conversation_id=?2 AND state='starting' AND thread_id=?3 AND turn_id IS NULL AND NOT EXISTS(SELECT 1 FROM work_stops WHERE work_id=?1))",
            params![work.work_id, work.conversation, thread], |row| row.get(0),
        )?;
        let mut registered = super::reduce::work_from(&tx, network, &work.work_id)?
            .context("accepted work scope missing")?;
        registered.cwd = actual_cwd.to_owned();
        ensure!(
            allowed
                && work_native_authority_allowed_from(&tx, network, &registered)?
                && !super::admission::peer_cancelled_from(
                    &tx,
                    network,
                    &work.conversation,
                    &work.work_id
                )?,
            "work no longer permits its first native input"
        );
        if !super::workspace::work_resources_available_from(&tx, network, &registered)? {
            return Err(ExecFailure::new(FailureKind::WriterBusy, RESOURCE_CONFLICT).into());
        }
        reservation["first_input_started_at_ms"] = json!(crate::clock::now_ms());
        reservation["native_thread"] = json!(thread);
        tx.execute(
            "UPDATE identity_meta SET value=? WHERE key=?",
            params![serde_json::to_string(&reservation)?, key],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn work_native_resources_available(
        &self,
        network: &str,
        work_id: &str,
        actual_cwd: &str,
    ) -> Result<bool> {
        let mut work = super::reduce::work_from(&self.connection, network, work_id)?
            .context("accepted work scope missing")?;
        work.cwd = actual_cwd.to_owned();
        super::workspace::work_resources_available_from(&self.connection, network, &work)
    }

    pub(crate) fn work_native_write_allowed(&self, network: &str, work_id: &str) -> Result<bool> {
        let work = super::reduce::work_from(&self.connection, network, work_id)?
            .context("accepted work scope missing")?;
        work_native_write_allowed_from(&self.connection, network, &work)
    }

    pub(crate) fn work_native_authority_allowed(
        &self,
        network: &str,
        work_id: &str,
    ) -> Result<bool> {
        let work = super::reduce::work_from(&self.connection, network, work_id)?
            .context("accepted work scope missing")?;
        work_native_authority_allowed_from(&self.connection, network, &work)
    }

    pub(crate) fn scheduler_work_trigger(
        &self,
        network: &str,
        local: &str,
        job: &SchedulerJob,
    ) -> Result<String> {
        if matches!(job.scope, SessionScope::WorkspaceTask { .. }) {
            let assignment = super::workspace::workspace_assignment_for_job_from(
                &self.connection,
                network,
                local,
                job,
            )?
            .context("task turn has no fixed assignment")?;
            Ok(assignment_trigger(&assignment.assignment_id))
        } else {
            Ok(job.trigger.clone())
        }
    }

    /// See `ensure_dispatch_depth`; `trigger` is the one the new work would carry.
    pub(crate) fn ensure_dispatch_depth(
        &self,
        network: &str,
        conversation: &str,
        trigger: &str,
    ) -> Result<()> {
        ensure_dispatch_depth(&self.connection, network, conversation, trigger)
    }

    pub(crate) fn input_attachment_events(
        &self,
        network: &str,
        message_id: &str,
    ) -> Result<Vec<HashedEvent>> {
        Ok(self
            .input_attachment_source(network, message_id)?
            .filter(|source| !source.input.input.attachments.is_empty())
            .map(|source| vec![source.source])
            .unwrap_or_default())
    }

    pub(crate) fn scheduler_work_in_scope(
        &self,
        network: &str,
        job: &SchedulerJob,
        work_id: &str,
    ) -> Result<bool> {
        if matches!(&job.scope, SessionScope::Task { work_id:own } if own == work_id) {
            return Ok(true);
        }
        if let SessionScope::WorkspaceTask { task_id } = &job.scope
            && self
                .workspace_task(network, task_id)?
                .and_then(|task| task.current_assignment)
                .map(|id| self.workspace_assignment(network, &id))
                .transpose()?
                .flatten()
                .is_some_and(|assignment| assignment.work_id.as_deref() == Some(work_id))
        {
            return Ok(true);
        }
        let trigger = match super::reduce::work_from(&self.connection, network, work_id)? {
            Some(work) if work.conversation_id == job.conversation_id => work.trigger,
            Some(_) => return Ok(false),
            None => match super::work::dispatch_from(&self.connection, work_id)? {
                Some(dispatch) if dispatch.spec.conversation == job.conversation_id => {
                    dispatch.spec.trigger
                }
                _ => return Ok(false),
            },
        };
        Ok(
            trigger_scope_from(&self.connection, network, &job.conversation_id, &trigger)?
                == job.scope,
        )
    }

    pub(crate) fn scheduler_native_in_scope(
        &self,
        network: &str,
        job: &SchedulerJob,
        thread: &str,
    ) -> Result<bool> {
        let targets = self.native_input_targets(network, &job.conversation_id, thread, "")?;
        if targets.is_empty() {
            return Ok(job.scope == SessionScope::Main);
        }
        for target in targets {
            let in_scope = match target {
                crate::workspace::InputTarget::Work { work_id } => {
                    self.scheduler_work_in_scope(network, job, &work_id)?
                }
                target => target_scope(&target) == job.scope,
            };
            if !in_scope {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn scheduler_scope_events(
        &self,
        network: &str,
        job: &SchedulerJob,
        events: Vec<HashedEvent>,
    ) -> Result<Vec<HashedEvent>> {
        events
            .into_iter()
            .filter_map(|event| {
                match event_in_session_scope_from(
                    &self.connection,
                    network,
                    &job.conversation_id,
                    &job.scope,
                    &event.event,
                ) {
                    Ok(true) => Some(Ok(event)),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                }
            })
            .collect()
    }

    pub(crate) fn main_event_allowed(
        &self,
        network: &str,
        conversation: &str,
        event: &HashedEvent,
    ) -> Result<bool> {
        event_in_session_scope_from(
            &self.connection,
            network,
            conversation,
            &SessionScope::Main,
            &event.event,
        )
    }

    pub(crate) fn main_history_page(
        &self,
        network: &str,
        conversation: &str,
        basis: &VersionVector,
        at: Option<(&str, u64, bool)>,
        filter: super::HistoryFilter<'_>,
        limit: usize,
    ) -> Result<(Vec<HashedEvent>, bool)> {
        let after = at.is_some_and(|(_, _, after)| after);
        let mut cursor = at.map(|(author, seq, _)| (author.to_owned(), seq));
        let mut rows = Vec::new();
        loop {
            let (events, more) = self.search_history_page(
                network,
                conversation,
                basis,
                cursor
                    .as_ref()
                    .map(|(author, seq)| (author.as_str(), *seq, after)),
                super::HistoryFilter {
                    kinds: filter.kinds,
                    author: filter.author,
                    keyword: filter.keyword,
                },
                100,
            )?;
            let Some(last) = events.last() else {
                return Ok((rows, false));
            };
            cursor = Some((last.event.author.clone(), last.event.seq));
            for event in events {
                if !self.main_event_allowed(network, conversation, &event)? {
                    continue;
                }
                if rows.len() == limit {
                    return Ok((rows, true));
                }
                rows.push(event);
            }
            if !more {
                return Ok((rows, false));
            }
        }
    }

    pub(crate) fn scheduler_late_inputs(
        &self,
        network: &str,
        job: &SchedulerJob,
    ) -> Result<Vec<HashedEvent>> {
        let mut events = Vec::new();
        for input in accepted_steering_jobs(&self.connection, job)? {
            if let Some(message) = message_from(
                &self.connection,
                network,
                &job.conversation_id,
                &input.reply_to,
            )? && let Some(event) =
                log::event_from(&self.connection, network, &message.event_hash)?
            {
                events.push(HashedEvent {
                    hash: message.event_hash,
                    event,
                });
            }
        }
        self.scheduler_scope_events(network, job, events)
    }

    pub(crate) fn scheduler_history_page(
        &self,
        network: &str,
        job: &SchedulerJob,
        at: Option<(&str, u64, bool)>,
        filter: super::HistoryFilter<'_>,
        limit: usize,
    ) -> Result<(Vec<HashedEvent>, bool)> {
        let late = self.scheduler_late_inputs(network, job)?;
        let mut basis = job.basis.clone();
        for event in &late {
            let seq = basis.entry(event.event.author.clone()).or_default();
            *seq = (*seq).max(event.event.seq);
        }
        let after = at.is_some_and(|(_, _, after)| after);
        let mut cursor = at.map(|(author, seq, _)| (author.to_owned(), seq));
        let mut result = Vec::new();
        loop {
            let (page, more) = self.search_history_page(
                network,
                &job.conversation_id,
                &basis,
                cursor
                    .as_ref()
                    .map(|(author, seq)| (author.as_str(), *seq, after)),
                super::HistoryFilter {
                    kinds: filter.kinds,
                    author: filter.author,
                    keyword: filter.keyword,
                },
                100,
            )?;
            let Some(last) = page.last() else {
                return Ok((result, false));
            };
            cursor = Some((last.event.author.clone(), last.event.seq));
            for event in self.scheduler_scope_events(network, job, page)? {
                if event.event.seq > job.basis.get(&event.event.author).copied().unwrap_or(0)
                    && !late.iter().any(|input| input.hash == event.hash)
                {
                    continue;
                }
                if result.len() == limit {
                    return Ok((result, true));
                }
                result.push(event);
            }
            if !more {
                return Ok((result, false));
            }
        }
    }

    pub(crate) fn scheduler_event_allowed(
        &self,
        network: &str,
        job: &SchedulerJob,
        event: &HashedEvent,
    ) -> Result<bool> {
        if !event_in_session_scope_from(
            &self.connection,
            network,
            &job.conversation_id,
            &job.scope,
            &event.event,
        )? {
            return Ok(false);
        }
        Ok(
            event.event.seq <= job.basis.get(&event.event.author).copied().unwrap_or(0)
                || self
                    .scheduler_late_inputs(network, job)?
                    .iter()
                    .any(|input| input.hash == event.hash),
        )
    }

    pub(crate) fn main_blob_scope(
        &self,
        network: &str,
        conversation: &str,
        hash: &str,
    ) -> Result<Option<String>> {
        for event in attachment_sources_from(&self.connection, network, conversation, hash)? {
            if self.main_event_allowed(network, conversation, &event)? {
                return Ok(Some(conversation.into()));
            }
        }
        for source in self.edited_attachment_sources(network, conversation, hash)? {
            if self.main_event_allowed(network, conversation, &source.original)? {
                return Ok(Some(conversation.into()));
            }
        }
        Ok(None)
    }

    pub(crate) fn scheduler_blob_scope(
        &self,
        network: &str,
        job: &SchedulerJob,
        hash: &str,
    ) -> Result<Option<String>> {
        for event in attachment_sources_from(&self.connection, network, &job.conversation_id, hash)?
        {
            if self.scheduler_event_allowed(network, job, &event)? {
                return Ok(Some(job.conversation_id.clone()));
            }
        }
        for source in self.edited_attachment_sources(network, &job.conversation_id, hash)? {
            if self.scheduler_event_allowed(network, job, &source.original)?
                && source.source.event.seq
                    <= job
                        .basis
                        .get(&source.source.event.author)
                        .copied()
                        .unwrap_or(0)
            {
                return Ok(Some(job.conversation_id.clone()));
            }
        }
        for input in accepted_steering_jobs(&self.connection, job)? {
            if let Some(source) = self.input_attachment_source(network, &input.reply_to)?
                && source.input.conversation_id == job.conversation_id
                && source
                    .input
                    .input
                    .attachments
                    .iter()
                    .any(|attachment| attachment.hash == hash)
                && self.scheduler_event_allowed(network, job, &source.original)?
            {
                return Ok(Some(job.conversation_id.clone()));
            }
        }
        Ok(None)
    }

    pub(crate) fn pending_workspace_input_admissions(&self, network: &str) -> Result<Vec<String>> {
        Ok(self
            .connection
            .prepare("SELECT value FROM identity_meta WHERE key LIKE ? ORDER BY key")?
            .query_map([format!("workspace-input-admission:{network}:%")], |row| {
                row.get(0)
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn admit_workspace_input(
        &mut self,
        network: &str,
        local: &str,
        message_id: &str,
    ) -> Result<AdmissionReceipt> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let receipt = admit_workspace_input_from(&tx, network, local, message_id)?;
        tx.commit()?;
        Ok(receipt)
    }

    pub fn refuse_workspace_input(
        &mut self,
        network: &str,
        message_id: &str,
        reason: &str,
    ) -> Result<AdmissionReceipt> {
        let input = self
            .workspace_input(network, message_id)?
            .context("input not found")?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let receipt = admit_ended_from(
            &tx,
            network,
            &input.conversation_id,
            &message_trigger(message_id),
            TriggerKind::Human,
            message_id,
            Some(reason),
        )?;
        finish_workspace_input_admission_from(&tx, network, message_id)?;
        tx.commit()?;
        Ok(receipt)
    }

    pub(crate) fn workspace_task_input_allowed(
        &self,
        network: &str,
        task_id: &str,
    ) -> Result<bool> {
        super::workspace::task_input_allowed_from(&self.connection, network, task_id)
    }

    pub fn input_receipt(
        &self,
        network: &str,
        local: &str,
        message_id: &str,
    ) -> Result<Option<Value>> {
        let Some(input) = self.queued_workspace_input(network, message_id)? else {
            return Ok(None);
        };
        let resolved = self.resolve_input_target(network, &input.input.route.target)?;
        let job = load_job(
            &self.connection,
            &input.conversation_id,
            &message_trigger(message_id),
        )?;
        let mut turn = None;
        let mut reason = None;
        let stage = match job.as_ref().map(|job| &job.state) {
            None if input.cancelled => {
                reason = Some("cancelled_before_delivery".into());
                "refused"
            }
            None if input.deferred => {
                reason = Some("deferred".to_owned());
                "owner_accepted"
            }
            None => {
                reason = Some(
                    if resolved.owner_node == local {
                        "awaiting_admission"
                    } else {
                        "awaiting_owner"
                    }
                    .to_owned(),
                );
                "entry_accepted"
            }
            Some(JobState::Queued | JobState::Claimed { .. }) => "owner_accepted",
            Some(JobState::Steering {
                receipt, uncertain, ..
            }) => {
                if let Some(receipt) = receipt {
                    turn = receipt.actual_turn_id.clone();
                    "provider_accepted"
                } else {
                    reason = Some("native_delivery_unconfirmed".into());
                    if *uncertain { "unknown" } else { "submitting" }
                }
            }
            Some(JobState::Steered {
                outcome, receipt, ..
            }) => {
                turn = receipt
                    .as_ref()
                    .and_then(|receipt| receipt.actual_turn_id.clone());
                if *outcome == SteerOutcome::Unknown || turn.is_none() {
                    reason = Some("native_delivery_unconfirmed".into());
                    "unknown"
                } else {
                    "associated"
                }
            }
            Some(JobState::Cancelled {
                attempt: None,
                evidence,
            }) => {
                reason = Some(evidence.clone());
                "refused"
            }
            Some(JobState::Failed { failure, .. })
                if job.as_ref().is_some_and(|job| job.retryable()) =>
            {
                reason = Some(failure.detail.clone());
                "refused"
            }
            Some(JobState::Completed { attempt }) => {
                turn = manager_turn(&self.connection, &attempt.id)?.map(|(_, turn)| turn);
                "associated"
            }
            Some(JobState::Running { attempt }) => {
                turn = manager_turn(&self.connection, &attempt.id)?.map(|(_, turn)| turn);
                if turn.is_some() {
                    "provider_accepted"
                } else {
                    "owner_accepted"
                }
            }
            Some(_) => {
                reason = Some("execution_result_unconfirmed".into());
                "unknown"
            }
        };
        let retry_safe = resolved.owner_node == local
            && workspace_input_releasable_from(
                &self.connection,
                network,
                &input.conversation_id,
                message_id,
            )?;
        Ok(Some(json!({
            "message_id": message_id, "target":input.input.route.target,
            "control_event":input.control_event,
            "stage":stage,"actual_turn_id":turn,"reason":reason,"retry_safe":retry_safe,
        })))
    }

    pub fn workspace_input_accepted(
        &self,
        network: &str,
        conversation: &str,
        message_id: &str,
    ) -> Result<bool> {
        ensure!(
            self.workspace_input(network, message_id)?
                .is_some_and(|input| input.conversation_id == conversation),
            "input not found in conversation"
        );
        Ok(
            load_job(&self.connection, conversation, &message_trigger(message_id))?.is_some_and(
                |job| {
                    matches!(
                        job.state,
                        JobState::Steering {
                            receipt: Some(_),
                            ..
                        } | JobState::Steered {
                            receipt: Some(_),
                            ..
                        } | JobState::Completed { .. }
                    ) || matches!(job.state, JobState::Running { .. })
                        && job
                            .runtime
                            .as_ref()
                            .is_some_and(|runtime| runtime.execution == TurnExecution::Started)
                },
            ),
        )
    }

    pub(crate) fn staged_memory_call(
        &self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        call_ref: &str,
    ) -> Result<Option<Value>> {
        Ok(self
            .staged_memory_overlay(conversation, trigger, attempt_id)?
            .iter()
            .find(|mutation| mutation.call_ref == call_ref)
            .map(staged_memory_result))
    }

    pub(crate) fn staged_memory_overlay(
        &self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
    ) -> Result<Vec<StagedMemory>> {
        let Some(job) = load_job(&self.connection, conversation, trigger)? else {
            return Ok(Vec::new());
        };
        let session = load_job_session(&self.connection, &job)?;
        ensure!(
            job.state
                .attempt()
                .is_some_and(|attempt| attempt.id == attempt_id),
            "scheduler attempt does not match"
        );
        Ok(session.shown.staged_memories.into_values().collect())
    }

    /// Stage a memory mutation for the active turn. It becomes a signed event only on completion.
    #[expect(
        clippy::too_many_arguments,
        reason = "the active turn and its tool call"
    )]
    pub fn stage_memory(
        &mut self,
        network: &str,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        call_ref: &str,
        request: super::bot_settings::ChangeRequest,
        at: i64,
    ) -> Result<Value> {
        Ok(self
            .stage_memory_outcome(
                network,
                conversation,
                trigger,
                attempt_id,
                call_ref,
                request,
                at,
            )?
            .value)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the active turn and its tool call"
    )]
    pub(crate) fn stage_memory_outcome(
        &mut self,
        network: &str,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        call_ref: &str,
        request: super::bot_settings::ChangeRequest,
        _at: i64,
    ) -> Result<crate::tools::ToolOutcome> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = load_job(&tx, conversation, trigger)?.context("scheduler job missing")?;
        let mut session = load_job_session(&tx, &job)?;
        ensure!(
            job.state
                .attempt()
                .is_some_and(|attempt| attempt.id == attempt_id),
            "scheduler attempt does not match"
        );
        let result = stage_memory_from(&tx, &mut session, network, trigger, call_ref, request)?;
        save_session(&tx, &session)?;
        tx.commit()?;
        Ok(result)
    }

    /// The user messages of a conversation this Node schedules that no device answered, in
    /// conversation order: no completed reply, not answered inside a reply they were steered
    /// into, and no turn here. A former owner left them; only the user starts them again.
    pub fn unanswered_messages(
        &self,
        network: &str,
        local: &str,
        conversation: &str,
    ) -> Result<Vec<String>> {
        Ok(
            unanswered_from(&self.connection, network, local, conversation)?
                .into_iter()
                .map(|(message_id, _)| message_id)
                .collect(),
        )
    }

    /// Queues a reply here to each of `message_ids` that is still unanswered. A retry finds them
    /// queued and admits nothing again.
    pub fn reply_unanswered(
        &mut self,
        network: &str,
        local: &str,
        conversation: &str,
        message_ids: &[String],
    ) -> Result<Vec<AdmissionReceipt>> {
        self.settle_unanswered(network, local, conversation, message_ids, None)
    }

    /// The user wants no reply to `message_ids`: each still unanswered is recorded here as
    /// cancelled before it started, so it is no longer listed and never runs. Like the queue, the
    /// record stays on this owner. A retry finds them recorded and changes nothing.
    pub fn dismiss_unanswered(
        &mut self,
        network: &str,
        local: &str,
        conversation: &str,
        message_ids: &[String],
    ) -> Result<Vec<AdmissionReceipt>> {
        self.settle_unanswered(network, local, conversation, message_ids, Some(DECLINED))
    }

    fn settle_unanswered(
        &mut self,
        network: &str,
        local: &str,
        conversation: &str,
        message_ids: &[String],
        declined: Option<&str>,
    ) -> Result<Vec<AdmissionReceipt>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut receipts = Vec::new();
        for (message_id, answers) in unanswered_from(&tx, network, local, conversation)? {
            if !message_ids.contains(&message_id) {
                continue;
            }
            let kind = match answers {
                Some(_) => TriggerKind::Answer,
                None => TriggerKind::Human,
            };
            receipts.push(admit_ended_from(
                &tx,
                network,
                conversation,
                &message_trigger(&message_id),
                kind,
                &message_id,
                declined,
            )?);
        }
        tx.commit()?;
        Ok(receipts)
    }
}

/// `(message_id, answers)` of each unanswered user message; see `Store::unanswered_messages`. 忽略 on an ordinary
/// question asks for nothing, so it is not a message left without a reply.
fn unanswered_from(
    connection: &Connection,
    network: &str,
    local: &str,
    conversation: &str,
) -> Result<Vec<(String, Option<String>)>> {
    let owner = conversation_from(connection, network, conversation)?.and_then(|c| c.owner);
    if owner.as_deref() != Some(local)
        || super::bots::bot_deleted_from(connection, network, conversation)?
    {
        return Ok(vec![]);
    }
    let mut statement = connection.prepare(
        "SELECT m.message_id,m.answers FROM messages m
        WHERE m.network_id=?1 AND m.conversation_id=?2 AND m.role='user' AND m.steered_into IS NULL
        AND (m.target IS NULL OR json_extract(m.target,'$.kind')='bot_main')
        AND NOT (m.answers IS NOT NULL AND trim(m.text)='忽略' AND EXISTS(SELECT 1 FROM questions q
            WHERE q.network_id=?1 AND q.question_id=m.answers AND q.request_id IS NULL))
        AND NOT EXISTS(SELECT 1 FROM messages r WHERE r.network_id=?1 AND r.conversation_id=?2
            AND r.in_reply_to=m.message_id AND r.status='completed')
        AND NOT EXISTS(SELECT 1 FROM scheduler_jobs j WHERE j.conversation_id=?2
            AND j.trigger='message:'||m.message_id)
        AND NOT EXISTS(SELECT 1 FROM scheduler_outbox o WHERE o.conversation_id=?2
            AND o.trigger='message:'||m.message_id)
        ORDER BY m.rank",
    )?;
    Ok(statement
        .query_map(params![network, conversation], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Whether a completed reply to `reply_to` is in the shared record, written by any device.
fn replied_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    reply_to: &str,
) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE network_id=? AND conversation_id=?
            AND in_reply_to=? AND status='completed')",
        params![network, conversation, reply_to],
        |r| r.get(0),
    )?)
}

/// The enabled schedule a schedule job runs, if it still belongs to the job's conversation.
pub(crate) fn live_schedule(
    connection: &Connection,
    network: &str,
    job: &SchedulerJob,
) -> Result<Option<Schedule>> {
    let Some((schedule_id, _)) = parse_schedule_trigger(&job.trigger) else {
        return Ok(None);
    };
    Ok(
        super::bot_settings::schedule_from(connection, network, schedule_id)?
            .filter(|entry| entry.conversation_id == job.conversation_id && entry.schedule.enabled)
            .map(|entry| entry.schedule),
    )
}

/// How many automatic wakes led to the turn of `trigger`: none for the user's own message, an
/// answer or a routing turn; a schedule's own depth; a bot message's hops; and for a work, the
/// depth of the turn that dispatched it, one more when a work woke that turn (its result or its
/// question). So a dispatch in a turn the user started begins a new chain, and each follow-up a
/// result or question turn dispatches on its own counts.
pub(crate) fn chain_depth(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
) -> Result<u8> {
    let (mut conversation, mut trigger) = (conversation.to_owned(), trigger.to_owned());
    let mut dispatched = 0_u8;
    for _ in 0..64 {
        let started = match Trigger::decode(&trigger) {
            Ok(Trigger::Message(_)) => 0,
            Ok(Trigger::Schedule {
                id: schedule_id, ..
            }) => super::bot_settings::schedule_from(connection, network, schedule_id)?
                .map_or(MAX_CHAIN_DEPTH, |entry| entry.schedule.depth),
            Ok(Trigger::BotMessage(message_id)) => {
                let message = message_from(connection, network, &conversation, message_id)?
                    .context("the bot message is not stored here")?;
                let event = log::event_from(connection, network, &message.event_hash)?
                    .context("the bot message's event is not stored here")?;
                let EventBody::BotMessaged { hops, .. } = event.body else {
                    bail!("{message_id} is not a message from another bot");
                };
                hops
            }
            Ok(Trigger::Work(work_id) | Trigger::Task(work_id)) => {
                (conversation, trigger) = cause_from(connection, network, work_id)?
                    .context("the work is not stored here")?;
                if automatic_wake(&trigger) {
                    dispatched = dispatched.saturating_add(1);
                }
                continue;
            }
            // A question's turn is as deep as a result turn of the work that asked.
            Ok(Trigger::WorkQuestion(question_id)) => {
                let (_, work_id) = super::work_question::asked_work_from(
                    connection,
                    network,
                    &conversation,
                    question_id,
                )?
                .context("the work question is not stored here")?;
                (conversation, trigger) = cause_from(connection, network, &work_id)?
                    .context("the work is not stored here")?;
                if automatic_wake(&trigger) {
                    dispatched = dispatched.saturating_add(1);
                }
                continue;
            }
            _ => bail!("unknown trigger {trigger}"),
        };
        return Ok(started.saturating_add(dispatched));
    }
    Ok(MAX_CHAIN_DEPTH)
}

/// A turn a work woke without the user: its result, or a question it asked.
fn automatic_wake(trigger: &str) -> bool {
    matches!(
        Trigger::decode(trigger),
        Ok(Trigger::Work(_) | Trigger::WorkQuestion(_))
    )
}

/// Refuses a dispatch from a turn a work woke (its result or its question) once
/// `MAX_CHAIN_DEPTH` automatic wakes led to it: the work would wake the bot once more. Any other
/// turn's work stays at that turn's depth.
pub(crate) fn ensure_dispatch_depth(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
) -> Result<()> {
    if !automatic_wake(trigger) {
        return Ok(());
    }
    ensure!(
        chain_depth(connection, network, conversation, trigger)? < MAX_CHAIN_DEPTH,
        "{MAX_CHAIN_DEPTH} automatic follow-ups already ran since the user's last message, so dispatch_work is refused here; report to the user what is done and what remains, and continue when they answer"
    );
    Ok(())
}

/// A time this long before a schedule's first local observation still runs, so "starting now" runs;
/// anything older waits for the next time, so resuming never runs a missed one.
const LATE_START_MS: i64 = 5 * 60_000;

/// A due time found later than this (the device was off or asleep) is skipped, not run late.
pub(crate) const MAX_LATE_MS: i64 = 10 * 60_000;

/// How long a new owner leaves due times alone after the handover, so a former owner that has
/// not seen it yet can still deliver the claim of a time it ran. Stays below `MAX_LATE_MS`, so
/// a time due in this window still runs, only late.
pub(crate) const TAKEOVER_GRACE_MS: i64 = 5 * 60_000;

/// Which Node took a schedule's due time: of all claims the network holds, the one of the
/// highest owner epoch, ties going to the smaller author.
fn schedule_claim(
    connection: &Connection,
    network: &str,
    conversation: &str,
    schedule_id: &str,
    slot: i64,
) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT author FROM schedule_claims WHERE network_id=? AND conversation_id=? AND schedule_id=? AND slot_ms=?",
            params![network, conversation, schedule_id, slot],
            |r| r.get(0),
        )
        .optional()?)
}

/// When the user handed this Node the conversation at `epoch`: the earliest record naming it.
/// None for the conversation's first owner, which took nothing over.
fn taken_over_at(
    connection: &Connection,
    network: &str,
    conversation: &str,
    local: &str,
    epoch: u64,
) -> Result<Option<i64>> {
    if epoch <= 1 {
        return Ok(None);
    }
    let mut statement = connection.prepare(
        "SELECT seen_at_ms,envelope FROM events WHERE network_id=? AND scope_id=? AND kind='conversation_owner' AND effective=1",
    )?;
    let mut rows = statement.query(params![network, conversation])?;
    let mut since: Option<i64> = None;
    while let Some(row) = rows.next()? {
        let envelope: SignedEvent = serde_json::from_str(&row.get::<_, String>(1)?)?;
        if let EventBody::ConversationOwner {
            scheduler_node,
            epoch: named,
            ..
        } = serde_json::from_str::<Event>(&envelope.canonical_body)?.body
            && named == epoch
            && scheduler_node == local
        {
            let at: i64 = row.get(0)?;
            since = Some(since.map_or(at, |since| since.min(at)));
        }
    }
    Ok(since)
}

/// Queues the latest due time of each schedule in conversations this Node schedules. Earlier
/// missed times are never run, and a time any Node already claimed is left to it. This Node
/// claims a time in the network's log before it runs or, found more than `MAX_LATE_MS` late,
/// skips it, so no other owner takes it again. A time due before the user handed this Node the
/// conversation is the former owner's: its claim may still be on the way, so it is left alone.
/// For `TAKEOVER_GRACE_MS` after the handover nothing is claimed yet, so a former owner that ran
/// a later time before it saw the handover can still deliver its claim.
/// A schedule waits while its previous run is still queued. Returns `(conversation, trigger)`
/// per job.
/// A claimed schedule slot awaiting a local zero-token precheck before LLM admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSchedulePrecheck {
    pub conversation_id: String,
    pub schedule_id: String,
    pub slot_ms: i64,
    pub trigger: String,
}

/// Result of claiming due schedules on the owning Node.
#[derive(Debug, Default)]
pub struct DueSchedules {
    pub admitted: Vec<(String, String)>,
    pub pending_precheck: Vec<PendingSchedulePrecheck>,
}

fn admit_due_schedules_from(
    connection: &Connection,
    blob_dir: &Path,
    identity: &LocalIdentity,
    network: &str,
    now: i64,
    precheck_ids: &std::collections::BTreeSet<String>,
) -> Result<DueSchedules> {
    let local = identity.device_id()?;
    let mut due = DueSchedules::default();
    for entry in super::bot_settings::schedules_from(connection, network, None)? {
        let conversation = entry.conversation_id.as_str();
        let Some(slot) = latest_slot(&entry.schedule, now)
            .filter(|slot| entry.schedule.enabled && *slot >= entry.changed_at_ms - LATE_START_MS)
        else {
            continue;
        };
        let Some(current) = conversation_from(connection, network, conversation)?
            .filter(|c| c.owner.as_deref() == Some(local.as_str()))
        else {
            continue;
        };
        if schedule_claim(connection, network, conversation, &entry.schedule_id, slot)?.is_some()
            || taken_over_at(
                connection,
                network,
                conversation,
                &local,
                current.owner_epoch,
            )?
            .is_some_and(|since| slot <= since || now < since + TAKEOVER_GRACE_MS)
        {
            continue;
        }
        let late = now - slot > MAX_LATE_MS;
        if !late {
            let queued = queued_jobs(connection, conversation)?;
            if queued.len() >= MAX_PENDING_JOBS
                || queued.iter().any(|job| {
                    parse_schedule_trigger(&job.trigger)
                        .is_some_and(|(id, _)| id == entry.schedule_id)
                })
            {
                continue;
            }
        }
        log::append_from(
            connection,
            blob_dir,
            identity,
            network,
            conversation,
            EventBody::ScheduleRunClaimed {
                schedule_id: entry.schedule_id.clone(),
                slot_ms: slot,
                owner_epoch: current.owner_epoch,
            },
            vec![],
            now,
        )?;
        if late {
            tracing::info!(
                event = "schedule.skipped_late",
                conversation_id = conversation,
                schedule_id = entry.schedule_id,
                slot_ms = slot,
                late_ms = now - slot,
                "a schedule time was missed and is skipped"
            );
            continue;
        }
        let trigger = schedule_trigger(&entry.schedule_id, slot);
        if precheck_ids.contains(&entry.schedule_id) {
            due.pending_precheck.push(PendingSchedulePrecheck {
                conversation_id: conversation.to_owned(),
                schedule_id: entry.schedule_id.clone(),
                slot_ms: slot,
                trigger,
            });
            continue;
        }
        admit_from(
            connection,
            network,
            conversation,
            &trigger,
            TriggerKind::Schedule,
            &trigger,
        )?;
        due.admitted.push((conversation.to_owned(), trigger));
    }
    Ok(due)
}

/// Whether this Node holds the claim of the schedule time a queued job runs.
fn holds_schedule_claim(
    connection: &Connection,
    network: &str,
    local: &str,
    job: &SchedulerJob,
) -> Result<bool> {
    let Some((schedule_id, slot)) = parse_schedule_trigger(&job.trigger) else {
        return Ok(false);
    };
    Ok(
        schedule_claim(connection, network, &job.conversation_id, schedule_id, slot)?.as_deref()
            == Some(local),
    )
}

/// Keeps a trigger for the conversation's owner until it returns a receipt.
pub(crate) fn queue_delivery_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
) -> Result<AdmissionReceipt> {
    super::mailbox::queue(
        connection,
        network,
        conversation,
        trigger,
        crate::clock::now_ms(),
    )?;
    Ok(OutboxEntry {
        conversation_id: conversation.into(),
        trigger: trigger.into(),
    }
    .receipt(network))
}

/// The conversation and trigger of the turn that dispatched a work: from the DAG, else from this
/// Node's own dispatch the target never took, which only this Node can follow.
fn cause_from(
    connection: &Connection,
    network: &str,
    work_id: &str,
) -> Result<Option<(String, String)>> {
    if let Some(work) = super::reduce::work_from(connection, network, work_id)? {
        return Ok(Some((work.conversation_id, work.trigger)));
    }
    Ok(super::work::dispatch_from(connection, work_id)?
        .map(|dispatch| (dispatch.spec.conversation, dispatch.spec.trigger)))
}

struct ReportOrigin {
    reply_to: String,
    report_results: bool,
}

fn report_origin_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    trigger: &str,
) -> Result<Option<ReportOrigin>> {
    let mut trigger = trigger.to_owned();
    for _ in 0..64 {
        match Trigger::decode(&trigger) {
            Ok(Trigger::Message(message) | Trigger::BotMessage(message)) => {
                return Ok(Some(ReportOrigin {
                    reply_to: message.into(),
                    report_results: message_from(connection, network, conversation, message)?
                        .and_then(|message| message.report_results)
                        .unwrap_or(true),
                }));
            }
            Ok(Trigger::Work(work_id) | Trigger::Task(work_id)) => {
                match cause_from(connection, network, work_id)? {
                    Some((_, cause)) => trigger = cause,
                    None => return Ok(None),
                }
            }
            Ok(Trigger::WorkQuestion(question_id)) => {
                match super::work_question::asked_work_from(
                    connection,
                    network,
                    conversation,
                    question_id,
                )? {
                    Some((_, work_id)) => trigger = work_trigger(&work_id),
                    None => return Ok(None),
                }
            }
            Ok(Trigger::Assignment(id)) => {
                let Some(assignment) =
                    super::workspace::workspace_assignment_from(connection, network, id)?
                else {
                    return Ok(None);
                };
                let bot_scope: Option<String> = connection
                    .query_row(
                        "SELECT conversation_id FROM bots WHERE network_id=? AND bot_id=?",
                        params![network, assignment.bot_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if bot_scope.as_deref() != Some(conversation) {
                    return Ok(None);
                }
                let Some(source) = assignment.source_event.as_deref() else {
                    return Ok(None);
                };
                let effective:bool=connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM events WHERE network_id=? AND hash=? AND effective=1)",
                    params![network,source], |row|row.get(0),
                )?;
                if !effective {
                    return Ok(None);
                }
                let Some(source) = super::log::event_from(connection, network, source)? else {
                    return Ok(None);
                };
                return Ok(
                    match (assignment.trigger_message_id.as_deref(), source.body) {
                        (
                            Some(input),
                            EventBody::InputPosted {
                                message_id,
                                target,
                                expected_revision,
                                report_results,
                                attestation: Some(_),
                                ..
                            },
                        ) if input == message_id => {
                            let same_task = matches!(target,crate::workspace::InputTarget::Task {ref task_id}|crate::workspace::InputTarget::ChannelTask {ref task_id,..} if *task_id==assignment.task_id);
                            Some(ReportOrigin {
                                reply_to: if same_task
                                    && expected_revision == Some(assignment.started_revision)
                                    && source.scope_id == conversation
                                {
                                    message_id
                                } else {
                                    assignment.assignment_id
                                },
                                report_results: report_results.unwrap_or(true),
                            })
                        }
                        (
                            None,
                            EventBody::WorkspaceCommanded {
                                command:
                                    crate::workspace::WorkspaceCommand::CreateTask { task_id, .. },
                                ..
                            },
                        ) if task_id == assignment.task_id => Some(ReportOrigin {
                            reply_to: assignment.assignment_id,
                            report_results: true,
                        }),
                        _ => None,
                    },
                );
            }
            Ok(Trigger::Schedule { .. }) => {
                return Ok(Some(ReportOrigin {
                    reply_to: trigger,
                    report_results: true,
                }));
            }
            _ => return Ok(None),
        }
    }
    Ok(None)
}

pub(crate) fn workspace_assignment_followups_pending_from(
    connection: &Connection,
    network: &str,
    local: &str,
    assignment: &crate::workspace::Assignment,
    job: &SchedulerJob,
) -> Result<bool> {
    let mut jobs = Vec::new();
    for other in query_jobs(
        connection,
        "conversation_id=? AND scope=?",
        params![job.conversation_id, job.scope.storage_key()],
    )? {
        if !super::workspace::workspace_assignment_for_job_from(connection, network, local, &other)?
            .is_some_and(|source| source.assignment_id == assignment.assignment_id)
        {
            continue;
        }
        if let JobState::Steered { outcome, .. } = &other.state {
            if *outcome == SteerOutcome::Unknown {
                return Ok(true);
            }
            continue;
        }
        if !other.state.terminal() || other.pending_check {
            return Ok(true);
        }
        let Some(reply) = message_from(
            connection,
            network,
            &other.conversation_id,
            &other.message_id,
        )?
        .filter(|reply| {
            reply.role == Role::Assistant
                && reply.author == local
                && reply.in_reply_to.as_deref() == Some(other.reply_to.as_str())
                && (matches!(
                    reply.status,
                    Some(ReplyStatus::Completed | ReplyStatus::Stopped)
                ) || (reply.status == Some(ReplyStatus::Failed)
                    && other
                        .runtime
                        .as_ref()
                        .is_some_and(|runtime| runtime.execution != TurnExecution::Unknown)
                    && !matches!(
                        reply.failure,
                        Some(FailureKind::Unknown | FailureKind::Lost | FailureKind::Restarted)
                    )))
        }) else {
            return Ok(true);
        };
        let Some(event) = log::event_from(connection, network, &reply.event_hash)?
            .filter(|event| event.author == local && event.scope_id == other.conversation_id)
        else {
            return Ok(true);
        };
        jobs.push((other, event.seq));
    }
    let initial = job.trigger == assignment_trigger(&assignment.assignment_id)
        || assignment
            .trigger_message_id
            .as_deref()
            .is_some_and(|message| job.trigger == message_trigger(message));
    let Some((_, reply_seq)) = jobs.iter().find(|(other, _)| other.trigger == job.trigger) else {
        return Ok(true);
    };
    // An input and its reports may share a queue position; the local reply sequence is strict.
    if jobs.iter().any(|(other, seq)| {
        other.trigger != job.trigger
            && (seq > reply_seq || (initial && other.kind == TriggerKind::WorkResult))
    }) {
        return Ok(true);
    }
    let source_matches = |conversation: &str, dispatcher: &str, trigger: &str| -> Result<bool> {
        if conversation != job.conversation_id || dispatcher != local {
            return Ok(false);
        }
        let (reply_to, kind) = match Trigger::decode(trigger) {
            Ok(Trigger::Assignment(id)) => (id.to_owned(), TriggerKind::WorkspaceTask),
            Ok(Trigger::Message(id)) => {
                let Some(message) = message_from(connection, network, conversation, id)?
                    .filter(|message| message.role == Role::User)
                else {
                    return Ok(false);
                };
                (
                    id.to_owned(),
                    if message.answers.is_some() {
                        TriggerKind::Answer
                    } else {
                        TriggerKind::Human
                    },
                )
            }
            _ => return Ok(false),
        };
        let mut source =
            load_job(connection, conversation, trigger)?.unwrap_or_else(|| job.clone());
        source.trigger = trigger.to_owned();
        source.reply_to = reply_to;
        source.kind = kind;
        Ok(super::workspace::workspace_assignment_for_job_from(
            connection, network, local, &source,
        )?
        .is_some_and(|source| source.assignment_id == assignment.assignment_id))
    };
    let report_pending = |work_id: &str| -> Result<bool> {
        let trigger = work_trigger(work_id);
        let Some(origin) = report_origin_from(connection, network, &job.conversation_id, &trigger)?
        else {
            return Ok(true);
        };
        Ok(origin.report_results
            && !jobs.iter().any(|(other, _)| {
                other.kind == TriggerKind::WorkResult && other.trigger == trigger
            }))
    };
    let mut finished = Vec::new();
    for work in super::reduce::works_from(connection, network, &job.conversation_id)? {
        if !source_matches(&work.conversation_id, &work.dispatcher, &work.trigger)? {
            continue;
        }
        if matches!(work.outcome, None | Some(WorkOutcome::Unverified))
            || report_pending(&work.work_id)?
        {
            return Ok(true);
        }
        finished.push(work.work_id);
    }
    let mut statement = connection.prepare(
        "SELECT work_id FROM work_dispatches WHERE json_extract(spec,'$.conversation')=? AND json_extract(spec,'$.dispatcher')=?",
    )?;
    let dispatches = statement
        .query_map(params![job.conversation_id, local], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in dispatches {
        if finished.contains(&id) {
            continue;
        }
        let dispatch = super::work::dispatch_from(connection, &id)?.context("dispatch missing")?;
        if !source_matches(
            &dispatch.spec.conversation,
            &dispatch.spec.dispatcher,
            &dispatch.spec.trigger,
        )? {
            continue;
        }
        if !matches!(dispatch.state, crate::work::DispatchState::Rejected { .. })
            || report_pending(&id)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Admits the work's report turn for the message the chain started from, unless the user
/// opted out there.
fn admit_report_from(
    connection: &Connection,
    network: &str,
    conversation: &str,
    work_id: &str,
) -> Result<Option<AdmissionReceipt>> {
    let trigger = work_trigger(work_id);
    let Some(origin) = report_origin_from(connection, network, conversation, &trigger)? else {
        return Ok(None);
    };
    if !origin.report_results {
        return Ok(None);
    }
    admit_from(
        connection,
        network,
        conversation,
        &trigger,
        TriggerKind::WorkResult,
        &origin.reply_to,
    )
    .map(Some)
}

/// A dispatch refused, or left unknown by a removed device, has no result in the DAG; the
/// dispatching owner wakes its bot through the work's trigger instead, once per work.
pub(crate) fn admit_dispatch_result_from(
    connection: &Connection,
    network: &str,
    local: &str,
    dispatch: &crate::work::Dispatch,
) -> Result<Option<AdmissionReceipt>> {
    let spec = &dispatch.spec;
    let owner = conversation_from(connection, network, &spec.conversation)?.and_then(|c| c.owner);
    if !dispatch.state.ended()
        || owner.as_deref() != Some(local)
        || super::reduce::work_from(connection, network, &spec.work_id)?.is_some()
    {
        return Ok(None);
    }
    admit_report_from(connection, network, &spec.conversation, &spec.work_id)
}

/// A finished work reports back to the owner through its own trigger, unless the user opted out
/// on the message that started the chain. Unverified results wait for the user or a probe.
/// Another Node's result waits in the outbox for the owner.
pub(crate) fn admit_work_result_from(
    connection: &Connection,
    network: &str,
    local: &str,
    conversation: &str,
    work_id: &str,
    outcome: WorkOutcome,
) -> Result<Option<AdmissionReceipt>> {
    if outcome == WorkOutcome::Unverified {
        return Ok(None);
    }
    let owner = conversation_from(connection, network, conversation)?.and_then(|c| c.owner);
    if owner.as_deref() != Some(local) {
        let trigger = work_trigger(work_id);
        return queue_delivery_from(connection, network, conversation, &trigger).map(Some);
    }
    admit_report_from(connection, network, conversation, work_id)
}

/// A question a running work asked wakes the bot that dispatched it, in the session the work's
/// result reports to and whatever the user chose about reports. Another Node's question waits in
/// the outbox for the owner. Idempotent by the question's trigger.
pub(crate) fn admit_work_question_from(
    connection: &Connection,
    network: &str,
    local: &str,
    conversation: &str,
    question_id: &str,
) -> Result<AdmissionReceipt> {
    let trigger = work_question_trigger(question_id);
    let owner = conversation_from(connection, network, conversation)?.and_then(|c| c.owner);
    if owner.as_deref() != Some(local) {
        return queue_delivery_from(connection, network, conversation, &trigger);
    }
    let (_, work_id) =
        super::work_question::asked_work_from(connection, network, conversation, question_id)?
            .context("the work question has not reached this device")?;
    let reply_to = report_origin_from(connection, network, conversation, &work_trigger(&work_id))?
        .map_or_else(|| question_id.to_owned(), |origin| origin.reply_to);
    admit_from(
        connection,
        network,
        conversation,
        &trigger,
        TriggerKind::WorkQuestion,
        &reply_to,
    )
}

/// The reply's status, the failure it shows, and its text when the turn said nothing. The
/// failure's detail stays on the local job and in node.log; clients word its kind.
fn reply_status(outcome: &JobOutcome) -> (ReplyStatus, Option<FailureKind>, &'static str) {
    match outcome {
        JobOutcome::Completed => (ReplyStatus::Completed, None, "（没有回复内容）"),
        JobOutcome::NoChange => (ReplyStatus::Completed, None, ""),
        JobOutcome::Failed(failure) => (ReplyStatus::Failed, Some(failure.kind), ""),
        JobOutcome::Cancelled(_) => (ReplyStatus::Stopped, None, "已停止回复。"),
        JobOutcome::Interrupted { failure, .. } => {
            (ReplyStatus::Interrupted, Some(failure.kind), "")
        }
    }
}

/// The job's bot reply, unless one is already written; returns whether it wrote it.
#[expect(
    clippy::too_many_arguments,
    reason = "a reply is one signed event of the job"
)]
fn post_reply_from(
    connection: &Connection,
    blob_dir: &Path,
    identity: &LocalIdentity,
    network: &str,
    job: &SchedulerJob,
    (status, failure): (ReplyStatus, Option<FailureKind>),
    text: String,
    at: i64,
) -> Result<bool> {
    if message_from(connection, network, &job.conversation_id, &job.message_id)?.is_some() {
        return Ok(false);
    }
    log::append_from(
        connection,
        blob_dir,
        identity,
        network,
        &job.conversation_id,
        EventBody::MessagePosted {
            message_id: job.message_id.clone(),
            role: Role::Assistant,
            text: text.clone(),
            attachments: vec![],
            report_results: None,
            in_reply_to: Some(job.reply_to.clone()),
            status: Some(status),
            failure,
            answers: None,
            attestation: None,
        },
        vec![],
        at,
    )?;
    Ok(true)
}

/// The schedule definition this attempt actually admitted, independent of later edits.
fn recurring_at_basis(connection: &Connection, network: &str, job: &SchedulerJob) -> Result<bool> {
    let Some((schedule_id, _)) = parse_schedule_trigger(&job.trigger) else {
        return Ok(false);
    };
    let mut query = connection.prepare("SELECT envelope FROM events WHERE network_id=? AND scope_id=? AND kind='bot_changed' AND effective=1 ORDER BY lamport DESC,author DESC,seq DESC")?;
    let mut rows = query.query(params![network, job.conversation_id])?;
    while let Some(row) = rows.next()? {
        let signed: SignedEvent = serde_json::from_str(&row.get::<_, String>(0)?)?;
        let event: Event = serde_json::from_str(&signed.canonical_body)?;
        if event.seq > job.basis.get(&event.author).copied().unwrap_or(0) {
            continue;
        }
        if let EventBody::BotChanged {
            change:
                BotChange::Schedule {
                    schedule_id: id,
                    after,
                    ..
                },
            ..
        } = event.body
            && id == schedule_id
        {
            return Ok(after
                .is_some_and(|schedule| schedule.depth == 0 && schedule.every_minutes.is_some()));
        }
    }
    Ok(false)
}

/// Ends the job and writes its bot reply in one transaction. Partial text of a stopped or
/// interrupted turn is kept with its status.
#[expect(
    clippy::too_many_arguments,
    reason = "the reply and the job end together"
)]
fn end_job_from(
    connection: &Connection,
    blob_dir: &Path,
    identity: &LocalIdentity,
    network: &str,
    session: &mut SchedulerSession,
    mut job: SchedulerJob,
    outcome: JobOutcome,
    text: &str,
    at: i64,
) -> Result<SchedulerJob> {
    let attempt = job
        .state
        .attempt()
        .context("scheduler attempt missing")?
        .clone();
    let attempt_id = attempt.id.clone();
    let explicit_no_change = crate::scheduling::routine_no_change(text);
    let mut outcome = outcome;
    let mut quiet_failure = None;
    if matches!(outcome, JobOutcome::NoChange)
        || matches!(outcome, JobOutcome::Completed) && explicit_no_change
    {
        let routine = job.kind == TriggerKind::Schedule
            && matches!(job.scope, SessionScope::Routine { .. })
            && recurring_at_basis(connection, network, &job)?;
        let mut blocked = !session.shown.staged_memories.is_empty()
            || super::reduce::works_from(connection, network, &job.conversation_id)?
                .iter()
                .any(|work| work.trigger == job.trigger);
        let mut questions = connection.prepare(
            "SELECT q.question_id FROM questions q WHERE q.network_id=?1 AND q.conversation_id=?2 AND q.closed IS NULL AND NOT EXISTS(SELECT 1 FROM messages m WHERE m.network_id=q.network_id AND m.conversation_id=q.conversation_id AND m.answers=q.question_id)",
        )?;
        let unanswered = questions.query_map(params![network, job.conversation_id], |row| {
            row.get::<_, String>(0)
        })?;
        for question in unanswered {
            blocked |= matches!(super::scope_projection::question_input_target_from(
                connection, network, &job.conversation_id, &question?,
            )?, Some(crate::workspace::InputTarget::Routine { trigger, .. }) if trigger == job.trigger);
        }
        if matches!(outcome, JobOutcome::NoChange) && routine && explicit_no_change && !blocked {
            outcome = JobOutcome::NoChange;
        } else {
            outcome = JobOutcome::Failed(ExecFailure::new(
                FailureKind::Rejected,
                "invalid no-change result: requires a recurring routine with no work, saved changes or pending decisions",
            ));
            if explicit_no_change || text.trim().is_empty() {
                quiet_failure =
                    Some("本次检查未提供有效结果。已有工作和待决定事项仍保留在动态中。");
            }
        }
    }
    let text = quiet_failure.unwrap_or(text);
    if let Some(context) = session
        .shown
        .context
        .as_mut()
        .filter(|context| context.attempt_id == attempt_id)
    {
        context.stage = match &outcome {
            JobOutcome::Completed | JobOutcome::NoChange => ContextStage::Completed,
            JobOutcome::Failed(_) => ContextStage::Failed,
            JobOutcome::Cancelled(_) => ContextStage::Cancelled,
            JobOutcome::Interrupted {
                process_unconfirmed: true,
                ..
            } => ContextStage::Unknown,
            JobOutcome::Interrupted { .. } => ContextStage::Interrupted,
        };
    }
    let (status, failure, fallback) = reply_status(&outcome);
    let text = if text.trim().is_empty() {
        fallback.to_owned()
    } else {
        text.to_owned()
    };
    let staged_memories = std::mem::take(&mut session.shown.staged_memories);
    let pending_reconciliation = matches!(
        &outcome,
        JobOutcome::Interrupted {
            process_unconfirmed: true,
            ..
        }
    );
    let change = TaskJobChange::Ended {
        outcome: &outcome,
        text: &text,
    };
    let publish_reply = !matches!(outcome, JobOutcome::NoChange);
    if !pending_reconciliation
        && publish_reply
        && let Some((work_id, signal)) = task_work_signal(&job.trigger, change)
    {
        super::work::apply_signal_from(
            connection, blob_dir, identity, network, work_id, signal, at,
        )?;
    } else if !pending_reconciliation
        && publish_reply
        && post_reply_from(
            connection,
            blob_dir,
            identity,
            network,
            &job,
            (status, failure),
            text.clone(),
            at,
        )?
    {
        let mut context = super::since_checkpoint_from(connection, network, &job.conversation_id)?;
        context.events = context
            .events
            .into_iter()
            .filter_map(|event| {
                match event_in_session_scope_from(
                    connection,
                    network,
                    &job.conversation_id,
                    &SessionScope::Main,
                    &event.event,
                ) {
                    Ok(true) => Some(Ok(event)),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                }
            })
            .collect::<Result<_>>()?;
        let works = super::reduce::works_from(connection, network, &job.conversation_id)?
            .into_iter()
            .filter_map(|work| {
                match known_trigger_scope_from(
                    connection,
                    network,
                    &job.conversation_id,
                    &work.trigger,
                ) {
                    Ok(Some(SessionScope::Main)) => Some(Ok(work)),
                    Ok(_) => None,
                    Err(error) => Some(Err(error)),
                }
            })
            .collect::<Result<Vec<_>>>()?;
        // A Node the conversation moved away from mid-turn leaves condensing to the new owner.
        let owned = conversation_from(connection, network, &job.conversation_id)?
            .and_then(|c| c.owner)
            == Some(identity.device_id()?);
        if owned
            && job.scope == SessionScope::Main
            && let Some(checkpoint) = crate::scheduler::checkpoint(&context, &works)
        {
            log::append_from(
                connection,
                blob_dir,
                identity,
                network,
                &job.conversation_id,
                checkpoint,
                vec![],
                at,
            )?;
        }
    }
    if matches!(outcome, JobOutcome::Completed | JobOutcome::NoChange) {
        session.shown.memory_conflicts = super::Store::commit_staged_memory_from(
            connection,
            blob_dir,
            identity,
            network,
            &job.conversation_id,
            &job.trigger,
            staged_memories.into_values(),
            at,
        )?;
    }
    job.state = match outcome {
        JobOutcome::Completed | JobOutcome::NoChange => JobState::Completed { attempt },
        JobOutcome::Failed(failure) => JobState::Failed { attempt, failure },
        JobOutcome::Cancelled(evidence) => JobState::Cancelled {
            attempt: Some(attempt),
            evidence,
        },
        JobOutcome::Interrupted {
            failure,
            process_unconfirmed,
        } => {
            fence(session)?;
            if process_unconfirmed {
                save_pending_check(connection, &job, &attempt, &failure.detail, at)?;
            }
            if process_unconfirmed {
                JobState::Reconciling { attempt, failure }
            } else {
                JobState::Interrupted { attempt, failure }
            }
        }
    };
    if !pending_reconciliation && session.active.as_deref() == Some(job.trigger.as_str()) {
        session.active = None;
    }
    if !pending_reconciliation && matches!(session.scope, SessionScope::Routine { .. }) {
        session.native_id = None;
        session.native_token = None;
        session.covers.clear();
        session.shown.bot = None;
        session.shown.works.clear();
        session.shown.memory = None;
        session.shown.dynamic = None;
    }
    if !matches!(
        &job.state,
        JobState::Reconciling { .. } | JobState::Interrupted { .. }
    ) || pending_checks_from(connection)?
        .iter()
        .all(|check| check.attempt_id != attempt_id)
    {
        forget_process(connection, &attempt_id)?;
    }
    if pending_reconciliation {
        connection.execute(
            "UPDATE scheduler_jobs SET partial_text=? WHERE conversation_id=? AND trigger=?",
            params![text, job.conversation_id, job.trigger],
        )?;
    }
    save_job(connection, &job)?;
    save_session(connection, session)?;
    Ok(job)
}

fn recover_session(
    connection: &Connection,
    blob_dir: &Path,
    identity: &LocalIdentity,
    network: &str,
    session: &mut SchedulerSession,
    boot: &str,
) -> Result<()> {
    let Some(trigger) = session.active.clone() else {
        return Ok(());
    };
    let mut job = load_job(connection, &session.conversation_id, &trigger)?
        .context("missing active scheduler job")?;
    let Some(attempt) = job.state.attempt().cloned() else {
        bail!("active scheduler job has no attempt");
    };
    if attempt.boot == boot {
        return Ok(());
    }
    if requeue_unstarted_claim_from(connection, session, &mut job)? {
        return Ok(());
    }
    match job.state {
        JobState::Claimed { .. } | JobState::Running { .. } | JobState::Cancelling { .. } => {
            end_job_from(
                connection,
                blob_dir,
                identity,
                network,
                session,
                job,
                JobOutcome::Interrupted {
                    failure: ExecFailure::new(
                        FailureKind::Restarted,
                        "the device restarted during this reply; it was not redone",
                    ),
                    process_unconfirmed: true,
                },
                "",
                crate::clock::now_ms(),
            )?;
        }
        JobState::Reconciling { .. } => {}
        _ => session.active = None,
    }
    Ok(())
}

impl Store {
    pub fn admit_due_schedules(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        now: i64,
    ) -> Result<Vec<(String, String)>> {
        Ok(self
            .claim_due_schedules(identity, network, now, &std::collections::BTreeSet::new())?
            .admitted)
    }

    pub fn claim_due_schedules(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        now: i64,
        precheck_ids: &std::collections::BTreeSet<String>,
    ) -> Result<DueSchedules> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let due =
            admit_due_schedules_from(&tx, &self.blob_dir, identity, network, now, precheck_ids)?;
        tx.commit()?;
        Ok(due)
    }

    /// Admits a previously claimed schedule slot after its local precheck passed, re-verifying
    /// that the schedule is still active, this Node still owns the conversation, and this Node
    /// holds the schedule claim for `(conversation, schedule_id, slot_ms)`.
    pub fn admit_prechecked_schedule(
        &mut self,
        network: &str,
        conversation: &str,
        schedule_id: &str,
        slot_ms: i64,
        trigger: &str,
        local_id: &str,
    ) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = super::bot_settings::schedules_from(&tx, network, Some(conversation))?
            .into_iter()
            .find(|entry| entry.schedule_id == schedule_id)
            .is_some_and(|entry| entry.schedule.enabled);
        let still_owner = conversation_from(&tx, network, conversation)?
            .is_some_and(|c| c.owner.as_deref() == Some(local_id));
        let claim_author: Option<String> = tx
            .query_row(
                "SELECT author FROM schedule_claims WHERE network_id=? AND conversation_id=? AND schedule_id=? AND slot_ms=?",
                params![network, conversation, schedule_id, slot_ms],
                |row| row.get(0),
            )
            .optional()?;
        if !active || !still_owner || claim_author.as_deref() != Some(local_id) {
            tx.commit()?;
            return Ok(false);
        }
        admit_from(
            &tx,
            network,
            conversation,
            trigger,
            TriggerKind::Schedule,
            trigger,
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn scheduler_job(&self, conversation: &str, trigger: &str) -> Result<Option<SchedulerJob>> {
        load_job(&self.connection, conversation, trigger)
    }

    pub(crate) fn scheduler_job_hold(
        &self,
        network: &str,
        local: &str,
        job: &SchedulerJob,
        provider: Provider,
        limits: &crate::config::SchedulingLimits,
    ) -> Result<Option<QueueHoldReason>> {
        job_hold_from(
            &self.connection,
            &self.blob_dir,
            network,
            local,
            job,
            provider,
            limits,
        )
    }

    pub(crate) fn scheduler_job_context_projection(
        &self,
        job: &SchedulerJob,
    ) -> Result<Option<ContextProjection>> {
        let session = load_job_session(&self.connection, job)?;
        Ok(
            context_projection_from(&self.connection, &session)?.filter(|context| {
                job.state
                    .attempt()
                    .is_some_and(|attempt| attempt.id == context.attempt_id)
            }),
        )
    }

    #[cfg(test)]
    pub(crate) fn scheduler_memory_staged_count(&self, conversation: &str) -> Result<usize> {
        Ok(query_sessions(
            &self.connection,
            "conversation_id=? AND active IS NOT NULL",
            [conversation],
        )?
        .iter()
        .map(|session| session.shown.staged_memories.len())
        .sum())
    }

    #[cfg(test)]
    pub(crate) fn scheduler_session_status(
        &self,
        key: &SessionKey,
        config: Option<&SessionConfig>,
    ) -> Result<SessionStatusProjection> {
        let session = load_scoped_session(&self.connection, key)?;
        let changed = config.is_some_and(|config| {
            session.stable_fingerprint.as_deref() != Some(config.stable_fingerprint.as_str())
                || session.runtime_fingerprint.as_deref()
                    != Some(config.runtime_fingerprint.as_str())
                || session.provider != Some(config.provider)
        });
        Ok(SessionStatusProjection {
            resumable: !matches!(key.scope, SessionScope::Routine { .. })
                && session.native_id.is_some(),
            pending_generation: changed,
        })
    }

    #[cfg(test)]
    pub(crate) fn scheduler_context_projection(
        &self,
        conversation: &str,
    ) -> Result<Option<ContextProjection>> {
        let session = load_session(&self.connection, conversation)?;
        context_projection_from(&self.connection, &session)
    }

    pub(crate) fn scheduler_scoped_context_projection(
        &self,
        key: &SessionKey,
    ) -> Result<Option<ContextProjection>> {
        context_projection_from(
            &self.connection,
            &load_scoped_session(&self.connection, key)?,
        )
    }

    #[cfg(test)]
    pub(crate) fn scheduler_memory_conflicts(
        &self,
        conversation: &str,
    ) -> Result<Vec<MemoryConflict>> {
        Ok(
            query_sessions(&self.connection, "conversation_id=?", [conversation])?
                .into_iter()
                .flat_map(|session| session.shown.memory_conflicts)
                .collect(),
        )
    }

    pub(crate) fn record_compiled_context(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        context: &ContextProjection,
    ) -> Result<()> {
        ensure!(
            context.attempt_id == attempt_id,
            "context attempt does not match"
        );
        ensure!(
            context.stage == ContextStage::Compiled,
            "context has not been submitted yet"
        );
        self.update_attempt(conversation, trigger, attempt_id, |job, session| {
            ensure!(
                session.active.as_deref() == Some(trigger) && !job.state.terminal(),
                "scheduler attempt is no longer active"
            );
            ensure!(
                session.provider == Some(context.provider)
                    && session.shown.session_generation == context.session_generation,
                "compiled context does not match the claimed session"
            );
            let mut context = context.clone();
            context.session_status = Some(SessionStatusProjection {
                resumable: !matches!(session.scope, SessionScope::Routine { .. })
                    && session.native_id.is_some(),
                pending_generation: false,
            });
            session.shown.context = Some(context);
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn record_context_started(&mut self, attempt_id: &str) -> Result<()> {
        let Some(job) = query_jobs(&self.connection, "attempt_id=?", [attempt_id])?.pop() else {
            return Ok(());
        };
        if job.state.terminal() {
            return Ok(());
        }
        self.update_attempt(
            &job.conversation_id,
            &job.trigger,
            attempt_id,
            |job, session| {
                if session.active.as_deref() == Some(job.trigger.as_str())
                    && let Some(context) = session.shown.context.as_mut()
                    && context.attempt_id == attempt_id
                    && context.stage == ContextStage::Compiled
                {
                    context.stage = ContextStage::Started;
                }
                if session.native_id.is_some()
                    && session.provider != Some(Provider::Cursor)
                    && context_history_complete(session.shown.context.as_ref())
                {
                    session.covers = job.basis.clone();
                }
                Ok(())
            },
        )?;
        Ok(())
    }

    pub fn scheduler_jobs(&self, conversation: &str) -> Result<Vec<SchedulerJob>> {
        query_jobs(&self.connection, "conversation_id=?", [conversation])
    }

    /// All local scheduler rows for bounded, read-only workspace projections.
    pub fn scheduler_jobs_all(&self) -> Result<Vec<SchedulerJob>> {
        query_jobs(&self.connection, "1", [])
    }

    /// Local scheduler rows that have not finished, for the health checks.
    pub(crate) fn open_scheduler_jobs(&self) -> Result<Vec<SchedulerJob>> {
        query_jobs(
            &self.connection,
            "state IN ('queued','steering','claimed','running','cancelling','reconciling')",
            [],
        )
    }

    /// Scoped rows in the same global sequence order as `scheduler_jobs_all`.
    pub fn scheduler_jobs_for_scopes(
        &self,
        scopes: &[String],
        include_finished: bool,
    ) -> Result<Vec<SchedulerJob>> {
        let filter = if include_finished {
            "conversation_id IN (SELECT value FROM json_each(?))"
        } else {
            "state IN ('queued','steering','claimed','running','cancelling','reconciling')
                AND conversation_id IN (SELECT value FROM json_each(?))"
        };
        // The previous all-row scan retained insertion order for equal sequences.
        query_jobs_ordered(
            &self.connection,
            filter,
            [serde_json::to_string(scopes)?],
            "sequence,rowid",
        )
    }

    pub fn workspace_scheduler_jobs(&self) -> Result<Vec<SchedulerJob>> {
        query_jobs(
            &self.connection,
            "scope>='workspace_task:' AND scope<'workspace_task;'",
            [],
        )
    }

    /// Each busy conversation on this device; a reply running outranks messages still waiting.
    /// An agent task runs in its bot's conversation but is that work, not a reply in the chat.
    pub fn busy_conversations(&self) -> Result<std::collections::BTreeMap<String, Busy>> {
        let mut statement = self.connection.prepare(
            "SELECT conversation_id,state FROM scheduler_jobs WHERE state IN ('queued','claimed','running','cancelling','steering') AND kind<>'agent_task'
             UNION ALL SELECT conversation_id,'queued' FROM scheduler_outbox",
        )?;
        let rows =
            statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut busy = std::collections::BTreeMap::new();
        for row in rows {
            let (conversation, state) = row?;
            let now = match state.as_str() {
                "running" | "cancelling" => Busy::Replying,
                _ => Busy::Thinking,
            };
            let entry = busy.entry(conversation).or_insert(now);
            *entry = (*entry).max(now);
        }
        Ok(busy)
    }

    pub fn scheduler_outbox(&self) -> Result<Vec<OutboxEntry>> {
        let mut statement = self.connection.prepare(
            "SELECT conversation_id,trigger FROM scheduler_outbox ORDER BY conversation_id,trigger",
        )?;
        Ok(statement
            .query_map([], |r| {
                Ok(OutboxEntry {
                    conversation_id: r.get(0)?,
                    trigger: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Sessions with a turn to start or to watch. One waiting out a start retry is left out, so
    /// its preparation is not repeated before then.
    pub fn pending_scheduler_sessions(&self) -> Result<Vec<SessionKey>> {
        let mut jobs = query_jobs(
            &self.connection,
            "state IN ('queued','claimed','running','cancelling')
             AND NOT EXISTS(SELECT 1 FROM scheduler_jobs r
                WHERE r.conversation_id=scheduler_jobs.conversation_id AND r.scope=scheduler_jobs.scope
                    AND r.state='queued' AND r.retry_at_ms>?1)",
            [crate::clock::now_ms()],
        )?;
        order_queue(&mut jobs);
        let mut seen = std::collections::BTreeSet::new();
        Ok(jobs
            .into_iter()
            .map(|job| job.session_key())
            .filter(|key| seen.insert(key.clone()))
            .collect())
    }

    pub fn recover_scheduler_jobs(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        boot: &str,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for mut session in query_sessions(&tx, "active IS NOT NULL", [])? {
            recover_session(&tx, &self.blob_dir, identity, network, &mut session, boot)?;
            save_session(&tx, &session)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Called only after the missing consumer's tool token was revoked and its tools drained.
    pub(crate) fn requeue_abandoned_scheduler_claim(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        boot: &str,
    ) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut job = load_job(&tx, conversation, trigger)?.context("scheduler job missing")?;
        let Some(attempt) = job.state.attempt() else {
            return Ok(false);
        };
        if attempt.id != attempt_id || attempt.boot != boot {
            return Ok(false);
        }
        let mut session = load_job_session(&tx, &job)?;
        let requeued = requeue_unstarted_claim_from(&tx, &mut session, &mut job)?;
        if requeued {
            save_session(&tx, &session)?;
        }
        tx.commit()?;
        Ok(requeued)
    }

    pub(crate) fn scheduler_attempt_not_started(&self, job: &SchedulerJob) -> Result<bool> {
        attempt_not_started_from(&self.connection, job)
    }

    pub(crate) fn reserve_scheduler_budget(
        &mut self,
        network: &str,
        job: &SchedulerJob,
        units: u64,
        limit: u64,
        at_ms: i64,
    ) -> Result<SchedulerBudgetReservation> {
        ensure!(
            units > 0 && limit <= i64::MAX as u64 && at_ms >= 0,
            "invalid budget units/limit/date"
        );
        let attempt = job.state.attempt().context("scheduler attempt missing")?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current =
            load_job(&tx, &job.conversation_id, &job.trigger)?.context("scheduler job missing")?;
        ensure!(
            current.state.attempt() == Some(attempt)
                && matches!(
                    current.state,
                    JobState::Claimed { .. } | JobState::Running { .. }
                )
                && current.runtime.is_some()
                && attempt_not_started_from(&tx, &current)?,
            "scheduler budget requires an unstarted live attempt"
        );
        let (day, used): (String, u64) = tx.query_row(
            "SELECT date(?2/1000,'unixepoch'), COALESCE((SELECT used FROM budget_days WHERE network_id=?1 AND day=date(?2/1000,'unixepoch')), 0)",
            params![network, at_ms],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let next = used.checked_add(units).context("budget overflow")?;
        if next > limit {
            return Err(BudgetExhausted.into());
        }
        tx.execute(
            "INSERT INTO budget_days(network_id,day,used) VALUES(?,?,?) ON CONFLICT(network_id,day) DO UPDATE SET used=excluded.used",
            params![network, day, next],
        )?;
        tx.commit()?;
        Ok(SchedulerBudgetReservation {
            network: network.into(),
            conversation: job.conversation_id.clone(),
            trigger: job.trigger.clone(),
            attempt: attempt.clone(),
            day,
            units,
        })
    }

    /// Puts a turn the day's budget turned away back in the queue, where it and every other
    /// turn that needs the budget wait until there is room again. Called only after the
    /// attempt's tool token was revoked; `false` when the attempt already left evidence.
    #[expect(clippy::too_many_arguments, reason = "the attempt and its budget day")]
    pub(crate) fn hold_for_scheduler_budget(
        &mut self,
        network: &str,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        boot: &str,
        limit: u64,
        at_ms: i64,
    ) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut job = load_job(&tx, conversation, trigger)?.context("scheduler job missing")?;
        if job
            .state
            .attempt()
            .is_none_or(|attempt| attempt.id != attempt_id || attempt.boot != boot)
        {
            return Ok(false);
        }
        // An agent task is marked running at registration, before it asks for the budget.
        if let JobState::Running { attempt } = &job.state {
            job.state = JobState::Claimed {
                attempt: attempt.clone(),
            };
        }
        let mut session = load_job_session(&tx, &job)?;
        if !requeue_unstarted_claim_from(&tx, &mut session, &mut job)? {
            return Ok(false);
        }
        save_session(&tx, &session)?;
        let day: String =
            tx.query_row("SELECT date(?/1000,'unixepoch')", [at_ms], |row| row.get(0))?;
        tx.execute(
            "INSERT INTO identity_meta(key,value) VALUES(?,?)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![
                budget_hold_key(network),
                serde_json::to_string(&BudgetHold {
                    day,
                    limit,
                    boot: boot.into(),
                })?
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn refund_scheduler_budget(
        &mut self,
        reservation: SchedulerBudgetReservation,
        boot: &str,
    ) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = load_job(&tx, &reservation.conversation, &reservation.trigger)?
            .context("scheduler job missing")?;
        if reservation.attempt.boot != boot
            || job.state.attempt().is_none_or(|attempt| {
                attempt.id != reservation.attempt.id || attempt.boot != reservation.attempt.boot
            })
            || !attempt_not_started_from(&tx, &job)?
        {
            return Ok(false);
        }
        ensure!(
            tx.execute(
                "UPDATE budget_days SET used=used-?1 WHERE network_id=?2 AND day=?3 AND used>=?1",
                params![reservation.units, reservation.network, reservation.day],
            )? == 1,
            "scheduler reservation charge is missing"
        );
        tx.commit()?;
        Ok(true)
    }

    /// Ends what waits in a task's session once the task's provider is no longer this device's
    /// Bot: nothing there can start, and an unheld queued job stops every other session's claim.
    pub fn refuse_queued_tasks(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        conversation: Option<&str>,
        boot: &str,
        at: i64,
        mut refusal: impl FnMut(&ResolvedModel) -> Result<Option<(String, ExecFailure)>>,
    ) -> Result<Vec<SchedulerJob>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let local = identity.device_id()?;
        authorize_node_from(&tx, network, &local)?;
        let queued = query_jobs(
            &tx,
            "state='queued' AND scope GLOB 'task:*' AND (?1 IS NULL OR conversation_id=?1)
             AND EXISTS(SELECT 1 FROM works w WHERE w.network_id=?2 AND w.target_node=?3
                AND w.work_id=substr(scheduler_jobs.scope,6) AND w.conversation_id=scheduler_jobs.conversation_id
                AND w.dispatch IS NOT NULL)",
            params![conversation, network, local],
        )?;
        let mut ended = Vec::new();
        for job in queued {
            let SessionScope::Task { work_id } = &job.scope else {
                continue;
            };
            if started_evidence(&job) {
                continue;
            }
            if job.kind == TriggerKind::AgentTask {
                // The claim cancels a task whose result is already settled; its work must not
                // get a second ending. A reply to that task still has nobody left to write it.
                if super::work::run_finished(&tx, work_id)? {
                    continue;
                }
            } else if load_job_session(&tx, &job)?.active.is_some() {
                // The task's running turn keeps its old provider and may still take the reply.
                continue;
            }
            let work = super::reduce::work_from(&tx, network, work_id)?
                .context("agent task work missing")?;
            let Some((generation, failure)) = refusal(&work.resolved)? else {
                continue;
            };
            // With the Bot turned off a reply waits for it, like any message; only the task ends.
            if job.kind != TriggerKind::AgentTask && failure.kind == FailureKind::NoBot {
                continue;
            }
            ended.push(fail_unstarted_from(
                &tx,
                &self.blob_dir,
                identity,
                network,
                job,
                boot,
                (work.resolved.provider, work.resolved.model, generation),
                failure,
                at,
            )?);
        }
        tx.commit()?;
        Ok(ended)
    }

    /// Settles a session whose preparation failed before any claim, for the job the claim would
    /// have taken: `refusal` ends it now, since waiting cannot help; otherwise it waits out a
    /// backoff and ends after `START_ATTEMPTS` failures in a row. While `waiting` on a provider
    /// launch change it retries at the first backoff without counting a failure, until
    /// `LAUNCH_WAIT_MS` after acceptance. A job that is not next in line stops nobody and is
    /// left alone.
    #[expect(
        clippy::too_many_arguments,
        reason = "the same gates as the claim, plus the failure to record"
    )]
    pub(crate) fn settle_failed_start(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        key: &SessionKey,
        boot: &str,
        (provider, generation): (Provider, String),
        limits: &crate::config::SchedulingLimits,
        refusal: Option<ExecFailure>,
        waiting: bool,
        cause: &str,
        at: i64,
    ) -> Result<Option<StartSettlement>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let local = identity.device_id()?;
        authorize_node_from(&tx, network, &local)?;
        let Some(job) = next_startable_from(
            &tx,
            &self.blob_dir,
            identity,
            network,
            boot,
            provider,
            limits,
        )?
        .filter(|job| job.session_key() == *key) else {
            tx.commit()?;
            return Ok(None);
        };
        // A row from an older build has no acceptance time (0). Date it now, behind the jobs
        // already waiting, so it gets the same launch grace as a new one instead of failing as
        // soon as the first launch is slow.
        let mut job = job;
        if job.accepted_at_ms == 0 {
            job.accepted_at_ms = accept_time_from(&tx)?;
            tx.execute(
                "UPDATE scheduler_jobs SET accepted_at_ms=? WHERE conversation_id=? AND trigger=? AND accepted_at_ms=0",
                params![job.accepted_at_ms, job.conversation_id, job.trigger],
            )?;
        }
        let waiting =
            waiting && at.saturating_sub(job.accepted_at_ms) < crate::scheduling::LAUNCH_WAIT_MS;
        let failures = tx.query_row(
            "SELECT start_failures FROM scheduler_jobs WHERE conversation_id=? AND trigger=?",
            params![job.conversation_id, job.trigger],
            |row| row.get::<_, u32>(0),
        )? + u32::from(!waiting);
        // A job with signs of an earlier start is never recorded as not started; it only waits.
        let failure = match refusal {
            _ if started_evidence(&job) => None,
            Some(failure) => Some(failure),
            None if !waiting && failures >= START_ATTEMPTS => Some(ExecFailure::new(
                FailureKind::Unknown,
                format!("连续 {failures} 次没能开始准备，已停止重试：{cause}"),
            )),
            None => None,
        };
        let settled = match failure {
            Some(failure) => StartSettlement::Ended(Box::new(fail_unstarted_from(
                &tx,
                &self.blob_dir,
                identity,
                network,
                job,
                boot,
                (provider, None, generation),
                failure,
                at,
            )?)),
            None => {
                let retry_at_ms =
                    at.saturating_add(start_retry_delay_ms(if waiting { 1 } else { failures }));
                tx.execute(
                    "UPDATE scheduler_jobs SET start_failures=?,retry_at_ms=? WHERE conversation_id=? AND trigger=?",
                    params![failures, retry_at_ms, job.conversation_id, job.trigger],
                )?;
                StartSettlement::Retrying {
                    trigger: job.trigger,
                    retry_at_ms,
                }
            }
        };
        tx.commit()?;
        Ok(Some(settled))
    }

    /// Claim and every resource gate share one transaction. A held background candidate never
    /// blocks a runnable human message, and ties remain stable across concurrent consumers.
    pub fn claim_next_in_session(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        key: &SessionKey,
        boot: &str,
        config: &SessionConfig,
        limits: &crate::config::SchedulingLimits,
    ) -> Result<Option<ClaimedJob>> {
        limits.validate()?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let selected = next_startable_from(
            &tx,
            &self.blob_dir,
            identity,
            network,
            boot,
            config.provider,
            limits,
        )?;
        let Some(mut job) = selected.filter(|job| job.session_key() == *key) else {
            tx.commit()?;
            return Ok(None);
        };
        let mut session = load_job_session(&tx, &job)?;
        let owner_epoch = if job.kind == TriggerKind::AgentTask {
            0
        } else {
            conversation_from(&tx, network, &job.conversation_id)?.map_or(0, |c| c.owner_epoch)
        };
        let basis = log::version_vector_from(&tx, network)?;
        let invalidation = if session.stable_fingerprint.as_deref()
            != Some(config.stable_fingerprint.as_str())
            || session.runtime_fingerprint.as_deref() != Some(config.runtime_fingerprint.as_str())
            || session.provider != Some(config.provider)
            || session.owner_epoch != owner_epoch
        {
            let reason = if session.owner_epoch != owner_epoch {
                "conversation_owner_changed"
            } else if session.provider != Some(config.provider) {
                "provider_changed"
            } else if session.stable_fingerprint.as_deref()
                != Some(config.stable_fingerprint.as_str())
            {
                "stable_prompt_changed"
            } else {
                "runtime_configuration_changed"
            };
            let parked = if session.owner_epoch != owner_epoch {
                drop_parked_sessions(&tx, &session)?;
                None
            } else {
                swap_parked_session(&tx, &session, config, &basis)?
            };
            let invalidation = invalidate_session(&mut session, &job.basis, config, reason)?;
            session.owner_epoch = owner_epoch;
            if let Some(parked) = parked {
                resume_parked_session(&mut session, parked);
            }
            Some(invalidation)
        } else {
            None
        };
        job.basis = basis;
        let resumed = resumed_at(&session, &job.basis);
        job.state = JobState::Claimed {
            attempt: ManagerAttempt {
                id: uuid::Uuid::new_v4().to_string(),
                boot: boot.into(),
                permission_version: session.permission_version,
            },
        };
        session.active = Some(job.trigger.clone());
        save_job(&tx, &job)?;
        tx.execute(
            "UPDATE scheduler_jobs SET start_failures=0,retry_at_ms=0 WHERE conversation_id=? AND trigger=?",
            params![job.conversation_id, job.trigger],
        )?;
        save_session(&tx, &session)?;
        tx.commit()?;
        Ok(Some(ClaimedJob {
            job,
            previous_native_id: resumed.native_id,
            previous_token: resumed.token,
            covers: resumed.covers,
            shown: resumed.shown,
            parked_at: resumed.parked_at,
            session_generation: session.session_generation,
            handoff_revision: session.handoff_revision,
            handoff_source: session.handoff_source.clone(),
            previous_runtime: None,
            invalidation,
        }))
    }

    /// Switches an admitted attempt to one explicitly selected backup configuration without
    /// admitting a second job or changing its DAG basis. The caller must have fenced the
    /// provider invocation before asking for the new configuration.
    pub fn switch_scheduler_session(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        config: &SessionConfig,
    ) -> Result<ClaimedJob> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut job = load_job(&tx, conversation, trigger)?.context("scheduler job missing")?;
        let mut session = load_job_session(&tx, &job)?;
        let attempt = job
            .state
            .attempt()
            .cloned()
            .context("scheduler attempt missing")?;
        ensure!(attempt.id == attempt_id, "scheduler attempt does not match");
        ensure!(
            session.active.as_deref() == Some(trigger),
            "scheduler attempt is no longer active"
        );
        ensure!(
            matches!(
                job.state,
                JobState::Claimed { .. } | JobState::Running { .. }
            ),
            "scheduler attempt cannot switch after it ended"
        );
        ensure!(
            job.kind != TriggerKind::AgentTask,
            "backup switching is only allowed for human turns"
        );
        ensure!(
            !job.pending_check && !job.tool_calls,
            "scheduler attempt has side effects"
        );
        let runtime = job.runtime.as_ref().context("turn runtime missing")?;
        ensure!(
            runtime.execution == TurnExecution::NotStarted,
            "scheduler attempt has started execution"
        );
        let partial_text: String = tx
            .query_row(
                "SELECT partial_text FROM scheduler_jobs WHERE conversation_id=? AND trigger=?",
                params![conversation, trigger],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default();
        ensure!(
            partial_text.is_empty(),
            "scheduler attempt has emitted reply text"
        );
        ensure!(
            session.stable_fingerprint.as_deref() != Some(config.stable_fingerprint.as_str())
                || session.runtime_fingerprint.as_deref()
                    != Some(config.runtime_fingerprint.as_str())
                || session.provider != Some(config.provider),
            "backup configuration did not change the session"
        );
        let previous_runtime = job.runtime.as_ref().map(|runtime| RuntimeSelection {
            provider: runtime.provider,
            model: runtime.model.clone(),
            reasoning_effort: runtime.reasoning_effort.clone(),
        });
        let reason = if session.provider != Some(config.provider) {
            "provider_changed"
        } else if session.stable_fingerprint.as_deref() != Some(config.stable_fingerprint.as_str())
        {
            "stable_prompt_changed"
        } else {
            "runtime_configuration_changed"
        };
        // The provider that failed never started this turn, so its native session is as its
        // last turn left it.
        let parked = swap_parked_session(&tx, &session, config, &job.basis)?;
        let invalidation = invalidate_session(&mut session, &job.basis, config, reason)?;
        if let Some(parked) = parked {
            resume_parked_session(&mut session, parked);
        }
        if let JobState::Claimed { attempt } | JobState::Running { attempt } = &mut job.state {
            attempt.permission_version = session.permission_version;
        }
        let resumed = resumed_at(&session, &job.basis);
        save_job(&tx, &job)?;
        save_session(&tx, &session)?;
        tx.commit()?;
        Ok(ClaimedJob {
            job,
            previous_native_id: resumed.native_id,
            previous_token: resumed.token,
            covers: resumed.covers,
            shown: resumed.shown,
            parked_at: resumed.parked_at,
            session_generation: session.session_generation,
            handoff_revision: session.handoff_revision,
            handoff_source: session.handoff_source,
            previous_runtime,
            invalidation: Some(invalidation),
        })
    }

    fn update_attempt(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        update: impl FnOnce(&mut SchedulerJob, &mut SchedulerSession) -> Result<()>,
    ) -> Result<SchedulerJob> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut job = load_job(&tx, conversation, trigger)?.context("scheduler job missing")?;
        let mut session = load_job_session(&tx, &job)?;
        ensure!(
            job.state
                .attempt()
                .is_some_and(|attempt| attempt.id == attempt_id),
            "scheduler attempt does not match"
        );
        update(&mut job, &mut session)?;
        save_job(&tx, &job)?;
        save_session(&tx, &session)?;
        tx.commit()?;
        Ok(job)
    }

    pub fn record_turn_runtime(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        runtime: &TurnRuntime,
    ) -> Result<SchedulerJob> {
        ensure!(
            runtime.delivery_id == attempt_id,
            "runtime delivery does not match attempt"
        );
        ensure!(
            runtime.execution == TurnExecution::NotStarted,
            "new runtime must not have started"
        );
        self.update_attempt(conversation, trigger, attempt_id, |job, session| {
            ensure!(
                matches!(
                    job.state,
                    JobState::Claimed { .. } | JobState::Running { .. }
                ),
                "scheduler attempt is no longer active"
            );
            ensure!(
                !job.pending_check && !job.tool_calls,
                "runtime has pending execution evidence"
            );
            ensure!(
                job.runtime
                    .as_ref()
                    .is_none_or(|saved| saved.execution == TurnExecution::NotStarted),
                "runtime may already have started"
            );
            ensure!(
                runtime.session_generation == session.session_generation,
                "runtime session generation does not match"
            );
            job.runtime = Some(runtime.clone());
            Ok(())
        })
    }

    pub fn update_turn_runtime(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        stage: ProviderStage,
        execution: TurnExecution,
    ) -> Result<SchedulerJob> {
        self.update_attempt(conversation, trigger, attempt_id, |job, _| {
            ensure!(!job.state.terminal(), "scheduler attempt already ended");
            ensure!(
                execution != TurnExecution::NotStarted || !job.tool_calls,
                "a turn that called tools cannot be marked not started"
            );
            let runtime = job.runtime.as_mut().context("turn runtime missing")?;
            ensure!(
                runtime.execution != TurnExecution::Started
                    || execution != TurnExecution::NotStarted,
                "a started turn cannot be marked not started"
            );
            runtime.stage = stage;
            runtime.execution = execution;
            Ok(())
        })
    }

    pub fn record_manager_tool_call(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
    ) -> Result<()> {
        self.update_attempt(conversation, trigger, attempt_id, |job, _| {
            ensure!(
                matches!(
                    job.state,
                    JobState::Running { .. } | JobState::Claimed { .. }
                ),
                "scheduler attempt is no longer active"
            );
            job.tool_calls = true;
            if let Some(runtime) = &mut job.runtime {
                runtime.execution = TurnExecution::Started;
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn record_context_compaction(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
    ) -> Result<u64> {
        let mut generation = 0;
        self.update_attempt(conversation, trigger, attempt_id, |job, session| {
            ensure!(
                session.active.as_deref() == Some(trigger)
                    && matches!(
                        job.state,
                        JobState::Claimed { .. } | JobState::Running { .. }
                    ),
                "scheduler attempt is no longer active"
            );
            session.session_generation = session
                .session_generation
                .checked_add(1)
                .context("scheduler session generation overflow")?;
            session.handoff_revision = session
                .handoff_revision
                .checked_add(1)
                .context("scheduler handoff revision overflow")?;
            session.handoff_source = job.basis.clone();
            session.covers.clear();
            session.shown.session_generation = session.session_generation;
            session.shown.dynamic = None;
            session.shown.context = None;
            generation = session.session_generation;
            if let Some(runtime) = &mut job.runtime {
                runtime.session_generation = generation;
                runtime.stage = ProviderStage::Compact;
            }
            Ok(())
        })?;
        Ok(generation)
    }

    pub fn mark_started(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
    ) -> Result<SchedulerJob> {
        self.update_attempt(conversation, trigger, attempt_id, |job, _| {
            let JobState::Claimed { attempt } = &job.state else {
                bail!("scheduler job is not claimed");
            };
            job.state = JobState::Running {
                attempt: attempt.clone(),
            };
            Ok(())
        })
    }

    pub fn save_scheduler_native_id(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        native_id: &str,
        token: &str,
        sent: bool,
    ) -> Result<()> {
        self.update_attempt(conversation, trigger, attempt_id, |job, session| {
            ensure!(
                matches!(
                    job.state,
                    JobState::Running { .. } | JobState::Claimed { .. }
                ),
                "scheduler attempt is no longer active"
            );
            job.state.attempt().context("scheduler attempt missing")?;
            if session.native_id.as_deref() != Some(native_id) {
                session.covers.clear();
                let session_generation = session.shown.session_generation;
                let session_lineage = session.shown.session_lineage.clone();
                session.shown = Shown {
                    session_generation,
                    session_lineage,
                    staged_memories: std::mem::take(&mut session.shown.staged_memories),
                    context: session.shown.context.take(),
                    memory_conflicts: std::mem::take(&mut session.shown.memory_conflicts),
                    ..Shown::default()
                };
            }
            session.native_id = Some(native_id.into());
            session.native_token = Some(token.into());
            if sent
                && context_history_complete(session.shown.context.as_ref())
                && (session.shown.context.is_none()
                    || job
                        .runtime
                        .as_ref()
                        .is_some_and(|runtime| runtime.execution == TurnExecution::Started))
            {
                session.covers = job.basis.clone();
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn request_manager_cancel(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        conversation: &str,
        trigger: &str,
    ) -> Result<Option<SchedulerJob>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut job) = load_job(&tx, conversation, trigger)? else {
            return Ok(None);
        };
        if let JobState::Steering { into, receipt, .. } = &job.state {
            let into = into.clone();
            let receipt = receipt.clone();
            match query_jobs(
                &tx,
                "conversation_id=? AND attempt_id=?",
                params![conversation, into.attempt_id],
            )?
            .pop()
            .filter(|host| steer_host_may_still_consume(&host.state))
            {
                Some(host) => job = host,
                None if receipt.is_none() => {
                    job.state = JobState::Steered {
                        into,
                        receipt,
                        outcome: SteerOutcome::Unknown,
                    };
                }
                None => {}
            }
        }
        let mut session = load_job_session(&tx, &job)?;
        if matches!(job.state, JobState::Queued) {
            let evidence = "用户在开始前取消".to_owned();
            let outcome = JobOutcome::Cancelled(evidence.clone());
            let (status, failure, text) = reply_status(&outcome);
            let change = TaskJobChange::Ended {
                outcome: &outcome,
                text: "",
            };
            let at = crate::clock::now_ms();
            if let Some((work_id, signal)) = task_work_signal(&job.trigger, change) {
                super::work::apply_signal_from(
                    &tx,
                    &self.blob_dir,
                    identity,
                    network,
                    work_id,
                    signal,
                    at,
                )?;
            } else {
                post_reply_from(
                    &tx,
                    &self.blob_dir,
                    identity,
                    network,
                    &job,
                    (status, failure),
                    text.into(),
                    at,
                )?;
            }
            job.state = JobState::Cancelled {
                attempt: None,
                evidence,
            };
        } else if let JobState::Claimed { attempt } | JobState::Running { attempt } = &job.state {
            ensure!(
                session.active.as_deref() == Some(job.trigger.as_str()),
                "management reply changed; refresh before stopping"
            );
            job.state = JobState::Cancelling {
                attempt: attempt.clone(),
            };
            // The native session outlives a stop the provider confirms: the turn ended there,
            // so the next one resumes it. An end nobody confirmed drops it as interrupted.
            revoke_attempt(&mut session)?;
        }
        save_job(&tx, &job)?;
        save_session(&tx, &session)?;
        tx.commit()?;
        Ok(Some(job))
    }

    /// Stops the turns of conversations that moved to a newer owner: each becomes cancelling
    /// and loses its tool permission here, before the runtime cancels its SDK call. What never
    /// started there goes to the new owner, whether or not a bot runs here. Returns
    /// `(conversation, trigger, attempt_id)` per fenced turn.
    pub fn fence_moved_turns(
        &mut self,
        network: &str,
        local: &str,
    ) -> Result<Vec<(String, String, String)>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for conversation in pending_conversations_from(&tx)? {
            if conversation_from(&tx, network, &conversation)?
                .and_then(|c| c.owner)
                .as_deref()
                != Some(local)
            {
                hand_off_from(&tx, network, &conversation)?;
            }
        }
        let mut fenced = Vec::new();
        for mut session in query_sessions(&tx, "active IS NOT NULL", [])? {
            let Some(trigger) = session.active.clone() else {
                continue;
            };
            let Some(mut job) = load_job(&tx, &session.conversation_id, &trigger)? else {
                continue;
            };
            let (JobState::Claimed { attempt } | JobState::Running { attempt }) = &job.state else {
                continue;
            };
            if holds_turn(&tx, network, local, &session, &job)? {
                continue;
            }
            let attempt = attempt.clone();
            job.state = JobState::Cancelling {
                attempt: attempt.clone(),
            };
            fence(&mut session)?;
            drop_parked_sessions(&tx, &session)?;
            save_job(&tx, &job)?;
            save_session(&tx, &session)?;
            fenced.push((session.conversation_id, trigger, attempt.id));
        }
        tx.commit()?;
        Ok(fenced)
    }

    pub(crate) fn fence_manager_permission_with_version(
        &mut self,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        permission_version: u64,
    ) -> Result<()> {
        self.update_attempt(conversation, trigger, attempt_id, |job, session| {
            let attempt = job.state.attempt().context("manager attempt missing")?;
            ensure!(
                attempt.permission_version == permission_version,
                "manager permission version does not match"
            );
            if attempt.permission_version == session.permission_version {
                session.permission_version = session
                    .permission_version
                    .checked_add(1)
                    .context("scheduler permission version overflow")?;
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn manager_attempt_allowed_with_version(
        &self,
        network: &str,
        local: &str,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        permission_version: u64,
    ) -> Result<bool> {
        let Some(job) = self.scheduler_job(conversation, trigger)? else {
            return Ok(false);
        };
        let session = load_job_session(&self.connection, &job)?;
        let Some(attempt) = job.state.attempt() else {
            return Ok(false);
        };
        Ok(session.active.as_deref() == Some(trigger)
            && attempt.id == attempt_id
            && attempt.permission_version == permission_version
            && attempt.permission_version == session.permission_version
            && matches!(
                job.state,
                JobState::Claimed { .. } | JobState::Running { .. }
            )
            && holds_turn(&self.connection, network, local, &session, &job)?)
    }

    /// Idempotent: a job that already ended returns as is.
    #[expect(
        clippy::too_many_arguments,
        reason = "the attempt identity and its reply"
    )]
    pub fn finish_job(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        conversation: &str,
        trigger: &str,
        attempt_id: &str,
        outcome: JobOutcome,
        text: &str,
        created_at_ms: i64,
    ) -> Result<SchedulerJob> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = load_job(&tx, conversation, trigger)?.context("scheduler job missing")?;
        let mut session = load_job_session(&tx, &job)?;
        ensure!(
            job.state
                .attempt()
                .is_some_and(|attempt| attempt.id == attempt_id),
            "scheduler attempt does not match"
        );
        if job.state.terminal() {
            tx.execute(
                "DELETE FROM pending_checks WHERE attempt_id=?",
                [attempt_id],
            )?;
            forget_process(&tx, attempt_id)?;
            tx.commit()?;
            return Ok(job);
        }
        ensure!(
            session.active.as_deref() == Some(trigger),
            "scheduler attempt is no longer active"
        );
        let job = end_job_from(
            &tx,
            &self.blob_dir,
            identity,
            network,
            &mut session,
            job,
            outcome,
            text,
            created_at_ms,
        )?;
        if job.state.terminal() {
            tx.execute(
                "DELETE FROM pending_checks WHERE attempt_id=?",
                [attempt_id],
            )?;
            forget_process(&tx, attempt_id)?;
        }
        tx.commit()?;
        Ok(job)
    }

    /// The App Server turn of a reply, recorded before `turn/start` with its thread only and
    /// again once the turn is known. Only a started turn has shown the thread the reply's basis
    /// and `shown`; a refused `turn/start` leaves them for the next turn.
    pub fn record_manager_turn(
        &mut self,
        attempt_id: &str,
        server: &str,
        thread_id: &str,
        turn_id: Option<&str>,
        shown: &Shown,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO manager_turns(attempt_id,server,thread_id,turn_id) VALUES(?,?,?,?)",
            params![attempt_id, server, thread_id, turn_id],
        )?;
        if turn_id.is_some()
            && let Some(job) = query_jobs(&tx, "attempt_id=?", [attempt_id])?.pop()
            && !job.state.terminal()
        {
            let mut session = load_job_session(&tx, &job)?;
            if session.active.as_deref() == Some(job.trigger.as_str())
                && session.native_id.as_deref() == Some(thread_id)
            {
                if context_history_complete(
                    shown.context.as_ref().or(session.shown.context.as_ref()),
                ) {
                    session.covers = job.basis;
                }
                let mut shown = shown.clone();
                shown.staged_memories.extend(
                    session
                        .shown
                        .staged_memories
                        .iter()
                        .map(|(call_ref, mutation)| (call_ref.clone(), mutation.clone())),
                );
                shown.session_generation = shown
                    .session_generation
                    .max(session.shown.session_generation);
                if shown.session_lineage.is_empty() {
                    shown.session_lineage = session.shown.session_lineage.clone();
                }
                shown.memory_conflicts = session.shown.memory_conflicts.clone();
                if shown.context.is_none() {
                    shown.context = session.shown.context.clone();
                }
                if let Some(context) = shown
                    .context
                    .as_mut()
                    .filter(|context| context.attempt_id == attempt_id)
                {
                    context.stage = ContextStage::Started;
                }
                session.shown = shown;
                save_session(&tx, &session)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Records a native locator before a provider turn is known to have started. This keeps
    /// reconciliation evidence without marking the session as having seen the prompt.
    pub fn record_manager_locator(
        &mut self,
        attempt_id: &str,
        server: &str,
        thread_id: &str,
        turn_id: Option<&str>,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT OR REPLACE INTO manager_turns(attempt_id,server,thread_id,turn_id) VALUES(?,?,?,?)",
            params![attempt_id, server, thread_id, turn_id],
        )?;
        Ok(())
    }

    pub(crate) fn manager_turn_record(&self, attempt_id: &str) -> Result<Option<ReplyTurn>> {
        Ok(self
            .connection
            .query_row(
                "SELECT server,thread_id,turn_id FROM manager_turns WHERE attempt_id=?",
                [attempt_id],
                |row| {
                    Ok(ReplyTurn {
                        server: row.get(0)?,
                        thread: row.get(1)?,
                        turn: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// The conversation whose own reply thread this is: its session's native thread, one parked
    /// for another provider or configuration, or the thread a reply or agent task runs on now.
    pub fn native_thread_conversation(&self, thread_id: &str) -> Result<Option<String>> {
        Ok(self
            .connection
            .query_row(
                "SELECT conversation_id FROM scheduler_sessions WHERE native_id=?1
                 UNION SELECT conversation_id FROM scheduler_native_sessions WHERE native_id=?1
                 UNION SELECT j.conversation_id FROM manager_turns t
                    JOIN scheduler_jobs j ON j.attempt_id=t.attempt_id WHERE t.thread_id=?1
                 LIMIT 1",
                [thread_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn steer_candidates(
        &self,
        network: &str,
        local: &str,
        boot: &str,
    ) -> Result<Vec<SteerCandidate>> {
        let mut candidates = Vec::new();
        for session in query_sessions(&self.connection, "active IS NOT NULL", [])? {
            if let Some(target) = steer_target(&self.connection, network, local, boot, &session)? {
                for job in queued_jobs(&self.connection, &session.conversation_id)? {
                    if job.scope != session.scope {
                        continue;
                    }
                    if let Some((message, source_event)) =
                        steerable_message(&self.connection, network, &job)?
                    {
                        let quoted = steer_quoted(
                            &self.connection,
                            network,
                            &job.conversation_id,
                            &message,
                        )?;
                        candidates.push(SteerCandidate {
                            conversation_id: job.conversation_id,
                            scope: job.scope,
                            trigger: job.trigger,
                            message_id: job.reply_to,
                            text: message.text,
                            attachments: message.attachments,
                            quoted,
                            source_event,
                            into: target.clone(),
                        });
                    }
                }
            }
        }
        for job in query_jobs(&self.connection, "state='queued' AND kind='human'", [])? {
            if candidates.iter().any(|candidate| {
                candidate.conversation_id == job.conversation_id && candidate.trigger == job.trigger
            }) {
                continue;
            }
            let Some(route) = super::workspace::input_route_from(
                &self.connection,
                network,
                &job.conversation_id,
                &job.reply_to,
            )?
            else {
                continue;
            };
            // Only work and task inputs can steer a raw work turn.
            if !matches!(
                route.target,
                crate::workspace::InputTarget::Work { .. }
                    | crate::workspace::InputTarget::Task { .. }
                    | crate::workspace::InputTarget::ChannelTask { .. }
            ) {
                continue;
            }
            let Ok(resolved) = super::workspace::resolve_input_target_from(
                &self.connection,
                network,
                &route.target,
            ) else {
                continue;
            };
            let work_id = match route.target {
                crate::workspace::InputTarget::Work { work_id } => Some(work_id),
                crate::workspace::InputTarget::Task { .. }
                | crate::workspace::InputTarget::ChannelTask { .. } => resolved
                    .assignment_id
                    .as_ref()
                    .map(|id| self.workspace_assignment(network, id))
                    .transpose()?
                    .flatten()
                    .and_then(|assignment| assignment.work_id),
                _ => None,
            };
            let Some(work_id) = work_id else {
                continue;
            };
            let Some(into) = raw_work_steer_target_from(
                &self.connection,
                network,
                local,
                &job.conversation_id,
                &work_id,
            )?
            else {
                continue;
            };
            if let Some((message, source_event)) =
                steerable_message(&self.connection, network, &job)?
            {
                let quoted =
                    steer_quoted(&self.connection, network, &job.conversation_id, &message)?;
                candidates.push(SteerCandidate {
                    conversation_id: job.conversation_id,
                    scope: job.scope,
                    trigger: job.trigger,
                    message_id: job.reply_to,
                    text: message.text,
                    attachments: message.attachments,
                    quoted,
                    source_event,
                    into,
                });
            }
        }
        Ok(candidates)
    }

    pub(crate) fn raw_work_steer_target(
        &self,
        network: &str,
        local: &str,
        conversation: &str,
        work_id: &str,
    ) -> Result<Option<SteerTarget>> {
        raw_work_steer_target_from(&self.connection, network, local, conversation, work_id)
    }

    /// Marks the message as being steered into `into` if that reply still runs here under the
    /// same permission. Only then may `turn/steer` be sent.
    pub fn begin_steer(
        &mut self,
        network: &str,
        local: &str,
        boot: &str,
        job_key: (&str, &str),
        into: &SteerTarget,
        expected_event: Option<&str>,
    ) -> Result<bool> {
        let (conversation, trigger) = job_key;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut job) = load_job(&tx, conversation, trigger)? else {
            return Ok(false);
        };
        let session = load_job_session(&tx, &job)?;
        let target = if let Some(work_id) = into.attempt_id.strip_prefix("work:") {
            raw_work_steer_target_from(&tx, network, local, conversation, work_id)?
        } else {
            steer_target(&tx, network, local, boot, &session)?
        };
        let message = steerable_message(&tx, network, &job)?;
        if job.state != JobState::Queued
            || message.as_ref().is_none_or(|(_, source)| {
                expected_event.is_some_and(|expected| expected != source.hash)
            })
            || target.as_ref() != Some(into)
        {
            return Ok(false);
        }
        job.state = JobState::Steering {
            into: into.clone(),
            receipt: None,
            uncertain: false,
            unread_since_ms: None,
            running_since_ms: None,
        };
        save_job(&tx, &job)?;
        tx.commit()?;
        Ok(true)
    }

    pub fn record_steer_submission(
        &mut self,
        conversation: &str,
        trigger: &str,
        into: &SteerTarget,
        accepted: Option<Option<String>>,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut job) = load_job(&tx, conversation, trigger)? else {
            return Ok(());
        };
        if let JobState::Steering {
            into: current,
            receipt,
            uncertain,
            ..
        } = &mut job.state
            && current == into
        {
            match accepted {
                Some(turn_id) => {
                    let receipt = receipt.get_or_insert(SteerReceipt {
                        accepted_at_ms: crate::clock::now_ms(),
                        actual_turn_id: None,
                    });
                    if receipt.actual_turn_id.is_none() {
                        receipt.actual_turn_id = turn_id;
                    }
                    *uncertain = false;
                }
                None => *uncertain = receipt.is_none(),
            }
            save_job(&tx, &job)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Moves a steering message on: back to the queue when nothing reached the turn, steered,
    /// or still steering with its updated wait clocks. Anything else is left. An answered steer
    /// is recorded in the conversation, so a later owner does not count the message unanswered.
    pub fn settle_steer(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        conversation: &str,
        trigger: &str,
        mut next: JobState,
    ) -> Result<()> {
        ensure!(
            matches!(
                next,
                JobState::Queued | JobState::Steering { .. } | JobState::Steered { .. }
            ),
            "a steer settles only into the queue or a steer state"
        );
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut job = load_job(&tx, conversation, trigger)?.context("scheduler job missing")?;
        if !matches!(job.state, JobState::Steering { .. }) {
            return Ok(());
        }
        let JobState::Steering {
            into: original,
            receipt: existing,
            ..
        } = &job.state
        else {
            unreachable!()
        };
        if next == JobState::Queued && existing.is_some() {
            next = JobState::Steered {
                into: original.clone(),
                receipt: existing.clone(),
                outcome: SteerOutcome::Unknown,
            };
        }
        match &mut next {
            JobState::Steering {
                receipt, uncertain, ..
            } => {
                if receipt.is_none() {
                    *receipt = existing.clone();
                }
                if receipt.is_some() {
                    *uncertain = false;
                }
            }
            JobState::Steered { receipt, .. } if receipt.is_none() => *receipt = existing.clone(),
            _ => {}
        }
        if next == JobState::Queued
            && let Some(route) =
                super::workspace::input_route_from(&tx, network, conversation, &job.reply_to)?
            && matches!(
                route.target,
                crate::workspace::InputTarget::Work { .. }
                    | crate::workspace::InputTarget::Routine { .. }
            )
        {
            next = JobState::Cancelled {
                attempt: None,
                evidence: "target_ended_without_accepting_input".into(),
            };
        }
        if let JobState::Steered {
            into,
            outcome: SteerOutcome::Answered,
            ..
        } = &next
        {
            let host = query_jobs(
                &tx,
                "conversation_id=? AND attempt_id=?",
                params![conversation, into.attempt_id],
            )?
            .pop();
            if let Some(host) = host {
                log::append_from(
                    &tx,
                    &self.blob_dir,
                    identity,
                    network,
                    conversation,
                    EventBody::MessageSteered {
                        message_id: job.reply_to.clone(),
                        reply: host.message_id,
                    },
                    vec![],
                    crate::clock::now_ms(),
                )?;
            }
        }
        job.state = next;
        save_job(&tx, &job)?;
        tx.commit()?;
        Ok(())
    }

    /// Whether the reply attempt a message was steered into can still consume steered input.
    pub fn steer_host_active(&self, conversation: &str, attempt_id: &str) -> Result<bool> {
        if let Some(work_id) = attempt_id.strip_prefix("work:") {
            return Ok(self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_runs WHERE work_id=? AND conversation_id=? AND state IN ('running','interrupting'))",
                params![work_id, conversation], |row| row.get(0),
            )?);
        }
        Ok(query_jobs(
            &self.connection,
            "conversation_id=? AND attempt_id=?",
            params![conversation, attempt_id],
        )?
        .iter()
        .any(|job| steer_host_may_still_consume(&job.state)))
    }

    pub fn steering_jobs(&self) -> Result<Vec<SchedulerJob>> {
        query_jobs(&self.connection, "state='steering'", [])
    }

    pub fn record_manager_process(&mut self, attempt_id: &str, process_group: u32) -> Result<()> {
        self.connection.execute(
            "INSERT OR IGNORE INTO manager_processes(attempt_id,process_group) VALUES(?,?)",
            params![attempt_id, process_group],
        )?;
        Ok(())
    }

    pub fn pending_checks(&self) -> Result<Vec<PendingCheck>> {
        pending_checks_from(&self.connection)
    }

    pub fn confirm_manager_stopped(
        &mut self,
        identity: &LocalIdentity,
        network: &str,
        check: &PendingCheck,
        at: i64,
    ) -> Result<SchedulerJob> {
        let job = self
            .scheduler_job(&check.conversation_id, &check.trigger)?
            .context("scheduler job missing")?;
        let failure = match &job.state {
            JobState::Reconciling { failure, .. } => failure.clone(),
            _ => bail!("scheduler job is not awaiting reconciliation"),
        };
        let partial: String = self
            .connection
            .query_row(
                "SELECT partial_text FROM scheduler_jobs WHERE conversation_id=? AND trigger=?",
                params![check.conversation_id, check.trigger],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default();
        let finished = self.finish_job(
            identity,
            network,
            &check.conversation_id,
            &check.trigger,
            &check.attempt_id,
            JobOutcome::Interrupted {
                failure,
                process_unconfirmed: false,
            },
            &partial,
            at,
        )?;
        self.resolve_pending_check(&check.attempt_id)?;
        Ok(finished)
    }

    pub fn resolve_pending_check(&mut self, attempt_id: &str) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM pending_checks WHERE attempt_id=?",
            [attempt_id],
        )?;
        forget_process(&tx, attempt_id)?;
        tx.commit()?;
        Ok(())
    }

    pub fn scheduler_maintenance_idle(&self) -> Result<()> {
        let busy: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduler_jobs WHERE state IN ('queued','steering'))
                OR EXISTS(SELECT 1 FROM scheduler_sessions WHERE active IS NOT NULL)",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            !busy,
            crate::maintenance::Busy(
                "scheduler invocation requires completion or reconciliation".into()
            )
        );
        ensure!(
            self.pending_checks()?.is_empty(),
            crate::maintenance::Busy("an interrupted invocation awaits reconciliation".into())
        );
        let open_work: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_runs WHERE state<>'finished')",
            [],
            |row| row.get(0),
        )?;
        ensure!(
            !open_work,
            crate::maintenance::Busy("a dispatched work has not finished".into())
        );
        Ok(())
    }
}

#[cfg(test)]
mod hold_query_tests {
    use super::*;
    use crate::{config::SchedulingLimits, crypto::LocalIdentity};

    // Frozen pre-optimization implementation. Literal expectations below also guard the oracle.
    fn reference_hold_from(
        connection: &Connection,
        blob_dir: &Path,
        network: &str,
        local: &str,
        job: &SchedulerJob,
        provider: Provider,
        limits: &crate::config::SchedulingLimits,
    ) -> Result<Option<QueueHoldReason>> {
        if !matches!(job.state, JobState::Queued) {
            return Ok(None);
        }
        let key = job.session_key();
        let session = load_scoped_session(connection, &key)?;
        let fixed_assignment = crate::store::workspace::workspace_assignment_for_job_from(
            connection, network, local, job,
        )?;
        for earlier in queued_jobs(connection, &job.conversation_id)? {
            if earlier.scope == job.scope
                && earlier.sequence < job.sequence
                && let Some(input) = crate::store::workspace::queued_workspace_input_from(
                    connection,
                    network,
                    &earlier.reply_to,
                )?
                && !input.deferred
                && !input.cancelled
                && input.input.route.intent == crate::workspace::InputIntent::Continue
                && input.input.report_results
            {
                if let Some(assignment) = &fixed_assignment
                    && !crate::store::workspace::workspace_assignment_for_job_from(
                        connection, network, local, &earlier,
                    )?
                    .is_some_and(|earlier| earlier.assignment_id == assignment.assignment_id)
                {
                    continue;
                }
                return Ok(Some(QueueHoldReason::EarlierInput));
            }
        }
        if let SessionScope::WorkspaceTask { task_id } = &job.scope {
            if !crate::store::workspace::task_execution_allowed_from(connection, network, task_id)?
            {
                return Ok(Some(QueueHoldReason::PendingCheck));
            }
            let Some(assignment) = fixed_assignment else {
                return Ok(Some(
                    if crate::store::workspace::workspace_input_resources_blocked_from(
                        connection, network, local, job,
                    )? {
                        QueueHoldReason::ResourceConflict
                    } else {
                        QueueHoldReason::PendingCheck
                    },
                ));
            };
            if crate::store::workspace::workspace_task_from(connection, network, task_id)?
                .and_then(|task| task.current_assignment)
                .as_deref()
                != Some(assignment.assignment_id.as_str())
            {
                return Ok(Some(QueueHoldReason::PendingCheck));
            }
            if !crate::store::workspace::assignment_resources_available_from(
                connection,
                network,
                &assignment,
            )? {
                return Ok(Some(QueueHoldReason::ResourceConflict));
            }
        }
        if let Some(input) = crate::store::workspace::queued_workspace_input_from(
            connection,
            network,
            &job.reply_to,
        )? {
            if input.deferred || input.cancelled {
                return Ok(Some(QueueHoldReason::SteeringSettlement));
            }
            if matches!(
                input.input.route.target,
                crate::workspace::InputTarget::Work { .. }
                    | crate::workspace::InputTarget::Routine { .. }
            ) {
                return Ok(Some(QueueHoldReason::ActiveTurn));
            }
            for attachment in &input.input.attachments {
                if !log::blob_file_matches(
                    &log::blob_path(blob_dir, &attachment.hash),
                    &attachment.blob(),
                ) {
                    return Ok(Some(QueueHoldReason::AttachmentPreparation));
                }
            }
            if let SessionScope::WorkspaceTask { .. } = &job.scope {
                let resolved = crate::store::workspace::resolve_input_target_from(
                    connection,
                    network,
                    &input.input.route.target,
                )?;
                if let Some(id) = resolved.assignment_id
                    && let Some(assignment) = crate::store::workspace::workspace_assignment_from(
                        connection, network, &id,
                    )?
                    && input.input.route.expected_revision != Some(assignment.started_revision)
                    && input.input.route.expected_revision != assignment.adopted_revision
                {
                    return Ok(Some(QueueHoldReason::PendingCheck));
                }
            }
        }
        let checks = pending_checks_from(connection)?;
        let mut pending = Vec::with_capacity(checks.len());
        for check in &checks {
            if let Some(job) = load_job(connection, &check.conversation_id, &check.trigger)? {
                pending.push(job);
            }
        }
        if pending.iter().any(|job| job.session_key() == key) {
            return Ok(Some(QueueHoldReason::PendingCheck));
        }
        if session.active.is_some() {
            return Ok(Some(QueueHoldReason::ActiveTurn));
        }
        if conversation_from(connection, network, &job.conversation_id)?
            .is_some_and(|conversation| conversation.owner.as_deref() == Some(local))
            && query_jobs(
                connection,
                "conversation_id=? AND state='steering'",
                [&job.conversation_id],
            )?
            .iter()
            .any(|input| input.scope == key.scope)
        {
            return Ok(Some(QueueHoldReason::SteeringSettlement));
        }
        let active = query_sessions(connection, "active IS NOT NULL", [])?;
        let mut instance_busy = active.iter().any(|session| {
            session.conversation_id == key.conversation_id && session.provider == Some(provider)
        });
        for pending_job in &pending {
            if pending_job.conversation_id == key.conversation_id
                && load_job_session(connection, pending_job)?.provider == Some(provider)
            {
                instance_busy = true;
            }
        }
        if crate::providers::ProviderDescriptor::for_provider(provider).concurrency
            == crate::providers::ConcurrencyMode::Serial
            && instance_busy
        {
            return Ok(Some(QueueHoldReason::ProviderSerial));
        }
        if job.kind == TriggerKind::AgentTask
            || matches!(job.scope, SessionScope::WorkspaceTask { .. })
        {
            let active_tasks = active
                .iter()
                .filter(|session| {
                    session.conversation_id == key.conversation_id
                        && matches!(
                            session.scope,
                            SessionScope::Task { .. } | SessionScope::WorkspaceTask { .. }
                        )
                })
                .count();
            let pending_tasks = pending
                .iter()
                .filter(|job| {
                    job.conversation_id == key.conversation_id
                        && (job.kind == TriggerKind::AgentTask
                            || matches!(job.scope, SessionScope::WorkspaceTask { .. }))
                        && !active.iter().any(|session| {
                            session.conversation_id == job.conversation_id
                                && session.active.as_deref() == Some(job.trigger.as_str())
                        })
                })
                .count();
            if active_tasks + pending_tasks >= limits.task_limit {
                return Ok(Some(QueueHoldReason::TaskLimit));
            }
        }
        let unslotted = checks
            .iter()
            .filter(|check| {
                !active.iter().any(|session| {
                    session.conversation_id == check.conversation_id
                        && session.active.as_deref() == Some(check.trigger.as_str())
                })
            })
            .count();
        if active.len() + unslotted >= limits.machine_slots {
            return Ok(Some(QueueHoldReason::MachineSlot));
        }
        Ok(None)
    }

    struct Fixture {
        store: Store,
        identity: LocalIdentity,
        network: String,
    }
    fn fixture() -> Result<Fixture> {
        let identity = LocalIdentity::generate();
        let network = identity.fixture_network_id()?;
        let mut store = Store::open(":memory:")?;
        store.install_trust_bundle(
            &network,
            &identity.sign_network_fixture(1, vec![identity.device_id()?])?,
        )?;
        store.create_conversation(
            &identity,
            &network,
            "c",
            "Synthetic hold",
            identity.owner_fixture(&network, "c", &identity.device_id()?)?,
            1,
        )?;
        let body = identity.fixture_admin().attest(
            &network,
            "c",
            EventBody::BotCreated {
                bot_id: "bot".into(),
                name: "Hold fixture".into(),
                instructions: "Synthetic fixture".into(),
                project: None,
                attestation: None,
                cause: None,
            },
        )?;
        store.append_event(&identity, &network, "c", body, vec![], 2)?;
        Ok(Fixture {
            store,
            identity,
            network,
        })
    }
    fn job(scope: SessionScope, trigger: &str, sequence: u64, kind: TriggerKind) -> SchedulerJob {
        SchedulerJob {
            conversation_id: "c".into(),
            scope,
            trigger: trigger.into(),
            kind,
            sequence,
            basis: VersionVector::new(),
            reply_to: trigger.into(),
            message_id: format!("reply-{trigger}"),
            runtime: None,
            pending_check: false,
            accepted_at_ms: 0,
            tool_calls: false,
            state: JobState::Queued,
        }
    }
    fn expect(
        f: &Fixture,
        job: &SchedulerJob,
        provider: Provider,
        limits: SchedulingLimits,
        expected: Option<QueueHoldReason>,
    ) -> Result<()> {
        let actual = f.store.scheduler_job_hold(
            &f.network,
            &f.identity.device_id()?,
            job,
            provider,
            &limits,
        )?;
        assert_eq!(actual, expected);
        assert_eq!(
            actual,
            reference_hold_from(
                &f.store.connection,
                &f.store.blob_dir,
                &f.network,
                &f.identity.device_id()?,
                job,
                provider,
                &limits
            )?
        );
        Ok(())
    }
    fn session(
        f: &Fixture,
        conversation: &str,
        scope: SessionScope,
        provider: Provider,
        active: bool,
    ) -> Result<()> {
        let mut session = SchedulerSession::in_scope(conversation, scope);
        session.provider = Some(provider);
        session.active = active.then(|| "active".into());
        save_session(&f.store.connection, &session)
    }
    fn check(f: &Fixture, attempt: &str, conversation: &str, trigger: &str) -> Result<()> {
        f.store.connection.execute("INSERT INTO pending_checks(attempt_id,conversation_id,trigger,detail,created_at_ms) VALUES(?,?,?,'unknown outcome',0)",
            params![attempt, conversation, trigger])?;
        Ok(())
    }

    #[test]
    fn hold_reason_precedence_matches_reference_and_literal_results() -> Result<()> {
        let f = fixture()?;
        let limits = SchedulingLimits {
            machine_slots: 20,
            task_limit: 10,
        };
        let target = job(SessionScope::Main, "target", 20, TriggerKind::Human);
        save_job(&f.store.connection, &target)?;
        expect(&f, &target, Provider::Codex, limits, None)?;
        expect(
            &f,
            &target,
            Provider::Codex,
            SchedulingLimits {
                machine_slots: 0,
                task_limit: 0,
            },
            Some(QueueHoldReason::MachineSlot),
        )?;
        session(&f, "c", SessionScope::Main, Provider::Cursor, true)?;
        check(&f, "pending-target", "c", "target")?;
        expect(
            &f,
            &target,
            Provider::Cursor,
            limits,
            Some(QueueHoldReason::PendingCheck),
        )?;
        f.store
            .connection
            .execute("DELETE FROM pending_checks", [])?;
        expect(
            &f,
            &target,
            Provider::Cursor,
            limits,
            Some(QueueHoldReason::ActiveTurn),
        )?;
        session(&f, "c", SessionScope::Main, Provider::Cursor, false)?;
        let mut steering = job(SessionScope::Main, "steering", 1, TriggerKind::Human);
        steering.state = JobState::Steering {
            into: SteerTarget {
                provider: Provider::Cursor,
                attempt_id: "attempt".into(),
                thread_id: "thread".into(),
                turn_id: "turn".into(),
            },
            receipt: None,
            uncertain: false,
            unread_since_ms: None,
            running_since_ms: None,
        };
        save_job(&f.store.connection, &steering)?;
        expect(
            &f,
            &target,
            Provider::Cursor,
            limits,
            Some(QueueHoldReason::SteeringSettlement),
        )?;
        f.store
            .connection
            .execute("DELETE FROM scheduler_jobs WHERE trigger='steering'", [])?;
        session(
            &f,
            "c",
            SessionScope::Task {
                work_id: "running".into(),
            },
            Provider::Cursor,
            true,
        )?;
        expect(
            &f,
            &target,
            Provider::Cursor,
            limits,
            Some(QueueHoldReason::ProviderSerial),
        )?;
        expect(&f, &target, Provider::Codex, limits, None)?;
        f.store.connection.execute(
            "DELETE FROM scheduler_sessions WHERE conversation_id='c'",
            [],
        )?;
        session(&f, "other", SessionScope::Main, Provider::Cursor, true)?;
        expect(&f, &target, Provider::Cursor, limits, None)?;
        let mut ended = target.clone();
        ended.state = JobState::Cancelled {
            attempt: None,
            evidence: "cancelled".into(),
        };
        expect(
            &f,
            &ended,
            Provider::Codex,
            SchedulingLimits {
                machine_slots: 0,
                task_limit: 0,
            },
            None,
        )?;
        Ok(())
    }

    #[test]
    fn duplicate_and_orphan_pending_checks_keep_their_original_slot_semantics() -> Result<()> {
        let f = fixture()?;
        let target = job(
            SessionScope::Task {
                work_id: "next".into(),
            },
            "next",
            20,
            TriggerKind::AgentTask,
        );
        let pending = job(
            SessionScope::Task {
                work_id: "previous".into(),
            },
            "previous",
            1,
            TriggerKind::AgentTask,
        );
        save_job(&f.store.connection, &pending)?;
        session(&f, "c", pending.scope.clone(), Provider::Cursor, false)?;
        check(&f, "one", "c", "previous")?;
        check(&f, "two", "c", "previous")?;
        expect(
            &f,
            &target,
            Provider::Codex,
            SchedulingLimits {
                machine_slots: 2,
                task_limit: 2,
            },
            Some(QueueHoldReason::TaskLimit),
        )?;
        expect(
            &f,
            &target,
            Provider::Cursor,
            SchedulingLimits {
                machine_slots: 2,
                task_limit: 2,
            },
            Some(QueueHoldReason::ProviderSerial),
        )?;
        f.store
            .connection
            .execute("DELETE FROM scheduler_jobs", [])?;
        expect(
            &f,
            &target,
            Provider::Codex,
            SchedulingLimits {
                machine_slots: 2,
                task_limit: 1,
            },
            Some(QueueHoldReason::MachineSlot),
        )?;
        expect(
            &f,
            &target,
            Provider::Cursor,
            SchedulingLimits {
                machine_slots: 3,
                task_limit: 1,
            },
            None,
        )?;
        session(
            &f,
            "c",
            SessionScope::Task {
                work_id: "running".into(),
            },
            Provider::Codex,
            true,
        )?;
        expect(
            &f,
            &target,
            Provider::Codex,
            SchedulingLimits {
                machine_slots: 0,
                task_limit: 1,
            },
            Some(QueueHoldReason::TaskLimit),
        )?;
        Ok(())
    }

    #[test]
    fn earlier_input_exists_uses_current_signed_queue_flags_and_exact_scope() -> Result<()> {
        use crate::workspace::{InputIntent, InputTarget};
        let mut f = fixture()?;
        let target = job(SessionScope::Main, "target", 20, TriggerKind::Human);
        let limits = SchedulingLimits::default();
        for (index, intent, report, expected) in [
            (0, InputIntent::Continue, Some(false), None),
            (1, InputIntent::Defer, Some(true), None),
            (
                3,
                InputIntent::Continue,
                Some(true),
                Some(QueueHoldReason::EarlierInput),
            ),
        ] {
            f.store
                .connection
                .execute("DELETE FROM scheduler_jobs", [])?;
            let id = format!("input.{index}");
            let body = f.identity.fixture_admin().attest(
                &f.network,
                "c",
                EventBody::InputPosted {
                    message_id: id.clone(),
                    target: InputTarget::BotMain {
                        bot_id: "bot".into(),
                    },
                    intent,
                    sequence: index + 1,
                    expected_revision: None,
                    text: "Synthetic signed input".into(),
                    attachments: vec![],
                    report_results: report,
                    attestation: None,
                    quotes: None,
                },
            )?;
            f.store
                .post_input_fixture(&f.identity, &f.network, body, index as i64 + 3)?;
            let mut earlier = job(
                SessionScope::Main,
                &format!("message:{id}"),
                1,
                TriggerKind::Human,
            );
            earlier.reply_to = id.clone();
            save_job(&f.store.connection, &earlier)?;
            expect(&f, &target, Provider::Codex, limits, expected)?;
            earlier.sequence = target.sequence;
            save_job(&f.store.connection, &earlier)?;
            expect(&f, &target, Provider::Codex, limits, None)?;
            earlier.sequence = 1;
            save_job(&f.store.connection, &earlier)?;

            let mut other_scope = target.clone();
            other_scope.scope = SessionScope::Task {
                work_id: "isolated".into(),
            };
            expect(&f, &other_scope, Provider::Codex, limits, None)?;
            let single = f
                .store
                .queued_workspace_input(&f.network, &id)?
                .context("single input")?;
            let all = f
                .store
                .workspace_queue(&f.network)?
                .into_iter()
                .find(|input| input.input.message_id == id)
                .context("full queue input")?;
            assert_eq!(single, all);
            assert!(
                f.store
                    .queued_workspace_input("wrong-network", &id)?
                    .is_none()
            );
            if intent == InputIntent::Defer {
                let command = crate::workspace::WorkspaceCommand::ControlInput {
                    message_id: id.clone(),
                    expected_event: single.control_event,
                    action: crate::workspace::InputControl::Release,
                };
                let body = f.identity.fixture_admin().attest(
                    &f.network,
                    crate::workspace::WORKSPACE_SCOPE,
                    EventBody::WorkspaceCommanded {
                        command_id: "release-input".into(),
                        command: command.clone(),
                        attestation: None,
                        cause: None,
                        acting_assignment: None,
                    },
                )?;
                f.store.apply_workspace_command(
                    &f.identity,
                    &f.network,
                    "release-input",
                    command,
                    body.attestation().cloned(),
                    None,
                    None,
                    10,
                )?;
                expect(
                    &f,
                    &target,
                    Provider::Codex,
                    limits,
                    Some(QueueHoldReason::EarlierInput),
                )?;
            }
        }
        Ok(())
    }

    #[test]
    fn hold_query_plans_use_scoped_and_active_indexes() -> Result<()> {
        let f = fixture()?;
        let plan = |sql: &str, values: &[&dyn rusqlite::ToSql]| -> Result<String> {
            Ok(f.store
                .connection
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
                .query_map(values, |row| row.get::<_, String>(3))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .join("\n"))
        };
        let details = plan(
            &format!("SELECT EXISTS({EARLIER_INPUTS})"),
            &[&f.network, &"c", &"main", &20i64],
        )?;
        assert!(details.contains("scheduler_jobs_hold"), "{details}");
        assert!(details.contains("sequence<?"), "{details}");
        let details = plan(
            "SELECT 1 FROM pending_checks WHERE conversation_id=?",
            &[&"c"],
        )?;
        assert!(details.contains("pending_checks_scope"), "{details}");
        let details = plan(
            "SELECT count(*) FROM (SELECT 1 FROM scheduler_sessions WHERE active IS NOT NULL LIMIT 4)",
            &[],
        )?;
        assert!(details.contains("scheduler_sessions_active"), "{details}");
        Ok(())
    }
}

#[cfg(test)]
#[path = "scheduler_context_tests.rs"]
mod context_tests;

#[cfg(test)]
mod db_row_codec_tests {
    use super::*;
    use vibeface_bridge::failure::FailureKind;

    fn job(state: JobState) -> SchedulerJob {
        SchedulerJob {
            conversation_id: "conversation".into(),
            scope: SessionScope::Task {
                work_id: "task".into(),
            },
            trigger: "message:input".into(),
            kind: TriggerKind::Human,
            sequence: 23,
            basis: [("device".into(), 19)].into(),
            reply_to: "input".into(),
            message_id: "reply".into(),
            runtime: Some(TurnRuntime {
                provider: Provider::Codex,
                model: Some("fixture-model".into()),
                reasoning_effort: None,
                generation: "generation".into(),
                session_generation: 7,
                delivery_id: "delivery".into(),
                stage: ProviderStage::ReadBack,
                execution: TurnExecution::Unknown,
                attempted_at_ms: 31,
                switched_from: None,
                switch_reason: Some(FailureKind::Unknown),
            }),
            tool_calls: true,
            pending_check: false,
            accepted_at_ms: 0,
            state,
        }
    }

    #[test]
    fn job_states_reopen_and_decode_reordered_columns() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vibeface-job-codec-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        let path = dir.join("node.sqlite3");
        let store = Store::open(&path)?;
        let attempt = ManagerAttempt {
            id: "attempt".into(),
            boot: "boot".into(),
            permission_version: 11,
        };
        let failure = ExecFailure {
            kind: FailureKind::Unknown,
            detail: "unproven result".into(),
        };
        let into = SteerTarget {
            provider: Provider::Codex,
            attempt_id: "host-attempt".into(),
            thread_id: "thread".into(),
            turn_id: "turn".into(),
        };
        let states = vec![
            JobState::Queued,
            JobState::Claimed {
                attempt: attempt.clone(),
            },
            JobState::Running {
                attempt: attempt.clone(),
            },
            JobState::Cancelling {
                attempt: attempt.clone(),
            },
            JobState::Reconciling {
                attempt: attempt.clone(),
                failure: failure.clone(),
            },
            JobState::Completed {
                attempt: attempt.clone(),
            },
            JobState::Failed {
                attempt: attempt.clone(),
                failure: failure.clone(),
            },
            JobState::Cancelled {
                attempt: None,
                evidence: String::new(),
            },
            JobState::Cancelled {
                attempt: Some(attempt.clone()),
                evidence: "cancelled".into(),
            },
            JobState::Interrupted { attempt, failure },
            JobState::Steering {
                into: into.clone(),
                receipt: None,
                uncertain: true,
                unread_since_ms: Some(17),
                running_since_ms: None,
            },
            JobState::Steered {
                into,
                outcome: SteerOutcome::Unknown,
                receipt: Some(SteerReceipt {
                    accepted_at_ms: 29,
                    actual_turn_id: Some("actual-turn".into()),
                }),
            },
        ];
        let mut expected = Vec::new();
        for (index, state) in states.into_iter().enumerate() {
            let mut value = job(state);
            value.trigger = format!("message:input-{index}");
            value.sequence = index as u64;
            value.pending_check = value.state.attempt().is_some();
            if index % 2 == 0 {
                value.runtime = None;
                value.tool_calls = false;
                value.scope = SessionScope::Main;
            }
            save_job(&store.connection, &value)?;
            expected.push(value);
        }
        store.connection.execute("INSERT INTO pending_checks(attempt_id,conversation_id,trigger,detail,created_at_ms) VALUES('attempt','conversation','message:input-1','check',0)", [])?;
        assert_eq!(query_jobs(&store.connection, "1", [])?, expected);
        drop(store);
        let store = Store::open(&path)?;
        assert_eq!(query_jobs(&store.connection, "1", [])?, expected);
        let mut query = store.connection.prepare("SELECT EXISTS(SELECT 1 FROM pending_checks p WHERE p.attempt_id=scheduler_jobs.attempt_id) AS pending_check,accepted_at_ms,scope,tool_calls,runtime,failure,detail,attempt_permission,attempt_boot,attempt_id,state,message_id,reply_to,basis,sequence,kind,trigger,conversation_id FROM scheduler_jobs ORDER BY sequence")?;
        let rows = query
            .query_map([], DbJobRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            rows.into_iter()
                .map(SchedulerJob::try_from)
                .collect::<Result<Vec<_>>>()?,
            expected
        );
        drop(query);
        drop(store);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn job_codec_rejects_missing_attempts_and_corrupt_state_data() -> Result<()> {
        let store = Store::open(":memory:")?;
        let attempt = ManagerAttempt {
            id: "attempt".into(),
            boot: "boot".into(),
            permission_version: 11,
        };
        let failure = ExecFailure {
            kind: FailureKind::Unknown,
            detail: "unproven".into(),
        };
        for state in [
            JobState::Claimed {
                attempt: attempt.clone(),
            },
            JobState::Running {
                attempt: attempt.clone(),
            },
            JobState::Cancelling {
                attempt: attempt.clone(),
            },
            JobState::Reconciling {
                attempt: attempt.clone(),
                failure: failure.clone(),
            },
            JobState::Completed {
                attempt: attempt.clone(),
            },
            JobState::Failed {
                attempt: attempt.clone(),
                failure: failure.clone(),
            },
            JobState::Interrupted { attempt, failure },
        ] {
            for column in ["attempt_id", "attempt_boot", "attempt_permission"] {
                save_job(&store.connection, &job(state.clone()))?;
                store
                    .connection
                    .execute(&format!("UPDATE scheduler_jobs SET {column}=NULL"), [])?;
                let error = query_jobs(&store.connection, "1", []).unwrap_err();
                assert!(
                    error.to_string().contains("scheduler job attempt missing"),
                    "{state:?}/{column}: {error}"
                );
            }
        }
        let failed = job(JobState::Failed {
            attempt: ManagerAttempt {
                id: "attempt".into(),
                boot: "boot".into(),
                permission_version: 11,
            },
            failure: ExecFailure {
                kind: FailureKind::Unknown,
                detail: "unproven".into(),
            },
        });
        for encoded in [None, Some("{"), Some("\"unknown\"")] {
            save_job(&store.connection, &failed)?;
            store
                .connection
                .execute("UPDATE scheduler_jobs SET failure=?", [encoded])?;
            assert!(query_jobs(&store.connection, "1", []).is_err());
        }
        save_job(&store.connection, &failed)?;
        // Failure detail is plain evidence and must not be parsed as JSON.
        store
            .connection
            .execute("UPDATE scheduler_jobs SET detail='{'", [])?;
        let loaded = query_jobs(&store.connection, "1", [])?;
        assert!(
            matches!(&loaded[0].state, JobState::Failed { failure, .. } if failure.detail == "{")
        );
        let cancelled = job(JobState::Cancelled {
            attempt: None,
            evidence: String::new(),
        });
        save_job(&store.connection, &cancelled)?;
        store
            .connection
            .execute("UPDATE scheduler_jobs SET detail=NULL", [])?;
        assert_eq!(
            load_job(&store.connection, "conversation", "message:input")?,
            Some(cancelled)
        );
        for (column, value) in [
            ("state", "unknown"),
            ("basis", "{"),
            ("runtime", "{"),
            ("kind", "\"unknown\""),
            ("scope", "unknown"),
        ] {
            save_job(&store.connection, &job(JobState::Queued))?;
            store
                .connection
                .execute(&format!("UPDATE scheduler_jobs SET {column}=?"), [value])?;
            assert!(query_jobs(&store.connection, "1", []).is_err(), "{column}");
        }
        save_job(&store.connection, &job(JobState::Queued))?;
        // Valid JSON with a different state must not pass the persisted steer-state check.
        store.connection.execute(
            r#"UPDATE scheduler_jobs SET state='steering',detail='{"state":"queued"}'"#,
            [],
        )?;
        assert!(query_jobs(&store.connection, "1", []).is_err());
        store
            .connection
            .execute("UPDATE scheduler_jobs SET detail='{}'", [])?;
        assert!(query_jobs(&store.connection, "1", []).is_err());
        Ok(())
    }
}
