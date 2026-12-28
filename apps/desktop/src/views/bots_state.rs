//! Pure state management, validation, draft isolation, write guards, and replica-lag merge
//! helpers for persistent Bots and Tickets on Vibeface Desktop.
use crate::ui::{ChatTarget, DesktopState, WriteKey, WriteStatus};
use std::collections::{BTreeMap, HashSet};
use vibeface_client::{
    BotCreateRequest, BotMessage, BotProfile, BotProposal, BotThread, BotUpdateRequest, NodeInfo,
    ProposalState, TicketCreateRequest, TicketDraft, TicketOutcome, TicketState, TicketSummary,
};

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
    if !resolved_target.can_dispatch() {
        return Err(resolved_target.label());
    }
    Ok(TicketCreateRequest {
        title: draft.title.clone(),
        prompt: draft.prompt.clone(),
        cwd: draft.cwd.clone(),
        target_node: draft.target_node.clone(),
        agent: Some(draft.agent.clone()),
        model: draft.model.clone(),
        effort: None,
        isolation: None,
        call_ref: Some(call_ref),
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
    /// Only allow dispatch when a concrete target node is explicitly resolved (never silently
    /// fall back to an unknown or unverified node).
    pub fn can_dispatch(&self) -> bool {
        matches!(
            self,
            Self::MatchedOnline { .. }
                | Self::MatchedOffline { .. }
                | Self::DefaultConnectedOnline { .. }
                | Self::DefaultConnectedOffline { .. }
        )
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
    &id[..id.len().min(10)]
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
        let scope = match target {
            ChatTarget::LocalAssistant => "local-device".to_owned(),
            ChatTarget::Bot(_) => network_scope.to_owned(),
        };
        DraftKey {
            network_scope: scope,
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
        self.entries.retain(|k, _| {
            matches!(k.target, ChatTarget::LocalAssistant) || k.network_scope != network_scope
        });
    }
}

/// Resolves the stable `call_ref` for a write slot: reuses an existing uncertain `call_ref`
/// without creating a duplicate operation, and allocates a fresh `call_ref` after explicit
/// refusals or on new writes.
pub fn next_call_ref(
    slot: &mut Option<String>,
    status: Option<&WriteStatus>,
    make_ref: impl FnOnce() -> String,
) -> String {
    if let Some(WriteStatus::Uncertain { call_ref, .. }) = status {
        *slot = Some(call_ref.clone());
        return call_ref.clone();
    }
    let fresh = make_ref();
    *slot = Some(fresh.clone());
    fresh
}

/// Guards writes against duplicate submissions while in-flight or awaiting reconciliation.
pub fn begin_write(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    key: WriteKey,
    call_ref: String,
    is_manual_retry: bool,
) -> Result<String, String> {
    match writes.get(&key) {
        Some(WriteStatus::InFlight { .. }) => Err("该操作正在提交中，请勿重复提交。".into()),
        Some(WriteStatus::Uncertain {
            call_ref: existing, ..
        }) => {
            if is_manual_retry {
                let reused = existing.clone();
                writes.insert(
                    key,
                    WriteStatus::InFlight {
                        call_ref: reused.clone(),
                    },
                );
                Ok(reused)
            } else {
                Err(
                    "上次提交结果未确认，请先刷新确认；如确认未生效请显式使用原 call_ref 重试。"
                        .into(),
                )
            }
        }
        Some(WriteStatus::Refused { .. }) | None => {
            writes.insert(
                key,
                WriteStatus::InFlight {
                    call_ref: call_ref.clone(),
                },
            );
            Ok(call_ref)
        }
    }
}

pub fn finish_write_ok(writes: &mut BTreeMap<WriteKey, WriteStatus>, key: &WriteKey) {
    writes.remove(key);
}

pub fn finish_write_err(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    key: WriteKey,
    call_ref: String,
    is_refused: bool,
    message: String,
) {
    if is_refused {
        writes.insert(key, WriteStatus::Refused { message });
    } else {
        writes.insert(key, WriteStatus::Uncertain { call_ref, message });
    }
}

/// Clears uncertain proposal write locks once a freshly read thread confirms the proposal is no
/// longer `Pending`.
pub fn reconcile_proposal_writes(
    writes: &mut BTreeMap<WriteKey, WriteStatus>,
    bot_id: &str,
    thread: &BotThread,
) {
    let decided_ids: HashSet<&str> = thread
        .messages
        .iter()
        .flat_map(|m| m.proposals.iter())
        .filter(|p| p.state != ProposalState::Pending)
        .map(|p| p.proposal_id.as_str())
        .collect();
    writes.retain(|key, status| match key {
        WriteKey::BotDecide {
            bot_id: k_bot,
            proposal_id,
        } if k_bot == bot_id && decided_ids.contains(proposal_id.as_str()) => !matches!(
            status,
            WriteStatus::Uncertain { .. } | WriteStatus::Refused { .. }
        ),
        _ => true,
    });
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
        call_ref: incoming.call_ref,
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
        if fresh.updated_at_ms >= existing.updated_at_ms {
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
            if bot.revision == written.revision || bot.updated_at_ms > written.updated_at_ms {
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

/// Merges a fetched `BotThread` with existing client state:
/// - When `prepend_older` is true, prepends older paginated messages before existing messages.
/// - When `prepend_older` is false, preserves previously loaded older prefix messages and guards
///   against lagging replica reads downgrading fresher bot profiles, newly written messages, or
///   higher-rank proposal states.
pub fn merge_bot_thread(
    existing: Option<&BotThread>,
    fetched: BotThread,
    prepend_older: bool,
) -> BotThread {
    let Some(existing) = existing else {
        return fetched;
    };

    let bot = if existing.bot.updated_at_ms > fetched.bot.updated_at_ms {
        existing.bot.clone()
    } else {
        fetched.bot
    };

    if prepend_older {
        let mut combined = Vec::with_capacity(fetched.messages.len() + existing.messages.len());
        let existing_ids: HashSet<&str> = existing
            .messages
            .iter()
            .map(|m| m.message_id.as_str())
            .collect();
        for older in fetched.messages {
            if !existing_ids.contains(older.message_id.as_str()) {
                combined.push(older);
            }
        }
        combined.extend(existing.messages.iter().cloned());
        return BotThread {
            bot,
            messages: combined,
            next_before: fetched.next_before,
            pending: existing.pending.clone().or(fetched.pending),
        };
    }

    let existing_by_id: BTreeMap<&str, &BotMessage> = existing
        .messages
        .iter()
        .map(|m| (m.message_id.as_str(), m))
        .collect();
    let fetched_ids: HashSet<String> = fetched
        .messages
        .iter()
        .map(|m| m.message_id.clone())
        .collect();

    let first_fetched_ts = fetched.messages.first().map(|m| m.created_at_ms);

    let mut merged = Vec::with_capacity(existing.messages.len().max(fetched.messages.len()));
    // Preserve any earlier paginated messages that predate the fetched latest window.
    if let Some(cutoff_ts) = first_fetched_ts {
        for old in &existing.messages {
            if !fetched_ids.contains(old.message_id.as_str()) && old.created_at_ms <= cutoff_ts {
                merged.push(old.clone());
            }
        }
    }

    for msg in fetched.messages {
        if let Some(prev) = existing_by_id.get(msg.message_id.as_str()) {
            merged.push(merge_message(prev, msg));
        } else {
            merged.push(msg);
        }
    }

    // Preserve any fresher write-returned tail messages that a lagging replica read hasn't seen yet.
    if let Some(last_fetched_ts) = merged.last().map(|m| m.created_at_ms) {
        let merged_ids: HashSet<String> = merged.iter().map(|m| m.message_id.clone()).collect();
        for old in &existing.messages {
            if !merged_ids.contains(&old.message_id) && old.created_at_ms >= last_fetched_ts {
                merged.push(old.clone());
            }
        }
    } else {
        merged.extend(existing.messages.iter().cloned());
    }

    let next_before = if existing.next_before.is_some() && merged.len() > fetched_ids.len() {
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

    BotThread {
        bot,
        messages: merged,
        next_before,
        pending,
    }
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
    use crate::ui::LocalAssistantConfig;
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
            updated_at_ms,
        }
    }

    fn sample_draft() -> TicketDraft {
        TicketDraft {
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
        let local = ChatTarget::LocalAssistant;

        store.set_text("net-1", &bot_a, "hello bot a".into());
        store.set_text("net-1", &bot_b, "hello bot b".into());
        store.set_text("net-1", &local, "private local prompt".into());
        store.set_text("net-2", &bot_a, "net-2 prompt".into());

        assert_eq!(store.text("net-1", &bot_a), "hello bot a");
        assert_eq!(store.text("net-1", &bot_b), "hello bot b");
        assert_eq!(store.text("net-2", &bot_a), "net-2 prompt");
        assert_eq!(store.text("net-2", &local), "private local prompt");

        let ref_1 = store.begin_submit("net-1", &bot_a, "hello bot a".into(), || "uuid-1".into());
        assert_eq!(ref_1, "uuid-1");
        store.mark_uncertain("net-1", &bot_a, ref_1.clone());
        // Manual retry reuses the exact same call_ref and keeps user text.
        let ref_2 = store.begin_submit("net-1", &bot_a, "hello bot a".into(), || "uuid-2".into());
        assert_eq!(ref_2, "uuid-1");
        assert_eq!(store.text("net-1", &bot_a), "hello bot a");

        // User edits text while send is in flight: confirm_accepted must not clobber newer text.
        store.set_text("net-1", &bot_a, "follow up draft".into());
        assert!(!store.confirm_accepted("net-1", &bot_a, Some("uuid-1")));
        assert_eq!(store.text("net-1", &bot_a), "follow up draft");

        // Switching networks clears only network-scoped drafts, preserving local assistant.
        store.clear_network("net-1");
        assert_eq!(store.text("net-1", &bot_a), "");
        assert_eq!(store.text("net-2", &bot_a), "net-2 prompt");
        assert_eq!(store.text("net-1", &local), "private local prompt");
    }

    #[test]
    fn write_guard_blocks_duplicates_and_reuses_uncertain_call_ref() {
        let mut writes = BTreeMap::new();
        let key = WriteKey::BotSend("bot-1".into());

        let r1 = begin_write(&mut writes, key.clone(), "ref-a".into(), false).unwrap();
        assert_eq!(r1, "ref-a");
        assert!(begin_write(&mut writes, key.clone(), "ref-b".into(), false).is_err());

        finish_write_err(&mut writes, key.clone(), r1, false, "timeout".into());
        assert!(writes.get(&key).unwrap().is_uncertain());
        // Normal submit is blocked while uncertain.
        assert!(begin_write(&mut writes, key.clone(), "ref-c".into(), false).is_err());
        // Explicit manual retry reuses original call_ref.
        let r_retry = begin_write(&mut writes, key.clone(), "ref-ignored".into(), true).unwrap();
        assert_eq!(r_retry, "ref-a");

        // Explicit refusal unlocks normal submit with a new call_ref.
        finish_write_err(&mut writes, key.clone(), r_retry, true, "refused".into());
        let mut slot = Some("ref-a".into());
        let next_after_refusal = next_call_ref(&mut slot, writes.get(&key), || "ref-d".into());
        assert_eq!(next_after_refusal, "ref-d");
        let r_new = begin_write(&mut writes, key.clone(), next_after_refusal, false).unwrap();
        assert_eq!(r_new, "ref-d");
        finish_write_ok(&mut writes, &key);
        assert!(!writes.contains_key(&key));

        // Uncertain status forces next_call_ref to reuse the exact uncertain call_ref.
        let mut uncertain_slot = None;
        let uncertain = WriteStatus::Uncertain {
            call_ref: "ref-keep".into(),
            message: "timeout".into(),
        };
        assert_eq!(
            next_call_ref(&mut uncertain_slot, Some(&uncertain), || "ref-other".into()),
            "ref-keep"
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
    fn network_switch_clears_shared_data_and_local_key_never_serializes() {
        let mut state = DesktopState {
            network_id: Some("net-a".into()),
            ..Default::default()
        };
        state.bots.push(sample_bot("b1", "Bot 1", "r1", 10));
        state.assistant_config.api_key = "sk-memory-only-secret".into();

        let json = serde_json::to_string(&state.assistant_config).unwrap();
        assert!(!json.contains("sk-memory-only-secret"));
        let deserialized: LocalAssistantConfig = serde_json::from_str(&json).unwrap();
        assert!(deserialized.api_key.is_empty());

        state.clear_network_scoped(Some("net-b".into()), Some("node-b".into()));
        assert_eq!(state.network_id.as_deref(), Some("net-b"));
        assert!(state.bots.is_empty());
        assert_eq!(state.assistant_config.api_key, "sk-memory-only-secret");
    }
}
