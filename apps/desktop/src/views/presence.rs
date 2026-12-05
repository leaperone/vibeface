//! Reply presence, handoff strip, and delivery marks — faithful port of `packages/client/src/chat/presence.ts`.

#![allow(
    clippy::bool_comparison,
    clippy::cloned_ref_to_slice_refs,
    clippy::collapsible_if,
    clippy::double_ended_iterator_last,
    clippy::manual_range_contains,
    clippy::match_like_matches_macro,
    clippy::needless_lifetimes,
    clippy::question_mark,
    clippy::redundant_closure,
    clippy::type_complexity
)]

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const QUIET_AFTER_MS: i64 = 60_000;
const ELAPSED_AFTER_MS: i64 = 5_000;
const DELIVERED_GRACE_MS: i64 = 30_000;
const SLOW_DELIVERY_HINT_AFTER_MS: i64 = 12_000;
const REASSURE_AFTER_MS: i64 = 20_000;
const HANDOFF_RECAP_GRACE_MS: i64 = 12_000;

const BACKGROUND_REASSURANCE: &str = "后台处理中，可先离开，完成后会提醒";
const SLOW_DELIVERY_REASSURANCE: &str = "设备响应稍慢，不用重发";
const OFFLINE_HANDOFF_REASSURANCE: &str = "设备上线后会自动继续，不用重发";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyPresencePhase {
    Sending,
    Forwarding,
    Delivered,
    Held,
    Starting,
    Thinking,
    Tool,
    Summarizing,
    Landing,
    Quiet,
    Stopping,
    Offline,
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyPresence {
    pub phase: ReplyPresencePhase,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub since: Option<i64>,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffItem {
    pub work_id: String,
    pub title: String,
    pub device: String,
    pub state: String,
    pub step: String,
    pub active: bool,
    pub away: bool,
    pub stale: bool,
    pub since: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffSummary {
    pub items: Vec<HandoffItem>,
    pub reassurance: Option<String>,
    pub needs_clock: bool,
}

pub fn empty_handoffs() -> HandoffSummary {
    HandoffSummary {
        items: Vec::new(),
        reassurance: None,
        needs_clock: false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Online,
    Offline,
    Unreachable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mood {
    Idle,
    Thinking,
    Replying,
    Waiting,
    Asleep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMarkKind {
    Wait,
    Merge,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryMark {
    pub label: String,
    pub kind: DeliveryMarkKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerOutcome {
    Answered,
    Unfinished,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingDelivery {
    Saved,
    Uploading,
    Submitting,
    Accepted,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStage {
    EntryAccepted,
    OwnerAccepted,
    Submitting,
    ProviderAccepted,
    Associated,
    Refused,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingReceipt {
    pub stage: ReceiptStage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresencePending {
    pub message_id: String,
    pub created_at_ms: i64,
    pub delivery: PendingDelivery,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<PendingReceipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewestSent {
    pub message_id: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueHoldReason {
    ActiveTurn,
    SteeringSettlement,
    ProviderSerial,
    TaskLimit,
    MachineSlot,
    PendingCheck,
    BackendConfigPending,
    AttachmentPreparation,
    EarlierInput,
    ResourceConflict,
    StartRetry,
    BudgetExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStage {
    Validate,
    Install,
    Launch,
    Authentication,
    ModelList,
    SessionStart,
    TurnStart,
    Run,
    ReadBack,
    Interrupt,
    Compact,
    Handoff,
    Record,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRuntime {
    pub provider: String,
    pub stage: ProviderStage,
    pub attempted_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresenceJob {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<QueueHoldReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<TurnRuntime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_message_id: Option<String>,
    pub trigger: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressTool {
    pub item_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagerLiveProgress {
    pub conversation_id: String,
    pub trigger: String,
    pub at: i64,
    #[serde(default)]
    pub tools: Vec<ProgressTool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeLiveProgress {
    pub work_id: String,
    pub target_node: String,
    pub at: i64,
    #[serde(default)]
    pub tools: Vec<ProgressTool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveProgress {
    Manager(ManagerLiveProgress),
    Native(NativeLiveProgress),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkOutcome {
    Completed,
    Failed,
    Interrupted,
    Rejected,
    Unverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkPhase {
    Waiting,
    Started,
    Running,
    Interrupting,
    Finishing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkTarget {
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresenceWork {
    pub work_id: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<WorkOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatched_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<WorkTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffWork {
    pub work_id: String,
    pub target_node: String,
    pub title: String,
    pub state: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<WorkOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<WorkPhase>,
    pub dispatched_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeInfo {
    pub device_id: String,
    pub online: bool,
    pub revoked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_connected: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryMessageRef {
    pub message_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptRoleMessage {
    pub role: String,
    pub created_at_ms: i64,
}

fn in_job_group(group: &str, state: &str) -> bool {
    const UNFINISHED: &[&str] = &[
        "pending_delivery",
        "queued",
        "steering",
        "claimed",
        "running",
        "cancelling",
    ];
    const REPLYING: &[&str] = &["claimed", "steering", "running", "cancelling"];
    const PRODUCED: &[&str] = &["publishing", "completed", "failed", "interrupted"];
    match group {
        "unfinished" => UNFINISHED.contains(&state),
        "replying" => REPLYING.contains(&state),
        "produced" => PRODUCED.contains(&state),
        _ => false,
    }
}

fn hold_label(reason: QueueHoldReason) -> &'static str {
    match reason {
        QueueHoldReason::ActiveTurn => "等上一条回复完成",
        QueueHoldReason::SteeringSettlement => "等补充的话并入当前回复",
        QueueHoldReason::BackendConfigPending => "等当前回复完成后切换设置",
        QueueHoldReason::EarlierInput => "等前面的消息先发出",
        QueueHoldReason::ProviderSerial => "等待 AI 空闲",
        QueueHoldReason::TaskLimit => "等待 Bot 任务名额",
        QueueHoldReason::MachineSlot => "等待设备运行名额",
        QueueHoldReason::PendingCheck => "等待确认上一轮结果",
        QueueHoldReason::AttachmentPreparation => "正在准备附件",
        QueueHoldReason::ResourceConflict => "等待正在使用的工作目录释放",
        QueueHoldReason::StartRetry => "启动没成功，稍后自动重试",
        QueueHoldReason::BudgetExhausted => "等待每日自动回合额度恢复",
    }
}

fn provider_display_name(provider: &str) -> &str {
    match provider {
        "codex" => "Codex",
        "cursor" => "Cursor",
        "claude" => "Claude Code",
        "pi" => "pi",
        "opencode" => "opencode",
        _ => provider,
    }
}

fn is_starting_stage(stage: ProviderStage) -> bool {
    matches!(
        stage,
        ProviderStage::Validate
            | ProviderStage::Install
            | ProviderStage::Launch
            | ProviderStage::Authentication
            | ProviderStage::ModelList
            | ProviderStage::SessionStart
            | ProviderStage::TurnStart
    )
}

fn tool_label(name: &str) -> &str {
    match name {
        "command" => "正在运行命令",
        "file change" => "正在修改文件",
        "web search" => "正在联网搜索",
        "codex" => "正在交给 Codex",
        "dispatch_work" | "track_work" => "正在交接任务",
        "message_bot" => "正在联系其他 Bot",
        "fetch_url" => "正在读取网页",
        "recall" => "正在查阅记忆",
        _ => "正在使用工具",
    }
}

fn work_phase_label(phase: WorkPhase) -> &'static str {
    match phase {
        WorkPhase::Waiting => "等待目录空闲",
        WorkPhase::Started => "刚开始处理",
        WorkPhase::Running => "正在处理中",
        WorkPhase::Interrupting => "正在停止",
        WorkPhase::Finishing => "正在收尾",
    }
}

fn elapsed_label(ms: i64) -> String {
    let seconds = (ms / 1000).max(0);
    if seconds < 60 {
        return format!("{seconds} 秒");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes} 分 {} 秒", seconds % 60);
    }
    format!("{} 小时 {} 分", minutes / 60, minutes % 60)
}

fn awaits_delivery(item: &PresencePending) -> bool {
    if item.rejected.is_some() {
        return false;
    }
    if item.delivery == PendingDelivery::Unknown {
        return false;
    }
    match item.receipt.as_ref().map(|r| r.stage) {
        Some(ReceiptStage::Refused) | Some(ReceiptStage::Unknown) => false,
        _ => true,
    }
}

pub fn reply_connection(online: bool, reachable: Option<bool>) -> ConnectionState {
    if !online {
        ConnectionState::Offline
    } else if reachable == Some(false) {
        ConnectionState::Unreachable
    } else {
        ConnectionState::Online
    }
}

pub fn pending_on_the_way<'a>(
    pending: &'a [PresencePending],
    messages: &[HistoryMessageRef],
) -> Vec<&'a PresencePending> {
    pending
        .iter()
        .filter(|item| {
            awaits_delivery(item)
                && !messages
                    .iter()
                    .any(|message| message.message_id == item.message_id)
        })
        .collect()
}

pub fn presence_own_row(presence: Option<&ReplyPresence>, streaming: bool) -> bool {
    let Some(presence) = presence else {
        return false;
    };
    !streaming
        || matches!(
            presence.phase,
            ReplyPresencePhase::Sending
                | ReplyPresencePhase::Forwarding
                | ReplyPresencePhase::Delivered
                | ReplyPresencePhase::Held
        )
}

fn background_hint(since: Option<i64>, now_ms: i64) -> Option<String> {
    since
        .filter(|since| now_ms - since >= REASSURE_AFTER_MS)
        .map(|_| BACKGROUND_REASSURANCE.to_string())
}

fn slow_delivery_hint(since: i64, now_ms: i64) -> Option<String> {
    (now_ms - since >= SLOW_DELIVERY_HINT_AFTER_MS).then(|| SLOW_DELIVERY_REASSURANCE.to_string())
}

fn job_since(
    job: &PresenceJob,
    sent_at: &dyn Fn(&str) -> Option<i64>,
    works: Option<&[PresenceWork]>,
) -> Option<i64> {
    let work_trigger_id = job.trigger.strip_prefix("work:").map(str::to_string);
    let work_question = job.trigger.starts_with("work_question:");
    let related_work = work_trigger_id
        .as_deref()
        .and_then(|id| works.and_then(|items| items.iter().find(|item| item.work_id == id)));
    job.message_id
        .as_deref()
        .and_then(|id| sent_at(id))
        .or_else(|| related_work.and_then(|work| work.finished_at_ms))
        .or_else(|| {
            if work_trigger_id.is_some() || work_question {
                job.runtime.as_ref().map(|runtime| runtime.attempted_at_ms)
            } else {
                None
            }
        })
}

fn recap_label(outcome: Option<WorkOutcome>) -> &'static str {
    match outcome {
        Some(WorkOutcome::Completed) => "任务已完成，正在整理回复",
        Some(WorkOutcome::Failed) => "任务失败，正在整理回复",
        Some(WorkOutcome::Interrupted) => "任务已中断，正在整理回复",
        _ => "任务已结束，正在整理回复",
    }
}

fn reports_to_main_chat(work: &PresenceWork) -> bool {
    if let Some(trigger) = work.trigger.as_deref() {
        if trigger.starts_with("task:") || trigger.starts_with("assignment:") {
            return false;
        }
    }
    if let Some(target) = work.target.as_ref() {
        if target.kind != "bot_main" && target.kind != "routine" {
            return false;
        }
    }
    true
}

fn recent_finished_work(
    works: Option<&[PresenceWork]>,
    jobs: &[PresenceJob],
    latest_assistant_at: Option<i64>,
    now_ms: i64,
) -> Option<PresenceWork> {
    let works = works?;
    for work in works.iter().rev() {
        if !reports_to_main_chat(work) {
            continue;
        }
        let Some(finished_at) = work.finished_at_ms else {
            continue;
        };
        let Some(outcome) = work.outcome else {
            continue;
        };
        if matches!(outcome, WorkOutcome::Rejected | WorkOutcome::Unverified) {
            continue;
        }
        let age = now_ms - finished_at;
        if age < -5_000 || age >= HANDOFF_RECAP_GRACE_MS {
            continue;
        }
        if latest_assistant_at.is_some_and(|at| at >= finished_at) {
            continue;
        }
        let trigger = format!("work:{}", work.work_id);
        if jobs.iter().any(|job| job.trigger == trigger) {
            continue;
        }
        return Some(work.clone());
    }
    None
}

fn heard_of_manager<'a>(
    progress: &'a [LiveProgress],
    conversation_id: &str,
    trigger: &str,
) -> Option<&'a ManagerLiveProgress> {
    progress.iter().find_map(|item| match item {
        LiveProgress::Manager(live)
            if live.conversation_id == conversation_id && live.trigger == trigger =>
        {
            Some(live)
        }
        _ => None,
    })
}

pub struct ReplyPresenceInput<'a> {
    pub conversation_id: &'a str,
    pub pending: &'a [PresencePending],
    pub newest_sent: Option<&'a NewestSent>,
    pub jobs: &'a [PresenceJob],
    pub progress: &'a [LiveProgress],
    pub works: Option<&'a [PresenceWork]>,
    pub latest_assistant_at: Option<i64>,
    pub sent_at: &'a dyn Fn(&str) -> Option<i64>,
    pub connection: ConnectionState,
    pub now_ms: i64,
}

pub fn reply_presence(input: ReplyPresenceInput<'_>) -> Option<ReplyPresence> {
    let landed = |id: Option<&str>| id.is_some_and(|id| (input.sent_at)(id).is_some());
    let unfinished: Vec<_> = input
        .jobs
        .iter()
        .filter(|job| {
            in_job_group("unfinished", &job.state) && !landed(job.reply_message_id.as_deref())
        })
        .collect();
    let turns: Vec<_> = unfinished
        .iter()
        .copied()
        .filter(|job| in_job_group("replying", &job.state))
        .collect();
    let job = turns
        .iter()
        .find(|job| heard_of_manager(input.progress, input.conversation_id, &job.trigger).is_some())
        .copied()
        .or_else(|| turns.iter().find(|job| job.state != "steering").copied())
        .or_else(|| turns.first().copied())
        .or_else(|| unfinished.first().copied());
    if let Some(job) = job {
        let work_trigger_id = job.trigger.strip_prefix("work:").map(str::to_string);
        let work_question = job.trigger.starts_with("work_question:");
        let since = job_since(job, input.sent_at, input.works);
        if unfinished.iter().any(|item| item.state == "cancelling") {
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Stopping,
                label: "正在停止".into(),
                hint: None,
                since: None,
                active: false,
            });
        }
        if input.connection == ConnectionState::Offline {
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Offline,
                label: "本机已断线，重连后继续显示".into(),
                hint: None,
                since,
                active: false,
            });
        }
        if input.connection == ConnectionState::Unreachable {
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Unreachable,
                label: "Bot 所在设备暂时连不上".into(),
                hint: None,
                since,
                active: false,
            });
        }
        if !in_job_group("replying", &job.state) {
            let label = job
                .hold_reason
                .map(hold_label)
                .unwrap_or("排队中")
                .to_string();
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Held,
                label,
                hint: None,
                since,
                active: false,
            });
        }
        let live = heard_of_manager(input.progress, input.conversation_id, &job.trigger);
        let hint = background_hint(since, input.now_ms);
        if let Some(live) = live {
            if let Some(tool) = live.tools.last() {
                return Some(ReplyPresence {
                    phase: ReplyPresencePhase::Tool,
                    label: tool_label(&tool.name).to_string(),
                    hint,
                    since,
                    active: true,
                });
            }
        }
        if live.is_none() {
            if let Some(runtime) = job.runtime.as_ref() {
                match runtime.stage {
                    ProviderStage::Compact => {
                        return Some(ReplyPresence {
                            phase: ReplyPresencePhase::Starting,
                            label: "正在整理上下文".into(),
                            hint,
                            since,
                            active: true,
                        });
                    }
                    ProviderStage::Handoff => {
                        return Some(ReplyPresence {
                            phase: ReplyPresencePhase::Starting,
                            label: "正在交接上下文".into(),
                            hint,
                            since,
                            active: true,
                        });
                    }
                    ProviderStage::ReadBack => {
                        return Some(ReplyPresence {
                            phase: ReplyPresencePhase::Starting,
                            label: "正在确认进展".into(),
                            hint,
                            since,
                            active: true,
                        });
                    }
                    ProviderStage::Record => {
                        return Some(ReplyPresence {
                            phase: ReplyPresencePhase::Landing,
                            label: "正在整理回复".into(),
                            hint: None,
                            since,
                            active: true,
                        });
                    }
                    stage if is_starting_stage(stage) => {
                        let name = provider_display_name(&runtime.provider);
                        return Some(ReplyPresence {
                            phase: ReplyPresencePhase::Starting,
                            label: format!("正在启动 {name}"),
                            hint,
                            since,
                            active: true,
                        });
                    }
                    _ => {}
                }
            }
        }
        if let Some(live) = live {
            if input.now_ms - live.at >= QUIET_AFTER_MS {
                return Some(ReplyPresence {
                    phase: ReplyPresencePhase::Quiet,
                    label: "仍在处理，暂未收到新进展".into(),
                    hint: Some("可先离开，或查看动态".into()),
                    since,
                    active: false,
                });
            }
        }
        if let Some(work_id) = work_trigger_id {
            let related = input
                .works
                .and_then(|works| works.iter().find(|item| item.work_id == work_id));
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Summarizing,
                label: recap_label(related.and_then(|w| w.outcome)).to_string(),
                hint,
                since,
                active: true,
            });
        }
        if work_question {
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Thinking,
                label: "正在处理任务提问".into(),
                hint,
                since,
                active: true,
            });
        }
        return Some(ReplyPresence {
            phase: ReplyPresencePhase::Thinking,
            label: "思考中".into(),
            hint,
            since,
            active: true,
        });
    }
    if input.jobs.iter().any(|item| {
        in_job_group("produced", &item.state)
            && item.reply_message_id.is_some()
            && !landed(item.reply_message_id.as_deref())
            && landed(item.message_id.as_deref())
    }) {
        return Some(ReplyPresence {
            phase: ReplyPresencePhase::Landing,
            label: "正在取回回复".to_string(),
            hint: None,
            since: None,
            active: true,
        });
    }
    let sending = input
        .pending
        .iter()
        .filter(|item| awaits_delivery(item))
        .last();
    if let Some(sending) = sending {
        if input.connection == ConnectionState::Offline {
            let kept = matches!(
                sending.delivery,
                PendingDelivery::Saved | PendingDelivery::Uploading
            );
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Sending,
                label: if kept {
                    "本机已断线，重连后发送".into()
                } else {
                    "本机已断线，重连后继续显示".into()
                },
                hint: None,
                since: None,
                active: false,
            });
        }
        if sending.delivery == PendingDelivery::Accepted
            && sending
                .receipt
                .as_ref()
                .is_some_and(|r| r.stage == ReceiptStage::EntryAccepted)
        {
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Forwarding,
                label: "已收到，正转给负责设备".into(),
                hint: slow_delivery_hint(sending.created_at_ms, input.now_ms),
                since: Some(sending.created_at_ms),
                active: true,
            });
        }
        return if sending.delivery == PendingDelivery::Accepted {
            Some(ReplyPresence {
                phase: ReplyPresencePhase::Delivered,
                label: "已送达，等待处理".into(),
                hint: slow_delivery_hint(sending.created_at_ms, input.now_ms),
                since: Some(sending.created_at_ms),
                active: true,
            })
        } else {
            Some(ReplyPresence {
                phase: ReplyPresencePhase::Sending,
                label: "正在确认送达".into(),
                hint: None,
                since: Some(sending.created_at_ms),
                active: true,
            })
        };
    }
    if input.connection == ConnectionState::Online {
        if let Some(recap) = recent_finished_work(
            input.works,
            input.jobs,
            input.latest_assistant_at,
            input.now_ms,
        ) {
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Summarizing,
                label: recap_label(recap.outcome).to_string(),
                hint: None,
                since: recap.finished_at_ms,
                active: true,
            });
        }
    }
    if let Some(newest) = input.newest_sent {
        if (input.now_ms - newest.created_at_ms).abs() < DELIVERED_GRACE_MS
            && !input
                .jobs
                .iter()
                .any(|item| item.message_id.as_deref() == Some(newest.message_id.as_str()))
        {
            return Some(ReplyPresence {
                phase: ReplyPresencePhase::Delivered,
                label: "已送达，等待处理".into(),
                hint: slow_delivery_hint(newest.created_at_ms, input.now_ms),
                since: Some(newest.created_at_ms),
                active: true,
            });
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SummaryStep {
    state: SummaryStepState,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SummaryStepState {
    Done,
    Current,
    Pending,
}

fn parse_summary_steps(summary: &str) -> Option<Vec<SummaryStep>> {
    if summary.is_empty() {
        return None;
    }
    let mut steps = Vec::new();
    for line in summary.split(['\n', '\r']) {
        let (state, rest) = if let Some(rest) = line.strip_prefix("✓ ") {
            (SummaryStepState::Done, rest)
        } else if let Some(rest) = line.strip_prefix("→ ") {
            (SummaryStepState::Current, rest)
        } else if let Some(rest) = line.strip_prefix("· ") {
            (SummaryStepState::Pending, rest)
        } else {
            return None;
        };
        let text = rest.trim();
        if text.is_empty() {
            return None;
        }
        steps.push(SummaryStep {
            state,
            text: text.to_string(),
        });
    }
    Some(steps)
}

fn short_line(text: &str, limit: usize) -> String {
    let first = text
        .split(['\n', '\r'])
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first.len() > limit {
        let end = first
            .char_indices()
            .nth(limit.saturating_sub(1))
            .map(|(idx, _)| idx)
            .unwrap_or(first.len());
        format!("{}…", &first[..end])
    } else {
        first.to_string()
    }
}

const STOPPING_STATES: &[&str] = &["interrupting", "stop_waiting", "stop_timed_out"];

fn handoff_step(
    work: &HandoffWork,
    state: &str,
    away: bool,
    stale: bool,
    progress: &[LiveProgress],
) -> String {
    if away {
        return "离线，上线后开始".into();
    }
    if stale {
        return "连接断开，重连后更新".into();
    }
    if state == "dispatch_waiting" {
        return "正在转交设备".into();
    }
    if state == "accepted" {
        return "已接收，准备开始".into();
    }
    if state == "awaiting_children" {
        return "等待子任务完成".into();
    }
    if STOPPING_STATES.contains(&state) {
        return "正在停止".into();
    }
    if let Some(live) = progress.iter().find_map(|item| match item {
        LiveProgress::Native(native)
            if native.work_id == work.work_id && native.target_node == work.target_node =>
        {
            Some(native)
        }
        _ => None,
    }) {
        if let Some(tool) = live.tools.last() {
            return tool_label(&tool.name).to_string();
        }
    }
    if let Some(steps) = parse_summary_steps(&work.summary) {
        if let Some(current) = steps
            .iter()
            .find(|step| step.state == SummaryStepState::Current)
        {
            return short_line(&current.text, 48);
        }
        if let Some(next) = steps
            .iter()
            .find(|step| step.state == SummaryStepState::Pending)
        {
            return short_line(&next.text, 48);
        }
    } else {
        let summary = short_line(&work.summary, 48);
        if !summary.is_empty() {
            return summary;
        }
    }
    if let Some(phase) = work.phase {
        return work_phase_label(phase).to_string();
    }
    "正在处理中".into()
}

fn confirm_reason(work: &HandoffWork, nodes: &[NodeInfo]) -> Option<&'static str> {
    if work.state == "unverified" {
        return Some("unverified");
    }
    if work.outcome.is_some() || work.state == "finished" || work.state.starts_with("dispatch_") {
        return None;
    }
    let node = nodes.iter().find(|n| n.device_id == work.target_node)?;
    if node.revoked {
        return None;
    }
    if !node.online {
        return Some("offline");
    }
    if work.kind.as_deref() == Some("codex") && node.codex_connected == Some(false) {
        return Some("disconnected");
    }
    None
}

fn work_outcome_str(outcome: WorkOutcome) -> &'static str {
    match outcome {
        WorkOutcome::Completed => "completed",
        WorkOutcome::Failed => "failed",
        WorkOutcome::Interrupted => "interrupted",
        WorkOutcome::Rejected => "rejected",
        WorkOutcome::Unverified => "unverified",
    }
}

fn shown_state_fixed(work: &HandoffWork, nodes: &[NodeInfo]) -> String {
    if confirm_reason(work, nodes).is_some() {
        return "awaiting_confirmation".into();
    }
    if let Some(outcome) = work.outcome {
        return work_outcome_str(outcome).into();
    }
    if let Some(stop) = work.stop.as_ref() {
        return stop.clone();
    }
    if work.state == "finished" {
        "unknown".into()
    } else {
        work.state.clone()
    }
}

fn task_active(state: &str) -> bool {
    matches!(
        state,
        "accepted"
            | "running"
            | "interrupting"
            | "dispatch_waiting"
            | "stop_waiting"
            | "stop_timed_out"
    )
}

fn task_stale(state: &str, connected: bool) -> bool {
    !connected && task_active(state)
}

fn children_of<'a>(works: &'a [HandoffWork]) -> HashMap<&'a str, Vec<&'a HandoffWork>> {
    let mut groups: HashMap<&str, Vec<&HandoffWork>> = HashMap::new();
    for work in works {
        if let Some(parent) = work.parent.as_deref() {
            groups.entry(parent).or_default().push(work);
        }
    }
    groups
}

fn chat_task_state(work: &HandoffWork, works: &[HandoffWork], nodes: &[NodeInfo]) -> String {
    let state = shown_state_fixed(work, nodes);
    if state != "completed" {
        return state;
    }
    let children = children_of(works);
    let mut seen = HashSet::new();
    fn open<'a>(
        id: &str,
        children: &HashMap<&str, Vec<&'a HandoffWork>>,
        nodes: &[NodeInfo],
        seen: &mut HashSet<String>,
    ) -> bool {
        for child in children.get(id).into_iter().flat_map(|v| v.iter()) {
            if !seen.insert(child.work_id.clone()) {
                continue;
            }
            let shown = shown_state_fixed(child, nodes);
            if task_active(&shown) || shown == "awaiting_confirmation" {
                return true;
            }
            if open(&child.work_id, children, nodes, seen) {
                return true;
            }
        }
        false
    }
    seen.insert(work.work_id.clone());
    if open(&work.work_id, &children, nodes, &mut seen) {
        "awaiting_children".into()
    } else {
        state
    }
}

pub struct ActiveHandoffsInput<'a> {
    pub works: &'a [HandoffWork],
    pub nodes: &'a [NodeInfo],
    pub progress: &'a [LiveProgress],
    pub online: bool,
    pub asking_work_ids: Option<&'a HashSet<String>>,
    pub device_name: &'a dyn Fn(&str) -> String,
    pub now_ms: i64,
}

pub fn active_handoffs(input: ActiveHandoffsInput<'_>) -> HandoffSummary {
    let mut items = Vec::new();
    for work in input.works.iter().rev() {
        if input
            .asking_work_ids
            .is_some_and(|set| set.contains(&work.work_id))
        {
            continue;
        }
        let state = chat_task_state(work, input.works, input.nodes);
        if !task_active(&state) && state != "awaiting_children" {
            continue;
        }
        let device = (input.device_name)(&work.target_node);
        let away = state == "dispatch_waiting"
            && input
                .nodes
                .iter()
                .any(|node| node.device_id == work.target_node && !node.online);
        let stale =
            task_stale(&state, input.online) || (!input.online && state == "awaiting_children");
        let active =
            task_active(&state) && !STOPPING_STATES.contains(&state.as_str()) && !stale && !away;
        let step = handoff_step(work, &state, away, stale, input.progress);
        items.push(HandoffItem {
            work_id: work.work_id.clone(),
            title: if work.title.is_empty() {
                "后台任务".into()
            } else {
                work.title.clone()
            },
            device,
            state,
            step,
            active,
            away,
            stale,
            since: work.dispatched_at_ms,
        });
    }
    if items.is_empty() {
        return empty_handoffs();
    }
    let has_away = items.iter().any(|item| item.away);
    let has_long_active = items.iter().any(|item| {
        item.active
            && item
                .since
                .is_some_and(|since| input.now_ms - since >= REASSURE_AFTER_MS)
    });
    let reassurance = if !input.online {
        None
    } else if has_away {
        Some(OFFLINE_HANDOFF_REASSURANCE.into())
    } else if has_long_active {
        Some(BACKGROUND_REASSURANCE.into())
    } else {
        None
    };
    let needs_clock = input.online
        && items.iter().any(|item| {
            item.active
                && item.since.is_some_and(|since| {
                    input.now_ms - since >= -5_000
                        && input.now_ms - since < REASSURE_AFTER_MS + 5_000
                })
        });
    HandoffSummary {
        items,
        reassurance,
        needs_clock,
    }
}

pub fn handoffs_equal(left: &HandoffSummary, right: &HandoffSummary) -> bool {
    left.reassurance == right.reassurance
        && left.needs_clock == right.needs_clock
        && left.items.len() == right.items.len()
        && left.items.iter().zip(&right.items).all(|(item, other)| {
            item.work_id == other.work_id
                && item.title == other.title
                && item.device == other.device
                && item.state == other.state
                && item.step == other.step
                && item.active == other.active
                && item.away == other.away
                && item.stale == other.stale
                && item.since == other.since
        })
}

pub fn presence_mood(phase: ReplyPresencePhase, active: bool) -> Mood {
    if matches!(
        phase,
        ReplyPresencePhase::Offline | ReplyPresencePhase::Unreachable
    ) || matches!(phase, ReplyPresencePhase::Sending) && !active
    {
        Mood::Asleep
    } else if matches!(
        phase,
        ReplyPresencePhase::Starting
            | ReplyPresencePhase::Thinking
            | ReplyPresencePhase::Tool
            | ReplyPresencePhase::Summarizing
            | ReplyPresencePhase::Landing
    ) {
        Mood::Thinking
    } else {
        Mood::Idle
    }
}

pub fn announced(phase: ReplyPresencePhase) -> bool {
    !matches!(
        phase,
        ReplyPresencePhase::Tool
            | ReplyPresencePhase::Thinking
            | ReplyPresencePhase::Starting
            | ReplyPresencePhase::Landing
    )
}

pub struct PresenceTicksInput<'a> {
    pub conversation_id: &'a str,
    pub pending: Option<&'a [PresencePending]>,
    pub newest_sent: Option<&'a NewestSent>,
    pub jobs: &'a [PresenceJob],
    pub progress: &'a [LiveProgress],
    pub works: Option<&'a [PresenceWork]>,
    pub latest_assistant_at: Option<i64>,
    pub sent_at: Option<&'a dyn Fn(&str) -> Option<i64>>,
    pub now_ms: i64,
}

pub fn presence_ticks(input: PresenceTicksInput<'_>) -> bool {
    let landed = |id: Option<&str>| {
        id.is_some_and(|id| input.sent_at.is_some_and(|sent_at| sent_at(id).is_some()))
    };
    if let Some(pending) = input.pending {
        if pending.iter().any(|item| {
            awaits_delivery(item)
                && item.delivery == PendingDelivery::Accepted
                && input.now_ms - item.created_at_ms >= -5_000
                && input.now_ms - item.created_at_ms < SLOW_DELIVERY_HINT_AFTER_MS + 5_000
        }) {
            return true;
        }
    }
    if let Some(newest) = input.newest_sent {
        if (input.now_ms - newest.created_at_ms).abs() < DELIVERED_GRACE_MS + 5_000
            && !input
                .jobs
                .iter()
                .any(|item| item.message_id.as_deref() == Some(newest.message_id.as_str()))
        {
            return true;
        }
    }
    let replying: Vec<_> = input
        .jobs
        .iter()
        .filter(|item| {
            in_job_group("replying", &item.state) && !landed(item.reply_message_id.as_deref())
        })
        .collect();
    if !replying.is_empty() {
        if input.progress.iter().any(|item| match item {
            LiveProgress::Manager(live)
                if live.conversation_id == input.conversation_id
                    && input.now_ms - live.at < QUIET_AFTER_MS + 5_000 =>
            {
                true
            }
            _ => false,
        }) {
            return true;
        }
        if let Some(sent_at) = input.sent_at {
            if replying.iter().any(|item| {
                job_since(item, sent_at, input.works).is_some_and(|since| {
                    input.now_ms - since >= -5_000
                        && input.now_ms - since < REASSURE_AFTER_MS + 5_000
                })
            }) {
                return true;
            }
        }
    }
    recent_finished_work(
        input.works,
        input.jobs,
        input.latest_assistant_at,
        input.now_ms,
    )
    .is_some()
}

pub fn beside_stream(phase: ReplyPresencePhase) -> bool {
    matches!(
        phase,
        ReplyPresencePhase::Tool
            | ReplyPresencePhase::Quiet
            | ReplyPresencePhase::Stopping
            | ReplyPresencePhase::Offline
            | ReplyPresencePhase::Unreachable
    )
}

/// Mirrors `conversation-screen.tsx`'s `hideReassurance` condition.
pub fn hide_reassurance(presence: Option<&ReplyPresence>, show_presence_row: bool) -> bool {
    show_presence_row
        && presence.is_some_and(|presence| {
            presence.hint.is_some() || presence.phase == ReplyPresencePhase::Offline
        })
}

pub fn presence_elapsed(since: Option<i64>, now_ms: i64) -> Option<String> {
    since
        .filter(|since| now_ms - since >= ELAPSED_AFTER_MS)
        .map(|since| elapsed_label(now_ms - since))
}

pub fn latest_assistant_time(messages: Option<&[TranscriptRoleMessage]>) -> Option<i64> {
    messages?
        .iter()
        .rev()
        .find_map(|m| (m.role == "assistant").then_some(m.created_at_ms))
}

pub fn reply_duration(sent_at_ms: Option<i64>, replied_at_ms: i64) -> Option<String> {
    sent_at_ms
        .filter(|sent| replied_at_ms - sent >= ELAPSED_AFTER_MS)
        .map(|sent| elapsed_label(replied_at_ms - sent))
}

pub fn delivery_mark(state: Option<&str>, merged: Option<SteerOutcome>) -> Option<DeliveryMark> {
    let state = state?;
    match state {
        "sending" => Some(DeliveryMark {
            label: "正在确认送达".into(),
            kind: DeliveryMarkKind::Wait,
        }),
        "queued" => Some(DeliveryMark {
            label: "已排队".into(),
            kind: DeliveryMarkKind::Wait,
        }),
        "merging" => Some(DeliveryMark {
            label: "已登记为回合补充".into(),
            kind: DeliveryMarkKind::Merge,
        }),
        "merged" => {
            let outcome = merged.unwrap_or(SteerOutcome::Unknown);
            let label = match outcome {
                SteerOutcome::Answered => "关联回合已完成",
                SteerOutcome::Unfinished => "关联回合未完成",
                SteerOutcome::Unknown => "补充结果未知",
            };
            let kind = if outcome == SteerOutcome::Unknown {
                DeliveryMarkKind::Unknown
            } else {
                DeliveryMarkKind::Merge
            };
            Some(DeliveryMark {
                label: label.into(),
                kind,
            })
        }
        "unknown" => Some(DeliveryMark {
            label: "未确认".into(),
            kind: DeliveryMarkKind::Unknown,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000;

    fn job(state: &str) -> PresenceJob {
        PresenceJob {
            state: state.into(),
            trigger: "message:m1".into(),
            message_id: Some("m1".into()),
            hold_reason: None,
            runtime: None,
            reply_message_id: None,
        }
    }

    fn runtime(stage: ProviderStage, attempted_at_ms: i64) -> TurnRuntime {
        TurnRuntime {
            provider: "codex".into(),
            stage,
            attempted_at_ms,
        }
    }

    fn live(tools: Vec<&str>, conversation_id: &str, at: i64) -> LiveProgress {
        LiveProgress::Manager(ManagerLiveProgress {
            conversation_id: conversation_id.into(),
            trigger: "message:m1".into(),
            at,
            tools: tools
                .into_iter()
                .enumerate()
                .map(|(index, name)| ProgressTool {
                    item_id: format!("t{index}"),
                    name: name.into(),
                })
                .collect(),
        })
    }

    fn history() -> HashMap<String, i64> {
        let mut map = HashMap::new();
        map.insert("m1".into(), NOW - 8_000);
        map
    }

    fn sent_at(map: &HashMap<String, i64>) -> impl Fn(&str) -> Option<i64> + '_ {
        move |id| map.get(id).copied()
    }

    struct PresenceCase {
        pending: Vec<PresencePending>,
        jobs: Vec<PresenceJob>,
        progress: Vec<LiveProgress>,
        works: Vec<PresenceWork>,
        newest_sent: Option<NewestSent>,
        latest_assistant_at: Option<i64>,
        connection: ConnectionState,
    }

    impl Default for PresenceCase {
        fn default() -> Self {
            Self::new()
        }
    }

    impl PresenceCase {
        fn new() -> Self {
            Self {
                pending: Vec::new(),
                jobs: Vec::new(),
                progress: Vec::new(),
                works: Vec::new(),
                newest_sent: None,
                latest_assistant_at: None,
                connection: ConnectionState::Online,
            }
        }

        fn run(self, map: &HashMap<String, i64>) -> Option<ReplyPresence> {
            let lookup = sent_at(map);
            reply_presence(ReplyPresenceInput {
                conversation_id: "c",
                pending: &self.pending,
                newest_sent: self.newest_sent.as_ref(),
                jobs: &self.jobs,
                progress: &self.progress,
                works: if self.works.is_empty() {
                    None
                } else {
                    Some(self.works.as_slice())
                },
                latest_assistant_at: self.latest_assistant_at,
                sent_at: &lookup,
                connection: self.connection,
                now_ms: NOW,
            })
        }
    }

    fn pending_item(delivery: PendingDelivery) -> PresencePending {
        PresencePending {
            message_id: "m9".into(),
            created_at_ms: NOW - 300,
            delivery,
            rejected: None,
            receipt: None,
        }
    }

    #[test]
    fn send_shows_before_job() {
        let map = history();
        let p = PresenceCase {
            pending: vec![pending_item(PendingDelivery::Saved)],
            ..PresenceCase::new()
        }
        .run(&map);
        assert_eq!(
            p,
            Some(ReplyPresence {
                phase: ReplyPresencePhase::Sending,
                label: "正在确认送达".into(),
                hint: None,
                since: Some(NOW - 300),
                active: true,
            })
        );
        assert_eq!(
            PresenceCase {
                pending: vec![pending_item(PendingDelivery::Submitting)],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("正在确认送达".into())
        );
        let mut receipt = pending_item(PendingDelivery::Accepted);
        receipt.receipt = Some(PendingReceipt {
            stage: ReceiptStage::OwnerAccepted,
        });
        assert_eq!(
            PresenceCase {
                pending: vec![receipt],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("已送达，等待处理".into())
        );
        let mut forwarding = pending_item(PendingDelivery::Accepted);
        forwarding.receipt = Some(PendingReceipt {
            stage: ReceiptStage::EntryAccepted,
        });
        assert_eq!(
            PresenceCase {
                pending: vec![forwarding.clone()],
                ..PresenceCase::new()
            }
            .run(&map),
            Some(ReplyPresence {
                phase: ReplyPresencePhase::Forwarding,
                label: "已收到，正转给负责设备".into(),
                hint: None,
                since: Some(NOW - 300),
                active: true,
            })
        );
        forwarding.created_at_ms = NOW - 15_000;
        assert_eq!(
            PresenceCase {
                pending: vec![forwarding],
                ..PresenceCase::new()
            }
            .run(&map)
            .and_then(|p| p.hint),
            Some(SLOW_DELIVERY_REASSURANCE.to_string())
        );
        assert_eq!(
            PresenceCase {
                pending: vec![pending_item(PendingDelivery::Saved)],
                connection: ConnectionState::Offline,
                ..PresenceCase::new()
            }
            .run(&map),
            Some(ReplyPresence {
                phase: ReplyPresencePhase::Sending,
                label: "本机已断线，重连后发送".into(),
                hint: None,
                since: None,
                active: false,
            })
        );
    }

    #[test]
    fn uncertain_send_claims_nothing() {
        let map = history();
        assert!(
            PresenceCase {
                pending: vec![pending_item(PendingDelivery::Unknown)],
                ..PresenceCase::new()
            }
            .run(&map)
            .is_none()
        );
        let mut refused = pending_item(PendingDelivery::Saved);
        refused.rejected = Some("refused".into());
        assert!(
            PresenceCase {
                pending: vec![refused],
                ..PresenceCase::new()
            }
            .run(&map)
            .is_none()
        );
    }

    #[test]
    fn newest_sent_bridge() {
        let map = history();
        let newest = NewestSent {
            message_id: "m1".into(),
            created_at_ms: NOW - 2_000,
        };
        assert_eq!(
            PresenceCase {
                newest_sent: Some(newest.clone()),
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.phase),
            Some(ReplyPresencePhase::Delivered)
        );
        assert!(
            PresenceCase {
                newest_sent: Some(NewestSent {
                    created_at_ms: NOW - 35_000,
                    ..newest
                }),
                ..PresenceCase::new()
            }
            .run(&map)
            .is_none()
        );
    }

    #[test]
    fn waiting_job_hold_label() {
        let map = history();
        let mut queued_serial = job("queued");
        queued_serial.hold_reason = Some(QueueHoldReason::ProviderSerial);
        assert_eq!(
            PresenceCase {
                jobs: vec![queued_serial],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("等待 AI 空闲".into())
        );
        let mut queued_turn = job("queued");
        queued_turn.hold_reason = Some(QueueHoldReason::ActiveTurn);
        assert_eq!(
            PresenceCase {
                jobs: vec![queued_turn],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("等上一条回复完成".into())
        );
    }

    #[test]
    fn starting_turn_labels() {
        let map = history();
        let mut launching = job("running");
        launching.runtime = Some(runtime(ProviderStage::Launch, NOW - 2_000));
        assert_eq!(
            PresenceCase {
                jobs: vec![launching],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("正在启动 Codex".into())
        );
        let mut thinking = job("running");
        thinking.runtime = Some(runtime(ProviderStage::Run, NOW - 2_000));
        assert_eq!(
            PresenceCase {
                jobs: vec![thinking],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("思考中".into())
        );
    }

    #[test]
    fn running_tool_named() {
        let map = history();
        assert_eq!(
            PresenceCase {
                jobs: vec![job("running")],
                progress: vec![live(vec!["command"], "c", NOW - 1_000)],
                ..PresenceCase::new()
            }
            .run(&map),
            Some(ReplyPresence {
                phase: ReplyPresencePhase::Tool,
                label: "正在运行命令".into(),
                hint: None,
                since: Some(NOW - 8_000),
                active: true,
            })
        );
    }

    #[test]
    fn quiet_only_from_device_heard() {
        let map = history();
        let mut quiet_job = job("running");
        quiet_job.runtime = Some(runtime(ProviderStage::Run, NOW - 90_000));
        assert_eq!(
            PresenceCase {
                jobs: vec![quiet_job],
                progress: vec![live(vec![], "c", NOW - 61_000)],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.phase),
            Some(ReplyPresencePhase::Quiet)
        );
    }

    #[test]
    fn runtime_stage_precedes_quiet_when_no_live_progress() {
        let map = history();
        let mut compact = job("running");
        compact.runtime = Some(runtime(ProviderStage::Compact, NOW - 90_000));
        assert_eq!(
            PresenceCase {
                jobs: vec![compact],
                progress: vec![],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|presence| presence.label),
            Some("正在整理上下文".into())
        );
    }

    #[test]
    fn stopping_and_connection() {
        let map = history();
        assert_eq!(
            PresenceCase {
                jobs: vec![job("cancelling")],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("正在停止".into())
        );
        assert_eq!(
            PresenceCase {
                jobs: vec![job("running")],
                connection: ConnectionState::Unreachable,
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("Bot 所在设备暂时连不上".into())
        );
    }

    #[test]
    fn reply_landed_ends_row() {
        let mut map = history();
        map.insert("r1".into(), NOW - 100);
        let mut landed_job = job("running");
        landed_job.reply_message_id = Some("r1".into());
        assert!(
            PresenceCase {
                jobs: vec![landed_job],
                progress: vec![live(vec!["command"], "c", NOW - 1_000)],
                ..PresenceCase::new()
            }
            .run(&map)
            .is_none()
        );
        map.remove("r1");
        let mut fetch_job = job("completed");
        fetch_job.reply_message_id = Some("r1".into());
        assert_eq!(
            PresenceCase {
                jobs: vec![fetch_job],
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("正在取回回复".into())
        );
    }

    #[test]
    fn active_handoffs_rows() {
        fn handoff_work() -> HandoffWork {
            HandoffWork {
                work_id: "w1".into(),
                target_node: "node-b".into(),
                title: "排查登录问题".into(),
                state: "running".into(),
                summary: String::new(),
                outcome: None,
                failure_reason: None,
                failure: None,
                kind: None,
                parent: None,
                stop: None,
                phase: Some(WorkPhase::Running),
                dispatched_at_ms: Some(NOW - 25_000),
                finished_at_ms: None,
            }
        }
        let nodes = [NodeInfo {
            device_id: "node-b".into(),
            online: true,
            revoked: false,
            codex_connected: None,
        }];
        let native = LiveProgress::Native(NativeLiveProgress {
            work_id: "w1".into(),
            target_node: "node-b".into(),
            at: NOW - 1_000,
            tools: vec![ProgressTool {
                item_id: "t1".into(),
                name: "file change".into(),
            }],
        });
        let active = active_handoffs(ActiveHandoffsInput {
            works: &[handoff_work()],
            nodes: &nodes,
            progress: std::slice::from_ref(&native),
            online: true,
            asking_work_ids: None,
            device_name: &|_| "Mac Studio".into(),
            now_ms: NOW,
        });
        assert_eq!(active.items.len(), 1);
        assert_eq!(active.reassurance.as_deref(), Some(BACKGROUND_REASSURANCE));
        let mut asking = HashSet::new();
        asking.insert("w1".into());
        assert!(
            active_handoffs(ActiveHandoffsInput {
                works: &[handoff_work()],
                nodes: &nodes,
                progress: &[],
                online: true,
                asking_work_ids: Some(&asking),
                device_name: &|_| "Mac Studio".into(),
                now_ms: NOW,
            })
            .items
            .is_empty()
        );
        assert!(handoffs_equal(
            &active,
            &active_handoffs(ActiveHandoffsInput {
                works: &[handoff_work()],
                nodes: &nodes,
                progress: std::slice::from_ref(&native),
                online: true,
                asking_work_ids: None,
                device_name: &|_| "Mac Studio".into(),
                now_ms: NOW,
            })
        ));
    }

    #[test]
    fn connection_and_helpers() {
        assert_eq!(
            reply_connection(false, Some(true)),
            ConnectionState::Offline
        );
        assert_eq!(
            reply_connection(true, Some(false)),
            ConnectionState::Unreachable
        );
        assert_eq!(reply_connection(true, None), ConnectionState::Online);
        assert!(
            presence_own_row(
                Some(&ReplyPresence {
                    phase: ReplyPresencePhase::Thinking,
                    label: "思考中".into(),
                    hint: None,
                    since: None,
                    active: true,
                }),
                true
            ) == false
        );
        assert!(presence_own_row(
            Some(&ReplyPresence {
                phase: ReplyPresencePhase::Sending,
                label: "正在确认送达".into(),
                hint: None,
                since: None,
                active: true,
            }),
            true
        ));
        assert_eq!(
            presence_mood(ReplyPresencePhase::Thinking, true),
            Mood::Thinking
        );
        assert_eq!(
            presence_mood(ReplyPresencePhase::Sending, false),
            Mood::Asleep
        );
        assert!(beside_stream(ReplyPresencePhase::Tool));
        assert!(!announced(ReplyPresencePhase::Tool));
        assert!(announced(ReplyPresencePhase::Offline));
        assert_eq!(
            presence_elapsed(Some(NOW - 12_000), NOW).as_deref(),
            Some("12 秒")
        );
        assert_eq!(
            reply_duration(Some(NOW - 41_000), NOW).as_deref(),
            Some("41 秒")
        );
        let p = pending_item(PendingDelivery::Saved);
        assert_eq!(pending_on_the_way(&[p.clone()], &[]).len(), 1);
        assert_eq!(
            pending_on_the_way(
                &[p],
                &[HistoryMessageRef {
                    message_id: "m9".into()
                }]
            )
            .len(),
            0
        );
    }

    #[test]
    fn delivery_mark_cases() {
        assert_eq!(
            delivery_mark(Some("sending"), None).map(|m| m.label),
            Some("正在确认送达".into())
        );
        assert_eq!(
            delivery_mark(Some("merged"), Some(SteerOutcome::Unknown)).map(|m| m.kind),
            Some(DeliveryMarkKind::Unknown)
        );
        assert!(delivery_mark(Some("delivered"), None).is_none());
    }

    #[test]
    fn presence_ticks_cases() {
        let map = history();
        let sent = sent_at(&map);
        let mut tick_queued = job("queued");
        tick_queued.hold_reason = Some(QueueHoldReason::ProviderSerial);
        let tick_queued_jobs = [tick_queued];
        assert!(!presence_ticks(PresenceTicksInput {
            conversation_id: "c",
            pending: None,
            newest_sent: None,
            jobs: &tick_queued_jobs,
            progress: &[],
            works: None,
            latest_assistant_at: None,
            sent_at: Some(&sent),
            now_ms: NOW,
        }));
        let tick_running_jobs = [job("running")];
        let tick_progress = [live(vec![], "c", NOW - 1_000)];
        assert!(presence_ticks(PresenceTicksInput {
            conversation_id: "c",
            pending: None,
            newest_sent: None,
            jobs: &tick_running_jobs,
            progress: &tick_progress,
            works: None,
            latest_assistant_at: None,
            sent_at: Some(&sent),
            now_ms: NOW,
        }));
    }

    #[test]
    fn work_recap_bridge() {
        let map = history();
        let done = PresenceWork {
            work_id: "w1".into(),
            state: "finished".into(),
            outcome: Some(WorkOutcome::Completed),
            finished_at_ms: Some(NOW - 4_000),
            dispatched_at_ms: Some(NOW - 40_000),
            target: None,
            trigger: None,
        };
        assert_eq!(
            PresenceCase {
                works: vec![done.clone()],
                latest_assistant_at: Some(NOW - 50_000),
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|p| p.label),
            Some("任务已完成，正在整理回复".into())
        );
        assert!(
            PresenceCase {
                works: vec![PresenceWork {
                    trigger: Some("task:root".into()),
                    ..done.clone()
                }],
                latest_assistant_at: Some(NOW - 50_000),
                ..PresenceCase::new()
            }
            .run(&map)
            .is_none()
        );
    }

    #[test]
    fn recent_finished_work_skips_incomplete_newer_work() {
        let map = history();
        let valid = PresenceWork {
            work_id: "older".into(),
            state: "finished".into(),
            outcome: Some(WorkOutcome::Completed),
            finished_at_ms: Some(NOW - 4_000),
            dispatched_at_ms: None,
            target: None,
            trigger: None,
        };
        let incomplete = PresenceWork {
            work_id: "newer".into(),
            state: "finished".into(),
            outcome: None,
            finished_at_ms: None,
            dispatched_at_ms: None,
            target: None,
            trigger: None,
        };
        assert_eq!(
            PresenceCase {
                works: vec![valid, incomplete],
                latest_assistant_at: Some(NOW - 50_000),
                ..PresenceCase::new()
            }
            .run(&map)
            .map(|presence| presence.label),
            Some("任务已完成，正在整理回复".into())
        );
    }

    #[test]
    fn reassurance_hides_only_with_presence_hint_or_offline_row() {
        let hinted = ReplyPresence {
            phase: ReplyPresencePhase::Thinking,
            label: "思考中".into(),
            hint: Some("后台处理中，可先离开，完成后会提醒".into()),
            since: None,
            active: true,
        };
        assert!(hide_reassurance(Some(&hinted), true));
        assert!(hide_reassurance(
            Some(&ReplyPresence {
                phase: ReplyPresencePhase::Offline,
                hint: None,
                ..hinted.clone()
            }),
            true
        ));
        assert!(!hide_reassurance(Some(&hinted), false));
        assert!(!hide_reassurance(
            Some(&ReplyPresence {
                hint: None,
                ..hinted
            }),
            true
        ));
    }

    #[test]
    fn latest_assistant_time_helper() {
        let messages = [
            TranscriptRoleMessage {
                role: "user".into(),
                created_at_ms: 1,
            },
            TranscriptRoleMessage {
                role: "assistant".into(),
                created_at_ms: 2,
            },
        ];
        assert_eq!(latest_assistant_time(Some(&messages)), Some(2));
    }
}
