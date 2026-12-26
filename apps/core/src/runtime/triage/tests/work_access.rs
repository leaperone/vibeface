use super::super::test_support::{running_work, with_agent, with_node};
use super::super::*;
use crate::runtime::test_support::{bot, instructed_bot, provider_work};
use crate::scheduling::{TriggerKind, work_question_trigger};

fn code(error: &anyhow::Error) -> String {
    error
        .downcast_ref::<crate::tools::ToolFailure>()
        .map(|failure| {
            failure.response["code"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .unwrap_or_else(|| format!("{error:#}"))
}

fn spec(local: &str, work_id: &str) -> crate::work::WorkSpec {
    crate::work::WorkSpec {
        work_id: work_id.into(),
        call_ref: work_id.into(),
        ..provider_work(Provider::Codex, local, Path::new("/tmp"), "p")
    }
}

async fn end(node: &Arc<Runtime>, network: &str, work_id: &str) -> Result<()> {
    let ended = crate::work::Signal::TurnCompleted {
        turn_id: "u-1".into(),
        status: vibeface_bridge::turn::TurnStatus::Completed,
        text: "done".into(),
        error: None,
    };
    let record = node.signal_work(network, work_id, ended).await?;
    assert!(record.state.finished());
    Ok(())
}

#[tokio::test]
async fn a_work_token_authorizes_its_two_tools_only_while_that_work_runs() -> Result<()> {
    with_node(async |node, admin, _| {
        with_agent(&node);
        bot(&node, &admin, "c", "前端", &[]).await?;
        node.tool_url.set("http://127.0.0.1:1".into()).unwrap();
        let network = node.network_id().await?;
        let local = node.identity.device_id()?;
        assert!(
            node.work_launch("w-own").is_none(),
            "nothing before a start"
        );
        running_work(&node, &admin, "w-own").await?;
        node.grant_work_access(&network, &spec(&local, "w-own"), None)
            .await;
        let launch = node.work_launch("w-own").context("a new work's access")?;
        assert_eq!(
            launch.env.keys().collect::<Vec<_>>(),
            ["VIBEFACE_NODE_URL", "VIBEFACE_TOOL_TOKEN"]
        );
        let token = launch.env["VIBEFACE_TOOL_TOKEN"].clone();
        for said in [" tool work_note --json ", " tool ask_dispatcher --json "] {
            assert!(launch.guide.contains(said), "{}", launch.guide);
        }
        assert!(!launch.guide.contains(&token) && !launch.guide.contains("dispatch_work"));
        assert!(launch.prompt("task").starts_with("task\n\n"));
        let access = node.authorize_bearer(&token).await.context("work token")?;
        assert_eq!(
            (
                access.network_id(),
                access.conversation_id(),
                access.work_id()
            ),
            (network.as_str(), "c", Some("w-own"))
        );

        // Everything a bot turn has is refused, read or write.
        for (name, args) in [
            (
                "dispatch_work",
                json!({"thread":"t-9","prompt":"p","call_ref":"r"}),
            ),
            (
                "track_work",
                json!({"thread":"t-9","prompt":"p","call_ref":"r","title":"t"}),
            ),
            (
                "message_bot",
                json!({"call_ref":"r","bot":"前端","text":"hi"}),
            ),
            ("interrupt_work", json!({"work_id":"w-own"})),
            ("work_status", json!({})),
            ("context", json!({})),
            ("nodes", json!({})),
            ("tool_search", json!({})),
            ("tool_call", json!({"tool":"nodes","arguments":{}})),
            ("recall", json!({})),
        ] {
            let refused = node.tool(access.clone(), name, args).await;
            assert_eq!(
                code(&refused.expect_err("only two tools")),
                "tool_not_authorized",
                "{name}"
            );
        }
        // Neither another work nor another conversation is reached with it.
        for (conversation, work_id) in [("c", "w-other"), ("other", "w-own")] {
            let wrong = crate::runtime::AgentAccess::Work {
                network_id: network.clone(),
                conversation_id: conversation.into(),
                work_id: work_id.into(),
            };
            let refused = node
                .tool(wrong, "work_note", json!({"text":"x"}))
                .await
                .expect_err("another scope");
            assert_eq!(code(&refused), "tool_not_authorized", "{conversation}");
        }
        // A bot's own access is offered neither tool.
        let reader = crate::runtime::AgentAccess::ReadOnly {
            network_id: network.clone(),
            conversation_id: "c".into(),
        };
        let refused = node
            .tool(reader, "work_note", json!({"text":"x"}))
            .await
            .expect_err("a bot has no work tools");
        assert_eq!(code(&refused), "tool_not_authorized");

        // A note is the work's progress, and the next one waits.
        let noted = node
            .tool(
                access.clone(),
                "work_note",
                json!({"text":"读完了调度代码"}),
            )
            .await?;
        assert_eq!(noted["recorded"], true);
        assert_eq!(noted["call_record"]["execution"], "applied");
        let local_own = node
            .store
            .call("test.work_record", |store| store.work_record("w-own"))
            .await?
            .context("work record")?;
        assert_eq!(local_own.progress, "读完了调度代码");
        let progress = {
            let network = network.clone();
            node.store
                .call("test.works", move |store| store.works(&network, "c"))
                .await?
        };
        let own = progress
            .iter()
            .find(|work| work.work_id == "w-own")
            .context("work")?;
        assert_eq!(own.summary, "");
        let limited = node
            .tool(access.clone(), "work_note", json!({"text":"第二条"}))
            .await
            .expect_err("one note per interval");
        assert_eq!(code(&limited), "tool_execution_failed");
        assert!(limited.to_string().contains("one note every"), "{limited}");

        // A question wakes the dispatching bot once; asking it again reads back.
        let asked = node
            .tool(
                access.clone(),
                "ask_dispatcher",
                json!({"question":"用哪个分支？"}),
            )
            .await?;
        let again = node
            .tool(
                access.clone(),
                "ask_dispatcher",
                json!({"question":"用哪个分支？"}),
            )
            .await?;
        assert_eq!(asked["question_id"], again["question_id"]);
        assert_eq!(asked["delivery"]["trigger"], again["delivery"]["trigger"]);
        assert!(
            asked["next"]
                .as_str()
                .unwrap()
                .contains("new message in this session")
        );
        let trigger = work_question_trigger(asked["question_id"].as_str().unwrap());
        assert_eq!(asked["delivery"]["trigger"], trigger);
        let job = {
            let trigger = trigger.clone();
            node.store
                .call("test.job", move |store| store.scheduler_job("c", &trigger))
                .await?
        }
        .context("the dispatching conversation's job")?;
        assert_eq!(
            (
                job.kind,
                job.conversation_id.as_str(),
                job.reply_to.as_str()
            ),
            (TriggerKind::WorkQuestion, "c", "m1")
        );
        let hurried = node
            .tool(
                access.clone(),
                "ask_dispatcher",
                json!({"question":"另一个问题？"}),
            )
            .await
            .expect_err("one new question per interval");
        assert!(
            hurried.to_string().contains("one new question every"),
            "{hurried}"
        );

        // The access ends with the work.
        end(&node, &network, "w-own").await?;
        assert!(node.authorize_bearer(&token).await.is_none());
        assert!(node.work_launch("w-own").is_none());
        let late = node
            .tool(access, "work_note", json!({"text":"迟到"}))
            .await
            .expect_err("the work ended");
        assert_eq!(code(&late), "tool_not_authorized");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_codex_thread_keeps_its_token_for_the_work_that_runs_in_it() -> Result<()> {
    with_node(async |node, admin, _| {
        with_agent(&node);
        bot(&node, &admin, "c", "前端", &[]).await?;
        node.tool_url.set("http://127.0.0.1:1".into()).unwrap();
        let network = node.network_id().await?;
        let local = node.identity.device_id()?;
        // A thread this Node did not start for a work has no Shell token to bind.
        running_work(&node, &admin, "w-first").await?;
        node.grant_work_access(&network, &spec(&local, "w-first"), Some("t-9"))
            .await;
        assert!(node.work_launch("w-first").is_none());
        node.grant_work_access(&network, &spec(&local, "w-first"), None)
            .await;
        let token =
            node.work_launch("w-first").context("access")?.env["VIBEFACE_TOOL_TOKEN"].clone();
        node.bind_work_shell("w-first", "t-9");
        end(&node, &network, "w-first").await?;
        assert!(node.authorize_bearer(&token).await.is_none());

        // The next work in that thread is bound to the token its Shell already holds.
        running_work(&node, &admin, "w-next").await?;
        node.grant_work_access(&network, &spec(&local, "w-next"), Some("t-9"))
            .await;
        assert!(
            node.work_launch("w-next").is_none(),
            "nothing is handed out again"
        );
        let access = node.authorize_bearer(&token).await.context("rebound")?;
        assert_eq!(access.work_id(), Some("w-next"));
        let noted = node
            .tool(access, "work_note", json!({"text":"接着做"}))
            .await?;
        assert_eq!(noted["work_id"], "w-next");
        end(&node, &network, "w-next").await?;
        assert!(node.authorize_bearer(&token).await.is_none());

        // Cursor's Shell is shared between works, so its works get no access.
        let cursor = crate::work::WorkSpec {
            work_id: "w-cursor".into(),
            ..provider_work(Provider::Cursor, &local, Path::new("/tmp"), "p")
        };
        node.grant_work_access(&network, &cursor, None).await;
        assert!(node.work_launch("w-cursor").is_none());
        // A question follows the work's result, which a task turn's or an assignment's work
        // sends to a session of its own.
        for trigger in ["task:w-task", "assignment:a-1"] {
            let scoped = crate::work::WorkSpec {
                work_id: "w-scoped".into(),
                trigger: trigger.into(),
                ..provider_work(Provider::Claude, &local, Path::new("/tmp"), "p")
            };
            node.grant_work_access(&network, &scoped, None).await;
            assert!(node.work_launch("w-scoped").is_none(), "{trigger}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_held_request_is_triaged_with_whole_instructions_and_its_works_task() -> Result<()> {
    with_node(async |node, admin, _| {
        with_agent(&node);
        let instructions = "只在 release 分支上动手。".repeat(200);
        assert!(instructions.len() > 4 * BOT_INSTRUCTIONS_BYTES);
        instructed_bot(&node, &admin, "c", "前端", &instructions, &[]).await?;
        running_work(&node, &admin, "w-held").await?;
        let network = node.network_id().await?;
        let (bot, works) = node
            .store
            .call("test.triage_context", move |store| {
                Ok((
                    store.bot_for_conversation(&network, "c")?.context("bot")?,
                    store.works(&network, "c")?,
                ))
            })
            .await?;
        let contexts = bot_contexts(&[
            (bot.clone(), vec![], true),
            (bot.clone(), vec![], false),
            (bot.clone(), vec![], true),
            (bot.clone(), vec![], true),
            (bot.clone(), vec![], true),
        ]);
        assert_eq!(contexts[0]["instructions"], instructions);
        assert_eq!(contexts[0]["instructions_truncated"], false);
        let start = contexts[1]["instructions"].as_str().context("start")?;
        assert!(start.len() <= BOT_INSTRUCTIONS_BYTES && instructions.starts_with(start));
        assert_eq!(contexts[1]["instructions_truncated"], true);
        // The batch's room for whole instructions is bounded.
        let whole = contexts
            .iter()
            .filter(|context| context["instructions_truncated"] == false)
            .count();
        assert_eq!(whole, HELD_INSTRUCTIONS_BYTES / instructions.len());
        assert!(whole < 4);

        let work = work_context(&works, "t-9").context("the session's work")?;
        assert_eq!(
            (&work["work_id"], &work["title"], &work["prompt"]),
            (&json!("w-held"), &json!("t"), &json!("p"))
        );
        assert_eq!(work["prompt_truncated"], false);
        assert!(work_context(&works, "t-other").is_none());
        let mut long = works.clone();
        long[0].prompt = "改".repeat(WORK_PROMPT_BYTES);
        let cut = work_context(&long, "t-9").context("work")?;
        assert!(cut["prompt"].as_str().unwrap().len() <= WORK_PROMPT_BYTES);
        assert_eq!(cut["prompt_truncated"], true);
        Ok(())
    })
    .await
}
