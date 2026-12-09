#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

use super::*;
use crate::clock::now_ms;
use crate::{
    scheduler::dispatch_row,
    scheduling::{Trigger, TriggerError, TriggerTag},
    store::{
        bot_settings::{ChangeRequest, bot_message_id, change_id},
        bots::created_bot_id,
    },
    tools::{Approval, Effect, Execution, FailureStage, Tool, ToolFailure, ToolOutcome, uncertain},
    work::{RequestedWorkKind, WorkRequest, WorkSpec},
};

/// Dispatch hints used to select the provider of an existing execution or a new work.
pub(super) struct ExecutionProviderRequest<'a> {
    pub(super) agent: Option<Provider>,
    pub(super) thread: Option<&'a str>,
    pub(super) continues: Option<&'a str>,
}

/// The store transaction rolls back on business rejection. A lost writer reply,
/// publication failure, or database failure cannot certify the commit to the caller.
impl crate::store::StoreActor {
    pub(super) async fn tool_transaction<T: Send + 'static>(
        &self,
        operation: &'static str,
        f: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.call(operation, move |store| Ok(f(store)))
            .await
            .map_err(|error| {
                if matches!(
                    error.downcast_ref::<crate::store::actor::StoreCallError>(),
                    Some(crate::store::actor::StoreCallError::NotAdmitted)
                ) {
                    error
                } else {
                    uncertain(error)
                }
            })?
            .map_err(|error| {
                if error.is::<rusqlite::Error>() {
                    uncertain(error)
                } else {
                    error
                }
            })
    }
}

fn workspace_call_id(
    network: &str,
    conversation: &str,
    trigger: &str,
    call_ref: &str,
) -> Result<String> {
    Ok(format!(
        "workspace-{}",
        crate::crypto::digest(&serde_json::to_vec(&(
            network,
            conversation,
            trigger,
            call_ref
        ))?)
    ))
}

fn terminal_execution(outcome: crate::model::WorkOutcome) -> Execution {
    use crate::model::WorkOutcome::*;
    match outcome {
        Completed | Failed | Interrupted => Execution::Completed,
        Rejected => Execution::NotStarted,
        Unverified => Execution::Unknown,
    }
}

pub(super) fn work_execution(state: &crate::work::WorkState) -> Execution {
    use crate::work::WorkState::*;
    match state {
        Accepted | Starting { .. } => Execution::Pending,
        Running { .. } | Interrupting { .. } => Execution::Started,
        Finished { outcome } => terminal_execution(*outcome),
        Unverified { .. } => Execution::Unknown,
    }
}

fn projection_execution(work: &crate::model::WorkProjection) -> Execution {
    use crate::model::WorkStatus::*;
    match (work.outcome, work.state) {
        (Some(outcome), _) => terminal_execution(outcome),
        (None, Accepted) => Execution::Pending,
        (None, Running) if work.phase.is_none() => Execution::Pending,
        (None, Running | Interrupting) => Execution::Started,
        (None, Unverified | Finished) => Execution::Unknown,
    }
}

fn dispatch_outcome(dispatch: &crate::work::Dispatch) -> ToolOutcome {
    use crate::work::DispatchState::*;
    let execution = match dispatch.state {
        Pending | Accepted => Execution::Pending,
        Rejected { .. } => Execution::NotStarted,
        Unverified { .. } => Execution::Unknown,
    };
    execution
        .with(Approval::Unknown)
        .result(dispatch_row(dispatch))
}

impl Runtime {
    /// The one entry for coordination tools: Cursor MCP and `vibeface tool` both land here.
    pub async fn tool(
        self: &Arc<Self>,
        access: AgentAccess,
        name: &str,
        args: Value,
    ) -> Result<Value> {
        let conversation_id = access.conversation_id().to_owned();
        let asked_work = args["work_id"].as_str().map(str::to_owned);
        let mut stage = FailureStage::Authorization;
        let result = match Tool::invocation(name, args.clone()) {
            Ok((tool, args)) => self
                .run_tool(access, tool, args.clone(), &mut stage)
                .await
                .map(|outcome| outcome.into_response(tool.name(), &args))
                .map_err(|error| ToolFailure::new(tool.name(), &args, stage, &error).into()),
            Err(error) => {
                Err(ToolFailure::new(name, &args, FailureStage::Validation, &error).into())
            }
        };
        let conversation_id = Some(conversation_id.as_str());
        match &result {
            Ok(value) => {
                let work_id = value["work_id"].as_str().or(asked_work.as_deref());
                tracing::info!(
                    event = "agent.tool",
                    conversation_id,
                    work_id,
                    tool = name,
                    "agent called {name}"
                )
            }
            Err(error) => {
                tracing::warn!(event = "agent.tool_failed", conversation_id, work_id = asked_work.as_deref(), tool = name, error = %format!("{error:#}"), "agent call {name} failed")
            }
        }
        result
    }

    async fn run_tool(
        self: &Arc<Self>,
        access: AgentAccess,
        tool: Tool,
        args: Value,
        stage: &mut FailureStage,
    ) -> Result<ToolOutcome> {
        if access.work_id().is_some() {
            return self.run_work_tool(&access, tool, &args, stage).await;
        }
        let _work = self.maintenance.enter()?;
        let scope = access.conversation_id().to_owned();
        self.require_conversation(access.network_id(), &scope)
            .await?;
        let name = tool.name();
        ensure!(
            tool.effect() == Effect::Read || access.invocation().is_some(),
            Execution::NotStarted
                .with(Approval::Denied)
                .failure(anyhow::anyhow!(
                    "work changes require a live agent invocation"
                ))
        );
        let job = if let Some(manager) = access.invocation() {
            Some(
                {
                    let arg0 = (scope).to_owned();
                    let arg1 = (manager.trigger()).to_owned();
                    self.store
                        .call("agent_tools.scheduler_job", move |store| {
                            store.scheduler_job(&arg0, &arg1)
                        })
                        .await
                }?
                .context("this turn is not running here")?,
            )
        } else {
            None
        };
        let mut kind = job.as_ref().map(|job| job.tool_kind());
        let health_turn = job
            .as_ref()
            .is_some_and(|job| crate::scheduling::health_turn(&job.trigger));
        if let Some(kind) = kind {
            ensure!(
                tool.effect().offered(kind),
                Execution::NotStarted
                    .with(Approval::Denied)
                    .failure(anyhow::anyhow!("{name} is not offered in a {kind:?} turn"))
            );
        }
        ensure!(
            !health_turn || super::health::health_turn_tool(tool),
            Execution::NotStarted
                .with(Approval::Denied)
                .failure(anyhow::anyhow!(
                    "a health reminder's turn does not dispatch, control or wake work"
                ))
        );
        if matches!(tool, Tool::ReadLogs | Tool::ReadHealth) {
            let allowed = match &job {
                Some(job) => {
                    self.diagnostics_turn(access.network_id(), &scope, &job.trigger)
                        .await?
                }
                None => false,
            };
            ensure!(
                allowed,
                Execution::NotStarted
                    .with(Approval::Denied)
                    .failure(anyhow::anyhow!(
                        "{name} is for the primary bot, in a turn a managing device's own message or this device's health reminder started"
                    ))
            );
        }
        let _lease = match access.invocation() {
            Some(invocation) => Some(
                tokio::time::timeout(Duration::from_secs(20), self.manager_tool_lease(invocation))
                    .await
                    .context("agent tool admission timed out")??,
            ),
            None => None,
        };
        *stage = FailureStage::Execution;
        let network = access.network_id();
        if let Some(manager) = access.invocation() {
            let network = network.to_owned();
            let scope = scope.clone();
            let manager = manager.clone();
            let args = args.clone();
            kind = self
                .store
                .call("agent_tools.validate_scope", move |store| {
                    let job = store
                        .scheduler_job(&scope, manager.trigger())?
                        .context("this turn is not running here")?;
                    if let crate::scheduling::SessionScope::WorkspaceTask { task_id } = &job.scope {
                        let task = store
                            .workspace_task(&network, task_id)?
                            .context("task not found")?;
                        ensure!(
                            !task.reply_only || tool.effect() == Effect::Read,
                            Execution::NotStarted
                                .with(Approval::Denied)
                                .failure(anyhow::anyhow!(
                                    "reply-only tasks cannot dispatch or control other work"
                                ))
                        );
                        if task.reply_only {
                            kind = None;
                        }
                    }
                    if matches!(tool, Tool::InterruptWork | Tool::BindWork | Tool::WaitWork)
                        && let Some(work_id) = args["work_id"].as_str()
                    {
                        ensure!(
                            store.scheduler_work_in_scope(&network, &job, work_id)?,
                            Execution::NotStarted
                                .with(Approval::Denied)
                                .failure(anyhow::anyhow!("work is outside this task scope"))
                        );
                    }
                    if matches!(tool, Tool::DispatchWork | Tool::TrackWork) {
                        for key in ["continues", "parent"] {
                            if let Some(work_id) = args[key].as_str() {
                                ensure!(
                                    store.scheduler_work_in_scope(&network, &job, work_id)?,
                                    Execution::NotStarted.with(Approval::Denied).failure(
                                        anyhow::anyhow!("work is outside this task scope")
                                    )
                                );
                            }
                        }
                    }
                    if matches!(
                        tool,
                        Tool::DispatchWork | Tool::TrackWork | Tool::HandOverSession
                    ) && let Some(thread) = args[if tool == Tool::HandOverSession {
                        "session_id"
                    } else {
                        "thread"
                    }]
                    .as_str()
                    {
                        ensure!(
                            store.scheduler_native_in_scope(&network, &job, thread)?,
                            Execution::NotStarted
                                .with(Approval::Denied)
                                .failure(anyhow::anyhow!(
                                    "native session is outside this task scope"
                                ))
                        );
                    }
                    Ok(kind)
                })
                .await?;
        }
        let read = match tool {
            Tool::WorkspaceState | Tool::WorkspaceHistory | Tool::WorkspaceCommand => {
                return self.agent_workspace(&access, &scope, tool, &args).await;
            }
            Tool::PlanTasks => return self.agent_plan_tasks(&access, &scope, &args).await,
            Tool::DelegateTask => return self.agent_delegate_task(&access, &scope, &args).await,
            Tool::TaskGate => return self.agent_task_gate(&access, &scope, &args).await,
            Tool::Search => Tool::search(args, kind, health_turn),
            Tool::Describe => Tool::describe(args, kind, health_turn),
            Tool::Call => unreachable!("discovery calls are resolved before admission"),
            Tool::WorkNote | Tool::AskDispatcher => {
                bail!("{name} belongs to a dispatched work's own access")
            }
            Tool::HistorySearch | Tool::HistoryRead => {
                self.agent_history(&access, &scope, tool, &args).await
            }
            Tool::Nodes => {
                self.rpc_inner(
                    Access::Agent(access.clone()),
                    Ok(crate::command::BusinessCommand::Nodes(
                        crate::command::BusinessParams::empty(),
                    )),
                )
                .await
            }
            Tool::Context => self.agent_context(&access, &scope, &args).await,
            // Dispatches the DAG does not name yet are listed too, so none is sent twice.
            Tool::WorkStatus => {
                let (works, dispatches) = {
                    let access = access.clone();
                    let network = network.to_owned();
                    let scope = scope.clone();
                    self.store
                        .call("agent_tools.work_status", move |store| {
                            let job = access
                                .invocation()
                                .map(|manager| {
                                    store
                                        .scheduler_job(&scope, manager.trigger())?
                                        .context("this turn is not running here")
                                })
                                .transpose()?;
                            let works = store
                                .works(&network, &scope)?
                                .into_iter()
                                .filter_map(|work| {
                                    match job
                                        .as_ref()
                                        .map(|job| {
                                            store.scheduler_work_in_scope(
                                                &network,
                                                job,
                                                &work.work_id,
                                            )
                                        })
                                        .transpose()
                                    {
                                        Ok(Some(false)) => None,
                                        Ok(_) => Some(Ok(work)),
                                        Err(error) => Some(Err(error)),
                                    }
                                })
                                .collect::<Result<Vec<_>>>()?;
                            let dispatches = store
                                .undelivered_dispatches(&network, &scope)?
                                .into_iter()
                                .filter_map(|dispatch| {
                                    match job
                                        .as_ref()
                                        .map(|job| {
                                            store.scheduler_work_in_scope(
                                                &network,
                                                job,
                                                &dispatch.spec.work_id,
                                            )
                                        })
                                        .transpose()
                                    {
                                        Ok(Some(false)) => None,
                                        Ok(_) => Some(Ok(dispatch)),
                                        Err(error) => Some(Err(error)),
                                    }
                                })
                                .collect::<Result<Vec<_>>>()?;

                            Ok((works, dispatches))
                        })
                        .await?
                };
                return work_status(&works, &dispatches, &args);
            }
            Tool::CallLookup => {
                return self
                    .call_lookup(&access, &scope, field(&args, "call_ref")?)
                    .await;
            }
            Tool::Recall => {
                let query = args["query"].as_str().map(str::to_lowercase);
                let manager = access.invocation();
                let network = network.to_owned();
                let scope = scope.clone();
                let manager = manager.cloned();
                self.store
                    .call("agent_tools.recall", move |store| {
                        let mut notes: Vec<_> = store
                            .memories(&network, &scope)?
                            .into_iter()
                            .filter(|note| {
                                query
                                    .as_ref()
                                    .is_none_or(|query| note.text.to_lowercase().contains(query))
                            })
                            .collect();
                        let mut staged = Vec::new();
                        if let Some(manager) = manager {
                            for mutation in store.staged_memory_overlay(
                                &scope,
                                manager.trigger(),
                                manager.attempt_id(),
                            )? {
                                notes.retain(|note| note.memory_id != mutation.memory_id);
                                if let Some(text) = mutation.after {
                                    if query
                                        .as_ref()
                                        .is_none_or(|query| text.to_lowercase().contains(query))
                                    {
                                        notes.push(crate::model::MemoryEntry {
                                            memory_id: mutation.memory_id.clone(),
                                            text: text.clone(),
                                        });
                                        staged.push(json!({
                                            "memory_id": mutation.memory_id,
                                            "text": text,
                                            "state": "staged"
                                        }));
                                    }
                                } else {
                                    staged.push(json!({
                                        "memory_id": mutation.memory_id,
                                        "state": "staged_forget"
                                    }));
                                }
                            }
                        }
                        Ok(json!({ "memory": notes, "staged": staged }))
                    })
                    .await
            }
            Tool::FetchUrl => crate::fetch::fetch_url(field(&args, "url")?).await,
            Tool::ReadLogs | Tool::ReadHealth => {
                let mut args = args.clone();
                let node = match args.as_object_mut().and_then(|args| args.remove("node")) {
                    None => None,
                    Some(Value::String(node)) => Some(node),
                    Some(_) => anyhow::bail!("node must be a member Node's device ID"),
                }
                .filter(|node| self.identity.device_id().ok().as_ref() != Some(node));
                let kind = if tool == Tool::ReadLogs {
                    "read_logs"
                } else {
                    "read_health"
                };
                match node {
                    Some(node) => {
                        self.peer_request(
                            access.network_id(),
                            &node,
                            json!({"type":kind,"args":args}),
                        )
                        .await
                    }
                    None if tool == Tool::ReadLogs => {
                        let dir = self.data_dir.clone();
                        tokio::task::spawn_blocking(move || super::health::read_logs(&dir, &args))
                            .await?
                    }
                    None => self.read_health().await,
                }
            }
            Tool::ListBots => {
                let now = now_ms();
                let network = network.to_owned();
                let scope = scope.clone();
                self.store.call("agent_tools.listbots", move |store| {

                let mut bots = Vec::new();
                for bot in store.bots(&network)? {
                    let schedules: Vec<_> = store
                        .schedules(&network, &bot.conversation_id)?
                        .iter()
                        .filter(|entry| crate::scheduling::ahead(&entry.schedule, now))
                        .map(|entry| {
                            json!({"name":entry.schedule.name,"every_minutes":entry.schedule.every_minutes,
                                "enabled":entry.schedule.enabled,
                                "next_run_at_ms":crate::scheduling::next_run(&entry.schedule, now)})
                        })
                        .collect();
                    let instructions: String = bot.instructions.chars().take(200).collect();
                    bots.push(
                        json!({"conversation_id":bot.conversation_id,"bot_id":bot.bot_id,
                        "name":bot.name,"instructions":instructions,
                        "instructions_truncated":instructions.len() < bot.instructions.len(),
                        "project":bot.project,"models":bot.models,"reasoning_efforts":bot.reasoning_efforts,"skills":bot.skills,"uses_all_skills":bot.skills.is_none(),"avatar":bot.shown_avatar(),
                        "schedules":schedules,"this_bot":bot.conversation_id == scope}),
                    );
                }
                Ok(json!({ "bots": bots }))
            }).await
            }
            Tool::ReadBot => {
                let network = network.to_owned();
                let bot = field(&args, "bot")?.to_owned();
                self.store
                    .call("agent_tools.read_bot", move |store| {
                        read_bot(store, &network, &bot, now_ms())
                    })
                    .await
            }
            Tool::ListSessions => {
                let network = network.to_owned();
                let scope = scope.clone();
                let access = access.clone();
                let args = args.clone();
                self.store
                    .call("agent_tools.listsessions", move |store| {
                        let job = access
                            .invocation()
                            .map(|manager| {
                                store
                                    .scheduler_job(&scope, manager.trigger())?
                                    .context("this turn is not running here")
                            })
                            .transpose()?;
                        let mut sessions = store
                            .attributed_sessions(&network, &scope)?
                            .into_iter()
                            .filter_map(|session| {
                                match job
                                    .as_ref()
                                    .map(|job| {
                                        store.scheduler_native_in_scope(
                                            &network,
                                            job,
                                            session["session_id"].as_str().unwrap_or(""),
                                        )
                                    })
                                    .transpose()
                                {
                                    Ok(Some(false)) => None,
                                    Ok(_) => Some(Ok(session)),
                                    Err(error) => Some(Err(error)),
                                }
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let digests: Vec<_> = store
                            .list_session_digests(&network, Some(&scope), 64)?
                            .into_iter()
                            .filter_map(|digest| {
                                match job
                                    .as_ref()
                                    .map(|job| {
                                        store.scheduler_native_in_scope(
                                            &network,
                                            job,
                                            &digest.session_id,
                                        )
                                    })
                                    .transpose()
                                {
                                    Ok(Some(false)) => None,
                                    Ok(_) => Some(Ok(digest)),
                                    Err(error) => Some(Err(error)),
                                }
                            })
                            .collect::<Result<Vec<_>>>()?;
                        for session in &mut sessions {
                            let node_id = session["node"].as_str().unwrap_or("");
                            let session_id = session["session_id"].as_str().unwrap_or("");
                            if let Some(digest) = digests
                                .iter()
                                .find(|item| item.node == node_id && item.session_id == session_id)
                            {
                                session["digest"] = json!({
                                    "status": digest.status,
                                    "goal": digest.goal,
                                    "phase": digest.phase,
                                    "progress": digest.progress,
                                    "blockers": digest.blockers,
                                    "workspace_label": digest.workspace_label,
                                    "revision": digest.revision,
                                    "updated_at_ms": digest.updated_at_ms,
                                });
                            }
                        }
                        let mut listed = list_sessions(&sessions, &args)?;
                        if let Some(obj) = listed.as_object_mut() {
                            obj.insert("digests".into(), json!(digests));
                        }
                        Ok(listed)
                    })
                    .await
            }
            Tool::DeleteBot => {
                let manager = access
                    .invocation()
                    .context("deleting a bot requires an agent invocation")?;
                let (deleted, event) = {
                    let arg0 = (self.identity).to_owned();
                    let arg1 = (network).to_owned();
                    let arg2 = (scope).to_owned();
                    let arg3 = (manager.trigger()).to_owned();
                    let arg4 = (field(&args, "bot")?).to_owned();
                    self.store
                        .tool_transaction("agent_tools.delete_bot_in_turn", move |store| {
                            store.delete_bot_in_turn(&arg0, &arg1, &arg2, &arg3, &arg4, now_ms())
                        })
                        .await
                }?;
                if let Some(event) = &event {
                    self.bot_deleted(network, &deleted, &event.hash);
                }
                let effect = if event.is_some() {
                    Execution::Applied
                } else {
                    Execution::NotStarted
                };
                return Ok(effect.result(
                    json!({"conversation_id":deleted,"deleted":true,"written":event.is_some(),
                    "primary":({
                        let arg0 = (network).to_owned();
                        self.store.call("agent_tools.primary_bot", move |store| store.primary_bot(&arg0)).await
                    }.map_err(|error| effect.with(Approval::NotRequired).failure(error))?)}),
                ));
            }
            Tool::CreateBot => {
                let manager = access
                    .invocation()
                    .context("creating a bot requires an agent invocation")?;
                let call_ref = field(&args, "call_ref")?;
                let optional = |key: &str| args[key].as_str().filter(|value| !value.is_empty());
                let project = match (optional("project_node"), optional("project_cwd")) {
                    (Some(node), Some(cwd)) => Some(BotProject {
                        target_node: node.into(),
                        cwd: cwd.into(),
                    }),
                    (None, None) => None,
                    _ => bail!("give project_node and project_cwd together"),
                };
                let (bot_id, _) = created_bot_id(&scope, manager.trigger(), call_ref);
                let existing = {
                    let arg0 = (network).to_owned();
                    self.store
                        .call("agent_tools.bots", move |store| store.bots(&arg0))
                        .await
                }?
                .iter()
                .any(|bot| bot.bot_id == bot_id);
                if !existing && let Some(project) = &project {
                    self.validate_bot_project(network, project).await?;
                }
                let (bot, created) = {
                    let identity = self.identity.clone();
                    let network = network.to_owned();
                    let scope = scope.clone();
                    let trigger = manager.trigger().to_owned();
                    let call_ref = call_ref.to_owned();
                    let name = field(&args, "name")?.to_owned();
                    let instructions = optional("instructions").unwrap_or("").to_owned();
                    self.store
                        .tool_transaction("agent_tools.create_bot", move |store| {
                            store.create_bot_in_turn(
                                &identity,
                                &network,
                                &scope,
                                &trigger,
                                &call_ref,
                                (&name, &instructions, project),
                                now_ms(),
                            )
                        })
                        .await
                }?;
                if created {
                    self.publish_changed(
                        network,
                        &bot.conversation_id,
                        Changed::Event(&bot.event_hash),
                    );
                }
                return Ok(Execution::Applied.result(tool_bot(&bot)));
            }
            Tool::MessageBot => {
                let manager = access
                    .invocation()
                    .context("messaging a bot requires an agent invocation")?;
                let (message, receipt, written) = {
                    let arg0 = (self.identity).to_owned();
                    let arg1 = (network).to_owned();
                    let arg2 = (scope).to_owned();
                    let arg3 = (manager.trigger()).to_owned();
                    let arg4 = (field(&args, "call_ref")?).to_owned();
                    let arg5 = (field(&args, "bot")?).to_owned();
                    let arg6 = (field(&args, "text")?).to_owned();
                    let reply_to = args["reply_to"].as_str().map(str::to_owned);
                    self.store
                        .tool_transaction("agent_tools.message_bot", move |store| {
                            store.message_bot(
                                &arg0,
                                &arg1,
                                &arg2,
                                &arg3,
                                &arg4,
                                &arg5,
                                &arg6,
                                reply_to.as_deref(),
                                now_ms(),
                            )
                        })
                        .await
                }?;
                if written {
                    self.publish_changed(
                        network,
                        &receipt.conversation_id,
                        Changed::Event(&message.event_hash),
                    );
                    self.schedule_wakeup.notify_one();
                    self.outbox_wakeup.notify_one();
                }
                return Ok(Execution::Applied.result(json!({"message":message,"delivery":receipt})));
            }
            Tool::ReadSkill => {
                let id = field(&args, "skill_id")?;
                let skill = {
                    let arg0 = (network).to_owned();
                    let arg1 = (id).to_owned();
                    self.store
                        .call("agent_tools.skill", move |store| store.skill(&arg0, &arg1))
                        .await
                }?
                .with_context(|| format!("skill {id} not found"))?;
                let mut value = json!(skill);
                value["skill_id"] = json!(id);
                Ok(value)
            }
            Tool::UpdateProfile
            | Tool::ConfigureBot
            | Tool::SaveSkill
            | Tool::RemoveSkill
            | Tool::SaveSchedule
            | Tool::RemoveSchedule
            | Tool::Remind => {
                let manager = access
                    .invocation()
                    .context("bot changes require an agent invocation")?;
                let call_ref = field(&args, "call_ref")?.to_owned();
                let mut request = args;
                let fields = request
                    .as_object_mut()
                    .context("tool arguments must be an object")?;
                fields.remove("call_ref");
                fields.insert("tool".into(), json!(name));
                let request: ChangeRequest = serde_json::from_value(request).map_err(|error| {
                    anyhow::anyhow!("{error}. Provider and folders change only in Settings")
                })?;
                let provider = self
                    .settings_snapshot()
                    .manager
                    .context("this Node has no configured management SDK")?
                    .provider;
                let (record, written) = {
                    let arg0 = (self.identity).to_owned();
                    let arg1 = (network).to_owned();
                    let arg2 = (scope).to_owned();
                    let arg3 = (manager.trigger()).to_owned();
                    let arg4 = (call_ref).to_owned();
                    let arg5 = request;
                    let arg6 = provider;
                    self.store
                        .tool_transaction("agent_tools.change_bot", move |store| {
                            store.change_bot(
                                &arg0,
                                &arg1,
                                &arg2,
                                &arg3,
                                &arg4,
                                arg5,
                                arg6,
                                now_ms(),
                            )
                        })
                        .await
                }?;
                if written {
                    self.publish_changed(
                        network,
                        &record.conversation_id,
                        Changed::Event(&record.event_hash),
                    );
                }
                return Ok(Execution::Applied.result(json!(record)));
            }
            Tool::Remember | Tool::Forget => {
                let manager = access
                    .invocation()
                    .context("memory changes require an agent invocation")?;
                let call_ref = field(&args, "call_ref")?.to_owned();
                let mut request = args;
                let fields = request
                    .as_object_mut()
                    .context("tool arguments must be an object")?;
                fields.remove("call_ref");
                fields.insert("tool".into(), json!(name));
                let request: ChangeRequest =
                    serde_json::from_value(request).context("invalid memory mutation")?;
                {
                    let arg0 = (network).to_owned();
                    let arg1 = (scope).to_owned();
                    let arg2 = (manager.trigger()).to_owned();
                    let arg3 = (manager.attempt_id()).to_owned();
                    let arg4 = (call_ref).to_owned();
                    let arg5 = request;
                    return self
                        .store
                        .tool_transaction("agent_tools.stage_memory", move |store| {
                            store.stage_memory_outcome(
                                &arg0,
                                &arg1,
                                &arg2,
                                &arg3,
                                &arg4,
                                arg5,
                                now_ms(),
                            )
                        })
                        .await;
                }
            }
            Tool::TrackWork => return self.track_work(&access, &scope, &args).await,
            Tool::BindWork => {
                let report = serde_json::from_value(args["report"].clone())
                    .context("report must be a start report")?;
                return self
                    .bind_work(network, &scope, field(&args, "work_id")?, report)
                    .await;
            }
            Tool::WaitWork => {
                drop((_lease, _work));
                Ok(serde_json::to_value(self.ready(network, &args).await)?)
            }
            // Cursor MCP calls the same dispatch flow as the scoped CLI.
            Tool::DispatchWork => {
                let socket = self.codex.socket();
                let (access, scope) = (&access, scope.as_str());
                return vibeface_control::agent::dispatch(
                    &args,
                    |call_ref| async move { self.call_lookup(access, scope, &call_ref).await },
                    |args| async move { self.track_work(access, scope, &args).await },
                    |work_id, report| async move {
                        self.bind_work(network, scope, &work_id, report).await
                    },
                    |args| async move { Ok(self.ready(network, &args).await) },
                    Some(&socket),
                )
                .await
                .map_err(|error| {
                    if error.is::<vibeface_control::agent::UnconfirmedDispatch>() {
                        uncertain(error)
                    } else {
                        error
                    }
                });
            }
            Tool::InterruptWork => {
                let id = field(&args, "work_id")?;
                return self.stop_work_outcome(network, &scope, id).await;
            }
            Tool::ProposeProviderConfig => {
                let manager = access
                    .invocation()
                    .context("a proposal requires an agent invocation")?;
                return self
                    .propose_provider_config(network, &scope, manager.trigger(), args)
                    .await;
            }
            Tool::ApplyProviderConfig => {
                return self
                    .apply_provider_config(network, &scope, field(&args, "question_id")?)
                    .await;
            }
            Tool::HandOverSession => {
                let target = match (args["to"].as_str(), args["stop_following"] == true) {
                    (Some(bot), false) => Some(
                        {
                            let arg0 = (network).to_owned();
                            let arg1 = (bot).to_owned();
                            self.store
                                .call("agent_tools.find_bot", move |store| {
                                    store.find_bot(&arg0, &arg1)
                                })
                                .await
                        }?
                        .conversation_id,
                    ),
                    (None, true) => None,
                    _ => bail!("give either to or stop_following=true"),
                };
                return self
                    .hand_over_session(
                        network,
                        &scope,
                        field(&args, "node")?,
                        field(&args, "session_id")?,
                        field(&args, "version")?,
                        target.as_deref(),
                    )
                    .await;
            }
        }?;
        Ok(Execution::Read.result(read))
    }

    async fn agent_workspace(
        &self,
        access: &AgentAccess,
        conversation: &str,
        tool: Tool,
        args: &Value,
    ) -> Result<ToolOutcome> {
        let network = access.network_id();
        let access = access.clone();
        let conversation = conversation.to_owned();
        let args = args.clone();
        let identity = self.identity.clone();
        let query = move |store: &mut Store| {
            let network = access.network_id();
            let conversation = conversation.as_str();
            let args = &args;
            let mut written = None;
            let outcome = (|| -> Result<ToolOutcome> {
                let job = access
                    .invocation()
                    .map(|manager| {
                        store
                            .scheduler_job(conversation, manager.trigger())?
                            .context("this turn is not running here")
                    })
                    .transpose()?;
                if tool == Tool::WorkspaceCommand {
                    let manager = access
                        .invocation()
                        .context("workspace commands need a current Bot turn")?;
                    let job = job.as_ref().context("this turn is not running here")?;
                    let command: crate::workspace::WorkspaceCommand =
                        serde_json::from_value(args["command"].clone())?;
                    let command_id = workspace_call_id(
                        network,
                        conversation,
                        manager.trigger(),
                        field(args, "call_ref")?,
                    )?;
                    let receipt = store.workspace_agent_command(
                        &identity,
                        network,
                        job,
                        &command_id,
                        command,
                        now_ms(),
                    )?;
                    written = Some(receipt.event_hash.clone());
                    return Ok(Execution::Applied.result(json!(receipt)));
                }
                let own_task = job.as_ref().and_then(|job| match &job.scope {
                    crate::scheduling::SessionScope::WorkspaceTask { task_id } => {
                        Some(task_id.as_str())
                    }
                    _ => None,
                });
                let task_id = args["task_id"].as_str().or(own_task);
                let channel_id = args["channel_id"].as_str();
                let bot = store
                    .bot_for_conversation(network, conversation)?
                    .context("Bot not found")?;
                if let Some(task_id) = task_id {
                    let task = store
                        .workspace_task(network, task_id)?
                        .context("task not found")?;
                    let root = store
                        .workspace_task(network, &task.root_task_id)?
                        .context("root task not found")?;
                    if let Some(own_id) = own_task {
                        let own = store
                            .workspace_task(network, own_id)?
                            .context("task not found")?;
                        ensure!(
                            own.root_task_id == task.root_task_id,
                            "task is outside this root"
                        );
                    } else {
                        ensure!(
                            task.owner_bot == bot.bot_id || root.owner_bot == bot.bot_id,
                            "task is outside this Bot scope"
                        );
                    }
                    ensure!(
                        channel_id
                            .is_none_or(|channel| task.channel_id.as_deref() == Some(channel)),
                        "channel is outside this task"
                    );
                }
                if let Some(channel_id) = channel_id {
                    let state = store.workspace_state(network, Some(channel_id), None, 512)?;
                    ensure!(
                        state
                            .channels
                            .iter()
                            .any(|channel| channel.channel_id == channel_id
                                && channel.members.contains(&bot.bot_id)),
                        "Bot is outside this channel"
                    );
                }
                let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 512) as usize;
                if tool == Tool::WorkspaceState {
                    let mut state = store.workspace_state(network, channel_id, task_id, limit)?;
                    if task_id.is_none() && channel_id.is_none() {
                        let root_ids = state
                            .tasks
                            .iter()
                            .filter(|task| task.owner_bot == bot.bot_id)
                            .map(|task| task.root_task_id.clone())
                            .collect::<BTreeSet<_>>();
                        state
                            .tasks
                            .retain(|task| root_ids.contains(&task.root_task_id));
                        let task_ids = state
                            .tasks
                            .iter()
                            .map(|task| task.task_id.as_str())
                            .collect::<BTreeSet<_>>();
                        state
                            .assignments
                            .retain(|assignment| task_ids.contains(assignment.task_id.as_str()));
                        state
                            .channels
                            .retain(|channel| channel.members.contains(&bot.bot_id));
                        state
                            .inputs
                            .retain(|input| match &input.input.route.target {
                                crate::workspace::InputTarget::Task { task_id }
                                | crate::workspace::InputTarget::ChannelTask { task_id, .. } => {
                                    task_ids.contains(task_id.as_str())
                                }
                                crate::workspace::InputTarget::BotMain { bot_id } => {
                                    bot_id == &bot.bot_id
                                }
                                _ => false,
                            });
                    }
                    return Ok(Execution::Read.result(serde_json::to_value(state)?));
                }
                ensure!(
                    task_id.is_some() || channel_id.is_some(),
                    "workspace history requires a task or channel"
                );
                Ok(
                    Execution::Read.result(serde_json::to_value(store.workspace_history(
                        network,
                        channel_id,
                        task_id,
                        args["cursor"].as_str(),
                        limit,
                    )?)?),
                )
            })()?;
            Ok((outcome, written))
        };
        let (outcome, written) = if tool == Tool::WorkspaceCommand {
            self.store
                .tool_transaction("agent_tools.workspace", query)
                .await?
        } else {
            self.store.call("agent_tools.workspace", query).await?
        };
        if let Some(event_hash) = written {
            self.publish_changed(
                network,
                crate::workspace::WORKSPACE_SCOPE,
                Changed::Event(&event_hash),
            );
            self.schedule_wakeup.notify_one();
            self.outbox_wakeup.notify_one();
        }
        Ok(outcome)
    }

    async fn agent_plan_tasks(
        &self,
        access: &AgentAccess,
        scope: &str,
        args: &Value,
    ) -> Result<ToolOutcome> {
        #[derive(serde::Deserialize)]
        struct PlanNode {
            key: String,
            title: String,
            request: String,
            #[serde(default)]
            expected_result: Option<String>,
            #[serde(default)]
            depends_on: Vec<String>,
            #[serde(default)]
            owner_bot: Option<String>,
            #[serde(default)]
            provider: Option<String>,
            #[serde(default)]
            model: Option<String>,
            #[serde(default)]
            cwd: Option<String>,
        }
        let network = access.network_id().to_owned();
        let manager = access
            .invocation()
            .context("plan_tasks requires a current Bot turn")?
            .clone();
        let call_ref = field(args, "call_ref")?.to_owned();
        let nodes: Vec<PlanNode> = serde_json::from_value(args["tasks"].clone())
            .context("plan_tasks requires a non-empty tasks array")?;
        ensure!(
            !nodes.is_empty() && nodes.len() <= 12,
            "plan_tasks accepts 1 to 12 tasks"
        );
        let mut by_key = std::collections::BTreeMap::new();
        for (idx, node) in nodes.iter().enumerate() {
            ensure!(!node.key.trim().is_empty(), "task key must be non-empty");
            ensure!(
                by_key.insert(node.key.clone(), idx).is_none(),
                "duplicate task key '{}'",
                node.key
            );
        }
        // Topological sort among newly planned sibling nodes.
        let mut indegree = vec![0usize; nodes.len()];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
        for (idx, node) in nodes.iter().enumerate() {
            for dep in &node.depends_on {
                if let Some(&dep_idx) = by_key.get(dep) {
                    ensure!(
                        dep_idx != idx,
                        "task '{}' cannot depend on itself",
                        node.key
                    );
                    indegree[idx] += 1;
                    dependents[dep_idx].push(idx);
                }
            }
        }
        let mut queue: std::collections::VecDeque<usize> = indegree
            .iter()
            .enumerate()
            .filter_map(|(i, &d)| (d == 0).then_some(i))
            .collect();
        let mut order = Vec::with_capacity(nodes.len());
        while let Some(idx) = queue.pop_front() {
            order.push(idx);
            for &next in &dependents[idx] {
                indegree[next] -= 1;
                if indegree[next] == 0 {
                    queue.push_back(next);
                }
            }
        }
        ensure!(
            order.len() == nodes.len(),
            "plan_tasks dependencies contain a cycle"
        );

        let roots = Self::workspace_execution_roots(self.settings_snapshot())?;
        let identity = self.identity.clone();
        let conversation = scope.to_owned();
        let base_command_id = workspace_call_id(&network, scope, manager.trigger(), &call_ref)?;
        let title_opt = args["title"].as_str().map(str::to_owned);
        let request_opt = args["request"].as_str().map(str::to_owned);
        let expected_opt = args["expected_result"].as_str().map(str::to_owned);
        let channel_opt = args["channel_id"].as_str().map(str::to_owned);
        let parent_opt = args["parent_task_id"].as_str().map(str::to_owned);

        let result = self
            .store
            .tool_transaction("agent_tools.plan_tasks", {
                let network = network.clone();
                move |store| {
                    let derived_cmd_id = |tag: &str| {
                        format!(
                            "ws-{}",
                            &crate::crypto::digest(format!("{base_command_id}\0{tag}").as_bytes())
                                [..32]
                        )
                    };
                    let job = store
                        .scheduler_job(&conversation, manager.trigger())?
                        .context("this turn is not running here")?;
                    let bot = store
                        .bot_for_conversation(&network, &conversation)?
                        .context("Bot not found")?;
                    let at = now_ms();
                    let source_event = match job.session_scope() {
                        crate::scheduling::SessionScope::WorkspaceTask { ref task_id } => {
                            let task = store
                                .workspace_task(&network, task_id)?
                                .context("current task not found")?;
                            task.current_assignment
                                .as_deref()
                                .and_then(|id| {
                                    store.workspace_assignment(&network, id).ok().flatten()
                                })
                                .and_then(|a| a.source_event)
                                .or_else(|| task.source_events.first().cloned())
                                .context("current task has no signed input source")?
                        }
                        _ => {
                            store
                                .workspace_input(&network, &job.reply_to)?
                                .context("plan_tasks requires a user signed input")?
                                .source_event
                        }
                    };

                    let (parent_id, root_id, channel_id, created_root) = match job.session_scope() {
                        crate::scheduling::SessionScope::WorkspaceTask { task_id } => {
                            let current = store
                                .workspace_task(&network, &task_id)?
                                .context("current task not found")?;
                            if let Some(explicit_parent) = parent_opt.as_deref() {
                                ensure!(
                                    explicit_parent == task_id,
                                    "a task turn can only plan children under its own task"
                                );
                            }
                            (
                                current.task_id.clone(),
                                current.root_task_id.clone(),
                                current.channel_id.clone(),
                                false,
                            )
                        }
                        _ => {
                            if let Some(explicit_parent) = parent_opt.as_deref() {
                                let parent = store
                                    .workspace_task(&network, explicit_parent)?
                                    .context("parent_task_id not found")?;
                                ensure!(
                                    !parent.reply_only,
                                    "a reply-only task cannot have planned children"
                                );
                                ensure!(
                                    channel_opt.is_none() || parent.channel_id == channel_opt,
                                    "parent_task_id belongs to a different channel"
                                );
                                (
                                    parent.task_id.clone(),
                                    parent.root_task_id.clone(),
                                    parent.channel_id.clone(),
                                    false,
                                )
                            } else {
                                let root_id = format!(
                                    "task-{}",
                                    &crate::crypto::digest(
                                        format!("root:{base_command_id}").as_bytes()
                                    )[..20]
                                );
                                let root_title =
                                    title_opt.clone().unwrap_or_else(|| nodes[0].title.clone());
                                let root_request = request_opt
                                    .clone()
                                    .unwrap_or_else(|| format!("Coordinate plan: {root_title}"));
                                let root_expected = expected_opt.clone().unwrap_or_else(|| {
                                    "All subtasks completed and verified".into()
                                });
                                store.workspace_agent_command(
                                    &identity,
                                    &network,
                                    &job,
                                    &base_command_id,
                                    crate::workspace::WorkspaceCommand::CreateTask {
                                        task_id: root_id.clone(),
                                        channel_id: channel_opt.clone(),
                                        parent_task_id: None,
                                        owner_bot: bot.bot_id.clone(),
                                        title: root_title,
                                        request: root_request,
                                        expected_result: root_expected,
                                        source_events: vec![source_event.clone()],
                                        dependencies: Vec::new(),
                                        reply_only: false,
                                        provider: None,
                                        model: None,
                                        cwd: None,
                                    },
                                    at,
                                )?;
                                (root_id.clone(), root_id, channel_opt.clone(), true)
                            }
                        }
                    };

                    let mut key_to_id = std::collections::BTreeMap::new();
                    for node in &nodes {
                        let task_id = format!(
                            "task-{}",
                            &crate::crypto::digest(
                                format!("node:{base_command_id}:{}", node.key).as_bytes()
                            )[..20]
                        );
                        key_to_id.insert(node.key.clone(), task_id);
                    }

                    let mut created_ids = Vec::new();
                    let mut entries = Vec::new();
                    for (pos, idx) in order.iter().enumerate() {
                        let node = &nodes[*idx];
                        let task_id = key_to_id[&node.key].clone();
                        let owner_bot =
                            node.owner_bot.clone().unwrap_or_else(|| bot.bot_id.clone());
                        let deps: Vec<String> = node
                            .depends_on
                            .iter()
                            .map(|dep| key_to_id.get(dep).cloned().unwrap_or_else(|| dep.clone()))
                            .collect();
                        let cmd_id = if !created_root && pos == 0 {
                            base_command_id.clone()
                        } else {
                            derived_cmd_id(&format!("node:{}", node.key))
                        };
                        store.workspace_agent_command(
                            &identity,
                            &network,
                            &job,
                            &cmd_id,
                            crate::workspace::WorkspaceCommand::CreateTask {
                                task_id: task_id.clone(),
                                channel_id: channel_id.clone(),
                                parent_task_id: Some(parent_id.clone()),
                                owner_bot: owner_bot.clone(),
                                title: node.title.clone(),
                                request: node.request.clone(),
                                expected_result: node
                                    .expected_result
                                    .clone()
                                    .unwrap_or_else(|| "Completed subtask outcome".into()),
                                source_events: vec![source_event.clone()],
                                dependencies: deps.clone(),
                                reply_only: false,
                                provider: node.provider.clone(),
                                model: node.model.clone(),
                                cwd: node.cwd.clone(),
                            },
                            at,
                        )?;
                        created_ids.push((node.key.clone(), task_id, owner_bot, deps));
                    }

                    // Wire leaf tasks onto newly created root so root stays WaitingDependencies until
                    // all leaves complete and then auto-wakes its coordinator Bot.
                    if created_root {
                        let leaf_ids: Vec<String> = nodes
                            .iter()
                            .enumerate()
                            .filter(|(idx, _)| dependents[*idx].is_empty())
                            .map(|(_, node)| key_to_id[&node.key].clone())
                            .collect();
                        let revise_cmd_id = derived_cmd_id("root-deps");
                        if !leaf_ids.is_empty()
                            && !store.workspace_command_recorded(&network, &revise_cmd_id)?
                            && let Some(root_task) = store.workspace_task(&network, &root_id)?
                            && root_task.revision == 1
                        {
                            store.workspace_agent_command(
                                &identity,
                                &network,
                                &job,
                                &revise_cmd_id,
                                crate::workspace::WorkspaceCommand::ReviseTask {
                                    task_id: root_id.clone(),
                                    expected_revision: 1,
                                    request: root_task.request,
                                    expected_result: root_task.expected_result,
                                    dependencies: leaf_ids,
                                },
                                at,
                            )?;
                        }
                    }

                    // Kick off ready zero-dependency subtasks owned locally right away.
                    for (key, task_id, owner_bot, deps) in created_ids {
                        let assignment = store
                            .ensure_ready_task_assignment(&identity, &network, &task_id, &roots, at)
                            .ok()
                            .flatten();
                        let task = store.workspace_task(&network, &task_id)?;
                        entries.push(json!({
                            "key": key,
                            "task_id": task_id,
                            "owner_bot": owner_bot,
                            "provider": task.as_ref().and_then(|t| t.provider.clone()),
                            "state": task.as_ref().map(|t| t.state),
                            "dependencies": deps,
                            "assignment_id": assignment.map(|a| a.assignment_id),
                        }));
                    }

                    Ok(Execution::Applied.result(json!({
                        "root_task_id": root_id,
                        "parent_task_id": parent_id,
                        "channel_id": channel_id,
                        "tasks": entries,
                    })))
                }
            })
            .await?;

        self.publish_changed(&network, crate::workspace::WORKSPACE_SCOPE, Changed::Reload);
        self.schedule_wakeup.notify_one();
        self.outbox_wakeup.notify_one();
        Ok(result)
    }

    async fn agent_delegate_task(
        &self,
        access: &AgentAccess,
        scope: &str,
        args: &Value,
    ) -> Result<ToolOutcome> {
        let network = access.network_id().to_owned();
        let manager = access
            .invocation()
            .context("delegate_task requires a current Bot turn")?
            .clone();
        let call_ref = field(args, "call_ref")?.to_owned();
        let target_bot_id = field(args, "target_bot_id")?.to_owned();
        let title = field(args, "title")?.to_owned();
        let request = field(args, "request")?.to_owned();
        let expected_result = args["expected_result"]
            .as_str()
            .unwrap_or("Completed delegated task result")
            .to_owned();
        let depends_on: Vec<String> = args["depends_on"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let channel_opt = args["channel_id"].as_str().map(str::to_owned);
        let parent_opt = args["parent_task_id"].as_str().map(str::to_owned);
        let provider = args["provider"].as_str().map(str::to_owned);
        let model = args["model"].as_str().map(str::to_owned);
        let cwd = args["cwd"].as_str().map(str::to_owned);
        let notify_channel = args["notify_channel"].as_bool().unwrap_or(true);

        let roots = Self::workspace_execution_roots(self.settings_snapshot())?;
        let identity = self.identity.clone();
        let conversation = scope.to_owned();
        let base_command_id = workspace_call_id(&network, scope, manager.trigger(), &call_ref)?;

        let result = self
            .store
            .tool_transaction("agent_tools.delegate_task", {
                let network = network.clone();
                move |store| {
                    let derived_cmd_id = |tag: &str| {
                        format!(
                            "ws-{}",
                            &crate::crypto::digest(format!("{base_command_id}\0{tag}").as_bytes())
                                [..32]
                        )
                    };
                    let job = store
                        .scheduler_job(&conversation, manager.trigger())?
                        .context("this turn is not running here")?;
                    let bot = store
                        .bot_for_conversation(&network, &conversation)?
                        .context("Bot not found")?;
                    ensure!(
                        store
                            .bots(&network)?
                            .iter()
                            .any(|b| b.bot_id == target_bot_id),
                        "target_bot_id not found in this network"
                    );
                    let at = now_ms();
                    let source_event = match job.session_scope() {
                        crate::scheduling::SessionScope::WorkspaceTask { ref task_id } => {
                            let task = store
                                .workspace_task(&network, task_id)?
                                .context("current task not found")?;
                            task.current_assignment
                                .as_deref()
                                .and_then(|id| {
                                    store.workspace_assignment(&network, id).ok().flatten()
                                })
                                .and_then(|a| a.source_event)
                                .or_else(|| task.source_events.first().cloned())
                                .context("current task has no signed input source")?
                        }
                        _ => {
                            store
                                .workspace_input(&network, &job.reply_to)?
                                .context("delegate_task requires a user signed input")?
                                .source_event
                        }
                    };

                    let (parent_id, root_id, channel_id, created_root) = match job.session_scope() {
                        crate::scheduling::SessionScope::WorkspaceTask { task_id } => {
                            let current = store
                                .workspace_task(&network, &task_id)?
                                .context("current task not found")?;
                            if let Some(explicit_parent) = parent_opt.as_deref() {
                                ensure!(
                                    explicit_parent == task_id,
                                    "a task turn can only delegate under its own task"
                                );
                            }
                            (
                                current.task_id.clone(),
                                current.root_task_id.clone(),
                                current.channel_id.clone(),
                                false,
                            )
                        }
                        _ => {
                            if let Some(explicit_parent) = parent_opt.as_deref() {
                                let parent = store
                                    .workspace_task(&network, explicit_parent)?
                                    .context("parent_task_id not found")?;
                                ensure!(
                                    !parent.reply_only,
                                    "a reply-only task cannot have delegated children"
                                );
                                ensure!(
                                    channel_opt.is_none() || parent.channel_id == channel_opt,
                                    "parent_task_id belongs to a different channel"
                                );
                                (
                                    parent.task_id.clone(),
                                    parent.root_task_id.clone(),
                                    parent.channel_id.clone(),
                                    false,
                                )
                            } else {
                                let root_id = format!(
                                    "task-{}",
                                    &crate::crypto::digest(
                                        format!("droot:{base_command_id}").as_bytes()
                                    )[..20]
                                );
                                let root_cmd_id = derived_cmd_id("droot");
                                store.workspace_agent_command(
                                    &identity,
                                    &network,
                                    &job,
                                    &root_cmd_id,
                                    crate::workspace::WorkspaceCommand::CreateTask {
                                        task_id: root_id.clone(),
                                        channel_id: channel_opt.clone(),
                                        parent_task_id: None,
                                        owner_bot: bot.bot_id.clone(),
                                        title: title.clone(),
                                        request: request.clone(),
                                        expected_result: expected_result.clone(),
                                        source_events: vec![source_event.clone()],
                                        dependencies: Vec::new(),
                                        reply_only: false,
                                        provider: None,
                                        model: None,
                                        cwd: None,
                                    },
                                    at,
                                )?;
                                (root_id.clone(), root_id, channel_opt.clone(), true)
                            }
                        }
                    };

                    let task_id = format!(
                        "task-{}",
                        &crate::crypto::digest(format!("delegate:{base_command_id}").as_bytes())
                            [..20]
                    );
                    store.workspace_agent_command(
                        &identity,
                        &network,
                        &job,
                        &base_command_id,
                        crate::workspace::WorkspaceCommand::CreateTask {
                            task_id: task_id.clone(),
                            channel_id: channel_id.clone(),
                            parent_task_id: Some(parent_id.clone()),
                            owner_bot: target_bot_id.clone(),
                            title: title.clone(),
                            request: request.clone(),
                            expected_result: expected_result.clone(),
                            source_events: vec![source_event],
                            dependencies: depends_on.clone(),
                            reply_only: false,
                            provider,
                            model,
                            cwd,
                        },
                        at,
                    )?;

                    let revise_cmd_id = derived_cmd_id("root-deps");
                    if created_root
                        && !store.workspace_command_recorded(&network, &revise_cmd_id)?
                        && let Some(root_task) = store.workspace_task(&network, &root_id)?
                        && root_task.revision == 1
                    {
                        store.workspace_agent_command(
                            &identity,
                            &network,
                            &job,
                            &revise_cmd_id,
                            crate::workspace::WorkspaceCommand::ReviseTask {
                                task_id: root_id.clone(),
                                expected_revision: 1,
                                request: root_task.request,
                                expected_result: root_task.expected_result,
                                dependencies: vec![task_id.clone()],
                            },
                            at,
                        )?;
                    }

                    if notify_channel && let Some(ch) = &channel_id {
                        let msg_cmd_id = derived_cmd_id("channel-msg");
                        let msg_id = format!(
                            "msg-{}",
                            &crate::crypto::digest(msg_cmd_id.as_bytes())[..20]
                        );
                        if !store.workspace_command_recorded(&network, &msg_cmd_id)? {
                            let _ = store.workspace_agent_command(
                                &identity,
                                &network,
                                &job,
                                &msg_cmd_id,
                                crate::workspace::WorkspaceCommand::PostChannelMessage {
                                    channel_id: ch.clone(),
                                    message_id: msg_id,
                                    text: format!("已分派子任务「{title}」：{request}"),
                                    attachments: Vec::new(),
                                    recipient_bot: Some(target_bot_id.clone()),
                                    task_id: Some(task_id.clone()),
                                    reply_to: None,
                                },
                                at,
                            );
                        }
                    }

                    let assignment = store
                        .ensure_ready_task_assignment(&identity, &network, &task_id, &roots, at)
                        .ok()
                        .flatten();
                    let task = store.workspace_task(&network, &task_id)?;
                    Ok(Execution::Applied.result(json!({
                        "root_task_id": root_id,
                        "parent_task_id": parent_id,
                        "task_id": task_id,
                        "owner_bot": target_bot_id,
                        "channel_id": channel_id,
                        "state": task.as_ref().map(|t| t.state),
                        "assignment_id": assignment.map(|a| a.assignment_id),
                    })))
                }
            })
            .await?;

        self.publish_changed(&network, crate::workspace::WORKSPACE_SCOPE, Changed::Reload);
        self.schedule_wakeup.notify_one();
        self.outbox_wakeup.notify_one();
        Ok(result)
    }

    async fn agent_task_gate(
        &self,
        access: &AgentAccess,
        scope: &str,
        args: &Value,
    ) -> Result<ToolOutcome> {
        let network = access.network_id().to_owned();
        let manager = access
            .invocation()
            .context("task_gate requires a current Bot turn")?
            .clone();
        let call_ref = field(args, "call_ref")?.to_owned();
        let question = field(args, "question")?.to_owned();
        let choices: Vec<crate::model::Choice> = args["choices"]
            .as_array()
            .context("task_gate requires choices")?
            .iter()
            .filter_map(|v| v.as_str().map(crate::model::Choice::plain))
            .collect();
        ensure!(
            !choices.is_empty(),
            "task_gate requires at least one choice"
        );
        let reason = args["reason"].as_str().map(str::to_owned);
        let severity = match args["severity"].as_str() {
            Some("info") => crate::model::Severity::Info,
            Some("urgent") => crate::model::Severity::Urgent,
            _ => crate::model::Severity::Attention,
        };
        let requested_task = args["task_id"].as_str().map(str::to_owned);
        let identity = self.identity.clone();
        let local = self.identity.device_id()?;
        let conversation = scope.to_owned();
        let base_command_id = workspace_call_id(&network, scope, manager.trigger(), &call_ref)?;

        let (outcome, question_event, workspace_event) = self
            .store
            .tool_transaction("agent_tools.task_gate", {
                let network = network.clone();
                move |store| {
                    let job = store
                        .scheduler_job(&conversation, manager.trigger())?
                        .context("this turn is not running here")?;
                    let bot = store
                        .bot_for_conversation(&network, &conversation)?
                        .context("Bot not found")?;
                    let task_id = match (&requested_task, job.session_scope()) {
                        (Some(id), _) => id.clone(),
                        (None, crate::scheduling::SessionScope::WorkspaceTask { task_id }) => {
                            task_id
                        }
                        (None, _) => {
                            anyhow::bail!("task_gate requires task_id outside a task turn")
                        }
                    };
                    let task = store
                        .workspace_task(&network, &task_id)?
                        .context("task not found")?;
                    ensure!(
                        task.action != crate::workspace::TaskAction::Cancel,
                        "cancelled tasks cannot be gated"
                    );
                    match job.session_scope() {
                        crate::scheduling::SessionScope::WorkspaceTask {
                            task_id: ref own_id,
                        } => {
                            let own = store
                                .workspace_task(&network, own_id)?
                                .context("current task not found")?;
                            ensure!(
                                !own.reply_only,
                                "reply-only turns cannot issue workspace commands"
                            );
                            ensure!(
                                task.task_id == *own_id
                                    || task.parent_task_id.as_deref() == Some(own_id.as_str()),
                                "task_gate target is outside this task"
                            );
                        }
                        _ => {
                            ensure!(
                                task.owner_bot == bot.bot_id,
                                "task_gate target belongs to another Bot"
                            );
                        }
                    }
                    if store.workspace_command_recorded(&network, &base_command_id)? {
                        return Ok((
                            Execution::Applied.result(json!({
                                "task_id": task.task_id,
                                "question_id": task.gate_question_id,
                                "state": task.state,
                                "waiting_reason": task.waiting_reason,
                            })),
                            None,
                            None,
                        ));
                    }
                    let question_id = format!(
                        "q-{}",
                        &crate::crypto::digest(format!("gate:{base_command_id}").as_bytes())[..32]
                    );
                    let target = match &task.channel_id {
                        Some(channel_id) => crate::workspace::InputTarget::ChannelTask {
                            channel_id: channel_id.clone(),
                            task_id: task.task_id.clone(),
                            bot_id: task.owner_bot.clone(),
                        },
                        None => crate::workspace::InputTarget::Task {
                            task_id: task.task_id.clone(),
                        },
                    };
                    let at = now_ms();
                    let body = crate::model::EventBody::QuestionAsked {
                        question_id: question_id.clone(),
                        target: Some(target),
                        attention: crate::model::AttentionRequest {
                            kind: crate::model::AttentionKind::Question,
                            device_id: Some(local.clone()),
                        },
                        severity,
                        text: question,
                        choices,
                        about: crate::model::Subject {
                            node: local,
                            agent: None,
                            session_id: format!("task-gate-{}", task.task_id),
                            cwd: String::new(),
                            summary: task.title.clone(),
                            request_id: None,
                        },
                    };
                    let (asked, q_written) =
                        store.ask(&identity, &network, &conversation, body, at)?;
                    let effective_qid = asked
                        .get("question_id")
                        .and_then(Value::as_str)
                        .unwrap_or(&question_id)
                        .to_owned();
                    let receipt = store.workspace_agent_command(
                        &identity,
                        &network,
                        &job,
                        &base_command_id,
                        crate::workspace::WorkspaceCommand::SetTaskGate {
                            task_id: task.task_id.clone(),
                            expected_revision: task.revision,
                            question_id: Some(effective_qid.clone()),
                            reason,
                            resolution_event: None,
                        },
                        at,
                    )?;
                    Ok((
                        Execution::Applied.result(json!({
                            "task_id": task.task_id,
                            "question_id": effective_qid,
                            "state": "waiting_user",
                            "waiting_reason": "user_decision",
                        })),
                        q_written.map(|e| e.hash),
                        Some(receipt.event_hash),
                    ))
                }
            })
            .await?;

        if let Some(hash) = question_event {
            self.publish_changed(&network, scope, Changed::Event(&hash));
        }
        if let Some(hash) = workspace_event {
            self.publish_changed(
                &network,
                crate::workspace::WORKSPACE_SCOPE,
                Changed::Event(&hash),
            );
        }
        self.schedule_wakeup.notify_one();
        self.outbox_wakeup.notify_one();
        Ok(outcome)
    }

    async fn agent_history(
        &self,
        access: &AgentAccess,
        scope: &str,
        tool: Tool,
        args: &Value,
    ) -> Result<Value> {
        let access = access.clone();
        let scope = scope.to_owned();
        let args = args.clone();
        self.store.call("agent_tools.agent_history", move |store| {

        let job = access.invocation()
            .map(|manager| {
                store
                    .scheduler_job(&scope, manager.trigger())?
                    .context("this turn is not running here")
            })
            .transpose()?;
        let mut basis = job
            .as_ref()
            .map(|job| job.basis.clone())
            .unwrap_or(store.version_vector(access.network_id())?);
        if let Some(job) = &job {
            for event in store.scheduler_late_inputs(access.network_id(), job)? {
                let seq = basis.entry(event.event.author).or_default();
                *seq = (*seq).max(event.event.seq);
            }
        }
        let at = if tool == Tool::HistoryRead {
            &args["at"]
        } else {
            &args["before"]
        };
        let at = if at.is_null() {
            None
        } else {
            let (author, seq) = position(at, &basis)?;
            let event = store
                .scope_event(access.network_id(), &scope, author, seq)?
                .context("no event with this author and seq in this conversation")?;
            if let Some(job) = &job {
                ensure!(
                    store.scheduler_event_allowed(access.network_id(), job, &event)?,
                    "event is outside this turn scope and delivered inputs"
                );
            } else {
                ensure!(
                    store.main_event_allowed(access.network_id(), &scope, &event)?,
                    "event is outside this Main scope"
                );
            }
            ensure!(
                at["event_id"].is_null() || at["event_id"] == event.hash,
                "event_id does not match this conversation's author and seq"
            );
            Some((author, seq, false))
        };
        if tool == Tool::HistoryRead {
            let (author, seq, _) = at.context("at is required")?;
            let mut result = event_page(
                store,
                access.network_id(),
                &scope,
                author,
                seq,
                args["offset"].as_u64().unwrap_or(0) as usize,
            )?;
            result["partial"] = json!(true);
            result["coverage"] = json!("local_conversation_at_basis");
            return Ok(result);
        }
        let kinds: Vec<String> = match &args["types"] {
            Value::Null => vec![],
            value => serde_json::from_value(value.clone())?,
        };
        let query = args["query"].as_str().unwrap_or("").to_lowercase();
        let limit = args["limit"].as_u64().unwrap_or(20) as usize;
        let (events, mut more) = match &job {
            Some(job) => store.scheduler_history_page(
                access.network_id(),
                job,
                at,
                crate::store::HistoryFilter {
                    kinds: &kinds,
                    author: None,
                    keyword: None,
                },
                100,
            )?,
            None => store.main_history_page(
                access.network_id(),
                &scope,
                &basis,
                at,
                crate::store::HistoryFilter {
                    kinds: &kinds,
                    author: None,
                    keyword: None,
                },
                100,
            )?,
        };
        let mut rows = Vec::new();
        let mut next = Value::Null;
        let mut used = 0;
        for (index, event) in events.iter().enumerate() {
            let cursor =
                json!({"author":event.event.author,"seq":event.event.seq,"event_id":event.hash});
            let body = crate::scheduler::agent_event_body(&event.event.body);
            if !body.to_string().to_lowercase().contains(&query) {
                next = cursor;
                continue;
            }
            let row = json!({"event_id":event.hash,"author":event.event.author,"seq":event.event.seq,
                "created_at_ms":event.event.created_at_ms,"kind":event.event.body.kind(),
                "body":crate::scheduler::bounded(&body, EVENT_BYTES)});
            if !rows.is_empty() && used + row.to_string().len() > PAGE_BYTES {
                more = true;
                break;
            }
            used += row.to_string().len();
            rows.push(row);
            next = cursor;
            if rows.len() == limit {
                more |= index + 1 < events.len();
                break;
            }
        }
        Ok(
            json!({"events":rows,"more":more,"next":if more { next } else { Value::Null },
            "partial":true,"coverage":"local_conversation_at_basis"}),
        )
    }).await
    }

    /// Reads history as of the turn's basis, the same history its prompt was built from, so a
    /// position the prompt names still points at the same event while new ones arrive.
    async fn agent_context(
        &self,
        access: &AgentAccess,
        scope: &str,
        args: &Value,
    ) -> Result<Value> {
        let access = access.clone();
        let scope = scope.to_owned();
        let args = args.clone();
        self.store.call("agent_tools.agent_context", move |store| {
            let network = access.network_id();

        let job = access.invocation()
            .map(|manager| {
                store
                    .scheduler_job(&scope, manager.trigger())?
                    .context("this turn is not running here")
            })
            .transpose()?;
        if let Some(hash) = args["blob_hash"].as_str() {
            let source = match &job {
                Some(job) => store.scheduler_blob_scope(network, job, hash)?,
                None => store.main_blob_scope(network, &scope, hash)?,
            }
            .context("attachment is outside this scope and delivered inputs")?;
            return blob_page(store, network, &source, hash, &args);
        }
        let mut basis = job
            .as_ref()
            .map(|job| job.basis.clone())
            .unwrap_or(store.version_vector(network)?);
        if let Some(job) = &job {
            for event in store.scheduler_late_inputs(network, job)? {
                let seq = basis.entry(event.event.author).or_default();
                *seq = (*seq).max(event.event.seq);
            }
        }
        if !args["at"].is_null() {
            let (author, seq) = position(&args["at"], &basis)?;
            let event = store
                .scope_event(network, &scope, author, seq)?
                .context("event not found")?;
            let allowed = match &job {
                Some(job) => store.scheduler_event_allowed(network, job, &event)?,
                None => store.main_event_allowed(network, &scope, &event)?,
            };
            ensure!(allowed, "event is outside this scope and delivered inputs");
            return event_page(
                store,
                network,
                &scope,
                author,
                seq,
                args["offset"].as_u64().unwrap_or(0) as usize,
            );
        }
        let at = match (&args["before"], &args["after"]) {
            (Value::Null, Value::Null) => None,
            (at, Value::Null) => Some((at, false)),
            (Value::Null, at) => Some((at, true)),
            _ => bail!("give before or after, not both"),
        };
        let at = at
            .map(|(at, after)| position(at, &basis).map(|(author, seq)| (author, seq, after)))
            .transpose()?;
        if let Some((author, seq, _)) = at {
            let event = store
                .scope_event(network, &scope, author, seq)?
                .context("event not found")?;
            let allowed = match &job {
                Some(job) => store.scheduler_event_allowed(network, job, &event)?,
                None => store.main_event_allowed(network, &scope, &event)?,
            };
            ensure!(
                allowed,
                "history cursor is outside this scope and delivered inputs"
            );
        }
        let kinds: Vec<String> = match &args["types"] {
            Value::Null => vec![],
            types => serde_json::from_value(types.clone()).context("types lists event types")?,
        };
        let author = args
            .get("author")
            .map(|value| value.as_str().context("author must be a string"))
            .transpose()?;
        let keyword = args
            .get("keyword")
            .map(|value| value.as_str().context("keyword must be a string"))
            .transpose()?;
        let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
        let (events, more) = if let Some(job) = &job {
            store.scheduler_history_page(
                network,
                job,
                at,
                crate::store::HistoryFilter {
                    kinds: &kinds,
                    author,
                    keyword,
                },
                limit,
            )?
        } else {
            store.main_history_page(
                network,
                &scope,
                &basis,
                at,
                crate::store::HistoryFilter {
                    kinds: &kinds,
                    author,
                    keyword,
                },
                limit,
            )?
        };

        let after = at.is_some_and(|(_, _, after)| after);
        let mut rows = Vec::new();
        let mut used = 0;
        let mut cut = false;
        for event in &events {
            let row = json!({"author":event.event.author,"seq":event.event.seq,"created_at_ms":event.event.created_at_ms,
                "body":crate::scheduler::bounded(&crate::scheduler::agent_event_body(&event.event.body), EVENT_BYTES),
                "blobs":event.event.blobs});
            used += row.to_string().len();
            if !rows.is_empty() && used > PAGE_BYTES {
                cut = true;
                break;
            }
            rows.push(row);
        }
        let more = more || cut;
        let next = rows
            .last()
            .filter(|_| more)
            .map(|row| json!({"author":row["author"],"seq":row["seq"]}));
        if !after {
            rows.reverse();
        }
        Ok(json!({"events":rows,"more":more,"next":next}))
    }).await
    }

    async fn call_lookup(
        &self,
        access: &AgentAccess,
        scope: &str,
        call_ref: &str,
    ) -> Result<ToolOutcome> {
        let network = access.network_id();
        let manager = access
            .invocation()
            .context("call lookup requires an agent invocation")?;
        let network = network.to_owned();
        let scope = scope.to_owned();
        let call_ref = call_ref.to_owned();
        let manager = manager.clone();
        let local = self.identity.device_id()?;
        self.store.call("agent_tools.call_lookup", move |store| {

        let job = store
            .scheduler_job(&scope, manager.trigger())?
            .context("this turn is not registered here")?;
        let work_trigger =
            store.scheduler_work_trigger(&network, &local, &job)?;
        let id = WorkSpec::id(&scope, &work_trigger, &call_ref);
        if let Some(work) = store
            .works(&network, &scope)?
            .into_iter()
            .find(|work| work.work_id == id)
        {
            let execution = if work.target_node == local {
                store.work_record(&id)?.filter(|record| record.conversation == scope)
                    .map(|record| work_execution(&record.state))
            } else { None }.unwrap_or_else(|| projection_execution(&work));
            return Ok(execution.with(Approval::Unknown).result(json!(work)));
        }
        if let Some(dispatch) = store.dispatch(&id)? {
            return Ok(dispatch_outcome(&dispatch));
        }
        if let Some(change) =
            store.bot_change(&network, &change_id(&scope, manager.trigger(), &call_ref))?
        {
            return Ok(Execution::Applied.result(json!(change)));
        }
        if let Some(staged) =
            store.staged_memory_call(&scope, manager.trigger(), manager.attempt_id(), &call_ref)?
        {
            return Ok(Execution::Pending.result(staged));
        }
        if let Some(message) =
            store.bot_message(&network, &bot_message_id(&scope, manager.trigger(), &call_ref))?
        {
            return Ok(Execution::Applied.result(json!(message)));
        }
        let command_id = workspace_call_id(&network, &scope, manager.trigger(), &call_ref)?;
        if store.workspace_command_recorded(&network, &command_id)? {
            return Ok(Execution::Applied.result(json!({"command_id":command_id,"call_ref":call_ref})));
        }
        let (bot_id, _) = created_bot_id(&scope, manager.trigger(), &call_ref);
        let bot = store
            .bots(&network)?
            .into_iter()
            .find(|bot| bot.bot_id == bot_id);
        Ok(match bot {
            Some(bot) => Execution::Applied.result(tool_bot(&bot)),
            None => Execution::Unknown.with(Approval::Unknown).result(json!({"found":false,"call_ref":call_ref,
                "reason":"no confirmed record for this call_ref; an absent record does not authorize a new reference or prove no effect"})),
        })
    }).await.map_err(uncertain)
    }

    /// Registers a dispatch before anything is sent, then has its provider start it. Only the
    /// call that created the work gets `may_send`, and only when the dispatching Agent sends it
    /// itself; another device's bot gets the task instead.
    async fn track_work(
        self: &Arc<Self>,
        access: &AgentAccess,
        scope: &str,
        args: &Value,
    ) -> Result<ToolOutcome> {
        let network = access.network_id();
        let manager = access
            .invocation()
            .context("dispatch requires an agent invocation")?;
        let call_ref = field(args, "call_ref")?;
        let local = self.identity.device_id()?;
        let optional = |key: &str| args[key].as_str().map(String::from);
        let task = match Trigger::decode(manager.trigger()) {
            Ok(Trigger::Task(id)) => Some(id),
            Err(TriggerError::InvalidId(TriggerTag::Task, error)) => {
                return Err(anyhow::Error::msg(error));
            }
            _ => None,
        };
        let target = match task {
            Some(_) => local.clone(),
            None => optional("target_node").unwrap_or_else(|| local.clone()),
        };
        let thread = optional("thread");
        if let Some(thread) = &thread {
            vibeface_protocol::validate_id(thread).map_err(anyhow::Error::msg)?;
            ensure!(
                target == local,
                "a thread is sent to on its own device; give another device a task instead"
            );
            ensure!(
                args["continues"].is_null(),
                "thread and continues are exclusive"
            );
        }
        let agent: Option<Provider> =
            serde_json::from_value(args["agent"].clone()).context("agent names a provider")?;
        let work_trigger = {
            let network = network.to_owned();
            let scope = scope.to_owned();
            let manager = manager.clone();
            let local = local.clone();
            self.store
                .call("agent_tools.work_trigger", move |store| {
                    let job = store
                        .scheduler_job(&scope, manager.trigger())?
                        .context("this turn is not registered here")?;
                    let trigger = store.scheduler_work_trigger(&network, &local, &job)?;
                    store
                        .ensure_dispatch_depth(&network, &scope, &trigger)
                        .map_err(|error| {
                            Execution::NotStarted.with(Approval::Denied).failure(error)
                        })?;
                    Ok(trigger)
                })
                .await?
        };
        let work_id = WorkSpec::id(scope, &work_trigger, call_ref);
        ensure!(
            Trigger::tag_of(&work_trigger) != Some(TriggerTag::Assignment) || target == local,
            "task work stays on its assigned device"
        );
        let kind = if target == local {
            RequestedWorkKind::Agent(agent)
        } else {
            ensure!(
                agent.is_none(),
                "agent picks a provider of this device; another device's bot picks its own"
            );
            RequestedWorkKind::Task
        };
        let requested_model = optional("model")
            .map(|model| model.trim().to_owned())
            .filter(|model| !model.is_empty());
        if target != local && requested_model.is_some() {
            bail!(
                "a remote task uses the target Bot's model; omit model or dispatch locally with an execution provider"
            );
        }
        let requested_cwd = optional("cwd");
        if let Some(cwd) = &requested_cwd {
            ensure!(
                std::path::Path::new(cwd).is_absolute(),
                "cwd must be an absolute path; omit it to use the target Node's Bot workspace"
            );
        }
        let isolated = match args["isolation"].as_str() {
            None if args["isolation"].is_null() => false,
            Some("worktree") => true,
            _ => bail!("isolation takes only \"worktree\""),
        };
        if isolated {
            ensure!(
                target == local,
                "isolation makes a worktree on this device; another device's bot chooses where its task runs"
            );
            ensure!(
                thread.is_none() && args["continues"].is_null(),
                "a follow-up runs where the original ran; leave isolation out with thread or continues"
            );
            ensure!(
                requested_cwd.is_some(),
                "isolation needs cwd: a directory inside the git repository to branch from"
            );
        }
        let request = WorkRequest {
            work_id,
            conversation: scope.into(),
            trigger: work_trigger,
            target: target.clone(),
            dispatcher: local.clone(),
            call_ref: call_ref.into(),
            kind,
            model: requested_model,
            // Omit cwd to use the target Node's Bot workspace; accept_dispatch fills an empty path.
            cwd: requested_cwd.unwrap_or_default(),
            title: field(args, "title")?.chars().take(120).collect(),
            prompt: field(args, "prompt")?.into(),
            continues: optional("continues"),
            parent: task.map(String::from).or_else(|| optional("parent")),
            thread: thread.clone(),
        };
        if target != local {
            let dispatch = self.send_dispatch(network, request, false).await?;
            return Ok(dispatch_outcome(&dispatch));
        }
        let (admitted, isolation) = if isolated {
            let (admitted, isolation) = self
                .accept_isolated_dispatch(network, request, args)
                .await?;
            (admitted, Some(isolation))
        } else {
            (self.accept_dispatch(network, request, args).await?, None)
        };
        async {
            let (spec, record, created) = (admitted.spec, admitted.record, admitted.created);
            let thread = match &spec.continues {
                None => thread,
                Some(original) => {
                    let arg0 = (network).to_owned();
                    let arg1 = (scope).to_owned();
                    self.store
                        .call("agent_tools.works", move |store| store.works(&arg0, &arg1))
                        .await
                }?
                .into_iter()
                .find(|work| &work.work_id == original)
                .and_then(|work| work.thread_id),
            };
            let mut tracked = self
                .start_tracked(network, &spec, record, created, thread, args)
                .await?;
            if let Some(isolation) = isolation {
                tracked.value["isolation"] = json!(isolation);
            }
            Ok(tracked)
        }
        .await
        .map_err(uncertain)
    }

    /// Has the provider start a registered work when `start` says this call may, and reports
    /// the work as `track_work` answers: `may_send` when the caller sends the Codex turn itself,
    /// `waiting` while another writer uses its directory.
    async fn start_tracked(
        self: &Arc<Self>,
        network: &str,
        spec: &WorkSpec,
        record: crate::work::WorkRecord,
        start: bool,
        thread: Option<String>,
        args: &Value,
    ) -> Result<ToolOutcome> {
        let may_send = start
            && self
                .start_work(
                    self.work_executor(&record)?,
                    network,
                    spec,
                    thread.as_deref(),
                    args,
                )
                .await?;
        let (record, waits) = {
            let arg0 = (record.work_id).to_owned();
            self.store
                .call("agent_tools.work_record", move |store| {
                    Ok((store.work_record(&arg0)?, store.work_waits(&arg0)?))
                })
                .await
        }?;
        let record = record.context("work not found on this device")?;
        let expected_turn_id = if may_send {
            {
                let arg0 = (network).to_owned();
                let arg1 = (record.work_id).to_owned();
                self.store
                    .call("agent_tools.work_native_execution", move |store| {
                        store.work_native_execution(&arg0, &arg1)
                    })
                    .await
            }?
            .map(|execution| execution.turn_id)
        } else {
            None
        };
        // Only the sender of a new thread gets the work's own access, to start it with.
        let work_access = may_send
            .then(|| self.work_launch(&record.work_id))
            .flatten()
            .filter(|_| thread.is_none())
            .map(|launch| json!({"env":launch.env,"guide":launch.guide}));
        let mut tracked = json!({"work_id":record.work_id,"call_ref":spec.call_ref,"state":record.state,
            "expected_turn_id":expected_turn_id,
            "may_send":may_send,"send_by_ms":record.send_by_ms,"cwd":spec.cwd,"thread_id":thread,
            "model":spec.model,"resolved":spec.resolved,"work_access":work_access});
        if waits {
            tracked["waiting"] = json!("resource_conflict");
        }
        Ok(work_execution(&record.state)
            .with(Approval::Unknown)
            .result(tracked))
    }

    /// Starts the works that waited for another writer to leave their directory, longest first,
    /// once it is free, as their dispatch would have; one the user stopped meanwhile ends
    /// instead. The Node sends a Codex work's turn here itself, since the turn that dispatched
    /// it is over.
    pub(super) async fn start_waiting_works(self: &Arc<Self>, network: &str) -> Result<()> {
        let _pass = self.peer_delivery_locks.lock("waiting_works").await;
        let call_network = network.to_owned();
        let waiting = self
            .store
            .call("agent_tools.waiting_works", move |store| {
                store
                    .waiting_works(&call_network)?
                    .into_iter()
                    .map(|(spec, thread, args)| {
                        let stopped = store.stop_request(&spec.work_id)?.is_some()
                            || store.peer_cancelled(
                                &call_network,
                                &spec.conversation,
                                &spec.work_id,
                            )?;
                        let free = store.work_native_resources_available(
                            &call_network,
                            &spec.work_id,
                            &spec.cwd,
                        )?;
                        Ok((spec, thread, args, stopped, free))
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .await?;
        let socket = self.codex.socket();
        for (spec, thread, args, stopped, free) in waiting {
            if stopped {
                self.end_stopped_wait(network, &spec.work_id).await?;
                continue;
            }
            if !free {
                continue;
            }
            let record = {
                let work_id = spec.work_id.clone();
                self.store
                    .call("agent_tools.work_record", move |store| {
                        store.work_record(&work_id)
                    })
                    .await
            }?
            .context("work not found on this device")?;
            let WorkKind::Agent(provider) = spec.kind else {
                continue;
            };
            let send = json!({"prompt":spec.prompt,"call_ref":spec.call_ref,"agent":provider,
                "effort":args["effort"],"images":args["images"]});
            let (node, spec, scope, args) = (self, &spec, spec.conversation.as_str(), &args);
            let (record, thread) = (&record, &thread);
            let started = vibeface_control::agent::dispatch(
                &send,
                |_| async { bail!("a waiting work is read back by its work ID") },
                |_| async move {
                    node.start_tracked(network, spec, record.clone(), true, thread.clone(), args)
                        .await
                },
                |work_id, report| async move { node.bind_work(network, scope, &work_id, report).await },
                |send| async move { Ok(node.ready(network, &send).await) },
                Some(&socket),
            );
            // The send window bounds a start as it bounds the dispatching Agent's own send.
            let window = Duration::from_millis(
                (crate::work::SEND_WINDOW_MS + crate::work::RECONCILE_GRACE_MS) as u64,
            );
            match tokio::time::timeout(window, started).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    tracing::warn!(event = "work.waiting_start_failed", %error, work_id = spec.work_id, "a waiting work did not start")
                }
                Err(_) => {
                    tracing::warn!(
                        event = "work.waiting_start_failed",
                        work_id = spec.work_id,
                        "a waiting work's start outran its send window; the reconcile settles it"
                    )
                }
            }
        }
        Ok(())
    }

    /// The `wait_work` answer: the agent, and for a Codex thread the App Server that has it.
    async fn ready(&self, network: &str, args: &Value) -> vibeface_control::agent::Ready {
        let agent = self.ready_for(network, args).await;
        let thread_at = match (agent, args["thread"].as_str()) {
            (Some(agent), Some(thread)) if agent.on_app_server() => {
                Some(self.codex.locate(thread).await)
            }
            _ => None,
        };
        vibeface_control::agent::Ready {
            agent: agent.map(|agent| agent.name().to_owned()),
            thread_at,
        }
    }

    /// The provider a dispatch with these `args` would run on here, once the Node's App Server
    /// connection is up when that is Codex; `None` when none would, as `track_work` then says.
    async fn ready_for(&self, network: &str, args: &Value) -> Option<Provider> {
        let provider = self.executing(network, args).await.ok()?;
        if provider.on_app_server() {
            self.codex.ready().await;
        }
        Some(provider)
    }

    /// The provider a work on this device runs on: `agent`; else the one its thread's works ran
    /// on, a thread none ran in going to the provider that takes work in any thread; else the
    /// one the work it continues ran on; else the bot's own provider when it executes work
    /// here, else the first one that does.
    async fn executing(&self, network: &str, args: &Value) -> Result<Provider> {
        let agent: Option<Provider> =
            serde_json::from_value(args["agent"].clone()).context("agent names a provider")?;
        let network = network.to_owned();
        let local = self.identity.device_id()?;
        let execution = self.providers().switches.execution;
        let manager = self.manager().map(|manager| manager.provider);
        let thread = args["thread"].as_str().map(str::to_owned);
        let continues = args["continues"].as_str().map(str::to_owned);
        self.store
            .call("agent_tools.executing", move |store| {
                Self::execution_provider_from(
                    store,
                    &network,
                    &local,
                    &execution,
                    manager,
                    ExecutionProviderRequest {
                        agent,
                        thread: thread.as_deref(),
                        continues: continues.as_deref(),
                    },
                )
            })
            .await
    }

    pub(super) fn execution_provider_from(
        store: &Store,
        network: &str,
        local: &str,
        execution: &std::collections::BTreeSet<Provider>,
        manager: Option<Provider>,
        request: ExecutionProviderRequest<'_>,
    ) -> Result<Provider> {
        use vibeface_bridge::failure::{ExecFailure, FailureKind};
        let ExecutionProviderRequest {
            agent,
            thread,
            continues,
        } = request;
        let earlier = match (agent, thread, continues) {
            (Some(_), _, _) => None,
            (None, Some(thread), _) => {
                Self::ran_on_from(store, network, local, thread)?.or_else(|| {
                    Provider::ALL
                        .into_iter()
                        .find(|provider| provider.work().any_thread)
                })
            }
            (None, None, Some(original)) => {
                store.work_record(original)?.and_then(|run| match run.kind {
                    WorkKind::Agent(provider) => Some(provider),
                    WorkKind::Task => None,
                })
            }
            (None, None, None) => None,
        };
        let off = |what: String| -> anyhow::Error {
            ExecFailure::new(FailureKind::ExecutionDisabled, what).into()
        };
        match agent.or(earlier) {
            Some(agent) if execution.contains(&agent) => Ok(agent),
            Some(agent) => Err(off(format!(
                "{} execution is turned off on this device; ask the user to turn it on with propose_provider_config execution=[\"{}\"]",
                agent.label(),
                agent.name()
            ))),
            None => manager
                .filter(|provider| execution.contains(provider))
                .or_else(|| execution.first().copied())
                .ok_or_else(|| off(
                    "execution is turned off on this device; ask the user to turn it on with propose_provider_config execution".into(),
                )),
        }
    }

    /// The provider this device's works in a session of this network ran on.
    pub(super) fn ran_on_from(
        store: &Store,
        network: &str,
        local: &str,
        thread: &str,
    ) -> Result<Option<Provider>> {
        store.local_work_provider_on_thread(network, local, thread)
    }
}

/// A bot as `list_bots` and `read_bot` show its face: the one it shows and whether it was picked.
/// The face's version only names a panel write, so a tool leaves it out.
fn tool_bot(bot: &crate::model::Bot) -> Value {
    let mut value = json!(bot);
    value["avatar"] = json!(bot.shown_avatar());
    if let Some(fields) = value.as_object_mut() {
        fields.remove("avatar_version");
    }
    value
}

/// Bytes one tool result carries, and one event within it; the rest is read page by page.
pub(super) const PAGE_BYTES: usize = 32_000;
const EVENT_BYTES: usize = 8_000;

/// An `{author, seq}` position within the turn's history.
fn position<'a>(at: &'a Value, basis: &crate::model::VersionVector) -> Result<(&'a str, u64)> {
    let author = at["author"].as_str().context("author is required")?;
    let seq = at["seq"].as_u64().context("seq is required")?;
    ensure!(
        seq <= basis.get(author).copied().unwrap_or(0),
        "that position is after this turn's history"
    );
    Ok((author, seq))
}

/// One event with its body as JSON text from byte `offset`, as much as fits in `PAGE_BYTES`;
/// the pages joined are the whole body.
pub(crate) fn event_page(
    store: &crate::store::Store,
    network: &str,
    scope: &str,
    author: &str,
    seq: u64,
    offset: usize,
) -> Result<Value> {
    let event = store
        .scope_event(network, scope, author, seq)?
        .context("no event with this author and seq in this conversation")?;
    let hash = event.hash;
    let event = event.event;
    let text = crate::scheduler::agent_event_body(&event.body).to_string();
    ensure!(
        offset <= text.len() && text.is_char_boundary(offset),
        "invalid body offset"
    );
    let mut page = json!({"event_id":hash,"author":event.author,"seq":event.seq,"created_at_ms":event.created_at_ms,
        "blobs":event.blobs,"offset":offset,"size":text.len(),"next_offset":u64::MAX,"body_json":""});
    let mut room = PAGE_BYTES.saturating_sub(page.to_string().len());
    let mut end = offset;
    for c in text[offset..].chars() {
        let escaped = match c {
            '"' | '\\' | '\u{08}' | '\u{0c}' | '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8(),
        };
        if escaped > room {
            break;
        }
        room -= escaped;
        end += c.len_utf8();
    }
    page["body_json"] = json!(text[offset..end]);
    page["next_offset"] = json!((end < text.len()).then_some(end));
    Ok(page)
}

/// Up to `limit` KiB of an attachment from `offset`: text as UTF-8, other content as base64.
/// An attachment not on this device yet says `pending_download`.
pub(crate) fn blob_page(
    store: &crate::store::Store,
    network: &str,
    scope: &str,
    hash: &str,
    args: &Value,
) -> Result<Value> {
    use base64::Engine as _;
    let size = store.referenced_size(network, scope, hash)?;
    let blob = BlobRef {
        hash: hash.into(),
        size,
    };
    if !store.has_blob(&blob)? {
        return Ok(json!({"hash":hash,"size":size,"pending_download":true}));
    }
    let offset = args["offset"].as_u64().unwrap_or(0);
    ensure!(offset <= size, "invalid blob offset");
    let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 32) as usize * 1024;
    let (_, mut bytes) = store.read_blob_range(network, scope, hash, offset, limit)?;
    let text = match std::str::from_utf8(&bytes) {
        Ok(_) => true,
        // A character split by the page end continues on the next page.
        Err(error)
            if error.error_len().is_none()
                && error.valid_up_to() > 0
                && offset + (bytes.len() as u64) < size =>
        {
            bytes.truncate(error.valid_up_to());
            true
        }
        Err(_) => false,
    };
    let end = offset + bytes.len() as u64;
    let mut page =
        json!({"hash":hash,"size":size,"offset":offset,"next_offset":(end < size).then_some(end)});
    if text {
        page["text"] = json!(String::from_utf8(bytes)?);
    } else {
        page["data_base64"] = json!(base64::engine::general_purpose::STANDARD.encode(&bytes));
    }
    Ok(page)
}

/// `read_bot`: one bot's whole configuration, every skill it uses included, the whole library
/// when it uses all of them.
pub(crate) fn read_bot(
    store: &crate::store::Store,
    network: &str,
    wanted: &str,
    now: i64,
) -> Result<Value> {
    let bot = store.find_bot(network, wanted)?;
    let schedules: Vec<_> = store
        .schedules(network, &bot.conversation_id)?
        .iter()
        .map(|entry| crate::scheduler::schedule_row(entry, now))
        .collect();
    let memory = store.memories(network, &bot.conversation_id)?;
    let skills: Vec<_> = store
        .skills(network)?
        .into_iter()
        .filter(|entry| {
            bot.skills
                .as_ref()
                .is_none_or(|set| set.contains(&entry.skill_id))
        })
        .map(|entry| json!({"skill_id":entry.skill_id,"name":entry.skill.name}))
        .collect();
    Ok(
        json!({"conversation_id":bot.conversation_id,"bot_id":bot.bot_id,"name":bot.name,
        "instructions":bot.instructions,"project":bot.project,
        "models":bot.models,"reasoning_efforts":bot.reasoning_efforts,"skills":skills,"uses_all_skills":bot.skills.is_none(),
        "avatar":bot.shown_avatar(),"schedules":schedules,"memory":memory}),
    )
}

/// `list_sessions`: a page of the sessions this bot follows, newest first, older than the
/// `before` a previous page returned as `next`. The cursor is a session's rank, so a session
/// handed over or muted between pages neither breaks the next page nor hides another.
pub(crate) fn list_sessions(sessions: &[Value], args: &Value) -> Result<Value> {
    let before = args["before"].as_str();
    let older: Vec<&Value> = sessions
        .iter()
        .rev()
        .filter(|row| before.is_none_or(|before| row["rank"].as_str() < Some(before)))
        .collect();
    let rows: Vec<Value> = older
        .iter()
        .map(|row| crate::scheduler::session_row(row))
        .collect();
    let (page, more) = page(&rows, 0, args);
    let next = more.then(|| older[page.len() - 1]["rank"].clone());
    Ok(json!({"sessions":page,"more":more,"next":next}))
}

/// Up to `limit` rows from `start` within `PAGE_BYTES`, and whether more follow.
fn page(rows: &[Value], start: usize, args: &Value) -> (Vec<Value>, bool) {
    let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 50) as usize;
    let mut page = Vec::new();
    let mut used = 0;
    for row in rows.iter().skip(start).take(limit) {
        used += row.to_string().len();
        if !page.is_empty() && used > PAGE_BYTES {
            break;
        }
        page.push(row.clone());
    }
    let more = start + page.len() < rows.len();
    (page, more)
}

/// `work_status`: one work by `work_id` in full, or a page of this conversation's works newest
/// first, after the work `before` names, within `PAGE_BYTES`.
pub(crate) fn work_status(
    works: &[crate::model::WorkProjection],
    dispatches: &[crate::work::Dispatch],
    args: &Value,
) -> Result<ToolOutcome> {
    if let Some(id) = args["work_id"].as_str() {
        if let Some(work) = works.iter().find(|work| work.work_id == id) {
            let mut row = json!(work);
            if work.result_text.len() > PAGE_BYTES {
                row["result_text"] = json!(crate::scheduler::prefix(&work.result_text, PAGE_BYTES));
                row["result_truncated"] = json!(true);
            }
            return Ok(Execution::Read.result(row).for_reference(&work.call_ref));
        }
        let dispatch = dispatches
            .iter()
            .find(|dispatch| dispatch.spec.work_id == id)
            .context("work not found in this conversation")?;
        return Ok(Execution::Read
            .result(dispatch_row(dispatch))
            .for_reference(&dispatch.spec.call_ref));
    }
    let rows: Vec<Value> = dispatches
        .iter()
        .rev()
        .map(dispatch_row)
        .chain(works.iter().rev().map(crate::scheduler::work_row))
        .collect();
    let start = match args["before"].as_str() {
        Some(before) => {
            rows.iter()
                .position(|row| row["work_id"] == before)
                .context("before names no work of this conversation")?
                + 1
        }
        None => 0,
    };
    let (page, more) = page(&rows, start, args);
    Ok(Execution::Read.result(json!({"works":page,"more":more})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_support::{
        bot, claim_reply, node, signed_main_input, start_reply, start_reply_in,
    };

    async fn post(
        node: &Runtime,
        admin: &LocalIdentity,
        network: &str,
        scope: &str,
        id: &str,
        text: &str,
    ) -> Result<HashedEvent> {
        let admin = admin.to_owned();
        let network = network.to_owned();
        let scope = scope.to_owned();
        let id = id.to_owned();
        let text = text.to_owned();
        let identity = node.identity.clone();
        node.store
            .call("agent_tools.post", move |store| {
                let (admin, network, scope, id, text) = (
                    &admin,
                    network.as_str(),
                    scope.as_str(),
                    id.as_str(),
                    text.as_str(),
                );

                let body = signed_main_input(
                    admin,
                    network,
                    scope,
                    id,
                    text,
                    vec![],
                    store.messages(network, scope)?.len() as u64 + 1,
                )?;
                let signed =
                    store.append_event(&identity, network, scope, body, vec![], now_ms())?;
                Ok(HashedEvent {
                    hash: signed.hash,
                    event: serde_json::from_str(&signed.canonical_body)?,
                })
            })
            .await
    }

    #[tokio::test]
    async fn history_discovery_is_scoped_bounded_and_stable_at_the_turn_basis() -> Result<()> {
        let (node, admin, dir) = node().await?;
        bot(&node, &admin, "c", "Ops", &[]).await?;
        bot(&node, &admin, "d", "Private", &[]).await?;
        let network = node
            .store
            .call("agent_tools.network", move |store| store.network())
            .await?
            .context("network")?;
        for i in 0..5 {
            post(
                &node,
                &admin,
                &network,
                "c",
                &format!("older-{i}"),
                &format!("needle-{i} {}", "x".repeat(9_000)),
            )
            .await?;
        }
        let elsewhere = post(&node, &admin, &network, "d", "secret", "needle-private").await?;
        let (trigger, attempt) = start_reply(&node, &admin, "trigger").await?;
        let idle = crate::runtime::AgentAccess::ReadOnly {
            network_id: network.clone(),
            conversation_id: "c".into(),
        };
        let access = node
            .manager_access_fixture("tools-history", idle, &attempt, &trigger, Provider::Codex)
            .await?;
        post(&node, &admin, &network, "c", "late", "needle-late").await?;
        let mut before = Value::Null;
        let mut ids = Vec::new();
        loop {
            let mut args = json!({"query":"needle","types":["input_posted"],"limit":50});
            if !before.is_null() {
                args["before"] = before;
            }
            let result = node
                .tool(
                    access.clone(),
                    "tool_call",
                    json!({"tool":"history_search","arguments":args}),
                )
                .await?;
            assert!(result.to_string().len() <= PAGE_BYTES + 1_024);
            assert_eq!(result["partial"], true);
            for event in result["events"].as_array().context("events")? {
                ids.push(event["event_id"].as_str().context("event id")?.to_owned());
                let read = node
                    .tool(
                        access.clone(),
                        "history_read",
                        json!({"at":{
                    "author":event["author"],"seq":event["seq"],"event_id":event["event_id"]}}),
                    )
                    .await?;
                assert_eq!(read["event_id"], event["event_id"]);
                assert!(!read.to_string().contains("attestation"));
                assert!(!read.to_string().contains("needle-private"));
                assert!(!read.to_string().contains("needle-late"));
            }
            if result["more"] != true {
                break;
            }
            before = result["next"].clone();
            assert!(!before.is_null());
        }
        assert_eq!(ids.len(), 5);
        assert_eq!(
            ids.iter().collect::<std::collections::BTreeSet<_>>().len(),
            5
        );
        assert!(
            node.tool(
                access.clone(),
                "history_read",
                json!({"at":{
            "author":elsewhere.event.author,"seq":elsewhere.event.seq,"event_id":elsewhere.hash}})
            )
            .await
            .is_err()
        );
        assert!(
            node.tool(
                access.clone(),
                "history_search",
                json!({"conversation_id":"d"})
            )
            .await
            .is_err()
        );
        let searched = node
            .tool(access.clone(), "tool_search", json!({"query":"history"}))
            .await?;
        assert!(
            searched["tools"]
                .as_array()
                .context("tools")?
                .iter()
                .any(|tool| tool["name"] == "history_read")
        );
        node.fence_manager_attempt(&attempt).await?;
        assert!(
            node.tool(access, "history_search", json!({}))
                .await
                .is_err()
        );
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn discovery_replays_the_existing_call_and_keeps_missing_outcomes_unknown() -> Result<()>
    {
        let (node, admin, dir) = node().await?;
        bot(&node, &admin, "c", "Ops", &[]).await?;
        let network = node
            .store
            .call("agent_tools.network", move |store| store.network())
            .await?
            .context("network")?;
        let (trigger, attempt) = start_reply(&node, &admin, "trigger").await?;
        let idle = crate::runtime::AgentAccess::ReadOnly {
            network_id: network.clone(),
            conversation_id: "c".into(),
        };
        let access = node
            .manager_access_fixture(
                "tools-replay",
                idle.clone(),
                &attempt,
                &trigger,
                Provider::Codex,
            )
            .await?;
        assert!(
            node.tool(
                idle,
                "tool_call",
                json!({"tool":"create_bot","arguments":{"call_ref":"one","name":"Docs"}})
            )
            .await
            .is_err()
        );
        let first = node
            .tool(
                access.clone(),
                "tool_call",
                json!({"tool":"create_bot","arguments":{"name":"Docs"},"call_ref":"one"}),
            )
            .await?;
        let basis = {
            let arg0 = (network).to_owned();
            node.store
                .call("agent_tools.version_vector", move |store| {
                    store.version_vector(&arg0)
                })
                .await
        }?;
        let replay = node
            .tool(
                access.clone(),
                "create_bot",
                json!({"name":"Docs","call_ref":"one"}),
            )
            .await?;
        assert_eq!(first["bot_id"], replay["bot_id"]);
        assert_eq!(first["event_hash"], replay["event_hash"]);
        assert_eq!(basis, {
            let arg0 = (network).to_owned();
            node.store
                .call("agent_tools.version_vector", move |store| {
                    store.version_vector(&arg0)
                })
                .await
        }?);
        let lookup = node
            .tool(access.clone(), "call_lookup", json!({"call_ref":"one"}))
            .await?;
        assert_eq!(lookup["bot_id"], first["bot_id"]);
        assert_eq!(lookup["call_record"]["execution"], "applied");
        let missing = node
            .tool(access.clone(), "call_lookup", json!({"call_ref":"lost"}))
            .await?;
        assert_eq!(missing["found"], false);
        assert_eq!(missing["call_record"]["execution"], "unknown");
        assert_eq!(missing["call_record"]["retry"], "lookup_same_ref");
        assert!(
            node.tool(
                access,
                "tool_call",
                json!({"tool":"create_bot","arguments":{"name":"Different"},"call_ref":"one"})
            )
            .await
            .is_err()
        );
        assert_eq!(basis, {
            let arg0 = (network).to_owned();
            node.store
                .call("agent_tools.version_vector", move |store| {
                    store.version_vector(&arg0)
                })
                .await
        }?);
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn only_the_primary_bots_managed_turn_reads_this_devices_diagnostics() -> Result<()> {
        let (node, admin, dir) = node().await?;
        bot(&node, &admin, "c", "Ops", &[]).await?;
        bot(&node, &admin, "d", "Docs", &[]).await?;
        let network = node.network_id().await?;
        let idle = |scope: &str| crate::runtime::AgentAccess::ReadOnly {
            network_id: network.clone(),
            conversation_id: scope.into(),
        };
        let denied = |error: anyhow::Error| format!("{error:#}").contains("is for the primary bot");
        assert!(denied(
            node.tool(idle("c"), "read_logs", json!({}))
                .await
                .expect_err("no live turn")
        ));
        let (trigger, attempt) = start_reply(&node, &admin, "primary").await?;
        let primary = node
            .manager_access_fixture("diag-c", idle("c"), &attempt, &trigger, Provider::Codex)
            .await?;
        assert!(node.tool(primary.clone(), "read_logs", json!({})).await?["records"].is_array());
        let health = node.tool(primary, "read_health", json!({})).await?;
        assert!(health["peers"].is_array() && health["health"]["problems"].is_array());
        let (trigger, attempt) = start_reply_in(&node, &admin, "d", "other").await?;
        let other = node
            .manager_access_fixture("diag-d", idle("d"), &attempt, &trigger, Provider::Codex)
            .await?;
        assert!(denied(
            node.tool(other, "read_health", json!({}))
                .await
                .expect_err("not the primary bot")
        ));
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn write_handlers_report_their_durable_or_staged_effects() -> Result<()> {
        let (node, admin, dir) = node().await?;
        bot(&node, &admin, "c", "Ops", &[]).await?;
        bot(&node, &admin, "d", "Docs", &[]).await?;
        node.settings.lock().unwrap().manager =
            Some(crate::runtime::test_support::manager_settings(
                Provider::Codex,
                dir.clone(),
                "fixture".into(),
            ));
        let network = node.network_id().await?;
        let (trigger, attempt) = start_reply(&node, &admin, "source").await?;
        let idle = AgentAccess::ReadOnly {
            network_id: network.clone(),
            conversation_id: "c".into(),
        };
        let access = node
            .manager_access_fixture(
                "receipts",
                idle.clone(),
                &attempt,
                &trigger,
                Provider::Codex,
            )
            .await?;
        let call = async |tool: Tool,
                          mut args: Value,
                          execution: &str,
                          confirmation: &str|
               -> Result<Value> {
            if tool.needs_call_ref() {
                args["call_ref"] = json!(tool.name());
            }
            let value = node.tool(access.clone(), tool.name(), args.clone()).await?;
            let record = &value["call_record"];
            assert_eq!(record["execution"], execution, "{tool:?}: {value}");
            assert_eq!(record["confirmation"], confirmation, "{tool:?}: {value}");
            assert_eq!(record["approval"], "not_required", "{tool:?}");
            let retry = if confirmation == "pending" {
                "lookup_same_ref"
            } else {
                "none"
            };
            assert_eq!(record["retry"], retry, "{tool:?}");
            if tool.needs_call_ref() {
                let lookup = node
                    .tool(
                        access.clone(),
                        "call_lookup",
                        json!({"call_ref":tool.name()}),
                    )
                    .await?;
                assert_eq!(
                    lookup["call_record"]["execution"], execution,
                    "{tool:?}: {lookup}"
                );
                assert_eq!(
                    lookup["call_record"]["confirmation"], confirmation,
                    "{tool:?}: {lookup}"
                );
                assert_eq!(lookup["call_record"]["retry"], retry, "{tool:?}");
            }
            Ok(value)
        };
        call(
            Tool::UpdateProfile,
            json!({"instructions":"Handle reports"}),
            "applied",
            "confirmed",
        )
        .await?;
        call(
            Tool::ConfigureBot,
            json!({"bot":"d","instructions":"Edit reports"}),
            "applied",
            "confirmed",
        )
        .await?;
        let skill = call(
            Tool::SaveSkill,
            json!({"name":"Reports","description":"Short reports","body":"Read the notes."}),
            "applied",
            "confirmed",
        )
        .await?;
        call(
            Tool::RemoveSkill,
            json!({"skill_id":skill["change"]["skill_id"]}),
            "applied",
            "confirmed",
        )
        .await?;
        let schedule = call(Tool::SaveSchedule, json!({"name":"Read notes","prompt":"Read the notes.","first_run_at_ms":now_ms()+3_600_000}), "applied", "confirmed").await?;
        call(
            Tool::RemoveSchedule,
            json!({"schedule_id":schedule["change"]["schedule_id"]}),
            "applied",
            "confirmed",
        )
        .await?;
        call(
            Tool::Remind,
            json!({"note":"Read notes","in_minutes":10}),
            "applied",
            "confirmed",
        )
        .await?;
        call(
            Tool::MessageBot,
            json!({"bot":"d","text":"Read the report."}),
            "applied",
            "confirmed",
        )
        .await?;
        call(
            Tool::Remember,
            json!({"text":"Uses concise reports"}),
            "unknown",
            "pending",
        )
        .await?;
        let seeded = {
            let identity = node.identity.clone();
            let network = network.clone();
            let trigger = trigger.clone();
            node.store
                .call("agent_tools.fixture_memory", move |store| {
                    store.change_bot(
                        &identity,
                        &network,
                        "c",
                        &trigger,
                        "seed",
                        ChangeRequest::Remember {
                            memory_id: Some("old-note".into()),
                            text: "Old preference".into(),
                        },
                        Provider::Codex,
                        now_ms(),
                    )
                })
                .await?
        };
        assert!(seeded.1);
        let committed = node
            .tool(
                access.clone(),
                "remember",
                json!({"call_ref":"seed",
            "memory_id":"old-note","text":"Old preference"}),
            )
            .await?;
        assert_eq!(committed["state"], "committed");
        assert_eq!(committed["call_record"]["execution"], "applied");
        call(
            Tool::Forget,
            json!({"memory_id":"old-note"}),
            "unknown",
            "pending",
        )
        .await?;
        call(Tool::WorkspaceCommand, json!({"command":{"kind":"create_task","task_id":"receipt-task",
            "owner_bot":"c","title":"Collect notes","request":"Collect the notes.","expected_result":"A list",
            "source_events":[],"dependencies":[],"reply_only":false}}), "applied", "confirmed").await?;
        call(Tool::PlanTasks, json!({"title":"Ship flow","tasks":[
            {"key":"step/one","title":"Step one","request":"Do step one","provider":"codex"},
            {"key":"step two","title":"Step two","request":"Do step two","depends_on":["step/one"],"provider":"antigravity"}
        ]}), "applied", "confirmed").await?;
        call(
            Tool::DelegateTask,
            json!({
                "target_bot_id":"c","title":"Review notes","request":"Review collected notes",
                "parent_task_id":"receipt-task"
            }),
            "applied",
            "confirmed",
        )
        .await?;
        call(
            Tool::TaskGate,
            json!({
                "task_id":"receipt-task","question":"Approve notes?","choices":["Yes","No"]
            }),
            "applied",
            "confirmed",
        )
        .await?;
        call(
            Tool::CreateBot,
            json!({"name":"Archive"}),
            "applied",
            "confirmed",
        )
        .await?;
        call(
            Tool::DeleteBot,
            json!({"bot":"Archive"}),
            "applied",
            "confirmed",
        )
        .await?;
        call(
            Tool::DeleteBot,
            json!({"bot":"Archive"}),
            "not_started",
            "confirmed",
        )
        .await?;
        let denied = node
            .tool(idle, "delete_bot", json!({"bot":"c"}))
            .await
            .unwrap_err();
        let record = &denied
            .downcast_ref::<ToolFailure>()
            .context("tool failure")?
            .response["call_record"];
        assert_eq!(record["approval"], "denied");
        assert_eq!(record["execution"], "not_started");
        let rejected = node
            .tool(access, "delete_bot", json!({"bot":"c"}))
            .await
            .unwrap_err();
        let record = &rejected
            .downcast_ref::<ToolFailure>()
            .context("tool failure")?
            .response["call_record"];
        assert_eq!(record["execution"], "not_started");
        assert_eq!(record["retry"], "none");
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn a_lost_writer_reply_requires_lookup_after_a_committed_mutation() -> Result<()> {
        let (node, _admin, dir) = node().await?;
        let error = node
            .store
            .tool_transaction::<()>("agent_tools.lost_commit_fixture", |store| {
                store.connection.execute(
                    "INSERT INTO identity_meta(key,value) VALUES('lost-tool-fixture','one')",
                    [],
                )?;
                panic!("fixture lost the response after commit");
            })
            .await
            .unwrap_err();
        let failure = ToolFailure::new(
            "create_bot",
            &json!({"call_ref":"same-reference"}),
            FailureStage::Execution,
            &error,
        );
        let record = &failure.response["call_record"];
        assert_eq!(record["execution"], "unknown");
        assert_eq!(record["retry"], "lookup_same_ref");
        assert_eq!(record["call_ref"], "same-reference");
        let count = node
            .store
            .read("agent_tools.read_committed_fixture", |store| {
                Ok(store.connection.query_row(
                    "SELECT COUNT(*) FROM identity_meta WHERE key='lost-tool-fixture'",
                    [],
                    |r| r.get::<_, u64>(0),
                )?)
            })
            .await?;
        assert_eq!(count, 1);
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn a_cloned_access_cannot_reenter_after_backup_reregistration() -> Result<()> {
        use crate::scheduling::{RuntimeSelection, SessionConfig, TurnExecution, TurnRuntime};
        use vibeface_bridge::failure::{FailureKind, ProviderStage};

        let (node, admin, dir) = node().await?;
        bot(&node, &admin, "c", "Ops", &[]).await?;
        let network = node
            .store
            .call("agent_tools.network", move |store| store.network())
            .await?
            .context("network")?;
        let (trigger, attempt) = claim_reply(&node, &admin, "c", "trigger", "boot").await?;
        let claimed = {
            let arg0 = ("c").to_owned();
            let arg1 = (trigger).to_owned();
            node.store
                .call("agent_tools.scheduler_job", move |store| {
                    store.scheduler_job(&arg0, &arg1)
                })
                .await
        }?
        .context("claimed job")?;
        assert!(matches!(
            claimed.state,
            crate::scheduling::JobState::Claimed { .. }
        ));
        assert_eq!(
            claimed
                .runtime
                .as_ref()
                .context("claimed runtime")?
                .execution,
            TurnExecution::NotStarted
        );
        let idle = crate::runtime::AgentAccess::ReadOnly {
            network_id: network.clone(),
            conversation_id: "c".into(),
        };
        let mut runtime = TurnRuntime {
            provider: Provider::Codex,
            model: Some("primary".into()),
            reasoning_effort: None,
            generation: "primary-configuration".into(),
            session_generation: claimed
                .runtime
                .as_ref()
                .context("claimed runtime")?
                .session_generation,
            delivery_id: attempt.clone(),
            stage: ProviderStage::Validate,
            execution: TurnExecution::NotStarted,
            attempted_at_ms: now_ms(),
            switched_from: None,
            switch_reason: None,
        };
        {
            let arg0 = ("c").to_owned();
            let arg1 = (trigger).to_owned();
            let arg2 = (attempt).to_owned();
            let arg3 = (runtime).to_owned();
            node.store
                .call("agent_tools.record_turn_runtime", move |store| {
                    store.record_turn_runtime(&arg0, &arg1, &arg2, &arg3)
                })
                .await
        }?;
        node.register_manager_attempt_fixture(
            "old-token".into(),
            idle.clone(),
            &attempt,
            &trigger,
            Provider::Codex,
        )
        .await?;
        let old = node
            .agent_tokens
            .lock()
            .await
            .get("old-token")
            .cloned()
            .context("old bearer access")?;
        let original_permission = old
            .invocation()
            .context("old manager")?
            .permission_version();
        node.seal_manager_tools(&attempt).await?;
        node.finish_manager_attempt(&attempt).await;
        assert!(!node.agent_tokens.lock().await.contains_key("old-token"));

        runtime.switched_from = Some(RuntimeSelection {
            provider: runtime.provider,
            model: runtime.model.clone(),
            reasoning_effort: runtime.reasoning_effort.clone(),
        });
        runtime.switch_reason = Some(FailureKind::Quota);
        runtime.provider = Provider::Pi;
        runtime.model = Some("backup".into());
        runtime.generation = "backup-configuration".into();
        runtime.session_generation = {
            let arg0 = ("c").to_owned();
            let arg1 = (trigger).to_owned();
            let arg2 = (attempt).to_owned();
            let arg3 = (SessionConfig {
                stable_fingerprint: "backup-stable".into(),
                runtime_fingerprint: "backup-runtime".into(),
                provider: Provider::Pi,
            })
            .to_owned();
            node.store
                .call("agent_tools.switch_scheduler_session", move |store| {
                    store.switch_scheduler_session(&arg0, &arg1, &arg2, &arg3)
                })
                .await
        }?
        .session_generation;
        {
            let arg0 = ("c").to_owned();
            let arg1 = (trigger).to_owned();
            let arg2 = (attempt).to_owned();
            let arg3 = (runtime).to_owned();
            node.store
                .call("agent_tools.record_turn_runtime", move |store| {
                    store.record_turn_runtime(&arg0, &arg1, &arg2, &arg3)
                })
                .await
        }?;
        node.register_manager_attempt_fixture(
            "new-token".into(),
            idle,
            &attempt,
            &trigger,
            Provider::Pi,
        )
        .await?;
        let current = node
            .agent_tokens
            .lock()
            .await
            .get("new-token")
            .cloned()
            .context("new bearer access")?;
        assert!(
            current
                .invocation()
                .context("current manager")?
                .permission_version()
                > original_permission
        );
        let local = node.identity.device_id()?;
        {
            let local = local.clone();
            let old = old.clone();
            let current = current.clone();
            node.store
                .call("agent_tools.permission_fixture", move |store| {
                    assert!(
                        Runtime::check_manager_permission(
                            store,
                            &local,
                            old.invocation().context("old invocation")?
                        )
                        .is_err()
                    );
                    Runtime::check_manager_permission(
                        store,
                        &local,
                        current.invocation().context("current invocation")?,
                    )?;
                    Ok(())
                })
                .await?;
        }
        let before = {
            let arg0 = (network).to_owned();
            node.store
                .call("agent_tools.version_vector", move |store| {
                    store.version_vector(&arg0)
                })
                .await
        }?;
        assert!(
            node.tool(
                old,
                "create_bot",
                json!({"call_ref":"stale-access","name":"Stale bot"})
            )
            .await
            .is_err()
        );
        assert_eq!(
            {
                let arg0 = (network).to_owned();
                node.store
                    .call("agent_tools.version_vector", move |store| {
                        store.version_vector(&arg0)
                    })
                    .await
            }?,
            before
        );
        assert!(
            !{
                let arg0 = ("c").to_owned();
                let arg1 = (trigger).to_owned();
                node.store
                    .call("agent_tools.scheduler_job", move |store| {
                        store.scheduler_job(&arg0, &arg1)
                    })
                    .await
            }?
            .context("job")?
            .tool_calls
        );
        let created = node
            .tool(
                current,
                "create_bot",
                json!({"call_ref":"fresh-access","name":"Fresh bot"}),
            )
            .await?;
        assert_eq!(created["name"], "Fresh bot");
        assert!(created["bot_id"].as_str().is_some());
        assert_ne!(
            {
                let arg0 = (network).to_owned();
                node.store
                    .call("agent_tools.version_vector", move |store| {
                        store.version_vector(&arg0)
                    })
                    .await
            }?,
            before
        );
        node.finish_manager_attempt(&attempt).await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[tokio::test]
    async fn a_directory_of_another_data_epoch_is_rejected_before_loading_anything() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("vibeface-other-epoch-{}", uuid::Uuid::new_v4()));
        crate::config::private_dir(&dir)?;
        std::fs::write(dir.join("data-epoch.json"), br#"{"data_epoch":8}"#)?;
        let error = Runtime::open(&dir)
            .await
            .err()
            .context("another epoch must fail")?;
        assert!(error.to_string().contains(&format!(
            "requires an initialized data epoch {} directory",
            crate::config::DATA_EPOCH
        )));
        assert_eq!(std::fs::read_dir(&dir)?.count(), 1);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn accepted_execution_keeps_its_first_model_after_defaults_change() -> Result<()> {
        let (node, admin, dir) = node().await?;
        bot(&node, &admin, "c", "Bot", &[]).await?;
        let network = node
            .store
            .call("agent_tools.network", move |store| store.network())
            .await?
            .context("network")?;
        post(&node, &admin, &network, "c", "m1", "go").await?;
        node.settings.lock().unwrap().roots = vec![dir.clone()];
        node.providers
            .lock()
            .unwrap()
            .switches
            .execution_models
            .insert(Provider::Codex, "first".into());
        let spec = WorkRequest {
            work_id: WorkSpec::id("c", "message:m1", "frozen"),
            conversation: "c".into(),
            trigger: "message:m1".into(),
            target: node.identity.device_id()?,
            dispatcher: node.identity.device_id()?,
            call_ref: "frozen".into(),
            kind: RequestedWorkKind::Agent(Some(Provider::Codex)),
            model: None,
            cwd: dir.display().to_string(),
            title: "work".into(),
            prompt: "go".into(),
            continues: None,
            parent: None,
            thread: None,
        };
        assert!(
            node.accept_dispatch(&network, spec.clone(), &Value::Null)
                .await?
                .created
        );
        node.providers
            .lock()
            .unwrap()
            .switches
            .execution_models
            .insert(Provider::Codex, "changed".into());
        let (left, right) = tokio::join!(
            node.accept_dispatch(&network, spec.clone(), &Value::Null),
            node.accept_dispatch(&network, spec.clone(), &Value::Null)
        );
        assert!(!left?.created && !right?.created);
        let works = {
            let arg0 = (network).to_owned();
            let arg1 = ("c").to_owned();
            node.store
                .call("agent_tools.works", move |store| store.works(&arg0, &arg1))
                .await
        }?;
        assert_eq!(works.len(), 1);
        assert_eq!(works[0].resolved.model.as_deref(), Some("first"));
        let explicit = WorkRequest {
            work_id: WorkSpec::id("c", "message:m1", "explicit"),
            call_ref: "explicit".into(),
            model: Some("  chosen  ".into()),
            ..spec.clone()
        };
        assert!(
            node.accept_dispatch(&network, explicit.clone(), &Value::Null)
                .await?
                .created
        );
        assert!(
            !node
                .accept_dispatch(
                    &network,
                    WorkRequest {
                        model: Some("chosen".into()),
                        ..explicit.clone()
                    },
                    &Value::Null,
                )
                .await?
                .created
        );
        assert!(
            node.accept_dispatch(
                &network,
                WorkRequest {
                    model: Some("other".into()),
                    ..explicit
                },
                &Value::Null,
            )
            .await
            .is_err()
        );
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
