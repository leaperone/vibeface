//! Local scheduling state is never reconstructed by importing shared conversation history.
//! A job is keyed by `(conversation, trigger)`, so retries and sync never add a second one.
use crate::{
    model::{Schedule, VersionVector, WorkOutcome},
    providers::Provider,
    work::Signal,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use vibeface_bridge::failure::{ExecFailure, FailureKind, ProviderStage};
pub use vibeface_protocol::workspace::TurnExecution;

pub const MAX_PENDING_JOBS: usize = 256;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    Human,
    /// The user's answer to a question this conversation asked; it changes no settings.
    Answer,
    WorkResult,
    /// A `task` work this Node accepted; its turn ends in `WorkFinished`, not a reply.
    AgentTask,
    WorkspaceTask,
    /// A due time of a schedule of this conversation: a routine, or a reminder.
    Schedule,
    /// Another bot's message to this one.
    BotMessage,
    /// A work this conversation dispatched asks its dispatcher something while it runs.
    WorkQuestion,
}

/// The source of a trigger, independent of the local session that owns its writer.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum AgentLane {
    Main,
    Task,
    ScheduleRoutine,
    BotMessage,
}

impl TriggerKind {
    pub const fn lane(self) -> AgentLane {
        match self {
            Self::Human | Self::Answer | Self::WorkResult | Self::WorkQuestion => AgentLane::Main,
            Self::AgentTask | Self::WorkspaceTask => AgentLane::Task,
            Self::Schedule => AgentLane::ScheduleRoutine,
            Self::BotMessage => AgentLane::BotMessage,
        }
    }

    /// Whether a turn of this kind takes one of the day's automatic turns; the user's own
    /// message and answer never do.
    pub const fn budgeted(self) -> bool {
        matches!(
            self,
            Self::WorkResult
                | Self::AgentTask
                | Self::WorkspaceTask
                | Self::Schedule
                | Self::BotMessage
                | Self::WorkQuestion
        )
    }
}

/// Why a queued job is waiting. This is projection metadata only. The durable job state and
/// existing `Unverified` handling remain the source of truth for execution.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QueueHoldReason {
    AttachmentPreparation,
    EarlierInput,
    ResourceConflict,
    ActiveTurn,
    SteeringSettlement,
    ProviderSerial,
    TaskLimit,
    MachineSlot,
    PendingCheck,
    BackendConfigPending,
    /// Preparing the session's next turn failed; it is tried again after a backoff.
    StartRetry,
    /// The day's automatic turns are used up; the job waits for the next UTC day.
    BudgetExhausted,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionScope {
    #[default]
    Main,
    WorkspaceTask {
        task_id: String,
    },
    Task {
        work_id: String,
    },
    Routine {
        trigger: String,
    },
}

impl SessionScope {
    pub fn storage_key(&self) -> String {
        match self {
            Self::Main => "main".into(),
            Self::WorkspaceTask { task_id } => format!("workspace_task:{task_id}"),
            Self::Task { work_id } => format!("task:{work_id}"),
            Self::Routine { trigger } => format!("routine:{trigger}"),
        }
    }

    pub fn from_storage_key(key: &str) -> anyhow::Result<Self> {
        if key == "main" {
            return Ok(Self::Main);
        }
        if let Some(task_id) = key.strip_prefix("workspace_task:") {
            vibeface_protocol::validate_id(task_id).map_err(anyhow::Error::msg)?;
            return Ok(Self::WorkspaceTask {
                task_id: task_id.into(),
            });
        }
        if let Some(work_id) = key.strip_prefix("task:") {
            vibeface_protocol::validate_id(work_id).map_err(anyhow::Error::msg)?;
            return Ok(Self::Task {
                work_id: work_id.into(),
            });
        }
        if let Some(trigger) = key.strip_prefix("routine:")
            && matches!(Trigger::decode(trigger), Ok(Trigger::Schedule { .. }))
        {
            return Ok(Self::Routine {
                trigger: trigger.into(),
            });
        }
        anyhow::bail!("invalid scheduler session scope")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct SessionKey {
    pub conversation_id: String,
    pub scope: SessionScope,
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub stable_fingerprint: String,
    pub runtime_fingerprint: String,
    pub provider: Provider,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TriggerTag {
    Message,
    Work,
    Task,
    Assignment,
    BotMessage,
    Schedule,
    WorkQuestion,
    Client,
}

impl TriggerTag {
    const ALL: [Self; 8] = [
        Self::Message,
        Self::Work,
        Self::Task,
        Self::Assignment,
        Self::BotMessage,
        Self::Schedule,
        Self::WorkQuestion,
        Self::Client,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Work => "work",
            Self::Task => "task",
            Self::Assignment => "assignment",
            Self::BotMessage => "bot_message",
            Self::Schedule => "schedule",
            Self::WorkQuestion => "work_question",
            Self::Client => "client",
        }
    }

    fn from_prefix(prefix: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tag| tag.name() == prefix)
    }

    pub(crate) fn allows_peer_delivery(self) -> bool {
        matches!(
            self,
            Self::Message
                | Self::Work
                | Self::Assignment
                | Self::BotMessage
                | Self::WorkQuestion
                | Self::Client
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trigger<'a> {
    Message(&'a str),
    Work(&'a str),
    Task(&'a str),
    Assignment(&'a str),
    BotMessage(&'a str),
    Schedule {
        id: &'a str,
        slot_ms: i64,
    },
    /// The ID of a question a dispatched work asked; see `WorkQuestion::id`.
    WorkQuestion(&'a str),
    /// A direct client/MCP dispatch keyed by its `call_ref`.
    Client(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TriggerError {
    UnknownTag,
    InvalidId(TriggerTag, String),
    InvalidSchedule,
}

impl<'a> Trigger<'a> {
    pub(crate) fn tag_of(key: &str) -> Option<TriggerTag> {
        let prefix = key.split_once(':')?.0;
        TriggerTag::from_prefix(prefix)
    }

    pub(crate) fn decode(key: &'a str) -> Result<Self, TriggerError> {
        let (prefix, value) = key.split_once(':').ok_or(TriggerError::UnknownTag)?;
        let tag = TriggerTag::from_prefix(prefix).ok_or(TriggerError::UnknownTag)?;
        let id = || -> Result<&str, TriggerError> {
            vibeface_protocol::validate_id(value)
                .map_err(|error| TriggerError::InvalidId(tag, error))?;
            Ok(value)
        };
        Ok(match tag {
            TriggerTag::Message => Self::Message(id()?),
            TriggerTag::Work => Self::Work(id()?),
            TriggerTag::Task => Self::Task(id()?),
            TriggerTag::Assignment => Self::Assignment(id()?),
            TriggerTag::BotMessage => Self::BotMessage(id()?),
            TriggerTag::WorkQuestion => Self::WorkQuestion(id()?),
            TriggerTag::Client => Self::Client(id()?),
            TriggerTag::Schedule => {
                let (id, slot) = value.split_once(':').ok_or(TriggerError::InvalidSchedule)?;
                vibeface_protocol::validate_id(id).map_err(|_| TriggerError::InvalidSchedule)?;
                let slot_ms: i64 = slot.parse().map_err(|_| TriggerError::InvalidSchedule)?;
                if slot_ms < 0 || slot_ms.to_string() != slot {
                    return Err(TriggerError::InvalidSchedule);
                }
                Self::Schedule { id, slot_ms }
            }
        })
    }

    fn subject(self) -> (TriggerTag, &'a str) {
        match self {
            Self::Message(id) => (TriggerTag::Message, id),
            Self::Work(id) => (TriggerTag::Work, id),
            Self::Task(id) => (TriggerTag::Task, id),
            Self::Assignment(id) => (TriggerTag::Assignment, id),
            Self::BotMessage(id) => (TriggerTag::BotMessage, id),
            Self::Schedule { id, .. } => (TriggerTag::Schedule, id),
            Self::WorkQuestion(id) => (TriggerTag::WorkQuestion, id),
            Self::Client(id) => (TriggerTag::Client, id),
        }
    }

    pub(crate) fn tag(self) -> TriggerTag {
        self.subject().0
    }
}

impl std::fmt::Display for Trigger<'_> {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (tag, id) = self.subject();
        write!(output, "{}:{id}", tag.name())?;
        if let Self::Schedule { slot_ms, .. } = self {
            write!(output, ":{slot_ms}")?;
        }
        Ok(())
    }
}

pub fn message_trigger(message_id: &str) -> String {
    Trigger::Message(message_id).to_string()
}

pub fn work_trigger(work_id: &str) -> String {
    Trigger::Work(work_id).to_string()
}

pub fn task_trigger(work_id: &str) -> String {
    Trigger::Task(work_id).to_string()
}

/// The trigger for a workspace assignment.
pub fn assignment_trigger(assignment_id: &str) -> String {
    Trigger::Assignment(assignment_id).to_string()
}

/// The trigger for a direct client or MCP dispatch.
pub fn client_trigger(call_ref: &str) -> String {
    Trigger::Client(call_ref).to_string()
}

/// What an agent task's coordination job did that its work must follow.
pub(crate) enum TaskJobChange<'a> {
    /// The turn ended, or was cancelled before it started; the reply is the result.
    Ended {
        outcome: &'a JobOutcome,
        text: &'a str,
    },
}

/// The one place an agent task's job state reaches its work: the work and the signal a change
/// of job `trigger` implies, or `None` when the job runs no agent task.
pub(crate) fn task_work_signal<'a>(
    trigger: &'a str,
    change: TaskJobChange,
) -> Option<(&'a str, Signal)> {
    let Trigger::Task(work_id) = Trigger::decode(trigger).ok()? else {
        return None;
    };
    let signal = match change {
        TaskJobChange::Ended { outcome, text } => {
            let (outcome, reason, failure) = match outcome {
                JobOutcome::Completed | JobOutcome::NoChange => {
                    (WorkOutcome::Completed, None, None)
                }
                JobOutcome::Failed(failure) => (
                    WorkOutcome::Failed,
                    Some(failure.detail.clone()),
                    Some(failure.kind),
                ),
                JobOutcome::Cancelled(evidence) => {
                    (WorkOutcome::Interrupted, Some(evidence.clone()), None)
                }
                JobOutcome::Interrupted {
                    failure,
                    process_unconfirmed,
                } => (
                    if *process_unconfirmed {
                        WorkOutcome::Unverified
                    } else {
                        WorkOutcome::Interrupted
                    },
                    Some(failure.detail.clone()),
                    Some(failure.kind),
                ),
            };
            Signal::Concluded {
                outcome,
                text: text.into(),
                reason,
                failure,
            }
        }
    };
    Some((work_id, signal))
}

/// A message another bot wrote to this conversation.
pub fn bot_message_trigger(message_id: &str) -> String {
    Trigger::BotMessage(message_id).to_string()
}

/// A question a dispatched work asked the bot that dispatched it.
pub fn work_question_trigger(question_id: &str) -> String {
    Trigger::WorkQuestion(question_id).to_string()
}

/// The schedule IDs of the Node's health reminders; a bot's own schedules start `schedule-`.
pub(crate) const HEALTH_SCHEDULE_PREFIX: &str = "health-";

/// Whether a health reminder started the turn of `trigger`; such a turn dispatches no work.
pub(crate) fn health_turn(trigger: &str) -> bool {
    matches!(Trigger::decode(trigger),
        Ok(Trigger::Schedule { id, .. })
            if id.starts_with(HEALTH_SCHEDULE_PREFIX))
}

/// One due time of a schedule. It also keys the job and is the reply's `in_reply_to`.
pub fn schedule_trigger(schedule_id: &str, slot_ms: i64) -> String {
    Trigger::Schedule {
        id: schedule_id,
        slot_ms,
    }
    .to_string()
}

/// `(schedule_id, slot_ms)` of a schedule trigger in its single canonical spelling.
pub fn parse_schedule_trigger(trigger: &str) -> Option<(&str, i64)> {
    match Trigger::decode(trigger).ok()? {
        Trigger::Schedule { id, slot_ms } => Some((id, slot_ms)),
        _ => None,
    }
}

/// The newest due time at or before `now`; earlier missed times are never run. A one-shot
/// schedule has a single time.
pub fn latest_slot(schedule: &Schedule, now: i64) -> Option<i64> {
    let since = now
        .checked_sub(schedule.first_run_at_ms)
        .filter(|since| *since >= 0)?;
    let Some(every) = schedule.every_minutes else {
        return Some(schedule.first_run_at_ms);
    };
    let interval = i64::from(every.max(1)) * 60_000;
    Some(schedule.first_run_at_ms + since / interval * interval)
}

/// The first due time at or after `now`; `None` while paused or once a one-shot time passed.
pub fn next_run(schedule: &Schedule, now: i64) -> Option<i64> {
    if !schedule.enabled {
        return None;
    }
    let Some(latest) = latest_slot(schedule, now) else {
        return Some(schedule.first_run_at_ms);
    };
    if latest == now {
        return Some(latest);
    }
    let every = schedule.every_minutes?;
    Some(latest.saturating_add(i64::from(every) * 60_000))
}

/// Whether the schedule still has a time ahead: repeating, or a one-shot not yet due. Only these
/// count toward a bot's limit, show in lists and reach the prompt.
pub fn ahead(schedule: &Schedule, now: i64) -> bool {
    schedule.every_minutes.is_some() || schedule.first_run_at_ms >= now
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagerAttempt {
    pub id: String,
    pub boot: String,
    pub permission_version: u64,
}

/// The running turn a user message was steered into, and the provider running it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SteerTarget {
    pub provider: Provider,
    /// The attempt of the reply the message joined.
    pub attempt_id: String,
    pub thread_id: String,
    pub turn_id: String,
}

/// What a bot is doing on the device that schedules it, for its avatar in the bot list.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Busy {
    /// A message waits for delivery, in the queue, or claimed with no reply started yet.
    Thinking,
    /// A reply is running or being stopped.
    Replying,
}

/// How the reply a message joined ended.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SteerOutcome {
    /// The turn holding the message completed.
    Answered,
    /// The message is in a turn that stopped, failed or was interrupted.
    Unfinished,
    /// The original thread could not prove the input's outcome, still showed its turn running
    /// past the readback window, or the user stopped an unacknowledged input after its host ended.
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SteerReceipt {
    pub accepted_at_ms: i64,
    pub actual_turn_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobState {
    Queued,
    /// One registered native submission, with acceptance saved separately from its result.
    /// An uncertain submission is read back; only explicit NotArrived permits requeue.
    Steering {
        into: SteerTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<SteerReceipt>,
        #[serde(default)]
        uncertain: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unread_since_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        running_since_ms: Option<i64>,
    },
    /// Joined the reply `into`; it gets no reply of its own.
    Steered {
        into: SteerTarget,
        outcome: SteerOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<SteerReceipt>,
    },
    Claimed {
        attempt: ManagerAttempt,
    },
    Running {
        attempt: ManagerAttempt,
    },
    Cancelling {
        attempt: ManagerAttempt,
    },
    Reconciling {
        attempt: ManagerAttempt,
        failure: ExecFailure,
    },
    Completed {
        attempt: ManagerAttempt,
    },
    Failed {
        attempt: ManagerAttempt,
        failure: ExecFailure,
    },
    Cancelled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<ManagerAttempt>,
        evidence: String,
    },
    Interrupted {
        attempt: ManagerAttempt,
        failure: ExecFailure,
    },
}

impl JobState {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Steering { .. } => "steering",
            Self::Steered { .. } => "steered",
            Self::Claimed { .. } => "claimed",
            Self::Running { .. } => "running",
            Self::Cancelling { .. } => "cancelling",
            Self::Reconciling { .. } => "reconciling",
            Self::Completed { .. } => "completed",
            Self::Failed { .. } => "failed",
            Self::Cancelled { .. } => "cancelled",
            Self::Interrupted { .. } => "interrupted",
        }
    }
    pub fn attempt(&self) -> Option<&ManagerAttempt> {
        match self {
            Self::Queued | Self::Steering { .. } | Self::Steered { .. } => None,
            Self::Cancelled { attempt, .. } => attempt.as_ref(),
            Self::Claimed { attempt }
            | Self::Running { attempt }
            | Self::Cancelling { attempt }
            | Self::Reconciling { attempt, .. }
            | Self::Completed { attempt }
            | Self::Failed { attempt, .. }
            | Self::Interrupted { attempt, .. } => Some(attempt),
        }
    }
    pub fn terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed { .. }
                | Self::Steered { .. }
                | Self::Failed { .. }
                | Self::Cancelled { .. }
                | Self::Interrupted { .. }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeSelection {
    pub provider: Provider,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
}

/// Safe submitted configuration and execution evidence. Native identifiers and credentials stay local.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TurnRuntime {
    pub provider: Provider,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub generation: String,
    pub session_generation: u64,
    pub delivery_id: String,
    pub stage: ProviderStage,
    pub execution: TurnExecution,
    pub attempted_at_ms: i64,
    pub switched_from: Option<RuntimeSelection>,
    pub switch_reason: Option<FailureKind>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchedulerJob {
    pub conversation_id: String,
    pub scope: SessionScope,
    /// `message:<message_id>`, `work:<work_id>`, `task:<work_id>`, `assignment:<assignment_id>`,
    /// `bot_message:<message_id>` or `schedule:<schedule_id>:<slot_ms>`.
    pub trigger: String,
    pub kind: TriggerKind,
    pub sequence: u64,
    /// The fixed prompt basis. Accepted later inputs keep separate source and receipt records.
    pub basis: VersionVector,
    /// The user message this turn ultimately answers, an agent task's own work ID, a peer
    /// message, or a schedule run's trigger.
    pub reply_to: String,
    /// The bot reply's message ID, fixed at admission so retries reuse it.
    pub message_id: String,
    pub runtime: Option<TurnRuntime>,
    #[serde(skip)]
    pub pending_check: bool,
    #[serde(skip)]
    pub tool_calls: bool,
    /// When this Node accepted the job, later than every job then queued. `sequence` counts
    /// within one session only, so this is what orders sessions against each other.
    #[serde(skip)]
    pub accepted_at_ms: i64,
    #[serde(flatten)]
    pub state: JobState,
}

impl SchedulerJob {
    pub fn retryable(&self) -> bool {
        matches!(&self.state, JobState::Failed { failure, .. }
            if !matches!(failure.kind, FailureKind::Restarted | FailureKind::Lost | FailureKind::Unknown))
            && self
                .runtime
                .as_ref()
                .is_some_and(|runtime| runtime.execution == TurnExecution::NotStarted)
            && !self.pending_check
            && !self.tool_calls
    }

    pub fn session_scope(&self) -> SessionScope {
        self.scope.clone()
    }

    pub fn tool_kind(&self) -> TriggerKind {
        match self.scope {
            SessionScope::WorkspaceTask { .. } | SessionScope::Task { .. } => {
                TriggerKind::AgentTask
            }
            SessionScope::Routine { .. } => TriggerKind::Schedule,
            SessionScope::Main => self.kind,
        }
    }

    pub fn session_key(&self) -> SessionKey {
        SessionKey {
            conversation_id: self.conversation_id.clone(),
            scope: self.session_scope(),
        }
    }

    /// Whether the job yields to people's messages, answers and workspace tasks.
    fn background(&self) -> bool {
        !matches!(
            self.kind,
            TriggerKind::Human | TriggerKind::Answer | TriggerKind::WorkspaceTask
        )
    }

    pub fn receipt(&self, network: &str) -> AdmissionReceipt {
        AdmissionReceipt {
            network_id: network.into(),
            conversation_id: self.conversation_id.clone(),
            trigger: self.trigger.clone(),
            state: self.state.name().into(),
        }
    }
}

/// Sorts jobs into the order they may start: people's input before background triggers, then
/// the session whose job has waited longest, then `sequence` within a session.
pub fn order_queue(jobs: &mut [SchedulerJob]) {
    let mut waiting = BTreeMap::new();
    for job in jobs.iter() {
        let accepted = waiting
            .entry((job.background(), job.session_key()))
            .or_insert(job.accepted_at_ms);
        *accepted = job.accepted_at_ms.min(*accepted);
    }
    jobs.sort_by_cached_key(|job| {
        let session = (job.background(), job.session_key());
        let accepted = waiting[&session];
        (
            session.0,
            accepted,
            session.1,
            job.sequence,
            job.trigger.clone(),
        )
    });
}

/// How many times in a row a session's preparation may fail before its job ends failed.
pub const START_ATTEMPTS: u32 = 6;
/// How long after acceptance a job may wait on a provider launch change without counting its
/// failed starts; past it, a launch that never frees up ends the job like any failed start.
pub const LAUNCH_WAIT_MS: i64 = 30 * 60_000;

/// The wait after the `failures`-th failed preparation in a row: 10 s doubling to 5 min.
pub fn start_retry_delay_ms(failures: u32) -> i64 {
    (10_000_i64 << failures.saturating_sub(1).min(5)).min(300_000)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AdmissionReceipt {
    pub network_id: String,
    pub conversation_id: String,
    pub trigger: String,
    pub state: String,
}

/// A user message or work result for the conversation's owner, kept until the owner returns a
/// receipt for its trigger. The owner is read at delivery time, so a switch redirects it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboxEntry {
    pub conversation_id: String,
    pub trigger: String,
}

impl OutboxEntry {
    pub fn receipt(&self, network: &str) -> AdmissionReceipt {
        AdmissionReceipt {
            network_id: network.into(),
            conversation_id: self.conversation_id.clone(),
            trigger: self.trigger.clone(),
            state: "pending_delivery".into(),
        }
    }
}

/// A queued user message that can join the running reply `into`.
#[derive(Debug, Clone)]
pub struct SteerCandidate {
    pub conversation_id: String,
    pub scope: SessionScope,
    pub trigger: String,
    pub message_id: String,
    pub text: String,
    pub attachments: Vec<crate::model::Attachment>,
    /// The message this one quotes, as a turn's history shows it.
    pub quoted: Option<serde_json::Value>,
    pub source_event: crate::model::HashedEvent,
    pub into: SteerTarget,
}

#[derive(Debug, Clone)]
pub struct ClaimedJob {
    pub job: SchedulerJob,
    pub previous_native_id: Option<String>,
    /// The tool token the resumed native session's Shell already carries.
    pub previous_token: Option<String>,
    /// What the resumed native session has already seen; the prompt carries only the rest.
    pub covers: Option<VersionVector>,
    /// The bot and works the resumed native session was last shown; empty with no `covers`.
    pub shown: Shown,
    /// Set when the resumed native session sat parked while another one answered: only this
    /// Node's replies within this basis are its own, the later ones it has not seen.
    pub parked_at: Option<VersionVector>,
    pub session_generation: u64,
    pub handoff_revision: u64,
    pub handoff_source: VersionVector,
    pub previous_runtime: Option<RuntimeSelection>,
    /// Why a previously cached native session could not be reused for this claim.
    pub invalidation: Option<SessionInvalidation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SessionInvalidation {
    pub source_basis: VersionVector,
    pub old_stable_fingerprint: Option<String>,
    pub new_stable_fingerprint: String,
    pub old_runtime_fingerprint: Option<String>,
    pub new_runtime_fingerprint: String,
    pub source_provider: Option<Provider>,
    pub target_provider: Provider,
    pub reason: String,
    pub generation: u64,
    pub handoff_revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SessionLineage {
    pub source_basis: VersionVector,
    pub generation: u64,
    pub stable_fingerprint: String,
    pub runtime_fingerprint: String,
    pub provider: Provider,
    pub reason: String,
    pub handoff_revision: String,
}

/// Digests of the bot and of each work a Codex thread was last shown, kept on this Node with
/// the session, so a resumed turn sends only what changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    pub bot: Option<String>,
    pub works: BTreeMap<String, String>,
    /// Digests of the bounded memory rows actually delivered to this native session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<BTreeMap<String, String>>,
    /// Digests of the bounded session progress summaries delivered to this native session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_digests: Option<BTreeMap<String, String>>,
    /// Digests of the host-recorded work journal rows delivered to this native session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_journal: Option<BTreeMap<String, String>>,
    /// The last dynamic Context digest sent on this local native session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<String>,
    /// Memory changes waiting for this attempt to complete.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub staged_memories: BTreeMap<String, StagedMemory>,
    #[serde(default)]
    pub session_generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_lineage: Vec<SessionLineage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextProjection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory_conflicts: Vec<MemoryConflict>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContextStage {
    Compiled,
    Started,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
    Unknown,
}

/// Bounded source references and delivery facts without the prompt, transcript or credentials.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContextProjection {
    #[serde(default)]
    pub network_id: String,
    #[serde(default)]
    pub scope: SessionScope,
    pub attempt_id: String,
    pub provider: Provider,
    pub stable_fingerprint: String,
    pub dynamic_fingerprint: String,
    pub session_generation: u64,
    pub coverage: crate::agent_context::ContextCoverage,
    pub stable_bytes: usize,
    pub dynamic_bytes: usize,
    pub invalidation_reason: Option<String>,
    pub stage: ContextStage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_status: Option<SessionStatusProjection>,
    #[serde(default)]
    pub sources: Vec<Value>,
    #[serde(default)]
    pub sources_omitted: usize,
    #[serde(default)]
    pub inputs: Vec<Value>,
    #[serde(default)]
    pub inputs_omitted: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusProjection {
    pub resumable: bool,
    pub pending_generation: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryConflict {
    pub call_ref: String,
    pub memory_id: String,
    pub expected_epoch: u32,
    pub actual_epoch: u32,
    pub expected_revision: String,
    pub actual_revision: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StagedMemory {
    pub call_ref: String,
    pub memory_id: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub base: crate::model::MemoryBase,
    pub origin: crate::model::AutomaticMemoryOrigin,
    pub essential: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum JobOutcome {
    Completed,
    /// A routine completed without a user-visible result. The scheduler records completion but
    /// deliberately does not publish an empty chat reply.
    NoChange,
    Failed(ExecFailure),
    Cancelled(String),
    /// `process_unconfirmed` records a pending check for the SDK process in the same transaction.
    Interrupted {
        failure: ExecFailure,
        process_unconfirmed: bool,
    },
}

impl JobOutcome {
    pub(crate) fn completed_for(job: &SchedulerJob, text: &str) -> Self {
        if job.kind == TriggerKind::Schedule
            && matches!(job.scope, SessionScope::Routine { .. })
            && routine_no_change(text)
        {
            Self::NoChange
        } else {
            Self::Completed
        }
    }
}

pub(crate) const ROUTINE_NO_CHANGE: &str = r#"{"routine_result":"no_change"}"#;

/// A whole, explicit result; blanks, mixed prose and unknown fields never mean no change.
pub(crate) fn routine_no_change(text: &str) -> bool {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ResultSignal {
        routine_result: NoChange,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum NoChange {
        NoChange,
    }
    if text == ROUTINE_NO_CHANGE {
        return true;
    }
    serde_json::from_str::<ResultSignal>(text)
        .is_ok_and(|signal| matches!(signal.routine_result, NoChange::NoChange))
}

#[derive(Debug, Clone)]
pub(crate) struct SchedulerSession {
    pub conversation_id: String,
    pub scope: SessionScope,
    pub next_sequence: u64,
    pub active: Option<String>,
    /// The SDK's own session, cached for this conversation on this Node only. `covers` is the
    /// basis it has seen and `owner_epoch` the ownership it was built under.
    pub native_id: Option<String>,
    /// The tool token set in the native session's Shell when it was created. A Codex thread
    /// keeps the environment it was loaded with, so every turn of it presents this token.
    pub native_token: Option<String>,
    pub covers: VersionVector,
    /// Moves with `covers`: what the native session's turns were shown of the bot and works.
    pub shown: Shown,
    /// The basis at which the native session was parked before it came back; see
    /// `ClaimedJob::parked_at`. It stops mattering once `covers` includes it.
    pub parked_at: Option<VersionVector>,
    pub owner_epoch: u64,
    pub stable_fingerprint: Option<String>,
    pub runtime_fingerprint: Option<String>,
    pub provider: Option<Provider>,
    pub sdk_config: Option<String>,
    pub permission_version: u64,
    pub session_generation: u64,
    pub handoff_revision: u64,
    pub handoff_source: VersionVector,
}

impl SchedulerSession {
    pub fn in_scope(conversation: &str, scope: SessionScope) -> Self {
        Self {
            conversation_id: conversation.into(),
            scope,
            next_sequence: 1,
            active: None,
            native_id: None,
            native_token: None,
            covers: VersionVector::new(),
            shown: Shown::default(),
            parked_at: None,
            owner_epoch: 0,
            stable_fingerprint: None,
            runtime_fingerprint: None,
            provider: None,
            sdk_config: None,
            permission_version: 1,
            session_generation: 0,
            handoff_revision: 0,
            handoff_source: VersionVector::new(),
        }
    }
}

/// A coordination turn whose result is unknown. Provider history can settle its outcome;
/// process exit alone cannot, so unavailable history leaves the check for the user.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingCheck {
    pub check_id: String,
    pub conversation_id: String,
    pub trigger: String,
    pub attempt_id: String,
    pub detail: String,
    pub process_groups: Vec<u32>,
    pub codex_turn: Option<ReplyTurn>,
    pub created_at_ms: i64,
}

/// Where a reply ran on an App Server: `server` as `CodexTarget::server` names it, the thread,
/// and the turn once it is known.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReplyTurn {
    pub server: String,
    pub thread: String,
    pub turn: Option<String>,
}

impl PendingCheck {
    pub fn id(attempt_id: &str) -> String {
        format!("manager:{attempt_id}")
    }
}

#[cfg(test)]
mod lane_tests {
    use super::*;

    #[test]
    fn trigger_keys_round_trip_in_their_canonical_spelling() {
        for (key, value) in [
            ("message:ID_1.foo", Trigger::Message("ID_1.foo")),
            ("work:ID_1.foo", Trigger::Work("ID_1.foo")),
            ("task:ID_1.foo", Trigger::Task("ID_1.foo")),
            ("assignment:ID_1.foo", Trigger::Assignment("ID_1.foo")),
            ("bot_message:ID_1.foo", Trigger::BotMessage("ID_1.foo")),
            ("work_question:ID_1.foo", Trigger::WorkQuestion("ID_1.foo")),
            (
                "schedule:ID_1.foo:0",
                Trigger::Schedule {
                    id: "ID_1.foo",
                    slot_ms: 0,
                },
            ),
            (
                "schedule:s:9223372036854775807",
                Trigger::Schedule {
                    id: "s",
                    slot_ms: i64::MAX,
                },
            ),
        ] {
            assert_eq!(Trigger::decode(key), Ok(value));
            assert_eq!(value.to_string(), key);
        }
        for invalid in [
            "message",
            "other:m",
            "message:",
            "message:a:b",
            "message:中文",
            "schedule:s",
            "schedule::1",
            "schedule:s:01",
            "schedule:s:-1",
            "schedule:s:-0",
            "schedule:s:+1",
            "schedule:s:9223372036854775808",
            "schedule:s:1:2",
        ] {
            assert!(Trigger::decode(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn recognized_tags_survive_malformed_subjects() {
        assert_eq!(Trigger::tag_of("assignment:"), Some(TriggerTag::Assignment));
        assert_eq!(
            Trigger::tag_of("assignment:a:b"),
            Some(TriggerTag::Assignment)
        );
        assert_eq!(Trigger::tag_of("schedule:s:-1"), Some(TriggerTag::Schedule));
        assert!(Trigger::decode("assignment:").is_err());
        assert!(Trigger::decode("assignment:a:b").is_err());
        assert!(Trigger::decode("schedule:s:-1").is_err());
    }

    #[test]
    fn workspace_tasks_round_trip_without_aliasing_raw_work_or_other_scopes() -> anyhow::Result<()>
    {
        let scopes = [
            SessionScope::Main,
            SessionScope::WorkspaceTask {
                task_id: "a".into(),
            },
            SessionScope::WorkspaceTask {
                task_id: "b".into(),
            },
            SessionScope::Task {
                work_id: "a".into(),
            },
            SessionScope::Routine {
                trigger: schedule_trigger("schedule", 1),
            },
        ];
        let keys = scopes
            .iter()
            .map(SessionScope::storage_key)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(keys.len(), 5);
        for scope in scopes {
            assert_eq!(SessionScope::from_storage_key(&scope.storage_key())?, scope);
        }
        assert!(SessionScope::from_storage_key("workspace_task:../a").is_err());
        Ok(())
    }

    #[test]
    fn trigger_kinds_have_stable_lanes() {
        assert_eq!(TriggerKind::Human.lane(), AgentLane::Main);
        assert_eq!(TriggerKind::Answer.lane(), AgentLane::Main);
        assert_eq!(TriggerKind::WorkResult.lane(), AgentLane::Main);
        assert_eq!(TriggerKind::AgentTask.lane(), AgentLane::Task);
        assert_eq!(TriggerKind::Schedule.lane(), AgentLane::ScheduleRoutine);
        assert_eq!(TriggerKind::BotMessage.lane(), AgentLane::BotMessage);
        assert_eq!(TriggerKind::WorkQuestion.lane(), AgentLane::Main);
        assert_eq!(
            serde_json::to_value(TriggerKind::WorkQuestion).unwrap(),
            "work_question"
        );
    }
}
