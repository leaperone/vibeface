//! High-level ticket dispatch, cancellation, local log reads, and stateless `node_chat`.
use super::{
    Runtime,
    ticket_runner::{RunnerRequest, TicketLogContext, run_provider_oneshot},
};
use crate::{
    clock::now_ms,
    model::*,
    net,
    providers::Provider,
    store::tickets::{SHUTDOWN_CANCELLED, USER_CANCELLED, read_ticket_log_lines},
};
use anyhow::{Context as _, Result, bail, ensure};
use futures_util::FutureExt as _;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OwnedRwLockReadGuard, RwLock, watch};
use vibeface_protocol::tickets::{ChatMessage, NodeChatRequest, NodeChatResponse};

/// Keep conversational CLIs out of workspaces, including project-local hooks and MCP settings.
struct ChatDirectory(PathBuf);

impl ChatDirectory {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("vf-chat-{}", uuid::Uuid::new_v4().simple()));
        vibeface_bridge::platform::privatefs::create_dir(&path)?;
        Ok(Self(path))
    }
}

// Human-readable diagnostics can mention “quota” even after a broken stream.
// Only accept a complete refusal code, never a substring in arbitrary output.
fn chat_failure_kind(kind: Option<FailureKind>, detail: &str) -> FailureKind {
    match kind {
        Some(kind) if kind != FailureKind::Unknown => kind,
        _ => match detail.trim().to_ascii_lowercase().as_str() {
            "model_not_found" | "model not found" | "unknown model" | "unsupported_model" => {
                FailureKind::NoModel
            }
            "invalid_api_key" | "not logged in" | "unauthorized" | "authentication failed" => {
                FailureKind::AuthFailed
            }
            "insufficient_quota" | "rate_limit_exceeded" | "too many requests" => {
                FailureKind::Quota
            }
            "missing_api_key" | "api_key is missing" => FailureKind::MissingKey,
            _ => FailureKind::Unknown,
        },
    }
}

impl Drop for ChatDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketCreateParams {
    pub title: String,
    pub prompt: String,
    pub cwd: String,
    #[serde(default)]
    pub target_node: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub isolation: Option<String>,
    #[serde(default)]
    pub call_ref: Option<String>,
}

type ResolvedProvider = (
    Provider,
    PathBuf,
    Option<String>,
    std::collections::BTreeMap<String, String>,
);

fn resolve_execution_provider(node: &Runtime, requested: Option<&str>) -> Result<ResolvedProvider> {
    let local = node.providers();
    let provider = match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            let p: Provider = name
                .parse()
                .map_err(|_| anyhow::anyhow!("unknown execution provider '{name}'"))?;
            if !local.switches.execution.contains(&p) {
                return Err(vibeface_bridge::failure::ExecFailure::new(
                    FailureKind::ExecutionDisabled,
                    format!(
                        "provider '{}' is not enabled for execution on this Node",
                        p.name()
                    ),
                )
                .into());
            }
            p
        }
        None => local
            .switches
            .execution
            .iter()
            .copied()
            .next()
            .context("no execution provider is enabled on this Node")?,
    };
    let bin = local.bin(provider);
    let model = local
        .switches
        .execution_models
        .get(&provider)
        .filter(|m| !m.trim().is_empty())
        .cloned();
    let env = local.launch_env(provider);
    Ok((provider, bin, model, env))
}

// Compare the spelling reviewed by the user, without resolving it again through a
// symlink that may have changed between approval and execution.
fn reviewed_directory(canonical: &std::path::Path, reviewed: &str) -> bool {
    let path = std::path::Path::new(reviewed);
    if canonical == path {
        return true;
    }
    #[cfg(windows)]
    if let Some(full) = canonical.to_str() {
        if let Some(share) = full.strip_prefix(r"\\?\UNC\") {
            return path == std::path::Path::new(&format!(r"\\{share}"));
        }
        if let Some(drive) = full.strip_prefix(r"\\?\") {
            return path == std::path::Path::new(drive);
        }
    }
    #[cfg(target_os = "macos")]
    if path.starts_with("/tmp") || path.starts_with("/var") || path.starts_with("/etc") {
        return path
            .strip_prefix("/")
            .is_ok_and(|rest| canonical == std::path::Path::new("/private").join(rest));
    }
    false
}

fn validate_root_cwd(node: &Runtime, raw_cwd: &str) -> Result<PathBuf> {
    let path = PathBuf::from(raw_cwd);
    ensure!(path.is_absolute(), "cwd must be an absolute path");
    let canonical = path
        .canonicalize()
        .with_context(|| format!("cwd does not exist: {}", path.display()))?;
    ensure!(canonical.is_dir(), "cwd is not a directory");
    let roots = node.settings_snapshot().roots;
    let allowed = roots.iter().any(|root| {
        root.canonicalize()
            .is_ok_and(|canon_root| canonical.starts_with(canon_root))
    });
    ensure!(
        allowed,
        "cwd {} is outside this Node's allowed roots",
        canonical.display()
    );
    Ok(canonical)
}

fn ticket_write_reply(
    reply: Value,
    target: &str,
    ticket_id: &str,
    reference: &str,
) -> Result<TicketDetail> {
    let receipt: Option<TicketDetail> = serde_json::from_value(reply).ok();
    receipt
        .filter(|t| t.target_node == target && t.ticket_id == ticket_id && t.call_ref == reference)
        .context(vibeface_protocol::OutcomeUnknown(
            "invalid remote ticket receipt; check the original request before retrying".into(),
        ))
}

/// Clients recognize this exact message and show it as written.
pub(super) const TARGET_UNREACHABLE: &str =
    "无法连接目标节点，工单未创建。请确认该节点在线后重试。";

/// Leaves most of the Node's 15 second shutdown budget to the remaining steps.
pub(super) const TICKET_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const TERMINAL_RETRY_INITIAL: Duration = Duration::from_millis(200);
const TERMINAL_RETRY_MAX: Duration = Duration::from_secs(30);
/// Room for the journal envelope around a terminal body.
const MAX_TERMINAL_BODY_BYTES: usize = MAX_TICKET_ENTRY_BYTES - 4096;

/// Tracks admitted local tickets until their terminal records are settled.
pub(super) struct TicketDrain {
    stopping: watch::Sender<bool>,
    inflight: Arc<RwLock<()>>,
    /// Why an active ticket was first cancelled. Only changed under `active_tickets`.
    cancels: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl Default for TicketDrain {
    fn default() -> Self {
        Self {
            stopping: watch::channel(false).0,
            inflight: Arc::default(),
            cancels: Default::default(),
        }
    }
}

impl TicketDrain {
    fn admit(&self) -> Result<OwnedRwLockReadGuard<()>> {
        // Take the guard before checking, so a drain either waits for it or is seen here.
        let guard = self.inflight.clone().try_read_owned();
        match guard {
            Ok(guard) if !*self.stopping.borrow() => Ok(guard),
            _ => Err(crate::maintenance::Busy(
                "node is shutting down; no execution was started".into(),
            )
            .into()),
        }
    }

    pub(super) fn is_stopping(&self) -> bool {
        *self.stopping.borrow()
    }

    async fn stopped(&self) {
        let _ = self
            .stopping
            .subscribe()
            .wait_for(|stopping| *stopping)
            .await;
    }
}

/// Cuts already redacted text to at most `max` bytes on a character boundary.
fn truncate_text(text: &mut String, max: usize) {
    const MARK: &str = "…";
    if text.len() > max {
        text.truncate(text.floor_char_boundary(max.saturating_sub(MARK.len())));
        text.push_str(MARK);
    }
}

/// Makes a terminal record fit the journal limits. Credentials are blanked before cutting,
/// so a cut cannot leave half a secret and signing cannot grow the text past a limit.
fn fit_terminal_body(body: EntryBody) -> EntryBody {
    let mut body = body.clone().without_credentials().unwrap_or(body);
    let mut result_limit = MAX_TICKET_RESULT_BYTES;
    loop {
        match &mut body {
            EntryBody::TicketFinished {
                result_text,
                failure_reason,
                ..
            } => {
                truncate_text(result_text, result_limit);
                if let Some(reason) = failure_reason {
                    truncate_text(reason, MAX_TICKET_FAILURE_BYTES);
                }
            }
            EntryBody::TicketCancelled {
                reason: Some(reason),
                ..
            } => truncate_text(reason, MAX_TICKET_CANCEL_BYTES),
            _ => {}
        }
        // JSON escaping can make an otherwise valid result exceed the entry limit.
        if serde_json::to_vec(&body).map_or(0, |bytes| bytes.len()) <= MAX_TERMINAL_BODY_BYTES {
            return body;
        }
        result_limit /= 2;
    }
}

impl Runtime {
    pub(super) async fn check_bot_target(
        &self,
        cwd: &str,
        agent: &str,
        model: Option<&str>,
        bound: Option<&str>,
    ) -> Result<()> {
        let canonical = validate_root_cwd(self, cwd)?;
        if let Some(path) = bound {
            ensure!(
                reviewed_directory(&canonical, path),
                "bound project directory changed"
            );
        }
        let (provider, _, default, _) = resolve_execution_provider(self, Some(agent))?;
        self.check_ticket_provider(provider, model.or(default.as_deref()))
            .await
    }

    async fn check_ticket_provider(&self, provider: Provider, model: Option<&str>) -> Result<()> {
        let name = model.unwrap_or_default();
        if !name.is_empty() {
            validate_model(name)?;
        }
        ensure!(
            self.provider_readiness(provider, name).await.can_attempt(),
            "execution provider or selected model unavailable"
        );
        Ok(())
    }

    pub(crate) async fn ticket_create(
        self: &Arc<Self>,
        network: &str,
        dispatcher: &str,
        params: TicketCreateParams,
    ) -> Result<TicketDetail> {
        let local_id = self.identity.device_id()?;
        let target = params
            .target_node
            .clone()
            .unwrap_or_else(|| local_id.clone());
        let call_ref = params
            .call_ref
            .clone()
            .unwrap_or_else(|| format!("tkt-{}", uuid::Uuid::new_v4().simple()));
        vibeface_protocol::validate_id(&call_ref).map_err(anyhow::Error::msg)?;
        ensure!(
            !params.title.trim().is_empty()
                && params.title.chars().count() <= MAX_TICKET_TITLE_CHARS,
            "invalid ticket title"
        );
        ensure!(
            !params.prompt.trim().is_empty() && params.prompt.len() <= MAX_TICKET_PROMPT_BYTES,
            "invalid ticket prompt"
        );
        if target == local_id {
            self.accept_local_ticket(network, dispatcher, call_ref, params)
                .await
        } else {
            let _work = self.maintenance.enter()?;
            let mut payload = json!({
                "type": "ticket_dispatch",
                "title": params.title,
                "prompt": params.prompt,
                "cwd": params.cwd,
                "agent": params.agent,
                "model": params.model,
                "effort": params.effort,
                "isolation": params.isolation,
                "call_ref": call_ref,
                "dispatcher": dispatcher,
            });
            let reply = self
                .peer_rpc_write_safe(network, &target, &mut payload)
                .await
                .map_err(|error| self.explain_unreachable(network, &target, error))?;
            let receipt = ticket_write_reply(
                reply,
                &target,
                &ticket_id_for(&target, &call_ref),
                &call_ref,
            )?;
            self.sync_ticket_receipt(network, &target).await;
            Ok(receipt)
        }
    }

    pub(crate) async fn accept_local_ticket(
        self: &Arc<Self>,
        network: &str,
        dispatcher: &str,
        call_ref: String,
        params: TicketCreateParams,
    ) -> Result<TicketDetail> {
        let local_id = self.identity.device_id()?;
        let ticket_id = ticket_id_for(&local_id, &call_ref);

        // Compare the submitted intent before resolving mutable provider defaults or redacting
        // prompt text. Only a keyed digest is stored locally alongside the signed receipt.
        let fingerprint = self
            .identity
            .ticket_request_fingerprint(&zeroize::Zeroizing::new(serde_json::to_vec(&(
                network,
                &ticket_id,
                dispatcher,
                params.title.trim(),
                &params.prompt,
                &params.cwd,
                params
                    .agent
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                params
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                &params.effort,
                &params.isolation,
            ))?))?;
        {
            let net_owned = network.to_owned();
            let tid = ticket_id.clone();
            let submitted = fingerprint.clone();
            if let Some(existing) = self
                .store
                .read("ticket.existing", move |s| {
                    s.submitted_ticket(&net_owned, &tid, &submitted)
                })
                .await?
            {
                return Ok(existing);
            }
        }

        // Every entry point passes here. The guard defers updates until the outcome is recorded.
        let work = self.maintenance.enter()?;
        let inflight = self.ticket_drain.admit()?;

        // A requested worktree must never silently run against the original checkout.
        ensure!(
            params.isolation.is_none(),
            "ticket isolation is unavailable; no execution was started"
        );
        let cwd = validate_root_cwd(self, &params.cwd)?;
        if call_ref.starts_with("dispatch-proposal-") {
            ensure!(
                reviewed_directory(&cwd, &params.cwd),
                "reviewed project directory changed"
            );
        }
        let (provider, bin, default_model, env) =
            resolve_execution_provider(self, params.agent.as_deref())?;
        let model = params
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
            .or(default_model);
        self.check_ticket_provider(provider, model.as_deref())
            .await?;

        let body = EntryBody::TicketCreated {
            ticket_id: ticket_id.clone(),
            call_ref: call_ref.clone(),
            title: params.title.trim().to_owned(),
            prompt: params.prompt.clone(),
            target_node: local_id.clone(),
            dispatcher: dispatcher.to_owned(),
            agent: provider.name().to_owned(),
            model: model.clone(),
            effort: params.effort.clone(),
            cwd: cwd.to_string_lossy().into_owned(),
            isolation: params.isolation.clone(),
        };
        let identity = self.identity.clone();
        let net_owned = network.to_owned();
        let (detail, inserted) = self
            .store
            .call("ticket.append_created_if_absent", move |s| {
                s.append_ticket_created_if_absent(&identity, &net_owned, body, &fingerprint)
            })
            .await?;
        let Some(created) = inserted else {
            return Ok(detail);
        };
        let now = now_ms();
        let tid_run = ticket_id.clone();
        self.store
            .call("ticket_run.start", move |s| {
                s.upsert_ticket_run(&TicketRun {
                    ticket_id: tid_run,
                    state: "running".into(),
                    pid: None,
                    started_at_ms: now,
                    updated_at_ms: now,
                    finished_at_ms: None,
                    log_bytes: 0,
                    error: None,
                })
            })
            .await
            .context(vibeface_protocol::OutcomeUnknown(
                "ticket recorded; verify execution status".into(),
            ))?;

        let (cancel_tx, cancel_rx) = watch::channel(false);
        {
            let mut active = self.active_tickets.lock().expect("active_tickets");
            // Admitted just before shutdown began: settle as cancelled without starting.
            if *self.ticket_drain.stopping.borrow() {
                cancel_tx.send_replace(true);
            }
            active.insert(ticket_id.clone(), cancel_tx);
        }

        let node = self.clone();
        let net_bg = network.to_owned();
        let tid_bg = ticket_id.clone();
        let prompt_bg = params.prompt;
        let effort_bg = params.effort;
        let secrets: Vec<String> = env.values().cloned().collect();
        tokio::spawn(async move {
            let log_ctx = TicketLogContext {
                data_dir: node.data_dir.clone(),
                ticket_id: tid_bg.clone(),
                secrets: secrets.clone(),
            };
            let run = run_provider_oneshot(RunnerRequest {
                provider,
                bin,
                env,
                cwd,
                model,
                effort: effort_bg,
                prompt: prompt_bg,
                log_ctx: Some(log_ctx),
                cancel: cancel_rx,
                is_chat: false,
            });
            let outcome = std::panic::AssertUnwindSafe(run)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("ticket runner stopped unexpectedly")));

            let finished_at_ms = now_ms();
            let (run_state, body, run_err) = match outcome {
                Ok(res) if res.cancelled => {
                    let reason = node
                        .ticket_drain
                        .cancels
                        .lock()
                        .expect("ticket cancels")
                        .remove(&tid_bg)
                        .unwrap_or_else(|| SHUTDOWN_CANCELLED.into());
                    (
                        "cancelled",
                        EntryBody::TicketCancelled {
                            ticket_id: tid_bg.clone(),
                            cancelled_by: local_id.clone(),
                            reason: Some(reason.clone()),
                            cancelled_at_ms: finished_at_ms,
                        },
                        Some(reason),
                    )
                }
                Ok(res) if res.error.is_none() => (
                    "finished",
                    EntryBody::TicketFinished {
                        ticket_id: tid_bg.clone(),
                        outcome: TicketOutcome::Completed,
                        result_text: res.text,
                        failure_reason: None,
                        failure_kind: None,
                        finished_at_ms,
                    },
                    None,
                ),
                Ok(res) => (
                    "failed",
                    EntryBody::TicketFinished {
                        ticket_id: tid_bg.clone(),
                        outcome: TicketOutcome::Failed,
                        result_text: res.text,
                        failure_reason: res.error.clone(),
                        failure_kind: res.failure_kind,
                        finished_at_ms,
                    },
                    res.error,
                ),
                Err(err) => {
                    let msg = crate::logging::redact(&format!("{err:#}"), &secrets);
                    (
                        "failed",
                        EntryBody::TicketFinished {
                            ticket_id: tid_bg.clone(),
                            outcome: TicketOutcome::Failed,
                            result_text: String::new(),
                            failure_reason: Some(msg.clone()),
                            failure_kind: Some(FailureKind::Unknown),
                            finished_at_ms,
                        },
                        Some(msg),
                    )
                }
            };

            let log_bytes = crate::store::tickets::ticket_log_path(&node.data_dir, &tid_bg)
                .ok()
                .and_then(|p| std::fs::metadata(p).ok())
                .map_or(0, |m| m.len());
            let run_err = run_err.map(|mut reason| {
                truncate_text(&mut reason, MAX_TICKET_FAILURE_BYTES);
                reason
            });
            let tid_upd = tid_bg.clone();
            if let Err(error) = node
                .store
                .call("ticket_run.finish", move |s| {
                    s.upsert_ticket_run(&TicketRun {
                        ticket_id: tid_upd,
                        state: run_state.into(),
                        pid: None,
                        started_at_ms: now,
                        updated_at_ms: finished_at_ms,
                        finished_at_ms: Some(finished_at_ms),
                        log_bytes,
                        error: run_err,
                    })
                })
                .await
            {
                tracing::warn!(
                    event = "ticket.run_write_failed",
                    ticket_id = %tid_bg,
                    error = %format!("{error:#}"),
                    "could not record the local ticket run state"
                );
            }

            let seq = node.record_terminal(&net_bg, fit_terminal_body(body)).await;
            {
                let mut active = node.active_tickets.lock().expect("active_tickets");
                active.remove(&tid_bg);
                node.ticket_drain
                    .cancels
                    .lock()
                    .expect("ticket cancels")
                    .remove(&tid_bg);
            }
            drop(work);
            drop(inflight);
            if let Some(seq) = seq {
                node.announce_ticket_have(&net_bg, &local_id, seq);
            }
        });

        self.announce_ticket_have(network, &created.entry.author, created.entry.seq);
        let net_get = network.to_owned();
        let tid_get = ticket_id;
        self.store
            .read("ticket.get", move |s| s.ticket_get(&net_get, &tid_get))
            .await
            .and_then(|ticket| ticket.context("created ticket missing"))
            .context(vibeface_protocol::OutcomeUnknown(
                "ticket recorded; verify execution status".into(),
            ))
    }

    /// Refuses new tickets, cancels running ones and waits up to `limit` for their terminal
    /// records. Anything left open is settled as interrupted on the next start.
    pub(super) async fn drain_tickets(&self, limit: Duration) {
        {
            let active = self.active_tickets.lock().expect("active_tickets");
            self.ticket_drain.stopping.send_replace(true);
            for tx in active.values() {
                let _ = tx.send(true);
            }
        }
        if tokio::time::timeout(limit, self.ticket_drain.inflight.write())
            .await
            .is_err()
        {
            tracing::warn!(
                event = "ticket.drain_timeout",
                timeout_ms = limit.as_millis() as u64,
                "tickets did not settle before shutdown; they will be marked interrupted on restart"
            );
        }
    }

    /// Retries only the terminal record, never the execution, until it is stored or the
    /// Node shuts down. Returns the sequence number to announce.
    async fn record_terminal(&self, network: &str, body: EntryBody) -> Option<u64> {
        let ticket_id = body.subject_id().to_owned();
        let mut backoff = TERMINAL_RETRY_INITIAL;
        let mut retry = false;
        loop {
            let identity = self.identity.clone();
            let net = network.to_owned();
            let attempt = body.clone();
            let written = self
                .store
                .call("ticket.append_terminal", move |s| {
                    if retry {
                        // Reconcile first: an earlier attempt or a cancellation may have settled it.
                        let settled = s
                            .ticket_get(&net, attempt.subject_id())?
                            .is_some_and(|ticket| ticket.state.is_terminal());
                        if settled {
                            let heads = s.ticket_heads(&net)?;
                            return Ok(heads.get(&identity.device_id()?).map(|(seq, _)| *seq));
                        }
                    }
                    let entry = s.append_entry(&identity, &net, attempt)?;
                    Ok(Some(entry.entry.seq))
                })
                .await;
            match written {
                Ok(seq) => return seq,
                Err(error) => tracing::error!(
                    event = "ticket.terminal_write_failed",
                    ticket_id = %ticket_id,
                    error = %format!("{error:#}"),
                    retry_ms = backoff.as_millis() as u64,
                    "could not record the ticket outcome"
                ),
            }
            tokio::select! {
                biased;
                () = self.ticket_drain.stopped() => return None,
                () = tokio::time::sleep(backoff) => {}
            }
            retry = true;
            backoff = (backoff * 2).min(TERMINAL_RETRY_MAX);
        }
    }

    // Only the caller's wait is bounded. The signed pull owns any membership updates
    // and must publish their effects even if the client disconnects after confirmation.
    pub(super) async fn sync_ticket_receipt(self: &Arc<Self>, network: &str, target: &str) {
        let (done, wait) = tokio::sync::oneshot::channel();
        let node = self.clone();
        let net = network.to_owned();
        let peer = target.to_owned();
        let started = self.spawn_background(async move {
            if !matches!(node.sync_peer_events(&net, &peer).await, Ok(true)) {
                node.wake_sync(&peer);
            }
            let _ = done.send(());
        });
        if started.is_err() {
            self.wake_sync(target);
            return;
        }
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), wait).await;
    }

    /// A bounded, possibly lagging list cannot prove that the target never accepted a write.
    pub(super) async fn ticket_receipt(
        self: &Arc<Self>,
        network: &str,
        target: &str,
        reference: &str,
    ) -> Result<Option<TicketSummary>> {
        vibeface_protocol::validate_id(reference).map_err(anyhow::Error::msg)?;
        self.membership_state().await?.project()?.node(target)?;
        let id = ticket_id_for(target, reference);
        let net = network.to_owned();
        let lookup = id.clone();
        let known = self
            .store
            .read("ticket.receipt", move |s| s.ticket_get(&net, &lookup))
            .await?;
        if known.is_some() || target == self.identity.device_id()? {
            return Ok(known.map(Into::into));
        }
        let mut payload = json!({"type": "ticket_received", "call_ref": reference});
        let reply = self
            .peer_rpc_readonly(network, target, &mut payload)
            .await?;
        let receipt: Option<TicketSummary> = serde_json::from_value(
            reply
                .get("ticket")
                .cloned()
                .context("missing ticket receipt")?,
        )?;
        if let Some(ticket) = &receipt {
            ensure!(
                ticket.ticket_id == id
                    && ticket.target_node == target
                    && ticket.call_ref == reference,
                "unexpected ticket receipt"
            );
            self.sync_ticket_receipt(network, target).await;
        }
        Ok(receipt)
    }

    pub(crate) async fn ticket_list(
        &self,
        network: &str,
        state: Option<TicketState>,
        target_node: Option<String>,
        limit: usize,
    ) -> Result<Vec<TicketSummary>> {
        let net_owned = network.to_owned();
        self.store
            .read("ticket.list", move |s| {
                s.ticket_list(&net_owned, state, target_node.as_deref(), limit)
            })
            .await
    }

    pub(crate) async fn ticket_get(&self, network: &str, ticket_id: &str) -> Result<TicketDetail> {
        validate_ticket_id(ticket_id).map_err(anyhow::Error::msg)?;
        let net_owned = network.to_owned();
        let tid = ticket_id.to_owned();
        self.store
            .read("ticket.get", move |s| s.ticket_get(&net_owned, &tid))
            .await?
            .context("ticket not found")
    }

    pub(crate) async fn ticket_cancel(
        self: &Arc<Self>,
        network: &str,
        cancelled_by: &str,
        ticket_id: &str,
        reason: Option<String>,
    ) -> Result<TicketDetail> {
        let detail = self.ticket_get(network, ticket_id).await?;
        if detail.state.is_terminal() {
            return Ok(detail);
        }
        let local_id = self.identity.device_id()?;
        if detail.target_node == local_id {
            self.cancel_local_ticket(network, cancelled_by, ticket_id, reason)
                .await
        } else {
            let mut payload = json!({
                "type": "ticket_cancel",
                "ticket_id": ticket_id,
                "cancelled_by": cancelled_by,
                "reason": reason,
            });
            let reply = self
                .peer_rpc_write_safe(network, &detail.target_node, &mut payload)
                .await?;
            ticket_write_reply(reply, &detail.target_node, ticket_id, &detail.call_ref)
        }
    }

    pub(crate) async fn cancel_local_ticket(
        self: &Arc<Self>,
        network: &str,
        cancelled_by: &str,
        ticket_id: &str,
        reason: Option<String>,
    ) -> Result<TicketDetail> {
        let reason = reason
            .filter(|reason| !reason.trim().is_empty())
            .unwrap_or_else(|| USER_CANCELLED.into());
        if let Some(tx) = self
            .active_tickets
            .lock()
            .expect("active_tickets")
            .get(ticket_id)
        {
            // The first cancellation, by a user or by shutdown, decides the recorded cause.
            if !*tx.borrow() {
                self.ticket_drain
                    .cancels
                    .lock()
                    .expect("ticket cancels")
                    .insert(ticket_id.to_owned(), reason);
                let _ = tx.send(true);
            }
        } else {
            let body = EntryBody::TicketCancelled {
                ticket_id: ticket_id.to_owned(),
                cancelled_by: cancelled_by.to_owned(),
                reason: Some(reason),
                cancelled_at_ms: now_ms(),
            };
            let id = self.identity.clone();
            let net_owned = network.to_owned();
            let entry = self
                .store
                .call("ticket.append_cancelled", move |s| {
                    s.append_entry(&id, &net_owned, body)
                })
                .await?;
            self.announce_ticket_have(network, &entry.entry.author, entry.entry.seq);
        }
        self.ticket_get(network, ticket_id)
            .await
            .context(vibeface_protocol::OutcomeUnknown(
                "cancellation requested; verify ticket status".into(),
            ))
    }

    pub(crate) async fn ticket_logs(
        &self,
        network: &str,
        ticket_id: &str,
        offset: Option<u64>,
        limit: Option<usize>,
        tail: bool,
    ) -> Result<TicketLogsResponse> {
        let detail = self.ticket_get(network, ticket_id).await?;
        let local_id = self.identity.device_id()?;
        if detail.target_node == local_id {
            let dir = self.data_dir.clone();
            let tid = detail.ticket_id.clone();
            let target = detail.target_node.clone();
            tokio::task::spawn_blocking(move || {
                read_ticket_log_lines(&dir, &tid, &target, offset, limit, tail)
            })
            .await?
        } else {
            let mut payload = json!({
                "type": "ticket_logs",
                "ticket_id": ticket_id,
                "offset": offset,
                "limit": limit,
                "tail": tail,
            });
            let reply = self
                .peer_rpc_readonly(network, &detail.target_node, &mut payload)
                .await?;
            Ok(serde_json::from_value(reply)?)
        }
    }

    pub(crate) async fn node_chat(
        &self,
        network: &str,
        req: NodeChatRequest,
    ) -> Result<NodeChatResponse> {
        ensure!(
            !req.messages.is_empty() && req.messages.len() <= MAX_CHAT_MESSAGES,
            "messages must contain 1 to {MAX_CHAT_MESSAGES} entries"
        );
        let local_id = self.identity.device_id()?;
        let target = req.target_node.clone().unwrap_or_else(|| local_id.clone());
        if target == local_id {
            self.run_local_stateless_chat(network, req).await
        } else {
            let mut payload = json!({
                "type": "node_chat",
                "request": req,
            });
            let reply = self
                .peer_rpc_readonly(network, &target, &mut payload)
                .await?;
            Ok(serde_json::from_value(reply)?)
        }
    }

    pub(crate) async fn run_local_stateless_chat(
        &self,
        network: &str,
        req: NodeChatRequest,
    ) -> Result<NodeChatResponse> {
        if let Some(raw) = req.cwd.as_deref().filter(|s| !s.trim().is_empty()) {
            validate_root_cwd(self, raw)?;
        } else {
            ensure!(
                self.settings_snapshot()
                    .roots
                    .iter()
                    .any(|root| root.is_dir()),
                "no allowed workspace root configured on this Node"
            );
        }

        self.infer_chat(network, req).await
    }

    pub(super) async fn infer_chat(
        &self,
        network: &str,
        req: NodeChatRequest,
    ) -> Result<NodeChatResponse> {
        ensure!(
            !req.messages.is_empty() && req.messages.len() <= MAX_CHAT_MESSAGES,
            "invalid message count"
        );
        let local_id = self.identity.device_id()?;
        let (provider, bin, default_model, env) =
            resolve_execution_provider(self, req.agent.as_deref())?;
        let model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
            .or(default_model);
        if let Some(model) = &model {
            validate_model(model)?;
        }
        let mut prompt = String::new();
        if let Some(sys) = req
            .system_prompt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            prompt.push_str("[System]\n");
            prompt.push_str(sys.trim());
            prompt.push_str("\n\n");
        }
        if req.include_recent_tickets {
            let recent = self.ticket_list(network, None, None, 20).await?;
            if !recent.is_empty() {
                prompt.push_str("[Recent Tickets]\n");
                for t in recent {
                    prompt.push_str(&format!(
                        "- {} [{}] ({}, {}): {}\n",
                        t.ticket_id,
                        t.state.as_str(),
                        t.agent,
                        t.outcome.map(TicketOutcome::as_str).unwrap_or("-"),
                        t.title
                    ));
                }
                prompt.push('\n');
            }
        }
        for msg in &req.messages {
            prompt.push_str(&format_chat_message(msg));
        }
        ensure!(
            prompt.len() <= MAX_TICKET_PROMPT_BYTES,
            "node_chat prompt exceeds maximum size"
        );

        let scratch = ChatDirectory::new()?;
        let (_tx, rx) = watch::channel(false);
        let res = run_provider_oneshot(RunnerRequest {
            provider,
            bin,
            env,
            cwd: scratch.0.clone(),
            model: model.clone(),
            effort: None,
            prompt,
            log_ctx: None,
            cancel: rx,
            is_chat: true,
        })
        .await?;
        if let Some(err) = res.error {
            use vibeface_bridge::failure::ExecFailure;
            if res.cancelled || !res.text.is_empty() {
                bail!(err);
            }
            let failure = ExecFailure::new(chat_failure_kind(res.failure_kind, &err), err);
            return Err(failure.into());
        }
        Ok(NodeChatResponse {
            text: res.text,
            agent: provider.name().to_owned(),
            model,
            target_node: local_id,
        })
    }

    /// Tells local clients now and other members in the background, so an unreachable member
    /// never delays the reply to a recorded write. `have` is only a hint: members that miss
    /// it catch up through ordinary sync.
    pub(super) fn announce_ticket_have(self: &Arc<Self>, network: &str, author: &str, seq: u64) {
        self.publish_reread(network);
        let node = self.clone();
        let (network, author) = (network.to_owned(), author.to_owned());
        let _ = self.spawn_background(async move {
            node.notify_ticket_have(&network, &author, seq).await;
        });
    }

    pub(super) async fn notify_ticket_have(&self, network: &str, author: &str, seq: u64) {
        let Ok(peers) = self.member_peers().await else {
            return;
        };
        let have = json!({
            "type": "have",
            "network_id": network,
            "author": author,
            "seq": seq,
        });
        let have = &have;
        futures_util::future::join_all(peers.1.iter().map(|peer| async move {
            let sent = self
                .peer_transport_request(
                    peer,
                    net::SYNC,
                    have,
                    std::time::Duration::from_secs(5),
                    std::convert::identity,
                )
                .await;
            self.note_peer_answer(network, peer, &sent);
        }))
        .await;
    }

    /// Names a target that could not be reached before anything was sent. Refusals from the
    /// target and unknown outcomes pass through unchanged.
    pub(super) fn explain_unreachable(
        &self,
        network: &str,
        target: &str,
        error: anyhow::Error,
    ) -> anyhow::Error {
        if error.is::<vibeface_protocol::OutcomeUnknown>() || !net::Unanswered::is(&error) {
            return error;
        }
        tracing::debug!(event = "ticket.target_unreachable", error = %format!("{error:#}"));
        self.note_peer_reachability(network, target, false);
        anyhow::anyhow!(TARGET_UNREACHABLE)
    }

    pub(super) async fn peer_rpc_readonly(
        &self,
        network: &str,
        target: &str,
        payload: &mut Value,
    ) -> Result<Value> {
        self.membership_state().await?.project()?.node(target)?;
        payload["network_id"] = json!(network);
        let (reply, _) = self
            .peer_transport_request(
                target,
                net::RPC,
                payload,
                std::time::Duration::from_secs(30),
                std::convert::identity,
            )
            .await?;
        Ok(reply)
    }

    async fn peer_rpc_write_safe(
        &self,
        network: &str,
        target: &str,
        payload: &mut Value,
    ) -> Result<Value> {
        self.membership_state().await?.project()?.node(target)?;
        payload["network_id"] = json!(network);
        let (reply, _) = self
            .peer_transport_request(
                target,
                net::RPC,
                payload,
                std::time::Duration::from_secs(30),
                |err| {
                    err.context(vibeface_protocol::OutcomeUnknown(
                        "remote write outcome unknown; query ticket_get before retrying".into(),
                    ))
                },
            )
            .await?;
        Ok(reply)
    }
}

fn format_chat_message(msg: &ChatMessage) -> String {
    format!("[{}]\n{}\n\n", msg.role, msg.content)
}

#[cfg(all(test, unix))]
mod lifecycle_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{self, Config};
    use crate::crypto::LocalIdentity;
    use crate::store::tickets::append_ticket_log_line;
    use std::path::Path;

    #[test]
    fn bot_refusal_requires_a_definite_outcome() {
        use FailureKind::*;
        for detail in [
            "connection reset after send; quota remaining",
            "timeout: model_not_found",
            "ENOENT",
            "not logged in after sending",
        ] {
            assert_eq!(chat_failure_kind(Some(Unknown), detail), Unknown);
        }
        assert_eq!(
            chat_failure_kind(Some(TimedOut), "model_not_found"),
            TimedOut
        );
        assert_eq!(chat_failure_kind(Some(Unknown), "model_not_found"), NoModel);
        assert_eq!(chat_failure_kind(None, "invalid_api_key"), AuthFailed);
        assert_eq!(chat_failure_kind(None, "insufficient_quota"), Quota);
    }

    #[test]
    fn invalid_ticket_write_receipt_is_not_an_execution_refusal() {
        let err = ticket_write_reply(json!({}), "node", "ticket", "ref").unwrap_err();
        assert!(err.is::<vibeface_protocol::OutcomeUnknown>());
    }

    pub(super) fn init_test_node(dir: &Path, cfg: &Config) -> Result<LocalIdentity> {
        config::private_dir(dir)?;
        let id = LocalIdentity::generate();
        let bytes = zeroize::Zeroizing::new(serde_json::to_vec_pretty(&id)?);
        vibeface_bridge::platform::privatefs::write_atomic(&dir.join("identity.json"), &bytes)?;
        cfg.save(dir)?;
        vibeface_bridge::platform::privatefs::write_atomic(
            &dir.join("data-epoch.json"),
            &serde_json::to_vec(&json!({ "data_epoch": config::DATA_EPOCH }))?,
        )?;
        Ok(id)
    }

    #[tokio::test]
    async fn node_settings_and_configure_provider_never_leak_secret_env_values() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vf-settings-secret-{}", uuid::Uuid::new_v4()));
        let ws = dir.join("workspace");
        std::fs::create_dir_all(&ws)?;
        let mut cfg = Config::local("127.0.0.1:0".parse()?, vec![ws], false);
        cfg.web_enabled = false;
        let id = init_test_node(&dir, &cfg)?;
        let node = Arc::new(Runtime::open(&dir).await?);

        let secret = "sk-synthetic-super-secret-value-999";
        let change: crate::runtime::settings::ProviderChange = serde_json::from_value(json!({
            "provider": "codex",
            "execution": true,
            "env": {
                "OPENAI_API_KEY": secret
            }
        }))?;
        let res = node
            .configure_provider(change, &id.device_id()?, None)
            .await?;
        let dumped = serde_json::to_string(&res)?;
        assert!(
            !dumped.contains(secret),
            "secret leaked in configure_provider response"
        );

        let read = node.node_settings().await?;
        let read_dumped = serde_json::to_string(&read)?;
        assert!(
            !read_dumped.contains(secret),
            "secret leaked in node_settings response"
        );

        // The Bot projections share the existing signed journal.
        assert_eq!(crate::config::DATA_EPOCH, 1);
        let tables: Vec<String> = node
            .store
            .read("check_tables", |s| {
                let mut stmt = s.connection.prepare(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await?;
        assert!(
            tables.contains(&"ticket_log".into())
                && tables.contains(&"tickets".into())
                && tables.contains(&"ticket_runs".into())
                && tables.contains(&"ticket_heads".into())
                && tables.contains(&"bot_profiles".into())
                && tables.contains(&"bot_turns".into())
                && !tables.contains(&"events".into())
                && !tables.contains(&"pending_events".into())
                && !tables.contains(&"conversations".into()),
            "unexpected schema tables: {tables:?}"
        );

        // Verify local ticket JSONL redacts secret values and stays mode 0600 on unix.
        let tid = format!("tkt-{}", "a".repeat(64));
        append_ticket_log_line(
            &dir,
            &tid,
            "stdout",
            &format!("token={secret}"),
            &[secret.into()],
        )?;
        let read_logs = read_ticket_log_lines(&dir, &tid, &id.device_id()?, None, None, true)?;
        let log_json = serde_json::to_string(&read_logs)?;
        assert!(!log_json.contains(secret), "secret leaked in ticket_logs");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(crate::store::tickets::ticket_log_path(&dir, &tid)?)?;
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }

        node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn project_aliases_do_not_authorize_a_different_directory() {
        use std::path::Path;
        assert!(!reviewed_directory(
            Path::new("/root/project-b"),
            "/root/project-a"
        ));
        #[cfg(windows)]
        assert!(reviewed_directory(
            Path::new(r"\\?\C:\work\repo"),
            r"C:\work\repo"
        ));
        #[cfg(target_os = "macos")]
        assert!(reviewed_directory(
            Path::new("/private/tmp/repo"),
            "/tmp/repo"
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn interrupted_bot_handoff_only_runs_once_after_explicit_continuation() -> Result<()> {
        use crate::model::bots::*;
        use std::os::unix::fs::PermissionsExt;
        use vibeface_protocol::bots::{BotDecideRequest, BotDecision, BotThread, ProposalState};

        let dir = std::env::temp_dir().join(format!("vf-handoff-{}", uuid::Uuid::new_v4()));
        let ws = dir.join("project");
        std::fs::create_dir_all(&ws)?;
        let fake = dir.join("controlled-agent");
        std::fs::write(
            &fake,
            r#"#!/bin/sh
cat >/dev/null
case "$*" in
  *--ephemeral*) echo '{"type":"item.completed","item":{"type":"agent_message","text":"{\"reply\":\"Review\",\"tickets\":[{\"title\":\"Build\",\"prompt\":\"build\"}]}"}}'; exit 0 ;;
esac
echo started >> attempts
echo '{"type":"item.completed","item":{"type":"agent_message","text":"compiled"}}'
"#,
        )?;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700))?;
        let mut cfg = Config::local("127.0.0.1:0".parse()?, vec![ws.clone()], false);
        cfg.bins.insert(Provider::Codex, fake);
        cfg.providers.execution.insert(Provider::Codex);
        let identity = init_test_node(&dir, &cfg)?;
        let id = identity.device_id()?;
        let net = identity.sign_network_fixture(1, vec![id.clone()])?;
        let network = net.genesis.network_id.clone();
        let node = Arc::new(Runtime::open(&dir).await?);
        node.install_membership(net).await?;
        let bot = node
            .bot_rpc(
                &network,
                "bot_create",
                json!({
                    "name":"Builder", "call_ref":"new", "cwd":ws, "target_node":id
                }),
            )
            .await?;
        let bot_id = bot["bot_id"].as_str().unwrap().to_owned();
        let read = || async {
            let result = node
                .bot_rpc(&network, "bot_get", json!({"bot_id":bot_id}))
                .await?;
            Ok::<BotThread, anyhow::Error>(serde_json::from_value(result)?)
        };
        node.bot_rpc(
            &network,
            "bot_send",
            json!({
                "bot_id":bot_id, "intent":"ticket", "content":"build", "call_ref":"draft"
            }),
        )
        .await?;
        let proposal = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let thread = read().await?;
                if let Some(proposal) = thread.messages.into_iter().flat_map(|m| m.proposals).next()
                {
                    break Ok::<_, anyhow::Error>(proposal);
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await??;
        let request = BotDecideRequest {
            bot_id: bot_id.clone(),
            proposal_id: proposal.proposal_id.clone(),
            decision: BotDecision::Dispatch,
            call_ref: "confirmed".into(),
            draft: Some(proposal.draft),
        };
        let expected = ticket_id_for(&id, &dispatch_ref(&proposal.proposal_id));
        let args = serde_json::to_value(&request)?;
        let net = network.clone();
        // Simulate interruption after committing the decision but before contacting the target.
        node.store
            .call("fixture.claim", move |s| {
                s.append_bot(&identity, &net, BotRecord::Decision { request })
            })
            .await?;
        let initial = read().await?;
        let card = &initial.messages[1].proposals[0];
        assert_eq!(card.state, ProposalState::Dispatching);
        assert_eq!(card.ticket_id.as_deref(), Some(expected.as_str()));
        assert!(!ws.join("attempts").exists());

        let (one, two) = tokio::join!(
            node.bot_rpc(&network, "bot_decide", args.clone()),
            node.bot_rpc(&network, "bot_decide", args.clone()),
        );
        one?;
        two?;
        let detail = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let ticket = node.ticket_get(&network, &expected).await?;
                if ticket.state.is_terminal() {
                    break Ok::<_, anyhow::Error>(ticket);
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await??;
        assert_eq!(detail.outcome, Some(TicketOutcome::Completed));
        node.bot_rpc(&network, "bot_decide", args).await?;
        assert_eq!(std::fs::read_to_string(ws.join("attempts"))?, "started\n");
        assert_eq!(
            read().await?.messages[1].proposals[0].state,
            ProposalState::Linked
        );
        node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bot_import_turn_and_status_rpc_roundtrip_without_starting_model_or_ticket()
    -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        use vibeface_protocol::bots::{BotImportTurnResponse, BotRole, BotThread};

        let dir = std::env::temp_dir().join(format!("vf-bot-import-{}", uuid::Uuid::new_v4()));
        let ws = dir.join("project");
        std::fs::create_dir_all(&ws)?;
        let fake = dir.join("controlled-agent");
        std::fs::write(
            &fake,
            r#"#!/bin/sh
cat >/dev/null
echo started >> "$(dirname "$0")/attempts"
echo '{"type":"item.completed","item":{"type":"agent_message","text":"unexpected"}}'
"#,
        )?;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700))?;
        let mut cfg = Config::local("127.0.0.1:0".parse()?, vec![ws.clone()], false);
        cfg.bins.insert(Provider::Codex, fake);
        cfg.providers.execution.insert(Provider::Codex);
        let identity = init_test_node(&dir, &cfg)?;
        let id = identity.device_id()?;
        let net = identity.sign_network_fixture(1, vec![id.clone()])?;
        let network = net.genesis.network_id.clone();
        let node = Arc::new(Runtime::open(&dir).await?);
        node.install_membership(net).await?;
        let bot = node
            .bot_rpc(
                &network,
                "bot_create",
                json!({
                    "name": "DirectBot", "call_ref": "create-direct", "cwd": ws, "target_node": id
                }),
            )
            .await?;
        let bot_id = bot["bot_id"].as_str().unwrap().to_owned();

        let payload = json!({
            "bot_id": bot_id,
            "call_ref": "phone-turn-1",
            "content": "Summarize status",
            "reply": "All checks are green."
        });

        // Unknown fields must be rejected.
        assert!(
            node.bot_rpc(
                &network,
                "bot_import_turn",
                json!({
                    "bot_id": bot_id,
                    "call_ref": "phone-turn-1",
                    "content": "Summarize status",
                    "reply": "All checks are green.",
                    "proposals": []
                }),
            )
            .await
            .is_err()
        );

        // Status before import returns stored=false.
        let before: BotImportTurnResponse = serde_json::from_value(
            node.bot_rpc(&network, "bot_import_status", payload.clone())
                .await?,
        )?;
        assert_eq!(
            before,
            BotImportTurnResponse {
                bot_id: bot_id.clone(),
                call_ref: "phone-turn-1".into(),
                stored: false,
            }
        );

        // Import persists the completed turn and returns stored=true.
        let imported = node
            .bot_rpc(&network, "bot_import_turn", payload.clone())
            .await?;
        assert_eq!(
            imported,
            json!({
                "bot_id": bot_id,
                "call_ref": "phone-turn-1",
                "stored": true
            })
        );

        // Status after import returns stored=true.
        let after = node
            .bot_rpc(&network, "bot_import_status", payload.clone())
            .await?;
        assert_eq!(after, imported);

        // Duplicate retry with identical payload succeeds idempotently.
        let retry = node
            .bot_rpc(&network, "bot_import_turn", payload.clone())
            .await?;
        assert_eq!(retry, imported);

        // Conflicting payload with same call_ref is rejected by both RPCs.
        let conflict = json!({
            "bot_id": bot_id,
            "call_ref": "phone-turn-1",
            "content": "Summarize status",
            "reply": "Tampered reply."
        });
        assert!(
            node.bot_rpc(&network, "bot_import_turn", conflict.clone())
                .await
                .is_err()
        );
        assert!(
            node.bot_rpc(&network, "bot_import_status", conflict)
                .await
                .is_err()
        );

        // Ordinary history shows the imported user+assistant exchange with no proposals or pending turn.
        let thread: BotThread = serde_json::from_value(
            node.bot_rpc(&network, "bot_get", json!({ "bot_id": bot_id }))
                .await?,
        )?;
        assert!(thread.pending.is_none());
        assert_eq!(thread.messages.len(), 2);
        assert_eq!(thread.messages[0].role, BotRole::User);
        assert_eq!(thread.messages[0].content, "Summarize status");
        assert_eq!(thread.messages[0].call_ref.as_deref(), Some("phone-turn-1"));
        assert_eq!(thread.messages[1].role, BotRole::Assistant);
        assert_eq!(thread.messages[1].content, "All checks are green.");
        assert!(thread.messages[1].proposals.is_empty());

        // No model, tool, or ticket execution was ever started.
        assert!(!dir.join("attempts").exists());
        assert!(node.ticket_list(&network, None, None, 10).await?.is_empty());

        node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }

    #[tokio::test]
    async fn stateless_node_chat_writes_zero_sqlite_rows_or_ticket_logs() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vf-stateless-chat-{}", uuid::Uuid::new_v4()));
        let ws = dir.join("workspace");
        std::fs::create_dir_all(&ws)?;
        let mut cfg = Config::local("127.0.0.1:0".parse()?, vec![ws], false);
        cfg.web_enabled = false;
        let _id = init_test_node(&dir, &cfg)?;
        let node = Arc::new(Runtime::open(&dir).await?);

        let req = NodeChatRequest {
            target_node: None,
            agent: Some("nonexistent-provider".into()),
            model: None,
            cwd: None,
            system_prompt: None,
            include_recent_tickets: false,
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hello stateless".into(),
            }],
        };
        let _ = node.run_local_stateless_chat("net-test", req).await;

        let (log_count, ticket_count, run_count): (i64, i64, i64) = node
            .store
            .read("chat_zero_rows", |s| {
                let l: i64 =
                    s.connection
                        .query_row("SELECT count(*) FROM ticket_log", [], |r| r.get(0))?;
                let t: i64 = s
                    .connection
                    .query_row("SELECT count(*) FROM tickets", [], |r| r.get(0))?;
                let r: i64 =
                    s.connection
                        .query_row("SELECT count(*) FROM ticket_runs", [], |r| r.get(0))?;
                Ok((l, t, r))
            })
            .await?;
        assert_eq!((log_count, ticket_count, run_count), (0, 0, 0));
        assert!(!dir.join("ticket-logs").exists());

        node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }

    #[tokio::test]
    async fn node_chat_rejects_missing_roots_and_oversized_prompt() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vf-chat-bounds-{}", uuid::Uuid::new_v4()));
        let mut cfg = Config::local("127.0.0.1:0".parse()?, vec![], false);
        cfg.web_enabled = false;
        let _id = init_test_node(&dir, &cfg)?;
        let node = Arc::new(Runtime::open(&dir).await?);

        let no_root_req = NodeChatRequest {
            target_node: None,
            agent: Some("codex".into()),
            model: None,
            cwd: None,
            system_prompt: None,
            include_recent_tickets: false,
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            }],
        };
        assert!(
            node.run_local_stateless_chat("net-test", no_root_req)
                .await
                .is_err()
        );

        let ws = dir.join("workspace");
        std::fs::create_dir_all(&ws)?;
        let big_req = NodeChatRequest {
            target_node: None,
            agent: Some("codex".into()),
            model: None,
            cwd: Some(ws.to_string_lossy().into_owned()),
            system_prompt: None,
            include_recent_tickets: false,
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "x".repeat(MAX_TICKET_PROMPT_BYTES + 1),
            }],
        };
        assert!(
            node.run_local_stateless_chat("net-test", big_req)
                .await
                .is_err()
        );

        node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }
}
