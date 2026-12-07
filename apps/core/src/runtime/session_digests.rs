//! Runtime orchestration for rolling `SessionDigest` feeds:
//! - Managed work updates (`signal_work` across all providers)
//! - Real-time Codex App Server notifications
//! - OSC 7501 terminal status observations
//! - Incremental file scans of Codex `rollout-*.jsonl` and Claude Code session transcripts
//! - Lightweight read-only peer replication and WAL `CommittedDisplay` client reads.

use super::*;
use crate::{
    session_digest::{
        MAX_SYNC_DIGESTS, SessionDigest, SessionDigestStatus, SessionDigestUpdate,
        extract_claude_transcript_file_delta, extract_codex_rollout_file_delta, format_plan_steps,
        workspace_label_from_cwd,
    },
    triage::{AgentObservation, ProgramState, TerminalStatusReport, infer_provider},
    work::{WorkRecord, WorkState},
};
use rusqlite::{OptionalExtension as _, params};
use std::time::UNIX_EPOCH;

pub(super) const DIGEST_SCAN_EVERY: Duration = Duration::from_secs(30);
const DIGEST_SCAN_WINDOW_MS: i64 = 24 * 3600 * 1000;
const MAX_CLAUDE_FILES_PER_SCAN: usize = 32;
const PEER_DIGEST_TIMEOUT: Duration = Duration::from_secs(5);

fn file_modified_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_millis() as i64)
}

fn collect_recent_files(
    root: &Path,
    since_ms: i64,
    limit: usize,
    predicate: impl Fn(&str) -> bool + Copy,
) -> Vec<(i64, PathBuf)> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if !meta.is_file() || meta.len() == 0 {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !predicate(name) {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_millis() as i64);
            if mtime >= since_ms {
                found.push((mtime, path));
            }
        }
    }
    found.sort_by_key(|left| std::cmp::Reverse(left.0));
    found.truncate(limit);
    found
}

fn claude_projects_roots(node: &Runtime) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(configured) = node
        .providers()
        .launch_env(Provider::Claude)
        .get("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
    {
        let configured_projects = PathBuf::from(configured).join("projects");
        if configured_projects.is_dir() {
            dirs.push(configured_projects);
        }
    }
    // Outside unit tests, discover the user's host Claude CLI projects directory.
    if !cfg!(test) {
        let host = crate::discovery::Host::current();
        if let Some(base) = host
            .claude_config
            .or_else(|| host.home.map(|home| home.join(".claude")))
        {
            let host_projects = base.join("projects");
            if host_projects.is_dir() && !dirs.contains(&host_projects) {
                dirs.push(host_projects);
            }
        }
    }
    dirs
}

impl Runtime {
    pub(super) async fn record_session_digest_local(
        &self,
        network: &str,
        update: SessionDigestUpdate,
    ) -> Result<Option<(SessionDigest, bool)>> {
        if update.session_id.is_empty() || update.node.is_empty() {
            return Ok(None);
        }
        let call_network = network.to_owned();
        let (digest, changed) = self
            .store
            .call("session_digests.upsert", move |store| {
                store.upsert_session_digest(&call_network, update)
            })
            .await?;
        if changed {
            self.publish_notice(
                network,
                json!({
                    "type": "session_digest",
                    "conversation_id": digest.conversation_id,
                    "digest": &digest,
                }),
            );
        }
        Ok(Some((digest, changed)))
    }

    /// Persists an incremental digest update and, if substantive fields changed, pushes a
    /// lightweight notice to connected clients and replicates the read-only snapshot to peers.
    pub(super) async fn record_session_digest(
        self: &Arc<Self>,
        network: &str,
        update: SessionDigestUpdate,
    ) -> Result<Option<SessionDigest>> {
        let Some((digest, changed)) = self.record_session_digest_local(network, update).await?
        else {
            return Ok(None);
        };
        if changed {
            let node = self.clone();
            let push_network = network.to_owned();
            let push_digest = digest.clone();
            let _ = self.background_tasks.spawn(async move {
                node.broadcast_session_digests(&push_network, vec![push_digest])
                    .await;
            });
        }
        Ok(Some(digest))
    }

    /// Maps managed `WorkRecord` state transitions into a `SessionDigest` update.
    pub(super) async fn record_work_digest(self: &Arc<Self>, network: &str, record: &WorkRecord) {
        let WorkKind::Agent(provider) = record.kind else {
            return;
        };
        let Ok(local_node) = self.identity.device_id() else {
            return;
        };
        let session_id = record
            .state
            .thread()
            .filter(|id| !id.is_empty())
            .unwrap_or(&record.work_id)
            .to_owned();
        let (title, cwd) = {
            let query_network = network.to_owned();
            let query_work = record.work_id.clone();
            self.store
                .read("session_digests.work_meta", move |store| {
                    let row = store
                        .connection
                        .query_row(
                            "SELECT json_extract(dispatch,'$.title'), json_extract(dispatch,'$.cwd')
                             FROM works WHERE network_id=? AND work_id=?",
                            params![query_network, query_work],
                            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
                        )
                        .optional()?;
                    Ok(row.unwrap_or((None, None)))
                })
                .await
                .unwrap_or((None, None))
        };
        let roots = self.settings_snapshot().roots;
        let workspace_label = cwd
            .as_deref()
            .map(|dir| workspace_label_from_cwd(dir, &roots))
            .filter(|label| !label.is_empty());

        let (status, blockers, clear_blockers) = match &record.state {
            WorkState::Accepted | WorkState::Starting { .. } | WorkState::Running { .. } => {
                (SessionDigestStatus::Running, None, true)
            }
            WorkState::Interrupting { .. } => (
                SessionDigestStatus::Blocked,
                Some("Stopping task".to_owned()),
                false,
            ),
            WorkState::Finished { outcome } => match outcome {
                WorkOutcome::Completed => (SessionDigestStatus::Completed, None, true),
                WorkOutcome::Interrupted => (
                    SessionDigestStatus::Idle,
                    Some("Task interrupted".to_owned()),
                    false,
                ),
                WorkOutcome::Failed | WorkOutcome::Rejected => (
                    SessionDigestStatus::Failed,
                    Some(
                        record
                            .text
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty())
                            .unwrap_or("Task failed")
                            .to_owned(),
                    ),
                    false,
                ),
                WorkOutcome::Unverified => (
                    SessionDigestStatus::Blocked,
                    Some("Result unverified; awaiting reconciliation".to_owned()),
                    false,
                ),
            },
            WorkState::Unverified { evidence, .. } => (
                SessionDigestStatus::Blocked,
                Some(if evidence.is_empty() {
                    "Result unverified; awaiting reconciliation".to_owned()
                } else {
                    evidence.clone()
                }),
                false,
            ),
        };

        let mut replace_progress = None;
        let mut append_progress = Vec::new();
        let mut phase = None;
        if !record.progress.trim().is_empty() {
            let lines: Vec<String> = record
                .progress
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect();
            if lines.iter().any(|line| {
                line.starts_with("✓ ") || line.starts_with("→ ") || line.starts_with("· ")
            }) {
                phase = lines
                    .iter()
                    .find(|line| line.starts_with("→ "))
                    .or_else(|| lines.last())
                    .cloned();
                replace_progress = Some(lines);
            } else if let Some(first) = lines.first() {
                phase = Some(first.clone());
                append_progress.push(first.clone());
            }
        }
        if matches!(status, SessionDigestStatus::Completed)
            && let Some(line) = record
                .text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
        {
            phase = Some(line.to_owned());
            append_progress.push(line.to_owned());
        }

        let update = SessionDigestUpdate {
            node: local_node,
            provider,
            session_id,
            conversation_id: Some(record.conversation.clone()),
            work_id: Some(record.work_id.clone()),
            status: Some(status),
            goal: title,
            phase,
            replace_progress,
            append_progress,
            blockers,
            clear_blockers,
            workspace_label,
            source_cursor: Some(format!("work:{}:{}", record.work_id, record.state.name())),
            updated_at_ms: now_ms(),
        };
        if let Err(error) = self.record_session_digest(network, update).await {
            tracing::debug!(%error, work_id = record.work_id, "work session digest was not stored");
        }
    }

    /// Captures real-time Codex App Server progress into `SessionDigest` without waiting for turn end.
    pub(super) fn record_app_server_digest(self: &Arc<Self>, event: &Value, cwd: &str) {
        let method = event["method"].as_str().unwrap_or_default();
        let params = &event["params"];
        let thread = params["threadId"]
            .as_str()
            .or_else(|| params["thread"]["id"].as_str())
            .unwrap_or_default()
            .to_owned();
        if thread.is_empty() {
            return;
        }
        let Ok(local_node) = self.identity.device_id() else {
            return;
        };
        let roots = self.settings_snapshot().roots;
        let workspace_label = (!cwd.is_empty()).then(|| workspace_label_from_cwd(cwd, &roots));

        let update = match method {
            "turn/started" => Some(SessionDigestUpdate {
                node: local_node,
                provider: Provider::Codex,
                session_id: thread,
                status: Some(SessionDigestStatus::Running),
                phase: Some("Working on turn".into()),
                clear_blockers: true,
                workspace_label,
                updated_at_ms: now_ms(),
                ..Default::default()
            }),
            "turn/plan/updated" => {
                let steps = params["plan"]
                    .as_array()
                    .map(|items| format_plan_steps(items))
                    .unwrap_or_default();
                let current_step = steps
                    .iter()
                    .find(|step| step.starts_with("→ "))
                    .or_else(|| steps.last())
                    .cloned();
                (!steps.is_empty()).then(|| SessionDigestUpdate {
                    node: local_node,
                    provider: Provider::Codex,
                    session_id: thread,
                    status: Some(SessionDigestStatus::Running),
                    phase: current_step,
                    replace_progress: Some(steps),
                    workspace_label,
                    updated_at_ms: now_ms(),
                    ..Default::default()
                })
            }
            "item/completed" if params["item"]["type"] == "userMessage" => {
                let text = params["item"]["text"].as_str().unwrap_or_default();
                (!text.trim().is_empty()).then(|| SessionDigestUpdate {
                    node: local_node,
                    provider: Provider::Codex,
                    session_id: thread,
                    status: Some(SessionDigestStatus::Running),
                    goal: Some(text.to_owned()),
                    clear_blockers: true,
                    workspace_label,
                    updated_at_ms: now_ms(),
                    ..Default::default()
                })
            }
            "item/completed" if params["item"]["type"] == "agentMessage" => {
                let line = params["item"]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or_default();
                (!line.is_empty()).then(|| SessionDigestUpdate {
                    node: local_node,
                    provider: Provider::Codex,
                    session_id: thread,
                    status: Some(SessionDigestStatus::Running),
                    phase: Some(line.to_owned()),
                    append_progress: vec![line.to_owned()],
                    workspace_label,
                    updated_at_ms: now_ms(),
                    ..Default::default()
                })
            }
            _ => None,
        };
        let Some(update) = update else {
            return;
        };
        let node = self.clone();
        let _ = self.background_tasks.spawn(async move {
            let Ok(network) = node.network_id().await else {
                return;
            };
            let _ = node.record_session_digest(&network, update).await;
        });
    }

    /// Maps an OSC 7501 terminal status report directly into a `SessionDigest` update.
    pub(super) async fn record_terminal_status_digest(
        self: &Arc<Self>,
        report: &TerminalStatusReport,
    ) {
        if report.session_id.is_empty() || report.test {
            return;
        }
        let Ok(network) = self.network_id().await else {
            return;
        };
        let Ok(local_node) = self.identity.device_id() else {
            return;
        };
        let provider: Provider = infer_provider(report.status.app.as_deref()).into();
        let roots = self.settings_snapshot().roots;
        let workspace_label =
            (!report.cwd.is_empty()).then(|| workspace_label_from_cwd(&report.cwd, &roots));

        let first_line = [report.status.title.as_deref(), report.status.msg.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
            .map(str::to_owned);
        let (status, blockers, clear_blockers) = match report.status.state {
            ProgramState::Working => (SessionDigestStatus::Running, None, true),
            ProgramState::Blocked => {
                let fallback = match report.status.kind {
                    Some(kind) => format!("Waiting for {}", kind.as_str()),
                    None => "Waiting for decision".to_owned(),
                };
                (
                    SessionDigestStatus::WaitingDecision,
                    Some(first_line.clone().unwrap_or(fallback)),
                    false,
                )
            }
            ProgramState::Done => (SessionDigestStatus::Completed, None, true),
            ProgramState::Error => (
                SessionDigestStatus::Failed,
                Some(
                    first_line
                        .clone()
                        .unwrap_or_else(|| "Turn failed".to_owned()),
                ),
                false,
            ),
            ProgramState::Idle | ProgramState::Clear => (SessionDigestStatus::Idle, None, true),
        };
        let append_progress = first_line
            .as_ref()
            .filter(|_| !matches!(report.status.state, ProgramState::Blocked))
            .cloned()
            .into_iter()
            .collect();

        let update = SessionDigestUpdate {
            node: local_node,
            provider,
            session_id: report.session_id.clone(),
            status: Some(status),
            phase: first_line,
            append_progress,
            blockers,
            clear_blockers,
            workspace_label,
            updated_at_ms: now_ms(),
            ..Default::default()
        };
        let _ = self.record_session_digest(&network, update).await;
    }

    /// Maps an `AgentObservation` directly into a `SessionDigest` update.
    pub(super) async fn record_observation_digest(&self, event: &AgentObservation) {
        if event.session_id.is_empty() || event.test {
            return;
        }
        let Ok(network) = self.network_id().await else {
            return;
        };
        let Ok(local_node) = self.identity.device_id() else {
            return;
        };
        let provider: Provider = event.agent.into();
        let roots = self.settings_snapshot().roots;
        let workspace_label =
            (!event.cwd.is_empty()).then(|| workspace_label_from_cwd(&event.cwd, &roots));

        let (status, blockers, clear_blockers) = if event.hold.is_some() {
            let prompt = event
                .last_message
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .or_else(|| {
                    event
                        .detail
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                })
                .unwrap_or("Waiting for decision");
            (
                SessionDigestStatus::WaitingDecision,
                Some(prompt.to_owned()),
                false,
            )
        } else {
            match event.status.as_deref() {
                Some("failed" | "error") => (
                    SessionDigestStatus::Failed,
                    Some(
                        event
                            .detail
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty())
                            .unwrap_or("Turn failed")
                            .to_owned(),
                    ),
                    false,
                ),
                Some("interrupted" | "cancelled") => (
                    SessionDigestStatus::Idle,
                    Some("Turn interrupted".to_owned()),
                    false,
                ),
                Some("completed") => (SessionDigestStatus::Completed, None, true),
                _ => (SessionDigestStatus::Idle, None, true),
            }
        };

        let first_line = event
            .last_message
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_owned);
        let append_progress = first_line
            .as_ref()
            .filter(|_| event.hold.is_none())
            .cloned()
            .into_iter()
            .collect();

        let update = SessionDigestUpdate {
            node: local_node,
            provider,
            session_id: event.session_id.clone(),
            status: Some(status),
            phase: first_line,
            append_progress,
            blockers,
            clear_blockers,
            workspace_label,
            updated_at_ms: now_ms(),
            ..Default::default()
        };
        let _ = self.record_session_digest_local(&network, update).await;
    }

    /// Incrementally scans recent Codex `rollout-*.jsonl` files and Claude Code session
    /// transcripts, reading only newly appended bytes past each file's persisted cursor.
    pub(super) async fn scan_session_digests(self: &Arc<Self>) -> Result<()> {
        if !self.has_membership().await? {
            return Ok(());
        }
        let network = self.network_id().await?;
        let local_node = self.identity.device_id()?;
        let roots = self.settings_snapshot().roots;
        let since_ms = now_ms() - DIGEST_SCAN_WINDOW_MS;

        let config = self.triage.config();
        if config.scan_codex_sessions
            && let Some(codex_root) = config.codex_sessions.as_ref()
        {
            let files = collect_recent_files(codex_root, since_ms, 32, |name| {
                name.starts_with("rollout-") && name.ends_with(".jsonl")
            });
            for (_, path) in files {
                self.scan_one_digest_file(&network, &local_node, &roots, &path, Provider::Codex)
                    .await?;
            }
        }

        for claude_root in claude_projects_roots(self) {
            let files =
                collect_recent_files(&claude_root, since_ms, MAX_CLAUDE_FILES_PER_SCAN, |name| {
                    name.ends_with(".jsonl") && !name.starts_with("agent-")
                });
            for (_, path) in files {
                self.scan_one_digest_file(&network, &local_node, &roots, &path, Provider::Claude)
                    .await?;
            }
        }
        Ok(())
    }

    async fn scan_one_digest_file(
        self: &Arc<Self>,
        network: &str,
        local_node: &str,
        roots: &[PathBuf],
        path: &Path,
        provider: Provider,
    ) -> Result<()> {
        let Ok(meta) = std::fs::metadata(path) else {
            return Ok(());
        };
        if meta.len() == 0 {
            return Ok(());
        }
        let scan_key = format!(
            "digest:{}:{}",
            provider.name(),
            crate::crypto::digest(path.to_string_lossy().as_bytes())
        );
        let mark: Option<u64> = {
            let key = scan_key.clone();
            self.store
                .read("session_digests.scan_mark", move |store| {
                    Ok(store
                        .connection
                        .query_row(
                            "SELECT scanned_to FROM triage_scans WHERE rollout=?",
                            [&key],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?
                        .and_then(|v| u64::try_from(v).ok()))
                })
                .await?
        };
        if mark == Some(meta.len()) {
            return Ok(());
        }
        let offset = mark.filter(|&m| m <= meta.len()).unwrap_or(0);
        let observed_ms = file_modified_ms(path).max(now_ms());
        let scan_path = path.to_path_buf();
        let scan_node = local_node.to_owned();
        let scan_roots = roots.to_vec();
        let Ok(Ok((update, end))) = tokio::task::spawn_blocking(move || match provider {
            Provider::Codex => extract_codex_rollout_file_delta(
                &scan_path,
                offset,
                &scan_node,
                &scan_roots,
                observed_ms,
            ),
            Provider::Claude => extract_claude_transcript_file_delta(
                &scan_path,
                offset,
                &scan_node,
                &scan_roots,
                observed_ms,
            ),
            _ => Ok((None, offset)),
        })
        .await
        else {
            return Ok(());
        };
        if let Some(update) = update {
            let _ = self.record_session_digest(network, update).await;
        }
        if end != offset || mark.is_none() {
            let end_i64 = i64::try_from(end).unwrap_or(i64::MAX);
            self.store
                .call("session_digests.record_scan", move |store| {
                    store.connection.execute(
                        "INSERT INTO triage_scans(rollout,scanned_to) VALUES(?,?)
                         ON CONFLICT(rollout) DO UPDATE SET scanned_to=excluded.scanned_to",
                        params![scan_key, end_i64],
                    )?;
                    Ok(())
                })
                .await?;
        }
        Ok(())
    }

    async fn broadcast_session_digests(&self, network: &str, digests: Vec<SessionDigest>) {
        if digests.is_empty() {
            return;
        }
        let Ok((_, peers)) = self.member_peers().await else {
            return;
        };
        let payload = json!({
            "type": "session_digests",
            "digests": digests,
        });
        for peer in peers {
            if self.sync_failing(&peer) {
                continue;
            }
            let _ = tokio::time::timeout(
                PEER_DIGEST_TIMEOUT,
                self.peer_request(network, &peer, payload.clone()),
            )
            .await;
        }
    }

    /// Accepts read-only `SessionDigest` snapshots from an authenticated member peer.
    /// A peer may only publish digests for sessions hosted on itself (`digest.node == origin`).
    pub(super) async fn handle_session_digests_rpc(
        &self,
        network: &str,
        origin: &str,
        input: &Value,
    ) -> Result<Value> {
        let digests: Vec<SessionDigest> =
            serde_json::from_value(input.get("digests").cloned().unwrap_or_else(|| json!([])))
                .context("invalid session_digests payload")?;
        ensure!(
            digests.len() <= MAX_SYNC_DIGESTS,
            "too many session digests in one sync batch"
        );
        let accepted_digests: Vec<SessionDigest> = digests
            .into_iter()
            .filter(|digest| digest.network_id == network && digest.node == origin)
            .collect();
        let merged = if accepted_digests.is_empty() {
            Vec::new()
        } else {
            self.store
                .call("session_digests.merge_remote", move |store| {
                    let mut changed = Vec::new();
                    for digest in accepted_digests {
                        if store.merge_remote_session_digest(&digest)? {
                            changed.push(digest);
                        }
                    }
                    Ok(changed)
                })
                .await?
        };
        for digest in &merged {
            self.publish_notice(
                network,
                json!({
                    "type": "session_digest",
                    "conversation_id": digest.conversation_id,
                    "digest": digest,
                }),
            );
        }
        Ok(json!({"merged": merged.len()}))
    }

    /// WAL `CommittedDisplay` client read returning bounded `SessionDigest` snapshots.
    pub(super) async fn session_digests(&self, access: &Access, input: &Value) -> Result<Value> {
        let network = access.network_id().to_owned();
        let conversation_id = input["conversation_id"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| access.conversation_id().map(str::to_owned));
        let limit = input["limit"]
            .as_u64()
            .map(|value| value.clamp(1, 100) as usize)
            .unwrap_or(40);
        let digests = self
            .read_display(access, input, "session_digests.list", move |store| {
                store.list_session_digests(&network, conversation_id.as_deref(), limit)
            })
            .await?;
        Ok(json!({"digests": digests}))
    }
}
