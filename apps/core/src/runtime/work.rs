//! Drives the work state machine from what the providers report and read back. Provider signals
//! go through `Store::apply_work_signal`, so the journal, the DAG and the UI agree.
use super::agent_tools::ExecutionProviderRequest;
use super::execution_directory::{CanonicalExecutionPath, DirectoryAuthorizationError};
use super::*;
use crate::clock::now_ms;
use crate::scheduling::task_trigger;
use crate::store::admission::{AdmissionRejected, authorize_peer_node_from};
use crate::work::{
    Dispatch, DispatchState, Probe, RequestedWorkKind, Signal, StopRequest, WorkAdmission,
    WorkRecord, WorkRequest, WorkSpec, WorkState,
};
use serde::Deserialize;
use vibeface_bridge::{
    codex::{ExecEvent, StartReport},
    failure::{ExecFailure, FailureKind},
};

/// An interrupt the App Server took is checked against the turn once this passes without its end.
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(30);
/// A stop not confirmed by then shows as still trying; it is retried until its work ends.
pub(super) const STOP_DELIVERY_TIMEOUT: Duration = Duration::from_secs(30);
/// Reconciliation reads the turn of each running or unverified work this often, so an end the
/// event stream missed is still recorded.
const LIVE_PROBE_MS: i64 = 60_000;
/// The user waits this long for the first stop attempt; a stop is idempotent, so retries are safe.
const STOP_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
/// Retries of a held stop start this far apart and double up to `STOP_RETRY_MAX_MS`.
const STOP_RETRY_MS: i64 = 3_000;
const STOP_RETRY_MAX_MS: i64 = 60_000;

pub(super) fn live(record: &WorkRecord) -> bool {
    !matches!(
        record.state,
        WorkState::Finished { .. } | WorkState::Unverified { probe: false, .. }
    )
}

/// Whether the work's turn runs on an explicitly configured System App Server.
fn on_app_server(node: &Runtime, record: &WorkRecord) -> bool {
    node.codex_uses_app_server() && record.kind == WorkKind::Agent(Provider::Codex)
}

struct WorkDispatchSettings {
    identity: LocalIdentity,
    data_dir: PathBuf,
    roots: Vec<PathBuf>,
    manager: Option<config::ManagerSettings>,
    providers: crate::providers::Providers,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DispatchWorkParams {
    pub conversation_id: String,
    pub call_ref: String,
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub target_node: Option<String>,
    #[serde(default)]
    pub agent: Option<Provider>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub continues: Option<String>,
    #[serde(default)]
    pub thread: Option<String>,
    #[serde(default)]
    pub isolation: Option<String>,
}

impl Runtime {
    pub(super) async fn signal_work(
        self: &Arc<Self>,
        network: &str,
        work_id: &str,
        signal: Signal,
    ) -> Result<WorkRecord> {
        let quiet = matches!(signal, Signal::Text(_) | Signal::Progress { .. });
        let identity = self.identity.clone();
        let call_network = network.to_owned();
        let call_work = work_id.to_owned();
        let (before, (record, receipt)) = self
            .store
            .call("work.signal", move |store| {
                let before = if quiet {
                    None
                } else {
                    store
                        .work_record(&call_work)?
                        .map(|record| record.state.name())
                };
                let applied = store.apply_work_signal(
                    &identity,
                    &call_network,
                    &call_work,
                    signal,
                    now_ms(),
                )?;
                Ok((before, applied))
            })
            .await?;
        // A probe that finds the turn where it was changes nothing; only a new state is logged.
        if !quiet && before != Some(record.state.name()) {
            let thread_id = record.state.thread();
            let (conversation_id, state) = (record.conversation.as_str(), record.state.name());
            match &record.state {
                WorkState::Finished {
                    outcome: crate::model::WorkOutcome::Completed,
                } => tracing::info!(
                    event = "work.state",
                    conversation_id,
                    work_id,
                    thread_id,
                    state,
                    outcome = "completed",
                    "work finished"
                ),
                WorkState::Finished { outcome } => {
                    tracing::warn!(event = "work.state", conversation_id, work_id, thread_id, state, outcome = ?outcome, "work finished {outcome:?}")
                }
                WorkState::Unverified { evidence, .. } => tracing::warn!(
                    event = "work.state",
                    conversation_id,
                    work_id,
                    thread_id,
                    state,
                    evidence,
                    "work result unverified"
                ),
                _ => tracing::info!(
                    event = "work.state",
                    conversation_id,
                    work_id,
                    thread_id,
                    state,
                    "work {state}"
                ),
            }
        }
        if !quiet && record.state.finished() && on_app_server(self, &record) {
            self.codex.release_work(work_id);
        }
        if !quiet && record.state.finished() && record.kind == WorkKind::Agent(Provider::Opencode) {
            self.opencode.release_work(work_id);
        }
        if !quiet
            && matches!(
                record.state,
                WorkState::Finished { .. } | WorkState::Unverified { .. }
            )
        {
            self.revoke_work_access(work_id).await;
        }
        if !quiet && !live(&record) {
            self.drop_stop(work_id).await?;
        }
        self.publish_changed(network, &record.conversation, Changed::Work(work_id));
        if !quiet || !record.progress.is_empty() {
            self.record_work_digest(network, &record).await;
        }
        if receipt.is_some() {
            self.wake_scheduler()?;
        }
        // A held stop reaches a turn as soon as it is known to run, as when it binds.
        if !quiet
            && matches!(record.state, WorkState::Running { .. })
            && self.waiting_stop(work_id).await?
            && self.stop_attempt_due(work_id)
        {
            match Box::pin(self.interrupt_turn(network, &record)).await {
                Ok(stopped) => return Ok(stopped),
                Err(error) => {
                    tracing::warn!(event = "work.stop_pending", %error, work_id, "stop waits for the next reconcile")
                }
            }
        }
        // Only a state change can change which threads stay subscribed.
        if !quiet {
            self.observe_live_threads().await;
        }
        Ok(record)
    }

    /// Leaves a work accepted until the writer using its directory ends. It reserved nothing,
    /// so it holds nothing another work could wait for; `args` are what its start takes later.
    pub(super) async fn hold_work_start(
        self: &Arc<Self>,
        network: &str,
        work: &WorkSpec,
        args: &Value,
    ) -> Result<()> {
        let identity = self.identity.clone();
        let (call_network, work_id) = (network.to_owned(), work.work_id.clone());
        let args = json!({"effort":args["effort"],"images":args["images"]});
        self.store
            .call("work.hold_start", move |store| {
                store.hold_work_start(&identity, &call_network, &work_id, &args, now_ms())
            })
            .await?;
        tracing::info!(
            event = "work.waiting",
            conversation_id = work.conversation,
            work_id = work.work_id,
            "work waits for its directory"
        );
        self.publish_changed(network, &work.conversation, Changed::Work(&work.work_id));
        Ok(())
    }

    /// Ends a work the user stopped while it waited for its directory: nothing of it ran.
    pub(super) async fn end_stopped_wait(
        self: &Arc<Self>,
        network: &str,
        work_id: &str,
    ) -> Result<bool> {
        let call_work = work_id.to_owned();
        let waits = self
            .store
            .call("work.waits", move |store| store.work_waits(&call_work))
            .await?;
        if waits {
            let stopped =
                ExecFailure::new(FailureKind::Rejected, "stopped while it waited to start");
            self.signal_work(network, work_id, Signal::StartRejected(stopped))
                .await?;
        }
        Ok(waits)
    }

    /// Threads of live work stay subscribed across App Server reconnects. Threads on the user's
    /// own Codex are only probed: the Node keeps no connection there.
    async fn observe_live_threads(&self) {
        let threads = self
            .store
            .call("work.observe_threads", |store| store.open_work_records())
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|record| live(record) && on_app_server(self, record))
            .filter_map(|record| record.state.thread().map(str::to_owned))
            .filter(|thread| self.codex.user_thread(thread).is_none())
            .collect();
        let _ = self.codex.observe(threads);
    }

    /// Every dispatch, local or from another Node, passes the same checks: the trigger chain
    /// carries the user's signed message or their permission to continue, the directory is in
    /// this Node's roots, and an agent task has an Agent to run it.
    fn authorize_dispatch(
        store: &Store,
        network: &str,
        spec: &WorkRequest,
        kind: WorkKind,
        settings: &WorkDispatchSettings,
    ) -> Result<()> {
        if spec.thread.is_none() || !spec.cwd.is_empty() {
            ensure!(
                Path::new(&spec.cwd).is_absolute(),
                AdmissionRejected::new("execution path must be an absolute directory")
            );
            let path = CanonicalExecutionPath::resolve(Path::new(&spec.cwd)).map_err(|error| {
                AdmissionRejected::new(format!("execution path is invalid: {error}"))
            })?;
            path.authorize_work(&settings.data_dir, &settings.roots).map_err(|error| match error {
                DirectoryAuthorizationError::OutsideRoots => AdmissionRejected::new(
                    "execution path is outside configured roots; ask the user to allow its folder with propose_provider_config roots",
                )
                .into(),
                DirectoryAuthorizationError::NotDirectory => {
                    AdmissionRejected::new("execution path must be a directory").into()
                }
                DirectoryAuthorizationError::UnresolvedRoot(error) => {
                    anyhow::Error::new(error).context("configured execution root cannot be resolved")
                }
                DirectoryAuthorizationError::Metadata(error) => error.into(),
            })?;
        }
        let conversation = store
            .conversation(network, &spec.conversation)?
            .context("conversation not found")?;
        let from_owner = conversation.owner.as_deref() == Some(spec.dispatcher.as_str());
        match crate::scheduling::Trigger::decode(&spec.trigger) {
            Ok(crate::scheduling::Trigger::Message(message_id)) => {
                ensure!(
                    from_owner,
                    AdmissionRejected::new(
                        "only the conversation's scheduling device dispatches its work"
                    )
                );
                let message = store
                    .message(network, &spec.conversation, message_id)?
                    .context("the user's message has not reached this device")?;
                ensure!(
                    message.role == Role::User,
                    AdmissionRejected::new("work must follow the user's own message")
                );
            }
            Ok(crate::scheduling::Trigger::Work(previous)) => {
                ensure!(
                    from_owner,
                    AdmissionRejected::new(
                        "only the conversation's scheduling device dispatches its work"
                    )
                );
                // A refused or unknown dispatch of this Node has no result in the DAG; only this
                // Node, which holds it, can follow it up.
                let ended = store.work(network, previous)?.is_some_and(|work| {
                    work.conversation_id == spec.conversation && work.outcome.is_some()
                }) || spec.dispatcher == settings.identity.device_id()?
                    && store.dispatch(previous)?.is_some_and(|dispatch| {
                        dispatch.spec.conversation == spec.conversation && dispatch.state.ended()
                    });
                ensure!(
                    ended,
                    "the result this work follows has not reached this device"
                );
            }
            Ok(crate::scheduling::Trigger::Schedule {
                id: schedule_id, ..
            }) => {
                ensure!(
                    from_owner,
                    AdmissionRejected::new(
                        "only the conversation's scheduling device dispatches its work"
                    )
                );
                ensure!(
                    store.schedule(network, schedule_id)?.is_some_and(|entry| {
                        entry.conversation_id == spec.conversation && entry.schedule.enabled
                    }),
                    "the schedule this work runs for is paused, deleted or has not reached this device"
                );
            }
            Ok(crate::scheduling::Trigger::BotMessage(message_id)) => {
                ensure!(
                    from_owner,
                    AdmissionRejected::new(
                        "only the conversation's scheduling device dispatches its work"
                    )
                );
                let message = store
                    .message(network, &spec.conversation, message_id)?
                    .context("the bot's message has not reached this device")?;
                ensure!(
                    message.role == Role::Bot,
                    AdmissionRejected::new("work must follow a message in this conversation")
                );
            }
            Ok(crate::scheduling::Trigger::WorkQuestion(question_id)) => {
                ensure!(
                    from_owner,
                    AdmissionRejected::new(
                        "only the conversation's scheduling device dispatches its work"
                    )
                );
                ensure!(
                    store
                        .asked_work(network, &spec.conversation, question_id)?
                        .is_some(),
                    "the question this work answers has not reached this device"
                );
            }
            Ok(crate::scheduling::Trigger::Task(task)) => {
                let task = store
                    .work_record(task)?
                    .context("agent task not found on this device")?;
                ensure!(
                    spec.dispatcher == spec.target
                        && matches!(kind, WorkKind::Agent(_))
                        && task.kind == WorkKind::Task
                        && task.conversation == spec.conversation
                        && spec.parent.as_deref() == Some(task.work_id.as_str())
                        && !task.state.finished(),
                    AdmissionRejected::new("an agent task only starts work on its own device")
                );
            }
            Ok(crate::scheduling::Trigger::Assignment(assignment_id)) => {
                ensure!(
                    crate::store::workspace::assignment_work_allowed_from(
                        &store.connection,
                        network,
                        assignment_id,
                        &spec.dispatcher,
                        &spec.conversation
                    )?,
                    AdmissionRejected::new(
                        "this assignment does not authorize work in this conversation"
                    )
                );
            }
            Ok(crate::scheduling::Trigger::Client(_)) => {
                ensure!(
                    matches!(kind, WorkKind::Agent(_)),
                    AdmissionRejected::new("a direct client dispatch runs an execution agent")
                );
            }
            Err(_) => bail!(AdmissionRejected::new("invalid work trigger")),
        }
        if let Some(original) = &spec.continues {
            let original = store
                .work_record(original)?
                .context("the work to continue is not on this device")?;
            ensure!(
                original.conversation == spec.conversation,
                AdmissionRejected::new("a continuation keeps the original conversation")
            );
            match original.kind {
                _ if original.kind == kind => {}
                WorkKind::Agent(ran) => bail!(
                    "work {} ran on {}; continue it with agent {} or leave agent out",
                    original.work_id,
                    ran.label(),
                    ran.name()
                ),
                WorkKind::Task => bail!(AdmissionRejected::new(
                    "a continuation keeps the original kind"
                )),
            }
        }
        let is_client_dispatch = crate::scheduling::Trigger::tag_of(&spec.trigger)
            == Some(crate::scheduling::TriggerTag::Client);
        ensure!(
            kind == WorkKind::Task
                || spec.dispatcher == spec.target
                || (is_client_dispatch && matches!(kind, WorkKind::Agent(_))),
            AdmissionRejected::new("another device takes work only as a task for its bot")
        );
        if kind == WorkKind::Task {
            ensure!(
                spec.dispatcher != spec.target,
                AdmissionRejected::new("an agent task goes to another device")
            );
            if settings.manager.is_none() {
                return Err(ExecFailure::new(
                    FailureKind::NoBot,
                    "this device has no bot to take the task",
                )
                .into());
            }
        }
        Ok(())
    }

    /// Records the dispatch. Its provider then starts it (see `Executor::start_or_resume`); an agent task
    /// is queued for this device's bot. A retry of the same `work_id` returns the existing
    /// record and `false`, so it never starts a second turn.
    pub(crate) async fn accept_dispatch(
        self: &Arc<Self>,
        network: &str,
        request: WorkRequest,
        args: &Value,
    ) -> Result<WorkAdmission> {
        self.admit_dispatch(network, request, args, None).await
    }

    fn dispatch_settings(&self) -> WorkDispatchSettings {
        WorkDispatchSettings {
            identity: self.identity.clone(),
            data_dir: self.data_dir.clone(),
            roots: self.settings_snapshot().roots,
            manager: self.manager(),
            providers: self.providers().switches,
        }
    }

    /// What a first admission checks before it registers anything.
    fn check_dispatch(
        store: &Store,
        network: &str,
        request: &WorkRequest,
        args: &Value,
        settings: &WorkDispatchSettings,
    ) -> Result<ResolvedModel> {
        let proposed = Self::resolve_work_model(store, network, request, settings)?;
        let kind = match request.kind {
            RequestedWorkKind::Agent(_) => {
                proposed.provider.check_work(args)?;
                WorkKind::Agent(proposed.provider)
            }
            RequestedWorkKind::Task => WorkKind::Task,
        };
        Self::authorize_dispatch(store, network, request, kind, settings)?;
        Ok(proposed)
    }

    /// Registers a work that runs in a git worktree of its own instead of `request.cwd`. A
    /// retry reads the registered work back. A first call makes the worktree only after every
    /// admission check passed for the directory asked for, so a refused dispatch leaves nothing
    /// in the repository.
    pub(super) async fn accept_isolated_dispatch(
        self: &Arc<Self>,
        network: &str,
        mut request: WorkRequest,
        args: &Value,
    ) -> Result<(WorkAdmission, WorkIsolation)> {
        let source = self.allowed_path(&request.cwd)?;
        let registered = {
            let (network, work_id) = (network.to_owned(), request.work_id.clone());
            self.store
                .call("work.isolated", move |store| store.work(&network, &work_id))
                .await?
        };
        if let Some(work) = registered {
            let isolation = work
                .isolation
                .filter(|WorkIsolation::Worktree { source: made, .. }| Path::new(made) == source)
                .context("work ID reused with a different request; changed: isolation or cwd. Retry with the same values or use a new call_ref")?;
            request.cwd = work.cwd;
            let admitted = self.admit_dispatch(network, request, args, None).await?;
            return Ok((admitted, isolation));
        }
        {
            let _settings = self.manager_controls.lock().await;
            let settings = self.dispatch_settings();
            let (network, request, args) = (network.to_owned(), request.clone(), args.clone());
            self.store
                .call("work.check_dispatch", move |store| {
                    Self::check_dispatch(store, &network, &request, &args, &settings).map(drop)
                })
                .await?;
        }
        let (cwd, isolation) = self.isolate_work(&request.work_id, &source).await?;
        request.cwd = cwd;
        let admitted = self
            .admit_dispatch(network, request, args, Some(isolation.clone()))
            .await?;
        Ok((admitted, isolation))
    }

    async fn admit_dispatch(
        self: &Arc<Self>,
        network: &str,
        mut request: WorkRequest,
        args: &Value,
        isolation: Option<WorkIsolation>,
    ) -> Result<WorkAdmission> {
        request.model = request
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_owned);
        ensure!(
            request.target == self.identity.device_id()?,
            AdmissionRejected::new("work targets another Node")
        );
        ensure!(
            request.work_id
                == WorkSpec::id(&request.conversation, &request.trigger, &request.call_ref),
            AdmissionRejected::new("work ID does not match its call")
        );
        let _settings = self.manager_controls.lock().await;
        let settings = self.dispatch_settings();
        let network = network.to_owned();
        let call_network = network.clone();
        let args = args.clone();
        let admitted = self
            .store
            .tool_transaction("work.accept_dispatch", move |store| {
                let network = call_network.as_str();
                if request.cwd.is_empty() && request.thread.is_none() {
                    request.cwd = store
                        .bot_for_conversation(network, &request.conversation)?
                        .and_then(|bot| {
                            bot.project
                                .filter(|project| project.target_node == request.target)
                                .map(|project| project.cwd)
                        })
                        .or_else(|| {
                            settings
                                .manager
                                .as_ref()
                                .map(|manager| manager.workspace.display().to_string())
                        })
                        .ok_or_else(|| {
                            ExecFailure::new(
                                FailureKind::NoBot,
                                "this device has no bot workspace for the task",
                            )
                        })?;
                }
                if let Some(existing) = store.accepted_work(network, &request)? {
                    Ok(existing)
                } else {
                    if let Some(envelope) = store.peer_dispatch_envelope(network, &request)? {
                        authorize_peer_node_from(&store.connection, network, &request.dispatcher)?;
                        ensure!(
                            store.peer_command_dependencies(network, &envelope)?,
                            "dispatch dependencies are still missing"
                        );
                    }
                    ensure!(
                        !store.peer_cancelled(network, &request.conversation, &request.work_id)?,
                        AdmissionRejected::new("work was cancelled before dispatch admission")
                    );
                    let first = (|| {
                        let proposed =
                            Self::check_dispatch(store, network, &request, &args, &settings)?;
                        store.accept_isolated_work(
                            &settings.identity,
                            network,
                            request.clone(),
                            proposed,
                            isolation,
                            now_ms(),
                        )
                    })();
                    match first {
                        Ok(admitted) => Ok(admitted),
                        Err(error) => match store.accepted_work(network, &request)? {
                            Some(existing) => Ok(existing),
                            None => Err(error),
                        },
                    }
                }
            })
            .await?;
        let record = &admitted.record;
        tracing::info!(
            event = "work.dispatched",
            conversation_id = record.conversation,
            work_id = record.work_id,
            kind = ?record.kind,
            created = admitted.created,
            "work dispatched to this device"
        );
        self.publish_changed(
            &network,
            &record.conversation,
            Changed::Work(&record.work_id),
        );
        if admitted.created && record.kind == WorkKind::Task {
            self.wake_scheduler().map_err(crate::tools::uncertain)?;
        }
        Ok(admitted)
    }

    fn resolve_work_model(
        store: &Store,
        network: &str,
        request: &WorkRequest,
        settings: &WorkDispatchSettings,
    ) -> Result<ResolvedModel> {
        let (provider, model) = match request.kind {
            RequestedWorkKind::Agent(agent) => {
                let provider = Self::execution_provider_from(
                    store,
                    network,
                    &settings.identity.device_id()?,
                    &settings.providers.execution,
                    settings.manager.as_ref().map(|manager| manager.provider),
                    ExecutionProviderRequest {
                        agent,
                        thread: request.thread.as_deref(),
                        continues: request.continues.as_deref(),
                    },
                )?;
                if let Some(thread) = &request.thread {
                    match Self::ran_on_from(
                        store,
                        network,
                        &settings.identity.device_id()?,
                        thread,
                    )? {
                        Some(ran) if ran != provider => bail!(
                            "this device's {} works ran in this session; set agent to {} or leave agent out",
                            ran.label(),
                            ran.name()
                        ),
                        None if !provider.work().any_thread
                            && !(provider == Provider::Codex
                                && settings.providers.codex_app_server.mode
                                    == crate::providers::AppServerMode::System
                                && settings.providers.codex_app_server.socket.is_some()) =>
                        {
                            bail!(
                                "{} takes work only in sessions this device's works ran in; leave agent out for a Codex thread, and dispatch without thread for a session the user opened",
                                provider.label()
                            )
                        }
                        _ => {}
                    }
                    ensure!(
                        store.native_thread_conversation(thread)?.is_none(),
                        "this thread is a bot's own reply thread; message that bot with message_bot instead"
                    );
                }
                let model = settings
                    .providers
                    .resolve_execution_model(provider, request.model.as_deref());
                (provider, model)
            }
            RequestedWorkKind::Task => {
                ensure!(
                    request.model.is_none(),
                    AdmissionRejected::new("a remote task uses the target Bot's model; omit model")
                );
                let manager = settings.manager.as_ref().ok_or_else(|| {
                    ExecFailure::new(
                        FailureKind::NoBot,
                        "this device has no bot to take the task",
                    )
                })?;
                let bot = store.bot_for_conversation(network, &request.conversation)?;
                let model = crate::scheduler::bot_model(manager, bot.as_ref())
                    .unwrap_or_else(|| manager.model.clone());
                (manager.provider, manager.provider.model(model.trim()))
            }
        };
        crate::model::validate_model(&model)?;
        Ok(ResolvedModel {
            provider,
            model: (!model.is_empty()).then_some(model),
        })
    }

    #[cfg(test)]
    pub(super) async fn accept_remote_dispatch(
        self: &Arc<Self>,
        network: &str,
        origin: &str,
        input: &Value,
    ) -> Result<Value> {
        let spec: WorkRequest = serde_json::from_value(input["spec"].clone())?;
        ensure!(
            spec.kind == RequestedWorkKind::Task,
            "another device takes work only as a task for its bot"
        );
        ensure!(
            spec.dispatcher == origin && spec.target == self.identity.device_id()?,
            "a dispatch names its sender and this device"
        );
        ensure!(
            spec.work_id == WorkSpec::id(&spec.conversation, &spec.trigger, &spec.call_ref),
            "work ID does not match its call"
        );
        let record = self
            .accept_dispatch(network, spec.clone(), &Value::Null)
            .await
            .map(|admitted| admitted.record);
        Ok(match record {
            Ok(record) => {
                json!({"work_id":record.work_id,"state":record.state.name()})
            }
            Err(error) => json!({"rejected":error.to_string(),
                "failure":error.downcast_ref::<ExecFailure>().map(|failure| failure.kind)}),
        })
    }

    /// Directly dispatches work from an authenticated client or MCP caller to a local or remote
    /// Node's execution agent. Local Codex turns are started by the Node itself via the direct
    /// App Server client so callers never receive `may_send: true`.
    pub(crate) async fn dispatch_client_work(
        self: &Arc<Self>,
        access: &Access,
        input: &Value,
    ) -> Result<Value> {
        ensure!(
            access.is_user(),
            "only authenticated users dispatch work directly"
        );
        let params: DispatchWorkParams =
            serde_json::from_value(input.clone()).context("invalid dispatch_work params")?;
        vibeface_protocol::validate_id(&params.conversation_id).map_err(anyhow::Error::msg)?;
        vibeface_protocol::validate_id(&params.call_ref).map_err(anyhow::Error::msg)?;
        ensure!(!params.prompt.trim().is_empty(), "prompt is required");
        self.require_scope(access, &params.conversation_id).await?;
        let network = access.network_id();
        let local = self.identity.device_id()?;
        let target = params.target_node.clone().unwrap_or_else(|| local.clone());
        let isolated = match params.isolation.as_deref() {
            None => false,
            Some("worktree") => true,
            Some(_) => bail!("isolation takes only \"worktree\""),
        };
        if let Some(thread) = &params.thread {
            vibeface_protocol::validate_id(thread).map_err(anyhow::Error::msg)?;
            ensure!(
                target == local,
                "a thread is sent to on its own device; omit thread for remote dispatch"
            );
            ensure!(
                params.continues.is_none(),
                "thread and continues are exclusive"
            );
        }
        if let Some(continues) = &params.continues {
            vibeface_protocol::validate_id(continues).map_err(anyhow::Error::msg)?;
        }
        if let Some(cwd) = &params.cwd {
            ensure!(Path::new(cwd).is_absolute(), "cwd must be an absolute path");
        }
        if isolated {
            ensure!(
                target == local,
                "isolation makes a worktree on the local Node only"
            );
            ensure!(
                params.thread.is_none() && params.continues.is_none(),
                "isolation cannot be combined with thread or continues"
            );
            ensure!(params.cwd.is_some(), "isolation needs cwd");
        }
        let trigger = crate::scheduling::client_trigger(&params.call_ref);
        let work_id = WorkSpec::id(&params.conversation_id, &trigger, &params.call_ref);
        let model = params
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned);
        let request = WorkRequest {
            work_id: work_id.clone(),
            conversation: params.conversation_id.clone(),
            trigger,
            target: target.clone(),
            dispatcher: local.clone(),
            call_ref: params.call_ref.clone(),
            kind: RequestedWorkKind::Agent(params.agent),
            model,
            cwd: params.cwd.clone().unwrap_or_default(),
            title: params.title.chars().take(120).collect(),
            prompt: params.prompt.clone(),
            continues: params.continues.clone(),
            parent: None,
            thread: params.thread.clone(),
        };
        if target != local {
            ensure!(
                params.effort.is_none(),
                "effort is not yet supported for remote client dispatch; omit effort or dispatch locally"
            );
            let dispatch = self.send_dispatch(network, request, false).await?;
            let (state, rejected, failure) = match &dispatch.state {
                DispatchState::Pending => ("pending", None, None),
                DispatchState::Accepted => ("accepted", None, None),
                DispatchState::Rejected { reason, failure } => {
                    ("rejected", Some(reason.clone()), *failure)
                }
                DispatchState::Unverified { reason } => ("unverified", Some(reason.clone()), None),
            };
            let mut result = json!({
                "work_id": dispatch.spec.work_id,
                "call_ref": dispatch.spec.call_ref,
                "target_node": dispatch.spec.target,
                "state": state,
                "may_send": false,
            });
            if let Some(rejected) = rejected {
                result["rejected"] = json!(rejected);
            }
            if let Some(failure) = failure {
                result["failure"] = json!(failure);
            }
            return Ok(result);
        }
        let args = json!({
            "prompt": request.prompt,
            "call_ref": request.call_ref,
            "title": request.title,
            "agent": params.agent,
            "cwd": request.cwd,
            "model": request.model,
            "effort": params.effort,
            "continues": request.continues,
            "thread": request.thread,
            "isolation": params.isolation,
        });
        let existing_locally = {
            let call_network = network.to_owned();
            let call_work = work_id.clone();
            self.store
                .call("work.client_existing", move |store| {
                    store.work(&call_network, &call_work)
                })
                .await?
                .is_some()
        };
        if !existing_locally && !isolated && params.thread.is_some() && self.codex_uses_app_server()
        {
            let ready = self.ready(network, &args).await;
            if ready.agent.as_deref() == Some("codex") {
                let node = self.clone();
                let network_owned = network.to_owned();
                let request_for_track = request.clone();
                let args_for_track = args.clone();
                let scope = request.conversation.clone();
                let socket = self.codex.socket();
                let mut result = vibeface_control::agent::dispatch(
                    &args,
                    |_| async { Ok(json!({"found": false})) },
                    |_| {
                        let node = node.clone();
                        let network_owned = network_owned.clone();
                        let request_for_track = request_for_track.clone();
                        let args_for_track = args_for_track.clone();
                        let scope = scope.clone();
                        async move {
                            let admitted = node
                                .accept_dispatch(&network_owned, request_for_track, &args_for_track)
                                .await?;
                            let thread = match &admitted.spec.continues {
                                None => admitted.spec.thread.clone(),
                                Some(orig) => {
                                    let n = network_owned.clone();
                                    let s = scope.clone();
                                    let o = orig.clone();
                                    node.store
                                        .call("work.client_continues", move |store| {
                                            store.continued_thread_id(&n, &s, &o)
                                        })
                                        .await?
                                }
                            };
                            let outcome = node
                                .start_tracked(
                                    &network_owned,
                                    &admitted.spec,
                                    admitted.record,
                                    admitted.created,
                                    thread,
                                    &args_for_track,
                                )
                                .await?;
                            Ok(outcome.value)
                        }
                    },
                    |work_id, report| {
                        let scope = request.conversation.clone();
                        async move {
                            let outcome = self.bind_work(network, &scope, &work_id, report).await?;
                            Ok(outcome.value)
                        }
                    },
                    |_| {
                        let ready = ready.clone();
                        async move { Ok(ready) }
                    },
                    Some(&socket),
                )
                .await?;
                result["may_send"] = json!(false);
                return Ok(result);
            }
        }
        let (admitted, isolation) = if isolated {
            let (admitted, isolation) = self
                .accept_isolated_dispatch(network, request, &args)
                .await?;
            (admitted, Some(isolation))
        } else {
            (self.accept_dispatch(network, request, &args).await?, None)
        };
        let thread = match &admitted.spec.continues {
            None => admitted.spec.thread.clone(),
            Some(original) => {
                let call_network = network.to_owned();
                let scope = admitted.spec.conversation.clone();
                let original = original.to_owned();
                self.store
                    .call("work.client_continues", move |store| {
                        store.continued_thread_id(&call_network, &scope, &original)
                    })
                    .await?
            }
        };
        let mut result = if admitted.created {
            self.start_client_work(network, &admitted.spec, admitted.record, thread, &args)
                .await?
        } else {
            self.start_tracked(
                network,
                &admitted.spec,
                admitted.record,
                false,
                thread,
                &args,
            )
            .await?
            .value
        };
        result["may_send"] = json!(false);
        result["created"] = json!(admitted.created);
        if let Some(isolation) = isolation {
            result["isolation"] = json!(isolation);
        }
        Ok(result)
    }

    /// Starts an already-admitted direct client work locally. For Codex, the Node executes
    /// the direct App Server turn itself so no external caller ever needs `may_send: true`.
    pub(super) async fn start_client_work(
        self: &Arc<Self>,
        network: &str,
        spec: &WorkSpec,
        record: WorkRecord,
        thread: Option<String>,
        args: &Value,
    ) -> Result<Value> {
        let WorkKind::Agent(provider) = spec.kind else {
            bail!("direct client work requires an execution agent");
        };
        if provider != Provider::Codex || !self.codex_uses_app_server() {
            let mut value = self
                .start_tracked(network, spec, record, true, thread, args)
                .await?
                .value;
            value["may_send"] = json!(false);
            return Ok(value);
        }
        let socket = self.codex.socket();
        let send = json!({
            "prompt": spec.prompt,
            "call_ref": spec.call_ref,
            "title": spec.title,
            "agent": provider.name(),
            "cwd": spec.cwd,
            "effort": args["effort"],
            "thread": thread,
        });
        let scope = spec.conversation.as_str();
        let mut value = match vibeface_control::agent::dispatch(
            &send,
            |_| async { Ok(json!({"found": false})) },
            |_| {
                let record = record.clone();
                let thread = thread.clone();
                async move {
                    let outcome = self
                        .start_tracked(network, spec, record, true, thread, args)
                        .await?;
                    Ok(outcome.value)
                }
            },
            |work_id, report| async move {
                let outcome = self.bind_work(network, scope, &work_id, report).await?;
                Ok(outcome.value)
            },
            |send| async move { Ok(self.ready(network, &send).await) },
            Some(&socket),
        )
        .await
        {
            Ok(value) => value,
            Err(error) => {
                let work_id = spec.work_id.clone();
                let still_accepted = self
                    .store
                    .call("work.client_still_accepted", move |store| {
                        Ok(matches!(
                            store.work_record(&work_id)?.map(|r| r.state),
                            Some(WorkState::Accepted)
                        ))
                    })
                    .await
                    .unwrap_or(false);
                if still_accepted {
                    let failure = ExecFailure::new(FailureKind::Rejected, format!("{error:#}"));
                    let _ = self
                        .signal_work(network, &spec.work_id, Signal::StartRejected(failure))
                        .await;
                }
                return Err(error);
            }
        };
        value["may_send"] = json!(false);
        Ok(value)
    }

    /// A dispatch to another Node waits in this Node's journal until the target answers; an
    /// unknown answer is retried with the same `work_id`, which the target accepts at most once.
    /// `notify` is set for a retry outside the dispatching turn: a refusal then wakes the bot.
    pub(super) async fn send_dispatch(
        self: &Arc<Self>,
        network: &str,
        spec: WorkRequest,
        notify: bool,
    ) -> Result<Dispatch> {
        let dispatch = self
            .store
            .tool_transaction("work.save_dispatch", move |store| {
                store.save_dispatch(&Dispatch {
                    spec,
                    state: DispatchState::Pending,
                })
            })
            .await?;
        if dispatch.state != DispatchState::Pending {
            return Ok(dispatch);
        }
        match self
            .offer_dispatch(network, &dispatch, notify)
            .await
            .map_err(crate::tools::uncertain)?
        {
            Ok(answered) => Ok(answered),
            Err(error) => {
                tracing::debug!(%error, "dispatch waits for its target");
                Ok(dispatch)
            }
        }
    }

    /// Asks the target to take a pending dispatch and records its answer; the inner error is the
    /// request's when the target gave none, and the dispatch stays pending.
    async fn offer_dispatch(
        self: &Arc<Self>,
        network: &str,
        dispatch: &Dispatch,
        notify: bool,
    ) -> Result<Result<Dispatch>> {
        let lane = format!("dispatch:{network}:{}", dispatch.spec.work_id);
        let _peer_delivery = self.peer_delivery_locks.lock(&lane).await;
        let call_network = network.to_owned();
        let spec = dispatch.spec.clone();
        let command = self
            .store
            .call("work.dispatch_command", move |store| {
                store.peer_dispatch_command(&call_network, &spec)
            })
            .await?;
        let command_id = command.envelope.command_id.clone();
        let request = json!({"type":"dispatch_work","command":command.envelope});
        let reply = match self
            .peer_request(network, &command.target_node, request)
            .await
        {
            Ok(reply) => reply,
            Err(error) => return Ok(Err(error)),
        };
        ensure!(
            reply["admission"]["command_id"] == command_id,
            "dispatch answer belongs to another command"
        );
        let admission = reply["admission"]["state"]
            .as_str()
            .context("dispatch answer had no admission state")?;
        if matches!(admission, "saved" | "waiting_dependencies") {
            return Ok(Ok(dispatch.clone()));
        }
        let state = if admission == "owner_accepted"
            && reply["work_id"] == dispatch.spec.work_id.as_str()
        {
            DispatchState::Accepted
        } else {
            ensure!(admission == "rejected", "invalid dispatch admission answer");
            DispatchState::Rejected {
                reason: reply["rejected"]
                    .as_str()
                    .unwrap_or("the device refused the work")
                    .into(),
                failure: serde_json::from_value(reply["failure"].clone()).unwrap_or_default(),
            }
        };
        let spec = &dispatch.spec;
        match &state {
            DispatchState::Rejected { reason, .. } => tracing::warn!(
                event = "work.dispatch_rejected",
                conversation_id = spec.conversation,
                work_id = spec.work_id,
                target = spec.target,
                reason,
                "another device refused the work"
            ),
            _ => tracing::info!(
                event = "work.dispatched",
                conversation_id = spec.conversation,
                work_id = spec.work_id,
                target = spec.target,
                "another device accepted the work"
            ),
        }
        let call_network = network.to_owned();
        let local = self.identity.device_id()?;
        let call_work = spec.work_id.clone();
        let (dispatch, receipt) = self
            .store
            .call("work.answer_dispatch", move |store| {
                store.answer_dispatch(&call_network, &local, &call_work, state, notify)
            })
            .await?;
        self.publish_changed(
            network,
            &dispatch.spec.conversation,
            Changed::Work(&dispatch.spec.work_id),
        );
        if receipt.is_some() {
            self.wake_scheduler()?;
        }
        Ok(Ok(dispatch))
    }

    /// The Agent's report of its own send to the App Server: the thread before `turn/start`, then
    /// the turn, a refusal, or an unknown result that the Node settles by reading the thread.
    pub(super) async fn bind_work(
        self: &Arc<Self>,
        network: &str,
        scope: &str,
        work_id: &str,
        report: StartReport,
    ) -> Result<crate::tools::ToolOutcome> {
        use crate::tools::{Approval, uncertain};
        let record = {
            let call_work = work_id.to_owned();
            self.store
                .call("work.record", move |store| store.work_record(&call_work))
                .await
        }?
        .context("work not found on this device")?;
        ensure!(
            record.conversation == scope && on_app_server(self, &record),
            "work belongs to another conversation"
        );
        let execution = {
            let call_network = network.to_owned();
            let call_work = work_id.to_owned();
            self.store
                .call("work.native_execution", move |store| {
                    store.work_native_execution(&call_network, &call_work)
                })
                .await
        }?;
        if let Some(execution) = execution {
            let matches = match &report {
                StartReport::Thread { thread_id } => thread_id == &execution.thread_id,
                StartReport::Turn { turn_id } => {
                    turn_id == &execution.turn_id
                        && record.state.thread() == Some(execution.thread_id.as_str())
                }
                _ => true,
            };
            if !matches {
                self.signal_work(
                    network,
                    work_id,
                    Signal::SubmissionUnverified(
                        "native send report differs from its reserved turn".into(),
                    ),
                )
                .await
                .map_err(uncertain)?;
                return Err(uncertain(anyhow::anyhow!(
                    "native send report differs from its reserved turn; delivery is unknown"
                )));
            }
        }
        let mut record = record;
        let uncertain_send = matches!(report, StartReport::Unknown { .. });
        match report {
            StartReport::Thread { thread_id } => {
                tracing::info!(
                    event = "work.thread_bound",
                    conversation_id = scope,
                    work_id,
                    thread_id,
                    "Codex thread bound to the work"
                );
                vibeface_protocol::validate_id(&thread_id).map_err(anyhow::Error::msg)?;
                if matches!(record.state, WorkState::Accepted) {
                    ensure!(
                        now_ms() < record.send_by_ms,
                        "the send window for this work is over; it will not start"
                    );
                    record = self
                        .signal_work(network, work_id, Signal::ThreadCreated(thread_id.clone()))
                        .await
                        .map_err(uncertain)?;
                }
                ensure!(
                    matches!(&record.state, WorkState::Starting { thread: Some(known) } if *known == thread_id),
                    "this work is already bound to another thread or past starting"
                );
                self.bind_work_shell(work_id, &thread_id);
            }
            StartReport::Turn { turn_id } => {
                tracing::info!(
                    event = "work.turn_started",
                    conversation_id = scope,
                    work_id,
                    turn_id,
                    "Codex turn started"
                );
                let signal = Signal::TurnStarted {
                    turn_id: turn_id.clone(),
                    epoch: self.codex.epoch(),
                };
                record = self
                    .signal_work(network, work_id, signal)
                    .await
                    .map_err(uncertain)?;
                if record
                    .state
                    .handle()
                    .is_none_or(|handle| handle.turn_id != turn_id)
                {
                    tracing::warn!(
                        event = "work.turn_untracked",
                        conversation_id = scope,
                        work_id,
                        turn_id,
                        state = record.state.name(),
                        "a turn started after its work had ended; the Node does not follow it"
                    );
                }
                // The turn may have ended before it was bound.
                if record.state.handle().is_some()
                    && let Ok(probe @ Probe::Terminal { .. }) = self
                        .work_executor(&record)
                        .map_err(uncertain)?
                        .probe(&record)
                        .await
                {
                    record = self
                        .signal_work(network, work_id, Signal::Probed(probe))
                        .await
                        .map_err(uncertain)?;
                }
            }
            StartReport::Rejected(mut failure) => {
                tracing::warn!(
                    event = "work.start_failed",
                    conversation_id = scope,
                    work_id,
                    kind = ?failure.kind,
                    reason = failure.detail,
                    "Codex did not start the work"
                );
                failure.detail = failure.detail.chars().take(2_000).collect();
                record = self
                    .signal_work(network, work_id, Signal::StartRejected(failure))
                    .await
                    .map_err(uncertain)?;
            }
            StartReport::Unknown { reason } => {
                tracing::warn!(
                    event = "work.start_unknown",
                    conversation_id = scope,
                    work_id,
                    reason,
                    "unknown whether Codex started the work"
                );
                if let Err(error) = self.probe_work(network, work_id, true).await {
                    tracing::debug!(%error, work_id, "unknown start waits for the next probe");
                }
                record = {
                    let call_work = work_id.to_owned();
                    self.store
                        .call("work.record", move |store| store.work_record(&call_work))
                        .await
                }
                .map_err(uncertain)?
                .context("work not found on this device")
                .map_err(uncertain)?;
            }
        }
        let execution = match (&record.state, uncertain_send) {
            (WorkState::Accepted | WorkState::Starting { .. }, true) => {
                crate::tools::Execution::Unknown
            }
            _ => super::agent_tools::work_execution(&record.state),
        };
        Ok(execution
            .with(Approval::Unknown)
            .result(json!({"work_id":work_id,"state":record.state})))
    }

    /// Reads the turn back to settle a work's state; it never starts or resends anything. Before
    /// the send window is over only a found turn is applied, so a late send is never written off.
    pub(super) async fn probe_work(
        self: &Arc<Self>,
        network: &str,
        work_id: &str,
        now: bool,
    ) -> Result<()> {
        let (record, waits) = {
            let call_work = work_id.to_owned();
            self.store
                .call("work.record", move |store| {
                    Ok((
                        store.work_record(&call_work)?,
                        store.work_waits(&call_work)?,
                    ))
                })
                .await
        }?;
        let record = record.context("work not found")?;
        // A work waiting for its directory has sent nothing and has no send window yet.
        if record.kind == WorkKind::Task || waits {
            return Ok(());
        }
        let over = record.send_window_over(now_ms());
        // A bound turn is read any time; only an unsent work waits for the Agent's window.
        let unsent = matches!(
            record.state,
            WorkState::Accepted | WorkState::Starting { .. }
        );
        if !now && !over && unsent {
            return Ok(());
        }
        let probe = match &record.state {
            WorkState::Accepted | WorkState::Starting { thread: None } => {
                if over {
                    self.signal_work(
                        network,
                        work_id,
                        Signal::StartRejected(ExecFailure::new(
                            FailureKind::TimedOut,
                            "this work was not started in time",
                        )),
                    )
                    .await?;
                }
                return Ok(());
            }
            state if state.thread().is_none() => return Ok(()),
            _ => self.work_executor(&record)?.probe(&record).await,
        };
        let execution = {
            let call_network = network.to_owned();
            let call_work = work_id.to_owned();
            self.store
                .call("work.native_execution", move |store| {
                    store.work_native_execution(&call_network, &call_work)
                })
                .await
        }?;
        if let Some(execution) = execution {
            let turn = match &probe {
                Ok(Probe::Running { turn_id, .. } | Probe::Terminal { turn_id, .. }) => {
                    Some(turn_id)
                }
                _ => None,
            };
            if turn.is_some_and(|turn| turn != &execution.turn_id) {
                self.signal_work(
                    network,
                    work_id,
                    Signal::SubmissionUnverified(
                        "native readback differs from its reserved turn".into(),
                    ),
                )
                .await?;
                return Ok(());
            }
        }
        match probe {
            Ok(Probe::NotStarted | Probe::Missing)
                if !over && matches!(record.state, WorkState::Starting { .. }) =>
            {
                Ok(())
            }
            Ok(probe) => {
                self.signal_work(network, work_id, Signal::Probed(probe))
                    .await?;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Settles works the Agent registered but did not finish starting within its window, reads
    /// the turns of running and unverified works about once a minute, and carries out the stops
    /// this device holds for its own works. A probe reads provider state and never starts or resends work.
    pub(super) async fn reconcile_works(self: &Arc<Self>, network: &str) -> Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        let at = now_ms();
        let last = self.live_probe_at.load(Relaxed);
        let read_live = at - last >= LIVE_PROBE_MS
            && self
                .live_probe_at
                .compare_exchange(last, at, Relaxed, Relaxed)
                .is_ok();
        // A start may wait on its provider; it must not hold up the probes and stops below.
        if let Some(guard) = self.peer_delivery_locks.try_lock("waiting_works_tick") {
            let (node, network) = (self.clone(), network.to_owned());
            tokio::spawn(async move {
                let _guard = guard;
                if let Err(error) = node.start_waiting_works(&network).await {
                    tracing::debug!(%error, "waiting works stay waiting");
                }
            });
        }
        let records = self
            .store
            .call("work.reconcile_records", move |store| {
                store.reconcile_work_records(at, read_live)
            })
            .await?;
        for record in records {
            if let Err(error) = self.probe_work(network, &record.work_id, false).await {
                tracing::debug!(%error, "work probe waits for its provider");
            }
        }
        let local = self.identity.device_id()?;
        let stops = self
            .store
            .call("work.local_stops", move |store| {
                store.stop_requests_for_target(&local)
            })
            .await?;
        for request in stops {
            let work_id = request.work_id.clone();
            if let Err(error) = self.reconcile_stop(network, request).await {
                tracing::debug!(%error, work_id, "stop waits for its provider");
            }
        }
        Ok(())
    }

    /// Whether the user stopped this device's work and the work has not ended yet.
    async fn waiting_stop(&self, work_id: &str) -> Result<bool> {
        let local = self.identity.device_id()?;
        let work_id = work_id.to_owned();
        self.store
            .call("work.waiting_stop", move |store| {
                Ok(store
                    .stop_request(&work_id)?
                    .is_some_and(|request| request.target == local))
            })
            .await
    }

    /// Takes a turn at a held stop: true when one is due, and the next then waits 3 s, 6 s, …
    /// up to a minute. Taking the turn first keeps two attempts from running at once.
    fn stop_attempt_due(&self, work_id: &str) -> bool {
        let at = now_ms();
        let mut retries = self.stop_retries.lock().expect("stop retries");
        let (attempts, next) = retries.entry(work_id.to_owned()).or_insert((0, at));
        if at < *next {
            return false;
        }
        *next = at + (STOP_RETRY_MS << (*attempts).min(5)).min(STOP_RETRY_MAX_MS);
        *attempts += 1;
        true
    }

    /// Keeps the user's stop until its work ends. A stop asked again keeps its first request.
    async fn hold_stop(&self, request: &StopRequest) -> Result<bool> {
        let _input = self
            .work_input_locks
            .target(&request.work_id)
            .write_owned()
            .await;
        let request = request.clone();
        self.store
            .tool_transaction("work.hold_stop", move |store| {
                store.hold_stop_request(&request)
            })
            .await
    }

    async fn drop_stop(&self, work_id: &str) -> Result<()> {
        let call_work = work_id.to_owned();
        self.store
            .call("work.forget_stop", move |store| {
                store.forget_stop_request(&call_work)
            })
            .await?;
        self.stop_retries
            .lock()
            .expect("stop retries")
            .remove(work_id);
        Ok(())
    }

    /// Asks the provider to stop a held stop's turn. Only its answer moves the work to
    /// interrupting and starts the deadline; a failed or unknown result leaves the stop to the
    /// next reconcile, which reads the turn before asking again.
    async fn interrupt_turn(
        self: &Arc<Self>,
        network: &str,
        record: &WorkRecord,
    ) -> Result<WorkRecord> {
        let work_id = record.work_id.as_str();
        self.work_executor(record)?.interrupt(record).await?;
        self.stop_retries
            .lock()
            .expect("stop retries")
            .remove(work_id);
        let call_work = work_id.to_owned();
        self.store
            .call("work.interrupt_deadline", move |store| {
                let work_id = call_work.as_str();
                // A turn that outlived an interrupt the provider took is still being stopped.
                let again = store
                    .work_record(work_id)?
                    .is_some_and(|record| matches!(record.state, WorkState::Interrupting { .. }));
                if let Some(mut request) = store.stop_request(work_id)? {
                    request.deadline_ms = now_ms() + INTERRUPT_TIMEOUT.as_millis() as i64;
                    request.timed_out = again;
                    store.save_stop_request(&request)?;
                }
                Ok(())
            })
            .await?;
        self.signal_work(network, work_id, Signal::InterruptRequested)
            .await
    }

    /// Carries out a stop this device holds for its own work until the work ends. Before asking
    /// again it reads the turn, so a turn that has ended is settled and never interrupted. An
    /// interrupt the provider took that has not ended the turn by the deadline is sent again;
    /// one whose turn cannot be read then leaves the work unverified.
    async fn reconcile_stop(
        self: &Arc<Self>,
        network: &str,
        mut request: StopRequest,
    ) -> Result<()> {
        let work_id = request.work_id.clone();
        let record = {
            let call_work = work_id.to_owned();
            self.store
                .call("work.record", move |store| store.work_record(&call_work))
                .await
        }?;
        let Some(record) = record.filter(live) else {
            self.drop_stop(&work_id).await?;
            self.publish_changed(network, &request.conversation, Changed::Work(&work_id));
            return Ok(());
        };
        // pi and Antigravity may still wait for handshake/open before they have a turn to interrupt.
        if record.state.handle().is_none() {
            if matches!(
                record.kind,
                WorkKind::Agent(Provider::Pi | Provider::Antigravity)
            ) && self.stop_attempt_due(&work_id)
            {
                let _input = self.work_input_locks.target(&work_id).write_owned().await;
                tokio::time::timeout(
                    STOP_ATTEMPT_TIMEOUT,
                    self.work_executor(&record)?.interrupt(&record),
                )
                .await
                .context("provider preparation stop timed out")??;
            }
            return Ok(());
        }
        let at = now_ms();
        if !request.timed_out && at >= request.deadline_ms {
            request.timed_out = true;
            let held = request.clone();
            self.store
                .call("work.update_stop", move |store| {
                    store.save_stop_request(&held)
                })
                .await?;
            self.publish_changed(network, &request.conversation, Changed::Work(&work_id));
        }
        let interrupting = matches!(record.state, WorkState::Interrupting { .. });
        if (interrupting && at < request.deadline_ms) || !self.stop_attempt_due(&work_id) {
            return Ok(());
        }
        let probe = self.work_executor(&record)?.probe(&record);
        match tokio::time::timeout(STOP_ATTEMPT_TIMEOUT, probe).await {
            Ok(Ok(Probe::Running { turn_id, epoch })) => {
                if matches!(record.state, WorkState::Unverified { .. }) {
                    let running = Probe::Running { turn_id, epoch };
                    self.signal_work(network, &work_id, Signal::Probed(running))
                        .await?;
                }
                self.interrupt_turn(network, &record).await?;
            }
            Ok(Ok(probe)) => {
                self.signal_work(network, &work_id, Signal::Probed(probe))
                    .await?;
            }
            failed => {
                if interrupting {
                    self.signal_work(network, &work_id, Signal::InterruptTimedOut)
                        .await?;
                }
                bail!("the turn could not be read: {failed:?}");
            }
        }
        Ok(())
    }

    pub(super) async fn interrupt_work(
        self: &Arc<Self>,
        network: &str,
        work_id: &str,
    ) -> Result<Value> {
        Ok(self.interrupt_work_outcome(network, work_id).await?.value)
    }

    pub(super) async fn interrupt_work_outcome(
        self: &Arc<Self>,
        network: &str,
        work_id: &str,
    ) -> Result<crate::tools::ToolOutcome> {
        use crate::tools::{Approval, Execution};
        let record = {
            let call_work = work_id.to_owned();
            self.store
                .call("work.record", move |store| store.work_record(&call_work))
                .await
        }?
        .context("work not found")?;
        let mut recorded = false;
        let mut cancelled = false;
        let mut waiting_for_start = false;
        let mut retrying = false;
        match &record.state {
            WorkState::Accepted if record.kind == WorkKind::Task => {
                let identity = self.identity.clone();
                let call_network = network.to_owned();
                let conversation = record.conversation.clone();
                let trigger = task_trigger(work_id);
                let job = self
                    .store
                    .tool_transaction("work.cancel_task", move |store| {
                        store.request_manager_cancel(
                            &identity,
                            &call_network,
                            &conversation,
                            &trigger,
                        )
                    })
                    .await?;
                recorded = true;
                let state = job.map(|job| job.state);
                cancelled = matches!(state, Some(crate::scheduling::JobState::Cancelled { .. }));
                if let Some(crate::scheduling::JobState::Cancelling { attempt }) = state {
                    self.fence_manager_attempt(&attempt.id)
                        .await
                        .map_err(crate::tools::uncertain)?;
                }
                self.publish_changed(network, &record.conversation, Changed::Work(work_id));
            }
            // The stop is stored before anything is sent, so a failed interrupt or a restart
            // leaves it to the reconcile. A stop asked again sends nothing itself.
            WorkState::Accepted
            | WorkState::Starting { .. }
            | WorkState::Running { .. }
            | WorkState::Unverified { probe: true, .. }
                if record.kind != WorkKind::Task =>
            {
                let at = now_ms();
                let held = self
                    .hold_stop(&StopRequest {
                        work_id: work_id.into(),
                        conversation: record.conversation.clone(),
                        target: self.identity.device_id()?,
                        requested_at_ms: at,
                        deadline_ms: at + STOP_DELIVERY_TIMEOUT.as_millis() as i64,
                        timed_out: false,
                    })
                    .await?;
                recorded = true;
                match &record.state {
                    WorkState::Running { .. } => {
                        retrying = !(held
                            && self.stop_attempt_due(work_id)
                            && Box::pin(self.interrupt_turn(network, &record))
                                .await
                                .inspect_err(|error| {
                                    tracing::warn!(event = "work.stop_pending", %error, work_id, "stop waits for the next reconcile")
                                })
                                .is_ok());
                    }
                    WorkState::Unverified {
                        handle: Some(_), ..
                    } => retrying = true,
                    // The stop is held, so no start can pass it; a waiting work ends here.
                    WorkState::Accepted
                        if self
                            .end_stopped_wait(network, work_id)
                            .await
                            .map_err(crate::tools::uncertain)? =>
                    {
                        cancelled = true
                    }
                    _ => waiting_for_start = true,
                }
                self.publish_changed(network, &record.conversation, Changed::Work(work_id));
            }
            _ => {}
        }
        let call_network = network.to_owned();
        let conversation = record.conversation.clone();
        let call_work = work_id.to_owned();
        let children = self
            .store
            .call("work.children", move |store| {
                let network = call_network.as_str();
                let mut children = Vec::new();
                for work_id in store.work_ids(network, &conversation)? {
                    if !store
                        .work_record(&work_id)?
                        .is_some_and(|child| live(&child))
                    {
                        continue;
                    }
                    let Some(work) = store.work(network, &work_id)? else {
                        continue;
                    };
                    if work.parent.as_deref() == Some(call_work.as_str()) {
                        children.push(work.work_id);
                    }
                }
                Ok(children)
            })
            .await
            .map_err(|error| {
                if recorded {
                    crate::tools::uncertain(error)
                } else {
                    error
                }
            })?;
        let execution = if children.is_empty() {
            match &record.state {
                _ if cancelled => Execution::Applied,
                WorkState::Finished { .. } => Execution::NotStarted,
                WorkState::Unverified { .. } => Execution::Unknown,
                _ => Execution::Pending,
            }
        } else {
            Execution::Pending
        };
        for child in children {
            Box::pin(self.interrupt_work(network, &child))
                .await
                .map_err(crate::tools::uncertain)?;
        }
        Ok(execution.with(Approval::Unknown).result(
            json!({"work_id":work_id,"interrupt_requested":true,"confirmed":false,"waiting_for_start":waiting_for_start,"retrying":retrying}),
        ))
    }

    /// Stops a work wherever it runs. A stop for another device is stored first and delivered
    /// until that device takes it or the work ends.
    pub(super) async fn stop_work(
        self: &Arc<Self>,
        network: &str,
        scope: &str,
        work_id: &str,
    ) -> Result<Value> {
        Ok(self.stop_work_outcome(network, scope, work_id).await?.value)
    }

    pub(super) async fn stop_work_outcome(
        self: &Arc<Self>,
        network: &str,
        scope: &str,
        work_id: &str,
    ) -> Result<crate::tools::ToolOutcome> {
        use crate::tools::{Approval, Execution};
        let call_network = network.to_owned();
        let call_scope = scope.to_owned();
        let call_work = work_id.to_owned();
        let target = self
            .store
            .call("work.stop_target", move |store| {
                let work_target = store
                    .work(&call_network, &call_work)?
                    .filter(|work| work.conversation_id == call_scope)
                    .map(|work| work.target_node);
                work_target
                    .or(store
                        .dispatch(&call_work)?
                        .filter(|dispatch| {
                            dispatch.spec.conversation == call_scope
                                && dispatch.state == DispatchState::Pending
                        })
                        .map(|dispatch| dispatch.spec.target))
                    .context("work not found in this conversation")
            })
            .await?;
        if target == self.identity.device_id()? {
            return self.interrupt_work_outcome(network, work_id).await;
        }
        let at = now_ms();
        let request = StopRequest {
            work_id: work_id.into(),
            conversation: scope.into(),
            target,
            requested_at_ms: at,
            deadline_ms: at + STOP_DELIVERY_TIMEOUT.as_millis() as i64,
            timed_out: false,
        };
        self.hold_stop(&request).await?;
        if self.stop_attempt_due(work_id) {
            match tokio::time::timeout(STOP_ATTEMPT_TIMEOUT, self.deliver_stop(network, &request))
                .await
            {
                Ok(Ok(reply)) => {
                    if reply["admission"]["state"] == "owner_accepted" {
                        self.drop_stop(work_id)
                            .await
                            .map_err(crate::tools::uncertain)?;
                    }
                    self.publish_changed(network, scope, Changed::Work(work_id));
                    return Ok(Execution::Pending.with(Approval::Unknown).result(reply));
                }
                failed => tracing::debug!(?failed, "stop request waits for its device"),
            }
        }
        self.publish_changed(network, scope, Changed::Work(work_id));
        Ok(Execution::Pending.with(Approval::Unknown).result(
            json!({"work_id":work_id,"interrupt_requested":true,"confirmed":false,"waiting_for_device":true}),
        ))
    }

    async fn deliver_stop(&self, network: &str, request: &StopRequest) -> Result<Value> {
        let call_network = network.to_owned();
        let held = request.clone();
        let command = self
            .store
            .call("work.stop_command", move |store| {
                store.peer_stop_command(&call_network, &held)
            })
            .await?;
        let command_id = command.envelope.command_id.clone();
        let reply = self
            .peer_request(
                network,
                &command.target_node,
                json!({"type":"interrupt_work","command":command.envelope}),
            )
            .await?;
        ensure!(
            reply["admission"]["command_id"] == command_id && reply["work_id"] == request.work_id,
            "stop answer belongs to another command"
        );
        let state = reply["admission"]["state"]
            .as_str()
            .context("stop answer had no admission state")?;
        ensure!(
            matches!(state, "saved" | "waiting_dependencies" | "owner_accepted"),
            "stop was not accepted: {}",
            reply["rejected"].as_str().unwrap_or(state)
        );
        Ok(reply)
    }

    /// Retries waiting dispatches and the stops held for other devices' works.
    pub(super) async fn deliver_work_requests(self: &Arc<Self>, network: &str) -> Result<()> {
        let dispatches = self
            .store
            .call("work.pending_dispatches", |store| {
                store.pending_dispatches()
            })
            .await?;
        self.notify_stuck_works(network).await;
        for dispatch in dispatches {
            let lane = format!("dispatch_worker:{network}:{}", dispatch.spec.work_id);
            let Some(guard) = self.peer_delivery_locks.try_lock(&lane) else {
                continue;
            };
            let (node, network) = (self.clone(), network.to_owned());
            tokio::spawn(async move {
                let _guard = guard;
                if let Err(error) = node
                    .offer_dispatch(&network, &dispatch, true)
                    .await
                    .and_then(|answer| answer.map(drop))
                {
                    tracing::debug!(%error, "dispatch waits for its target");
                }
            });
        }
        let local = self.identity.device_id()?;
        let stops = self
            .store
            .call("work.remote_stops", |store| store.stop_requests())
            .await?;
        for request in stops.into_iter().filter(|request| request.target != local) {
            let lane = format!("stop_worker:{network}:{}", request.work_id);
            let Some(guard) = self.peer_delivery_locks.try_lock(&lane) else {
                continue;
            };
            let (node, network) = (self.clone(), network.to_owned());
            tokio::spawn(async move {
                let _guard = guard;
                if let Err(error) = node.deliver_held_stop(&network, request).await {
                    tracing::debug!(%error, "stop waits for its target");
                }
            });
        }
        Ok(())
    }

    /// What a bot cannot leave by waiting, it is told once: a dispatch its device has not taken,
    /// and a result only the user can settle. Neither changes the dispatch or the work.
    async fn notify_stuck_works(self: &Arc<Self>, network: &str) {
        let (identity, call_network) = (self.identity.clone(), network.to_owned());
        let written = self
            .store
            .call("work.notify_stuck_works", move |store| {
                let now = now_ms();
                let mut written = store.notify_waiting_dispatches(&identity, &call_network, now)?;
                written.extend(store.notify_unverified_works(&identity, &call_network, now)?);
                Ok(written)
            })
            .await;
        match written {
            Ok(written) => {
                for record in written {
                    tracing::info!(
                        event = "work.bot_notified",
                        conversation_id = record.conversation_id,
                        change_id = record.change_id,
                        "told the bot once about a work that waits on a device or on the user"
                    );
                    self.publish_changed(
                        network,
                        &record.conversation_id,
                        Changed::Event(&record.event_hash),
                    );
                }
            }
            Err(error) => tracing::debug!(%error, "work notices wait"),
        }
    }

    /// Delivers a stop until its device takes it, which then holds it itself, or the work ends.
    /// A lost reply only means the device is asked again, where a stop is a no-op. Past its
    /// deadline the request shows as still trying; it is never given up.
    async fn deliver_held_stop(
        self: &Arc<Self>,
        network: &str,
        mut request: StopRequest,
    ) -> Result<()> {
        let work_id = request.work_id.clone();
        let call_network = network.to_owned();
        let conversation = request.conversation.clone();
        let call_work = work_id.clone();
        let ended = self
            .store
            .call("work.stop_ended", move |store| {
                Ok(store.work(&call_network, &call_work)?.is_some_and(|work| {
                    work.conversation_id == conversation
                        && work.outcome.is_some_and(WorkOutcome::is_provably_destroyed)
                }) || store
                    .dispatch(&call_work)?
                    .is_some_and(|dispatch| dispatch.state.is_provably_destroyed()))
            })
            .await?;
        if !ended && !request.timed_out && now_ms() >= request.deadline_ms {
            request.timed_out = true;
            let held = request.clone();
            self.store
                .call("work.update_stop", move |store| {
                    store.save_stop_request(&held)
                })
                .await?;
            self.publish_changed(network, &request.conversation, Changed::Work(&work_id));
        }
        if !ended {
            if !self.stop_attempt_due(&work_id) {
                return Ok(());
            }
            let reply =
                tokio::time::timeout(STOP_ATTEMPT_TIMEOUT, self.deliver_stop(network, &request))
                    .await
                    .map_err(|_| {
                        crate::net::Unanswered::error("stop request timed out".into())
                    })??;
            if reply["admission"]["state"] != "owner_accepted" {
                return Ok(());
            }
        }
        self.drop_stop(&work_id).await?;
        self.publish_changed(network, &request.conversation, Changed::Work(&work_id));
        Ok(())
    }

    /// A new connection gets the next epoch and has every live work read again; a lost one
    /// leaves the running works waiting for that read.
    async fn on_connection(self: &Arc<Self>, connected: bool) -> Result<()> {
        if connected {
            let epoch = self
                .store
                .call("work.codex_epoch", |store| store.next_codex_epoch())
                .await;
            self.codex
                .connected(*epoch.as_ref().unwrap_or(&self.codex.epoch()));
            epoch?;
        } else {
            self.drop_codex_requests().await?;
        }
        let Some(network) = self
            .store
            .call("work.network", |store| store.network())
            .await?
        else {
            return Ok(());
        };
        let records = self
            .store
            .call("work.records", |store| store.open_work_records())
            .await?;
        for record in records
            .into_iter()
            .filter(|record| live(record) && on_app_server(self, record))
        {
            if connected {
                if let Err(error) = self.probe_work(&network, &record.work_id, false).await {
                    tracing::debug!(%error, "work probe after reconnect failed");
                }
            } else if record.state.handle().is_some()
                && record
                    .state
                    .thread()
                    .is_none_or(|thread| self.codex.user_thread(thread).is_none())
            {
                self.signal_work(&network, &record.work_id, Signal::Disconnected)
                    .await?;
            }
        }
        // The probes found which threads are on the user's own Codex.
        if connected {
            self.observe_live_threads().await;
        }
        Ok(())
    }

    /// Applies an App Server notification to the works whose turn it is about.
    async fn route_turn_event(self: &Arc<Self>, network: &str, event: Value) -> Result<()> {
        let turn = codex_server::turn_event(&event);
        let Some(thread) = turn.thread else {
            return Ok(());
        };
        if !turn.boundary && turn.turn.is_none() {
            return Ok(());
        }
        let call_thread = thread.to_owned();
        let records = self
            .store
            .call("work.records_on_thread", move |store| {
                store.work_records_on_thread(&call_thread)
            })
            .await?;
        // A turn on the thread of a send not seen in time may be that send; reading the thread
        // tells, and settles the work if so.
        if turn.boundary {
            let unseen: Vec<_> = records
                .iter()
                .filter(|record| {
                    matches!(
                        &record.state,
                        WorkState::Unverified {
                            handle: None,
                            probe: true,
                            ..
                        }
                    ) && record.state.thread() == Some(thread)
                })
                .map(|record| record.work_id.clone())
                .collect();
            for work_id in unseen {
                if let Err(error) = Box::pin(self.probe_work(network, &work_id, true)).await {
                    tracing::debug!(%error, work_id, "an unseen send waits for the next probe");
                }
            }
        }
        let works: Vec<_> = records
            .into_iter()
            .filter(|record| {
                record
                    .state
                    .handle()
                    .is_some_and(|h| h.thread_id == thread && Some(h.turn_id.as_str()) == turn.turn)
            })
            .collect();
        let target_node = self.identity.device_id()?;
        // A send steered into a running turn shares it with the work that started it.
        for record in works {
            self.observe_work_tools(&record.work_id, &event);
            self.publish_progress(
                network,
                json!({"type":"native_progress","conversation_id":record.conversation,"work_id":record.work_id,
                    "target_node":target_node,"sequence":self.progress_sequence.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
                    "progress":observation::native_progress(&event)}),
            );
            if let Some(signal) = turn.signal.clone() {
                self.signal_work(network, &record.work_id, signal).await?;
            }
        }
        Ok(())
    }

    pub(super) fn start_codex(self: &Arc<Self>, mut events: vibeface_bridge::codex::EventReceiver) {
        let node = self.clone();
        if let Err(error) = self.background_tasks.spawn(async move {
            // Known before the first connect, so requests on these threads come back to the Node
            // before the client reports its threads observed.
            node.observe_live_threads().await;
            node.codex.start();
            let mut cached_network: Option<String> = None;
            while let Some(event) = events.recv().await {
                let applied = match event {
                    ExecEvent::Request(request) => {
                        node.on_codex_request(&request).await;
                        Ok(())
                    }
                    ExecEvent::Observed => node.close_lost_questions().await,
                    ExecEvent::Connected => node.on_connection(true).await,
                    ExecEvent::Disconnected => node.on_connection(false).await,
                    ExecEvent::Message(message) => {
                        node.triage_app_server(&message);
                        let network = if let Some(ref net) = cached_network {
                            Ok(Some(net.clone()))
                        } else {
                            let loaded = node.store.call("work.network", |store| store.network()).await;
                            if let Ok(Some(ref net)) = loaded {
                                cached_network = Some(net.clone());
                            }
                            loaded
                        };
                        match network {
                            Ok(Some(network)) => node.route_turn_event(&network, message).await,
                            other => other.map(|_| ()),
                        }
                    }
                };
                if let Err(error) = applied {
                    tracing::warn!(event = "app_server.event_failed", %error, "could not apply an App Server event");
                }
            }
        }) {
            tracing::debug!(%error, "App Server event worker skipped while the Node is shutting down");
        }
    }
}

#[cfg(test)]
mod directory_tests {
    use super::*;

    #[test]
    fn dispatch_directory_errors_keep_their_admission_classification() -> Result<()> {
        let directory = std::env::temp_dir().join(format!(
            "vibeface-dispatch-directory-{}",
            uuid::Uuid::new_v4()
        ));
        let allowed = directory.join("allowed");
        std::fs::create_dir_all(&allowed)?;
        let file = allowed.join("file");
        std::fs::write(&file, b"")?;
        let store = Store::open(":memory:")?;
        let settings = WorkDispatchSettings {
            identity: LocalIdentity::generate(),
            data_dir: directory.join("data"),
            roots: vec![allowed],
            manager: None,
            providers: Default::default(),
        };
        let mut request = WorkRequest {
            work_id: "work".into(),
            conversation: "conversation".into(),
            trigger: "message:message".into(),
            target: "target".into(),
            dispatcher: "dispatcher".into(),
            call_ref: "call".into(),
            kind: RequestedWorkKind::Task,
            model: None,
            cwd: file.to_str().context("file")?.into(),
            title: "work".into(),
            prompt: "work".into(),
            continues: None,
            parent: None,
            thread: None,
        };
        let file_error =
            Runtime::authorize_dispatch(&store, "network", &request, WorkKind::Task, &settings)
                .unwrap_err();
        assert_eq!(file_error.to_string(), "execution path must be a directory");
        assert!(file_error.is::<AdmissionRejected>());
        assert!(!file_error.is::<std::io::Error>());

        request.cwd = directory.to_str().context("outside")?.into();
        let outside =
            Runtime::authorize_dispatch(&store, "network", &request, WorkKind::Task, &settings)
                .unwrap_err();
        assert!(outside.is::<AdmissionRejected>());
        assert_eq!(
            outside.to_string(),
            "execution path is outside configured roots; ask the user to allow its folder with propose_provider_config roots"
        );

        request.cwd = directory
            .join("missing")
            .to_str()
            .context("missing")?
            .into();
        let missing =
            Runtime::authorize_dispatch(&store, "network", &request, WorkKind::Task, &settings)
                .unwrap_err();
        assert!(missing.is::<AdmissionRejected>());
        assert!(!missing.is::<std::io::Error>());
        assert!(
            missing
                .to_string()
                .starts_with("execution path is invalid:")
        );

        request.cwd = "relative/path".into();
        let relative =
            Runtime::authorize_dispatch(&store, "network", &request, WorkKind::Task, &settings)
                .unwrap_err();
        assert!(relative.is::<AdmissionRejected>());
        assert_eq!(
            relative.to_string(),
            "execution path must be an absolute directory"
        );
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }
}
