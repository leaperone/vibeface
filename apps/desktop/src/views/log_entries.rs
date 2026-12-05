//! Pure reviewable-log display helpers ported from Web (`settings_.logs.tsx`, `web-log.ts`,
//! `errors.ts`, `labels.ts`) plus the GPUI `Route::Logs` renderer.
use crate::{
    app::Desktop,
    ui::{Member, Node},
    views::{backend::Command, forms::Editor},
};
use anyhow::{Result, ensure};
use gpui_kit::{
    component::{
        Disableable,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    *,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const SHOWN_LIMIT: usize = 500;
pub const COPY_LIMIT: usize = 20_000;
pub const MAX_RECORD_BYTES: usize = 7000;
const STACK_PREFIX_CHARS: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "trace" => Some(Self::Trace),
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "warn" => Some(Self::Warn),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    pub fn to_client(self) -> vibeface_client::LogLevel {
        match self {
            Self::Trace => vibeface_client::LogLevel::Trace,
            Self::Debug => vibeface_client::LogLevel::Debug,
            Self::Info => vibeface_client::LogLevel::Info,
            Self::Warn => vibeface_client::LogLevel::Warn,
            Self::Error => vibeface_client::LogLevel::Error,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogSource {
    Node,
    Web,
    Agent,
    Cli,
    Codex,
    Desktop,
    Mobile,
}

impl LogSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Web => "web",
            Self::Agent => "agent",
            Self::Cli => "cli",
            Self::Codex => "codex",
            Self::Desktop => "desktop",
            Self::Mobile => "mobile",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "node" => Some(Self::Node),
            "web" => Some(Self::Web),
            "agent" => Some(Self::Agent),
            "cli" => Some(Self::Cli),
            "codex" => Some(Self::Codex),
            "desktop" => Some(Self::Desktop),
            "mobile" => Some(Self::Mobile),
            _ => None,
        }
    }

    pub fn to_client(self) -> Option<vibeface_client::LogSource> {
        match self {
            Self::Node => Some(vibeface_client::LogSource::Node),
            Self::Web => Some(vibeface_client::LogSource::Web),
            Self::Agent => Some(vibeface_client::LogSource::Agent),
            Self::Cli => Some(vibeface_client::LogSource::Cli),
            Self::Codex => Some(vibeface_client::LogSource::Codex),
            // crates/client LogSource does not yet enumerate Desktop/Mobile; filtered client-side.
            Self::Desktop | Self::Mobile => None,
        }
    }
}

pub const LEVEL_CHOICES: [(Option<LogLevel>, &str); 3] = [
    (None, "全部"),
    (Some(LogLevel::Warn), "有问题"),
    (Some(LogLevel::Error), "错误"),
];

pub const SOURCE_CHOICES: [(LogSource, &str); 7] = [
    (LogSource::Node, "这个节点"),
    (LogSource::Web, "网页"),
    (LogSource::Agent, "Bot"),
    (LogSource::Cli, "命令行"),
    (LogSource::Codex, "Codex"),
    (LogSource::Desktop, "桌面端"),
    (LogSource::Mobile, "手机"),
];

pub fn source_label(source: LogSource) -> &'static str {
    match source {
        LogSource::Node => "这个节点",
        LogSource::Web => "网页",
        LogSource::Agent => "Bot",
        LogSource::Cli => "命令行",
        LogSource::Codex => "Codex",
        LogSource::Desktop => "桌面端",
        LogSource::Mobile => "手机",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    pub ts_ms: i64,
    pub level: LogLevel,
    pub source: LogSource,
    pub event: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogQuery {
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub level: Option<LogLevel>,
    pub sources: Vec<LogSource>,
    pub conversation_id: Option<String>,
    pub work_id: Option<String>,
    pub text: Option<String>,
    pub limit: Option<usize>,
}

impl LogQuery {
    pub fn to_client_filter(&self) -> vibeface_client::LogFilter {
        let client_sources: Vec<_> = self
            .sources
            .iter()
            .filter_map(|source| source.to_client())
            .collect();
        // If any requested source lacks a wire variant in crates/client, fetch all sources and
        // apply the exact source filter client-side.
        let sources = if client_sources.len() == self.sources.len() {
            client_sources
        } else {
            Vec::new()
        };
        vibeface_client::LogFilter {
            since_ms: self.since_ms,
            until_ms: self.until_ms,
            level: self.level.map(LogLevel::to_client),
            sources,
            conversation_id: self.conversation_id.clone(),
            work_id: self.work_id.clone(),
            text: self.text.clone(),
            limit: self.limit.or(Some(SHOWN_LIMIT)),
        }
    }

    pub fn has_active_filters(&self) -> bool {
        self.level.is_some()
            || !self.sources.is_empty()
            || self.text.as_deref().is_some_and(|text| !text.is_empty())
            || self.since_ms.is_some()
            || self.until_ms.is_some()
            || self.conversation_id.is_some()
            || self.work_id.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogTone {
    Danger,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogAlertLook {
    pub tone: LogTone,
    pub label: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogDescription {
    pub title: String,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FailureFields {
    pub code: Option<String>,
    pub cause: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClientLogRecord {
    pub level: LogLevel,
    pub event: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Map<String, Value>>,
}

/// Parses a `logs` RPC payload identically to `parseLogs` in `packages/client/src/lib/web-log.ts`.
pub fn parse_logs(value: &Value) -> Result<Vec<LogRecord>> {
    let records = value
        .get("records")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("日志读取结果无效。"))?;
    let mut parsed = Vec::with_capacity(records.len());
    for item in records {
        let Some(row) = item.as_object() else {
            continue;
        };
        let Some(ts_ms) = row
            .get("ts_ms")
            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|n| n as i64)))
        else {
            continue;
        };
        let Some(message) = row.get("message").and_then(Value::as_str) else {
            continue;
        };
        let Some(event) = row.get("event").and_then(Value::as_str) else {
            continue;
        };
        let Some(level) = row
            .get("level")
            .and_then(Value::as_str)
            .and_then(LogLevel::parse)
        else {
            continue;
        };
        let Some(source) = row
            .get("source")
            .and_then(Value::as_str)
            .and_then(LogSource::parse)
        else {
            continue;
        };
        let id = |key: &str| {
            row.get(key)
                .and_then(Value::as_str)
                .map(std::borrow::ToOwned::to_owned)
        };
        let fields = row.get("fields").and_then(Value::as_object).cloned();
        parsed.push(LogRecord {
            ts_ms,
            level,
            source,
            event: event.to_owned(),
            message: message.to_owned(),
            conversation_id: id("conversation_id"),
            work_id: id("work_id"),
            thread_id: id("thread_id"),
            fields,
        });
    }
    Ok(parsed)
}

/// Applies Web's client-side visibility rules (`external` excluded from `error` filter,
/// optional client-side source filter, newest-first order).
pub fn prepare_records(records: Vec<LogRecord>, query: &LogQuery) -> Vec<LogRecord> {
    let mut filtered: Vec<LogRecord> = records
        .into_iter()
        .filter(|record| {
            if query.level == Some(LogLevel::Error) && is_external(record) {
                return false;
            }
            if !query.sources.is_empty() && !query.sources.contains(&record.source) {
                return false;
            }
            true
        })
        .collect();
    filtered.reverse();
    filtered
}

/// Codex prints its own output; its ERROR words are not this device's errors, so it stays grey
/// and out of the error filter.
pub fn is_external(record: &LogRecord) -> bool {
    record.source == LogSource::Codex
}

pub fn is_quiet(record: &LogRecord) -> bool {
    is_external(record) || matches!(record.level, LogLevel::Debug | LogLevel::Trace)
}

pub fn alert_look(record: &LogRecord) -> Option<LogAlertLook> {
    if is_external(record) {
        return None;
    }
    match record.level {
        LogLevel::Error => Some(LogAlertLook {
            tone: LogTone::Danger,
            label: "错误",
        }),
        LogLevel::Warn => Some(LogAlertLook {
            tone: LogTone::Warning,
            label: "有问题",
        }),
        _ => None,
    }
}

/// What a failed request said before the page worded it for the reader (`failureFields` in
/// `web-log.ts`). `shown` is the worded message; the same text is not kept twice.
pub fn failure_fields(code: Option<&str>, raw_cause: &str, shown: &str) -> FailureFields {
    let raw: String = raw_cause.chars().take(500).collect();
    FailureFields {
        code: code.map(str::to_owned),
        cause: (!raw.is_empty() && raw != shown).then_some(raw),
    }
}

/// Shrinks fields first, keeping `fatal` and the start of `stack`, then the longer of the stack
/// and the message; rejects records still over budget once both are exhausted (`fit` in
/// `web-log.ts`).
pub fn fit_record(input: &ClientLogRecord) -> Result<ClientLogRecord> {
    let byte_len =
        |record: &ClientLogRecord| -> Result<usize> { Ok(serde_json::to_vec(record)?.len()) };
    if byte_len(input)? <= MAX_RECORD_BYTES {
        return Ok(input.clone());
    }
    let fatal = input
        .fields
        .as_ref()
        .and_then(|fields| fields.get("fatal"))
        .cloned();
    let mut kept: String = input
        .fields
        .as_ref()
        .and_then(|fields| fields.get("stack"))
        .and_then(Value::as_str)
        .map(|stack| stack.chars().take(STACK_PREFIX_CHARS).collect())
        .unwrap_or_default();
    let build_fields = |kept: &str| -> Option<Map<String, Value>> {
        input.fields.as_ref().map(|_| {
            let mut map = Map::new();
            map.insert("truncated".into(), Value::Bool(true));
            if let Some(fatal) = &fatal {
                map.insert("fatal".into(), fatal.clone());
            }
            if !kept.is_empty() {
                map.insert("stack".into(), Value::String(format!("{kept}…")));
            }
            map
        })
    };
    let mut message = input.message.clone();
    let mut fitted = ClientLogRecord {
        fields: build_fields(&kept),
        ..input.clone()
    };
    while byte_len(&fitted)? > MAX_RECORD_BYTES {
        ensure!(
            !kept.is_empty() || !message.is_empty(),
            "Log record exceeds size limit."
        );
        let kept_len = kept.chars().count();
        let message_len = message.chars().count();
        if kept_len > message_len {
            let next = (kept_len * 4) / 5;
            kept = kept.chars().take(next).collect();
        } else {
            let next = (message_len * 4) / 5;
            message = message.chars().take(next).collect();
        }
        fitted = ClientLogRecord {
            message: if message == input.message {
                message.clone()
            } else {
                format!("{message}…")
            },
            fields: build_fields(&kept),
            ..input.clone()
        };
    }
    Ok(fitted)
}

pub fn repeated_count(record: &LogRecord) -> Option<u64> {
    let value = record.fields.as_ref()?.get("repeated")?;
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0 && n.fract() == 0.0)
            .map(|n| n as u64)
    })
}

pub fn repeated_label(record: &LogRecord) -> Option<String> {
    repeated_count(record).map(|count| format!("又出现 {count} 次"))
}

/// Extracts raw RPC cause / code attached to failed-request log records (`web.rpc_failed`, etc.).
pub fn raw_rpc_cause(record: &LogRecord) -> Option<(Option<&str>, &str)> {
    let fields = record.fields.as_ref()?;
    let cause = field_str(fields, "cause")?;
    let code = field_str(fields, "code");
    Some((code, cause))
}

pub fn node_name(id: Option<&str>, nodes: &[Node], members: &[Member]) -> String {
    let Some(id) = id.filter(|id| !id.is_empty()) else {
        return "未知设备".into();
    };
    let node = nodes.iter().find(|item| item.device_id == id);
    if let Some(name) = node
        .map(|item| item.name.as_str())
        .filter(|n| !n.is_empty())
    {
        return name.to_owned();
    }
    if let Some(name) = members
        .iter()
        .find(|item| item.device_id == id)
        .map(|item| item.name.as_str())
        .filter(|n| !n.is_empty())
    {
        return name.to_owned();
    }
    if node.is_some_and(|item| item.local) {
        return "本机".into();
    }
    "另一台设备".into()
}

fn field_str<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn field_truthy(fields: &Map<String, Value>, key: &str) -> bool {
    match fields.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

fn turn_ended_title(state: Option<&str>) -> Option<&'static str> {
    match state? {
        "completed" => Some("Bot 回复完成"),
        "failed" => Some("Bot 回复失败"),
        "interrupted" => Some("Bot 回复中断"),
        "cancelled" => Some("Bot 回复已取消"),
        _ => None,
    }
}

fn work_state_title(state: Option<&str>) -> Option<&'static str> {
    match state? {
        "accepted" => Some("任务已接下"),
        "starting" => Some("任务准备开始"),
        "running" => Some("任务进行中"),
        "interrupting" => Some("任务正在停止"),
        "unverified" => Some("任务结果待确认"),
        _ => None,
    }
}

fn work_outcome_title(outcome: Option<&str>) -> Option<&'static str> {
    match outcome?.to_ascii_lowercase().as_str() {
        "completed" => Some("任务完成"),
        "failed" => Some("任务失败"),
        "interrupted" => Some("任务已中断"),
        "rejected" => Some("任务被拒绝"),
        "unverified" => Some("任务结果待确认"),
        _ => None,
    }
}

pub fn tool_name(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "apply_provider_config" => "应用 AI 设置",
        "bind_work" => "关联任务",
        "call_lookup" => "查调用结果",
        "configure_bot" => "配置 Bot",
        "context" => "读取上下文",
        "create_bot" => "创建 Bot",
        "delete_bot" => "删除 Bot",
        "dispatch_work" => "派任务",
        "fetch_url" => "打开网页",
        "forget" => "忘掉一条记忆",
        "hand_over_session" => "交接会话",
        "interrupt_work" => "停止任务",
        "list_bots" => "查看 Bot",
        "list_sessions" => "查看会话",
        "message_bot" => "给 Bot 发消息",
        "nodes" => "查看设备",
        "propose_provider_config" => "提议 AI 设置",
        "read_bot" => "读取 Bot",
        "read_skill" => "读取技能",
        "recall" => "回想记忆",
        "remember" => "记下一条记忆",
        "remind" => "设提醒",
        "remove_schedule" => "删除定时任务",
        "remove_skill" => "删除技能",
        "save_schedule" => "保存定时任务",
        "save_skill" => "保存技能",
        "track_work" => "跟进任务",
        "update_profile" => "更新资料",
        "wait_work" => "等任务结果",
        "work_status" => "查任务状态",
        _ => return None,
    })
}

pub fn event_title<F>(event: &str, fields: &Map<String, Value>, name: F) -> Option<String>
where
    F: Fn(Option<&str>) -> String,
{
    let title = match event {
        "agent.turn.started" => "Bot 开始回复".into(),
        "lan.off" => "局域网发现没有启动".into(),
        "agent.turn.finished" => turn_ended_title(field_str(fields, "state"))
            .unwrap_or(if field_truthy(fields, "error") {
                "Bot 回复没能保存"
            } else {
                "Bot 回复结束"
            })
            .into(),
        "agent.turn.fenced" => "对话交给了其他设备，这里停止回复".into(),
        "agent.turn.steer_refused" => "新消息等下一次回复".into(),
        "agent.turn.steer_unknown" => "新消息是否插入回复待确认".into(),
        "agent.tool" => "Bot 使用工具".into(),
        "agent.tool_failed" => "Bot 使用工具失败".into(),
        "bot.deleted" => "Bot 已删除".into(),
        "bot.primary" => "已设置主 Bot".into(),
        "bot.stop_failed" => "删除的 Bot 没能停下".into(),
        "providers.discovered" => "在这台电脑上找到 AI 工具".into(),
        "providers.applied" => "AI 工具设置已更新".into(),
        "question.asked" => "向你提了一个问题".into(),
        "question.answered" => "问题已回答".into(),
        "question.closed" => "问题已关闭".into(),
        "schedule.skipped_late" => "错过了定时，已跳过".into(),
        "schedule.fired" => "定时任务到点，已排队".into(),
        "session.attributed" => "新会话归给主 Bot".into(),
        "sync.event_rejected" => "拒收了一条不合规的记录".into(),
        "work.dispatched" => {
            if field_truthy(fields, "target") {
                format!("任务已交给「{}」", name(field_str(fields, "target")))
            } else {
                "收到任务".into()
            }
        }
        "work.dispatch_rejected" => {
            format!("「{}」拒绝了任务", name(field_str(fields, "target")))
        }
        "work.turn_started" => "任务开始执行".into(),
        "work.start_failed" => "任务没能开始".into(),
        "work.start_unknown" => "不确定任务是否开始".into(),
        "work.thread_bound" => "任务已连上 Codex".into(),
        "work.state" => {
            let state = field_str(fields, "state");
            if state == Some("finished") {
                work_outcome_title(field_str(fields, "outcome"))
            } else {
                work_state_title(state)
            }
            .unwrap_or("任务状态变化")
            .into()
        }
        "work.start_rejected_pending" => "任务没能开始，稍后再确认".into(),
        "work.stop_pending" => "任务稍后停止".into(),
        "app_server.start_failed" => "Codex 没能启动".into(),
        "app_server.exited" => "Codex 已退出".into(),
        "app_server.restarted" => "Codex 按新设置重启".into(),
        "app_server.leftover_stopped" => "停止了上次留下的 Codex".into(),
        "app_server.link_failed" => "Bot 没能换到新的 Codex 连接".into(),
        "app_server.event_failed" => "没能处理 Codex 的一条消息".into(),
        "claude.turn_unrecorded" => "Claude Code 回复没能记下，下次会重看".into(),
        "claude.work_update_pending" => "Claude Code 任务进度稍后记录".into(),
        "claude.work_end_pending" => "Claude Code 任务结束稍后确认".into(),
        "cursor.prewarm_failed" => "Cursor 没能提前启动".into(),
        "opencode.leftover_stopped" => "停止了上次留下的 opencode".into(),
        "opencode.work_update_pending" => "opencode 任务进度稍后确认".into(),
        "opencode.send_unknown" => "不确定 opencode 是否接下任务".into(),
        "pi.work_report_pending" => "pi 任务进度稍后确认".into(),
        "providers.missing" => "没找到 AI 工具的程序".into(),
        "request.received" => "收到 Codex 的请求".into(),
        "request.asked_again" => "Codex 再次发来请求".into(),
        "request.held" => "会话的请求在等你".into(),
        "request.answered" => "已回复会话的请求".into(),
        "request.lost" => "连接断开，请求作废".into(),
        "request.unrouted" => "请求没能交给 Bot，已按默认处理".into(),
        "request.question_lookup_failed" => "没找到请求对应的问题".into(),
        "request.expire_failed" => "过期的请求没能回复".into(),
        "triage.test_received" => "收到测试提醒".into(),
        "triage.queued" => "收到一条会话动态".into(),
        "triage.concluded" => {
            if field_str(fields, "conclusion") == Some("raise") {
                "Bot 看过会话动态，向你提问".into()
            } else {
                "Bot 看过会话动态，不用处理".into()
            }
        }
        "triage.wake_failed" => "没能把会话动态交给 Bot".into(),
        "webhook.failed" => "外部聊天发送失败".into(),
        "webhook.dead" => "外部聊天多次发送失败，已放弃".into(),
        "webhook.answers_failed" => "没能把回答告诉外部聊天".into(),
        "sessions.scan_failed" => "没能扫描会话".into(),
        "schedule.reconcile_pending" => "定时任务稍后再确认".into(),
        "schedule.runs_pending" => "定时任务稍后执行".into(),
        "schedule.drain_pending" => "对话的定时任务稍后执行".into(),
        "schedule.panicked" => "定时任务出错，进度已保留".into(),
        "relay.started" => "转发已开启".into(),
        "join.local_failed" => "这台电脑没能加入".into(),
        "network.removed" => "这台电脑已被移出网络".into(),
        "node.started" => match field_str(fields, "version") {
            Some(version) => format!("节点已启动（{version}）"),
            None => "节点已启动".into(),
        },
        "node.start_failed" => "节点没能启动".into(),
        "node.stopping" => {
            if field_truthy(fields, "error") {
                "节点出错，正在停止".into()
            } else {
                "节点正在停止".into()
            }
        }
        "node.stopped" => "节点已停止".into(),
        "input.accepted" => "收到一条消息".into(),
        "input.admitted" => "消息已排队".into(),
        "input.rejected" => "消息没有收下".into(),
        "input.delivered" => {
            format!(
                "「{}」转来一条消息或任务结果",
                name(field_str(fields, "origin"))
            )
        }
        "peer.online" => format!("和「{}」同步上了", name(field_str(fields, "peer"))),
        "peer.offline" => format!("和「{}」同步不上", name(field_str(fields, "peer"))),
        "mesh.neighbor_up" => "连上一个全网邻居".into(),
        "mesh.neighbor_down" => "一个全网邻居断开了".into(),
        "net.accept_failed" => "一个连进来的连接出错断开".into(),
        "update.checked" => match field_str(fields, "available_version") {
            Some(version) => format!("发现新版本 {version}"),
            None => "已是最新版本".into(),
        },
        "update.deferred" => "节点正忙，更新推迟".into(),
        "update.applied" => match field_str(fields, "version") {
            Some(version) => format!("已更新到 {version}"),
            None => "已更新".into(),
        },
        "update.failed" => "更新失败".into(),
        "node.data_set_aside" => "旧数据已改名保留".into(),
        "node.data_set_aside_failed" => "旧数据没能改名保留".into(),
        "recovery.install_pending" => "找回结果稍后生效".into(),
        "devices.removed_work_pending" => "移除设备上的任务稍后处理".into(),
        "devices.removed_requests_pending" => "发给移除设备的请求稍后清理".into(),
        "sync.write_state" => "写入状态已变化".into(),
        "sync.write_state_pending" => "写入状态稍后更新".into(),
        "sync.write_confirmed" => "已确认可以写入".into(),
        "sync.forked" => "这台设备的另一份副本写了不同记录，已停止写入".into(),
        "sync.fork_evidence" => "收到冲突的记录，已留作凭据".into(),
        "codex.call" => "调用 Codex".into(),
        "codex.call_failed" => "调用 Codex 失败".into(),
        "web.rpc_failed" => "网页请求失败".into(),
        "web.codex_missing" => "没找到 Codex".into(),
        "web.action_failed" => format!("{}失败", field_str(fields, "action").unwrap_or("操作")),
        "web.uncaught" | "web.unhandled_rejection" => "网页出错".into(),
        "mobile.uncaught" | "mobile.unhandled_rejection" => "手机应用出错".into(),
        _ => return None,
    };
    Some(title)
}

fn contains_chinese(text: &str) -> bool {
    text.chars()
        .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
}

/// Known backend text in the reader's words, or `None`: mirrors `knownError` in
/// `packages/client/src/lib/errors.ts`.
pub fn known_error(raw: &str) -> Option<String> {
    if contains_chinese(raw) {
        return Some(raw.to_owned());
    }
    let lower = raw.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);
    let any = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));

    let translated = if has("could not read local ai service settings") {
        "读取这台电脑的 AI 服务设置失败。重试或手动设置。"
    } else if has("face changed since you saw it") {
        "Bot 的长相刚在别处改过，这次没有改，已显示最新的长相。"
    } else if has("artifact is not utf-8 text") {
        "这个文件不是文字，下载后再打开。"
    } else if has("log has forked") {
        "这个节点的数据被复制过，已暂停发送。去待处理看看。"
    } else if has("read-only until you confirm") {
        "这个节点暂时只读。去待处理确认一下就能发送。"
    } else if has("aligning with other nodes") {
        "正在和你的其他设备同步，稍后就能发送。"
    } else if has("is set by vibeface") {
        "这个变量由 Vibeface 自己设置，换个名字。"
    } else if has("variable names use") {
        "变量名只能用字母、数字和下划线，且不能以数字开头。"
    } else if any(&["variable value must be", "variables per provider"]) {
        "变量值不能为空，也不能太长。"
    } else if any(&["delivery service is disabled", "service outcome is unknown"]) {
        "对方或中转设备没有回应，可能还没打开文件传输。确认后再试，不会重复发送。"
    } else if any(&["outcome may be unknown", "timed out"]) {
        "设备没有及时回复，结果未知。先确认结果，别重复提交。"
    } else if has("no configured management sdk") {
        "这个节点没开 Bot。去设备页的「Bot 与任务」里选一个。"
    } else if has("question was closed") {
        "这个请求已失效，不能再回答。"
    } else if has("answered meanwhile") {
        "这个请求已经回答过或已过期。"
    } else if has("no rollout found") {
        "Codex 新对话还没准备好，任务没有开始。再派一次。"
    } else if has("has no sessions folder") {
        "这个节点的 Codex 还没有会话记录。先用 Codex 跑一次对话，再回来重试。"
    } else if has("explicit app server socket") {
        "还没填 Codex 的连接路径。"
    } else if has("app server socket must be an absolute path") {
        "连接路径要是绝对路径。"
    } else if has("explicit absolute codex_home") {
        "Codex 目录由 Vibeface 在这台设备上隔离管理。"
    } else if any(&[
        "codex sdk",
        "codex rejected",
        "codex turn failed",
        "app server",
    ]) {
        "Codex 没能完成这次回复。再发一次，还不行就到设备页检查 Codex。"
    } else if any(&[
        "peer did not answer",
        "peer is unreachable",
        "peer connection closed",
        "peer closed the stream",
        "peer stream failed",
        "target connection closed",
        "client target refused",
    ]) {
        "另一台设备没有回应，可能关机或断网了。等它上线后再试。"
    } else if any(&[
        "client disconnected",
        "client channel idle",
        "membership state closed",
    ]) {
        "连接断开了，正在重新连接。"
    } else if any(&["failed to fetch", "networkerror", "load failed"]) {
        "连不上设备。检查网络后重试。"
    } else if any(&[
        "network has not started",
        "maintenance lease",
        "another maintenance",
    ]) {
        "这个节点正在启动或维护。稍后重试。"
    } else if any(&[
        "another personal network",
        "wrong personal network",
        "wrong membership network",
        "unknown network",
        "network mismatch",
    ]) {
        "这个节点属于另一组设备。"
    } else if any(&[
        "not a member of the personal network",
        "not a member of this personal network",
        "client identity missing",
    ]) {
        "这台设备还不在我的设备里。"
    } else if has("already a member or was revoked") {
        "这台设备已经加入过或被移除过，这个链接用不了。"
    } else if any(&["too many devices are joining", "too many pending invites"]) {
        "同时加入的设备太多。稍后重试。"
    } else if has("has not confirmed its short code") {
        "新设备还没显示安全码，等它显示后再比对。"
    } else if has("only the manager that started the confirmation") {
        "这里批准不了。到发出加入链接的那台设备上批准。"
    } else if any(&[
        "join request not found",
        "join request vanished",
        "join request can no longer",
        "join request is not waiting",
        "join request belongs to another",
        "join completed with another grant",
        "different nonce",
    ]) {
        "这个加入请求已处理或已过期。重新生成加入链接。"
    } else if has("this recovery removes this node") {
        "这次找回会移除你正连着的设备。换一台要保留的设备打开。"
    } else if has("replaced by a newer recovery") {
        "这个恢复文件已作废。改用最近一次下载的那份。"
    } else if any(&["conflicting recovery checkpoint", "recovery epoch rollback"]) {
        "这组设备已经用另一份恢复文件找回过。改用最近一次下载的那份。"
    } else if has("another recovery is waiting") {
        "已有一次找回在等待生效。"
    } else if has("stopped this recovery") {
        "这次找回已被拦下。"
    } else if has("needs at least one management device") {
        "至少要留一台管理设备。"
    } else if has("no recovery is waiting") {
        "没有正在等待的找回，可能已生效或已被拦下。"
    } else if has("signed too long ago") {
        "这次找回太旧了。重新发起一次。"
    } else if has("can no longer be stopped") {
        "这次找回马上就要生效，来不及拦下了。"
    } else if has("too far from this node's clock") {
        "这台设备的时间和所连节点差得太多。校准时间后重试。"
    } else if any(&[
        "write needs the signature",
        "signed by another device",
        "client_id differs",
    ]) {
        "这台设备的身份校验没通过。重新打开后重试。"
    } else if has("conversation moved meanwhile") {
        "这个对话刚换过负责的设备，已刷新。确认后重试。"
    } else if has("management reply changed") {
        "回复状态已变化。刷新后再停止。"
    } else if has("scheduled on another device") {
        "这条回复由另一台设备负责。到那台设备上停止。"
    } else if has("already answered or expired") {
        "这个请求已经回答过或已过期。"
    } else if has("not waiting for an answer") {
        "这个任务现在不需要回答。"
    } else if any(&[
        "answer every question",
        "answer is missing",
        "answer is required",
        "answers is missing",
        "answers is required",
        "answer are missing",
        "answer are required",
        "answers are missing",
        "answers are required",
    ]) {
        "还有问题没回答。都答完再提交。"
    } else if any(&[
        "message id reused",
        "work id reused",
        "conversation id already exists",
    ]) {
        "这个编号已用于不同的内容，没有重复提交。"
    } else if has("send window for this work is over") {
        "这个任务等得太久，没有开始。需要的话重试。"
    } else if any(&[
        "schedule this work runs for is paused",
        "the schedule was deleted",
    ]) {
        "这个定时任务已暂停或删除。"
    } else if has("has no bot to take the task") {
        "那台设备还没设置 Bot。"
    } else if any(&[
        "has not reached this device",
        "not stored on this device",
        "not on this device",
        "not found on this device",
    ]) {
        "内容还没同步到这个节点，稍后再试。"
    } else if has("not reached the scheduling node") {
        "消息还没送到负责这个对话的设备，送到后会自动排队。"
    } else if any(&[
        "conversation has no scheduling node",
        "does not schedule the conversation",
    ]) {
        "这个对话不由这个节点负责。"
    } else if has("conversation not found") {
        "这个节点上还没有这个对话，可能还在同步。"
    } else if has("work not found") {
        "找不到这个任务，可能还在同步。"
    } else if has("pending check not found") {
        "这项确认已处理或不存在。"
    } else if has("scheduler inbox is full") {
        "排队的消息太多，这条没有收下。稍后再发。"
    } else if any(&["attachment", "blob"]) {
        "附件还没同步到这个节点，或校验没通过。"
    } else if has("artifact") {
        "这个产物现在读不了。"
    } else if any(&[
        "outside configured roots",
        "outside the execution node's configured roots",
    ]) {
        "这个文件夹不在这个节点允许的文件夹里。去设备页添加。"
    } else if any(&["set a webhook url first", "set a webhook secret first"]) {
        "先填好 Webhook 地址和密钥。"
    } else if has("webhook must use https") {
        "Webhook 地址要以 https 开头。"
    } else if any(&["nothing to change", "is unchanged"]) {
        "内容没有变化。"
    } else if any(&[
        "project root",
        "execution path",
        "workspace must be",
        "workspace does not exist",
        "manager workspace",
    ]) {
        "文件夹不存在，或不是这个节点上的绝对路径。"
    } else if any(&[
        "no such file or directory",
        "enoent",
        "command not found",
        "missing script",
        "cannot find file",
        "cannot find path",
        "cannot find module",
        "cannot find the file",
        "cannot find the path",
        "cannot find the module",
    ]) {
        "找不到需要的文件、脚本或命令。确认它在这个节点上，再让 Bot 试。"
    } else if any(&["permission denied", "eacces", "operation not permitted"]) {
        "这个节点上没有权限读写需要的文件。"
    } else if has("coordination agent") {
        "这个节点上的 Bot 还没配置好。"
    } else if any(&[
        "only the user",
        "requires the user",
        "agents cannot",
        "agent tokens",
    ]) {
        "只有你自己能做这个操作，Bot 不能代办。"
    } else if any(&[
        "management client",
        "management permission",
        "management control",
    ]) {
        "只有管理设备能做这个操作。"
    } else if any(&[
        "local browser session",
        "local browser cookie",
        "local browser access",
        "local cookie missing",
        "local token missing",
        "session cookie",
        "local session identity",
    ]) {
        "本机会话已失效。在运行这个节点的电脑或服务器上重新打开。"
    } else if any(&[
        "ticket has already been used",
        "ticket is unknown or already expired",
        "ticket has expired",
    ]) {
        "这条加入链接已用过或已过期。在已有设备上点“添加设备”重新生成。"
    } else if any(&["invite link", "ticket"]) {
        "加入链接无效或不完整。重新复制一次。"
    } else if any(&[
        "already belongs to a personal network",
        "already initialized",
    ]) {
        "这个节点已经加入了一组设备。"
    } else if has("revoked") {
        "这台设备已被移除。"
    } else if any(&["recovery key", "recovery proof"]) {
        "恢复文件和这组设备对不上，或这次找回已过期。"
    } else if any(&["signature", "proof", "handshake", "identity"]) {
        "设备身份校验没通过，已断开。"
    } else if any(&["too large", "too long", "exceeds", "limit"]) {
        "内容超过了大小限制。"
    } else {
        return None;
    };
    Some(translated.to_owned())
}

/// A short title, plus the reason when the record carries one; English the page cannot translate
/// stays under 技术详情 (`describe` in `settings_.logs.tsx`).
pub fn describe<F>(record: &LogRecord, name: F) -> LogDescription
where
    F: Fn(Option<&str>) -> String,
{
    let empty = Map::new();
    let fields = record.fields.as_ref().unwrap_or(&empty);
    let Some(title) = event_title(&record.event, fields, name) else {
        let title = known_error(&record.message).unwrap_or_else(|| {
            if !record.message.is_empty() {
                record.message.clone()
            } else {
                record.event.clone()
            }
        });
        return LogDescription {
            title,
            detail: None,
        };
    };
    let tool = field_str(fields, "tool").and_then(tool_name);
    let reason = field_str(fields, "error")
        .or_else(|| field_str(fields, "reason"))
        .or_else(|| field_str(fields, "detail"))
        .or_else(|| {
            (record.source == LogSource::Web && !record.message.is_empty())
                .then_some(record.message.as_str())
        });
    let translated_reason = reason.and_then(known_error);
    let mut parts = Vec::new();
    if let Some(tool) = tool {
        parts.push(tool.to_owned());
    }
    if let Some(reason) = translated_reason {
        parts.push(reason);
    }
    let detail = if parts.is_empty() {
        None
    } else {
        let joined = parts.join("：");
        (joined != title).then_some(joined)
    };
    LogDescription { title, detail }
}

/// Formats `ts_ms` in the local time zone: `HH:MM:SS` on the same local day as `now_ms`, otherwise `MM/DD HH:MM:SS`.
pub fn format_log_time(ts_ms: i64, now_ms: i64) -> String {
    format_log_time_in(ts_ms, now_ms, &chrono::Local)
}

fn format_log_time_in<Tz: chrono::TimeZone>(ts_ms: i64, now_ms: i64, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let (Some(ts), Some(now)) = (
        zone.timestamp_millis_opt(ts_ms).single(),
        zone.timestamp_millis_opt(now_ms).single(),
    ) else {
        return String::new();
    };
    if ts.date_naive() == now.date_naive() {
        ts.format("%H:%M:%S").to_string()
    } else {
        ts.format("%m/%d %H:%M:%S").to_string()
    }
}

pub fn count_summary(count: usize) -> String {
    if count >= SHOWN_LIMIT {
        format!("最新 {SHOWN_LIMIT} 条")
    } else {
        format!("共 {count} 条")
    }
}

/// Interactive state for `Route::Logs` kept on `Desktop`.
pub struct LogViewState {
    pub search: Entity<InputState>,
    _search_events: Subscription,
    pub level: Option<LogLevel>,
    pub source: Option<LogSource>,
    pub query: LogQuery,
    pub records: Option<Vec<LogRecord>>,
    pub open: Option<usize>,
    pub technical_open: Option<usize>,
    pub busy: bool,
}

impl LogViewState {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索日志"));
        let search_events = cx.subscribe(&search, |this, _, event, cx| match event {
            InputEvent::Change => {
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                this.load_logs(cx);
            }
            _ => {}
        });
        Self {
            search,
            _search_events: search_events,
            level: None,
            source: None,
            query: LogQuery::default(),
            records: None,
            open: None,
            technical_open: None,
            busy: false,
        }
    }

    pub fn current_query(&self, cx: &App) -> LogQuery {
        let text = self.search.read(cx).value().trim().to_owned();
        LogQuery {
            since_ms: self.query.since_ms,
            until_ms: self.query.until_ms,
            level: self.level,
            sources: self.source.into_iter().collect(),
            conversation_id: self.query.conversation_id.clone(),
            work_id: self.query.work_id.clone(),
            text: (!text.is_empty()).then_some(text),
            limit: Some(SHOWN_LIMIT),
        }
    }

    pub fn apply_loaded(&mut self, records: Vec<LogRecord>, query: LogQuery) {
        self.level = query.level;
        self.source = query.sources.first().copied();
        self.query = query;
        self.records = Some(records);
        self.open = None;
        self.technical_open = None;
        self.busy = false;
    }

    pub fn clear_filters(&mut self, window: &mut Window, cx: &mut App) {
        self.level = None;
        self.source = None;
        self.query = LogQuery::default();
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
    }
}

impl Desktop {
    pub(crate) fn load_logs(&mut self, cx: &mut Context<Self>) {
        if !self.snapshot.can_configure && !self.snapshot.can_configure_owner {
            return;
        }
        let query = self.log_view.current_query(cx);
        self.log_view.busy = true;
        self.send(Command::ReadLogs { query }, cx);
    }

    pub(crate) fn logs(&self, cx: &mut Context<Self>) -> AnyElement {
        let allowed = self.snapshot.can_configure || self.snapshot.can_configure_owner;
        if !allowed {
            return self
                .page()
                .child(self.row("看不了日志", "只有管理设备或本机页面能看"))
                .into_any_element();
        }
        let p = self.palette();
        let search_bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.))
                    .child(Input::new(&self.log_view.search).aria_label("搜索日志")),
            )
            .child(
                Button::new("search-logs")
                    .label("搜索日志")
                    .disabled(self.log_view.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.load_logs(cx))),
            )
            .child(
                Button::new("refresh-logs")
                    .label("刷新")
                    .disabled(self.log_view.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.load_logs(cx))),
            )
            .child(self.open_editor("filter-logs", "筛选日志", Editor::Logs, BTreeMap::new(), cx))
            .child(
                Button::new("save-diagnostics")
                    .label("保存脱敏诊断包")
                    .on_click(cx.listener(|this, _, _, cx| this.save_diagnostics(cx))),
            );

        let mut level_bar = div().flex().flex_wrap().items_center().gap_2();
        for (choice, label) in LEVEL_CHOICES {
            let active = self.log_view.level == choice;
            let id = match choice {
                None => "log-level-all",
                Some(LogLevel::Warn) => "log-level-warn",
                Some(LogLevel::Error) => "log-level-error",
                Some(_) => "log-level-other",
            };
            let mut button =
                Button::new(id)
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.log_view.level = choice;
                        this.load_logs(cx);
                    }));
            if active {
                button = button.primary();
            }
            level_bar = level_bar.child(button);
        }

        let mut source_bar = div().flex().flex_wrap().items_center().gap_2();
        let mut all_source = Button::new("log-source-all")
            .label("全部来源")
            .on_click(cx.listener(|this, _, _, cx| {
                this.log_view.source = None;
                this.load_logs(cx);
            }));
        if self.log_view.source.is_none() {
            all_source = all_source.primary();
        }
        source_bar = source_bar.child(all_source);
        for (source, label) in SOURCE_CHOICES {
            let active = self.log_view.source == Some(source);
            let mut button = Button::new(SharedString::from(format!(
                "log-source-{}",
                source.as_str()
            )))
            .label(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.log_view.source = Some(source);
                this.load_logs(cx);
            }));
            if active {
                button = button.primary();
            }
            source_bar = source_bar.child(button);
        }

        let mut page = self
            .page()
            .child(search_bar)
            .child(level_bar)
            .child(source_bar);

        let filtered = self.log_view.level.is_some()
            || self.log_view.source.is_some()
            || !self.log_view.search.read(cx).value().trim().is_empty()
            || self.log_view.query.has_active_filters();

        match &self.log_view.records {
            None => {
                page = page.child(div().text_sm().text_color(p.muted).child("正在读取日志…"));
            }
            Some(records) if records.is_empty() => {
                let mut empty = self.row(
                    if filtered {
                        "没有符合条件的记录"
                    } else {
                        "还没有日志"
                    },
                    "",
                );
                if filtered {
                    empty =
                        empty.child(Button::new("clear-log-filters").label("清除筛选").on_click(
                            cx.listener(|this, _, window, cx| {
                                this.log_view.clear_filters(window, cx);
                                this.load_logs(cx);
                            }),
                        ));
                }
                page = page.child(empty);
            }
            Some(records) => {
                let now_ms = i64::try_from(vibeface_protocol::now_ms()).unwrap_or(i64::MAX);
                page = page.child(
                    div()
                        .text_sm()
                        .text_color(p.muted)
                        .child(count_summary(records.len())),
                );
                for (index, record) in records.iter().enumerate() {
                    page = page.child(self.log_row(index, record, now_ms, cx));
                }
            }
        }
        page.into_any_element()
    }

    fn log_row(
        &self,
        index: usize,
        record: &LogRecord,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette();
        let description = describe(record, |id| {
            node_name(id, &self.snapshot.nodes, &self.snapshot.members)
        });
        let alert = alert_look(record);
        let quiet = is_quiet(record);
        let open = self.log_view.open == Some(index);
        let technical_open = self.log_view.technical_open == Some(index);
        let repeated = repeated_label(record);
        let timestamp = format_log_time(record.ts_ms, now_ms);
        let mut meta_parts = vec![timestamp];
        if record.source != LogSource::Node {
            meta_parts.push(source_label(record.source).to_owned());
        }
        if let Some(repeated) = repeated {
            meta_parts.push(repeated);
        }

        let mut header = div().flex().items_center().justify_between().gap_2();
        let mut title_line = div().flex().items_center().gap_2();
        if let Some(alert) = alert {
            let color = match alert.tone {
                LogTone::Danger => p.danger,
                LogTone::Warning => p.accent,
            };
            title_line = title_line.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(alert.label),
            );
        }
        title_line = title_line.child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if quiet { p.muted } else { p.foreground })
                .child(description.title.clone()),
        );
        header = header.child(title_line).child(
            Button::new(SharedString::from(format!("log-toggle-{index}")))
                .label(if open { "收起" } else { "展开" })
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.log_view.open == Some(index) {
                        this.log_view.open = None;
                        this.log_view.technical_open = None;
                    } else {
                        this.log_view.open = Some(index);
                    }
                    cx.notify();
                })),
        );

        let mut card = div()
            .id(SharedString::from(format!("log-row-{index}")))
            .p_3()
            .rounded_lg()
            .bg(p.background)
            .border_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .gap_1()
            .child(header);
        if let Some(detail) = &description.detail {
            card = card.child(div().text_sm().text_color(p.muted).child(detail.clone()));
        }
        card = card.child(
            div()
                .text_xs()
                .text_color(p.muted)
                .child(meta_parts.join(" · ")),
        );

        if open {
            let chat_name = record.conversation_id.as_deref().and_then(|id| {
                self.snapshot
                    .bots
                    .iter()
                    .find(|bot| bot.conversation_id == id)
                    .map(|bot| bot.name.clone())
            });
            let work_title = record.work_id.as_deref().and_then(|id| {
                self.snapshot
                    .conversation
                    .works
                    .iter()
                    .find(|work| work.work_id == id)
                    .map(|work| work.title.clone())
            });
            if let Some(chat) = chat_name {
                card = card.child(div().text_sm().child(format!("对话：{chat}")));
            }
            if let Some(task) = work_title {
                card = card.child(div().text_sm().child(format!("任务：{task}")));
            }
            if let Some((code, cause)) = raw_rpc_cause(record) {
                let text = match code {
                    Some(code) => format!("原始原因（{code}）：{cause}"),
                    None => format!("原始原因：{cause}"),
                };
                card = card.child(div().text_xs().text_color(p.muted).child(text));
            }
            card = card.child(
                Button::new(SharedString::from(format!("log-tech-toggle-{index}")))
                    .label("技术详情")
                    .ghost()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.log_view.technical_open =
                            if this.log_view.technical_open == Some(index) {
                                None
                            } else {
                                Some(index)
                            };
                        cx.notify();
                    })),
            );
            if technical_open {
                let mut tech = div()
                    .p_2()
                    .rounded_md()
                    .bg(p.sidebar)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().child(format!("事件：{}", record.event)));
                if record.message != description.title && !record.message.is_empty() {
                    tech = tech.child(div().text_xs().child(format!("原文：{}", record.message)));
                }
                if let Some(id) = &record.conversation_id {
                    tech = tech.child(div().text_xs().child(format!("对话：{id}")));
                }
                if let Some(id) = &record.work_id {
                    tech = tech.child(div().text_xs().child(format!("任务：{id}")));
                }
                if let Some(id) = &record.thread_id {
                    tech = tech.child(div().text_xs().child(format!("会话：{id}")));
                }
                if let Some(fields) = record.fields.as_ref().filter(|fields| !fields.is_empty())
                    && let Ok(pretty) = serde_json::to_string_pretty(fields)
                {
                    tech = tech.child(div().text_xs().text_color(p.muted).child(pretty));
                }
                card = card.child(tech);
            }

            let record_json = serde_json::to_string(record).unwrap_or_default();
            let mut actions = div().flex().flex_wrap().gap_2().pt_1().child(
                Button::new(SharedString::from(format!("log-copy-{index}")))
                    .label("复制这条")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        crate::host::platform::copy_text(cx, record_json.clone());
                        this.notice = Some("已复制这条记录".into());
                        this.notice_is_error = false;
                        cx.notify();
                    })),
            );
            if let Some(conversation_id) = record.conversation_id.clone() {
                actions = actions.child(self.button(
                    SharedString::from(format!("log-copy-chat-{index}")),
                    "复制对话日志",
                    Command::CopyLogs {
                        query: LogQuery {
                            conversation_id: Some(conversation_id),
                            limit: Some(COPY_LIMIT),
                            ..Default::default()
                        },
                        what: "对话".into(),
                    },
                    cx,
                ));
            }
            if let Some(work_id) = record.work_id.clone() {
                actions = actions.child(self.button(
                    SharedString::from(format!("log-copy-work-{index}")),
                    "复制任务日志",
                    Command::CopyLogs {
                        query: LogQuery {
                            work_id: Some(work_id),
                            limit: Some(COPY_LIMIT),
                            ..Default::default()
                        },
                        what: "任务".into(),
                    },
                    cx,
                ));
            }
            card = card.child(actions);
        }

        card.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ClientLogRecord, FailureFields, LogAlertLook, LogLevel, LogQuery, LogRecord, LogSource,
        LogTone, MAX_RECORD_BYTES, alert_look, describe, failure_fields, fit_record,
        format_log_time_in, is_external, is_quiet, node_name, parse_logs, prepare_records,
        raw_rpc_cause, repeated_count, repeated_label,
    };
    use crate::ui::{Member, Node};
    use serde_json::{Value, json};

    fn record(
        level: LogLevel,
        source: LogSource,
        event: &str,
        message: &str,
        fields: Option<Value>,
    ) -> LogRecord {
        LogRecord {
            ts_ms: 1_700_000_000_000,
            level,
            source,
            event: event.into(),
            message: message.into(),
            conversation_id: None,
            work_id: None,
            thread_id: None,
            fields: fields.and_then(|v| v.as_object().cloned()),
        }
    }

    fn record_size(record: &ClientLogRecord) -> usize {
        serde_json::to_vec(record).unwrap().len()
    }

    // Mirrors packages/client/src/lib/web-log.test.ts:
    // "records shrink to what the device accepts"
    #[test]
    fn records_shrink_to_what_the_device_accepts() {
        let huge = fit_record(&ClientLogRecord {
            level: LogLevel::Error,
            event: "web.uncaught".into(),
            message: "错".repeat(5000),
            conversation_id: None,
            work_id: None,
            fields: json!({ "stack": "x".repeat(9000), "extra": "drop-me" })
                .as_object()
                .cloned(),
        })
        .unwrap();
        assert!(record_size(&huge) <= MAX_RECORD_BYTES);
        assert!(record_size(&huge) > (MAX_RECORD_BYTES * 4) / 5);
        let fields = huge.fields.as_ref().unwrap();
        assert_eq!(fields.get("truncated"), Some(&Value::Bool(true)));
        let stack = fields.get("stack").and_then(Value::as_str).unwrap();
        assert!(stack.starts_with('x') && stack.ends_with('…'));
        assert!(!fields.contains_key("extra"));
        assert!(huge.message.ends_with('…'));

        let small = ClientLogRecord {
            level: LogLevel::Info,
            event: "web.action".into(),
            message: "ok".into(),
            conversation_id: None,
            work_id: None,
            fields: json!({ "label": "导出" }).as_object().cloned(),
        };
        assert_eq!(fit_record(&small).unwrap(), small);
    }

    // Mirrors packages/client/src/lib/web-log.test.ts:
    // "the 7000-byte boundary preserves records and shrinks the first byte over it"
    #[test]
    fn the_7000_byte_boundary_preserves_and_shrinks() {
        let mut exact = ClientLogRecord {
            level: LogLevel::Info,
            event: "web.action".into(),
            message: String::new(),
            conversation_id: None,
            work_id: None,
            fields: None,
        };
        let overhead = record_size(&exact);
        exact.message = "x".repeat(MAX_RECORD_BYTES - overhead);
        assert_eq!(record_size(&exact), MAX_RECORD_BYTES);
        assert_eq!(fit_record(&exact).unwrap(), exact);

        let mut above = exact.clone();
        above.message.push('x');
        assert_eq!(record_size(&above), MAX_RECORD_BYTES + 1);
        let shrunk = fit_record(&above).unwrap();
        assert!(record_size(&shrunk) <= MAX_RECORD_BYTES);
        assert!(shrunk.message.ends_with('…'));
    }

    // Mirrors packages/client/src/lib/web-log.test.ts:
    // "fixed-field overflow rejects"
    #[test]
    fn fixed_field_overflow_rejects() {
        let oversized = ClientLogRecord {
            level: LogLevel::Info,
            event: "x".repeat(7001),
            message: "ok".into(),
            conversation_id: None,
            work_id: None,
            fields: None,
        };
        let err = fit_record(&oversized).unwrap_err();
        assert!(err.to_string().contains("Log record exceeds size limit."));
    }

    // Mirrors packages/client/src/lib/web-log.test.ts:
    // "a cut never splits an emoji" and "a fatal record with a long stack keeps fatal"
    #[test]
    fn fit_preserves_fatal_and_never_splits_emoji() {
        for pad in 0..8 {
            let fitted = fit_record(&ClientLogRecord {
                level: LogLevel::Error,
                event: "web.uncaught".into(),
                message: format!("{}{}", "x".repeat(pad), "😀".repeat(4000)),
                conversation_id: None,
                work_id: None,
                fields: json!({
                    "fatal": true,
                    "stack": format!("{}{}", "y".repeat(pad), "🙂".repeat(3000))
                })
                .as_object()
                .cloned(),
            })
            .unwrap();
            assert!(record_size(&fitted) <= MAX_RECORD_BYTES);
            let fields = fitted.fields.as_ref().unwrap();
            assert_eq!(fields.get("fatal"), Some(&Value::Bool(true)));
            assert_eq!(fields.get("truncated"), Some(&Value::Bool(true)));
        }
    }

    // Mirrors packages/client/src/lib/web-log.test.ts:
    // "a failed request keeps the device code and its own words beside the worded message"
    #[test]
    fn failed_request_keeps_device_code_and_raw_cause_beside_worded_message() {
        assert_eq!(
            failure_fields(
                Some("codex_missing"),
                "work not found",
                "找不到这个任务，可能还在同步。"
            ),
            FailureFields {
                code: Some("codex_missing".into()),
                cause: Some("work not found".into()),
            }
        );
        assert_eq!(
            failure_fields(None, "连接已断开。", "连接已断开。"),
            FailureFields {
                code: None,
                cause: None,
            }
        );
        assert_eq!(
            failure_fields(None, &"x".repeat(900), "这次操作没有成功。再试一次。"),
            FailureFields {
                code: None,
                cause: Some("x".repeat(500)),
            }
        );
        assert_eq!(
            failure_fields(None, "offline", "这次操作没有成功。再试一次。"),
            FailureFields {
                code: None,
                cause: Some("offline".into()),
            }
        );
    }

    #[test]
    fn parse_logs_filters_invalid_rows_and_rejects_missing_records() {
        assert!(parse_logs(&json!({})).is_err());
        let parsed = parse_logs(&json!({
            "records": [
                {
                    "ts_ms": 1000,
                    "level": "info",
                    "source": "node",
                    "event": "node.started",
                    "message": "started",
                    "fields": { "version": "0.0.1" }
                },
                {
                    "ts_ms": 2000,
                    "level": "warn",
                    "source": "desktop",
                    "event": "web.rpc_failed",
                    "message": "找不到这个任务，可能还在同步。",
                    "conversation_id": "conv-1",
                    "work_id": "work-1",
                    "fields": { "code": "work_missing", "cause": "work not found" }
                },
                {
                    "ts_ms": 3000,
                    "level": "bogus",
                    "source": "node",
                    "event": "ignored",
                    "message": "bad level"
                },
                {
                    "ts_ms": 4000,
                    "level": "info",
                    "source": "unknown",
                    "event": "ignored",
                    "message": "bad source"
                }
            ]
        }))
        .unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].source, LogSource::Node);
        assert_eq!(parsed[1].source, LogSource::Desktop);
        assert_eq!(parsed[1].conversation_id.as_deref(), Some("conv-1"));
        assert_eq!(parsed[1].work_id.as_deref(), Some("work-1"));
        assert_eq!(
            raw_rpc_cause(&parsed[1]),
            Some((Some("work_missing"), "work not found"))
        );
    }

    #[test]
    fn lifecycle_peer_triage_update_and_rpc_events_match_web_titles() {
        let nodes = vec![Node {
            device_id: "peer-1".into(),
            name: "Mac Studio".into(),
            online: true,
            revoked: false,
            local: false,
        }];
        let members = vec![Member {
            device_id: "peer-2".into(),
            name: "iPhone".into(),
            kind: "client".into(),
            manage: false,
        }];
        let lookup = |id: Option<&str>| node_name(id, &nodes, &members);

        let cases = [
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "node.started",
                    "started",
                    Some(json!({"version": "0.0.1"})),
                ),
                "节点已启动（0.0.1）",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "node.started",
                    "started",
                    None,
                ),
                "节点已启动",
                None,
            ),
            (
                record(
                    LogLevel::Warn,
                    LogSource::Node,
                    "node.stopping",
                    "stopping",
                    Some(json!({"error": "boom"})),
                ),
                "节点出错，正在停止",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "node.stopping",
                    "stopping",
                    None,
                ),
                "节点正在停止",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "node.stopped",
                    "stopped",
                    None,
                ),
                "节点已停止",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "peer.online",
                    "online",
                    Some(json!({"peer": "peer-1"})),
                ),
                "和「Mac Studio」同步上了",
                None,
            ),
            (
                record(
                    LogLevel::Warn,
                    LogSource::Node,
                    "peer.offline",
                    "offline",
                    Some(json!({"peer": "peer-2"})),
                ),
                "和「iPhone」同步不上",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "input.delivered",
                    "delivered",
                    Some(json!({"origin": "peer-1"})),
                ),
                "「Mac Studio」转来一条消息或任务结果",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "triage.queued",
                    "queued",
                    None,
                ),
                "收到一条会话动态",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "triage.concluded",
                    "concluded",
                    Some(json!({"conclusion": "raise"})),
                ),
                "Bot 看过会话动态，向你提问",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "triage.concluded",
                    "concluded",
                    Some(json!({"conclusion": "ignore"})),
                ),
                "Bot 看过会话动态，不用处理",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Cli,
                    "update.checked",
                    "checked",
                    Some(json!({"available_version": "0.0.2"})),
                ),
                "发现新版本 0.0.2",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Cli,
                    "update.checked",
                    "checked",
                    None,
                ),
                "已是最新版本",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Cli,
                    "update.deferred",
                    "deferred",
                    None,
                ),
                "节点正忙，更新推迟",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Cli,
                    "update.applied",
                    "applied",
                    Some(json!({"version": "0.0.2"})),
                ),
                "已更新到 0.0.2",
                None,
            ),
            (
                record(
                    LogLevel::Error,
                    LogSource::Cli,
                    "update.failed",
                    "failed",
                    None,
                ),
                "更新失败",
                None,
            ),
            (
                record(
                    LogLevel::Info,
                    LogSource::Node,
                    "schedule.fired",
                    "fired",
                    None,
                ),
                "定时任务到点，已排队",
                None,
            ),
            (
                record(
                    LogLevel::Warn,
                    LogSource::Web,
                    "web.rpc_failed",
                    "找不到这个任务，可能还在同步。",
                    Some(json!({"code": "not_found", "cause": "work not found"})),
                ),
                "网页请求失败",
                Some("找不到这个任务，可能还在同步。"),
            ),
            (
                record(
                    LogLevel::Warn,
                    LogSource::Agent,
                    "agent.tool_failed",
                    "failed",
                    Some(json!({"tool": "dispatch_work", "error": "work not found"})),
                ),
                "Bot 使用工具失败",
                Some("派任务：找不到这个任务，可能还在同步。"),
            ),
        ];

        for (entry, expected_title, expected_detail) in cases {
            let desc = describe(&entry, lookup);
            assert_eq!(desc.title, expected_title, "event {}", entry.event);
            assert_eq!(
                desc.detail.as_deref(),
                expected_detail,
                "event {}",
                entry.event
            );
        }
    }

    #[test]
    fn repeat_count_and_external_error_filtering_match_web() {
        let repeated = record(
            LogLevel::Warn,
            LogSource::Node,
            "net.accept_failed",
            "eof",
            Some(json!({"repeated": 5, "first_ms": 1000, "last_ms": 60000})),
        );
        assert_eq!(repeated_count(&repeated), Some(5));
        assert_eq!(repeated_label(&repeated).as_deref(), Some("又出现 5 次"));

        let codex_err = record(
            LogLevel::Error,
            LogSource::Codex,
            "codex.stderr",
            "ERROR: noisy line",
            None,
        );
        let node_err = record(
            LogLevel::Error,
            LogSource::Node,
            "node.start_failed",
            "boom",
            None,
        );
        assert!(is_external(&codex_err));
        assert!(is_quiet(&codex_err));
        assert_eq!(alert_look(&codex_err), None);
        assert_eq!(
            alert_look(&node_err),
            Some(LogAlertLook {
                tone: LogTone::Danger,
                label: "错误"
            })
        );

        let prepared = prepare_records(
            vec![codex_err, node_err],
            &LogQuery {
                level: Some(LogLevel::Error),
                ..Default::default()
            },
        );
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].event, "node.start_failed");
    }

    #[test]
    fn format_log_time_omits_date_for_same_day_and_includes_it_otherwise() {
        // 2026-11-13T10:05:09Z = 1_794_564_309_000 ms
        let now = 1_794_564_309_000;
        let utc = chrono::Utc;
        assert_eq!(format_log_time_in(now, now, &utc), "10:05:09");
        let yesterday = now - 86_400_000;
        assert_eq!(format_log_time_in(yesterday, now, &utc), "11/12 10:05:09");
        // The local day decides: 23:30 UTC on 11/12 is 07:30 on 11/13 in UTC+8, the same day as `now`.
        let shanghai = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
        let late = 1_794_526_200_000; // 2026-11-12T23:30:00Z
        assert_eq!(format_log_time_in(late, now, &shanghai), "07:30:00");
        assert_eq!(format_log_time_in(late, now, &utc), "11/12 23:30:00");
    }
}
