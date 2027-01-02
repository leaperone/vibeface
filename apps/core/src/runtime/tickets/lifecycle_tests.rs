use super::tests::init_test_node;
use super::*;
use crate::config::Config;
use crate::runtime::{Access, UserScope};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use vibeface_control::maintenance as maintenance_client;

struct Fixture {
    dir: PathBuf,
    ws: PathBuf,
    node: Arc<Runtime>,
    network: String,
    id: String,
}

impl Fixture {
    async fn new() -> Result<Self> {
        Self::with_members(vec![]).await
    }

    async fn with_members(mut members: Vec<String>) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("vf-lifecycle-{}", uuid::Uuid::new_v4()));
        let ws = dir.join("project");
        std::fs::create_dir_all(&ws)?;
        let fake = dir.join("controlled-agent");
        std::fs::write(
            &fake,
            r#"#!/bin/sh
prompt=$(cat)
case "$*" in
  *--dangerously-bypass-approvals-and-sandbox*) ;;
  *) exit 0 ;;
esac
echo started >> attempts
case "$prompt" in
  hold) while [ ! -e release ]; do sleep 0.05; done ;;
  fail) cat output; exit 1 ;;
esac
echo '{"type":"item.completed","item":{"type":"agent_message","text":"done"}}'
"#,
        )?;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700))?;
        let mut cfg = Config::local("127.0.0.1:0".parse()?, vec![ws.clone()], false);
        cfg.bins.insert(Provider::Codex, fake);
        cfg.providers.execution.insert(Provider::Codex);
        if !members.is_empty() {
            cfg.web_enabled = false;
            cfg.network.bind = Some("127.0.0.1:0".parse()?);
            cfg.network.mesh.enabled = false;
        }
        let identity = init_test_node(&dir, &cfg)?;
        let id = identity.device_id()?;
        members.insert(0, id.clone());
        let net = identity.sign_network_fixture(1, members)?;
        let network = net.genesis.network_id.clone();
        let node = Arc::new(Runtime::open(&dir).await?);
        node.install_membership(net).await?;
        Ok(Self {
            dir,
            ws,
            node,
            network,
            id,
        })
    }

    /// The same entry point `vibeface_ticket_create` uses, with no outer maintenance guard.
    async fn create(&self, call_ref: &str, prompt: &str) -> Result<TicketDetail> {
        let access = Access::User {
            network_id: self.network.clone(),
            scope: UserScope::Network,
            device_id: self.id.clone(),
            can_manage_node: true,
            local_cookie: None,
        };
        let args = json!({"title": "Work", "prompt": prompt, "cwd": self.ws, "call_ref": call_ref});
        let reply = self.node.rpc_mcp(access, "ticket_create", args).await?;
        Ok(serde_json::from_value(reply)?)
    }

    fn attempts(&self) -> usize {
        std::fs::read_to_string(self.ws.join("attempts"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    async fn started(&self) -> Result<()> {
        eventually(|| async { Ok((self.attempts() > 0).then_some(())) }).await
    }

    async fn settled(&self, ticket_id: &str) -> Result<TicketDetail> {
        eventually(|| async {
            let ticket = self.node.ticket_get(&self.network, ticket_id).await?;
            Ok(ticket.state.is_terminal().then_some(ticket))
        })
        .await
    }

    async fn sql(&self, sql: &'static str) -> Result<()> {
        self.node
            .store
            .call("fixture.sql", move |s| {
                Ok(s.connection.execute_batch(sql)?)
            })
            .await
    }

    async fn finish(self) {
        self.node.shutdown().await;
        if let Ok(runtime_dir) = vibeface_bridge::platform::ipc::runtime_dir(&self.id[..32]) {
            let _ = std::fs::remove_dir_all(runtime_dir);
        }
        let _ = std::fs::remove_dir_all(self.dir);
    }
}

async fn eventually<T, F: Future<Output = Result<Option<T>>>>(
    mut probe: impl FnMut() -> F,
) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(value) = probe().await? {
                return Ok(value);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("condition not reached")?
}

#[tokio::test]
async fn maintenance_waits_for_running_tickets_and_refuses_new_ones() -> Result<()> {
    let f = Fixture::new().await?;
    let server = tokio::spawn(crate::maintenance::serve(f.node.clone(), f.dir.clone()));
    eventually(|| async { Ok(crate::maintenance::probe(&f.dir).await.ok()) }).await?;
    let socket = crate::maintenance::socket_path(&f.dir)?;

    let ticket = f.create("first", "hold").await?;
    f.started().await?;
    let refused = maintenance_client::acquire(&socket)
        .await
        .err()
        .context("a running ticket must defer maintenance")?;
    assert!(refused.is::<maintenance_client::Busy>(), "{refused:#}");

    std::fs::write(f.ws.join("release"), "")?;
    f.settled(&ticket.ticket_id).await?;
    let lease =
        eventually(|| async { Ok(maintenance_client::acquire(&socket).await.ok()) }).await?;

    let refused = f.create("second", "run").await.unwrap_err();
    assert!(refused.is::<crate::maintenance::Busy>(), "{refused:#}");
    assert_eq!(
        f.node.ticket_list(&f.network, None, None, 10).await?.len(),
        1
    );
    // Reconciling an accepted request still works during maintenance.
    assert_eq!(f.create("first", "hold").await?.ticket_id, ticket.ticket_id);

    drop(lease);
    drop(eventually(|| async { Ok(f.node.maintenance.enter().ok()) }).await?);
    let next = f.create("second", "run").await?;
    f.settled(&next.ticket_id).await?;
    assert_eq!(f.attempts(), 2);
    server.abort();
    f.finish().await;
    Ok(())
}

#[tokio::test]
async fn oversized_failure_reason_is_truncated_on_a_char_boundary() -> Result<()> {
    let f = Fixture::new().await?;
    let message = format!("x{}", "错".repeat(4000));
    let event = json!({"type": "turn.failed", "error": {"message": message}});
    std::fs::write(f.ws.join("output"), format!("{event}\n"))?;
    let ticket = f.create("long", "fail").await?;
    let done = f.settled(&ticket.ticket_id).await?;
    assert_eq!(done.outcome, Some(TicketOutcome::Failed));
    let reason = done.failure_reason.context("missing failure reason")?;
    assert!(reason.len() <= 4096 && reason.len() > 4000);
    assert!(reason.starts_with("x错错"));
    f.finish().await;
    Ok(())
}

#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn failed_terminal_write_is_logged_and_retried_without_rerunning() -> Result<()> {
    // A second dispatcher keeps parallel tests from caching this callsite as disabled.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let captured = Captured::default();
    let writer = captured.clone();
    let _logs = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let f = Fixture::new().await?;
    f.sql(
        "CREATE TEMP TRIGGER reject_terminal BEFORE INSERT ON ticket_log
         WHEN NEW.kind='ticket_finished' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    )
    .await?;
    let ticket = f.create("flaky", "run").await?;
    eventually(|| async {
        tracing::callsite::rebuild_interest_cache();
        let logs = String::from_utf8_lossy(&captured.0.lock().unwrap()).into_owned();
        Ok(logs.contains("ticket.terminal_write_failed").then_some(()))
    })
    .await?;
    assert_eq!(
        f.node
            .ticket_get(&f.network, &ticket.ticket_id)
            .await?
            .state,
        TicketState::Open
    );
    f.sql("DROP TRIGGER reject_terminal").await?;
    let done = f.settled(&ticket.ticket_id).await?;
    assert_eq!(done.outcome, Some(TicketOutcome::Completed));
    assert_eq!(done.result_text, "done");
    assert_eq!(f.attempts(), 1);
    f.finish().await;
    Ok(())
}

#[tokio::test]
async fn shutdown_waits_for_cancelled_tickets_to_settle() -> Result<()> {
    let f = Fixture::new().await?;
    let ticket = f.create("stop", "hold").await?;
    f.started().await?;
    f.node.shutdown().await;
    let store = crate::store::Store::open(f.dir.join("node.sqlite3"))?;
    let done = store
        .ticket_get(&f.network, &ticket.ticket_id)?
        .context("ticket missing")?;
    assert_eq!(done.state, TicketState::Cancelled);
    assert_eq!(done.cancel_reason.as_deref(), Some(SHUTDOWN_CANCELLED));
    drop(store);
    f.finish().await;
    Ok(())
}

#[tokio::test]
async fn shutdown_stops_retrying_and_restart_does_not_rerun() -> Result<()> {
    let f = Fixture::new().await?;
    f.sql(
        "CREATE TEMP TRIGGER reject_terminal BEFORE INSERT ON ticket_log
         WHEN NEW.kind='ticket_finished' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    )
    .await?;
    let ticket = f.create("stuck", "run").await?;
    eventually(|| async {
        let running = f
            .node
            .store
            .read("fixture.running", |s| s.running_ticket_ids())
            .await?;
        Ok(running.is_empty().then_some(()))
    })
    .await?;
    f.node.drain_tickets(Duration::from_secs(5)).await;
    assert!(f.node.active_tickets.lock().unwrap().is_empty());
    let refused = f.create("late", "run").await.unwrap_err();
    assert!(refused.is::<crate::maintenance::Busy>(), "{refused:#}");
    f.node.shutdown().await;

    let mut store = crate::store::Store::open(f.dir.join("node.sqlite3"))?;
    assert_eq!(
        store.reconcile_interrupted_runs(&f.node.identity, &f.network)?,
        1
    );
    let done = store
        .ticket_get(&f.network, &ticket.ticket_id)?
        .context("ticket missing")?;
    assert_eq!(done.outcome, Some(TicketOutcome::Failed));
    assert_eq!(
        done.failure_reason.as_deref(),
        Some(crate::store::tickets::RESTART_INTERRUPTED)
    );
    assert_eq!(f.attempts(), 1);
    drop(store);
    f.finish().await;
    Ok(())
}

#[tokio::test]
async fn drain_gives_up_at_its_limit() -> Result<()> {
    let f = Fixture::new().await?;
    let held = f.node.ticket_drain.admit()?;
    tokio::time::timeout(
        Duration::from_secs(5),
        f.node.drain_tickets(Duration::from_millis(50)),
    )
    .await?;
    drop(held);
    assert!(f.node.ticket_drain.admit().is_err());
    f.finish().await;
    Ok(())
}

#[test]
fn terminal_records_fit_journal_limits() -> Result<()> {
    let identity = crate::crypto::LocalIdentity::generate();
    let author = identity.device_id()?;
    let ticket_id = ticket_id_for(&author, "fit");
    let secret = format!("{} Bearer abcdefghijklmnop", "a".repeat(4080));
    for body in [
        EntryBody::TicketFinished {
            ticket_id: ticket_id.clone(),
            outcome: TicketOutcome::Failed,
            result_text: "\u{1}".repeat(MAX_TICKET_RESULT_BYTES),
            failure_reason: Some(secret),
            failure_kind: Some(FailureKind::Unknown),
            finished_at_ms: 1,
        },
        EntryBody::TicketCancelled {
            ticket_id,
            cancelled_by: author.clone(),
            reason: Some("停".repeat(1000)),
            cancelled_at_ms: 1,
        },
    ] {
        let signed = identity.sign_entry(JournalEntry {
            version: TICKET_ENTRY_VERSION,
            network_id: author.clone(),
            author: author.clone(),
            seq: 1,
            prev: None,
            created_at_ms: 1,
            body: fit_terminal_body(body),
        })?;
        assert!(!signed.canonical_body.contains("abcd"));
    }
    Ok(())
}

#[tokio::test]
async fn user_cancellation_keeps_its_first_reason() -> Result<()> {
    let f = Fixture::new().await?;
    for (key, reason, expected) in [
        ("plain", None, USER_CANCELLED),
        ("custom", Some("换个方案"), "换个方案"),
    ] {
        let before = f.attempts();
        let ticket = f.create(key, "hold").await?;
        eventually(|| async { Ok((f.attempts() > before).then_some(())) }).await?;
        f.node
            .ticket_cancel(&f.network, &f.id, &ticket.ticket_id, reason.map(Into::into))
            .await?;
        // A later cancellation does not rewrite the first.
        f.node
            .cancel_local_ticket(&f.network, &f.id, &ticket.ticket_id, Some("late".into()))
            .await
            .ok();
        let done = f.settled(&ticket.ticket_id).await?;
        assert_eq!(done.state, TicketState::Cancelled);
        assert_eq!(done.cancel_reason.as_deref(), Some(expected));
    }
    f.finish().await;
    Ok(())
}

#[tokio::test]
async fn an_unanswering_member_does_not_delay_ticket_writes() -> Result<()> {
    let member = crate::crypto::LocalIdentity::generate().device_id()?;
    let f = Fixture::with_members(vec![member.clone()]).await?;
    f.node.start_network().await?;
    // Accepts packets and never answers, so dialing this member takes the full dial timeout.
    let silent = std::net::UdpSocket::bind("127.0.0.1:0")?;
    let addr = iroh::EndpointAddr::from_parts(
        net::endpoint_id(&member)?,
        [iroh::TransportAddr::Ip(silent.local_addr()?)],
    );
    f.node.net()?.learn(&addr).await;
    let prompt = Duration::from_secs(5);

    let ticket = tokio::time::timeout(prompt, f.create("first", "run")).await??;
    let again = tokio::time::timeout(prompt, f.create("first", "run")).await??;
    assert_eq!(again.ticket_id, ticket.ticket_id);
    f.settled(&ticket.ticket_id).await?;
    assert_eq!(f.attempts(), 1);

    // A recorded ticket without a running execution is cancelled on the caller's path.
    let idle = ticket_id_for(&f.id, "idle");
    let body = EntryBody::TicketCreated {
        ticket_id: idle.clone(),
        call_ref: "idle".into(),
        title: "Idle".into(),
        prompt: "run".into(),
        target_node: f.id.clone(),
        dispatcher: f.id.clone(),
        agent: "codex".into(),
        model: None,
        effort: None,
        cwd: "/tmp".into(),
        isolation: None,
    };
    let (identity, network) = (f.node.identity.clone(), f.network.clone());
    f.node
        .store
        .call("fixture.idle", move |s| {
            s.append_entry(&identity, &network, body)
        })
        .await?;
    let cancelled =
        tokio::time::timeout(prompt, f.node.ticket_cancel(&f.network, &f.id, &idle, None))
            .await??;
    assert_eq!(cancelled.state, TicketState::Cancelled);
    f.finish().await;
    Ok(())
}

#[tokio::test]
async fn unreachable_target_is_explained_and_shown_offline() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("vf-unreachable-{}", uuid::Uuid::new_v4()));
    let mut cfg = Config::local("127.0.0.1:0".parse()?, vec![], false);
    cfg.web_enabled = false;
    cfg.network.bind = Some("127.0.0.1:0".parse()?);
    cfg.network.mesh.enabled = false;
    let identity = init_test_node(&dir, &cfg)?;
    let id = identity.device_id()?;
    let peer = crate::crypto::LocalIdentity::generate().device_id()?;
    let state = identity.sign_network_fixture(1, vec![id.clone(), peer.clone()])?;
    let network = state.genesis.network_id.clone();
    let node = Arc::new(Runtime::open(&dir).await?);
    node.install_membership(state).await?;
    node.start_network().await?;
    node.sync_peers
        .lock()
        .unwrap()
        .entry(peer.clone())
        .or_default()
        .last_synced_at_ms = Some(now_ms());
    let online = || async {
        let nodes = node.nodes_list(&network).await?;
        let found = nodes["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["device_id"] == peer.as_str())
            .cloned()
            .context("peer missing")?;
        Ok::<_, anyhow::Error>(found["online"] == true)
    };
    assert!(online().await?);
    let params = serde_json::from_value(
        json!({"title": "Work", "prompt": "run", "cwd": dir, "target_node": peer}),
    )?;
    let error = node.ticket_create(&network, &id, params).await.unwrap_err();
    assert_eq!(format!("{error:#}"), TARGET_UNREACHABLE);
    assert!(!online().await?);

    let unknown = net::Unanswered::error("late".into())
        .context(vibeface_protocol::OutcomeUnknown("unknown".into()));
    assert!(
        node.explain_unreachable(&network, &peer, unknown)
            .is::<vibeface_protocol::OutcomeUnknown>()
    );
    let refused = node.explain_unreachable(&network, &peer, anyhow::anyhow!("cwd is invalid"));
    assert_eq!(refused.to_string(), "cwd is invalid");
    node.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
    Ok(())
}

#[tokio::test]
async fn restart_during_a_plan_adds_a_notice_and_dispatches_nothing() -> Result<()> {
    use crate::model::bots::*;
    use vibeface_protocol::bots::*;
    let f = Fixture::new().await?;
    let cwd = f.ws.canonicalize()?.to_string_lossy().into_owned();
    let bot: BotProfile = serde_json::from_value(
        f.node
            .bot_rpc(
                &f.network,
                "bot_create",
                json!({"name": "Builder", "call_ref": "new", "cwd": cwd, "target_node": f.id, "agent": "codex"}),
            )
            .await?,
    )?;
    let step = |depends_on| TicketDraft {
        depends_on,
        title: "Step".into(),
        prompt: "hold".into(),
        cwd: cwd.clone(),
        target_node: Some(f.id.clone()),
        agent: "codex".into(),
        model: None,
    };
    let drafts = vec![step(vec![]), step(vec![1])];
    let (identity, net, id) = (
        f.node.identity.clone(),
        f.network.clone(),
        bot.bot_id.clone(),
    );
    let origin = turn_id_for(&f.id, &id, "draft");
    let turn_id = origin.clone();
    f.node
        .store
        .call("fixture.plan", move |s| {
            s.append_bot(
                &identity,
                &net,
                BotRecord::Question {
                    position: 0,
                    request: BotSendRequest {
                        work: None,
                        bot_id: id.clone(),
                        content: "plan".into(),
                        call_ref: "draft".into(),
                        intent: BotIntent::Ticket,
                    },
                },
            )?;
            s.append_bot(
                &identity,
                &net,
                BotRecord::Reply {
                    replaces: None,
                    bot_id: id,
                    turn_id,
                    text: "Review".into(),
                    failed: false,
                    drafts,
                },
            )
        })
        .await?;
    let work = BotWork::RunPlan {
        proposal_id: proposal_id_for(&origin, 0),
        revision: bot.revision.clone(),
    };
    f.node
        .bot_rpc(
            &f.network,
            "bot_send",
            json!({"bot_id": bot.bot_id, "content": "run", "call_ref": "run", "work": work}),
        )
        .await?;
    f.started().await?;
    f.node.shutdown().await;

    let node = Arc::new(Runtime::open(&f.dir).await?);
    node.start().await?;
    let thread: BotThread = serde_json::from_value(
        node.bot_rpc(&f.network, "bot_get", json!({"bot_id": bot.bot_id}))
            .await?,
    )?;
    let run = format!("reply-{}", turn_id_for(&f.id, &bot.bot_id, "run"));
    let at = thread
        .messages
        .iter()
        .position(|m| m.message_id == run)
        .context("missing plan reply")?;
    assert_eq!(thread.messages[at].content, PlanPause::Blocked.message());
    let report = &thread.messages[at + 1];
    assert!(report.message_id.starts_with("report-"));
    assert!(report.content.contains(SHUTDOWN_CANCELLED));
    assert_eq!(
        thread.messages[1].proposals[1].state,
        ProposalState::Pending
    );
    assert_eq!(f.attempts(), 1);
    node.shutdown().await;
    f.finish().await;
    Ok(())
}
