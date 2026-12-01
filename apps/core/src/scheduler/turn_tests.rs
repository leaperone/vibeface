use super::*;
use crate::{
    crypto::LocalIdentity,
    model::{ResolvedModel, WorkKind},
    providers::Provider,
    runtime::test_support::{bot, manager_settings, node, signed_main_input},
    store::bot_settings::ChangeRequest,
    work::WorkSpec,
};
use std::time::Duration;

struct Fixture {
    node: Arc<Runtime>,
    admin: LocalIdentity,
    directory: PathBuf,
    network: String,
    scope: SessionScope,
    trigger: String,
}

impl Fixture {
    async fn new(task: bool, mode: &str) -> Result<Self> {
        let (node, admin, directory) = node().await?;
        let (workspace, fixture_mode) = (directory.clone(), mode.to_owned());
        node.write_providers(
            move |target| {
                *target.manager = Some(manager_settings(
                    Provider::Pi,
                    workspace.clone(),
                    "fixture".into(),
                ));
                target.local.switches.execution = [Provider::Pi].into();
                target.local.bins.insert(
                    Provider::Pi,
                    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/fixtures")
                        .join(if cfg!(windows) {
                            "fake-pi.cmd"
                        } else {
                            "fake-pi"
                        }),
                );
                target.local.env.apply(
                    Provider::Pi,
                    BTreeMap::from([
                        (
                            "PI_CODING_AGENT_SESSION_DIR".into(),
                            Some(workspace.join("sessions").display().to_string()),
                        ),
                        (
                            "FAKE_PI_RECORDS_DIR".into(),
                            Some(workspace.join("pi-log-records").display().to_string()),
                        ),
                        ("FAKE_PI_MODE".into(), Some(fixture_mode)),
                    ]),
                )
            },
            None,
        )
        .await?;
        let mut settings = node.settings_snapshot();
        settings.roots = vec![directory.clone()];
        node.configure_node(settings, &admin.device_id()?, None)
            .await?;
        ensure!(
            node.apply_provider_launches().await?,
            "fixture configuration stayed pending"
        );
        let readiness = node.provider_readiness(Provider::Pi, "fixture").await;
        ensure!(
            readiness.can_attempt(),
            "fixture Pi readiness: {readiness:?}"
        );
        node.tool_url.set("http://127.0.0.1:1".into()).unwrap();
        bot(&node, &admin, "c", "Turn lifecycle", &[]).await?;
        let network = node.network_id().await?;
        let (scope, trigger) = Self::admit(&node, &admin, &network, &directory, task).await?;
        Ok(Self {
            node,
            admin,
            directory,
            network,
            scope,
            trigger,
        })
    }

    /// Posts a message in the bot's main chat; its text is its ID.
    async fn say(&self, id: &'static str) -> Result<()> {
        let (identity, admin, network) = (
            self.node.identity.clone(),
            self.admin.clone(),
            self.network.clone(),
        );
        self.node
            .store
            .call("turn_test.say", move |store| {
                let sequence = store.messages(&network, "c")?.len() as u64 + 1;
                store.post_input_fixture(
                    &identity,
                    &network,
                    signed_main_input(&admin, &network, "c", id, id, vec![], sequence)?,
                    crate::clock::now_ms(),
                )?;
                Ok(())
            })
            .await
    }

    async fn run_main(&self) -> Result<Value> {
        tokio::time::timeout(
            Duration::from_secs(10),
            super::super::run(
                self.node.clone(),
                self.network.clone(),
                "c".into(),
                SessionScope::Main,
            ),
        )
        .await??
        .context("main turn")
    }

    /// Another provider answers the main chat's next message in a native session of its own.
    async fn answer_elsewhere(&self, reply: &'static str) -> Result<()> {
        let (identity, network) = (self.node.identity.clone(), self.network.clone());
        let limits = self.node.config.scheduling;
        self.node
            .store
            .call("turn_test.answer_elsewhere", move |store| {
                let claimed = store
                    .claim_next_in_session(
                        &identity,
                        &network,
                        &SessionKey {
                            conversation_id: "c".into(),
                            scope: SessionScope::Main,
                        },
                        boot_id(),
                        &SessionConfig {
                            stable_fingerprint: "other-stable".into(),
                            runtime_fingerprint: "other-runtime".into(),
                            provider: Provider::Opencode,
                        },
                        &limits,
                    )?
                    .context("turn for the other provider")?;
                let trigger = claimed.job.trigger.clone();
                let attempt = claimed.job.state.attempt().context("attempt")?.id.clone();
                store.mark_started("c", &trigger, &attempt)?;
                store.save_scheduler_native_id(
                    "c",
                    &trigger,
                    &attempt,
                    "ses-other",
                    "other-token",
                    false,
                )?;
                let shown = Shown {
                    session_generation: claimed.session_generation,
                    ..Shown::default()
                };
                store.record_manager_turn(&attempt, "other", "ses-other", Some("turn"), &shown)?;
                store.finish_job(
                    &identity,
                    &network,
                    "c",
                    &trigger,
                    &attempt,
                    JobOutcome::Completed,
                    reply,
                    crate::clock::now_ms(),
                )?;
                Ok(())
            })
            .await
    }

    async fn main_native(&self) -> Result<Option<String>> {
        self.node
            .store
            .call("turn_test.main_native", move |store| {
                Ok(store.connection.query_row(
                    "SELECT native_id FROM scheduler_sessions WHERE conversation_id='c' AND scope='main'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
    }

    /// What the fixture pi logged, oldest first.
    fn pi_records(&self) -> Result<Vec<Value>> {
        let mut paths: Vec<_> = std::fs::read_dir(self.directory.join("pi-log-records"))?
            .map(|entry| Ok(entry?.path()))
            .collect::<Result<_>>()?;
        paths.retain(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        });
        paths.sort();
        paths
            .into_iter()
            .map(|path| Ok(serde_json::from_slice(&std::fs::read(path)?)?))
            .collect()
    }

    async fn admit(
        node: &Runtime,
        admin: &LocalIdentity,
        network: &str,
        directory: &std::path::Path,
        task: bool,
    ) -> Result<(SessionScope, String)> {
        let (identity, admin, network, directory) = (
            node.identity.clone(),
            admin.clone(),
            network.to_owned(),
            directory.to_owned(),
        );
        node.store
            .call("turn_test.admit", move |store| {
                let now = crate::clock::now_ms();
                store.append_event(
                    &identity,
                    &network,
                    "c",
                    signed_main_input(&admin, &network, "c", "origin", "fixture", vec![], 1)?,
                    vec![],
                    now,
                )?;
                if task {
                    let local = identity.device_id()?;
                    let work_id = WorkSpec::id("c", "message:origin", "turn");
                    store.accept_work_fixture(
                        &identity,
                        &network,
                        WorkSpec {
                            work_id: work_id.clone(),
                            conversation: "c".into(),
                            trigger: "message:origin".into(),
                            target: local.clone(),
                            dispatcher: local,
                            call_ref: "turn".into(),
                            kind: WorkKind::Task,
                            model: None,
                            resolved: ResolvedModel {
                                provider: Provider::Pi,
                                model: Some("fixture".into()),
                            },
                            cwd: directory.to_string_lossy().into_owned(),
                            title: "Turn".into(),
                            prompt: "fixture".into(),
                            continues: None,
                            parent: None,
                            thread: None,
                        },
                        now,
                    )?;
                    Ok((
                        SessionScope::Task {
                            work_id: work_id.clone(),
                        },
                        crate::scheduling::task_trigger(&work_id),
                    ))
                } else {
                    store.change_bot(
                        &identity,
                        &network,
                        "c",
                        "message:origin",
                        "schedule",
                        ChangeRequest::SaveSchedule {
                            schedule_id: None,
                            name: "Turn".into(),
                            prompt: "fixture".into(),
                            first_run_at_ms: now,
                            every_minutes: Some(5),
                            enabled: None,
                        },
                        Provider::Pi,
                        now,
                    )?;
                    let due = store.admit_due_schedules(&identity, &network, now)?;
                    let (_, trigger) = due.into_iter().next().context("due schedule")?;
                    Ok((
                        SessionScope::Routine {
                            trigger: trigger.clone(),
                        },
                        trigger,
                    ))
                }
            })
            .await
    }

    async fn sql(&self, sql: &'static str) -> Result<()> {
        self.node
            .store
            .call("turn_test.sql", move |store| {
                Ok(store.connection.execute_batch(sql)?)
            })
            .await
    }

    async fn run(&self) -> Result<Option<Value>> {
        tokio::time::timeout(
            Duration::from_secs(10),
            super::super::run(
                self.node.clone(),
                self.network.clone(),
                "c".into(),
                self.scope.clone(),
            ),
        )
        .await?
    }

    async fn owner(&self) -> Result<TurnAttempt> {
        let prepared = prepare_turn(&self.node, &self.network, "c", &self.scope).await?;
        let mut owner = TurnAttempt::claim(
            self.node.clone(),
            self.network.clone(),
            "c".into(),
            self.scope.clone(),
            prepared,
        )
        .await?
        .context("claimed turn")?;
        owner.record_initial_runtime().await?;
        let cancel = self
            .node
            .register_manager_attempt(
                owner.phase.round()?.token.clone(),
                &owner.network,
                &owner.conversation,
                &owner.attempt.id,
                &owner.job.trigger,
                Provider::Pi,
                owner.environment.permission_epoch,
            )
            .await?;
        owner.phase.register(cancel)?;
        owner.reserve_and_activate().await?;
        Ok(owner)
    }

    async fn facts(&self) -> Result<(SchedulerJob, u64, u64, usize)> {
        let trigger = self.trigger.clone();
        self.node.store.call("turn_test.facts", move |store| {
            let job = store.scheduler_job("c", &trigger)?.context("job")?;
            let budget = store.connection.query_row("SELECT COALESCE(sum(used),0) FROM budget_days", [], |row| row.get(0))?;
            let native = store.connection.query_row(
                "SELECT (SELECT count(*) FROM manager_turns)+(SELECT count(*) FROM manager_processes)", [], |row| row.get(0))?;
            Ok((job, budget, native, store.pending_checks()?.len()))
        }).await
    }

    fn prompts(&self) -> Result<usize> {
        let records = self.directory.join("pi-log-records");
        if !records.exists() {
            return Ok(0);
        }
        let mut count = 0;
        for entry in std::fs::read_dir(records)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                let record: Value = serde_json::from_slice(&std::fs::read(path)?)?;
                count += usize::from(record.get("prompt").is_some());
            }
        }
        Ok(count)
    }

    async fn close(self, result: Result<()>) -> Result<()> {
        self.node.shutdown().await;
        drop(self.node);
        std::fs::remove_dir_all(self.directory)?;
        result
    }
}

#[tokio::test]
async fn admission_errors_release_registration_and_refund_without_native_execution() -> Result<()> {
    for case in ["budget", "activation", "unknown_write"] {
        let fixture = Fixture::new(case != "activation", "reply").await?;
        let result = async {
            fixture.sql("CREATE TABLE activated(count INTEGER); CREATE TABLE charged(count INTEGER);
                CREATE TRIGGER activation_record AFTER UPDATE OF state ON scheduler_jobs WHEN NEW.state='running' AND OLD.state!='running'
                BEGIN INSERT INTO activated VALUES(1); END;
                CREATE TRIGGER charge_record AFTER INSERT ON budget_days BEGIN INSERT INTO charged VALUES(1); END;").await?;
            fixture.sql(match case {
                "budget" => "CREATE TRIGGER fail_budget BEFORE INSERT ON budget_days
                    BEGIN SELECT RAISE(FAIL,'controlled budget reservation failure'); END;",
                "activation" => "CREATE TRIGGER fail_activation BEFORE UPDATE OF state ON scheduler_jobs WHEN NEW.state='running'
                    BEGIN SELECT RAISE(FAIL,'controlled local activation failure'); END;",
                _ => "CREATE TRIGGER fail_unknown BEFORE UPDATE OF runtime ON scheduler_jobs
                    WHEN json_extract(NEW.runtime,'$.execution')='unknown'
                    BEGIN SELECT RAISE(FAIL,'controlled pre-submission write failure'); END;",
            }).await?;
            let invocation = fixture.run().await.with_context(|| format!("run admission failure case {case}"))?.context("failed invocation")?;
            let (job, budget, native, pending) = fixture.facts().await?;
            assert_eq!(invocation["state"], "failed", "{case}: {:?}", job.state);
            let JobState::Failed { failure, .. } = &job.state else { bail!("{case}: unexpected state {:?}", job.state) };
            let expected_fault = match case { "budget" => "controlled budget reservation failure", "activation" => "controlled local activation failure", _ => "controlled pre-submission write failure" };
            ensure!(failure.detail.contains(expected_fault), "{case} did not reach {expected_fault}: {failure:?}");
            assert_eq!((budget, native, pending, fixture.prompts()?), (0, 0, 0, 0), "{case}");
            assert_eq!(job.runtime.context("runtime")?.execution, TurnExecution::NotStarted, "{case}");
            let boundaries = fixture.node.store.call("turn_test.admission_boundaries", move |store| {
                let activated: u64 = store.connection.query_row("SELECT count(*) FROM activated", [], |row| row.get(0))?;
                let charged: u64 = store.connection.query_row("SELECT count(*) FROM charged", [], |row| row.get(0))?;
                Ok((activated, charged))
            }).await?;
            // AgentTask registration marks Running before budget admission and local publication.
            assert_eq!(boundaries, match case { "budget" => (1, 0), "activation" => (0, 1), _ => (1, 1) }, "{case}");
            assert!(fixture.node.agent_tokens.lock().await.is_empty());
            assert!(fixture.node.manager_controls.lock().await.is_empty());
            Ok(())
        }.await;
        fixture.close(result).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_failed_primary_refund_consumes_its_reservation_before_the_final_window() -> Result<()> {
    for case in ["refund", "terminal", "failure_record"] {
        let fixture = Fixture::new(false, "reply").await?;
        let result = async {
            let owner = fixture.owner().await?;
            fixture.sql(match case {
                "refund" => "CREATE TRIGGER fail_refund BEFORE UPDATE OF used ON budget_days WHEN NEW.used < OLD.used
                    BEGIN SELECT RAISE(FAIL,'controlled primary refund failure'); END;",
                "terminal" => "CREATE TRIGGER fail_terminal BEFORE UPDATE OF state ON scheduler_jobs WHEN NEW.state='failed'
                    BEGIN SELECT RAISE(FAIL,'controlled terminal write failure'); END;",
                _ => "CREATE TRIGGER fail_failure_record BEFORE UPDATE OF runtime ON scheduler_jobs WHEN NEW.runtime IS NOT NULL
                    BEGIN SELECT RAISE(FAIL,'controlled failure recording failure'); END;",
            }).await?;
            // Every fault leaves a final Err before any reply is committed. failure_record
            // skips the primary refund, so only the fallback window can return its unit.
            let error = owner.finish(Err(anyhow::anyhow!("controlled local failure"))).await.expect_err(case);
            let detail = format!("{error:#}");
            let expected_fault = match case { "refund" => "controlled primary refund failure", "terminal" => "controlled terminal write failure", _ => "controlled failure recording failure" };
            assert!(detail.contains(expected_fault), "{case}: {detail}");
            // A retained first-window reservation would retry the failing refund, or try to
            // subtract a second unit after the terminal-write fault, and add this context.
            assert!(!detail.contains("scheduler budget refund failed"), "{case}: {detail}");
            let (job, budget, native, pending) = fixture.facts().await?;
            assert!(matches!(job.state, JobState::Running { .. }), "{case}: {:?}", job.state);
            assert_eq!((budget, native, pending, fixture.prompts()?), (u64::from(case == "refund"), 0, 0, 0), "{case}");
            let network = fixture.network.clone();
            let replies = fixture.node.store.call("turn_test.no_refund_failure_reply", move |store| {
                Ok(store.messages(&network, "c")?.into_iter().filter(|message| message.role == Role::Assistant).count())
            }).await?;
            assert_eq!(replies, 0, "{case}");
            assert!(fixture.node.agent_tokens.lock().await.is_empty());
            assert!(fixture.node.manager_controls.lock().await.is_empty());
            Ok(())
        }.await;
        fixture.close(result).await?;
    }
    Ok(())
}

#[tokio::test]
async fn cancellation_requires_a_completed_fence_and_unknown_keeps_its_charge() -> Result<()> {
    for failed_fence in [false, true] {
        let fixture = Fixture::new(false, "reply").await?;
        let result = async {
            let owner = fixture.owner().await?;
            if failed_fence {
                fixture.sql("CREATE TRIGGER fail_fence BEFORE UPDATE OF permission_version ON scheduler_sessions
                    WHEN NEW.permission_version>OLD.permission_version AND NOT EXISTS(SELECT 1 FROM pending_checks)
                    BEGIN SELECT RAISE(FAIL,'controlled persistent fence failure'); END;").await?;
            }
            let invocation = owner.finish(Err(ManagerError {
                stage: ProviderStage::Validate, outcome: manager::ManagerFailure::Cancelled,
                start: manager::StartEvidence::NotStarted, session_id: None,
                failure: ExecFailure::new(FailureKind::Unknown, "controlled pre-submission cancellation"),
            }.into())).await?;
            assert_eq!(invocation["state"], if failed_fence { "reconciling" } else { "cancelled" });
            let (job, budget, native, pending) = fixture.facts().await?;
            assert_eq!((budget, native, pending, fixture.prompts()?), if failed_fence { (1, 0, 1, 0) } else { (0, 0, 0, 0) });
            assert!(matches!((failed_fence, job.state), (true, JobState::Reconciling { .. }) | (false, JobState::Cancelled { .. })));
            assert!(fixture.node.agent_tokens.lock().await.is_empty());
            assert!(fixture.node.manager_controls.lock().await.is_empty());
            Ok(())
        }.await;
        fixture.close(result).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_successful_sdk_return_with_a_record_failure_is_never_submitted_again() -> Result<()> {
    let fixture = Fixture::new(false, "reply").await?;
    let result = async {
        fixture.sql("CREATE TRIGGER fail_success_record BEFORE UPDATE OF runtime ON scheduler_jobs
            WHEN json_extract(NEW.runtime,'$.stage')='record' AND json_extract(NEW.runtime,'$.execution')='started'
            BEGIN SELECT RAISE(FAIL,'controlled successful return record failure'); END;").await?;
        assert_eq!(fixture.run().await?.context("invocation")?["state"], "reconciling");
        let (job, budget, _, pending) = fixture.facts().await?;
        assert!(matches!(job.state, JobState::Reconciling { .. }));
        assert_eq!((budget, pending, fixture.prompts()?), (1, 1, 1));
        assert_eq!(job.runtime.context("runtime")?.execution, TurnExecution::Unknown);
        let network = fixture.network.clone();
        fixture.node.store.call("turn_test.no_premature_reply", move |store| {
            assert_eq!(store.messages(&network, "c")?.into_iter().filter(|message| message.role == Role::Assistant).count(), 0);
            Ok(())
        }).await?;
        assert!(fixture.node.agent_tokens.lock().await.is_empty());
        assert!(fixture.node.manager_controls.lock().await.is_empty());
        Ok(())
    }.await;
    fixture.close(result).await
}

#[tokio::test]
async fn a_registered_backup_keeps_one_reservation_and_closes_before_a_failed_switch() -> Result<()>
{
    for failed_switch in [false, true] {
        let fixture = Fixture::new(false, "refuse-model").await?;
        let result = async {
            fixture.node.write_providers(|target| {
                target.manager.as_mut().context("manager")?.backup = BackupPolicy {
                    automatic: true,
                    candidates: vec![BackupModel { provider: Provider::Pi, model: "backup".into(), reasoning_effort: None }],
                };
                Ok(())
            }, None).await?;
            ensure!(fixture.node.apply_provider_launches().await?, "backup configuration stayed pending");
            fixture.sql("CREATE TABLE charges(count INTEGER);
                CREATE TRIGGER record_charge AFTER INSERT ON budget_days BEGIN INSERT INTO charges VALUES(1); END;").await?;
            if failed_switch {
                fixture.sql("CREATE TRIGGER fail_switch BEFORE UPDATE OF session_generation ON scheduler_sessions
                    WHEN NEW.session_generation > OLD.session_generation
                        AND OLD.active IS NOT NULL AND NEW.active = OLD.active
                    BEGIN SELECT RAISE(FAIL,'controlled backup switch write failure'); END;").await?;
            }
            assert_eq!(fixture.run().await?.context("invocation")?["state"], "failed");
            let (job, budget, native, pending) = fixture.facts().await?;
            assert_eq!((budget, native, pending, fixture.prompts()?), (1, 0, 0, if failed_switch { 1 } else { 2 }));
            let runtime = job.runtime.context("runtime")?;
            assert_eq!(runtime.execution, TurnExecution::NotStarted);
            assert_eq!(runtime.model.as_deref(), Some(if failed_switch { "fixture" } else { "backup" }));
            assert_eq!(runtime.switch_reason, if failed_switch { None } else { Some(FailureKind::NoModel) });
            fixture.node.store.call("turn_test.single_charge", |store| {
                let charges: u64 = store.connection.query_row("SELECT count(*) FROM charges", [], |row| row.get(0))?;
                assert_eq!(charges, 1);
                Ok(())
            }).await?;
            assert!(fixture.node.agent_tokens.lock().await.is_empty());
            assert!(fixture.node.manager_controls.lock().await.is_empty());
            Ok(())
        }.await;
        fixture.close(result).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_readiness_backup_commits_its_result_with_the_original_admission() -> Result<()> {
    let fixture = Fixture::new(false, "reply").await?;
    let result = async {
        let missing = fixture.directory.join("missing-claude");
        fixture
            .node
            .write_providers(
                move |target| {
                    let manager = target.manager.as_mut().context("manager")?;
                    manager.provider = Provider::Claude;
                    manager.backup = BackupPolicy {
                        automatic: true,
                        candidates: vec![BackupModel {
                            provider: Provider::Pi,
                            model: "backup".into(),
                            reasoning_effort: None,
                        }],
                    };
                    target.local.switches.execution = [Provider::Claude, Provider::Pi].into();
                    target.local.bins.insert(Provider::Claude, missing);
                    Ok(())
                },
                None,
            )
            .await?;
        ensure!(
            fixture.node.apply_provider_launches().await?,
            "readiness backup configuration stayed pending"
        );
        assert_eq!(
            fixture.run().await?.context("invocation")?["state"],
            "completed"
        );
        let (job, budget, native, pending) = fixture.facts().await?;
        assert_eq!((budget, native, pending, fixture.prompts()?), (1, 0, 0, 1));
        let runtime = job.runtime.context("runtime")?;
        assert_eq!(runtime.provider, Provider::Pi);
        assert_eq!(runtime.model.as_deref(), Some("backup"));
        assert_eq!(
            runtime
                .switched_from
                .context("previous selection")?
                .provider,
            Provider::Claude
        );
        let trigger = fixture.trigger.clone();
        let network = fixture.network.clone();
        fixture
            .node
            .store
            .call("turn_test.one_reply", move |store| {
                assert_eq!(
                    store
                        .scheduler_jobs("c")?
                        .into_iter()
                        .filter(|job| job.trigger == trigger)
                        .count(),
                    1
                );
                let replies: Vec<_> = store
                    .messages(&network, "c")?
                    .into_iter()
                    .filter(|message| message.role == Role::Assistant)
                    .collect();
                assert_eq!(replies.len(), 1);
                assert_eq!(replies[0].text, "Hello");
                Ok(())
            })
            .await?;
        assert!(fixture.node.agent_tokens.lock().await.is_empty());
        assert!(fixture.node.manager_controls.lock().await.is_empty());
        Ok(())
    }
    .await;
    fixture.close(result).await
}

#[tokio::test]
async fn a_provider_that_comes_back_resumes_its_session_or_rebuilds_a_lost_one() -> Result<()> {
    for lost in [false, true] {
        let fixture = Fixture::new(false, "reply").await?;
        let result = async {
            fixture.say("m1").await?;
            fixture.run_main().await?;
            let first = fixture.main_native().await?.context("pi session")?;
            fixture.say("m2").await?;
            fixture
                .answer_elsewhere("reply from the other provider")
                .await?;
            assert_eq!(fixture.main_native().await?.as_deref(), Some("ses-other"));
            if lost {
                let launch = fixture
                    .pi_records()?
                    .into_iter()
                    .find(|record| record["argv"].is_array())
                    .context("pi launch")?;
                let sessions = launch["session_dir"]
                    .as_str()
                    .context("session directory")?;
                for entry in std::fs::read_dir(sessions)? {
                    std::fs::remove_file(entry?.path())?;
                }
            }
            fixture.say("m3").await?;
            let invocation = fixture.run_main().await?;
            assert_eq!(invocation["state"], "completed", "{invocation}");

            let prompts: Vec<String> = fixture
                .pi_records()?
                .iter()
                .filter_map(|record| record["prompt"].as_str().map(str::to_owned))
                .collect();
            assert_eq!(prompts.len(), 2, "one prompt per pi turn");
            let start = prompts[1].rfind("\n\n{").context("prompt data")?;
            let data: Value = serde_json::from_str(&prompts[1][start + 2..])?;
            let texts: Vec<&str> = data["conversation"]["messages"]
                .as_array()
                .context("messages")?
                .iter()
                .filter_map(|row| row["text"].as_str())
                .collect();
            assert_eq!(data["trigger"]["event"]["body"]["text"], "m3");
            assert_eq!(data["handoff"]["source_provider"], "opencode");
            let native = fixture.main_native().await?.context("pi session")?;
            if lost {
                assert_ne!(native, first, "pi no longer has the parked session");
                assert_eq!(data["conversation"]["resumed_session"], false);
                for text in ["m1", "Hello", "m2", "reply from the other provider"] {
                    assert!(texts.contains(&text), "{text} missing from {texts:?}");
                }
            } else {
                assert_eq!(native, first, "the parked pi session came back");
                assert_eq!(data["conversation"]["resumed_session"], true);
                assert_eq!(
                    texts,
                    ["m2", "reply from the other provider"],
                    "only what the session missed while it was parked"
                );
            }
            Ok(())
        }
        .await;
        fixture.close(result).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_deferred_launch_change_does_not_fail_a_turn_on_a_per_turn_provider() -> Result<()> {
    let fixture = Fixture::new(false, "reply").await?;
    let result = async {
        // A bot that applies a settings card mid-turn leaves the launch change deferred.
        let pending = &fixture.node.pending_provider_launches;
        pending.store(true, std::sync::atomic::Ordering::SeqCst);
        let readiness = fixture
            .node
            .provider_readiness(Provider::Pi, "fixture")
            .await;
        assert!(
            readiness.can_attempt(),
            "Pi starts a process per turn: {readiness:?}"
        );
        let invocation = fixture.run().await?.context("invocation")?;
        assert_eq!(invocation["state"], "completed", "{invocation}");
        assert!(
            pending.load(std::sync::atomic::Ordering::SeqCst),
            "the Pi turn neither waited for nor applied the launch change"
        );
        Ok(())
    }
    .await;
    fixture.close(result).await
}
