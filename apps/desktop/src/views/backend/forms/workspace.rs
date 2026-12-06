use super::*;

impl Backend {
    pub(super) async fn save_workspace(
        &mut self,
        editor: Editor,
        values: BTreeMap<String, String>,
    ) -> Result<()> {
        #[cfg(test)]
        Self::test_phase("save-workspace-enter");
        let get = |key: &str| values.get(key).cloned().unwrap_or_default();
        let new_id = || {
            if get("_submission_id").is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                get("_submission_id")
            }
        };
        let csv = |key: &str| {
            get(key)
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        match editor {
            Editor::CreateTask => {
                self.submit(Action::Workspace {
                    command: WorkspaceCommand::CreateTask {
                        task_id: new_id(),
                        channel_id: None,
                        parent_task_id: None,
                        owner_bot: get("owner_bot"),
                        title: get("title"),
                        request: get("request"),
                        expected_result: get("expected_result"),
                        source_events: vec![],
                        dependencies: csv("dependencies"),
                        reply_only: false,
                    },
                })
                .await?
            }
            Editor::EditTask(task_id, expected_revision) => {
                self.submit(Action::Workspace {
                    command: WorkspaceCommand::ReviseTask {
                        task_id,
                        expected_revision,
                        request: get("request"),
                        expected_result: get("expected_result"),
                        dependencies: csv("dependencies"),
                    },
                })
                .await?
            }
            Editor::CorrectTask(task_id, expected_revision) => {
                ensure!(
                    self.state.online && self.state.writable,
                    "当前工作区不可写，修订草稿已保留"
                );
                let task = self
                    .state
                    .tasks
                    .iter()
                    .find(|task| task.task_id == task_id)
                    .cloned()
                    .context("任务尚未读取，请先查询任务")?;
                let bot = self
                    .state
                    .bots
                    .iter()
                    .find(|bot| bot.bot_id == task.owner_bot)
                    .cloned()
                    .context("任务所属 Bot 尚未读取")?;
                let target = if let Some(channel_id) = task.channel_id.clone() {
                    vibeface_protocol::workspace::InputTarget::ChannelTask {
                        channel_id,
                        task_id: task.task_id.clone(),
                        bot_id: task.owner_bot.clone(),
                    }
                } else {
                    vibeface_protocol::workspace::InputTarget::Task {
                        task_id: task.task_id.clone(),
                    }
                };
                let request = get("request");
                let revised = if let Some(operation_id) =
                    self.pending_task_revisions.get(&task.task_id).cloned()
                {
                    let result = self.client()?.reconcile(&operation_id).await?;
                    ensure!(
                        result.state != vibeface_client::OperationState::Unknown,
                        "任务修订结果未知，先查询原修订回执；补充尚未发送。"
                    );
                    self.pending_task_revisions.remove(&task.task_id);
                    result
                } else {
                    let result = self
                        .client()?
                        .submit(Action::Workspace {
                            command: WorkspaceCommand::ReviseTask {
                                task_id: task.task_id.clone(),
                                expected_revision,
                                request: request.clone(),
                                expected_result: task.expected_result,
                                dependencies: task.dependencies,
                            },
                        })
                        .await?;
                    if result.state == vibeface_client::OperationState::Unknown {
                        self.pending_task_revisions
                            .insert(task.task_id.clone(), result.id.clone());
                    }
                    result
                };
                ensure!(
                    revised.state == vibeface_client::OperationState::Accepted,
                    match revised.state {
                        vibeface_client::OperationState::Unknown => {
                            "任务修订结果未知，先查询原修订回执；补充尚未发送。"
                        }
                        vibeface_client::OperationState::Prepared
                        | vibeface_client::OperationState::Sending => {
                            "任务修订已存本机，等待发送；补充尚未发送。"
                        }
                        vibeface_client::OperationState::Rejected => {
                            "任务修订未保存，补充尚未发送。"
                        }
                        vibeface_client::OperationState::ClosedByUser => {
                            "任务修订已关闭，补充尚未发送。"
                        }
                        vibeface_client::OperationState::Accepted => unreachable!(),
                    }
                );
                let revision = revised
                    .result
                    .as_ref()
                    .and_then(|value| value.get("tasks"))
                    .and_then(serde_json::Value::as_array)
                    .and_then(|tasks| {
                        tasks.iter().find_map(|value| {
                            (value.get("task_id").and_then(serde_json::Value::as_str)
                                == Some(task.task_id.as_str()))
                            .then(|| value.get("revision").and_then(serde_json::Value::as_u64))
                            .flatten()
                        })
                    })
                    .context("任务修订已提交，尚未确认新版本。请查询任务")?;
                self.send_draft(
                    bot.conversation_id,
                    ComposerDraft {
                        target,
                        intent: crate::views::prompt::prompt_intent(&request),
                        text: request,
                        attachments: vec![],
                        expected_revision: Some(revision),
                        quotes: None,
                    },
                    None,
                    None,
                )
                .await?;
            }
            Editor::ChannelPost(channel_id) => {
                let attachments = self
                    .attachments
                    .get(&format!("channel-post:{channel_id}"))
                    .cloned()
                    .unwrap_or_default();
                self.submit(Action::Workspace {
                    command: WorkspaceCommand::PostChannelMessage {
                        channel_id,
                        message_id: new_id(),
                        text: get("text"),
                        attachments,
                        recipient_bot: (!get("recipient_bot").is_empty())
                            .then(|| get("recipient_bot")),
                        task_id: (!get("task_id").is_empty()).then(|| get("task_id")),
                        reply_to: (!get("reply_to").is_empty()).then(|| get("reply_to")),
                    },
                })
                .await?;
            }
            Editor::CreateChannel => {
                self.submit(Action::Workspace {
                    command: WorkspaceCommand::CreateChannel {
                        channel_id: new_id(),
                        title: get("title"),
                        purpose: get("purpose"),
                        members: csv("members"),
                        coordinator_bot: get("coordinator_bot"),
                        coordinator_node: get("coordinator_node"),
                    },
                })
                .await?
            }
            Editor::EditChannel(channel_id, expected_revision, owner_epoch) => {
                self.submit(Action::Workspace {
                    command: WorkspaceCommand::ConfigureChannel {
                        channel_id,
                        expected_revision,
                        owner_epoch,
                        title: get("title"),
                        purpose: get("purpose"),
                        members: csv("members"),
                        coordinator_bot: get("coordinator_bot"),
                        coordinator_node: get("coordinator_node"),
                    },
                })
                .await?
            }
            Editor::AssignTask(task_id, expected_revision) => {
                let bot_id = get("bot_id");
                let bot = self
                    .state
                    .bots
                    .iter()
                    .find(|b| b.bot_id == bot_id)
                    .context("执行Bot未加载")?;
                let bot_conversation = bot.conversation_id.clone();
                let conversation = self
                    .client()?
                    .read(ReadRequest::Conversation {
                        conversation_id: bot_conversation.clone(),
                    })
                    .await?;
                ensure!(
                    conversation["conversation"]["conversation_id"] == bot_conversation,
                    "Bot拥有者响应属于其他对话"
                );
                let bot_owner_epoch = conversation["conversation"]["owner_epoch"]
                    .as_u64()
                    .context("Bot拥有者代数未确认")?;
                let channel_owner_epoch = self
                    .state
                    .tasks
                    .iter()
                    .find(|task| task.task_id == task_id)
                    .and_then(|task| task.channel_id.as_ref())
                    .and_then(|id| self.state.channels.iter().find(|c| &c.channel_id == id))
                    .map(|c| c.owner_epoch);
                self.submit(Action::Workspace {
                    command: WorkspaceCommand::AssignTask {
                        task_id,
                        expected_revision,
                        assignment_id: new_id(),
                        bot_id,
                        execution_node: get("execution_node"),
                        bot_owner_epoch,
                        channel_owner_epoch,
                        work_id: None,
                        resource_roots: get("resource_roots").lines().map(str::to_owned).collect(),
                        automatic: get("automatic") == "true",
                    },
                })
                .await?;
            }
            Editor::QueuedEdit(queued) => {
                self.submit(Action::Workspace {
                    command: WorkspaceCommand::ControlInput {
                        message_id: queued.input.message_id,
                        expected_event: queued.control_event,
                        action: vibeface_protocol::workspace::InputControl::Edit {
                            text: get("text"),
                            attachments: queued.input.attachments,
                        },
                    },
                })
                .await?
            }
            Editor::Answer(question_id, conversation_id) => {
                self.submit(Action::Answer {
                    conversation_id,
                    question_id,
                    text: get("text"),
                })
                .await?
            }
            _ => unreachable!("editor routed to the wrong workspace handler"),
        }
        Ok(())
    }
}
