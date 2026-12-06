//! Antigravity runs bot turns and dispatched work through `agy acp --dangerously-skip-permissions`,
//! one stdio JSON-RPC 2.0 ACP process per turn. Before a prompt is sent the Node persists a
//! private turn receipt so a restart or disconnect reconciles the exact outcome without resending.
use super::child_pipes::PipedChild;
use super::claude::Processes;
use super::executor::{Executor, SteerAck, SteerInput, SteerTrace};
use super::provider_adapter::bounded;
use super::*;
use crate::clock::now_ms;
use crate::manager::{ManagerError, ManagerFailure, StartEvidence, TurnExecutionContext};
use crate::scheduling::SteerTarget;
use crate::work::{Probe, Signal, WorkRecord, WorkSpec};
use base64::Engine as _;
use futures_util::future::BoxFuture;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use tokio::io::AsyncWriteExt as _;
use tokio::process::ChildStdin;
use tokio::sync::{oneshot, watch};
use vibeface_bridge::agent::{self, AgentResult};
use vibeface_bridge::failure::{ExecFailure, FailureKind, ProviderStage};
use vibeface_bridge::transport;
use vibeface_bridge::turn::TurnStatus;

/// Process groups of the running Antigravity ACP processes.
const PIDFILE: &str = "antigravity.pid";
/// Names a session's process tree in this account's job object namespace.
const TREE_KEY: &str = "antigravity-session";
/// How long Antigravity may take to initialize or answer control RPCs.
const ANSWER: Duration = Duration::from_secs(60);
/// How long a cancelled turn may take to settle after `session/cancel`.
const SETTLE: Duration = Duration::from_secs(6);
/// A dispatched image larger than this is refused.
const MAX_IMAGE: u64 = 10 << 20;
/// Internal retry noise emitted by Antigravity that must not pollute assistant replies.
const INTERNAL_RETRY_LINE: &str = "⚠ Model produced invalid output.";
/// Effort suffixes that may appear on Antigravity model IDs when the server exposes base families.
const MODEL_EFFORT_SUFFIXES: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
/// Maximum idle warm Antigravity ACP processes retained across bot turns.
const WARM_MAX: usize = 4;
/// How long an idle warm Antigravity ACP process remains reusable before eviction.
const WARM_IDLE_TTL: Duration = Duration::from_secs(600);

#[derive(Clone, PartialEq, Eq)]
struct WarmKey {
    bin: PathBuf,
    cwd: PathBuf,
    session: String,
    model: String,
    effort: Option<String>,
    instructions_digest: String,
    env: BTreeMap<String, String>,
}

struct WarmProcess {
    key: WarmKey,
    caps: Capabilities,
    process: Process,
    parked_at: std::time::Instant,
}

/// The Antigravity ACP turns of this Node: session directories, durable receipts, and live turns.
pub struct Antigravity {
    dir: PathBuf,
    processes: Arc<Processes>,
    live: std::sync::Mutex<HashMap<String, Live>>,
    preparing: std::sync::Mutex<HashMap<String, watch::Sender<bool>>>,
    /// Sessions a work resumes, from its start until its ACP process ends.
    resuming: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Idle warm ACP processes kept alive between sequential bot turns.
    warm: std::sync::Mutex<Vec<WarmProcess>>,
}

struct Claim(Arc<Antigravity>, String);

impl Drop for Claim {
    fn drop(&mut self) {
        lock(&self.0.resuming).remove(&self.1);
    }
}

struct Preparing(Arc<Antigravity>, String);

impl Drop for Preparing {
    fn drop(&mut self) {
        lock(&self.0.preparing).remove(&self.1);
    }
}

struct WorkFirstInput {
    node: Arc<Runtime>,
    network: String,
    work: WorkSpec,
    session: String,
}

/// A turn running in this process, keyed by its ACP session ID.
#[derive(Clone)]
struct Live {
    turn: String,
    session: String,
    rpc: Arc<AcpRpc>,
    stopping: Arc<AtomicBool>,
}

struct LiveTurn<'a> {
    owner: &'a Antigravity,
    session: String,
    turn: String,
}

impl Drop for LiveTurn<'_> {
    fn drop(&mut self) {
        let mut live = lock(&self.owner.live);
        if live
            .get(&self.session)
            .is_some_and(|live| live.turn == self.turn)
        {
            live.remove(&self.session);
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Pointer {
    cwd: PathBuf,
    tree: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReceiptStatus {
    Sending,
    Running,
    Completed,
    Failed,
    Interrupted,
    Uncertain,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct TurnReceipt {
    session: String,
    turn_id: String,
    tree: String,
    status: ReceiptStatus,
    text: String,
    error: Option<ExecFailure>,
}

type PendingResponses =
    std::sync::Mutex<Option<HashMap<String, oneshot::Sender<transport::HeldJson>>>>;

struct AcpRpc {
    stdin: Mutex<Option<ChildStdin>>,
    waiting: PendingResponses,
    responses: transport::JsonBudget,
    commands: transport::JsonBudget,
    next: AtomicU64,
}

struct PendingReply {
    rpc: Arc<AcpRpc>,
    id: String,
}

impl Drop for PendingReply {
    fn drop(&mut self) {
        if let Some(waiting) = lock(&self.rpc.waiting).as_mut() {
            waiting.remove(&self.id);
        }
    }
}

enum RpcReply {
    Result(Value),
    Error { code: Option<i64>, message: String },
    Unsent,
    Lost,
}

struct Launch {
    bin: PathBuf,
    cwd: PathBuf,
    env: BTreeMap<String, String>,
}

struct Process {
    child: PipedChild,
    processes: Arc<Processes>,
    rpc: Arc<AcpRpc>,
    /// Gates forwarding notifications into `events` so `session/load` history replay is discarded
    /// during setup without overflowing the bounded queue or polluting the next turn.
    accept_events: Arc<AtomicBool>,
    /// Notifications (`session/update`) and server-to-client requests (`session/request_permission`).
    events: transport::JsonReceiver,
    output: tokio::task::JoinHandle<()>,
}

impl Drop for Process {
    fn drop(&mut self) {
        self.output.abort();
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Capabilities {
    supports_resume: bool,
    supports_load: bool,
    supports_fork: bool,
    supports_system_prompt_append: bool,
}

enum SessionOpen {
    Fresh,
    Resume { session: String, cwd: PathBuf },
    Fork { from: String },
}

enum Report {
    Signal(Signal),
    Progress(Value),
    Probe,
}

fn report_bytes(report: &Report) -> usize {
    let payload = match report {
        Report::Probe => 0,
        Report::Progress(value) => transport::value_bytes(value),
        Report::Signal(signal) => match signal {
            Signal::ThreadCreated(session) => session.capacity(),
            Signal::TurnStarted { turn_id, .. } => turn_id.capacity(),
            Signal::StartRejected(error) => error.detail.capacity(),
            Signal::Progress { summary, .. } => summary.capacity(),
            Signal::Text(text) => text.capacity(),
            Signal::TurnCompleted {
                turn_id,
                text,
                error,
                ..
            } => turn_id
                .capacity()
                .saturating_add(text.capacity())
                .saturating_add(error.as_ref().map_or(0, |error| error.detail.capacity())),
            _ => usize::MAX,
        },
    };
    std::mem::size_of::<Report>().saturating_add(payload)
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn json_id_key(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Classifies Antigravity ACP errors into user-actionable `ExecFailure` kinds.
pub(crate) fn failure(detail: impl Into<String>, otherwise: FailureKind) -> ExecFailure {
    let detail = detail.into();
    let lower = detail.to_lowercase();
    let kind = if lower.contains("unauthenticated")
        || lower.contains("api key not valid")
        || lower.contains("not logged in")
        || lower.contains("login required")
        || lower.contains("sign in")
    {
        FailureKind::AuthFailed
    } else if lower.contains("individual quota reached")
        || lower.contains("resource_exhausted")
        || lower.contains("exhausted your quota")
        || lower.contains("exhausted your capacity")
        || lower.contains("rate limit")
    {
        FailureKind::Quota
    } else if lower.contains("no api key") || lower.contains("missing api key") {
        FailureKind::MissingKey
    } else if lower.contains("unknown model") || lower.contains("model not found") {
        FailureKind::NoModel
    } else {
        otherwise
    };
    ExecFailure::upstream(detail, kind)
}

fn with_tail(failed: ExecFailure, tail: &str) -> ExecFailure {
    match tail.is_empty() {
        true => failed,
        false => failure(format!("{}: {tail}", failed.detail), failed.kind),
    }
}

fn is_session_missing_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("session not found") || lower.contains("failed to rebuild agent")
}

/// Detects standalone mid-turn fatal or quota notice lines that Antigravity prints as
/// `agent_message_chunk` text before closing the turn with `stopReason: "end_turn"`.
pub(crate) fn fatal_notice(text: &str) -> Option<ExecFailure> {
    let prefixes = [
        ("⚠ UNAUTHENTICATED", FailureKind::AuthFailed),
        ("⚠ agent executor error:", FailureKind::Unknown),
        ("API key not valid", FailureKind::AuthFailed),
        ("Agent execution error:", FailureKind::Unknown),
        ("Failed to rebuild agent:", FailureKind::Unknown),
        ("Individual quota reached", FailureKind::Quota),
        ("You have exhausted your quota", FailureKind::Quota),
        ("You have exhausted your capacity", FailureKind::Quota),
        ("RESOURCE_EXHAUSTED", FailureKind::Quota),
    ];
    for line in text.lines() {
        let trimmed = line.trim();
        let unprefixed = trimmed.strip_prefix("⚠ ").unwrap_or(trimmed);
        for (prefix, kind) in prefixes {
            if trimmed.starts_with(prefix) || unprefixed.starts_with(prefix) {
                return Some(failure(bounded(trimmed, 512), kind));
            }
        }
    }
    None
}

/// Strips Antigravity's internal retry warning line from streamed assistant text.
fn filter_chunk_text(chunk: &str) -> String {
    if !chunk.contains(INTERNAL_RETRY_LINE) {
        return chunk.to_owned();
    }
    let mut out = String::with_capacity(chunk.len());
    for segment in chunk.split_inclusive('\n') {
        if segment.trim() == INTERNAL_RETRY_LINE {
            continue;
        }
        out.push_str(segment);
    }
    out
}

/// Parses `agy models` stdout (`<id>\t<display_name>` lines, skipping status lines without a tab).
pub(crate) fn parse_models_output(output: &str) -> Vec<(String, String)> {
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in output.lines() {
        let Some((id, name)) = line.split_once('\t') else {
            continue;
        };
        let id = id.trim();
        let name = name.trim();
        if id.is_empty() || !seen.insert(id.to_owned()) {
            continue;
        }
        let display = if name.is_empty() { id } else { name };
        models.push((id.to_owned(), display.to_owned()));
    }
    models
}

/// Splits a suffixed model identifier (e.g. `gemini-4-neon-high`) into `(base_family, effort)`
/// when `available_models` exposes the base family rather than the suffixed ID.
fn resolve_model_and_effort(
    requested_model: &str,
    requested_effort: Option<&str>,
    available_models: &[String],
) -> (Option<String>, Option<String>) {
    let model = requested_model.trim();
    if model.is_empty() || model.eq_ignore_ascii_case("auto") {
        return (None, requested_effort.map(str::to_owned));
    }
    if available_models.is_empty() || available_models.iter().any(|m| m == model) {
        return (Some(model.to_owned()), requested_effort.map(str::to_owned));
    }
    for suffix in MODEL_EFFORT_SUFFIXES {
        let needle = format!("-{suffix}");
        if let Some(base) = model.strip_suffix(&needle)
            && available_models.iter().any(|m| m == base)
        {
            let effort = requested_effort
                .map(str::to_owned)
                .or_else(|| Some((*suffix).to_owned()));
            return (Some(base.to_owned()), effort);
        }
    }
    (Some(model.to_owned()), requested_effort.map(str::to_owned))
}

fn config_option_values(option: &Value) -> Vec<String> {
    let mut values = Vec::new();
    let Some(items) = option["options"].as_array() else {
        return values;
    };
    for item in items {
        if let Some(value) = item["value"].as_str() {
            values.push(value.to_owned());
        } else if let Some(group) = item["options"].as_array() {
            for entry in group {
                if let Some(value) = entry["value"].as_str() {
                    values.push(value.to_owned());
                }
            }
        }
    }
    values
}

fn find_config_option<'a>(
    options: &'a [Value],
    category: &str,
    fallback_id: &str,
) -> Option<&'a Value> {
    options
        .iter()
        .find(|opt| opt["category"].as_str() == Some(category))
        .or_else(|| {
            options
                .iter()
                .find(|opt| opt["id"].as_str() == Some(fallback_id))
        })
}

#[derive(Default)]
struct Seen {
    message_index: u32,
    current_text: String,
    last_text: String,
    fatal_error: Option<ExecFailure>,
}

struct AppliedUpdate {
    progress: Vec<Value>,
    commentary: Option<String>,
}

impl Seen {
    fn apply(&mut self, notification: &Value) -> AppliedUpdate {
        let mut out = AppliedUpdate {
            progress: Vec::new(),
            commentary: None,
        };
        if notification["method"].as_str() != Some("session/update") {
            return out;
        }
        let update = notification["params"]
            .get("update")
            .unwrap_or(&notification["params"]);
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" => {
                if update["content"]["type"].as_str() != Some("text") {
                    return out;
                }
                let Some(raw) = update["content"]["text"].as_str() else {
                    return out;
                };
                if let Some(err) = fatal_notice(raw) {
                    self.fatal_error = Some(err);
                }
                let cleaned = filter_chunk_text(raw);
                if cleaned.is_empty() {
                    return out;
                }
                if self.current_text.is_empty() {
                    self.message_index += 1;
                }
                self.current_text.push_str(&cleaned);
                if self.fatal_error.is_none()
                    && let Some(err) = fatal_notice(&self.current_text)
                {
                    self.fatal_error = Some(err);
                }
                self.last_text = self.current_text.clone();
                out.progress.push(json!({
                    "type": "text_delta",
                    "item_id": format!("agy-{}", self.message_index),
                    "text": bounded(&cleaned, 8000),
                }));
            }
            kind @ ("tool_call" | "tool_call_update") => {
                if kind == "tool_call" && !self.current_text.trim().is_empty() {
                    out.commentary = Some(std::mem::take(&mut self.current_text));
                }
                let raw_kind = update["kind"].as_str().unwrap_or_default();
                let title = update["title"].as_str().unwrap_or_default();
                let name = match raw_kind {
                    "execute" => "command",
                    "edit" | "delete" | "move" => "file change",
                    _ if title.to_lowercase().contains("command")
                        || update["rawInput"].get("CommandLine").is_some()
                        || update["rawInput"].get("command_line").is_some()
                        || update["rawInput"].get("commandLine").is_some() =>
                    {
                        "command"
                    }
                    _ => "tool",
                };
                let status = match update["status"].as_str() {
                    Some("completed") => "completed",
                    Some("failed" | "cancelled") => "failed",
                    _ => "running",
                };
                let item_id = update["toolCallId"].as_str().unwrap_or("tool");
                out.progress.push(json!({
                    "type": "tool",
                    "item_id": bounded(item_id, 128),
                    "name": name,
                    "status": status,
                }));
            }
            _ => {}
        }
        out
    }

    fn final_text(&self) -> String {
        if !self.current_text.trim().is_empty() {
            self.current_text.clone()
        } else {
            self.last_text.clone()
        }
    }

    fn evaluate_prompt_response(
        &self,
        response: &Value,
        stopping: bool,
    ) -> (TurnStatus, Option<ExecFailure>) {
        if let Some(err) = response.get("error").filter(|v| !v.is_null()) {
            let message = err["message"]
                .as_str()
                .unwrap_or("Antigravity reported an error");
            return (
                TurnStatus::Failed,
                Some(failure(message, FailureKind::Unknown)),
            );
        }
        let stop_reason = response["result"]["stopReason"].as_str();
        match stop_reason {
            Some("cancelled") => (TurnStatus::Interrupted, None),
            Some("max_tokens") => (
                TurnStatus::Failed,
                Some(ExecFailure::new(
                    FailureKind::Unknown,
                    "Antigravity stopped at the model's output limit",
                )),
            ),
            Some("refusal") => (
                TurnStatus::Failed,
                Some(ExecFailure::new(
                    FailureKind::Rejected,
                    "Antigravity refused the prompt",
                )),
            ),
            _ => {
                if let Some(fatal) = &self.fatal_error {
                    (TurnStatus::Failed, Some(fatal.clone()))
                } else if stopping {
                    (TurnStatus::Interrupted, None)
                } else {
                    (TurnStatus::Completed, None)
                }
            }
        }
    }
}

/// Builds the JSON-RPC response for server-to-client requests during an active turn.
/// `interaction_*` permission prompts represent agent questions for the user and are NEVER
/// auto-approved; normal tool permissions are approved while running and cancelled if stopping.
fn server_request_response(request: &Value, stopping: bool) -> Option<(Value, Option<Value>)> {
    let id = request.get("id")?.clone();
    let method = request["method"].as_str()?;
    match method {
        "session/request_permission" => {
            let params = &request["params"];
            let tool_call_id = params["toolCall"]["toolCallId"]
                .as_str()
                .unwrap_or_default();
            if tool_call_id.starts_with("interaction_") {
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "outcome": { "outcome": "cancelled" } }
                });
                let note = json!({
                    "type": "tool",
                    "item_id": bounded(tool_call_id, 128),
                    "name": "question",
                    "status": "failed"
                });
                return Some((response, Some(note)));
            }
            if stopping {
                return Some((
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "outcome": { "outcome": "cancelled" } }
                    }),
                    None,
                ));
            }
            let options = params["options"].as_array();
            let chosen = options
                .and_then(|opts| {
                    opts.iter()
                        .find(|o| o["kind"].as_str() == Some("allow_once"))
                        .or_else(|| {
                            opts.iter()
                                .find(|o| o["kind"].as_str() == Some("allow_always"))
                        })
                        .or_else(|| opts.first())
                })
                .and_then(|opt| opt["optionId"].as_str());
            let result = match chosen {
                Some(option_id) => json!({
                    "outcome": { "outcome": "selected", "optionId": option_id }
                }),
                None => json!({ "outcome": { "outcome": "cancelled" } }),
            };
            Some((
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                }),
                None,
            ))
        }
        "elicitation/create" => Some((
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "action": "cancel" }
            }),
            None,
        )),
        _ => Some((
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not supported: {method}") }
            }),
            None,
        )),
    }
}

struct InFlightFrame<'a, W> {
    pipe: Option<W>,
    slot: &'a mut Option<W>,
    waiting: &'a PendingResponses,
}

impl<W> InFlightFrame<'_, W> {
    fn complete(mut self) {
        *self.slot = self.pipe.take();
    }
}

impl<W> Drop for InFlightFrame<'_, W> {
    fn drop(&mut self) {
        if self.pipe.is_some() {
            *lock(self.waiting) = None;
            tracing::warn!(
                "Antigravity ACP input frame interrupted; closing stdin and reconciling"
            );
        }
    }
}

async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(
    stdin: &mut Option<W>,
    waiting: &PendingResponses,
    bytes: &[u8],
    started: &AtomicBool,
    prompt_started: Option<&AtomicBool>,
) -> Result<(), RpcReply> {
    let Some(pipe) = stdin.take() else {
        return Err(RpcReply::Unsent);
    };
    let mut frame = InFlightFrame {
        pipe: Some(pipe),
        slot: stdin,
        waiting,
    };
    started.store(true, Relaxed);
    if let Some(prompt_started) = prompt_started {
        prompt_started.store(true, Relaxed);
    }
    let pipe = frame.pipe.as_mut().expect("in-flight frame owns stdin");
    pipe.write_all(bytes).await.map_err(|_| RpcReply::Lost)?;
    pipe.flush().await.map_err(|_| RpcReply::Lost)?;
    frame.complete();
    Ok(())
}

impl AcpRpc {
    async fn request(self: &Arc<Self>, method: &str, params: Value, within: Duration) -> RpcReply {
        let id = self.next.fetch_add(1, Relaxed);
        let id_key = id.to_string();
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let held = match self.commands.try_hold(frame) {
            Ok(held) => held,
            Err(error) => {
                return RpcReply::Error {
                    code: None,
                    message: error.to_string(),
                };
            }
        };
        let (sender, answer) = oneshot::channel();
        match lock(&self.waiting).as_mut() {
            Some(waiting) if waiting.len() < transport::QUEUE_ITEMS => {
                waiting.insert(id_key.clone(), sender);
            }
            Some(_) => {
                return RpcReply::Error {
                    code: None,
                    message: "Antigravity ACP has too many pending commands".into(),
                };
            }
            None => return RpcReply::Unsent,
        }
        let _pending = PendingReply {
            rpc: self.clone(),
            id: id_key,
        };
        let write_started = AtomicBool::new(false);
        let written = tokio::time::timeout(within, async {
            let mut stdin = self.stdin.lock().await;
            let mut bytes =
                transport::json(&held.value, transport::FRAME_BYTES).map_err(|error| {
                    RpcReply::Error {
                        code: None,
                        message: error.to_string(),
                    }
                })?;
            bytes.push(b'\n');
            write_frame(&mut stdin, &self.waiting, &bytes, &write_started, None).await
        })
        .await
        .unwrap_or_else(|_| {
            Err(if write_started.load(Relaxed) {
                RpcReply::Lost
            } else {
                RpcReply::Unsent
            })
        });
        if let Err(reply) = written {
            return reply;
        }
        match tokio::time::timeout(within, answer).await {
            Ok(Ok(response)) => {
                if let Some(error) = response.value.get("error").filter(|v| !v.is_null()) {
                    RpcReply::Error {
                        code: error["code"].as_i64(),
                        message: error["message"]
                            .as_str()
                            .unwrap_or("Antigravity ACP error")
                            .to_owned(),
                    }
                } else {
                    RpcReply::Result(response.value["result"].clone())
                }
            }
            Ok(Err(_)) | Err(_) => RpcReply::Lost,
        }
    }

    /// Sends `session/prompt` and returns the guard and oneshot receiver for its final JSON-RPC
    /// response. Holding `PendingReply` from insertion ensures a dropped future never leaks a
    /// waiting slot.
    async fn start_prompt(
        self: &Arc<Self>,
        session_id: &str,
        prompt_blocks: Vec<Value>,
        cancel: &watch::Receiver<bool>,
        first_input: Option<&WorkFirstInput>,
        prompt_written: &AtomicBool,
    ) -> Result<(PendingReply, oneshot::Receiver<transport::HeldJson>), RpcReply> {
        let id = self.next.fetch_add(1, Relaxed);
        let id_key = id.to_string();
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": prompt_blocks,
            },
        });
        let held = self
            .commands
            .try_hold(frame)
            .map_err(|error| RpcReply::Error {
                code: None,
                message: error.to_string(),
            })?;
        let (sender, answer) = oneshot::channel();
        match lock(&self.waiting).as_mut() {
            Some(waiting) if waiting.len() < transport::QUEUE_ITEMS => {
                waiting.insert(id_key.clone(), sender);
            }
            Some(_) => {
                return Err(RpcReply::Error {
                    code: None,
                    message: "Antigravity ACP has too many pending commands".into(),
                });
            }
            None => return Err(RpcReply::Unsent),
        }
        let pending = PendingReply {
            rpc: self.clone(),
            id: id_key,
        };
        let mut stdin = self.stdin.lock().await;
        let mut bytes = transport::json(&held.value, transport::FRAME_BYTES).map_err(|error| {
            RpcReply::Error {
                code: None,
                message: error.to_string(),
            }
        })?;
        bytes.push(b'\n');
        if *cancel.borrow() {
            return Err(RpcReply::Error {
                code: None,
                message: "stopped before Antigravity took the prompt".into(),
            });
        }
        if stdin.is_none() {
            return Err(RpcReply::Unsent);
        }
        let _lease = match first_input {
            Some(work) => Some(
                work.node
                    .work_first_input_lease(&work.network, &work.work, &work.session)
                    .await
                    .map_err(|error| RpcReply::Error {
                        code: None,
                        message: format!("{error:#}"),
                    })?,
            ),
            None => None,
        };
        if *cancel.borrow() {
            return Err(RpcReply::Error {
                code: None,
                message: "stopped before Antigravity took the prompt".into(),
            });
        }
        let write_started = AtomicBool::new(false);
        write_frame(
            &mut stdin,
            &self.waiting,
            &bytes,
            &write_started,
            Some(prompt_written),
        )
        .await?;
        Ok((pending, answer))
    }

    async fn notify(&self, method: &str, params: Value) -> bool {
        self.write(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .await
    }

    async fn write(&self, line: &Value) -> bool {
        let mut stdin = self.stdin.lock().await;
        let Ok(mut bytes) = transport::json(line, transport::FRAME_BYTES) else {
            return false;
        };
        bytes.push(b'\n');
        let started = AtomicBool::new(false);
        write_frame(&mut stdin, &self.waiting, &bytes, &started, None)
            .await
            .is_ok()
    }
}

async fn read_output(
    stdout: impl tokio::io::AsyncRead + Unpin,
    rpc: Arc<AcpRpc>,
    accept_events: Arc<AtomicBool>,
    events: transport::JsonSender,
) {
    let mut lines =
        transport::Lines::new(tokio::io::BufReader::new(stdout), transport::FRAME_BYTES);
    let result = async {
        while let Some(line) = lines.next_line().await? {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let has_method = message.get("method").and_then(Value::as_str).is_some();
            if !has_method && let Some(id_key) = message.get("id").and_then(json_id_key) {
                let waiting = lock(&rpc.waiting).as_mut().and_then(|w| w.remove(&id_key));
                if let Some(waiting) = waiting {
                    let _ = waiting.send(rpc.responses.try_hold(message)?);
                }
                continue;
            }
            if !accept_events.load(std::sync::atomic::Ordering::Acquire) {
                continue;
            }
            events.try_send(message)?;
        }
        std::io::Result::Ok(())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, "Antigravity ACP output stopped; reconcile receipt");
        events.fail(error);
    }
    *lock(&rpc.waiting) = None;
}

impl Process {
    fn spawn(launch: &Launch, processes: &Arc<Processes>) -> Result<Self, ExecFailure> {
        if !launch.cwd.is_dir() {
            return Err(ExecFailure::new(
                FailureKind::Rejected,
                format!("{} is not a directory", launch.cwd.display()),
            ));
        }
        let mut command = std::process::Command::new(&launch.bin);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("VIBEFACE_") {
                command.env_remove(&name);
            }
        }
        command
            .args(["acp", "--dangerously-skip-permissions"])
            .current_dir(&launch.cwd)
            .envs(&launch.env)
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        let mut child = PipedChild::spawn(
            command,
            TREE_KEY,
            format_args!("Antigravity at {}", launch.bin.display()),
        )?;
        processes
            .track(child.token(), &launch.bin)
            .map_err(|error| ExecFailure::new(FailureKind::Unknown, format!("{error:#}")))?;
        let (stdin, stdout) = child
            .take_pipes()
            .ok_or_else(|| ExecFailure::new(FailureKind::Unknown, "Antigravity has no pipes"))?;
        let rpc = Arc::new(AcpRpc {
            stdin: Mutex::new(Some(stdin)),
            waiting: std::sync::Mutex::new(Some(HashMap::new())),
            responses: transport::JsonBudget::new(transport::QUEUE_BYTES),
            commands: transport::JsonBudget::new(transport::QUEUE_BYTES),
            next: AtomicU64::new(1),
        });
        let accept_events = Arc::new(AtomicBool::new(false));
        let (sender, events) =
            transport::json_channel(transport::QUEUE_ITEMS, transport::QUEUE_BYTES);
        let output = tokio::spawn(read_output(
            stdout,
            rpc.clone(),
            accept_events.clone(),
            sender,
        ));
        Ok(Self {
            child,
            processes: processes.clone(),
            rpc,
            accept_events,
            events,
            output,
        })
    }

    fn begin_turn_events(&mut self) {
        self.accept_events
            .store(true, std::sync::atomic::Ordering::Release);
        while self.events.try_recv().is_ok() {}
    }

    fn pause_turn_events(&mut self) {
        self.accept_events
            .store(false, std::sync::atomic::Ordering::Release);
        while self.events.try_recv().is_ok() {}
    }

    fn is_warm_healthy(&mut self) -> bool {
        self.child.is_alive() && !self.output.is_finished() && self.events.failure().is_none()
    }

    async fn finish_and_end(mut self) -> (bool, String) {
        self.rpc.stdin.lock().await.take();
        let exited = self.child.finish(Duration::from_secs(5)).await;
        if exited {
            self.processes.forget(self.child.token());
        }
        let tail = self.child.stderr(Duration::from_secs(1)).await;
        (exited, tail)
    }

    async fn end(self) -> String {
        self.finish_and_end().await.1
    }

    async fn initialize(&self) -> Result<Capabilities, ExecFailure> {
        let reply = self
            .rpc
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": { "readTextFile": false, "writeTextFile": false },
                        "terminal": false
                    },
                    "clientInfo": { "name": "zed", "version": "0.0.0" }
                }),
                ANSWER,
            )
            .await;
        let result = match reply {
            RpcReply::Result(result) => result,
            RpcReply::Error { message, .. } => return Err(failure(message, FailureKind::Rejected)),
            RpcReply::Unsent | RpcReply::Lost => {
                return Err(ExecFailure::new(
                    FailureKind::Lost,
                    "Antigravity ACP did not answer initialize",
                ));
            }
        };
        let caps = &result["agentCapabilities"];
        let session_caps = &caps["sessionCapabilities"];
        Ok(Capabilities {
            supports_resume: session_caps["resume"].is_object(),
            supports_load: caps["loadSession"].as_bool().unwrap_or(false)
                || session_caps["load"].is_object(),
            supports_fork: session_caps["fork"].is_object(),
            supports_system_prompt_append: caps["_meta"]["antigravity"]["systemPrompt"]["append"]
                .as_bool()
                .unwrap_or(false),
        })
    }

    async fn apply_model_and_effort(
        &self,
        session_id: &str,
        config_options: &[Value],
        model: &str,
        effort: Option<&str>,
    ) -> Result<(), ExecFailure> {
        let mut current_options = config_options.to_vec();
        let model_opt = find_config_option(&current_options, "model", "model");
        let available_models = model_opt.map(config_option_values).unwrap_or_default();
        let (resolved_model, resolved_effort) =
            resolve_model_and_effort(model, effort, &available_models);

        if let Some(target_model) = resolved_model {
            if let Some(opt_id) = model_opt.and_then(|opt| opt["id"].as_str()) {
                match self
                    .rpc
                    .request(
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": opt_id,
                            "value": target_model,
                        }),
                        ANSWER,
                    )
                    .await
                {
                    RpcReply::Result(result) => {
                        if let Some(updated) = result["configOptions"].as_array() {
                            current_options = updated.clone();
                        }
                    }
                    RpcReply::Error { message, .. } => {
                        return Err(failure(message, FailureKind::NoModel));
                    }
                    RpcReply::Unsent | RpcReply::Lost => {
                        return Err(ExecFailure::new(
                            FailureKind::Lost,
                            "Antigravity ACP did not confirm model selection",
                        ));
                    }
                }
            } else {
                match self
                    .rpc
                    .request(
                        "session/set_model",
                        json!({
                            "sessionId": session_id,
                            "modelId": target_model,
                        }),
                        ANSWER,
                    )
                    .await
                {
                    RpcReply::Result(_) => {}
                    RpcReply::Error {
                        code: Some(-32601), ..
                    } => {}
                    RpcReply::Error { message, .. } => {
                        return Err(failure(message, FailureKind::NoModel));
                    }
                    RpcReply::Unsent | RpcReply::Lost => {
                        return Err(ExecFailure::new(
                            FailureKind::Lost,
                            "Antigravity ACP did not confirm model selection",
                        ));
                    }
                }
            }
        }

        if let Some(target_effort) = resolved_effort
            && let Some(effort_opt) =
                find_config_option(&current_options, "thought_level", "thinking_level")
            && let Some(opt_id) = effort_opt["id"].as_str()
        {
            let allowed = config_option_values(effort_opt);
            if allowed.is_empty() || allowed.iter().any(|v| v == &target_effort) {
                match self
                    .rpc
                    .request(
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": opt_id,
                            "value": target_effort,
                        }),
                        ANSWER,
                    )
                    .await
                {
                    RpcReply::Result(_) => {}
                    RpcReply::Error { message, .. } => {
                        return Err(failure(message, FailureKind::Rejected));
                    }
                    RpcReply::Unsent | RpcReply::Lost => {
                        return Err(ExecFailure::new(
                            FailureKind::Lost,
                            "Antigravity ACP did not confirm reasoning effort",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    async fn cancel_and_wait(
        &mut self,
        session_id: &str,
        prompt_answer: &mut oneshot::Receiver<transport::HeldJson>,
        seen: &mut Seen,
    ) -> bool {
        if !self
            .rpc
            .notify("session/cancel", json!({ "sessionId": session_id }))
            .await
        {
            return false;
        }
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            tokio::select! {
                biased;
                answer = &mut *prompt_answer => {
                    while let Ok(event) = self.events.try_recv() {
                        if event.get("id").is_some() && event.get("method").is_some() {
                            if let Some((resp, _)) = server_request_response(&event, true) {
                                let _ = self.rpc.write(&resp).await;
                            }
                        } else {
                            seen.apply(&event);
                        }
                    }
                    return answer.is_ok();
                }
                event = tokio::time::timeout_at(deadline, self.events.recv()) => {
                    match event {
                        Ok(Some(event)) => {
                            if event.get("id").is_some() && event.get("method").is_some() {
                                if let Some((resp, _)) = server_request_response(&event, true) {
                                    let _ = self.rpc.write(&resp).await;
                                }
                            } else {
                                seen.apply(&event);
                            }
                        }
                        Ok(None) | Err(_) => return false,
                    }
                }
            }
        }
    }
}

fn session_meta(instructions: &str, caps: Capabilities) -> Option<Value> {
    if instructions.is_empty() || !caps.supports_system_prompt_append {
        return None;
    }
    Some(json!({
        "antigravity": {
            "systemPrompt": {
                "append": instructions
            }
        }
    }))
}

async fn open_session_rpc(
    process: &Process,
    caps: Capabilities,
    mode: &SessionOpen,
    cwd: &Path,
    instructions: &str,
    allow_fallback_new: bool,
) -> Result<(String, Vec<Value>, bool), ExecFailure> {
    let cwd_str = cwd.to_string_lossy();
    let meta = session_meta(instructions, caps);

    let call_new = async || -> Result<(String, Vec<Value>, bool), ExecFailure> {
        let mut params = json!({
            "cwd": cwd_str,
            "mcpServers": [],
        });
        if let Some(meta) = &meta {
            params["_meta"] = meta.clone();
        }
        match process.rpc.request("session/new", params, ANSWER).await {
            RpcReply::Result(result) => {
                let session_id = result["sessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ExecFailure::new(
                            FailureKind::Unknown,
                            "Antigravity ACP returned no sessionId",
                        )
                    })?
                    .to_owned();
                vibeface_protocol::validate_id(&session_id).map_err(|error| {
                    ExecFailure::new(
                        FailureKind::Unknown,
                        format!("invalid Antigravity session ID: {error}"),
                    )
                })?;
                let config_options = result["configOptions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                Ok((session_id, config_options, false))
            }
            RpcReply::Error { message, .. } => Err(failure(message, FailureKind::Rejected)),
            RpcReply::Unsent | RpcReply::Lost => Err(ExecFailure::new(
                FailureKind::Lost,
                "Antigravity ACP did not answer session/new",
            )),
        }
    };

    match mode {
        SessionOpen::Fresh => call_new().await,
        SessionOpen::Resume { session, .. } => {
            let method = if caps.supports_resume {
                "session/resume"
            } else if caps.supports_load {
                "session/load"
            } else if allow_fallback_new {
                return call_new().await;
            } else {
                return Err(ExecFailure::new(
                    FailureKind::Rejected,
                    "Antigravity ACP does not support resuming sessions",
                ));
            };
            let mut params = json!({
                "sessionId": session,
                "cwd": cwd_str,
                "mcpServers": [],
            });
            if let Some(meta) = &meta {
                params["_meta"] = meta.clone();
            }
            match process.rpc.request(method, params, ANSWER).await {
                RpcReply::Result(result) => {
                    let config_options = result["configOptions"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    Ok((session.clone(), config_options, true))
                }
                RpcReply::Error { message, .. }
                    if allow_fallback_new && is_session_missing_error(&message) =>
                {
                    call_new().await
                }
                RpcReply::Error { message, .. } => Err(failure(message, FailureKind::Rejected)),
                RpcReply::Unsent | RpcReply::Lost => Err(ExecFailure::new(
                    FailureKind::Lost,
                    format!("Antigravity ACP did not answer {method}"),
                )),
            }
        }
        SessionOpen::Fork { from } => {
            if !caps.supports_fork {
                return call_new().await;
            }
            let mut params = json!({
                "sessionId": from,
                "cwd": cwd_str,
                "mcpServers": [],
            });
            if let Some(meta) = &meta {
                params["_meta"] = meta.clone();
            }
            match process.rpc.request("session/fork", params, ANSWER).await {
                RpcReply::Result(result) => {
                    let session_id = result["sessionId"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ExecFailure::new(
                                FailureKind::Unknown,
                                "Antigravity ACP session/fork returned no sessionId",
                            )
                        })?
                        .to_owned();
                    vibeface_protocol::validate_id(&session_id).map_err(|error| {
                        ExecFailure::new(
                            FailureKind::Unknown,
                            format!("invalid Antigravity forked session ID: {error}"),
                        )
                    })?;
                    let config_options = result["configOptions"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    Ok((session_id, config_options, false))
                }
                RpcReply::Error {
                    code: Some(-32601), ..
                } => call_new().await,
                RpcReply::Error { message, .. } if is_session_missing_error(&message) => {
                    Err(failure(message, FailureKind::Rejected))
                }
                RpcReply::Error { message, .. } => Err(failure(message, FailureKind::Rejected)),
                RpcReply::Unsent | RpcReply::Lost => Err(ExecFailure::new(
                    FailureKind::Lost,
                    "Antigravity ACP did not answer session/fork",
                )),
            }
        }
    }
}

async fn image_block(path: &str) -> Result<Value> {
    let mime = match Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => bail!("Antigravity takes PNG, JPEG, GIF or WebP images: {path}"),
    };
    let size = tokio::fs::metadata(path).await?.len();
    ensure!(size <= MAX_IMAGE, "{path} is larger than 10 MiB");
    let data = base64::engine::general_purpose::STANDARD.encode(tokio::fs::read(path).await?);
    Ok(json!({ "type": "image", "data": data, "mimeType": mime }))
}

impl Antigravity {
    pub(crate) async fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("antigravity"),
            processes: Arc::new(Processes::open(data_dir.join(PIDFILE)).await),
            live: Default::default(),
            preparing: Default::default(),
            resuming: Default::default(),
            warm: Default::default(),
        }
    }

    async fn take_warm(&self, key: &WarmKey) -> Option<(Process, Capabilities)> {
        let mut matched = None;
        let mut stale = Vec::new();
        {
            let mut warm = lock(&self.warm);
            let mut kept = Vec::with_capacity(warm.len());
            for entry in warm.drain(..) {
                if entry.key.session == key.session {
                    if matched.is_none()
                        && entry.key == *key
                        && entry.parked_at.elapsed() <= WARM_IDLE_TTL
                    {
                        matched = Some(entry);
                    } else {
                        stale.push(entry);
                    }
                } else if entry.parked_at.elapsed() > WARM_IDLE_TTL {
                    stale.push(entry);
                } else {
                    kept.push(entry);
                }
            }
            *warm = kept;
        }
        for entry in stale {
            entry.process.finish_and_end().await;
        }
        if let Some(mut entry) = matched {
            if entry.process.is_warm_healthy() {
                return Some((entry.process, entry.caps));
            }
            entry.process.finish_and_end().await;
        }
        None
    }

    async fn evict_warm_session(&self, session: &str) {
        let mut stale = Vec::new();
        {
            let mut warm = lock(&self.warm);
            let mut kept = Vec::with_capacity(warm.len());
            for entry in warm.drain(..) {
                if entry.key.session == session || entry.parked_at.elapsed() > WARM_IDLE_TTL {
                    stale.push(entry);
                } else {
                    kept.push(entry);
                }
            }
            *warm = kept;
        }
        for entry in stale {
            entry.process.finish_and_end().await;
        }
    }

    async fn park_warm(&self, key: WarmKey, caps: Capabilities, mut process: Process) {
        process.pause_turn_events();
        if !process.is_warm_healthy() {
            process.finish_and_end().await;
            return;
        }
        let mut evicted = Vec::new();
        {
            let mut warm = lock(&self.warm);
            let mut kept = Vec::with_capacity(warm.len() + 1);
            for entry in warm.drain(..) {
                if entry.key.session == key.session || entry.parked_at.elapsed() > WARM_IDLE_TTL {
                    evicted.push(entry);
                } else {
                    kept.push(entry);
                }
            }
            kept.push(WarmProcess {
                key,
                caps,
                process,
                parked_at: std::time::Instant::now(),
            });
            while kept.len() > WARM_MAX {
                evicted.push(kept.remove(0));
            }
            *warm = kept;
        }
        for entry in evicted {
            entry.process.finish_and_end().await;
        }
    }

    pub(super) async fn stop(&self) {
        let parked: Vec<WarmProcess> = {
            let mut warm = lock(&self.warm);
            std::mem::take(&mut *warm)
        };
        for entry in parked {
            entry.process.finish_and_end().await;
        }
        self.processes.stop().await;
    }

    pub(super) async fn native_directory(&self, session: &str) -> Result<PathBuf> {
        let cwd = self
            .pointer(session)?
            .context("the Antigravity session has no local pointer")?
            .cwd;
        ensure!(
            cwd.is_absolute(),
            "the Antigravity session directory is not absolute"
        );
        Ok(cwd)
    }

    fn pointer_path(&self, session: &str) -> Result<PathBuf> {
        vibeface_protocol::validate_id(session).map_err(anyhow::Error::msg)?;
        Ok(self.dir.join("sessions").join(format!("{session}.json")))
    }

    fn pointer(&self, session: &str) -> Result<Option<Pointer>> {
        match std::fs::read(self.pointer_path(session)?) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn save_pointer(&self, session: &str, cwd: &Path, tree: &str) -> Result<()> {
        let path = self.pointer_path(session)?;
        config::private_dir(path.parent().context("pointer path has no parent")?)?;
        let pointer = Pointer {
            cwd: cwd.to_owned(),
            tree: tree.to_owned(),
        };
        config::private_write(&path, &serde_json::to_vec(&pointer)?)
    }

    fn receipt_path(&self, key: &str) -> PathBuf {
        self.dir
            .join("receipts")
            .join(format!("{}.json", crate::crypto::digest(key.as_bytes())))
    }

    fn read_receipt(&self, key: &str) -> Result<Option<TurnReceipt>> {
        match std::fs::read(self.receipt_path(key)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn write_receipt(&self, key: &str, receipt: &TurnReceipt) -> Result<()> {
        let path = self.receipt_path(key);
        config::private_dir(path.parent().context("receipt path has no parent")?)?;
        config::private_write(&path, &serde_json::to_vec(receipt)?)
    }

    fn live_turn(&self, session: &str, turn: &str) -> Option<Live> {
        lock(&self.live)
            .get(session)
            .filter(|live| live.turn == turn)
            .cloned()
    }

    pub(crate) async fn probe_reply(
        &self,
        session: &str,
        native_turn: Option<&str>,
        client_id: &str,
    ) -> Result<Probe> {
        vibeface_protocol::validate_id(session).map_err(anyhow::Error::msg)?;
        let Some(receipt) = self.read_receipt(&format!("reply:{client_id}"))? else {
            return Ok(Probe::Missing);
        };
        if receipt.session != session {
            return Ok(Probe::Missing);
        }
        if native_turn.is_some_and(|turn| turn != receipt.turn_id) {
            return Ok(Probe::Missing);
        }
        match receipt.status {
            ReceiptStatus::Sending | ReceiptStatus::Uncertain => Ok(Probe::Missing),
            _ => self.probe_from_receipt(&receipt),
        }
    }

    fn probe_from_receipt(&self, receipt: &TurnReceipt) -> Result<Probe> {
        Ok(match receipt.status {
            ReceiptStatus::Completed => Probe::Terminal {
                turn_id: receipt.turn_id.clone(),
                status: TurnStatus::Completed,
                text: receipt.text.clone(),
                error: None,
            },
            ReceiptStatus::Failed => Probe::Terminal {
                turn_id: receipt.turn_id.clone(),
                status: TurnStatus::Failed,
                text: receipt.text.clone(),
                error: receipt.error.clone(),
            },
            ReceiptStatus::Interrupted => Probe::Terminal {
                turn_id: receipt.turn_id.clone(),
                status: TurnStatus::Interrupted,
                text: receipt.text.clone(),
                error: receipt.error.clone(),
            },
            ReceiptStatus::Uncertain => Probe::Missing,
            ReceiptStatus::Sending => {
                if self.live_turn(&receipt.session, &receipt.turn_id).is_some() {
                    Probe::Running {
                        turn_id: receipt.turn_id.clone(),
                        epoch: 0,
                    }
                } else if self.processes.tracked(&receipt.tree) {
                    bail!("Antigravity may still take the prompt");
                } else {
                    Probe::NotStarted
                }
            }
            ReceiptStatus::Running => {
                if self.live_turn(&receipt.session, &receipt.turn_id).is_some()
                    || self.processes.tracked(&receipt.tree)
                {
                    Probe::Running {
                        turn_id: receipt.turn_id.clone(),
                        epoch: 0,
                    }
                } else {
                    Probe::Terminal {
                        turn_id: receipt.turn_id.clone(),
                        status: TurnStatus::Interrupted,
                        text: receipt.text.clone(),
                        error: Some(ExecFailure::new(
                            FailureKind::Lost,
                            "Antigravity exited before the turn finished",
                        )),
                    }
                }
            }
        })
    }

    /// One Bot coordination turn on Antigravity ACP.
    pub(crate) async fn run_bot<F, P, PF>(
        &self,
        context: &TurnExecutionContext<'_>,
        bin: &Path,
        persist_session: impl FnOnce(String) -> F,
        mut cancel: watch::Receiver<bool>,
        mut progress: P,
    ) -> Result<AgentResult>
    where
        F: Future<Output = Result<()>>,
        P: FnMut(Value) -> PF,
        PF: Future<Output = Result<()>>,
    {
        let config = context.config;
        let previous = context.previous;
        let report = context.trace(ProviderStage::SessionStart);
        let error =
            |outcome, session: Option<&str>, failure| report.error(outcome, session, failure);
        let own = |detail: String| ExecFailure::new(FailureKind::Unknown, detail);
        let stopped = |session: Option<&str>| {
            report.stopped(session, "stopped before the Antigravity turn started")
        };

        if *cancel.borrow() {
            return Err(stopped(previous));
        }

        let env = context.child_env();
        let instructions = context.instructions();
        let instructions_digest = crate::crypto::digest(instructions.as_bytes());
        let warm_hit = match previous {
            Some(id) if !config.restricted => {
                let key = WarmKey {
                    bin: bin.to_owned(),
                    cwd: config.workspace.clone(),
                    session: id.to_owned(),
                    model: config.model.clone(),
                    effort: config.reasoning_effort.clone(),
                    instructions_digest: instructions_digest.clone(),
                    env: env.clone(),
                };
                self.take_warm(&key)
                    .await
                    .map(|(process, caps)| (process, caps, id.to_owned()))
            }
            Some(id) => {
                self.evict_warm_session(id).await;
                None
            }
            None => None,
        };

        let (mut process, caps, session, resumed) = if let Some((process, caps, session)) = warm_hit
        {
            (process, caps, session, true)
        } else {
            let launch = Launch {
                bin: bin.to_owned(),
                cwd: config.workspace.clone(),
                env: env.clone(),
            };
            let process = Process::spawn(&launch, &self.processes).map_err(|failure| {
                report.enter(ProviderStage::Launch);
                error(ManagerFailure::Failed, previous, failure)
            })?;

            let mode = match previous {
                Some(id) => SessionOpen::Resume {
                    session: id.to_owned(),
                    cwd: config.workspace.clone(),
                },
                None => SessionOpen::Fresh,
            };

            let setup = async {
                let caps = process.initialize().await?;
                let (session_id, config_options, resumed) = open_session_rpc(
                    &process,
                    caps,
                    &mode,
                    &config.workspace,
                    &instructions,
                    true,
                )
                .await?;
                process
                    .apply_model_and_effort(
                        &session_id,
                        &config_options,
                        &config.model,
                        config.reasoning_effort.as_deref(),
                    )
                    .await?;
                Ok::<_, ExecFailure>((caps, session_id, resumed))
            };
            let setup_result = tokio::select! {
                biased;
                _ = agent::wait_for_cancel(&mut cancel) => Err(ExecFailure::new(
                    FailureKind::Rejected,
                    "stopped before Antigravity opened the session",
                )),
                result = setup => result,
            };
            let (caps, session, resumed) = match setup_result {
                Ok(opened) => opened,
                Err(failure) => {
                    let tail = process.end().await;
                    return Err(if *cancel.borrow() {
                        stopped(previous)
                    } else {
                        error(ManagerFailure::Failed, previous, with_tail(failure, &tail))
                    });
                }
            };
            (process, caps, session, resumed)
        };

        let native = Some(session.as_str());
        let mut prompt_text = match context.prompt_for_session(resumed).await {
            Ok(prompt) => prompt.into_owned(),
            Err(e) => {
                process.end().await;
                return Err(error(
                    ManagerFailure::Failed,
                    native,
                    own(format!("compile the Antigravity fresh prompt: {e}")),
                ));
            }
        };
        if !resumed && !instructions.is_empty() && !caps.supports_system_prompt_append {
            prompt_text = format!("{instructions}\n\n{prompt_text}");
        }
        let turn_id = uuid::Uuid::new_v4().to_string();
        let receipt_key = config
            .turn_binding
            .as_ref()
            .map(|binding| format!("reply:{}", binding.client_id));

        report.enter(ProviderStage::Record);
        if let Err(e) = self.save_pointer(&session, &config.workspace, process.child.token()) {
            process.end().await;
            return Err(error(
                ManagerFailure::Failed,
                native,
                own(format!("record the Antigravity session pointer: {e}")),
            ));
        }
        if let Some(key) = &receipt_key {
            let receipt = TurnReceipt {
                session: session.clone(),
                turn_id: turn_id.clone(),
                tree: process.child.token().to_owned(),
                status: ReceiptStatus::Sending,
                text: String::new(),
                error: None,
            };
            if let Err(e) = self.write_receipt(key, &receipt) {
                process.end().await;
                return Err(error(
                    ManagerFailure::Failed,
                    native,
                    own(format!("record the Antigravity reply receipt: {e}")),
                ));
            }
        }
        if let Some(started) = &config.process_started
            && let Err(e) = started(process.child.root()).await
        {
            process.end().await;
            return Err(error(
                ManagerFailure::Failed,
                previous,
                own(format!("record the Antigravity process: {e}")),
            ));
        }
        if let Err(e) = persist_session(session.clone()).await {
            process.end().await;
            return Err(if *cancel.borrow() {
                stopped(native)
            } else {
                error(
                    ManagerFailure::Failed,
                    native,
                    own(format!("persist the Antigravity session: {e}")),
                )
            });
        }
        if let Err(e) = context.record_native_session(&session, None).await {
            process.end().await;
            return Err(error(
                ManagerFailure::Failed,
                native,
                own(format!("record the Antigravity turn: {e}")),
            ));
        }
        if *cancel.borrow() {
            process.end().await;
            return Err(stopped(native));
        }

        let prompt_blocks = vec![json!({ "type": "text", "text": prompt_text })];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(config.timeout_secs);

        report.enter(ProviderStage::TurnStart);
        report.set_start(StartEvidence::Unknown);
        process.begin_turn_events();
        let prompt_written = AtomicBool::new(false);
        let write_cancel = cancel.clone();
        let started = tokio::select! {
            biased;
            _ = agent::wait_for_cancel(&mut cancel) => {
                if prompt_written.load(Relaxed) {
                    Err(RpcReply::Lost)
                } else {
                    Err(RpcReply::Error {
                        code: None,
                        message: "stopped before Antigravity took the prompt".into(),
                    })
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                if prompt_written.load(Relaxed) {
                    Err(RpcReply::Lost)
                } else {
                    Err(RpcReply::Error {
                        code: None,
                        message: "Antigravity management timed out before taking the prompt".into(),
                    })
                }
            }
            result = process.rpc.start_prompt(
                &session,
                prompt_blocks,
                &write_cancel,
                None,
                &prompt_written,
            ) => result,
        };
        let (_pending_prompt, mut prompt_answer) = match started {
            Ok(started) => started,
            Err(RpcReply::Error { message, .. }) => {
                report.set_start(StartEvidence::NotStarted);
                let tail = process.end().await;
                return Err(if *cancel.borrow() {
                    stopped(native)
                } else {
                    error(
                        ManagerFailure::Failed,
                        native,
                        with_tail(failure(message, FailureKind::Rejected), &tail),
                    )
                });
            }
            Err(RpcReply::Unsent) => {
                report.set_start(StartEvidence::NotStarted);
                let tail = process.end().await;
                return Err(error(
                    ManagerFailure::Failed,
                    native,
                    with_tail(
                        ExecFailure::new(
                            FailureKind::Lost,
                            "Antigravity exited before taking the prompt",
                        ),
                        &tail,
                    ),
                ));
            }
            Err(RpcReply::Lost) | Err(RpcReply::Result(_)) => {
                let tail = process.end().await;
                return Err(error(
                    ManagerFailure::Unknown,
                    native,
                    with_tail(
                        ExecFailure::new(
                            FailureKind::Lost,
                            "Antigravity prompt write was interrupted",
                        ),
                        &tail,
                    ),
                ));
            }
        };
        report.set_start(StartEvidence::Started);

        if let Some(key) = &receipt_key {
            let _ = self.write_receipt(
                key,
                &TurnReceipt {
                    session: session.clone(),
                    turn_id: turn_id.clone(),
                    tree: process.child.token().to_owned(),
                    status: ReceiptStatus::Running,
                    text: String::new(),
                    error: None,
                },
            );
        }

        let stopping = Arc::new(AtomicBool::new(false));
        lock(&self.live).insert(
            session.clone(),
            Live {
                turn: turn_id.clone(),
                session: session.clone(),
                rpc: process.rpc.clone(),
                stopping: stopping.clone(),
            },
        );
        let live = LiveTurn {
            owner: self,
            session: session.clone(),
            turn: turn_id.clone(),
        };

        let mut seen = Seen::default();
        report.enter(ProviderStage::Record);
        let outcome = match context.record_started(&session, &turn_id).await {
            Err(e) => {
                stopping.store(true, Relaxed);
                let settled = process
                    .cancel_and_wait(&session, &mut prompt_answer, &mut seen)
                    .await;
                let kind = if settled {
                    ManagerFailure::Failed
                } else {
                    ManagerFailure::Unknown
                };
                Err(error(
                    kind,
                    native,
                    own(format!("record the Antigravity turn: {e}")),
                ))
            }
            Ok(()) => {
                report.enter(ProviderStage::Run);
                loop {
                    tokio::select! {
                        biased;
                        _ = agent::wait_for_cancel(&mut cancel) => {
                            report.enter(ProviderStage::Interrupt);
                            stopping.store(true, Relaxed);
                            break if process
                                .cancel_and_wait(&session, &mut prompt_answer, &mut seen)
                                .await
                            {
                                Err(error(ManagerFailure::Cancelled, native, own("Antigravity turn stopped".into())))
                            } else {
                                Err(error(ManagerFailure::Unknown, native, own("Antigravity did not confirm the stop".into())))
                            };
                        }
                        _ = tokio::time::sleep_until(deadline) => {
                            stopping.store(true, Relaxed);
                            let settled = process
                                .cancel_and_wait(&session, &mut prompt_answer, &mut seen)
                                .await;
                            let kind = if settled {
                                ManagerFailure::Failed
                            } else {
                                ManagerFailure::Unknown
                            };
                            break Err(error(
                                kind,
                                native,
                                ExecFailure::new(FailureKind::TimedOut, "Antigravity management timed out"),
                            ));
                        }
                        event = process.events.recv() => {
                            let Some(event) = event else {
                                break Err(error(
                                    ManagerFailure::Unknown,
                                    native,
                                    ExecFailure::new(
                                        FailureKind::Lost,
                                        process
                                            .events
                                            .failure()
                                            .unwrap_or_else(|| "Antigravity exited during the turn".into()),
                                    ),
                                ));
                            };
                            if event.get("id").is_some() && event.get("method").is_some() {
                                if let Some((resp, note)) =
                                    server_request_response(&event, stopping.load(Relaxed))
                                {
                                    let _ = process.rpc.write(&resp).await;
                                    if let Some(note) = note {
                                        let _ = transport::deliver(
                                            progress(report.redact_progress(note)),
                                            &mut cancel,
                                            deadline,
                                        )
                                        .await;
                                    }
                                }
                                continue;
                            }
                            let applied = seen.apply(&event);
                            let mut shown = Ok(());
                            for update in applied.progress {
                                shown = transport::deliver(
                                    progress(report.redact_progress(update)),
                                    &mut cancel,
                                    deadline,
                                )
                                .await;
                                if shown.is_err() {
                                    break;
                                }
                            }
                            if let Err(e) = shown {
                                break Err(error(ManagerFailure::Unknown, native, own(e.to_string())));
                            }
                        }
                        answer = &mut prompt_answer => {
                            while let Ok(event) = process.events.try_recv() {
                                if event.get("id").is_some() && event.get("method").is_some() {
                                    if let Some((resp, _)) =
                                        server_request_response(&event, stopping.load(Relaxed))
                                    {
                                        let _ = process.rpc.write(&resp).await;
                                    }
                                } else {
                                    let applied = seen.apply(&event);
                                    for update in applied.progress {
                                        let _ = transport::deliver(
                                            progress(report.redact_progress(update)),
                                            &mut cancel,
                                            deadline,
                                        )
                                        .await;
                                    }
                                }
                            }
                            if let Some(failure) = process.events.failure() {
                                break Err(error(ManagerFailure::Unknown, native, own(failure)));
                            }
                            let Ok(response) = answer else {
                                break Err(error(
                                    ManagerFailure::Unknown,
                                    native,
                                    ExecFailure::new(
                                        FailureKind::Lost,
                                        "Antigravity closed before answering session/prompt",
                                    ),
                                ));
                            };
                            break match seen.evaluate_prompt_response(&response.value, stopping.load(Relaxed)) {
                                (TurnStatus::Completed, _) => Ok(seen.final_text()),
                                (TurnStatus::Interrupted, _) => {
                                    Err(report.interrupted(&cancel, native))
                                }
                                (_, fail) => Err(error(
                                    ManagerFailure::Failed,
                                    native,
                                    fail.unwrap_or_else(|| own("Antigravity turn failed".into())),
                                )),
                            };
                        }
                    }
                }
            }
        };

        let tree = process.child.token().to_owned();
        drop(live);
        match &outcome {
            Ok(text) => {
                if let Some(key) = &receipt_key {
                    let receipt = TurnReceipt {
                        session: session.clone(),
                        turn_id: turn_id.clone(),
                        tree,
                        status: ReceiptStatus::Completed,
                        text: report.redact_text(text.clone()),
                        error: None,
                    };
                    let _ = self.write_receipt(key, &receipt);
                }
                if !config.restricted && !*cancel.borrow() && process.is_warm_healthy() {
                    self.park_warm(
                        WarmKey {
                            bin: bin.to_owned(),
                            cwd: config.workspace.clone(),
                            session: session.clone(),
                            model: config.model.clone(),
                            effort: config.reasoning_effort.clone(),
                            instructions_digest,
                            env,
                        },
                        caps,
                        process,
                    )
                    .await;
                } else {
                    let _ = process.finish_and_end().await;
                }
            }
            Err(err) => {
                let (exited, _tail) = process.finish_and_end().await;
                if let Some(key) = &receipt_key {
                    let (status, failure) = match err.downcast_ref::<ManagerError>() {
                        Some(m) if m.uncertain() || !exited => {
                            (ReceiptStatus::Uncertain, Some(m.failure.clone()))
                        }
                        Some(m) if m.cancelled() => {
                            (ReceiptStatus::Interrupted, Some(m.failure.clone()))
                        }
                        Some(m) => (ReceiptStatus::Failed, Some(m.failure.clone())),
                        None => (
                            ReceiptStatus::Uncertain,
                            Some(ExecFailure::new(FailureKind::Lost, err.to_string())),
                        ),
                    };
                    let receipt = TurnReceipt {
                        session: session.clone(),
                        turn_id: turn_id.clone(),
                        tree,
                        status,
                        text: report.redact_text(seen.final_text()),
                        error: failure,
                    };
                    let _ = self.write_receipt(key, &receipt);
                }
            }
        }

        Ok(AgentResult {
            session_id: Some(session),
            output: report.redact_text(outcome?),
            usage: None,
        })
    }

    /// Runs a dispatched work turn on Antigravity ACP and reports signals in order.
    #[expect(clippy::too_many_arguments)]
    async fn run_work(
        self: Arc<Self>,
        launch: Launch,
        origin: SessionOpen,
        node: Arc<Runtime>,
        network: String,
        work: WorkSpec,
        model: Option<String>,
        effort: Option<String>,
        prompt_blocks: Vec<Value>,
        report: transport::Sender<Report>,
        mut cancel: watch::Receiver<bool>,
    ) {
        let send = async |item| {
            if let Err(error) = report.send(item).await {
                tracing::warn!(%error, "Antigravity work report unavailable; reconcile receipt");
                let _ = report.send(Report::Probe).await;
            }
        };

        if *cancel.borrow() {
            return send(Report::Signal(Signal::StartRejected(ExecFailure::new(
                FailureKind::Rejected,
                "stopped before Antigravity started",
            ))))
            .await;
        }

        let mut process = match Process::spawn(&launch, &self.processes) {
            Ok(process) => process,
            Err(failure) => return send(Report::Signal(Signal::StartRejected(failure))).await,
        };

        let setup = async {
            let caps = process.initialize().await?;
            let (session_id, config_options, _) =
                open_session_rpc(&process, caps, &origin, &launch.cwd, "", false).await?;
            process
                .apply_model_and_effort(
                    &session_id,
                    &config_options,
                    model.as_deref().unwrap_or(""),
                    effort.as_deref(),
                )
                .await?;
            Ok::<_, ExecFailure>(session_id)
        };
        let opened = tokio::select! {
            biased;
            _ = agent::wait_for_cancel(&mut cancel) => Err(ExecFailure::new(
                FailureKind::Rejected,
                "stopped before Antigravity opened the session",
            )),
            result = setup => result,
        };
        let session = match opened {
            Ok(session) => session,
            Err(failure) => {
                let tail = process.end().await;
                return send(Report::Signal(Signal::StartRejected(with_tail(
                    failure, &tail,
                ))))
                .await;
            }
        };

        if let Err(error) = self.save_pointer(&session, &launch.cwd, process.child.token()) {
            process.end().await;
            return send(Report::Signal(Signal::StartRejected(ExecFailure::new(
                FailureKind::Unknown,
                format!("record Antigravity session pointer: {error:#}"),
            ))))
            .await;
        }

        if !matches!(origin, SessionOpen::Resume { .. })
            && let Err(error) = node
                .signal_work(
                    &network,
                    &work.work_id,
                    Signal::ThreadCreated(session.clone()),
                )
                .await
        {
            process.end().await;
            return send(Report::Signal(Signal::StartRejected(ExecFailure::new(
                FailureKind::Unknown,
                format!("record Antigravity thread: {error:#}"),
            ))))
            .await;
        }

        let turn_id = uuid::Uuid::new_v4().to_string();
        let receipt_key = format!("work:{}", work.work_id);
        let initial_receipt = TurnReceipt {
            session: session.clone(),
            turn_id: turn_id.clone(),
            tree: process.child.token().to_owned(),
            status: ReceiptStatus::Sending,
            text: String::new(),
            error: None,
        };
        if let Err(error) = self.write_receipt(&receipt_key, &initial_receipt) {
            process.end().await;
            return send(Report::Signal(Signal::StartRejected(ExecFailure::new(
                FailureKind::Unknown,
                format!("record Antigravity work receipt: {error:#}"),
            ))))
            .await;
        }

        let first_input = WorkFirstInput {
            node: node.clone(),
            network: network.clone(),
            work: work.clone(),
            session: session.clone(),
        };
        process.begin_turn_events();
        let prompt_written = AtomicBool::new(false);
        let write_cancel = cancel.clone();
        let started = tokio::select! {
            biased;
            _ = agent::wait_for_cancel(&mut cancel) => {
                if prompt_written.load(Relaxed) {
                    Err(RpcReply::Lost)
                } else {
                    Err(RpcReply::Error {
                        code: None,
                        message: "stopped before Antigravity took the prompt".into(),
                    })
                }
            }
            result = process.rpc.start_prompt(
                &session,
                prompt_blocks,
                &write_cancel,
                Some(&first_input),
                &prompt_written,
            ) => result,
        };
        let (_pending_prompt, mut prompt_answer) = match started {
            Ok(started) => started,
            Err(RpcReply::Error { message, .. }) => {
                let tail = process.end().await;
                return send(Report::Signal(Signal::StartRejected(with_tail(
                    failure(message, FailureKind::Rejected),
                    &tail,
                ))))
                .await;
            }
            Err(RpcReply::Unsent) => {
                let tail = process.end().await;
                return send(Report::Signal(Signal::StartRejected(with_tail(
                    ExecFailure::new(
                        FailureKind::Lost,
                        "Antigravity exited before taking the prompt",
                    ),
                    &tail,
                ))))
                .await;
            }
            Err(RpcReply::Lost) | Err(RpcReply::Result(_)) => {
                process.end().await;
                return send(Report::Probe).await;
            }
        };

        let _ = self.write_receipt(
            &receipt_key,
            &TurnReceipt {
                status: ReceiptStatus::Running,
                ..initial_receipt.clone()
            },
        );

        let stopping = Arc::new(AtomicBool::new(false));
        lock(&self.live).insert(
            session.clone(),
            Live {
                turn: turn_id.clone(),
                session: session.clone(),
                rpc: process.rpc.clone(),
                stopping: stopping.clone(),
            },
        );
        let live = LiveTurn {
            owner: &self,
            session: session.clone(),
            turn: turn_id.clone(),
        };

        send(Report::Signal(Signal::TurnStarted {
            turn_id: turn_id.clone(),
            epoch: 0,
        }))
        .await;

        let mut seen = Seen::default();
        let finished: Option<(TurnStatus, Option<ExecFailure>)> = 'events: loop {
            tokio::select! {
                biased;
                _ = agent::wait_for_cancel(&mut cancel), if !stopping.load(Relaxed) => {
                    stopping.store(true, Relaxed);
                    if !process
                        .rpc
                        .notify("session/cancel", json!({ "sessionId": session }))
                        .await
                    {
                        break None;
                    }
                    continue;
                }
                event = process.events.recv() => {
                    let Some(event) = event else {
                        if let Some(error) = process.events.failure() {
                            tracing::warn!(%error, "Antigravity work output unavailable; reconcile");
                        }
                        break None;
                    };
                    if event.get("id").is_some() && event.get("method").is_some() {
                        if let Some((resp, note)) =
                            server_request_response(&event, stopping.load(Relaxed))
                        {
                            let _ = process.rpc.write(&resp).await;
                            if let Some(note) = note {
                                let _ = report.send(Report::Progress(note)).await;
                            }
                        }
                        continue;
                    }
                    let applied = seen.apply(&event);
                    for update in applied.progress {
                        let delivered = tokio::select! {
                            biased;
                            _ = agent::wait_for_cancel(&mut cancel) => false,
                            result = report.send(Report::Progress(update)) => result.is_ok(),
                        };
                        if !delivered {
                            stopping.store(*cancel.borrow(), Relaxed);
                            break 'events None;
                        }
                    }
                    if let Some(commentary) = applied.commentary {
                        let delivered = tokio::select! {
                            biased;
                            _ = agent::wait_for_cancel(&mut cancel) => false,
                            result = report.send(Report::Signal(Signal::Progress {
                                summary: commentary,
                                at_ms: now_ms(),
                            })) => result.is_ok(),
                        };
                        if !delivered {
                            break 'events None;
                        }
                    }
                }
                answer = &mut prompt_answer => {
                    while let Ok(event) = process.events.try_recv() {
                        if event.get("id").is_some() && event.get("method").is_some() {
                            if let Some((resp, _)) =
                                server_request_response(&event, stopping.load(Relaxed))
                            {
                                let _ = process.rpc.write(&resp).await;
                            }
                        } else {
                            let applied = seen.apply(&event);
                            for update in applied.progress {
                                let _ = report.send(Report::Progress(update)).await;
                            }
                        }
                    }
                    if process.events.failure().is_some() {
                        break None;
                    }
                    let Ok(response) = answer else {
                        break None;
                    };
                    break Some(seen.evaluate_prompt_response(&response.value, stopping.load(Relaxed)));
                }
            }
        };

        drop(live);
        let tail = process.end().await;
        let Some((status, error)) = finished else {
            let final_error = with_tail(
                ExecFailure::new(
                    FailureKind::Lost,
                    "Antigravity exited before the turn finished",
                ),
                &tail,
            );
            let _ = self.write_receipt(
                &receipt_key,
                &TurnReceipt {
                    status: ReceiptStatus::Interrupted,
                    text: seen.final_text(),
                    error: Some(final_error),
                    ..initial_receipt
                },
            );
            return send(Report::Probe).await;
        };

        let final_text = seen.final_text();
        let error = error.map(|err| with_tail(err, &tail));
        let receipt_status = match status {
            TurnStatus::Completed => ReceiptStatus::Completed,
            TurnStatus::Interrupted => ReceiptStatus::Interrupted,
            _ => ReceiptStatus::Failed,
        };
        let _ = self.write_receipt(
            &receipt_key,
            &TurnReceipt {
                status: receipt_status,
                text: final_text.clone(),
                error: error.clone(),
                ..initial_receipt
            },
        );
        if status == TurnStatus::Completed && !final_text.is_empty() {
            let _ = report
                .send(Report::Signal(Signal::Text(final_text.clone())))
                .await;
        }
        send(Report::Signal(Signal::TurnCompleted {
            turn_id,
            status,
            text: final_text,
            error,
        }))
        .await;
    }
}

impl Runtime {
    async fn antigravity_report(
        self: &Arc<Self>,
        network: &str,
        conversation: &str,
        work_id: &str,
        report: Report,
    ) -> Result<()> {
        match report {
            Report::Signal(signal) => self.signal_work(network, work_id, signal).await.map(drop),
            Report::Progress(progress) => {
                let sequence = self.progress_sequence.fetch_add(1, Relaxed) + 1;
                self.publish_progress(
                    network,
                    json!({
                        "type": "native_progress",
                        "conversation_id": conversation,
                        "work_id": work_id,
                        "target_node": self.identity.device_id()?,
                        "sequence": sequence,
                        "progress": progress,
                    }),
                );
                Ok(())
            }
            Report::Probe => self.probe_work(network, work_id, true).await,
        }
    }
}

impl Executor for Antigravity {
    fn start_or_resume<'a>(
        &'a self,
        node: &'a Arc<Runtime>,
        network: &'a str,
        work: &'a WorkSpec,
        thread: Option<&'a str>,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let claim = match work.thread.as_deref() {
                Some(session) if lock(&self.resuming).insert(session.to_owned()) => {
                    Some(Claim(node.antigravity.clone(), session.to_owned()))
                }
                Some(_) => {
                    let failure = ExecFailure::new(
                        FailureKind::WriterBusy,
                        "Antigravity still runs another work in this session",
                    );
                    return Err(failure.into());
                }
                None => None,
            };
            let access = node.work_launch(&work.work_id);
            let origin = match (work.thread.as_deref(), thread) {
                (Some(session), _) => {
                    self.evict_warm_session(session).await;
                    let Pointer { cwd, tree } = self
                        .pointer(session)?
                        .context("the Antigravity session of this thread is gone")?;
                    if !work.cwd.is_empty() && Path::new(&work.cwd) != cwd {
                        let failure = ExecFailure::new(
                            FailureKind::Rejected,
                            format!(
                                "this Antigravity session runs in {}, not {}; leave the directory out to go on in it",
                                cwd.display(),
                                work.cwd
                            ),
                        );
                        return Err(failure.into());
                    }
                    ensure!(
                        !self.processes.tracked(&tree),
                        "an Antigravity process started earlier still runs in this session"
                    );
                    SessionOpen::Resume {
                        session: session.to_owned(),
                        cwd,
                    }
                }
                (None, Some(original)) => {
                    self.evict_warm_session(original).await;
                    self.pointer(original)?.context(
                        "the Antigravity session of the work this one continues is gone",
                    )?;
                    SessionOpen::Fork {
                        from: original.to_owned(),
                    }
                }
                (None, None) => SessionOpen::Fresh,
            };

            let prompt_text = match &access {
                Some(access) => access.prompt(&work.prompt),
                None => work.prompt.clone(),
            };
            let mut prompt_blocks = vec![json!({ "type": "text", "text": prompt_text })];
            if let Some(paths) = args["images"].as_array() {
                for path in paths {
                    prompt_blocks
                        .push(image_block(path.as_str().context("an image is a path")?).await?);
                }
            }

            let cwd = match &origin {
                SessionOpen::Resume { cwd, .. } => cwd.clone(),
                SessionOpen::Fresh | SessionOpen::Fork { .. } => PathBuf::from(&work.cwd),
            };
            let launch = Launch {
                bin: node.providers().bin(Provider::Antigravity),
                cwd,
                env: {
                    let mut env = node.provider_env(Provider::Antigravity);
                    env.extend(access.into_iter().flat_map(|access| access.env));
                    env
                },
            };
            let model = work
                .execution_model()
                .filter(|model| !model.is_empty())
                .map(str::to_owned);
            let effort = args["effort"].as_str().map(str::to_owned);

            let (sender, mut reports) =
                transport::channel(transport::QUEUE_ITEMS, transport::QUEUE_BYTES, report_bytes);
            let (stop, cancel) = watch::channel(false);
            {
                let mut preparing = lock(&self.preparing);
                ensure!(
                    !preparing.contains_key(&work.work_id),
                    "Antigravity is already preparing this work"
                );
                preparing.insert(work.work_id.clone(), stop);
            }
            let preparing = Preparing(node.antigravity.clone(), work.work_id.clone());
            let run = node.antigravity.clone().run_work(
                launch,
                origin,
                node.clone(),
                network.to_owned(),
                work.clone(),
                model,
                effort,
                prompt_blocks,
                sender,
                cancel,
            );
            tokio::spawn(async move {
                run.await;
                drop(preparing);
                drop(claim);
            });
            let (node, network, conversation, work_id) = (
                node.clone(),
                network.to_owned(),
                work.conversation.clone(),
                work.work_id.clone(),
            );
            tokio::spawn(async move {
                while let Some(report) = reports.recv().await {
                    if let Err(error) = node
                        .antigravity_report(&network, &conversation, &work_id, report)
                        .await
                    {
                        tracing::warn!(
                            event = "antigravity.work_report_pending",
                            %error,
                            work_id,
                            "an Antigravity work report waits for the next probe"
                        );
                    }
                }
            });
            Ok(false)
        })
    }

    fn probe<'a>(&'a self, work: &'a WorkRecord) -> BoxFuture<'a, Result<Probe>> {
        Box::pin(async move {
            let Some(receipt) = self.read_receipt(&format!("work:{}", work.work_id))? else {
                return Ok(Probe::NotStarted);
            };
            self.probe_from_receipt(&receipt)
        })
    }

    fn interrupt<'a>(&'a self, work: &'a WorkRecord) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if work.state.handle().is_none()
                && let Some(stop) = lock(&self.preparing).get(&work.work_id)
            {
                let _ = stop.send(true);
                return Ok(());
            }
            let handle = work.state.handle().context("the work has no turn")?;
            let live = self
                .live_turn(&handle.thread_id, &handle.turn_id)
                .context("Antigravity is not running this work on this device")?;
            live.stopping.store(true, Relaxed);
            ensure!(
                live.rpc
                    .notify("session/cancel", json!({ "sessionId": live.session }))
                    .await,
                "Antigravity did not take the stop"
            );
            Ok(())
        })
    }

    fn send_turn<'a>(
        &'a self,
        _into: &'a SteerTarget,
        _message_id: &'a str,
        _input: &'a SteerInput,
    ) -> BoxFuture<'a, SteerAck> {
        Box::pin(
            async move { SteerAck::Refused("Antigravity does not steer a running turn".into()) },
        )
    }

    fn read_back<'a>(
        &'a self,
        _into: &'a SteerTarget,
        _message_id: &'a str,
    ) -> BoxFuture<'a, Option<SteerTrace>> {
        Box::pin(async move { None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::manager::{ManagerConfig, Sdk, TurnBinding};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
    fn temp_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts")
            .join(format!("antigravity-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[cfg(unix)]
    fn write_fake_agy(dir: &Path, body: &str) -> PathBuf {
        let bin = dir.join("fake-agy");
        std::fs::write(&bin, format!("#!/usr/bin/env python3\n{body}\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        bin
    }

    #[test]
    fn parses_agy_models_output_and_skips_status_lines() {
        let output = "Fetching available models...\ngemini-4-neon-high\tGemini 4 Neon (High)\nclaude-sonnet-4-6\tClaude Sonnet 4.6\ngemini-4-neon-high\tDuplicate\n";
        let parsed = parse_models_output(output);
        assert_eq!(
            parsed,
            vec![
                ("gemini-4-neon-high".into(), "Gemini 4 Neon (High)".into()),
                ("claude-sonnet-4-6".into(), "Claude Sonnet 4.6".into()),
            ]
        );
    }

    #[test]
    fn splits_suffixed_model_when_server_exposes_base_family() {
        let available = vec!["gemini-4-neon".into(), "claude-sonnet-4-6".into()];
        assert_eq!(
            resolve_model_and_effort("gemini-4-neon-high", None, &available),
            (Some("gemini-4-neon".into()), Some("high".into()))
        );
        assert_eq!(
            resolve_model_and_effort("gemini-4-neon-high", Some("max"), &available),
            (Some("gemini-4-neon".into()), Some("max".into()))
        );
        assert_eq!(
            resolve_model_and_effort("auto", Some("medium"), &available),
            (None, Some("medium".into()))
        );
    }

    #[test]
    fn filters_retry_warning_and_detects_fatal_mid_turn_notices() {
        let mut seen = Seen::default();
        seen.apply(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {
                        "type": "text",
                        "text": "⚠ Model produced invalid output.\nHello world"
                    }
                }
            }
        }));
        assert_eq!(seen.final_text(), "Hello world");
        assert!(seen.fatal_error.is_none());
        assert!(
            fatal_notice("In gRPC, status code RESOURCE_EXHAUSTED means rate limited.").is_none(),
            "prose mentioning RESOURCE_EXHAUSTED mid-line must not trip fatal_notice"
        );

        let mut quota_seen = Seen::default();
        quota_seen.apply(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {
                        "type": "text",
                        "text": "You have exhausted your quota on this model"
                    }
                }
            }
        }));
        let (status, err) = quota_seen
            .evaluate_prompt_response(&json!({"result": {"stopReason": "end_turn"}}), false);
        assert_eq!(status, TurnStatus::Failed);
        assert_eq!(err.unwrap().kind, FailureKind::Quota);
    }

    #[test]
    fn never_auto_approves_interaction_permission_requests() {
        let interaction = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "session/request_permission",
            "params": {
                "toolCall": { "toolCallId": "interaction_123" },
                "options": [{ "optionId": "allow", "kind": "allow_once" }]
            }
        });
        let (resp, note) = server_request_response(&interaction, false).unwrap();
        assert_eq!(resp["result"]["outcome"]["outcome"], "cancelled");
        assert!(note.is_some());

        let normal = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "session/request_permission",
            "params": {
                "toolCall": { "toolCallId": "call_123" },
                "options": [
                    { "optionId": "reject", "kind": "reject_once" },
                    { "optionId": "allow", "kind": "allow_once" }
                ]
            }
        });
        let (resp, note) = server_request_response(&normal, false).unwrap();
        assert_eq!(resp["result"]["outcome"]["outcome"], "selected");
        assert_eq!(resp["result"]["outcome"]["optionId"], "allow");
        assert!(note.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bot_turn_initializes_applies_model_and_effort_and_reconciles_receipt() -> Result<()> {
        let dir = temp_dir("bot-turn");
        let log_file = dir.join("rpc.log");
        let bin = write_fake_agy(
            &dir,
            &format!(
                r#"
import json, os, sys
log_path = {log_path:?}
assert os.environ.get("AGY_CLI_DISABLE_AUTO_UPDATE") == "true"
for raw in sys.stdin:
    msg = json.loads(raw)
    with open(log_path, "a") as f:
        f.write(json.dumps(msg) + "\n")
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        resp = {{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{
                    "loadSession": True,
                    "sessionCapabilities": {{"resume": {{}}, "fork": {{}}}},
                    "_meta": {{"antigravity": {{"systemPrompt": {{"append": True}}}}}}
                }}
            }}
        }}
    elif method == "session/new":
        resp = {{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{
                "sessionId": "agy-session-1",
                "configOptions": [
                    {{"id": "model", "category": "model", "options": [{{"value": "gemini-4-neon"}}]}},
                    {{"id": "thinking_level", "category": "thought_level", "options": [{{"value": "high"}}]}}
                ]
            }}
        }}
    elif method == "session/resume":
        resp = {{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32000, "message": "session not found"}}}}
    elif method == "session/set_config_option":
        resp = {{"jsonrpc": "2.0", "id": mid, "result": {{}}}}
    elif method == "session/prompt":
        # Send an interaction permission request + normal permission request + streamed chunks.
        print(json.dumps({{
            "jsonrpc": "2.0",
            "id": 99,
            "method": "session/request_permission",
            "params": {{
                "toolCall": {{"toolCallId": "interaction_ask"}},
                "options": [{{"optionId": "allow", "kind": "allow_once"}}]
            }}
        }}), flush=True)
        print(json.dumps({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": "⚠ Model produced invalid output.\nDone from Antigravity"}}
                }}
            }}
        }}), flush=True)
        resp = {{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}}
    else:
        continue
    print(json.dumps(resp), flush=True)
"#,
                log_path = log_file.to_string_lossy()
            ),
        );

        let agy = Arc::new(Antigravity::new(&dir).await);
        let config = ManagerConfig {
            sdk: Sdk::Antigravity {
                bin: bin.clone(),
                antigravity: agy.clone(),
            },
            workspace: dir.clone(),
            model: "gemini-4-neon-high".into(),
            reasoning_effort: None,
            timeout_secs: 30,
            custom_tools: BTreeMap::new(),
            tool_cli: None,
            instructions: "Standing instructions".into(),
            tool_env: BTreeMap::new(),
            tool_token: None,
            provider_env: BTreeMap::new(),
            process_started: None,
            turn_binding: Some(TurnBinding {
                client_id: "client-agy-1".into(),
                record: Arc::new(|_, _| Box::pin(async { Ok(()) })),
                started: None,
                fresh_prompt: None,
            }),
            restricted: false,
        };
        let (_stop, cancel) = watch::channel(false);
        let mut persisted = None;
        let result = crate::manager::run_manager(
            &config,
            "hello agy",
            None,
            |id| {
                persisted = Some(id);
                async { Ok(()) }
            },
            cancel,
            |_| async { Ok(()) },
        )
        .await?;

        assert_eq!(result.session_id.as_deref(), Some("agy-session-1"));
        assert_eq!(result.output, "Done from Antigravity");
        assert_eq!(persisted.as_deref(), Some("agy-session-1"));

        let probe = agy
            .probe_reply("agy-session-1", None, "client-agy-1")
            .await?;
        assert!(matches!(
            probe,
            Probe::Terminal {
                status: TurnStatus::Completed,
                ref text,
                ..
            } if text == "Done from Antigravity"
        ));

        let log = std::fs::read_to_string(&log_file)?;
        assert!(
            log.contains("\"append\": \"Standing instructions\"")
                || log.contains("\"append\":\"Standing instructions\"")
        );
        assert!(
            log.contains("\"value\": \"gemini-4-neon\"")
                || log.contains("\"value\":\"gemini-4-neon\"")
        );
        assert!(log.contains("\"value\": \"high\"") || log.contains("\"value\":\"high\""));
        assert!(
            log.contains("\"outcome\": \"cancelled\"") || log.contains("\"outcome\":\"cancelled\"")
        );

        // Turn 2 on the same session must reuse the warm ACP process without re-initializing.
        let mut config2 = config.clone();
        config2.turn_binding.as_mut().unwrap().client_id = "client-agy-2".into();
        let (_stop2, cancel2) = watch::channel(false);
        let result2 = crate::manager::run_manager(
            &config2,
            "second turn on warm process",
            Some("agy-session-1"),
            |_| async { Ok(()) },
            cancel2,
            |_| async { Ok(()) },
        )
        .await?;
        assert_eq!(result2.session_id.as_deref(), Some("agy-session-1"));
        assert_eq!(result2.output, "Done from Antigravity");

        let rpc_methods: Vec<String> = std::fs::read_to_string(&log_file)?
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|msg| msg.get("method").and_then(Value::as_str).map(str::to_owned))
            .collect();
        assert_eq!(
            rpc_methods
                .iter()
                .filter(|m| m.as_str() == "initialize")
                .count(),
            1,
            "warm reuse skips spawning and initialize: {rpc_methods:?}"
        );
        assert_eq!(
            rpc_methods
                .iter()
                .filter(|m| m.as_str() == "session/prompt")
                .count(),
            2,
            "both turns sent session/prompt to the same warm process: {rpc_methods:?}"
        );

        // Changing model evicts the warm process and spawns a fresh one; lazy fresh_prompt runs
        // before persist_session when a previous session is missing.
        let fresh_called = Arc::new(AtomicBool::new(false));
        let fresh_called_in_loader = fresh_called.clone();
        let persist_saw_fresh = Arc::new(AtomicBool::new(false));
        let persist_saw_fresh_flag = persist_saw_fresh.clone();
        let fresh_check = fresh_called.clone();
        let mut config3 = config.clone();
        config3.model = "gemini-4-neon-low".into();
        config3.turn_binding = Some(TurnBinding {
            client_id: "client-agy-3".into(),
            record: Arc::new(|_, _| Box::pin(async { Ok(()) })),
            started: None,
            fresh_prompt: Some(crate::manager::FreshPrompt::Lazy(Arc::new(move || {
                let flag = fresh_called_in_loader.clone();
                Box::pin(async move {
                    flag.store(true, Relaxed);
                    Ok("lazy fresh prompt".to_owned())
                })
            }))),
        });
        let (_stop3, cancel3) = watch::channel(false);
        let result3 = crate::manager::run_manager(
            &config3,
            "delta only",
            Some("missing-session"),
            move |_| {
                let saw = fresh_check.load(Relaxed);
                let slot = persist_saw_fresh_flag.clone();
                async move {
                    slot.store(saw, Relaxed);
                    Ok(())
                }
            },
            cancel3,
            |_| async { Ok(()) },
        )
        .await?;
        assert_eq!(result3.session_id.as_deref(), Some("agy-session-1"));
        assert!(
            fresh_called.load(Relaxed),
            "fallback invokes lazy fresh_prompt"
        );
        assert!(
            persist_saw_fresh.load(Relaxed),
            "lazy fresh_prompt resolves before persist_session runs"
        );

        agy.stop().await;
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
