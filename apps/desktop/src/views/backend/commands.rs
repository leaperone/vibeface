use super::*;
use std::{future::Future, pin::Pin};

fn provider_supports_execution(provider: &Value) -> bool {
    provider
        .get("supports")
        .and_then(Value::as_array)
        .is_some_and(|supports| supports.iter().any(|role| role == "execution"))
}

fn provider_has_execution_role(provider: &Value) -> bool {
    provider
        .get("roles")
        .and_then(Value::as_array)
        .is_some_and(|roles| roles.iter().any(|role| role == "execution"))
}

fn provider_change(
    provider: Provider,
    bot: Option<bool>,
    execution: Option<bool>,
) -> vibeface_client::ProviderSettings {
    vibeface_client::ProviderSettings {
        provider,
        bot,
        execution,
        execution_model: None,
        bin: None,
        app_server: None,
        opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
        connect_local: false,
        env: BTreeMap::new(),
    }
}

/// Whether a node settings read shows the primary switch applied: the manager runs `target` and
/// no provider the plan turned off still holds the execution role.
/// Each provider's bot and execution roles from a node settings response, keyed like
/// `AiSettingsState::providers` (display name), so the screen never shows stale roles.
fn ai_roles_from_response(current: &Value) -> Vec<(String, bool, bool)> {
    current
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let provider: Provider = serde_json::from_value(row.get("provider")?.clone()).ok()?;
            let roles = row.get("roles").and_then(Value::as_array);
            let has = |role: &str| roles.is_some_and(|roles| roles.iter().any(|item| item == role));
            Some((
                crate::views::ai_settings::provider_name(&provider).to_owned(),
                has("agent"),
                has("execution"),
            ))
        })
        .collect()
}

fn ai_primary_applied(current: &Value, target: &Provider, cleared: &[Provider]) -> bool {
    let Ok(target_value) = serde_json::to_value(target) else {
        return false;
    };
    let manager_matches = current
        .get("settings")
        .and_then(|settings| settings.get("manager"))
        .and_then(|manager| manager.get("provider"))
        == Some(&target_value);
    let providers = current
        .get("providers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    manager_matches
        && cleared.iter().all(|provider| {
            let Ok(id) = serde_json::to_value(provider) else {
                return false;
            };
            !providers
                .iter()
                .any(|row| row.get("provider") == Some(&id) && provider_has_execution_role(row))
        })
}

/// Mirrors Web's `selectCoordinator` / `selectSimplePrimary` (ai-settings.tsx ~540-600, 834-845)
/// with `multi_tool` being the screen's mode. An empty plan means nothing to write.
fn ai_primary_plan(
    current: &Value,
    target: &Provider,
    multi_tool: bool,
) -> Result<Vec<vibeface_client::ProviderSettings>> {
    let settings = current.get("settings").context("设备响应格式无效")?;
    let providers = current
        .get("providers")
        .and_then(Value::as_array)
        .context("设备响应格式无效")?;
    let target_value = serde_json::to_value(target)?;
    let target_row = providers
        .iter()
        .find(|provider| provider.get("provider") == Some(&target_value))
        .context("设备响应格式无效")?;
    let supports_execution = provider_supports_execution(target_row);
    let manager = settings.get("manager").filter(|value| !value.is_null());
    let previous = manager.and_then(|value| value.get("provider")).cloned();
    let already_primary = previous.as_ref() == Some(&target_value);
    if multi_tool {
        if already_primary {
            return Ok(Vec::new());
        }
        // botOnChange: a device not set up yet also runs tasks on its first bot.
        let first = manager.is_none()
            && settings
                .get("roots")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            && !providers.iter().any(provider_has_execution_role);
        return Ok(vec![provider_change(
            target.clone(),
            Some(true),
            (first && supports_execution).then_some(true),
        )]);
    }
    if already_primary && (!supports_execution || provider_has_execution_role(target_row)) {
        return Ok(Vec::new());
    }
    let mut plan = vec![provider_change(
        target.clone(),
        Some(true),
        supports_execution.then_some(true),
    )];
    if let Some(previous) = previous
        && previous != target_value
        && let Some(previous_row) = providers
            .iter()
            .find(|provider| provider.get("provider") == Some(&previous))
        && provider_has_execution_role(previous_row)
    {
        let previous = serde_json::from_value(previous)?;
        plan.push(provider_change(previous, None, Some(false)));
    }
    Ok(plan)
}

fn ai_settings_from_response(current: &Value) -> Result<vibeface_client::NodeSettings> {
    serde_json::from_value(
        current
            .get("settings")
            .cloned()
            .context("设备响应格式无效")?,
    )
    .context("设备响应格式无效")
}

fn ai_backup_remove_plan(
    current: &Value,
    index: usize,
) -> Result<Option<vibeface_client::NodeSettings>> {
    let settings = ai_settings_from_response(current)?;
    let Some(mut manager) = settings.manager.clone() else {
        return Ok(None);
    };
    if index >= manager.backup.candidates.len() {
        return Ok(None);
    }
    manager.backup.candidates.remove(index);
    if manager.backup.candidates.is_empty() {
        manager.backup.automatic = false;
    }
    crate::views::ai_settings::validate_backup_policy(&manager.backup)
        .map_err(anyhow::Error::msg)?;
    Ok(Some(vibeface_client::NodeSettings {
        roots: settings.roots,
        manager: Some(manager),
    }))
}

fn ai_roots_remove_plan(
    current: &Value,
    index: usize,
) -> Result<Option<vibeface_client::NodeSettings>> {
    let settings = ai_settings_from_response(current)?;
    if index >= settings.roots.len() {
        return Ok(None);
    }
    let mut roots = settings.roots;
    roots.remove(index);
    Ok(Some(vibeface_client::NodeSettings {
        roots,
        manager: settings.manager,
    }))
}

impl Backend {
    /// Re-read node settings and hand roles and settings to the AI settings screen. Errors are
    /// ignored: the screen keeps its last read and the user can 重新读取.
    pub(crate) async fn reread_ai_settings(&mut self) {
        let Ok(value) = self.read_node(ReadRequest::NodeSettings).await else {
            return;
        };
        let Ok(settings) = ai_settings_from_response(&value) else {
            return;
        };
        let _ = self
            .emit(Event::AiRolesRead(ai_roles_from_response(&value)))
            .await;
        let _ = self.emit(Event::AiSettingsRead(settings)).await;
    }

    pub(super) async fn run(&mut self, command: Command) -> Result<()> {
        #[cfg(test)]
        Self::test_phase("run-enter");
        self.dispatch_command(command).await
    }

    // The monolithic async match reserved about 1.6 MiB for debug poll temporaries.
    // Each command now owns one future behind this dispatch boundary.
    fn dispatch_command(
        &mut self,
        command: Command,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        match command {
            Command::RestoreProfile {
                conversation_id,
                record,
            } => Box::pin(async move {
                self.restore_profile(&conversation_id, &record).await?;
                Ok(())
            }),
            Command::LoadHistory {
                conversation_id,
                section,
            } => Box::pin(async move {
                self.start_history_page(&conversation_id, section).await?;
                Ok(())
            }),
            Command::SendStaged(id) => Box::pin(async move {
                {
                    ensure!(self.state.online, "原连接尚未恢复，操作保留在本机");
                    let client = self.client()?.clone();
                    let completion = self.completion.clone();
                    let generation = client.generation().to_owned();
                    tokio::spawn(async move {
                        let result = client.send_staged(&id).await;
                        let _ = completion
                            .send(Completed {
                                generation,
                                input: None,
                                sent_attachments: None,
                                form_id: None,
                                copy_token: false,
                                delivery: false,
                                result,
                            })
                            .await;
                    });
                };
                Ok(())
            }),
            Command::ReviewSettings(id) => Box::pin(async move {
                self.review_settings(&id).await?;
                Ok(())
            }),
            Command::AcknowledgeOperatorUnknown(node_id) => Box::pin(async move {
                self.acknowledge_operator(&node_id).await?;
                Ok(())
            }),
            Command::SwitchProfile(id) => Box::pin(async move {
                self.switch_profile(&id).await?;
                Ok(())
            }),
            Command::WatchRecord(record) => Box::pin(async move {
                {
                    self.active_record = record;
                    self.last_record_read = tokio::time::Instant::now();
                };
                Ok(())
            }),
            Command::ConfirmIdentityBackup(digest) => Box::pin(async move {
                {
                    let (key, plan) = self
                        .identity_plan
                        .as_mut()
                        .context("没有待确认的恢复文件")?;
                    ensure!(
                        plan.backup_sha256() == digest,
                        "恢复文件确认与当前计划不一致"
                    );
                    plan.submit(key).await?;
                    self.publish_identity_plan();
                    let _ = self
                        .emit(Event::Notice(
                            "已提交原身份计划。等待恢复生效或管理设备处理，未自动恢复写入。".into(),
                        ))
                        .await;
                };
                Ok(())
            }),
            Command::ReconcileIdentity => Box::pin(async move {
                {
                    let (key, plan) = self
                        .identity_plan
                        .as_mut()
                        .context("请先解锁并读取原身份计划")?;
                    plan.reconcile(key).await?;
                    self.publish_identity_plan();
                };
                Ok(())
            }),
            Command::DiscardIdentity => Box::pin(async move {
                {
                    let Some((key, plan)) = self.identity_plan.take() else {
                        anyhow::bail!("没有已读取的身份计划")
                    };
                    if !matches!(
                        plan.state(),
                        vibeface_client::IdentityOperationState::Prepared
                            | vibeface_client::IdentityOperationState::Applied
                            | vibeface_client::IdentityOperationState::Stopped
                    ) {
                        self.identity_plan = Some((key, plan));
                        anyhow::bail!("身份计划结果未知，须先对账");
                    }
                    plan.discard()?;
                    self.state.identity_plan = None;
                    self.publish();
                };
                Ok(())
            }),
            Command::Refresh => Box::pin(async move {
                if self.client.is_some() {
                    if self.state.online {
                        self.refresh().await?
                    } else {
                        self.retry_at = tokio::time::Instant::now();
                        self.maintain().await?;
                    }
                }
                Ok(())
            }),
            Command::Disconnect => Box::pin(async move {
                {
                    self.cancel_reconnect().await?;
                    if let Some(client) = self.client.take() {
                        client.close();
                    }
                    self.active_record = ActiveRecord::None;
                    self.pushes = None;
                    self.reconnect = None;
                    self.active_entry = None;
                    self.conversation = None;
                    self.attachments.clear();
                    self.key = None;
                    self.state = Snapshot {
                        generation: self.state.generation + 1,
                        status: "已断开。个人网络数据和 Node 保持原样。".into(),
                        ..Default::default()
                    };
                    self.publish();
                };
                Ok(())
            }),
            Command::Conversation(id) => Box::pin(async move {
                {
                    ensure!(
                        self.state.bots.iter().any(|bot| bot.conversation_id == id),
                        "当前档案没有已验证的Bot目标"
                    );
                    if self.conversation.as_ref() != Some(&id) {
                        self.history_state = None;
                    }
                    self.state.live.clear();
                    self.conversation = Some(id);
                    if self.state.online {
                        self.refresh().await?;
                    } else {
                        self.publish();
                    }
                };
                Ok(())
            }),
            Command::ReadNotificationRecord {
                notification_id,
                conversation_id,
                target,
            } => Box::pin(async move {
                let key = serde_json::to_string(&(
                    notification_id.clone(),
                    conversation_id.clone(),
                    &target,
                ))?;
                self.state.notification_record_key = Some(key);
                self.state.notification_record = None;
                self.state.notification_record_error = None;
                self.state.notification_record_loading = true;
                self.publish();
                let result = self
                    .client()?
                    .read_notification_record(notification_id, conversation_id, target)
                    .await;
                self.state.notification_record_loading = false;
                match result {
                    Ok(record) => self.state.notification_record = Some(record),
                    Err(error) => self.state.notification_record_error = Some(error.to_string()),
                }
                self.publish();
                Ok(())
            }),
            Command::Save {
                editor,
                values,
                conversation_id,
            } => Box::pin(async move {
                {
                    let id = values.get("_submission_id").cloned();
                    self.form_id = id.clone();
                    self.form_owner = values.get("_owner_node_id").cloned();
                    let immediate = matches!(
                        &editor,
                        Editor::Connect
                            | Editor::ConnectLocal
                            | Editor::CreateNetwork
                            | Editor::Join
                            | Editor::Recovery
                            | Editor::CreateProfile
                            | Editor::CloseSettings(_)
                            | Editor::Logs
                            | Editor::Member(_)
                            | Editor::CorrectTask(..)
                    );
                    let identity_operation = matches!(
                        &editor,
                        Editor::Connect
                            | Editor::ConnectLocal
                            | Editor::Join
                            | Editor::CreateNetwork
                            | Editor::Recovery
                    );
                    if identity_operation {
                        self.identity_busy = true;
                        self.publish();
                    }
                    let result = self.save(editor, values, conversation_id).await;
                    if identity_operation {
                        self.identity_busy = false;
                        self.publish();
                    }
                    self.form_id = None;
                    self.form_owner = None;
                    result?;
                    if immediate && let Some(id) = id {
                        let _ = self.emit(Event::FormSaved(id)).await;
                    }
                };
                Ok(())
            }),
            Command::Input {
                conversation_id,
                draft,
                owner,
            } => Box::pin(async move {
                let result: Result<String> = async {
                    draft.validate().map_err(anyhow::Error::msg)?;
                    let clear_scope = owner
                        .as_ref()
                        .and_then(|owner| owner.attachment_scope.clone())
                        .unwrap_or_else(|| conversation_id.clone());
                    self.send_draft(
                        conversation_id,
                        draft,
                        None,
                        owner.clone(),
                        Some(clear_scope),
                    )
                    .await
                }
                .await;
                if let Err(error) = result {
                    if let Some(owner) = owner {
                        let _ = self
                            .emit(Event::InputFailed {
                                owner,
                                error: format!("输入保存或确认未完成，编辑器内容保留：{error}"),
                            })
                            .await;
                    } else {
                        return Err(error);
                    }
                }
                Ok(())
            }),
            Command::Feedback {
                conversation_id,
                bot_id,
                source,
                text,
            } => Box::pin(async move {
                let result: Result<String> = async {
                    let message = crate::views::feedback::feedback_message_for_source(
                        &source,
                        &conversation_id,
                        &text,
                    )
                    .map_err(anyhow::Error::msg)?;
                    let message_id = self
                        .send_draft(
                            conversation_id,
                            ComposerDraft {
                                target: InputTarget::BotMain { bot_id },
                                intent: InputIntent::Continue,
                                text: message,
                                attachments: vec![],
                                expected_revision: None,
                                quotes: None,
                            },
                            None,
                            None,
                            None,
                        )
                        .await?;
                    self.pending_special_inputs.insert(
                        message_id.clone(),
                        PendingSpecialInput::Feedback {
                            message_id: message_id.clone(),
                        },
                    );
                    let _ = self
                        .emit(Event::FeedbackReceipt {
                            operation_id: message_id.clone(),
                            message_id: message_id.clone(),
                            state: vibeface_client::OperationState::Prepared,
                        })
                        .await;
                    Ok(message_id)
                }
                .await;
                match result {
                    Ok(_) => {}
                    Err(error) => {
                        let _ = self
                            .emit(Event::FeedbackFailed(format!(
                                "反馈保存或确认未完成，草稿已保留：{error}"
                            )))
                            .await;
                    }
                }
                Ok(())
            }),
            Command::BotRequest {
                conversation_id,
                draft,
            } => Box::pin(async move {
                let result: Result<String> = async {
                    draft.validate().map_err(anyhow::Error::msg)?;
                    let operation_id = self
                        .send_draft(conversation_id, draft, None, None, None)
                        .await?;
                    self.pending_special_inputs.insert(
                        operation_id.clone(),
                        PendingSpecialInput::BotRequest {
                            message_id: operation_id.clone(),
                        },
                    );
                    let _ = self
                        .emit(Event::BotRequestReceipt {
                            operation_id: operation_id.clone(),
                            message_id: operation_id.clone(),
                            state: vibeface_client::OperationState::Prepared,
                        })
                        .await;
                    Ok(operation_id)
                }
                .await;
                match result {
                    Ok(_) => Ok(()),
                    Err(error) => {
                        let _ = self
                            .emit(Event::BotRequestFailed(format!(
                                "修改请求保存或确认未完成，草稿已保留：{error}"
                            )))
                            .await;
                        Ok(())
                    }
                }
            }),
            Command::RetryReply {
                conversation_id,
                message_id,
            } => Box::pin(async move {
                {
                    ensure!(
                        self.conversation.as_ref() == Some(&conversation_id),
                        "请先打开原对话再重试"
                    );
                    let Some(shown) = self
                        .retry_reply_proof(&conversation_id, &message_id)
                        .await?
                    else {
                        return Ok(());
                    };
                    let asked = shown
                        .messages
                        .iter()
                        .find(|message| message.message_id == message_id && message.role == "user")
                        .context("原输入尚未读取")?
                        .clone();
                    let newest = shown.messages.last().context("对话没有消息")?;
                    ensure!(
                        newest.message_id == message_id
                            || newest.in_reply_to.as_ref() == Some(&message_id),
                        "原输入已有新进展，没有重发"
                    );
                    let job = shown
                        .scheduler
                        .retry_job_for_message(&message_id)
                        .context("拥有者不可达或尚未读取原回复的当前执行状态，不能安全重试")?;
                    ensure!(
                        job.can_retry(),
                        "原回复尚未证明可安全重试，请先核对执行记录"
                    );
                    let bot_id = self
                        .state
                        .bots
                        .iter()
                        .find(|bot| bot.conversation_id == conversation_id)
                        .context("原Bot尚未读取")?
                        .bot_id
                        .clone();
                    let client = self.client()?.clone();
                    let mut attachments = vec![];
                    for file in &asked.attachments {
                        let bytes = fetch_attachment(&client, &conversation_id, file).await?;
                        attachments.push(client.store_attachment(file.name.clone(), bytes).await?);
                    }
                    let text = format!(
                        "上次没回完，可能已经做了一部分。先看看做过什么，做过的不要重做，再接着完成：\n{}",
                        asked.text
                    );
                    self.send_draft(
                        conversation_id,
                        ComposerDraft {
                            target: InputTarget::BotMain { bot_id },
                            intent: InputIntent::Continue,
                            text,
                            attachments,
                            expected_revision: None,
                            quotes: None,
                        },
                        None,
                        None,
                        None,
                    )
                    .await?;
                };
                Ok(())
            }),
            Command::ResumeDraft(fingerprint) => Box::pin(async move {
                {
                    let path = self.draft_dir()?.join(format!("{fingerprint}.json"));
                    let saved = read_draft(path).await?;
                    self.send_draft(
                        saved.conversation_id.clone(),
                        ComposerDraft {
                            target: saved.input.route.target.clone(),
                            intent: saved.input.route.intent,
                            text: saved.input.text.clone(),
                            attachments: saved.input.attachments.clone(),
                            expected_revision: saved.input.route.expected_revision,
                            quotes: None,
                        },
                        Some(saved),
                        None,
                        None,
                    )
                    .await?;
                };
                Ok(())
            }),
            Command::Workspace(command) => Box::pin(async move {
                self.submit(Action::Workspace { command }).await?;
                Ok(())
            }),
            Command::StopWork {
                conversation_id,
                work_id,
            } => Box::pin(async move {
                self.submit(Action::StopWork {
                    conversation_id,
                    work_id,
                })
                .await?;
                Ok(())
            }),
            Command::StopReply(conversation_id) => Box::pin(async move {
                {
                    ensure!(
                        self.conversation.as_deref() == Some(&conversation_id),
                        "请先打开原对话再停止回复"
                    );
                    let triggers = self
                        .state
                        .conversation
                        .scheduler
                        .effective_jobs()
                        .into_iter()
                        .filter(|job| job.is_active())
                        .map(|j| j.trigger.clone())
                        .collect::<Vec<_>>();
                    ensure!(!triggers.is_empty(), "没有已确认的活动回复可停止");
                    for trigger in triggers {
                        self.submit(Action::StopReply {
                            conversation_id: conversation_id.clone(),
                            trigger,
                        })
                        .await?;
                    }
                };
                Ok(())
            }),
            Command::Answer {
                conversation_id,
                question_id,
                text,
                ..
            } => Box::pin(async move {
                self.submit(Action::Answer {
                    conversation_id,
                    question_id,
                    text,
                })
                .await?;
                Ok(())
            }),
            Command::IgnoreQuestions(questions) => Box::pin(async move {
                let mut ignored = 0;
                let mut closed = 0;
                let mut failed = 0;
                for (conversation_id, question_id) in questions {
                    match self
                        .client()?
                        .submit(Action::Answer {
                            conversation_id,
                            question_id,
                            text: "忽略".into(),
                        })
                        .await
                    {
                        Ok(receipt)
                            if receipt.state == vibeface_client::OperationState::ClosedByUser =>
                        {
                            closed += 1
                        }
                        Ok(_) => ignored += 1,
                        Err(_) => failed += 1,
                    }
                }
                let _ = self
                    .emit(Event::Notice(crate::views::questions::bulk_ignore_summary(
                        ignored, closed, failed,
                    )))
                    .await;
                Ok(())
            }),
            Command::DismissQuestions(questions) => {
                Box::pin(async move {
                    let mut removed = 0;
                    let mut failed = 0;
                    for (conversation_id, question_id) in questions {
                        match self
                            .submit(Action::DismissQuestion {
                                conversation_id,
                                question_id,
                            })
                            .await
                        {
                            Ok(_) => removed += 1,
                            Err(_) => failed += 1,
                        }
                    }
                    let _ = self.emit(Event::Notice(if failed == 0 {
                    format!("已从待处理中移除 {removed} 个问题。")
                } else {
                    format!("已从待处理中移除 {removed} 个问题，{failed} 个没成功，可以再试一次。")
                })).await;
                    Ok(())
                })
            }
            Command::AckNotifications(notifications) => Box::pin(async move {
                for (conversation_id, notification_id) in notifications {
                    self.submit(Action::AckNotification {
                        conversation_id,
                        notification_id,
                    })
                    .await?;
                }
                let _ = self.emit(Event::Notice("提醒已标记为已读。".into())).await;
                Ok(())
            }),
            Command::Reconcile(id) => Box::pin(async move {
                {
                    let operation = self
                        .client()?
                        .pending()
                        .await?
                        .into_iter()
                        .find(|operation| operation.id == id)
                        .context("原操作已经结算或不属于当前档案")?;
                    ensure!(
                        operation.state == vibeface_client::OperationState::Unknown,
                        "此处只查询未知结果；尚未发送的操作须明确选择发送"
                    );
                    let result = self.client()?.reconcile(&id).await?;
                    if let Some((conversation_id, memory_id)) =
                        self.memory_operations.get(&id).cloned()
                    {
                        let _ = self
                            .emit(Event::MemoryReceipt {
                                conversation_id,
                                memory_id,
                                operation_id: id.clone(),
                                state: result.state,
                                result: result.result.clone(),
                            })
                            .await;
                        if matches!(
                            result.state,
                            vibeface_client::OperationState::Accepted
                                | vibeface_client::OperationState::Rejected
                        ) {
                            self.memory_operations.remove(&id);
                        }
                    }
                    if result.state != vibeface_client::OperationState::Unknown
                        && self
                            .state
                            .settings_review
                            .as_ref()
                            .is_some_and(|view| view.review.operation_id == id)
                    {
                        self.state.settings_review = None;
                    }
                    let _ = self
                        .emit(Event::Notice(format!(
                            "操作回执：{}",
                            operation_label(result.state)
                        )))
                        .await;
                    if result.state == vibeface_client::OperationState::Accepted {
                        self.finish_accepted_draft(&result.id).await?;
                    }
                    self.refresh().await?;
                    self.flush_prepared().await?;
                };
                Ok(())
            }),
            Command::QueryInput(id) => Box::pin(async move {
                let queried = self.client()?.query_input(&id).await;
                if let Some(special) = self.pending_special_inputs.get(&id).cloned() {
                    let state = match queried.as_ref() {
                        Ok(value) if value["code"] == "input_not_saved" => {
                            vibeface_client::OperationState::Rejected
                        }
                        Ok(value) if value["stage"] == "unknown" => {
                            vibeface_client::OperationState::Unknown
                        }
                        Ok(_) => vibeface_client::OperationState::Accepted,
                        Err(_) => vibeface_client::OperationState::Unknown,
                    };
                    let event = match special {
                        PendingSpecialInput::Feedback { message_id } => Event::FeedbackReceipt {
                            operation_id: id.clone(),
                            message_id,
                            state,
                        },
                        PendingSpecialInput::BotRequest { message_id } => {
                            Event::BotRequestReceipt {
                                operation_id: id.clone(),
                                message_id,
                                state,
                            }
                        }
                    };
                    self.emit(event).await?;
                    if state == vibeface_client::OperationState::Accepted {
                        self.pending_special_inputs.remove(&id);
                    }
                }
                queried?;
                self.refresh().await?;
                self.emit(Event::Notice("输入回执已更新。".into())).await?;
                Ok(())
            }),
            Command::RetryInput(id) => Box::pin(async move {
                self.client()?.retry_input(&id).await?;
                self.refresh().await?;
                self.emit(Event::Notice("原输入重试操作已提交，结果正在核对。".into()))
                    .await?;
                Ok(())
            }),
            Command::ReleaseInput(id) => Box::pin(async move {
                self.client()?.release_input(&id).await?;
                self.refresh().await?;
                self.emit(Event::Notice("输入提醒已处理。".into())).await?;
                Ok(())
            }),
            Command::DeleteBot(conversation_id) => Box::pin(async move {
                self.submit(Action::DeleteBot { conversation_id }).await?;
                Ok(())
            }),
            Command::PrimaryBot(conversation_id) => Box::pin(async move {
                self.submit(Action::SetPrimaryBot { conversation_id })
                    .await?;
                Ok(())
            }),
            Command::DeleteMemory {
                conversation_id,
                memory,
            } => Box::pin(async move {
                self.submit(Action::Memory {
                    conversation_id,
                    memory_id: memory.memory_id,
                    base: memory_base(&memory.metadata)?,
                    after: None,
                })
                .await?;
                Ok(())
            }),
            Command::MemoryControl {
                conversation_id,
                memory_id,
                base,
                after,
            } => Box::pin(async move {
                let pending = self
                    .client()?
                    .pending_memory_operations(&conversation_id)
                    .await?;
                if let Some(operation) = pending.into_iter().next() {
                    self.emit(Event::MemoryPending {
                        conversation_id,
                        operation_id: operation.id,
                    })
                    .await?;
                    return Ok(());
                }
                let action = Action::Memory {
                    conversation_id: conversation_id.clone(),
                    memory_id: memory_id.clone(),
                    base,
                    after: Some(after),
                };
                let staged = self.client()?.stage(action.clone()).await?;
                self.memory_operations
                    .insert(staged.id.clone(), (conversation_id, memory_id));
                self.submit(action).await?;
                Ok(())
            }),
            Command::Schedule {
                conversation_id,
                schedule_id,
                action,
            } => Box::pin(async move {
                {
                    let action = match action.as_str() {
                        "pause" => ScheduleAction::Pause,
                        "resume" => ScheduleAction::Resume,
                        "delete" => ScheduleAction::Delete,
                        _ => anyhow::bail!("未知计划动作"),
                    };
                    self.submit(Action::Schedule {
                        conversation_id,
                        schedule_id,
                        action,
                    })
                    .await?;
                };
                Ok(())
            }),
            Command::Identity(action) => Box::pin(async move {
                {
                    let refresh = !matches!(
                        &action,
                        IdentityAction::Directory | IdentityAction::Requests
                    );
                    self.identity(action).await?;
                    if refresh {
                        self.identity(IdentityAction::Directory).await?;
                        self.identity(IdentityAction::Requests).await?;
                    }
                };
                Ok(())
            }),
            Command::ConnectRememberedLocal {
                profile_id,
                generation,
                identity,
                passphrase,
            } => Box::pin(async move {
                if self.state.generation == generation
                    && self.current_profile_id().ok().as_deref() == Some(profile_id.as_str())
                    && self.client.is_none()
                    && self.host.snapshot().selected.as_ref() == Some(&identity)
                {
                    match self
                        .reconnect_remembered_local(&identity, &passphrase)
                        .await
                    {
                        Ok(true) => {
                            let _ = self.emit(Event::LocalAutoConnected).await;
                        }
                        Ok(false) => {}
                        Err(_) => {
                            let _ = self
                                .emit(Event::Notice(
                                    "未能自动连接本机 Node，请解锁档案后重试。".into(),
                                ))
                                .await;
                        }
                    }
                }
                Ok(())
            }),
            Command::Host(action) => Box::pin(async move {
                let result: Result<()> = async {
                    match action {
                        HostAction::Refresh => {
                            self.host.discover().await?;
                        }
                        HostAction::Controller => self.host.choose_mode(NodeMode::Controller)?,
                        HostAction::Connect(identity) => {
                            self.host.select_node(&identity).await?;
                            let _ = self
                                .emit(Event::EditForm {
                                    editor: Editor::ConnectLocal,
                                    values: BTreeMap::from([
                                        ("_local_node_id", identity.device_id),
                                        (
                                            "_local_data_dir",
                                            identity.data_dir.to_string_lossy().into_owned(),
                                        ),
                                    ]),
                                })
                                .await;
                        }
                        HostAction::Start => {
                            self.host.start_owned().await?;
                            let _ = self.host.discover().await;
                        }
                        HostAction::Stop => {
                            self.host.stop_owned().await?;
                            let _ = self.host.discover().await;
                        }
                        HostAction::Background(action) => {
                            self.host.background(action).await?;
                            if action != BackgroundAction::Status {
                                let _ = self.host.discover().await;
                            }
                        }
                        HostAction::Remember(path) => {
                            self.host.remember_directory(path).await?;
                            self.host.discover().await?;
                        }
                        HostAction::StartCandidate(node) => {
                            self.host.start_candidate(&node).await?;
                        }
                        HostAction::ClearSelection => self.host.clear_selection()?,
                        HostAction::Preferences(preferences) => {
                            self.host.save_preferences(preferences)?
                        }
                    }
                    Ok(())
                }
                .await;
                self.publish_host().await;
                result
            }),
            Command::WorkDetail {
                conversation_id,
                work_id,
            } => Box::pin(async move {
                self.read_work_detail(conversation_id, work_id).await?;
                Ok(())
            }),
            Command::ResolveWork {
                conversation_id,
                work_id,
                outcome,
            } => Box::pin(async move {
                self.submit(Action::ResolveCheck {
                    conversation_id,
                    check_id: format!("work:{work_id}"),
                    work_id: Some(work_id),
                    outcome: Some(outcome),
                    note: String::new(),
                })
                .await?;
                Ok(())
            }),
            Command::Ack(note) => Box::pin(async move {
                let question_notices = self
                    .state
                    .notifications
                    .iter()
                    .filter(|notification| {
                        crate::views::questions::question_notice_ids(
                            std::slice::from_ref(notification),
                            &self.state.questions,
                        )
                        .contains(&notification.notification_id)
                    })
                    .filter(|notification| notification.notification_id != note.notification_id)
                    .map(|notification| {
                        (
                            notification.conversation_id.clone(),
                            notification.notification_id.clone(),
                        )
                    })
                    .collect::<Vec<_>>();
                self.submit(Action::AckNotification {
                    conversation_id: note.conversation_id.clone(),
                    notification_id: note.notification_id,
                })
                .await?;
                for (conversation_id, notification_id) in question_notices {
                    self.submit(Action::AckNotification {
                        conversation_id,
                        notification_id,
                    })
                    .await?;
                }
                Ok(())
            }),
            Command::ResolveCheck(check) => Box::pin(async move {
                self.submit(Action::ResolveCheck {
                    conversation_id: check.conversation_id,
                    check_id: check.check_id,
                    work_id: None,
                    outcome: None,
                    note: String::new(),
                })
                .await?;
                Ok(())
            }),
            Command::SetOwner { conversation_id } => Box::pin(async move {
                let scheduler_node = self
                    .state
                    .nodes
                    .iter()
                    .find(|node| node.local)
                    .map(|node| node.device_id.clone())
                    .context("本机设备尚未读取")?;
                let epoch = self
                    .state
                    .conversation
                    .conversation
                    .as_ref()
                    .map(|conversation| conversation.owner_epoch + 1)
                    .unwrap_or(1);
                self.submit(vibeface_client::Action::SetOwner {
                    conversation_id,
                    scheduler_node,
                    epoch,
                })
                .await?;
                Ok(())
            }),
            Command::Unanswered {
                conversation_id,
                message_ids,
                action,
            } => Box::pin(async move {
                self.submit(vibeface_client::Action::Unanswered {
                    conversation_id,
                    message_ids,
                    action,
                })
                .await?;
                Ok(())
            }),
            Command::ConfirmWritable => Box::pin(async move {
                self.submit(Action::ConfirmWritable).await?;
                Ok(())
            }),
            Command::History {
                channel_id,
                task_id,
            } => Box::pin(async move {
                self.read_history(channel_id, task_id).await?;
                Ok(())
            }),
            Command::EditSettings(kind) => Box::pin(async move {
                self.edit_settings(kind, false).await?;
                Ok(())
            }),
            Command::EditOwnerSettings(kind) => Box::pin(async move {
                self.edit_settings(kind, true).await?;
                Ok(())
            }),
            Command::ProviderRead { provider, probe } => Box::pin(async move {
                {
                    let provider_for_event = provider.clone();
                    let value = self
                        .read_node(if probe {
                            ReadRequest::ProviderProbe { provider }
                        } else {
                            ReadRequest::ProviderModels { provider }
                        })
                        .await?;
                    let mut rows = vec![];
                    if let Some(models) = value["models"].as_array() {
                        for model in models {
                            rows.push((
                                model["name"]
                                    .as_str()
                                    .or_else(|| model["id"].as_str())
                                    .unwrap_or("模型")
                                    .into(),
                                model["id"].as_str().unwrap_or("未提供模型 ID").into(),
                            ));
                        }
                    }
                    rows.push((
                        "可用性".into(),
                        value["state"]
                            .as_str()
                            .or_else(|| value["readiness"]["state"].as_str())
                            .unwrap_or("未确认")
                            .into(),
                    ));
                    let _ = self.emit(Event::Detail(rows)).await;
                    let _ = self
                        .emit(Event::AiProviderRead {
                            provider: provider_for_event,
                            probe,
                            value,
                        })
                        .await;
                };
                Ok(())
            }),
            Command::ReadTriage => Box::pin(async move {
                {
                    let value = self.read_node(ReadRequest::TriageSettings).await?;
                    self.state.decision_tokens = decode_list(&value, "decision_tokens")?;
                    self.publish();
                };
                Ok(())
            }),
            Command::TestWebhook => Box::pin(async move {
                self.submit(Action::TestWebhook).await?;
                Ok(())
            }),
            Command::DecisionTokenRevoke(token_id) => Box::pin(async move {
                self.submit(Action::RevokeDecisionToken { token_id })
                    .await?;
                Ok(())
            }),
            Command::ArtifactPreview {
                conversation_id,
                file,
                offset,
            } => Box::pin(async move {
                {
                    let page = self
                        .client()?
                        .read(ReadRequest::Artifact {
                            conversation_id: conversation_id.clone(),
                            blob_hash: file.hash.clone(),
                            offset,
                            limit: 65536,
                        })
                        .await?;
                    let network = self.client()?.network_id().to_owned();
                    let page = crate::views::records::parse_artifact_page(
                        page,
                        &network,
                        &conversation_id,
                        &file,
                        offset,
                    )?;
                    self.state.artifact_preview = Some(Arc::new(page));
                    self.publish();
                };
                Ok(())
            }),
            Command::ArtifactSave {
                conversation_id,
                file,
                path,
            } => Box::pin(async move {
                {
                    ensure!(file.size <= 64 * 1024 * 1024, "附件超过64MiB");
                    let client = self.client()?.clone();
                    let mut bytes = Vec::with_capacity(file.size as usize);
                    let mut offset = 0;
                    loop {
                        let page = client
                            .read(ReadRequest::ArtifactBytes {
                                conversation_id: conversation_id.clone(),
                                blob_hash: file.hash.clone(),
                                offset,
                            })
                            .await?;
                        ensure!(
                            page["blob_hash"] == file.hash
                                && page["size"].as_u64() == Some(file.size)
                                && page["offset"].as_u64() == Some(offset),
                            "附件分块响应与原引用不一致"
                        );
                        let part = base64::engine::general_purpose::STANDARD
                            .decode(page["data"].as_str().context("附件分块缺少内容")?)?;
                        ensure!(
                            !part.is_empty() && offset + part.len() as u64 <= file.size,
                            "附件分块大小无效"
                        );
                        offset += part.len() as u64;
                        bytes.extend_from_slice(&part);
                        if page["next_offset"].is_null() {
                            break;
                        }
                        ensure!(
                            page["next_offset"].as_u64() == Some(offset),
                            "附件游标未按实际字节推进"
                        );
                    }
                    ensure!(
                        bytes.len() as u64 == file.size
                            && format!("{:x}", Sha256::digest(&bytes)) == file.hash,
                        "附件SHA-256不一致，未保存"
                    );
                    crate::host::platform::save_selected(Some(path), &bytes)?;
                    let _ = self.emit(Event::Notice("附件已保存。".into())).await;
                };
                Ok(())
            }),
            Command::DiagnosticsSave(path) => Box::pin(async move {
                {
                    let value = self.read_node(ReadRequest::Diagnostics).await?;
                    let bytes = serde_json::to_vec_pretty(&value)?;
                    crate::host::platform::save_selected(Some(path), &bytes)?;
                    let _ = self.emit(Event::Notice("脱敏诊断包已保存。".into())).await;
                };
                Ok(())
            }),
            Command::ReadMemory {
                conversation_id,
                memory_id,
            } => Box::pin(async move {
                if let Some(operation) = self
                    .client()?
                    .pending_memory_operations(&conversation_id)
                    .await?
                    .into_iter()
                    .next()
                {
                    self.emit(Event::MemoryPending {
                        conversation_id,
                        operation_id: operation.id,
                    })
                    .await?;
                    return Ok(());
                }
                {
                    let value = self
                        .client()?
                        .read(ReadRequest::Memory {
                            conversation_id: conversation_id.clone(),
                            memory_id: memory_id.clone(),
                        })
                        .await?;
                    ensure!(
                        value["current"].is_null() || value["current"]["memory_id"] == memory_id,
                        "记忆响应属于其他条目"
                    );
                    let current = &value["current"];
                    let current_state =
                        if current.is_null() {
                            None
                        } else {
                            ensure!(current["memory_id"] == memory_id, "记忆响应属于其他条目");
                            let metadata = &current["metadata"];
                            let epoch = metadata["epoch"].as_u64().context("记忆版本缺少 epoch")?;
                            ensure!(epoch == 1, "记忆数据版本不一致，请更新设备后再试");
                            let revision = metadata["revision"]
                                .as_str()
                                .context("记忆版本缺少 revision")?;
                            ensure!(
                                revision.len() == 64
                                    && revision.bytes().all(|byte| byte.is_ascii_hexdigit()
                                        && !byte.is_ascii_uppercase()),
                                "记忆版本格式无效"
                            );
                            let source_event_hash = metadata["source_event_hash"]
                                .as_str()
                                .context("记忆版本缺少 source_event_hash")?;
                            ensure!(
                                source_event_hash.len() == 64
                                    && source_event_hash
                                        .bytes()
                                        .all(|byte| byte.is_ascii_hexdigit()
                                            && !byte.is_ascii_uppercase()),
                                "记忆来源事件格式无效"
                            );
                            let control_revision = metadata["control_revision"]
                                .as_u64()
                                .context("记忆版本缺少 control_revision")?;
                            ensure!(control_revision <= u32::MAX as u64, "记忆版本编号无效");
                            ensure!(
                                current["text"].is_null() || current["text"].is_string(),
                                "记忆内容格式无效"
                            );
                            Some(crate::ui::MemoryReadState {
                                memory_id: memory_id.clone(),
                                text: current["text"].as_str().map(ToOwned::to_owned),
                                metadata: crate::ui::MemoryMetadata {
                                    epoch,
                                    revision: revision.to_owned(),
                                    control_revision,
                                    source_event_hash: source_event_hash.to_owned(),
                                    user_controlled: metadata["user_controlled"]
                                        .as_bool()
                                        .unwrap_or(false),
                                },
                            })
                        };
                    let rows = vec![
                        (
                            "当前记忆".into(),
                            current["text"]
                                .as_str()
                                .unwrap_or("已删除或此处未同步")
                                .into(),
                        ),
                        (
                            "当前版本".into(),
                            current["metadata"]["revision"]
                                .as_str()
                                .unwrap_or("未知")
                                .into(),
                        ),
                        (
                            "回执".into(),
                            value["receipt"].as_str().unwrap_or("未查询操作").into(),
                        ),
                    ];
                    let _ = self
                        .emit(Event::MemoryRead {
                            conversation_id,
                            memory_id,
                            current: current_state,
                            receipt: value["receipt"].as_str().map(ToOwned::to_owned),
                        })
                        .await;
                    let _ = self.emit(Event::Detail(rows)).await;
                };
                Ok(())
            }),
            Command::ScopeContext {
                conversation_id,
                target,
            } => Box::pin(async move {
                {
                    let value = self
                        .client()?
                        .read(ReadRequest::Context {
                            conversation_id: conversation_id.clone(),
                            target: target.clone(),
                        })
                        .await?;
                    ensure!(
                        value["conversation_id"] == conversation_id
                            && value["target"] == serde_json::to_value(&target)?,
                        "上下文属于其他对话或输入目标"
                    );
                    let context = &value["context"];
                    if value["available"] == false {
                        let _ = self
                            .emit(Event::Detail(vec![(
                                "上下文暂不可读".into(),
                                value["reason"].as_str().unwrap_or("设备未提供原因").into(),
                            )]))
                            .await;
                    } else {
                        let scope = &context["scope"];
                        let matches = match &target {
                            InputTarget::BotMain { .. } => scope["kind"] == "main",
                            InputTarget::Task { task_id }
                            | InputTarget::ChannelTask { task_id, .. } => {
                                scope["kind"] == "workspace_task" && scope["task_id"] == *task_id
                            }
                            InputTarget::Work { work_id } => {
                                scope["kind"] == "task" && scope["work_id"] == *work_id
                            }
                            InputTarget::Routine { trigger, .. } => {
                                scope["kind"] == "routine" && scope["trigger"] == *trigger
                            }
                            InputTarget::ChannelMember { .. } => false,
                        };
                        ensure!(matches, "上下文范围与输入目标不一致");
                        let mut rows = vec![
                            (
                                "Provider".into(),
                                context["provider"].as_str().unwrap_or("未知").into(),
                            ),
                            (
                                "上下文阶段".into(),
                                context["stage"].as_str().unwrap_or("未知").into(),
                            ),
                            (
                                "历史检索范围".into(),
                                context["coverage"]["history_retrieval"]
                                    .as_str()
                                    .unwrap_or("未提供")
                                    .into(),
                            ),
                        ];
                        if let Some(sources) = context["sources"].as_array() {
                            for source in sources {
                                rows.push((
                                    source["kind"].as_str().unwrap_or("来源").into(),
                                    source["reference"]
                                        .as_str()
                                        .or_else(|| source["event_id"].as_str())
                                        .unwrap_or("引用未提供")
                                        .into(),
                                ));
                            }
                        }
                        rows.push((
                            "省略来源".into(),
                            context["sources_omitted"].as_u64().unwrap_or(0).to_string(),
                        ));
                        let _ = self.emit(Event::Detail(rows)).await;
                    }
                };
                Ok(())
            }),
            Command::NodeSettings(target) => Box::pin(async move {
                {
                    ensure!(
                        self.active_entry
                            .as_ref()
                            .is_some_and(|entry| entry.node_id == target)
                            || self.client.is_none()
                                && self
                                    .host
                                    .snapshot()
                                    .selected
                                    .as_ref()
                                    .is_some_and(|node| node.device_id == target),
                        "请先连接所选设备，再读取或修改其配置"
                    );
                    let value = self.read_node(ReadRequest::NodeSettings).await?;
                    let _ = self.emit(Event::Detail(settings_rows(&value))).await;
                };
                Ok(())
            }),
            Command::AiReadSettings => Box::pin(async move {
                self.ai_settings_open = true;
                let value = self.read_node(ReadRequest::NodeSettings).await?;
                if let Some(settings) = value.get("settings") {
                    let parsed: vibeface_client::NodeSettings =
                        serde_json::from_value(settings.clone()).context("设备响应格式无效")?;
                    let _ = self
                        .emit(Event::AiRolesRead(ai_roles_from_response(&value)))
                        .await;
                    let _ = self.emit(Event::AiSettingsRead(parsed)).await;
                }
                for provider in [
                    Provider::Codex,
                    Provider::Cursor,
                    Provider::Claude,
                    Provider::Pi,
                    Provider::Opencode,
                    Provider::Antigravity,
                ] {
                    if let Ok(value) = self
                        .read_node(ReadRequest::ProviderProbe {
                            provider: provider.clone(),
                        })
                        .await
                    {
                        let _ = self
                            .emit(Event::AiProviderRead {
                                provider: provider.clone(),
                                probe: true,
                                value,
                            })
                            .await;
                    }
                    if let Ok(value) = self
                        .read_node(ReadRequest::ProviderModels {
                            provider: provider.clone(),
                        })
                        .await
                    {
                        let _ = self
                            .emit(Event::AiProviderRead {
                                provider,
                                probe: false,
                                value,
                            })
                            .await;
                    }
                }
                Ok(())
            }),
            Command::AiNodeSettings(settings) => Box::pin(async move {
                let settings = settings;
                if let Some(manager) = settings.manager.as_ref() {
                    ensure!(
                        manager.workspace.as_os_str() != ".",
                        "上次修改结果未确认，重新读取后再试。"
                    );
                }
                self.submit(Action::NodeSettings(settings)).await?;
                Ok(())
            }),
            Command::AiProviderSettings(settings) => Box::pin(async move {
                // Match Web's dirty checks at the backend boundary as well.  A stale
                // desktop may still submit a value after another view already applied it;
                // do not turn that into a second provider write.
                let current = self.read_node(ReadRequest::NodeSettings).await?;
                let provider_name = serde_json::to_value(&settings.provider)?;
                let current_provider = current
                    .get("providers")
                    .and_then(serde_json::Value::as_array)
                    .and_then(|providers| {
                        providers
                            .iter()
                            .find(|item| item.get("provider") == Some(&provider_name))
                    });
                let unchanged = current_provider.is_some_and(|row| {
                    let path_matches = settings.bin.as_ref().is_none_or(|path| {
                        row.get("bin")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|current| current == path.to_string_lossy())
                    });
                    let server_matches = settings.app_server.as_ref().is_none_or(|server| {
                        let current = row.get("app_server");
                        current.is_some_and(|value| {
                            value.get("mode") == serde_json::to_value(&server.mode).ok().as_ref()
                                && value.get("socket")
                                    == serde_json::to_value(&server.socket).ok().as_ref()
                        })
                    });
                    let endpoint_matches = match &settings.opencode_endpoint {
                        vibeface_client::OpencodeEndpointChange::Keep => true,
                        vibeface_client::OpencodeEndpointChange::Clear => {
                            row.get("endpoint").is_none_or(serde_json::Value::is_null)
                        }
                        vibeface_client::OpencodeEndpointChange::Set(endpoint) => {
                            let value = row.get("endpoint");
                            let protocol = serde_json::to_value(&endpoint.protocol).ok();
                            let models = serde_json::to_value(&endpoint.models).ok();
                            value.and_then(|value| value.get("protocol")) == protocol.as_ref()
                                && value.and_then(|value| value.get("base_url"))
                                    == Some(&serde_json::Value::String(endpoint.base_url.clone()))
                                && value.and_then(|value| value.get("models")) == models.as_ref()
                                && !matches!(
                                    &endpoint.api_key,
                                    vibeface_client::SecretChange::Set(_)
                                )
                        }
                    };
                    path_matches
                        && server_matches
                        && endpoint_matches
                        && settings.bot.is_none()
                        && settings.execution.is_none()
                        && settings.execution_model.as_ref().is_none_or(|model| {
                            current_provider
                                .and_then(|row| row.get("execution_model"))
                                .and_then(serde_json::Value::as_str)
                                .is_some_and(|current| current == model)
                        })
                        && settings.env.is_empty()
                });
                if unchanged {
                    return Ok(());
                }
                self.submit(Action::ProviderSettings(settings)).await?;
                Ok(())
            }),
            Command::AiSetPrimary(target, multi_tool) => Box::pin(async move {
                let current = self.read_node(ReadRequest::NodeSettings).await?;
                let plan = ai_primary_plan(&current, &target, multi_tool)?;
                // Providers whose execution the plan turns off (the previous primary).
                let previous_execution: Vec<Provider> = plan
                    .iter()
                    .filter(|change| change.execution == Some(false))
                    .map(|change| change.provider.clone())
                    .collect();
                for settings in plan {
                    if let Err(error) = self.submit(Action::ProviderSettings(settings)).await {
                        if let Ok(value) = self.read_node(ReadRequest::NodeSettings).await
                            && let Ok(settings) = ai_settings_from_response(&value)
                        {
                            let _ = self
                                .emit(Event::AiRolesRead(ai_roles_from_response(&value)))
                                .await;
                            let _ = self.emit(Event::AiSettingsRead(settings)).await;
                        }
                        return Err(error);
                    }
                }
                // Writes are acknowledged at entry and applied asynchronously, so an immediate
                // read can still show the old primary. Re-read until the node reports the
                // planned state (bounded), then show whatever it reports.
                let mut value = self.read_node(ReadRequest::NodeSettings).await?;
                for _ in 0..30 {
                    if ai_primary_applied(&value, &target, &previous_execution) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    value = self.read_node(ReadRequest::NodeSettings).await?;
                }
                let settings = ai_settings_from_response(&value)?;
                let _ = self
                    .emit(Event::AiRolesRead(ai_roles_from_response(&value)))
                    .await;
                let _ = self.emit(Event::AiSettingsRead(settings)).await;
                Ok(())
            }),
            Command::AiRootAdd(path) => Box::pin(async move {
                let current = self.read_node(ReadRequest::NodeSettings).await?;
                let mut roots: Vec<PathBuf> = serde_json::from_value(
                    current
                        .get("settings")
                        .and_then(|value| value.get("roots"))
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([])),
                )?;
                if !roots.contains(&path) {
                    roots.push(path);
                    let manager = current
                        .get("settings")
                        .and_then(|value| value.get("manager"))
                        .filter(|value| !value.is_null())
                        .cloned()
                        .map(serde_json::from_value)
                        .transpose()?;
                    self.submit(Action::NodeSettings(vibeface_client::NodeSettings {
                        roots,
                        manager,
                    }))
                    .await?;
                }
                Ok(())
            }),
            Command::AiRootsRemove(index) => Box::pin(async move {
                let current = self.read_node(ReadRequest::NodeSettings).await?;
                let Some(settings) = ai_roots_remove_plan(&current, index)? else {
                    if let Ok(settings) = ai_settings_from_response(&current) {
                        let _ = self
                            .emit(Event::AiRolesRead(ai_roles_from_response(&current)))
                            .await;
                        let _ = self.emit(Event::AiSettingsRead(settings)).await;
                    }
                    return Ok(());
                };
                self.submit(Action::NodeSettings(settings)).await?;
                Ok(())
            }),
            Command::AiBackupSave(candidate) => Box::pin(async move {
                let current = self.read_node(ReadRequest::NodeSettings).await?;
                let roots: Vec<PathBuf> = serde_json::from_value(
                    current
                        .get("settings")
                        .and_then(|v| v.get("roots"))
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([])),
                )?;
                let mut manager = current
                    .get("settings")
                    .and_then(|v| v.get("manager"))
                    .filter(|v| !v.is_null())
                    .cloned()
                    .map(serde_json::from_value::<vibeface_client::ManagerSettings>)
                    .transpose()?
                    .context("上次修改结果未确认，重新读取后再试。")?;
                manager.backup.candidates.push(candidate);
                crate::views::ai_settings::validate_backup_policy(&manager.backup)
                    .map_err(anyhow::Error::msg)?;
                self.submit(Action::NodeSettings(vibeface_client::NodeSettings {
                    roots,
                    manager: Some(manager),
                }))
                .await?;
                let value = self.read_node(ReadRequest::NodeSettings).await?;
                if let Some(settings) = value.get("settings") {
                    let parsed: vibeface_client::NodeSettings =
                        serde_json::from_value(settings.clone()).context("设备响应格式无效")?;
                    let _ = self
                        .emit(Event::AiRolesRead(ai_roles_from_response(&value)))
                        .await;
                    let _ = self.emit(Event::AiSettingsRead(parsed)).await;
                }
                Ok(())
            }),
            Command::AiBackupRemove(index) => Box::pin(async move {
                let current = self.read_node(ReadRequest::NodeSettings).await?;
                let Some(settings) = ai_backup_remove_plan(&current, index)? else {
                    if let Ok(settings) = ai_settings_from_response(&current) {
                        let _ = self
                            .emit(Event::AiRolesRead(ai_roles_from_response(&current)))
                            .await;
                        let _ = self.emit(Event::AiSettingsRead(settings)).await;
                    }
                    return Ok(());
                };
                self.submit(Action::NodeSettings(settings)).await?;
                let value = self.read_node(ReadRequest::NodeSettings).await?;
                let settings = ai_settings_from_response(&value)?;
                let _ = self
                    .emit(Event::AiRolesRead(ai_roles_from_response(&value)))
                    .await;
                let _ = self.emit(Event::AiSettingsRead(settings)).await;
                Ok(())
            }),
            Command::AiOpenTool { provider, advanced } => Box::pin(async move {
                let _ = self.emit(Event::AiToolOpened { provider, advanced }).await;
                Ok(())
            }),
            Command::AiCloseTool => Box::pin(async move {
                let _ = self.emit(Event::AiToolClosed).await;
                Ok(())
            }),
            Command::AiSimplify => Box::pin(async move {
                let current = self.read_node(ReadRequest::NodeSettings).await?;
                let manager = current
                    .get("settings")
                    .and_then(|value| value.get("manager"))
                    .filter(|value| !value.is_null())
                    .cloned()
                    .map(serde_json::from_value::<vibeface_client::ManagerSettings>)
                    .transpose()?;
                let providers = current
                    .get("providers")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let keep = manager
                    .as_ref()
                    .map(|m| crate::views::ai_settings::provider_wire_id(&m.provider).to_owned())
                    .or_else(|| {
                        providers
                            .iter()
                            .find(|item| {
                                item["roles"].as_array().is_some_and(|roles| {
                                    roles.iter().any(|role| role == "execution")
                                })
                            })
                            .and_then(|item| item["provider"].as_str())
                            .map(str::to_owned)
                    });
                if let Some(keep) = keep {
                    for item in providers {
                        let Some(name) = item["provider"].as_str() else {
                            continue;
                        };
                        let roles = item["roles"].as_array().cloned().unwrap_or_default();
                        let is_keep = name == keep;
                        let supports_execution = item["supports"]
                            .as_array()
                            .is_some_and(|items| items.iter().any(|role| role == "execution"));
                        if (is_keep
                            && (!roles.iter().any(|role| role == "agent")
                                || supports_execution
                                    && !roles.iter().any(|role| role == "execution")))
                            || (!is_keep && roles.iter().any(|role| role == "execution"))
                        {
                            let provider: Provider =
                                serde_json::from_value(item["provider"].clone())?;
                            self.submit(Action::ProviderSettings(
                                vibeface_client::ProviderSettings {
                                    provider,
                                    bot: is_keep.then_some(true),
                                    execution: if is_keep && supports_execution {
                                        Some(true)
                                    } else if !is_keep {
                                        Some(false)
                                    } else {
                                        None
                                    },
                                    execution_model: None,
                                    bin: None,
                                    app_server: None,
                                    opencode_endpoint:
                                        vibeface_client::OpencodeEndpointChange::Keep,
                                    connect_local: false,
                                    env: BTreeMap::new(),
                                },
                            ))
                            .await?;
                        }
                    }
                }
                if let Some(mut manager) = manager
                    && !manager.backup.candidates.is_empty()
                {
                    manager.backup = Default::default();
                    self.submit(Action::NodeSettings(vibeface_client::NodeSettings {
                        roots: serde_json::from_value(
                            current
                                .get("settings")
                                .and_then(|value| value.get("roots"))
                                .cloned()
                                .unwrap_or_else(|| serde_json::json!([])),
                        )?,
                        manager: Some(manager),
                    }))
                    .await?;
                }
                Ok(())
            }),
            Command::AiDisable => Box::pin(async move {
                let current = self.read_node(ReadRequest::NodeSettings).await?;
                for item in current
                    .get("providers")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                {
                    let roles = item["roles"].as_array().cloned().unwrap_or_default();
                    if !(roles.iter().any(|role| role == "agent")
                        || roles.iter().any(|role| role == "execution"))
                    {
                        continue;
                    }
                    let provider: Provider = serde_json::from_value(item["provider"].clone())?;
                    self.submit(Action::ProviderSettings(
                        vibeface_client::ProviderSettings {
                            provider,
                            bot: roles.iter().any(|role| role == "agent").then_some(false),
                            execution: roles
                                .iter()
                                .any(|role| role == "execution")
                                .then_some(false),
                            execution_model: None,
                            bin: None,
                            app_server: None,
                            opencode_endpoint: vibeface_client::OpencodeEndpointChange::Keep,
                            connect_local: false,
                            env: BTreeMap::new(),
                        },
                    ))
                    .await?;
                }
                Ok(())
            }),
            Command::AiTestCodexAppServer => Box::pin(async move {
                let value = self.read_node(ReadRequest::TestCodexAppServer).await?;
                let _ = self.emit(Event::Notice(format!("{}", value))).await;
                Ok(())
            }),
            Command::ReadLogs { query } => Box::pin(async move {
                {
                    let value = self
                        .read_node(ReadRequest::LogsFiltered(query.to_client_filter()))
                        .await?;
                    let records = crate::views::log_entries::prepare_records(
                        crate::views::log_entries::parse_logs(&value)?,
                        &query,
                    );
                    let _ = self.emit(Event::Logs { records, query }).await;
                };
                Ok(())
            }),
            Command::CopyLogs { query, what } => Box::pin(async move {
                {
                    let value = self
                        .read_node(ReadRequest::LogsFiltered(query.to_client_filter()))
                        .await?;
                    let records = crate::views::log_entries::parse_logs(&value)?;
                    let count = records.len();
                    let text = records
                        .iter()
                        .map(serde_json::to_string)
                        .collect::<std::result::Result<Vec<_>, _>>()?
                        .join("\n");
                    let _ = self
                        .emit(Event::CopyText {
                            text,
                            notice: format!("已复制 {count} 条{what}日志"),
                        })
                        .await;
                };
                Ok(())
            }),
            Command::Transfers => Box::pin(async move {
                self.refresh_delivery().await?;
                Ok(())
            }),
            Command::DeliveryConfigure {
                enabled,
                charity,
                paid,
            } => Box::pin(async move {
                self.submit(Action::Delivery(
                    vibeface_client::DeliveryAction::Configure {
                        enabled,
                        charity_enabled: charity,
                        paid_enabled: paid,
                    },
                ))
                .await?;
                Ok(())
            }),
            Command::DeliveryRestart(order) => Box::pin(async move {
                self.open_delivery_restart(order).await?;
                Ok(())
            }),
            Command::DeliveryConfirm(order) => Box::pin(async move {
                {
                    self.reviewed_delivery_order(&order, false).await?;
                    self.submit(Action::Delivery(vibeface_client::DeliveryAction::Confirm {
                        intent_id: order.intent_id,
                    }))
                    .await?;
                };
                Ok(())
            }),
            Command::DeliveryAccept(order) => Box::pin(async move {
                self.reviewed_delivery_order(&order, true).await?;
                self.submit(Action::Delivery(vibeface_client::DeliveryAction::Accept {
                    order_id: order.order_id,
                }))
                .await?;
                Ok(())
            }),
            Command::DeliveryConfirmBatch(orders) => Box::pin(async move {
                let current = self.reviewed_delivery_pair(&orders, false).await?;
                self.submit(Action::Delivery(
                    vibeface_client::DeliveryAction::ConfirmBatch {
                        intent_ids: [current[0].intent_id.clone(), current[1].intent_id.clone()],
                    },
                ))
                .await?;
                Ok(())
            }),
            Command::DeliveryAcceptBatch(orders) => Box::pin(async move {
                let current = self.reviewed_delivery_pair(&orders, true).await?;
                self.submit(Action::Delivery(
                    vibeface_client::DeliveryAction::AcceptBatch {
                        order_ids: [current[0].order_id.clone(), current[1].order_id.clone()],
                    },
                ))
                .await?;
                Ok(())
            }),
            Command::DeliveryFlushBudget(review) => Box::pin(async move {
                let batch_id = self.reviewed_flush_batch(&review).await?;
                self.submit(Action::Delivery(
                    vibeface_client::DeliveryAction::FlushBudget(
                        vibeface_client::DeliveryFlushIntent {
                            budget_id: review.budget.budget_id,
                            batch_id,
                        },
                    ),
                ))
                .await?;
                Ok(())
            }),
            Command::DeliveryReconcile(order_id) => Box::pin(async move {
                self.submit(Action::Delivery(
                    vibeface_client::DeliveryAction::Reconcile { order_id },
                ))
                .await?;
                Ok(())
            }),
            Command::DeliverySave { order, path } => Box::pin(async move {
                {
                    ensure!(can_read_transfer(&order), "原订单文件尚不可读取");
                    let value = self
                        .client()?
                        .read(ReadRequest::Delivery(DeliveryRead::Read {
                            order_id: order.order_id.clone(),
                        }))
                        .await?;
                    let encoded = value["content_base64"]
                        .as_str()
                        .context("文件响应缺少内容")?;
                    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
                    ensure!(
                        value["name"].as_str() == order.name.as_deref()
                            && value["bytes"].as_u64() == Some(order.bytes)
                            && value["sha256"].as_str() == order.sha256.as_deref(),
                        "文件信息与订单不匹配，未保存"
                    );
                    ensure!(
                        bytes.len() as u64 == order.bytes
                            && format!("{:x}", Sha256::digest(&bytes))
                                == order.sha256.as_deref().unwrap_or(""),
                        "文件大小或 SHA-256 不匹配，未保存"
                    );
                    match crate::host::platform::save_selected(Some(path), &bytes)? {
                        crate::host::platform::SaveResult::Saved(_) => {
                            let _ = self.emit(Event::Notice("文件已保存。".into())).await;
                        }
                        crate::host::platform::SaveResult::Cancelled => {}
                    }
                };
                Ok(())
            }),
            Command::SelectAttachmentScope(conversation_id) => Box::pin(async move {
                {
                    let attachments = self
                        .attachments
                        .get(&conversation_id)
                        .cloned()
                        .unwrap_or_default();
                    let _ = self
                        .emit(Event::Attachments {
                            conversation_id,
                            attachments,
                        })
                        .await;
                };
                Ok(())
            }),
            Command::ReleaseAttachment {
                conversation_id,
                hash,
            } => Box::pin(async move {
                {
                    if let Some(files) = self.attachments.get_mut(&conversation_id) {
                        files.retain(|file| file.hash != hash);
                        if files.is_empty() {
                            self.attachments.remove(&conversation_id);
                        }
                    }
                    let attachments = self
                        .attachments
                        .get(&conversation_id)
                        .cloned()
                        .unwrap_or_default();
                    self.collect_current_attachments().await?;
                    let _ = self
                        .emit(Event::Attachments {
                            conversation_id,
                            attachments,
                        })
                        .await;
                };
                Ok(())
            }),
            Command::Attachments {
                conversation_id,
                paths,
            } => Box::pin(async move {
                {
                    ensure!(
                        self.state.can_stage_input(),
                        "当前档案没有可验证输入目标，未读取附件"
                    );
                    let client = self.client()?.clone();
                    let mut attachments = vec![];
                    for path in paths {
                        let name = path
                            .file_name()
                            .context("附件文件名无效")?
                            .to_string_lossy()
                            .into_owned();
                        let metadata = tokio::fs::metadata(&path).await?;
                        ensure!(metadata.len() <= 64 * 1024 * 1024, "附件超过 64 MiB");
                        let bytes = tokio::fs::read(&path).await?;
                        attachments.push(client.store_attachment(name, bytes).await?);
                    }
                    let files = self.attachments.entry(conversation_id.clone()).or_default();
                    for attachment in attachments {
                        if !files.iter().any(|file| {
                            file.hash == attachment.hash && file.name == attachment.name
                        }) {
                            files.push(attachment);
                        }
                    }
                    let attachments = files.clone();
                    self.collect_current_attachments().await?;
                    let _ = self
                        .emit(Event::Attachments {
                            conversation_id,
                            attachments,
                        })
                        .await;
                };
                Ok(())
            }),
            Command::Scoped { .. } => Box::pin(async move { anyhow::bail!("操作封装无效") }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        serde_json::json!({
            "settings": {"roots": ["/work"], "manager": {
                "provider": "codex", "workspace": "/work", "model": "m",
                "reasoning_effort": null,
                "backup": {"automatic": true, "candidates": [{"provider": "codex", "model": "b", "reasoning_effort": null}]}
            }},
            "providers": [
                {"provider": "codex", "supports": ["execution"], "roles": ["agent", "execution"]},
                {"provider": "claude", "supports": ["execution"], "roles": []}
            ]
        })
    }

    #[test]
    fn primary_plan_follows_the_screen_mode_like_web() {
        // Multi-tool (对话协调): only the bot moves.
        let plan = ai_primary_plan(&sample(), &Provider::Claude, true).unwrap();
        assert_eq!(plan.len(), 1);
        assert!(matches!(plan[0].provider, Provider::Claude));
        assert_eq!(plan[0].bot, Some(true));
        assert_eq!(plan[0].execution, None);
        // Simple (主力 AI): the target runs bot and execution, the previous primary stops executing.
        let plan = ai_primary_plan(&sample(), &Provider::Claude, false).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].bot, Some(true));
        assert_eq!(plan[0].execution, Some(true));
        assert!(matches!(plan[1].provider, Provider::Codex));
        assert_eq!(plan[1].execution, Some(false));
        // Picking the current primary writes nothing in either mode.
        assert!(
            ai_primary_plan(&sample(), &Provider::Codex, true)
                .unwrap()
                .is_empty()
        );
        assert!(
            ai_primary_plan(&sample(), &Provider::Codex, false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn backup_remove_plan_clears_automatic_for_last_candidate() {
        let mut current = sample();
        current["settings"]["manager"]["backup"]["candidates"] = serde_json::json!([
            {"provider": "codex", "model": "b", "reasoning_effort": null}
        ]);
        let next = ai_backup_remove_plan(&current, 0).unwrap().unwrap();
        assert!(!next.manager.unwrap().backup.automatic);
        assert!(ai_backup_remove_plan(&current, 1).unwrap().is_none());
    }

    #[test]
    fn roots_remove_plan_rejects_out_of_range() {
        assert!(ai_roots_remove_plan(&sample(), 1).unwrap().is_none());
    }
}

#[cfg(test)]
mod ai_primary_applied_tests {
    use super::ai_primary_applied;
    use serde_json::json;
    use vibeface_client::Provider;

    #[test]
    fn waits_for_the_new_primary_and_the_cleared_execution_role() {
        let stale = json!({
            "settings": {"roots": [], "manager": {"provider": "codex"}},
            "providers": [{"provider": "codex", "roles": ["agent", "execution"]}]
        });
        assert!(!ai_primary_applied(
            &stale,
            &Provider::Claude,
            &[Provider::Codex]
        ));
        let half = json!({
            "settings": {"roots": [], "manager": {"provider": "claude"}},
            "providers": [{"provider": "codex", "roles": ["execution"]}]
        });
        assert!(!ai_primary_applied(
            &half,
            &Provider::Claude,
            &[Provider::Codex]
        ));
        let done = json!({
            "settings": {"roots": [], "manager": {"provider": "claude"}},
            "providers": [{"provider": "codex", "roles": []}, {"provider": "claude", "roles": ["agent", "execution"]}]
        });
        assert!(ai_primary_applied(
            &done,
            &Provider::Claude,
            &[Provider::Codex]
        ));
    }
}
