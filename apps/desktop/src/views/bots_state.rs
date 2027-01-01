//! Pure state management, validation, draft isolation, write guards, and replica-lag merge
//! helpers for persistent Bots and Tickets on Vibeface Desktop.
use crate::ui::{
    BotDirectEndpoint, ChatTarget, DesktopState, FrozenWrite, FrozenWritePayload,
    PendingDirectTurn, WriteKey, WriteStatus,
};
use std::collections::{BTreeMap, HashSet};
use vibeface_client::{
    BotCreateRequest, BotDecideRequest, BotDecision, BotImportTurnRequest, BotMessage, BotProfile,
    BotProposal, BotRole, BotSendRequest, BotThread, BotUpdateRequest, ChatMessage, NodeInfo,
    ProposalState, TicketCreateRequest, TicketDraft, TicketOutcome, TicketState, TicketSummary,
};
use vibeface_protocol::bots::MAX_BOT_MESSAGE_BYTES;

pub const ALLOWED_AGENTS: [&str; 3] = ["codex", "claude", "antigravity"];
pub const DEFAULT_AGENT: &str = "codex";

/// Whether a GPUI `PressEnter` event should submit the composer.
/// Shift+Enter inserts a newline; active IME composition never submits.
pub fn submit_key(shift: bool, _secondary: bool, composing: bool) -> bool {
    !shift && !composing
}

pub fn normalize_optional(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

pub fn normalize_agent(value: &str) -> Result<String, String> {
    let normalized = value.trim().to_ascii_lowercase();
    if ALLOWED_AGENTS.contains(&normalized.as_str()) {
        Ok(normalized)
    } else {
        Err(format!("执行代理仅支持 {}。", ALLOWED_AGENTS.join(" / ")))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_bot_create_request(
    call_ref: String,
    name: &str,
    instructions: &str,
    memory: &str,
    project: &str,
    agent: &str,
    model: &str,
    target_node: &str,
    cwd: &str,
) -> Result<BotCreateRequest, String> {
    let call_ref = call_ref.trim().to_owned();
    if call_ref.is_empty() {
        return Err("缺少操作标识 call_ref。".into());
    }
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err("Bot 名称不能为空。".into());
    }
    let agent = normalize_agent(if agent.trim().is_empty() {
        DEFAULT_AGENT
    } else {
        agent
    })?;
    Ok(BotCreateRequest {
        call_ref,
        name,
        instructions: instructions.trim().to_owned(),
        memory: memory.trim().to_owned(),
        project: project.trim().to_owned(),
        agent,
        model: normalize_optional(model),
        target_node: normalize_optional(target_node),
        cwd: cwd.trim().to_owned(),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn build_bot_update_request(
    bot_id: String,
    revision: String,
    call_ref: String,
    name: &str,
    instructions: &str,
    memory: &str,
    project: &str,
    agent: &str,
    model: &str,
    target_node: &str,
    cwd: &str,
) -> Result<BotUpdateRequest, String> {
    if bot_id.trim().is_empty() {
        return Err("缺少 Bot ID。".into());
    }
    if revision.trim().is_empty() {
        return Err("缺少 Bot 版本号 revision。".into());
    }
    let call_ref = call_ref.trim().to_owned();
    if call_ref.is_empty() {
        return Err("缺少操作标识 call_ref。".into());
    }
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err("Bot 名称不能为空。".into());
    }
    let agent = normalize_agent(agent)?;
    Ok(BotUpdateRequest {
        bot_id,
        revision,
        call_ref,
        name,
        instructions: instructions.trim().to_owned(),
        memory: memory.trim().to_owned(),
        project: project.trim().to_owned(),
        agent,
        model: normalize_optional(model),
        target_node: normalize_optional(target_node),
        cwd: cwd.trim().to_owned(),
    })
}

pub fn build_ticket_draft(
    title: &str,
    prompt: &str,
    cwd: &str,
    target_node: &str,
    agent: &str,
    model: &str,
) -> Result<TicketDraft, String> {
    let title = title.trim().to_owned();
    if title.is_empty() {
        return Err("工单标题不能为空。".into());
    }
    let prompt = prompt.trim().to_owned();
    if prompt.is_empty() {
        return Err("任务提示词不能为空。".into());
    }
    let cwd = cwd.trim().to_owned();
    if cwd.is_empty() {
        return Err("工作目录不能为空。".into());
    }
    let agent = normalize_agent(agent)?;
    Ok(TicketDraft {
        depends_on: Vec::new(),
        title,
        prompt,
        cwd,
        target_node: normalize_optional(target_node),
        agent,
        model: normalize_optional(model),
    })
}

pub fn build_ticket_create_request(
    draft: &TicketDraft,
    call_ref: String,
    resolved_target: &ResolvedTarget,
) -> Result<TicketCreateRequest, String> {
    let call_ref = call_ref.trim().to_owned();
    if call_ref.is_empty() {
        return Err("缺少操作标识 call_ref。".into());
    }
    let concrete_target = resolved_target
        .node_id()
        .map(str::to_owned)
        .ok_or_else(|| resolved_target.label())?;
    Ok(TicketCreateRequest {
        title: draft.title.clone(),
        prompt: draft.prompt.clone(),
        cwd: draft.cwd.clone(),
        target_node: Some(concrete_target),
        agent: Some(draft.agent.clone()),
        model: draft.model.clone(),
        effort: None,
        isolation: None,
        call_ref: Some(call_ref),
    })
}

pub fn build_bot_decide_request(
    bot_id: String,
    proposal_id: String,
    call_ref: String,
    decision: BotDecision,
    draft: Option<TicketDraft>,
    resolved_target: Option<&ResolvedTarget>,
) -> Result<BotDecideRequest, String> {
    let call_ref = call_ref.trim().to_owned();
    if call_ref.is_empty() {
        return Err("缺少操作标识 call_ref。".into());
    }
    let frozen_draft = match decision {
        BotDecision::Dispatch => {
            let mut draft = draft.ok_or_else(|| "派发工单缺少提案草稿。".to_owned())?;
            let target_id = if let Some(resolved) = resolved_target {
                resolved
                    .node_id()
                    .map(str::to_owned)
                    .ok_or_else(|| resolved.label())?
            } else {
                draft
                    .target_node
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| "尚未解析到目标节点：请先选择一个目标节点。".to_owned())?
            };
            draft.target_node = Some(target_id);
            Some(draft)
        }
        BotDecision::Dismiss => None,
    };
    Ok(BotDecideRequest {
        bot_id,
        proposal_id,
        call_ref,
        decision,
        draft: frozen_draft,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedTarget {
    MatchedOnline { node_id: String, name: String },
    MatchedOffline { node_id: String, name: String },
    UnmatchedExplicit { node_id: String },
    DefaultConnectedOnline { node_id: String, name: String },
    DefaultConnectedOffline { node_id: String, name: String },
    Unresolved,
}

impl ResolvedTarget {
    pub fn node_id(&self) -> Option<&str> {
        match self {
            Self::MatchedOnline { node_id, .. }
            | Self::MatchedOffline { node_id, .. }
            | Self::DefaultConnectedOnline { node_id, .. }
            | Self::DefaultConnectedOffline { node_id, .. } => Some(node_id.as_str()),
            Self::UnmatchedExplicit { .. } | Self::Unresolved => None,
        }
    }

    /// Only allow dispatch when a concrete target node is explicitly resolved (never silently
    /// fall back to an unknown or unverified node).
    pub fn can_dispatch(&self) -> bool {
        self.node_id().is_some()
    }

    pub fn is_warning(&self) -> bool {
        !matches!(
            self,
            Self::MatchedOnline { .. } | Self::DefaultConnectedOnline { .. }
        )
    }

    pub fn label(&self) -> String {
        match self {
            Self::MatchedOnline { node_id, name } => {
                format!("目标节点：{} ({}) · 在线", name, short_id(node_id))
            }
            Self::MatchedOffline { node_id, name } => {
                format!(
                    "目标节点：{} ({}) · 当前离线（不会静默改派到其他节点）",
                    name,
                    short_id(node_id)
                )
            }
            Self::UnmatchedExplicit { node_id } => {
                format!(
                    "未在当前网络找到目标节点 {}（不会静默回退）",
                    short_id(node_id)
                )
            }
            Self::DefaultConnectedOnline { node_id, name } => {
                format!("默认当前连接节点：{} ({}) · 在线", name, short_id(node_id))
            }
            Self::DefaultConnectedOffline { node_id, name } => {
                format!(
                    "默认当前连接节点：{} ({}) · 离线（不会静默改派）",
                    name,
                    short_id(node_id)
                )
            }
            Self::Unresolved => "尚未解析到目标节点：请先选择一个目标节点（不会静默回退）".into(),
        }
    }
}

pub fn short_id(id: &str) -> &str {
    let end = id
        .char_indices()
        .nth(10)
        .map_or(id.len(), |(offset, _)| offset);
    &id[..end]
}

pub fn display_node_name(node: &NodeInfo) -> String {
    if node.name.trim().is_empty() {
        short_id(&node.device_id).to_owned()
    } else {
        node.name.clone()
    }
}

/// Resolves the target node shown before dispatching a ticket or proposal.
/// Never silently falls back to an unrelated node when an explicit target is missing or when no
/// connected/local node is known.
pub fn resolve_ticket_target(
    explicit_target: Option<&str>,
    nodes: &[NodeInfo],
    connected_node_id: Option<&str>,
) -> ResolvedTarget {
    if let Some(target_id) = explicit_target.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    }) {
        if let Some(node) = nodes.iter().find(|n| n.device_id == target_id) {
            let name = display_node_name(node);
            if node.online {
                ResolvedTarget::MatchedOnline {
                    node_id: node.device_id.clone(),
                    name,
                }
            } else {
                ResolvedTarget::MatchedOffline {
                    node_id: node.device_id.clone(),
                    name,
                }
            }
        } else {
            ResolvedTarget::UnmatchedExplicit {
                node_id: target_id.to_owned(),
            }
        }
    } else if let Some(default_node) = connected_node_id
        .and_then(|id| nodes.iter().find(|n| n.device_id == id))
        .or_else(|| nodes.iter().find(|n| n.local))
    {
        let name = display_node_name(default_node);
        if default_node.online {
            ResolvedTarget::DefaultConnectedOnline {
                node_id: default_node.device_id.clone(),
                name,
            }
        } else {
            ResolvedTarget::DefaultConnectedOffline {
                node_id: default_node.device_id.clone(),
                name,
            }
        }
    } else {
        ResolvedTarget::Unresolved
    }
}

/// Only terminal tickets (`Finished` or `Cancelled`) may be retried as a new ticket.
pub fn can_retry_ticket(state: TicketState) -> bool {
    state.is_terminal()
}

pub fn ticket_badge_label(state: TicketState, outcome: Option<TicketOutcome>) -> &'static str {
    match (state, outcome) {
        (TicketState::Open, _) => "进行中",
        (TicketState::Finished, Some(TicketOutcome::Completed)) => "已完成",
        (TicketState::Finished, Some(TicketOutcome::Failed)) => "已失败",
        (TicketState::Finished, Some(TicketOutcome::Rejected)) => "已拒绝",
        (TicketState::Finished, None) => "已结束",
        (TicketState::Cancelled, _) => "已取消",
    }
}

/// Isolated composer draft per `(network_scope, ChatTarget)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerDraft {
    pub direct_destination: Option<BotDirectEndpoint>,
    pub text: String,
    pub pending_call_ref: Option<String>,
    pub submitted_text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DraftKey {
    pub network_scope: String,
    pub target: ChatTarget,
}

#[derive(Clone, Debug, Default)]
pub struct DraftStore {
    entries: BTreeMap<DraftKey, ComposerDraft>,
}

impl DraftStore {
    pub fn key(network_scope: &str, target: &ChatTarget) -> DraftKey {
        DraftKey {
            network_scope: network_scope.to_owned(),
            target: target.clone(),
        }
    }

    pub fn text(&self, network_scope: &str, target: &ChatTarget) -> &str {
        self.entries
            .get(&Self::key(network_scope, target))
            .map(|d| d.text.as_str())
            .unwrap_or("")
    }

    pub fn draft(&self, network_scope: &str, target: &ChatTarget) -> Option<&ComposerDraft> {
        self.entries.get(&Self::key(network_scope, target))
    }

    pub fn set_destination(&mut self, scope: &str, bot: &str, endpoint: Option<BotDirectEndpoint>) {
        let key = Self::key(scope, &ChatTarget::Bot(bot.to_string()));
        self.entries.entry(key).or_default().direct_destination = endpoint;
    }

    pub fn destination_changed(&self, state: &DesktopState, bot: &str) -> bool {
        self.draft(
            &state.network_scope_key(),
            &ChatTarget::Bot(bot.to_string()),
        )
        .is_some_and(|draft| {
            !draft.text.trim().is_empty()
                && draft.direct_destination.as_ref() != state.direct_destination(bot)
        })
    }

    pub fn set_text(&mut self, network_scope: &str, target: &ChatTarget, text: String) {
        let key = Self::key(network_scope, target);
        let entry = self.entries.entry(key).or_default();
        entry.text = text;
    }

    /// Starts or retries a submission, preserving an existing uncertain `call_ref` if present,
    /// otherwise generating a new stable caller-side `call_ref`.
    pub fn begin_submit(
        &mut self,
        network_scope: &str,
        target: &ChatTarget,
        text: String,
        new_call_ref: impl FnOnce() -> String,
    ) -> String {
        let key = Self::key(network_scope, target);
        let entry = self.entries.entry(key).or_default();
        entry.text = text.clone();
        entry.submitted_text = Some(text);
        let call_ref = entry.pending_call_ref.clone().unwrap_or_else(new_call_ref);
        entry.pending_call_ref = Some(call_ref.clone());
        call_ref
    }

    /// Clears the draft ONLY if the user has not already modified the composer after submitting.
    /// Returns `true` when the active composer input should be cleared to match.
    pub fn confirm_accepted(
        &mut self,
        network_scope: &str,
        target: &ChatTarget,
        call_ref: Option<&str>,
    ) -> bool {
        let key = Self::key(network_scope, target);
        let Some(entry) = self.entries.get_mut(&key) else {
            return false;
        };
        if let (Some(expected), Some(current)) = (call_ref, entry.pending_call_ref.as_deref())
            && expected != current
        {
            return false;
        }
        entry.pending_call_ref = None;
        let unchanged = entry
            .submitted_text
            .as_deref()
            .is_some_and(|submitted| submitted == entry.text);
        entry.submitted_text = None;
        if unchanged {
            entry.text.clear();
            true
        } else {
            false
        }
    }

    /// Keeps draft text AND retains `call_ref` so the user can reconcile or manually retry safely.
    pub fn mark_uncertain(&mut self, network_scope: &str, target: &ChatTarget, call_ref: String) {
        let key = Self::key(network_scope, target);
        let entry = self.entries.entry(key).or_default();
        entry.pending_call_ref = Some(call_ref);
    }

    /// Keeps draft text so user can edit, but clears `call_ref` because Node explicitly refused.
    pub fn mark_refused(&mut self, network_scope: &str, target: &ChatTarget) {
        let key = Self::key(network_scope, target);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.pending_call_ref = None;
            entry.submitted_text = None;
        }
    }

    pub fn discard(&mut self, network_scope: &str, target: &ChatTarget) {
        self.entries.remove(&Self::key(network_scope, target));
    }

    pub fn clear_network(&mut self, network_scope: &str) {
        self.entries.retain(|k, _| k.network_scope != network_scope);
    }
}

const DIRECT_CONTEXT_MAX_MESSAGES: usize = 24;
const DIRECT_CONTEXT_MAX_BYTES: usize = 64 * 1024;

pub fn validate_https_endpoint(base_url: &str, model: &str) -> Result<BotDirectEndpoint, String> {
    let trimmed_url = base_url.trim().trim_end_matches('/');
    if trimmed_url.is_empty() {
        return Err("HTTPS Base URL 不能为空。".into());
    }
    let parsed = reqwest::Url::parse(trimmed_url).map_err(|_| "Base URL 格式无效。".to_owned())?;
    if parsed.scheme() != "https" {
        return Err("本机直连仅支持 HTTPS 接口（必须以 https:// 开头）。".into());
    }
    if parsed.host_str().is_none() {
        return Err("Base URL 缺少有效主机名。".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Base URL 不允许包含内嵌凭据。".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("Base URL 不允许包含查询参数或片段。".into());
    }
    let trimmed_model = model.trim();
    if trimmed_model.is_empty() {
        return Err("模型名称不能为空。".into());
    }
    Ok(BotDirectEndpoint {
        api_base_url: trimmed_url.to_owned(),
        api_model: trimmed_model.to_owned(),
    })
}

pub fn validate_direct_text(text: &str, label: &str) -> Result<String, String> {
    if text.trim().is_empty() {
        return Err(format!("{label}不能为空。"));
    }
    if text.len() > MAX_BOT_MESSAGE_BYTES {
        return Err(format!(
            "{label}超过 {} 字节同步上限，请精简或分段发送。",
            MAX_BOT_MESSAGE_BYTES
        ));
    }
    Ok(text.to_owned())
}

pub fn direct_turn_already_in_thread(messages: &[BotMessage], call_ref: &str) -> bool {
    messages.iter().enumerate().any(|(idx, msg)| {
        msg.role == BotRole::User
            && msg.call_ref.as_deref() == Some(call_ref)
            && messages
                .get(idx + 1)
                .is_some_and(|next| next.role == BotRole::Assistant)
    })
}

pub fn visible_pending_direct_turns<'a>(
    messages: &[BotMessage],
    pending_turns: &'a [PendingDirectTurn],
) -> Vec<&'a PendingDirectTurn> {
    pending_turns
        .iter()
        .filter(|turn| !direct_turn_already_in_thread(messages, &turn.call_ref))
        .collect()
}

pub fn build_import_turn_request(bot_id: &str, turn: &PendingDirectTurn) -> BotImportTurnRequest {
    BotImportTurnRequest {
        bot_id: bot_id.to_owned(),
        call_ref: turn.call_ref.clone(),
        content: turn.content.clone(),
        reply: turn.reply.clone(),
    }
}

pub fn build_direct_context(
    bot: &BotProfile,
    messages: &[BotMessage],
    pending_turns: &[PendingDirectTurn],
    user_content: &str,
) -> Vec<ChatMessage> {
    let mut combined: Vec<(BotRole, &str, &str)> = messages
        .iter()
        .map(|m| (m.role, m.message_id.as_str(), m.content.as_str()))
        .collect();
    for turn in visible_pending_direct_turns(messages, pending_turns) {
        combined.push((BotRole::User, turn.call_ref.as_str(), turn.content.as_str()));
        combined.push((BotRole::Assistant, "direct-reply", turn.reply.as_str()));
    }

    let mut history: Vec<ChatMessage> = Vec::new();
    let mut budget = DIRECT_CONTEXT_MAX_BYTES;
    let start = combined.len().saturating_sub(DIRECT_CONTEXT_MAX_MESSAGES);
    for idx in (start..combined.len()).rev() {
        let (role, message_id, content) = combined[idx];
        if role == BotRole::Error || message_id.starts_with("report-") {
            continue;
        }
        if role == BotRole::User
            && combined
                .get(idx + 1)
                .is_some_and(|(next_role, _, _)| *next_role == BotRole::Error)
        {
            continue;
        }
        if content.len() > budget {
            break;
        }
        budget -= content.len();
        let role_str = match role {
            BotRole::User => "user",
            BotRole::Assistant => "assistant",
            BotRole::Error => continue,
        };
        history.push(ChatMessage {
            role: role_str.to_owned(),
            content: content.to_owned(),
        });
    }
    history.reverse();

    let profile = serde_json::json!({
        "name": bot.name,
        "instructions": bot.instructions,
        "memory": bot.memory,
        "project": bot.project,
    });
    let mut out = Vec::with_capacity(history.len() + 2);
    out.push(ChatMessage {
        role: "system".into(),
        content: format!(
            "你是用户的长期对话助手。用用户的语言回答。当前仅可聊天，不能执行工具、访问文件或派发工单。\n{profile}"
        ),
    });
    out.extend(history);
    out.push(ChatMessage {
        role: "user".into(),
        content: user_content.to_owned(),
    });
    out
}

/// Starts a new write by freezing its full payload, accepting Node, and network generation.
/// Refuses duplicate submission while the same `WriteKey` is in-flight or awaiting reconciliation.
pub fn begin_new_write(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    payload: FrozenWritePayload,
    accepting_node_id: String,
    network_generation: u64,
) -> Result<FrozenWrite, String> {
    if accepting_node_id.trim().is_empty() {
        return Err("缺少当前连接节点 ID，无法提交写入。".into());
    }
    let key = payload.write_key();
    match writes.get(&key) {
        Some(WriteStatus::InFlight { .. }) => Err("该操作正在提交中，请勿重复提交。".into()),
        Some(WriteStatus::Uncertain { .. }) => {
            Err("上次提交结果未确认，请先刷新对账；未核对前禁止重新提交。".into())
        }
        Some(WriteStatus::Refused { .. }) | None => {
            let frozen = FrozenWrite {
                payload,
                accepting_node_id,
                network_generation,
            };
            writes.insert(
                key,
                WriteStatus::InFlight {
                    frozen: frozen.clone(),
                },
            );
            Ok(frozen)
        }
    }
}

/// Starts an explicit manual retry ONLY from the frozen payload after reconciliation succeeded
/// on the same accepting Node and within the same personal network.
pub fn begin_manual_retry(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    key: &WriteKey,
    connected_node_id: Option<&str>,
    current_generation: u64,
) -> Result<FrozenWrite, String> {
    let Some(status) = writes.get(key) else {
        return Err("没有可重试的冻结请求。".into());
    };
    if let Some(frozen) = status.frozen()
        && frozen.network_generation != current_generation
    {
        writes.remove(key);
        return Err("个人网络已切换，原冻结请求已失效。".into());
    }
    if let Some(reason) = status.retry_block_reason(true, connected_node_id, current_generation) {
        return Err(reason);
    }
    let frozen = status
        .frozen()
        .cloned()
        .ok_or_else(|| "缺少冻结请求快照。".to_owned())?;
    writes.insert(
        key.clone(),
        WriteStatus::InFlight {
            frozen: frozen.clone(),
        },
    );
    Ok(frozen)
}

pub fn finish_write_ok(writes: &mut BTreeMap<WriteKey, WriteStatus>, key: &WriteKey) {
    writes.remove(key);
}

pub fn finish_write_err(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    key: WriteKey,
    frozen: FrozenWrite,
    is_refused: bool,
    message: String,
) {
    if is_refused {
        writes.insert(key, WriteStatus::Refused { message });
    } else {
        writes.insert(
            key,
            WriteStatus::Uncertain {
                frozen,
                message,
                reconciled: false,
                reconciling: false,
                reconcile_note: None,
            },
        );
    }
}

/// Marks an uncertain write as currently querying the Node for receipt/state reconciliation.
pub fn begin_reconcile(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    key: &WriteKey,
    current_generation: u64,
) -> Result<FrozenWrite, String> {
    let Some(status) = writes.get_mut(key) else {
        return Err("没有待对账的请求。".into());
    };
    match status {
        WriteStatus::Uncertain {
            frozen,
            reconciling,
            reconcile_note,
            ..
        } => {
            if frozen.network_generation != current_generation {
                writes.remove(key);
                return Err("个人网络已切换，原冻结请求已失效。".into());
            }
            if *reconciling {
                return Err("正在对账中，请稍候。".into());
            }
            *reconciling = true;
            *reconcile_note = None;
            Ok(frozen.clone())
        }
        WriteStatus::InFlight { .. } => Err("操作正在提交中，请等待完成。".into()),
        WriteStatus::Refused { .. } => Err("该请求已被明确拒绝，无需对账。".into()),
    }
}

/// Records the result of a read-only reconciliation query when no matching receipt/state was
/// observed. Permits manual retry ONLY if queried on the original accepting Node.
pub fn finish_reconcile_not_found(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    key: &WriteKey,
    connected_node_id: Option<&str>,
    same_node_note: Option<String>,
) {
    if let Some(WriteStatus::Uncertain {
        frozen,
        reconciled,
        reconciling,
        reconcile_note,
        ..
    }) = writes.get_mut(key)
    {
        *reconciling = false;
        if connected_node_id == Some(frozen.accepting_node_id.as_str()) {
            *reconciled = true;
            *reconcile_note = Some(same_node_note.unwrap_or_else(|| {
                "已在原受理节点核对，未查到生效记录；现可使用原参数与原 call_ref 手动重试，或放弃原请求。"
                    .into()
            }));
        } else {
            *reconciled = false;
            *reconcile_note = Some(format!(
                "当前连接节点与原受理节点 {} 不同，无法确认未生效；请连回原受理节点后再核对或重试。",
                short_id(&frozen.accepting_node_id)
            ));
        }
    }
}

pub fn finish_reconcile_failed(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    key: &WriteKey,
    error: String,
) {
    if let Some(WriteStatus::Uncertain {
        reconciled,
        reconciling,
        reconcile_note,
        ..
    }) = writes.get_mut(key)
    {
        *reconciling = false;
        *reconciled = false;
        *reconcile_note = Some(format!("对账查询失败，尚无法确认状态：{error}"));
    }
}

/// Only permits discarding a write lock after an explicit refusal or after a reconciliation
/// query confirmed absence on the original accepting Node. Never drops an unconfirmed write.
pub fn discard_write_if_allowed(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    key: &WriteKey,
) -> Result<(), String> {
    let Some(status) = writes.get(key) else {
        return Ok(());
    };
    if status.can_discard() {
        writes.remove(key);
        Ok(())
    } else {
        Err("未完成对账确认前禁止解除锁定或放弃原请求。".into())
    }
}

/// Converts any in-flight write to `Uncertain` on disconnect so interrupted writes are never
/// silently cleared as idle.
pub fn mark_in_flight_uncertain(writes: &mut BTreeMap<WriteKey, WriteStatus>, message: &str) {
    for status in writes.values_mut() {
        if let WriteStatus::InFlight { frozen } = status {
            *status = WriteStatus::Uncertain {
                frozen: frozen.clone(),
                message: message.to_owned(),
                reconciled: false,
                reconciling: false,
                reconcile_note: None,
            };
        }
    }
}

pub fn reconcile_bot_create_match<'a>(
    req: &BotCreateRequest,
    bots: &'a [BotProfile],
) -> Option<&'a BotProfile> {
    bots.iter().find(|b| b.call_ref == req.call_ref)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BotUpdateReconcile {
    Applied(BotProfile),
    Conflict(BotProfile),
    NotFound,
}

pub fn reconcile_bot_update_match(
    req: &BotUpdateRequest,
    current: &BotProfile,
) -> BotUpdateReconcile {
    if current.revision == req.revision {
        return BotUpdateReconcile::NotFound;
    }
    if current.call_ref == req.call_ref {
        BotUpdateReconcile::Applied(current.clone())
    } else {
        BotUpdateReconcile::Conflict(current.clone())
    }
}

pub fn reconcile_bot_send_match(req: &BotSendRequest, thread: &BotThread) -> bool {
    thread
        .messages
        .iter()
        .any(|m| m.role == BotRole::User && m.call_ref.as_deref() == Some(req.call_ref.as_str()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BotDecideReconcile {
    Applied,
    Conflict,
    StillDispatching,
    PendingOnNode,
    ProposalMissing,
}

pub fn reconcile_bot_decide_match(
    req: &BotDecideRequest,
    thread: &BotThread,
) -> BotDecideReconcile {
    let Some(proposal) = thread
        .messages
        .iter()
        .flat_map(|m| m.proposals.iter())
        .find(|p| p.proposal_id == req.proposal_id)
    else {
        return BotDecideReconcile::ProposalMissing;
    };
    if proposal.state == ProposalState::Pending {
        return BotDecideReconcile::PendingOnNode;
    }
    if proposal.decision_ref.as_deref() != Some(req.call_ref.as_str()) {
        return BotDecideReconcile::Conflict;
    }
    match (req.decision, proposal.state) {
        (BotDecision::Dismiss, ProposalState::Dismissed)
        | (BotDecision::Dispatch, ProposalState::Linked) => BotDecideReconcile::Applied,
        (BotDecision::Dispatch, ProposalState::Dispatching) => BotDecideReconcile::StillDispatching,
        _ => BotDecideReconcile::Conflict,
    }
}

pub fn reconcile_ticket_match<'a>(
    req: &TicketCreateRequest,
    tickets: &'a [TicketSummary],
) -> Option<&'a TicketSummary> {
    let expected_ref = req.call_ref.as_deref()?;
    tickets.iter().find(|ticket| {
        ticket.call_ref == expected_ref
            && req
                .target_node
                .as_deref()
                .is_none_or(|target| ticket.target_node == target)
    })
}

/// Compare a decision with its own signed receipt. A different device can win the race.
pub fn reconcile_proposal_writes(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    bot_id: &str,
    thread: &BotThread,
) -> Vec<(String, BotDecideReconcile)> {
    let mut resolved = Vec::new();
    writes.retain(|key, status| {
        let WriteKey::BotDecide {
            bot_id: owner,
            proposal_id,
        } = key
        else {
            return true;
        };
        if owner != bot_id {
            return true;
        }
        if let WriteStatus::Uncertain { frozen, .. } = status
            && let FrozenWritePayload::BotDecide(req) = &frozen.payload
        {
            let result = reconcile_bot_decide_match(req, thread);
            if matches!(
                result,
                BotDecideReconcile::Applied | BotDecideReconcile::Conflict
            ) {
                resolved.push((proposal_id.clone(), result));
                return false;
            }
        }
        true
    });
    resolved
}

fn proposal_rank(proposal: &BotProposal) -> u8 {
    match proposal.state {
        ProposalState::Pending => 0,
        ProposalState::Dispatching => 1,
        ProposalState::Dismissed => 2,
        ProposalState::Linked => {
            if proposal.ticket.is_some() {
                4
            } else {
                3
            }
        }
    }
}

fn ticket_summary_rank(summary: &TicketSummary) -> (i64, u8) {
    let terminal = u8::from(summary.state.is_terminal());
    (summary.updated_at_ms, terminal)
}

fn merge_proposal(existing: &BotProposal, incoming: BotProposal) -> BotProposal {
    let old_rank = proposal_rank(existing);
    let new_rank = proposal_rank(&incoming);
    if old_rank > new_rank {
        return existing.clone();
    }
    if old_rank == new_rank
        && let (Some(old_ticket), Some(new_ticket)) = (&existing.ticket, &incoming.ticket)
        && ticket_summary_rank(old_ticket) > ticket_summary_rank(new_ticket)
    {
        return existing.clone();
    }
    incoming
}

fn merge_message(existing: &BotMessage, incoming: BotMessage) -> BotMessage {
    let mut merged_proposals =
        Vec::with_capacity(incoming.proposals.len().max(existing.proposals.len()));
    let existing_map: BTreeMap<&str, &BotProposal> = existing
        .proposals
        .iter()
        .map(|p| (p.proposal_id.as_str(), p))
        .collect();
    let mut seen = HashSet::new();
    for proposal in incoming.proposals {
        seen.insert(proposal.proposal_id.clone());
        if let Some(prev) = existing_map.get(proposal.proposal_id.as_str()) {
            merged_proposals.push(merge_proposal(prev, proposal));
        } else {
            merged_proposals.push(proposal);
        }
    }
    for prev in &existing.proposals {
        if !seen.contains(&prev.proposal_id) {
            merged_proposals.push(prev.clone());
        }
    }
    BotMessage {
        call_ref: incoming.call_ref.or_else(|| existing.call_ref.clone()),
        message_id: incoming.message_id,
        role: incoming.role,
        content: incoming.content,
        created_at_ms: incoming.created_at_ms,
        proposals: merged_proposals,
    }
}

/// Inserts or updates a freshly returned `BotProfile` in the sorted bot list.
pub fn merge_bot_profile(bots: &mut Vec<BotProfile>, fresh: BotProfile) {
    if let Some(existing) = bots.iter_mut().find(|b| b.bot_id == fresh.bot_id) {
        if fresh.revision_order >= existing.revision_order {
            *existing = fresh;
        }
    } else {
        bots.push(fresh);
    }
    sort_bots(bots);
}

/// Merges a `bot_list` read with recent write results so a lagging local replica never hides or
/// reverts a newly created/updated Bot.
pub fn merge_bot_list(
    fetched: Vec<BotProfile>,
    recent_writes: &mut BTreeMap<String, BotProfile>,
) -> Vec<BotProfile> {
    let mut by_id: BTreeMap<String, BotProfile> = BTreeMap::new();
    for bot in fetched {
        if let Some(written) = recent_writes.get(&bot.bot_id) {
            if bot.revision_order >= written.revision_order {
                recent_writes.remove(&bot.bot_id);
                by_id.insert(bot.bot_id.clone(), bot);
            } else {
                by_id.insert(written.bot_id.clone(), written.clone());
            }
        } else {
            by_id.insert(bot.bot_id.clone(), bot);
        }
    }
    for (bot_id, written) in recent_writes.iter() {
        by_id
            .entry(bot_id.clone())
            .or_insert_with(|| written.clone());
    }
    let mut result: Vec<BotProfile> = by_id.into_values().collect();
    sort_bots(&mut result);
    result
}

fn sort_bots(bots: &mut [BotProfile]) {
    bots.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.bot_id.cmp(&b.bot_id))
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadMergeMode {
    Latest,
    PrependOlder,
    PatchOlderPage { before_turn_id: String },
}

#[derive(Clone, Debug)]
struct TurnGroup {
    turn_id: String,
    created_at_ms: i64,
    messages: Vec<BotMessage>,
}

fn split_into_turns(messages: Vec<BotMessage>) -> (Vec<BotMessage>, Vec<TurnGroup>) {
    let mut leading_orphans = Vec::new();
    let mut turns: Vec<TurnGroup> = Vec::new();
    for msg in messages {
        if msg.role == BotRole::User {
            turns.push(TurnGroup {
                turn_id: msg.message_id.clone(),
                created_at_ms: msg.created_at_ms,
                messages: vec![msg],
            });
        } else if let Some(last) = turns.last_mut() {
            last.messages.push(msg);
        } else {
            leading_orphans.push(msg);
        }
    }
    (leading_orphans, turns)
}

fn merge_turn_group(existing: &TurnGroup, incoming: TurnGroup) -> TurnGroup {
    let existing_by_id: BTreeMap<&str, &BotMessage> = existing
        .messages
        .iter()
        .map(|m| (m.message_id.as_str(), m))
        .collect();
    let mut merged_messages =
        Vec::with_capacity(incoming.messages.len().max(existing.messages.len()));
    let mut seen = HashSet::new();
    for msg in incoming.messages {
        seen.insert(msg.message_id.clone());
        if let Some(prev) = existing_by_id.get(msg.message_id.as_str()) {
            merged_messages.push(merge_message(prev, msg));
        } else {
            merged_messages.push(msg);
        }
    }
    for prev in &existing.messages {
        if !seen.contains(&prev.message_id) {
            merged_messages.push(prev.clone());
        }
    }
    TurnGroup {
        turn_id: incoming.turn_id,
        created_at_ms: incoming.created_at_ms,
        messages: merged_messages,
    }
}

fn flatten_turns(orphans: Vec<BotMessage>, turns: Vec<TurnGroup>) -> Vec<BotMessage> {
    let mut out = orphans;
    for turn in turns {
        out.extend(turn.messages);
    }
    out
}

fn merge_orphan_messages(existing: &[BotMessage], incoming: Vec<BotMessage>) -> Vec<BotMessage> {
    if existing.is_empty() {
        return incoming;
    }
    let existing_by_id: BTreeMap<&str, &BotMessage> = existing
        .iter()
        .map(|m| (m.message_id.as_str(), m))
        .collect();
    let mut out = Vec::with_capacity(existing.len().max(incoming.len()));
    let mut seen = HashSet::new();
    for msg in incoming {
        seen.insert(msg.message_id.clone());
        if let Some(prev) = existing_by_id.get(msg.message_id.as_str()) {
            out.push(merge_message(prev, msg));
        } else {
            out.push(msg);
        }
    }
    for prev in existing {
        if !seen.contains(&prev.message_id) {
            out.push(prev.clone());
        }
    }
    out
}

/// Merges a fetched `BotThread` page with existing client state using turn-grouped semantics so
/// terminal ticket reports (`report-*`) remain attached to their originating turn regardless of
/// `finished_at_ms`, older loaded pages can be patched in-place without corrupting `next_before`,
/// and lagging replica reads never downgrade fresher profiles, messages, or proposal states.
pub fn merge_bot_thread_with_mode(
    existing: Option<&BotThread>,
    fetched: BotThread,
    mode: ThreadMergeMode,
) -> BotThread {
    let Some(existing) = existing else {
        return fetched;
    };

    let bot = if existing.bot.revision_order > fetched.bot.revision_order {
        existing.bot.clone()
    } else {
        fetched.bot
    };

    let (existing_orphans, existing_turns) = split_into_turns(existing.messages.clone());
    let (fetched_orphans, fetched_turns) = split_into_turns(fetched.messages);

    // Fallback when neither thread carries User-anchored turns (e.g. minimal unit fixtures).
    if existing_turns.is_empty() && fetched_turns.is_empty() {
        let messages = match mode {
            ThreadMergeMode::PrependOlder => {
                let existing_ids: HashSet<&str> = existing_orphans
                    .iter()
                    .map(|m| m.message_id.as_str())
                    .collect();
                let mut combined: Vec<BotMessage> = fetched_orphans
                    .into_iter()
                    .filter(|m| !existing_ids.contains(m.message_id.as_str()))
                    .collect();
                combined.extend(existing_orphans);
                combined
            }
            ThreadMergeMode::Latest | ThreadMergeMode::PatchOlderPage { .. } => {
                merge_orphan_messages(&existing_orphans, fetched_orphans)
            }
        };
        let next_before = match mode {
            ThreadMergeMode::PrependOlder => fetched.next_before,
            ThreadMergeMode::PatchOlderPage { .. } => existing.next_before.clone(),
            ThreadMergeMode::Latest => existing.next_before.clone().or(fetched.next_before),
        };
        return BotThread {
            bot,
            messages,
            next_before,
            pending: fetched.pending.or_else(|| existing.pending.clone()),
        };
    }

    match mode {
        ThreadMergeMode::PrependOlder => {
            let existing_ids: HashSet<&str> =
                existing_turns.iter().map(|t| t.turn_id.as_str()).collect();
            let mut combined = Vec::with_capacity(fetched_turns.len() + existing_turns.len());
            for older in fetched_turns {
                if !existing_ids.contains(older.turn_id.as_str()) {
                    combined.push(older);
                }
            }
            combined.extend(existing_turns);
            let orphans = if fetched_orphans.is_empty() {
                existing_orphans
            } else {
                merge_orphan_messages(&existing_orphans, fetched_orphans)
            };
            BotThread {
                bot,
                messages: flatten_turns(orphans, combined),
                next_before: fetched.next_before,
                pending: existing.pending.clone().or(fetched.pending),
            }
        }
        ThreadMergeMode::PatchOlderPage { before_turn_id } => {
            if fetched_turns.is_empty() {
                return BotThread {
                    bot,
                    messages: existing.messages.clone(),
                    next_before: existing.next_before.clone(),
                    pending: fetched.pending.or_else(|| existing.pending.clone()),
                };
            }
            let existing_by_id: BTreeMap<&str, &TurnGroup> = existing_turns
                .iter()
                .map(|t| (t.turn_id.as_str(), t))
                .collect();
            let fetched_ids: HashSet<String> =
                fetched_turns.iter().map(|t| t.turn_id.clone()).collect();

            let anchor_idx = existing_turns
                .iter()
                .position(|t| t.turn_id == before_turn_id)
                .unwrap_or(existing_turns.len());

            let first_match_in_prefix = existing_turns[..anchor_idx]
                .iter()
                .position(|t| fetched_ids.contains(t.turn_id.as_str()));

            // Never let a mid-thread older-page patch expand past an unpaginated `next_before` boundary.
            let fetched_turns = if existing.next_before.is_some()
                && let Some(oldest) = existing_turns.first()
                && let Some(oldest_pos) = fetched_turns
                    .iter()
                    .position(|t| t.turn_id == oldest.turn_id)
            {
                fetched_turns.into_iter().skip(oldest_pos).collect()
            } else {
                fetched_turns
            };

            let mut combined = Vec::with_capacity(existing_turns.len() + fetched_turns.len());
            match first_match_in_prefix {
                Some(lo) => {
                    for t in &existing_turns[..lo] {
                        if !fetched_ids.contains(t.turn_id.as_str()) {
                            combined.push(t.clone());
                        }
                    }
                    let mut inserted: HashSet<String> = HashSet::new();
                    for incoming in fetched_turns {
                        inserted.insert(incoming.turn_id.clone());
                        if let Some(prev) = existing_by_id.get(incoming.turn_id.as_str()) {
                            combined.push(merge_turn_group(prev, incoming));
                        } else {
                            combined.push(incoming);
                        }
                    }
                    // Preserve any turn in [lo..anchor_idx] not seen by a lagging replica read.
                    for t in &existing_turns[lo..anchor_idx] {
                        if !inserted.contains(&t.turn_id) {
                            combined.push(t.clone());
                        }
                    }
                    for t in &existing_turns[anchor_idx..] {
                        if !inserted.contains(&t.turn_id) {
                            combined.push(t.clone());
                        }
                    }
                }
                None => {
                    for t in &existing_turns[..anchor_idx] {
                        combined.push(t.clone());
                    }
                    for incoming in fetched_turns {
                        if let Some(prev) = existing_by_id.get(incoming.turn_id.as_str()) {
                            combined.push(merge_turn_group(prev, incoming));
                        } else {
                            combined.push(incoming);
                        }
                    }
                    for t in &existing_turns[anchor_idx..] {
                        if !fetched_ids.contains(t.turn_id.as_str()) {
                            combined.push(t.clone());
                        }
                    }
                }
            }

            let pending = if fetched.pending.is_some() {
                fetched.pending
            } else if let Some(prev_pending) = &existing.pending
                && !fetched_ids.contains(prev_pending.as_str())
            {
                Some(prev_pending.clone())
            } else {
                None
            };

            BotThread {
                bot,
                messages: flatten_turns(existing_orphans, combined),
                next_before: existing.next_before.clone(),
                pending,
            }
        }
        ThreadMergeMode::Latest => {
            let existing_by_id: BTreeMap<&str, &TurnGroup> = existing_turns
                .iter()
                .map(|t| (t.turn_id.as_str(), t))
                .collect();
            // A disconnected latest page is not adjacent to the old window. Its
            // cursor is the only way to reach turns that arrived between the two.
            if fetched.next_before.is_some()
                && !fetched_turns.is_empty()
                && !fetched_turns
                    .iter()
                    .any(|turn| existing_by_id.contains_key(turn.turn_id.as_str()))
            {
                return BotThread {
                    bot,
                    messages: flatten_turns(fetched_orphans, fetched_turns),
                    next_before: fetched.next_before,
                    pending: fetched.pending,
                };
            }
            let fetched_ids: HashSet<String> =
                fetched_turns.iter().map(|t| t.turn_id.clone()).collect();

            let mut combined = Vec::with_capacity(existing_turns.len().max(fetched_turns.len()));
            let mut preserved_older_prefix = false;

            if let Some(first_fetched) = fetched_turns.first() {
                let first_overlap = existing_turns
                    .iter()
                    .position(|t| t.turn_id == first_fetched.turn_id);
                match first_overlap {
                    Some(idx) => {
                        for old in &existing_turns[..idx] {
                            if !fetched_ids.contains(&old.turn_id) {
                                preserved_older_prefix = true;
                                combined.push(old.clone());
                            }
                        }
                    }
                    None => {
                        for old in &existing_turns {
                            if !fetched_ids.contains(&old.turn_id)
                                && old.created_at_ms <= first_fetched.created_at_ms
                            {
                                preserved_older_prefix = true;
                                combined.push(old.clone());
                            }
                        }
                    }
                }
            }

            for incoming in fetched_turns {
                if let Some(prev) = existing_by_id.get(incoming.turn_id.as_str()) {
                    combined.push(merge_turn_group(prev, incoming));
                } else {
                    combined.push(incoming);
                }
            }

            // Preserve fresher write-returned tail turns a lagging replica read hasn't seen yet.
            let combined_ids: HashSet<String> =
                combined.iter().map(|t| t.turn_id.clone()).collect();
            if let Some(last_ts) = combined.last().map(|t| t.created_at_ms) {
                for old in &existing_turns {
                    if !combined_ids.contains(&old.turn_id) && old.created_at_ms >= last_ts {
                        combined.push(old.clone());
                    }
                }
            } else {
                combined.extend(existing_turns);
            }

            let next_before = if preserved_older_prefix {
                existing.next_before.clone()
            } else {
                fetched.next_before
            };

            let pending = if fetched.pending.is_some() {
                fetched.pending
            } else if let Some(prev_pending) = &existing.pending
                && !fetched_ids.contains(prev_pending.as_str())
            {
                Some(prev_pending.clone())
            } else {
                None
            };

            let orphans = merge_orphan_messages(&existing_orphans, fetched_orphans);
            BotThread {
                bot,
                messages: flatten_turns(orphans, combined),
                next_before,
                pending,
            }
        }
    }
}

pub fn merge_bot_thread(
    existing: Option<&BotThread>,
    fetched: BotThread,
    prepend_older: bool,
) -> BotThread {
    merge_bot_thread_with_mode(
        existing,
        fetched,
        if prepend_older {
            ThreadMergeMode::PrependOlder
        } else {
            ThreadMergeMode::Latest
        },
    )
}

#[derive(Clone, Debug, Default)]
pub struct OlderRefreshTargets {
    pub proposal_ids: HashSet<String>,
    pub ticket_ids: HashSet<String>,
    pub include_pending: bool,
}

impl OlderRefreshTargets {
    pub fn for_background_poll() -> Self {
        Self::default()
    }

    pub fn for_explicit_refresh() -> Self {
        Self {
            include_pending: true,
            ..Self::default()
        }
    }

    pub fn for_proposal(proposal_id: &str) -> Self {
        let mut targets = Self::default();
        targets.proposal_ids.insert(proposal_id.to_owned());
        targets
    }

    pub fn for_ticket(ticket_id: &str) -> Self {
        let mut targets = Self::default();
        targets.ticket_ids.insert(ticket_id.to_owned());
        targets
    }

    pub fn with_uncertain_writes(
        mut self,
        writes: &BTreeMap<WriteKey, WriteStatus>,
        bot_id: &str,
    ) -> Self {
        for (key, status) in writes {
            if let WriteKey::BotDecide {
                bot_id: k_bot,
                proposal_id,
            } = key
                && k_bot == bot_id
                && status.is_uncertain()
            {
                self.proposal_ids.insert(proposal_id.clone());
            }
        }
        self
    }
}

pub fn turn_ids_in_thread(thread: &BotThread) -> HashSet<String> {
    thread
        .messages
        .iter()
        .filter(|m| m.role == BotRole::User)
        .map(|m| m.message_id.clone())
        .collect()
}

fn turn_needs_older_refresh(turn: &TurnGroup, targets: &OlderRefreshTargets) -> bool {
    if turn.messages.len() == 1 && turn.messages[0].role == BotRole::User {
        return true;
    }
    turn.messages
        .iter()
        .flat_map(|m| m.proposals.iter())
        .any(|p| {
            if targets.proposal_ids.contains(&p.proposal_id) {
                return true;
            }
            if p.ticket_id
                .as_deref()
                .is_some_and(|tid| targets.ticket_ids.contains(tid))
            {
                return true;
            }
            match p.state {
                ProposalState::Dispatching => true,
                ProposalState::Linked => {
                    p.ticket.is_none()
                        || p.ticket
                            .as_ref()
                            .is_some_and(|t| t.state == TicketState::Open)
                }
                ProposalState::Pending => targets.include_pending,
                ProposalState::Dismissed => false,
            }
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OlderPageRefreshPlan {
    pub before: String,
    pub limit: usize,
}

/// Picks the next `before` user-message-ID cursor and bounded `limit` to refresh an already-loaded
/// older page containing an active or targeted proposal not covered by `covered_turn_ids`.
/// Caps `limit` to `idx + 1` so refreshing near the oldest loaded turn never pulls unloaded history
/// past `thread.next_before`.
pub fn next_older_refresh_cursor(
    thread: &BotThread,
    covered_turn_ids: &HashSet<String>,
    visited_cursors: &HashSet<String>,
    targets: &OlderRefreshTargets,
    max_page_limit: usize,
) -> Option<OlderPageRefreshPlan> {
    let (_, turns) = split_into_turns(thread.messages.clone());
    if turns.len() < 2 {
        return None;
    }
    let cap = max_page_limit.max(1);
    for idx in (0..turns.len() - 1).rev() {
        let turn = &turns[idx];
        if covered_turn_ids.contains(&turn.turn_id) {
            continue;
        }
        if !turn_needs_older_refresh(turn, targets) {
            continue;
        }
        let cursor = &turns[idx + 1].turn_id;
        if !visited_cursors.contains(cursor) {
            return Some(OlderPageRefreshPlan {
                before: cursor.clone(),
                limit: (idx + 1).min(cap).max(1),
            });
        }
    }
    None
}

/// Returns true when bounded background polling should refresh read-only state (e.g. a bot reply
/// is pending, a proposal is dispatching/awaiting reconciliation, or an open ticket is running).
pub fn should_poll_active(state: &DesktopState) -> bool {
    if !state.connected {
        return false;
    }
    if let Some(bot_id) = state.selected_bot_id.as_deref()
        && let Some(thread) = state.bot_threads.get(bot_id)
    {
        if thread.pending.is_some() {
            return true;
        }
        let awaiting_proposal = thread
            .messages
            .iter()
            .flat_map(|m| m.proposals.iter())
            .any(|p| match p.state {
                ProposalState::Dispatching => true,
                ProposalState::Linked => {
                    p.ticket.is_none()
                        || p.ticket
                            .as_ref()
                            .is_some_and(|t| t.state == TicketState::Open)
                }
                ProposalState::Pending | ProposalState::Dismissed => false,
            });
        if awaiting_proposal {
            return true;
        }
    }
    if state
        .selected_ticket
        .as_ref()
        .is_some_and(|t| t.state == TicketState::Open)
    {
        return true;
    }
    state.tickets.iter().any(|t| t.state == TicketState::Open)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{BotDirectState, DirectFallbackMode};
    use vibeface_client::BotRole;

    fn sample_node(id: &str, name: &str, local: bool, online: bool) -> NodeInfo {
        NodeInfo {
            device_id: id.into(),
            name: name.into(),
            local,
            online,
            revoked: false,
            max_seq: 1,
            head_hash: String::new(),
            capabilities: None,
        }
    }

    fn sample_bot(id: &str, name: &str, rev: &str, updated_at_ms: i64) -> BotProfile {
        BotProfile {
            call_ref: "create".into(),
            bot_id: id.into(),
            name: name.into(),
            instructions: String::new(),
            memory: String::new(),
            project: String::new(),
            agent: "codex".into(),
            model: None,
            target_node: None,
            cwd: "/workspace".into(),
            revision: rev.into(),
            revision_order: rev.into(),
            updated_at_ms,
        }
    }

    fn sample_draft() -> TicketDraft {
        TicketDraft {
            depends_on: Vec::new(),
            title: "Run tests".into(),
            prompt: "Run unit tests".into(),
            cwd: "/repo".into(),
            target_node: Some("node-alpha-0001".into()),
            agent: "codex".into(),
            model: None,
        }
    }

    fn sample_summary(id: &str, state: TicketState, updated_at_ms: i64) -> TicketSummary {
        TicketSummary {
            ticket_id: id.into(),
            call_ref: "ref-1".into(),
            title: "Run tests".into(),
            target_node: "node-alpha-0001".into(),
            dispatcher: "client-1".into(),
            agent: "codex".into(),
            model: None,
            cwd: "/repo".into(),
            state,
            outcome: if state == TicketState::Finished {
                Some(TicketOutcome::Completed)
            } else {
                None
            },
            failure_reason: None,
            cancel_reason: None,
            created_at_ms: 100,
            updated_at_ms,
            finished_at_ms: (state == TicketState::Finished).then_some(updated_at_ms),
        }
    }

    #[test]
    fn composer_submit_key_honors_shift_and_ime() {
        assert!(submit_key(false, false, false));
        assert!(!submit_key(true, false, false));
        assert!(!submit_key(false, false, true));
        assert!(!submit_key(true, true, true));
    }

    #[test]
    fn target_resolution_never_silently_falls_back() {
        let nodes = vec![
            sample_node("node-local-1111", "MacBook", true, true),
            sample_node("node-remote-2222", "Server", false, false),
        ];

        assert_eq!(
            resolve_ticket_target(Some("node-local-1111"), &nodes, Some("node-local-1111")),
            ResolvedTarget::MatchedOnline {
                node_id: "node-local-1111".into(),
                name: "MacBook".into(),
            }
        );

        let offline =
            resolve_ticket_target(Some("node-remote-2222"), &nodes, Some("node-local-1111"));
        assert!(matches!(offline, ResolvedTarget::MatchedOffline { .. }));
        assert!(offline.is_warning());
        assert!(offline.can_dispatch());

        let missing =
            resolve_ticket_target(Some("node-missing-9999"), &nodes, Some("node-local-1111"));
        assert_eq!(
            missing,
            ResolvedTarget::UnmatchedExplicit {
                node_id: "node-missing-9999".into()
            }
        );
        assert!(!missing.can_dispatch());

        let default_target = resolve_ticket_target(None, &nodes, Some("node-local-1111"));
        assert!(matches!(
            default_target,
            ResolvedTarget::DefaultConnectedOnline { .. }
        ));
        assert!(default_target.can_dispatch());

        let empty_unresolved = resolve_ticket_target(None, &[], None);
        assert_eq!(empty_unresolved, ResolvedTarget::Unresolved);
        assert!(!empty_unresolved.can_dispatch());
    }

    #[test]
    fn draft_store_isolates_bots_networks_and_preserves_uncertain_call_ref() {
        let mut store = DraftStore::default();
        let bot_a = ChatTarget::Bot("bot-a".into());
        let bot_b = ChatTarget::Bot("bot-b".into());

        store.set_text("net-1::dev-1", &bot_a, "hello bot a".into());
        store.set_text("net-1::dev-1", &bot_b, "hello bot b".into());
        store.set_text("net-2::dev-1", &bot_a, "net-2 prompt".into());

        assert_eq!(store.text("net-1::dev-1", &bot_a), "hello bot a");
        assert_eq!(store.text("net-1::dev-1", &bot_b), "hello bot b");
        assert_eq!(store.text("net-2::dev-1", &bot_a), "net-2 prompt");

        let ref_1 = store.begin_submit("net-1::dev-1", &bot_a, "hello bot a".into(), || {
            "uuid-1".into()
        });
        assert_eq!(ref_1, "uuid-1");
        store.mark_uncertain("net-1::dev-1", &bot_a, ref_1.clone());
        // Manual retry reuses the exact same call_ref and keeps user text.
        let ref_2 = store.begin_submit("net-1::dev-1", &bot_a, "hello bot a".into(), || {
            "uuid-2".into()
        });
        assert_eq!(ref_2, "uuid-1");
        assert_eq!(store.text("net-1::dev-1", &bot_a), "hello bot a");

        // User edits text while send is in flight: confirm_accepted must not clobber newer text.
        store.set_text("net-1::dev-1", &bot_a, "follow up draft".into());
        assert!(!store.confirm_accepted("net-1::dev-1", &bot_a, Some("uuid-1")));
        assert_eq!(store.text("net-1::dev-1", &bot_a), "follow up draft");

        // Switching networks clears only the previous scope's drafts.
        store.clear_network("net-1::dev-1");
        assert_eq!(store.text("net-1::dev-1", &bot_a), "");
        assert_eq!(store.text("net-2::dev-1", &bot_a), "net-2 prompt");
    }

    #[test]
    fn write_guard_freezes_full_payload_requires_same_node_reconcile_and_blocks_blind_retry() {
        let mut writes = BTreeMap::new();
        let send_payload = FrozenWritePayload::BotSend(BotSendRequest {
            work: None,
            bot_id: "bot-1".into(),
            content: "create deployment ticket".into(),
            call_ref: "ref-ticket-intent".into(),
            intent: vibeface_client::BotIntent::Ticket,
        });
        let key = send_payload.write_key();

        let frozen = begin_new_write(&mut writes, send_payload, "node-a".into(), 1).unwrap();
        // Duplicate submit while in-flight is rejected.
        assert!(
            begin_new_write(
                &mut writes,
                FrozenWritePayload::BotSend(BotSendRequest {
                    work: None,
                    bot_id: "bot-1".into(),
                    content: "different".into(),
                    call_ref: "ref-other".into(),
                    intent: vibeface_client::BotIntent::Chat,
                }),
                "node-a".into(),
                1,
            )
            .is_err()
        );

        finish_write_err(&mut writes, key.clone(), frozen, false, "timeout".into());
        assert!(writes.get(&key).unwrap().is_uncertain());
        // Cannot discard an unreconciled uncertain write.
        assert!(discard_write_if_allowed(&mut writes, &key).is_err());
        // Cannot blindly retry before querying/reconciling.
        assert!(begin_manual_retry(&mut writes, &key, Some("node-a"), 1).is_err());

        // Reconciling on a different Node does NOT permit retry when not found.
        begin_reconcile(&mut writes, &key, 1).unwrap();
        finish_reconcile_not_found(&mut writes, &key, Some("node-b"), None);
        assert!(!writes.get(&key).unwrap().is_reconciled());
        assert!(begin_manual_retry(&mut writes, &key, Some("node-b"), 1).is_err());

        // Reconciling on the SAME accepting Node permits manual retry with EXACT frozen payload.
        begin_reconcile(&mut writes, &key, 1).unwrap();
        finish_reconcile_not_found(&mut writes, &key, Some("node-a"), None);
        assert!(writes.get(&key).unwrap().is_reconciled());
        // Switching away from accepting Node still refuses retry.
        assert!(begin_manual_retry(&mut writes, &key, Some("node-b"), 1).is_err());
        // Switching personal network generation invalidates the frozen request.
        assert!(begin_manual_retry(&mut writes, &key, Some("node-a"), 2).is_err());
        assert!(!writes.contains_key(&key));

        // Repeat with matching generation to verify BotIntent::Ticket is preserved verbatim.
        let frozen2 = begin_new_write(
            &mut writes,
            FrozenWritePayload::BotSend(BotSendRequest {
                work: None,
                bot_id: "bot-1".into(),
                content: "draft release".into(),
                call_ref: "ref-ticket-2".into(),
                intent: vibeface_client::BotIntent::Ticket,
            }),
            "node-a".into(),
            2,
        )
        .unwrap();
        finish_write_err(&mut writes, key.clone(), frozen2, false, "timeout".into());
        begin_reconcile(&mut writes, &key, 2).unwrap();
        finish_reconcile_not_found(&mut writes, &key, Some("node-a"), None);
        let retried = begin_manual_retry(&mut writes, &key, Some("node-a"), 2).unwrap();
        match &retried.payload {
            FrozenWritePayload::BotSend(req) => {
                assert_eq!(req.intent, vibeface_client::BotIntent::Ticket);
                assert_eq!(req.call_ref, "ref-ticket-2");
                assert_eq!(req.content, "draft release");
            }
            other => panic!("unexpected payload: {other:?}"),
        }

        // Disconnect converts in-flight writes into Uncertain instead of clearing busy.
        mark_in_flight_uncertain(&mut writes, "disconnected");
        assert!(writes.get(&key).unwrap().is_uncertain());
        assert!(!writes.get(&key).unwrap().is_reconciled());

        // Explicit refusal clears uncertain lock and permits discarding or fresh submit.
        finish_write_err(&mut writes, key.clone(), retried, true, "refused".into());
        assert!(discard_write_if_allowed(&mut writes, &key).is_ok());
        assert!(!writes.contains_key(&key));
    }

    #[test]
    fn incomplete_target_text_is_safe_to_display_before_validation() {
        assert_eq!(short_id("我的电脑"), "我的电脑");
        assert_eq!(short_id("一二三四五六七八九十号"), "一二三四五六七八九十");
        assert_eq!(short_id("1234567890abcdef"), "1234567890");
    }

    #[test]
    fn ticket_and_proposal_builders_freeze_concrete_target_node_and_reconcile_by_target_ref() {
        let nodes = vec![
            sample_node("node-local-1111", "MacBook", true, true),
            sample_node("node-remote-2222", "Server", false, true),
        ];
        // Draft omits explicit target_node -> resolves to connected default node and freezes it.
        let draft_default = build_ticket_draft("Deploy", "run deploy", "/repo", "", "codex", "")
            .expect("valid draft");
        assert_eq!(draft_default.target_node, None);
        let resolved = resolve_ticket_target(
            draft_default.target_node.as_deref(),
            &nodes,
            Some("node-local-1111"),
        );
        let req = build_ticket_create_request(&draft_default, "ref-tkt-1".into(), &resolved)
            .expect("concrete target frozen");
        assert_eq!(req.target_node.as_deref(), Some("node-local-1111"));
        assert_eq!(req.call_ref.as_deref(), Some("ref-tkt-1"));

        // Freeze into TicketRetry and verify retry cannot switch target even if form changes.
        let mut writes = BTreeMap::new();
        let retry_payload = FrozenWritePayload::TicketRetry {
            source_ticket_id: "tkt-old".into(),
            req: req.clone(),
        };
        let key = retry_payload.write_key();
        let frozen = begin_new_write(&mut writes, retry_payload, "node-local-1111".into(), 3)
            .expect("begin retry write");
        finish_write_err(&mut writes, key.clone(), frozen, false, "unknown".into());
        begin_reconcile(&mut writes, &key, 3).unwrap();
        finish_reconcile_not_found(&mut writes, &key, Some("node-local-1111"), None);
        let replayed = begin_manual_retry(&mut writes, &key, Some("node-local-1111"), 3).unwrap();
        match replayed.payload {
            FrozenWritePayload::TicketRetry {
                source_ticket_id,
                req: replayed_req,
            } => {
                assert_eq!(source_ticket_id, "tkt-old");
                assert_eq!(replayed_req.target_node.as_deref(), Some("node-local-1111"));
                assert_eq!(replayed_req.call_ref.as_deref(), Some("ref-tkt-1"));
            }
            other => panic!("unexpected payload: {other:?}"),
        }

        // Proposal dispatch also freezes concrete target_node for strict protocol validation.
        let decide_req = build_bot_decide_request(
            "bot-1".into(),
            "prop-1".into(),
            "ref-dec-1".into(),
            BotDecision::Dispatch,
            Some(draft_default),
            Some(&resolved),
        )
        .expect("decide request");
        assert_eq!(
            decide_req
                .draft
                .as_ref()
                .and_then(|d| d.target_node.as_deref()),
            Some("node-local-1111")
        );
        assert!(decide_req.validate().is_ok());

        // Ticket reconciliation matches by BOTH target_node and call_ref.
        let mut wrong_target = sample_summary("tkt-wrong", TicketState::Open, 200);
        wrong_target.target_node = "node-remote-2222".into();
        wrong_target.call_ref = "ref-tkt-1".into();
        let mut right_target = sample_summary("tkt-right", TicketState::Open, 210);
        right_target.target_node = "node-local-1111".into();
        right_target.call_ref = "ref-tkt-1".into();
        assert!(reconcile_ticket_match(&req, &[wrong_target.clone()]).is_none());
        assert_eq!(
            reconcile_ticket_match(&req, &[wrong_target, right_target])
                .map(|t| t.ticket_id.as_str()),
            Some("tkt-right")
        );
    }

    #[test]
    fn reconcile_matchers_cover_bot_create_update_send_and_decide() {
        let bot = BotProfile {
            call_ref: "ref-create".into(),
            bot_id: "bot-1".into(),
            name: "Ops".into(),
            instructions: String::new(),
            memory: String::new(),
            project: String::new(),
            agent: "codex".into(),
            model: None,
            target_node: None,
            cwd: "/repo".into(),
            revision: "rev-2".into(),
            revision_order: "rev-2".into(),
            updated_at_ms: 200,
        };
        let create_req = BotCreateRequest {
            call_ref: "ref-create".into(),
            name: "Ops".into(),
            ..Default::default()
        };
        assert_eq!(
            reconcile_bot_create_match(&create_req, std::slice::from_ref(&bot))
                .map(|b| b.bot_id.as_str()),
            Some("bot-1")
        );

        let mut update_applied = BotUpdateRequest {
            bot_id: "bot-1".into(),
            revision: "rev-1".into(),
            call_ref: "ref-create".into(),
            name: "Ops".into(),
            instructions: String::new(),
            memory: String::new(),
            project: String::new(),
            agent: "codex".into(),
            model: None,
            target_node: None,
            cwd: "/repo".into(),
        };
        assert!(matches!(
            reconcile_bot_update_match(&update_applied, &bot),
            BotUpdateReconcile::Applied(_)
        ));
        update_applied.call_ref = "ref-different".into();
        assert!(matches!(
            reconcile_bot_update_match(&update_applied, &bot),
            BotUpdateReconcile::Conflict(_)
        ));
        update_applied.revision = "rev-2".into();
        assert_eq!(
            reconcile_bot_update_match(&update_applied, &bot),
            BotUpdateReconcile::NotFound
        );

        let thread = BotThread {
            bot,
            messages: vec![
                BotMessage {
                    call_ref: Some("ref-send-1".into()),
                    message_id: "turn-1".into(),
                    role: BotRole::User,
                    content: "check".into(),
                    created_at_ms: 100,
                    proposals: vec![],
                },
                BotMessage {
                    call_ref: None,
                    message_id: "reply-turn-1".into(),
                    role: BotRole::Assistant,
                    content: "ok".into(),
                    created_at_ms: 110,
                    proposals: vec![BotProposal {
                        decision_ref: Some("ref-dec".into()),
                        proposal_id: "prop-1".into(),
                        draft: sample_draft(),
                        state: ProposalState::Dispatching,
                        ticket_id: Some("tkt-1".into()),
                        ticket: None,
                    }],
                },
            ],
            next_before: None,
            pending: None,
        };
        let send_req = BotSendRequest {
            work: None,
            bot_id: "bot-1".into(),
            content: "check".into(),
            call_ref: "ref-send-1".into(),
            intent: vibeface_client::BotIntent::Ticket,
        };
        assert!(reconcile_bot_send_match(&send_req, &thread));

        let decide_dispatch = BotDecideRequest {
            bot_id: "bot-1".into(),
            proposal_id: "prop-1".into(),
            call_ref: "ref-dec".into(),
            decision: BotDecision::Dispatch,
            draft: Some(sample_draft()),
        };
        assert_eq!(
            reconcile_bot_decide_match(&decide_dispatch, &thread),
            BotDecideReconcile::StillDispatching
        );
        let different_ref = BotDecideRequest {
            call_ref: "another-decision".into(),
            ..decide_dispatch.clone()
        };
        let dismiss = BotDecideRequest {
            decision: BotDecision::Dismiss,
            draft: None,
            ..decide_dispatch.clone()
        };
        for other in [different_ref, dismiss] {
            assert_eq!(
                reconcile_bot_decide_match(&other, &thread),
                BotDecideReconcile::Conflict
            );
            let mut writes = BTreeMap::new();
            let payload = FrozenWritePayload::BotDecide(other);
            let key = payload.write_key();
            let frozen = begin_new_write(&mut writes, payload, "node-1".into(), 1).unwrap();
            finish_write_err(&mut writes, key, frozen, false, "interrupted".into());
            assert_eq!(
                reconcile_proposal_writes(&mut writes, "bot-1", &thread),
                vec![("prop-1".into(), BotDecideReconcile::Conflict)]
            );
            assert!(writes.is_empty());
        }
        let decide_missing = BotDecideRequest {
            bot_id: "bot-1".into(),
            proposal_id: "prop-older-unloaded".into(),
            call_ref: "ref-dec-2".into(),
            decision: BotDecision::Dispatch,
            draft: Some(sample_draft()),
        };
        assert_eq!(
            reconcile_bot_decide_match(&decide_missing, &thread),
            BotDecideReconcile::ProposalMissing
        );
    }

    #[test]
    fn older_page_proposal_refresh_updates_card_preserves_cursor_and_inserts_terminal_report() {
        let bot = sample_bot("bot-1", "Ops Bot", "rev-1", 1000);
        let make_turn = |idx: usize, proposal: Option<BotProposal>, report: Option<BotMessage>| {
            let turn_id = format!("turn-{idx:03}");
            let ts = (idx as i64 + 1) * 100;
            let mut msgs = vec![
                BotMessage {
                    call_ref: Some(format!("ref-{idx}")),
                    message_id: turn_id.clone(),
                    role: BotRole::User,
                    content: format!("question {idx}"),
                    created_at_ms: ts,
                    proposals: vec![],
                },
                BotMessage {
                    call_ref: None,
                    message_id: format!("reply-{turn_id}"),
                    role: BotRole::Assistant,
                    content: format!("answer {idx}"),
                    created_at_ms: ts + 10,
                    proposals: proposal.into_iter().collect(),
                },
            ];
            if let Some(r) = report {
                msgs.push(r);
            }
            msgs
        };

        // 40 loaded turns (>32 latest window). Turn 3 holds a Pending proposal on an older page.
        let mut loaded_messages = Vec::new();
        for idx in 0..40 {
            let proposal = (idx == 3).then(|| BotProposal {
                decision_ref: None,
                proposal_id: "prop-old-3".into(),
                draft: sample_draft(),
                state: ProposalState::Pending,
                ticket_id: None,
                ticket: None,
            });
            loaded_messages.extend(make_turn(idx, proposal, None));
        }
        let mut thread = BotThread {
            bot: bot.clone(),
            messages: loaded_messages,
            next_before: None, // Already loaded to the beginning of history.
            pending: None,
        };

        // Latest page (turns 8..40, 32 turns) does NOT include turn 3, and carries next_before = turn-008.
        let latest_page = BotThread {
            bot: bot.clone(),
            messages: (8..40).flat_map(|i| make_turn(i, None, None)).collect(),
            next_before: Some("turn-008".into()),
            pending: None,
        };
        let covered = turn_ids_in_thread(&latest_page);
        thread = merge_bot_thread_with_mode(Some(&thread), latest_page, ThreadMergeMode::Latest);
        // Preserving older prefix must keep existing `next_before: None` instead of re-introducing turn-008.
        assert_eq!(thread.next_before, None);

        // Immediately after accepting prop-old-3, planner selects turn-004 as `before` cursor
        // and bounds limit to 4 (turns 0..=3) so unloaded history is never pulled.
        let mut visited = HashSet::new();
        let targets = OlderRefreshTargets::for_proposal("prop-old-3");
        let plan = next_older_refresh_cursor(&thread, &covered, &visited, &targets, 50).unwrap();
        assert_eq!(plan.before, "turn-004");
        assert_eq!(plan.limit, 4);
        visited.insert(plan.before);

        // Older page fetched with `before = turn-004` returns turns 0..=3 with prop-old-3 Linked (Open).
        let open_proposal = BotProposal {
            decision_ref: Some("ref-dec-3".into()),
            proposal_id: "prop-old-3".into(),
            draft: sample_draft(),
            state: ProposalState::Linked,
            ticket_id: Some("tkt-old-3".into()),
            ticket: Some(sample_summary("tkt-old-3", TicketState::Open, 50_000)),
        };
        let older_page_open = BotThread {
            bot: bot.clone(),
            messages: (0..=3)
                .flat_map(|i| make_turn(i, (i == 3).then(|| open_proposal.clone()), None))
                .collect(),
            next_before: None,
            pending: None,
        };
        let mut covered_after = covered.clone();
        covered_after.extend(turn_ids_in_thread(&older_page_open));
        thread = merge_bot_thread_with_mode(
            Some(&thread),
            older_page_open,
            ThreadMergeMode::PatchOlderPage {
                before_turn_id: "turn-004".into(),
            },
        );
        // No more reads needed once turn-003 is covered.
        assert_eq!(
            next_older_refresh_cursor(&thread, &covered_after, &visited, &targets, 50),
            None
        );

        // Verify proposal on older turn 3 is now Linked(Open) and polling stays active.
        let prop_open = thread
            .messages
            .iter()
            .flat_map(|m| m.proposals.iter())
            .find(|p| p.proposal_id == "prop-old-3")
            .unwrap();
        assert_eq!(prop_open.state, ProposalState::Linked);
        assert_eq!(prop_open.ticket.as_ref().unwrap().state, TicketState::Open);

        let mut desktop_state = DesktopState {
            connected: true,
            selected_bot_id: Some("bot-1".into()),
            ..Default::default()
        };
        desktop_state
            .bot_threads
            .insert("bot-1".into(), thread.clone());
        assert!(should_poll_active(&desktop_state));

        // Now the ticket finishes with a terminal report whose finished_at_ms is LATER than turn 39!
        let finished_proposal = BotProposal {
            decision_ref: Some("ref-dec-3".into()),
            proposal_id: "prop-old-3".into(),
            draft: sample_draft(),
            state: ProposalState::Linked,
            ticket_id: Some("tkt-old-3".into()),
            ticket: Some(sample_summary("tkt-old-3", TicketState::Finished, 999_999)),
        };
        let terminal_report = BotMessage {
            call_ref: None,
            message_id: "report-tkt-old-3".into(),
            role: BotRole::Assistant,
            content: "工单「Run tests」已完成\nAll green".into(),
            created_at_ms: 999_999,
            proposals: vec![],
        };
        let poll_plan = next_older_refresh_cursor(
            &thread,
            &covered,
            &HashSet::new(),
            &OlderRefreshTargets::for_background_poll(),
            50,
        )
        .unwrap();
        assert_eq!(poll_plan.before, "turn-004");
        assert_eq!(poll_plan.limit, 4);

        let older_page_done = BotThread {
            bot: bot.clone(),
            messages: (0..=3)
                .flat_map(|i| {
                    make_turn(
                        i,
                        (i == 3).then(|| finished_proposal.clone()),
                        (i == 3).then(|| terminal_report.clone()),
                    )
                })
                .collect(),
            next_before: None,
            pending: None,
        };
        thread = merge_bot_thread_with_mode(
            Some(&thread),
            older_page_done,
            ThreadMergeMode::PatchOlderPage {
                before_turn_id: "turn-004".into(),
            },
        );

        // Verify report-tkt-old-3 sits immediately after reply-turn-003 (not misplaced at the end).
        let reply_idx = thread
            .messages
            .iter()
            .position(|m| m.message_id == "reply-turn-003")
            .unwrap();
        assert_eq!(
            thread.messages[reply_idx + 1].message_id,
            "report-tkt-old-3"
        );
        assert_eq!(
            thread
                .messages
                .iter()
                .filter(|m| m.message_id == "report-tkt-old-3")
                .count(),
            1
        );

        // A subsequent latest-page refresh must keep report-tkt-old-3 inside turn-003 without duplicating it.
        let latest_again = BotThread {
            bot,
            messages: (8..40).flat_map(|i| make_turn(i, None, None)).collect(),
            next_before: Some("turn-008".into()),
            pending: None,
        };
        thread = merge_bot_thread_with_mode(Some(&thread), latest_again, ThreadMergeMode::Latest);
        let reply_idx_after = thread
            .messages
            .iter()
            .position(|m| m.message_id == "reply-turn-003")
            .unwrap();
        assert_eq!(
            thread.messages[reply_idx_after + 1].message_id,
            "report-tkt-old-3"
        );
        assert_eq!(
            thread
                .messages
                .iter()
                .filter(|m| m.message_id == "report-tkt-old-3")
                .count(),
            1
        );

        // Polling stops once the older proposal's ticket is terminal.
        desktop_state.bot_threads.insert("bot-1".into(), thread);
        assert!(!should_poll_active(&desktop_state));
    }

    #[test]
    fn logical_profile_order_wins_over_device_clock_and_activity_time() {
        let old = sample_bot("bot-1", "old", "rev-1", 9000);
        let fresh = sample_bot("bot-1", "edited", "rev-2", 100);
        let mut bots = vec![old.clone()];
        merge_bot_profile(&mut bots, fresh.clone());
        assert_eq!(bots[0].name, "edited");
        let mut writes = BTreeMap::from([(old.bot_id.clone(), old.clone())]);
        assert_eq!(
            merge_bot_list(vec![fresh.clone()], &mut writes),
            vec![fresh.clone()]
        );
        assert!(writes.is_empty());
        let thread = |bot| BotThread {
            bot,
            messages: vec![],
            next_before: None,
            pending: None,
        };
        let merged =
            merge_bot_thread_with_mode(Some(&thread(old)), thread(fresh), ThreadMergeMode::Latest);
        assert_eq!(merged.bot.name, "edited");
    }

    #[test]
    fn disjoint_history_windows_preserve_the_cursor_to_missing_turns() {
        let page = |start: i64, end: i64| BotThread {
            bot: sample_bot("bot", "Ops", "r1", 1),
            messages: (start..=end)
                .map(|i| BotMessage {
                    call_ref: None,
                    message_id: format!("u{i}"),
                    role: BotRole::User,
                    content: "question".into(),
                    created_at_ms: i,
                    proposals: vec![],
                })
                .collect(),
            next_before: (start > 1).then(|| format!("u{start}")),
            pending: None,
        };
        let mut history = merge_bot_thread(Some(&page(1, 4)), page(6, 7), false);
        history = merge_bot_thread(Some(&history), page(6, 7), false);
        for (start, end) in [(4, 5), (2, 3), (1, 1)] {
            assert_eq!(history.next_before, Some(format!("u{}", end + 1)));
            history = merge_bot_thread(Some(&history), page(start, end), true);
        }
        assert!(history.next_before.is_none());
        assert_eq!(
            history
                .messages
                .iter()
                .map(|m| m.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["u1", "u2", "u3", "u4", "u5", "u6", "u7"]
        );
    }

    #[test]
    fn unanswered_turn_on_an_older_page_is_a_refresh_target() {
        let thread = BotThread {
            bot: sample_bot("bot", "Ops", "v1", 1),
            messages: (1..=2)
                .map(|i| BotMessage {
                    call_ref: None,
                    message_id: format!("question-{i}"),
                    role: BotRole::User,
                    content: "question".into(),
                    created_at_ms: i,
                    proposals: vec![],
                })
                .collect(),
            next_before: None,
            pending: Some("question-1".into()),
        };
        let plan = next_older_refresh_cursor(
            &thread,
            &HashSet::from(["question-2".into()]),
            &HashSet::new(),
            &OlderRefreshTargets::for_background_poll(),
            50,
        )
        .unwrap();
        assert_eq!(plan.before, "question-2");
        assert_eq!(plan.limit, 1);
    }

    #[test]
    fn explicitly_refreshing_many_pending_pages_reaches_the_oldest_proposal() {
        let mut thread = BotThread {
            bot: sample_bot("bot-1", "Bot", "rev-1", 100),
            messages: vec![],
            next_before: None,
            pending: None,
        };
        for i in 0..8 {
            thread.messages.push(BotMessage {
                call_ref: None,
                message_id: format!("u-{i}"),
                role: BotRole::User,
                content: "draft".into(),
                created_at_ms: i,
                proposals: vec![],
            });
            thread.messages.push(BotMessage {
                call_ref: None,
                message_id: format!("reply-u-{i}"),
                role: BotRole::Assistant,
                content: "review".into(),
                created_at_ms: i,
                proposals: vec![BotProposal {
                    proposal_id: format!("p-{i}"),
                    draft: sample_draft(),
                    state: ProposalState::Pending,
                    ticket: None,
                    ticket_id: None,
                    decision_ref: None,
                }],
            });
        }
        let covered = HashSet::from(["u-7".to_owned()]);
        let mut visited = HashSet::new();
        while let Some(plan) = next_older_refresh_cursor(
            &thread,
            &covered,
            &visited,
            &OlderRefreshTargets::for_explicit_refresh(),
            1,
        ) {
            assert!(visited.insert(plan.before));
        }
        assert_eq!(visited.len(), 7);
        assert!(visited.contains("u-1"));
    }

    #[test]
    fn older_refresh_cursor_guards_against_repeated_cursors_and_bounds_reads() {
        let bot = sample_bot("bot-1", "Ops Bot", "rev-1", 1000);
        let mut msgs = Vec::new();
        for idx in 0..10 {
            let turn_id = format!("t-{idx}");
            msgs.push(BotMessage {
                call_ref: None,
                message_id: turn_id.clone(),
                role: BotRole::User,
                content: format!("q {idx}"),
                created_at_ms: idx as i64 * 10,
                proposals: vec![],
            });
            msgs.push(BotMessage {
                call_ref: None,
                message_id: format!("reply-{turn_id}"),
                role: BotRole::Assistant,
                content: format!("a {idx}"),
                created_at_ms: idx as i64 * 10 + 1,
                proposals: if idx == 1 || idx == 4 {
                    vec![BotProposal {
                        decision_ref: Some(format!("ref-{idx}")),
                        proposal_id: format!("p-{idx}"),
                        draft: sample_draft(),
                        state: ProposalState::Dispatching,
                        ticket_id: None,
                        ticket: None,
                    }]
                } else {
                    vec![]
                },
            });
        }
        let thread = BotThread {
            bot,
            messages: msgs,
            next_before: Some("t-0".into()),
            pending: None,
        };
        let covered: HashSet<String> = ["t-8", "t-9"].into_iter().map(String::from).collect();
        let mut visited = HashSet::new();
        let targets = OlderRefreshTargets::for_background_poll();

        // First picks cursor after newest active older turn (t-4 -> cursor t-5, limit 5).
        let c1 = next_older_refresh_cursor(&thread, &covered, &visited, &targets, 50).unwrap();
        assert_eq!(c1.before, "t-5");
        assert_eq!(c1.limit, 5);
        visited.insert(c1.before);

        // Even if t-4 wasn't covered, visited cursor t-5 is not repeated; advances to t-1 -> cursor t-2, limit 2.
        let c2 = next_older_refresh_cursor(&thread, &covered, &visited, &targets, 50).unwrap();
        assert_eq!(c2.before, "t-2");
        assert_eq!(c2.limit, 2);
        visited.insert(c2.before);

        // No unvisited cursors remain -> terminates cleanly.
        assert_eq!(
            next_older_refresh_cursor(&thread, &covered, &visited, &targets, 50),
            None
        );

        // Patching the oldest loaded turn never expands past an active `next_before` boundary.
        let boundary_patch = BotThread {
            bot: sample_bot("bot-1", "Ops Bot", "rev-1", 1000),
            messages: vec![
                BotMessage {
                    call_ref: None,
                    message_id: "t-unloaded".into(),
                    role: BotRole::User,
                    content: "unloaded".into(),
                    created_at_ms: 1,
                    proposals: vec![],
                },
                BotMessage {
                    call_ref: None,
                    message_id: "t-0".into(),
                    role: BotRole::User,
                    content: "q 0".into(),
                    created_at_ms: 0,
                    proposals: vec![],
                },
            ],
            next_before: Some("t-unloaded".into()),
            pending: None,
        };
        let patched = merge_bot_thread_with_mode(
            Some(&thread),
            boundary_patch,
            ThreadMergeMode::PatchOlderPage {
                before_turn_id: "t-1".into(),
            },
        );
        assert_eq!(patched.next_before.as_deref(), Some("t-0"));
        assert!(
            !patched
                .messages
                .iter()
                .any(|m| m.message_id == "t-unloaded")
        );
    }

    #[test]
    fn merge_bot_list_and_thread_protect_against_lagging_replica() {
        let mut recent = BTreeMap::new();
        let created = sample_bot("bot-new", "Ops Bot", "rev-2", 500);
        recent.insert(created.bot_id.clone(), created.clone());

        // Lagging replica doesn't have bot-new yet.
        let lagging = vec![sample_bot("bot-old", "Old Bot", "rev-1", 100)];
        let merged = merge_bot_list(lagging, &mut recent);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].bot_id, "bot-new");
        assert!(recent.contains_key("bot-new"));

        // Replica catches up to rev-2 -> evicts from recent cache.
        let caught_up = vec![
            sample_bot("bot-old", "Old Bot", "rev-1", 100),
            sample_bot("bot-new", "Ops Bot", "rev-2", 500),
        ];
        let merged2 = merge_bot_list(caught_up, &mut recent);
        assert_eq!(merged2.len(), 2);
        assert!(!recent.contains_key("bot-new"));

        // Thread merge must never downgrade a Linked proposal back to Pending.
        let linked_proposal = BotProposal {
            decision_ref: None,
            proposal_id: "prop-1".into(),
            draft: sample_draft(),
            state: ProposalState::Linked,
            ticket_id: Some("tkt-1".into()),
            ticket: Some(sample_summary("tkt-1", TicketState::Open, 300)),
        };
        let existing_thread = BotThread {
            bot: created.clone(),
            messages: vec![BotMessage {
                call_ref: None,
                message_id: "m-1".into(),
                role: BotRole::Assistant,
                content: "Draft ready".into(),
                created_at_ms: 200,
                proposals: vec![linked_proposal],
            }],
            next_before: Some("tok-1".into()),
            pending: None,
        };
        let stale_read = BotThread {
            bot: sample_bot("bot-new", "Ops Bot", "rev-1", 400),
            messages: vec![BotMessage {
                call_ref: None,
                message_id: "m-1".into(),
                role: BotRole::Assistant,
                content: "Draft ready".into(),
                created_at_ms: 200,
                proposals: vec![BotProposal {
                    decision_ref: None,
                    proposal_id: "prop-1".into(),
                    draft: sample_draft(),
                    state: ProposalState::Pending,
                    ticket_id: None,
                    ticket: None,
                }],
            }],
            next_before: Some("tok-1".into()),
            pending: None,
        };
        let merged_thread = merge_bot_thread(Some(&existing_thread), stale_read, false);
        assert_eq!(merged_thread.bot.revision, "rev-2");
        assert_eq!(
            merged_thread.messages[0].proposals[0].state,
            ProposalState::Linked
        );

        // Lagging read that has not observed the pending user message yet preserves `pending`.
        let with_pending = BotThread {
            bot: created.clone(),
            messages: vec![BotMessage {
                call_ref: None,
                message_id: "m-pending".into(),
                role: BotRole::User,
                content: "Check status".into(),
                created_at_ms: 900,
                proposals: vec![],
            }],
            next_before: None,
            pending: Some("m-pending".into()),
        };
        let lagging_empty = BotThread {
            bot: created,
            messages: vec![],
            next_before: None,
            pending: None,
        };
        let preserved = merge_bot_thread(Some(&with_pending), lagging_empty, false);
        assert_eq!(preserved.pending.as_deref(), Some("m-pending"));
        assert_eq!(preserved.messages.len(), 1);
    }

    #[test]
    fn bot_and_ticket_builders_validate_strict_contract() {
        assert!(
            build_bot_create_request("ref-1".into(), "  ", "", "", "", "codex", "", "", "")
                .is_err()
        );
        assert!(
            build_bot_create_request("ref-1".into(), "Dev", "", "", "", "unknown", "", "", "")
                .is_err()
        );
        let req = build_bot_create_request(
            "ref-1".into(),
            " Dev Bot ",
            " be helpful ",
            "",
            " vibeface ",
            "claude",
            "   ",
            "",
            "/repo",
        )
        .unwrap();
        assert_eq!(req.name, "Dev Bot");
        assert_eq!(req.agent, "claude");
        assert_eq!(req.model, None);
        assert_eq!(req.target_node, None);

        assert!(!can_retry_ticket(TicketState::Open));
        assert!(can_retry_ticket(TicketState::Finished));
        assert!(can_retry_ticket(TicketState::Cancelled));
    }

    #[test]
    fn network_and_device_switch_clears_scoped_bots_and_direct_fallback() {
        let mut state = DesktopState {
            network_id: Some("net-a".into()),
            client_device_id: Some("dev-1".into()),
            ..Default::default()
        };
        state.bots.push(sample_bot("b1", "Bot 1", "r1", 10));
        state.bot_direct.insert(
            "b1".into(),
            BotDirectState {
                endpoint: Some(BotDirectEndpoint::default()),
                mode: DirectFallbackMode::PreferDirect,
                key_loaded: true,
                ..Default::default()
            },
        );
        assert_eq!(state.network_scope_key(), "net-a::dev-1");
        assert!(state.bot_direct["b1"].should_use_direct(true));

        state.clear_network_scoped(
            Some("net-b".into()),
            Some("dev-2".into()),
            Some("node-b".into()),
        );
        assert_eq!(state.network_id.as_deref(), Some("net-b"));
        assert_eq!(state.client_device_id.as_deref(), Some("dev-2"));
        assert_eq!(state.network_scope_key(), "net-b::dev-2");
        assert!(state.bots.is_empty());
        assert!(state.bot_direct.is_empty());
    }

    #[test]
    fn https_endpoint_validation_enforces_https_and_clean_url() {
        let ok = validate_https_endpoint("https://api.openai.com/v1/", "gpt-4.1-mini").unwrap();
        assert_eq!(ok.api_base_url, "https://api.openai.com/v1");
        assert_eq!(ok.api_model, "gpt-4.1-mini");

        assert!(validate_https_endpoint("http://api.openai.com/v1", "gpt-4.1-mini").is_err());
        assert!(
            validate_https_endpoint("https://user:pass@api.openai.com/v1", "gpt-4.1-mini").is_err()
        );
        assert!(validate_https_endpoint("https://api.openai.com/v1?x=1", "gpt-4.1-mini").is_err());
        assert!(validate_https_endpoint("https://api.openai.com/v1#frag", "gpt-4.1-mini").is_err());
        assert!(validate_https_endpoint("https://api.openai.com/v1", "  ").is_err());
    }

    #[test]
    fn direct_context_skips_errors_and_reports_and_dedups_imported_pending_turns() {
        let bot = sample_bot("b1", "Ops Bot", "r1", 10);
        let messages = vec![
            BotMessage {
                call_ref: Some("ref-err".into()),
                message_id: "m1".into(),
                role: BotRole::User,
                content: "failed prompt".into(),
                created_at_ms: 1,
                proposals: vec![],
            },
            BotMessage {
                call_ref: None,
                message_id: "m2".into(),
                role: BotRole::Error,
                content: "node error".into(),
                created_at_ms: 2,
                proposals: vec![],
            },
            BotMessage {
                call_ref: None,
                message_id: "report-1".into(),
                role: BotRole::Assistant,
                content: "ticket report".into(),
                created_at_ms: 3,
                proposals: vec![],
            },
            BotMessage {
                call_ref: Some("local-imported".into()),
                message_id: "m3".into(),
                role: BotRole::User,
                content: "already imported".into(),
                created_at_ms: 4,
                proposals: vec![],
            },
            BotMessage {
                call_ref: None,
                message_id: "m4".into(),
                role: BotRole::Assistant,
                content: "imported answer".into(),
                created_at_ms: 5,
                proposals: vec![],
            },
        ];
        let pending = vec![
            PendingDirectTurn {
                call_ref: "local-imported".into(),
                content: "already imported".into(),
                reply: "imported answer".into(),
                created_at_ms: 4,
                issuer_node_id: Some("node-1".into()),
            },
            PendingDirectTurn {
                call_ref: "local-queued".into(),
                content: "offline q".into(),
                reply: "offline a".into(),
                created_at_ms: 6,
                issuer_node_id: None,
            },
        ];

        assert!(direct_turn_already_in_thread(&messages, "local-imported"));
        assert!(!direct_turn_already_in_thread(&messages, "local-queued"));
        let visible = visible_pending_direct_turns(&messages, &pending);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].call_ref, "local-queued");

        let ctx = build_direct_context(&bot, &messages, &pending, "next question");
        assert_eq!(ctx[0].role, "system");
        assert!(ctx[0].content.contains("Ops Bot"));
        assert!(ctx[0].content.contains("不能执行工具"));
        let contents: Vec<&str> = ctx.iter().skip(1).map(|m| m.content.as_str()).collect();
        assert_eq!(
            contents,
            vec![
                "already imported",
                "imported answer",
                "offline q",
                "offline a",
                "next question",
            ]
        );
    }

    #[test]
    fn a_changed_endpoint_requires_confirmation_for_an_existing_bot_draft() {
        let mut state = DesktopState::default();
        let mut drafts = DraftStore::default();
        let target = ChatTarget::Bot("b".into());
        let scope = state.network_scope_key();
        drafts.set_text(&scope, &target, "hello".into());
        assert!(!drafts.destination_changed(&state, "b"));
        state.bot_direct.insert(
            "b".into(),
            BotDirectState {
                key_loaded: true,
                endpoint: Some(BotDirectEndpoint::default()),
                ..Default::default()
            },
        );
        assert!(drafts.destination_changed(&state, "b"));
        let queued = state.direct_destination("b").cloned().unwrap();
        drafts.set_destination(&scope, "b", Some(queued.clone()));
        assert!(!drafts.destination_changed(&state, "b"));
        state
            .bot_direct
            .get_mut("b")
            .unwrap()
            .endpoint
            .as_mut()
            .unwrap()
            .api_model = "other".into();
        assert_ne!(state.direct_destination("b"), Some(&queued));
        assert!(drafts.destination_changed(&state, "b"));
        state.bot_direct.get_mut("b").unwrap().endpoint = Some(queued);
        state.connected = true;
        assert!(drafts.destination_changed(&state, "b"));
        assert_eq!(drafts.text(&scope, &target), "hello");
    }

    #[test]
    fn direct_fallback_state_only_routes_direct_when_authorized_and_applicable() {
        let mut state = BotDirectState::default();
        assert!(!state.should_use_direct(false));
        assert!(!state.should_use_direct(true));

        state.endpoint = Some(BotDirectEndpoint::default());
        assert!(!state.should_use_direct(false));

        state.key_loaded = true;
        assert!(state.should_use_direct(false));
        assert!(!state.should_use_direct(true));

        state.mode = DirectFallbackMode::PreferDirect;
        assert!(state.should_use_direct(true));
        assert!(state.should_use_direct(false));
    }
}
